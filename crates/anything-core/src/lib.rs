pub mod arena;
pub mod index;
pub mod snapshot;
pub mod time;

pub use arena::{NameSpan, StringArena};
pub use index::{
    CacheDeltaLog, CachedDirRanks, CachedExcludeMask, CachedNameOrder, EntryFlags,
    FolderDeltaBatch, FolderDeltaLog, FrnTable, SearchIndex, VolumeInfo, FLAG_DELETED, FLAG_DIR,
    FLAG_DISK_OVERRIDE, FLAG_HIDDEN, FLAG_LARGE_SIZE, FLAG_SYSTEM, NO_PARENT,
};
pub use snapshot::{load_snapshot, save_snapshot};
pub use time::{
    filetime_to_unix_secs, format_size, format_size_with_unit, format_unix_secs,
    format_unix_secs_utc, local_midnight_unix, local_ymd_to_unix, query_volume_space_bytes,
    SizeDisplayUnit,
};

/// Moves untouched private pages out of the process Active Working Set on Windows so idle/hidden
/// processes drop to near-0 MB in Task Manager while waking back up from OS standby in <2 ms.
pub fn trim_current_process_working_set() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Memory::{
            SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::{hash_ext_str, hash_extension};

    #[test]
    fn extension_hash_is_case_insensitive() {
        assert_eq!(hash_extension("main.RS"), hash_ext_str("rs"));
        assert_eq!(hash_extension("archive.tar.gz"), hash_ext_str("GZ"));
        assert_eq!(hash_extension("Makefile"), 0);
        assert_eq!(hash_extension(".gitignore"), 0);
    }

    #[test]
    fn size_units_cover_bits_bytes_and_above_pb() {
        assert_eq!(format_size_with_unit(1024, false, SizeDisplayUnit::Bits), "8192 b");
        assert_eq!(format_size_with_unit(1024, false, SizeDisplayUnit::Bytes), "1024 B");
        assert_eq!(format_size_with_unit(1024, false, SizeDisplayUnit::Kilobits), "8.00 Kb");
        assert_eq!(format_size_with_unit(1024, false, SizeDisplayUnit::Kilobytes), "1.00 KB");
        assert_eq!(format_size_with_unit(1024u64.pow(5), false, SizeDisplayUnit::AutoBytes), "1.00 PB");
        assert_eq!(format_size_with_unit(1024u64.pow(6), false, SizeDisplayUnit::AutoBytes), "1.00 EB");
        assert_eq!(format_size_with_unit(1024u64.pow(5), false, SizeDisplayUnit::AutoBits), "8.00 Pb");
        assert_eq!(format_size_with_unit(1024u64.pow(6), false, SizeDisplayUnit::AutoBits), "8.00 Eb");
        assert_eq!(format_size_with_unit(1024u64.pow(5), false, SizeDisplayUnit::Petabytes), "1.000 PB");
        assert_eq!(format_size_with_unit(1024u64.pow(6), false, SizeDisplayUnit::Exabits), "8.0000 Eb");
    }

    #[test]
    fn index_insert_rename_delete_and_path() {
        let mut idx = SearchIndex::with_capacity(16);
        let vol = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: "C:".into(),
            volume_guid: "vol-1".into(),
            journal_id: 10,
            next_usn: 100,
            root_entry_id: 0,
            is_ntfs: true,
        });
        let root = idx.insert_entry(vol, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        idx.volumes[0].root_entry_id = root;
        let users = idx.insert_entry(vol, Some(10), root, "Users", 0, 1000, FLAG_DIR);
        let file = idx.insert_entry(vol, Some(11), users, "Notes.txt", 4096, 2000, 0);

        assert_eq!(idx.parent_path(file), "C:\\Users");
        assert_eq!(
            idx.full_path(file),
            std::path::PathBuf::from("C:\\Users\\Notes.txt")
        );
        assert_eq!(idx.live_count, 3);

        idx.rename_entry(file, root, "Renamed.MD");
        assert_eq!(idx.parent_path(file), "C:\\");
        assert_eq!(
            idx.full_path(file),
            std::path::PathBuf::from("C:\\Renamed.MD")
        );
        assert_eq!(idx.ext_hashes[file as usize], hash_ext_str("md"));

        idx.remove_by_frn(vol, 11);
        assert_eq!(idx.live_count, 2);
        assert!(!idx.is_live(file));

        // Free slot reuse
        let reused = idx.insert_entry(vol, Some(12), users, "Fresh.rs", 128, 3000, 0);
        assert_eq!(reused, file);
        assert_eq!(idx.live_count, 3);
        assert!(idx.is_live(reused));
    }

    #[test]
    fn snapshot_round_trip() {
        let mut idx = SearchIndex::with_capacity(8);
        let vol = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: "D:".into(),
            volume_guid: "g".into(),
            journal_id: 77,
            next_usn: 555,
            root_entry_id: 0,
            is_ntfs: true,
        });
        let root = idx.insert_entry(vol, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        let f = idx.insert_entry(vol, Some(99), root, "Cargo.toml", 512, 1_700_000_000, 0);
        let big_sz = 6 * 1024 * 1024 * 1024u64;
        let big = idx.insert_entry(vol, Some(100), root, "vm.vhdx", big_sz, 1_700_000_000, 0);

        let tmp = std::env::temp_dir().join("anything_core_snapshot_test.bin");
        save_snapshot(&idx, &tmp).expect("save snapshot");
        let loaded = load_snapshot(&tmp).expect("load snapshot");
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(loaded.live_count, 3);
        assert_eq!(loaded.volumes[0].journal_id, 77);
        assert_eq!(loaded.name(f), "Cargo.toml");
        assert_eq!(loaded.entry_size(f), 512);
        assert_eq!(loaded.entry_size(big), big_sz);
        assert_eq!(loaded.frn_maps[0].get(99), Some(f));
    }

    #[test]
    fn time_and_size_formatting() {
        assert_eq!(format_unix_secs(0), "-");
        assert_eq!(format_unix_secs_utc(1_700_000_000), "2023-11-14 22:13");
        let midnight = local_ymd_to_unix(2024, 6, 15);
        assert_eq!(format_unix_secs(midnight), "2024-06-15 00:00");
        assert_eq!(local_midnight_unix(midnight + 3600), midnight);
        assert_eq!(format_size(512, false), "512 B");
        assert_eq!(format_size(1536, false), "1.5 KB");
        assert_eq!(format_size(0, true), "");
    }

    #[test]
    fn hardlink_delete_preserves_siblings_and_compacts_arena() {
        let mut idx = SearchIndex::with_capacity(16);
        let vol = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: "C:".into(),
            volume_guid: "g".into(),
            journal_id: 1,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: true,
        });
        let root = idx.insert_entry(vol, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        let d1 = idx.insert_entry(vol, Some(10), root, "dir1", 0, 0, FLAG_DIR);
        let d2 = idx.insert_entry(vol, Some(11), root, "dir2", 0, 0, FLAG_DIR);

        let h1 = idx.insert_entry(vol, Some(50), d1, "linkA.dll", 100, 10, 0);
        let h2 = idx.insert_entry(vol, Some(50), d2, "linkB.dll", 100, 10, 0);
        assert_eq!(idx.entries_for_frn(vol, 50).len(), 2);

        // Delete only linkA.dll in dir1; linkB.dll in dir2 must remain live & promoted.
        idx.remove_hardlink(vol, 50, Some(d1), Some("linkA.dll"));
        assert!(!idx.is_live(h1));
        assert!(idx.is_live(h2));
        assert_eq!(idx.frn_maps[0].get(50), Some(h2));

        // Rename triggers dead bytes; compact_arenas reclaims them cleanly.
        let before_bytes = idx.names.byte_len();
        idx.rename_entry(h2, d2, "renamedB.dll");
        assert!(idx.dead_name_bytes > 0);
        assert!(idx.names.byte_len() > before_bytes);
        idx.compact_arenas();
        assert_eq!(idx.dead_name_bytes, 0);
        assert_eq!(idx.name(h2), "renamedB.dll");

        // Deleting parent folder recursively tombstones children and updates live_count.
        assert_eq!(idx.live_count, 4);
        idx.mark_deleted_tree(d2);
        assert!(!idx.has_live_parent_chain(h2));
        assert_eq!(idx.live_count, 2);

        // reset_volume_in_place keeps volume_id == 0
        let new_root = idx.reset_volume_in_place(vol, "g2".into(), 99, 500);
        assert_eq!(idx.volumes.len(), 1);
        assert_eq!(idx.volumes[0].journal_id, 99);
        assert_eq!(idx.volumes[0].root_entry_id, new_root);
        assert_eq!(idx.live_count, 1);
    }
}
