use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use anything_core::{
    filetime_to_unix_secs, SearchIndex, FLAG_DIR, FLAG_HIDDEN, FLAG_SYSTEM, NO_PARENT,
};
use tracing::{info, warn};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetFileAttributesExW, GetFileExInfoStandard, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows::Win32::System::Ioctl::{
    FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0, USN_REASON_BASIC_INFO_CHANGE,
    USN_REASON_CLOSE, USN_REASON_DATA_EXTEND, USN_REASON_DATA_OVERWRITE,
    USN_REASON_DATA_TRUNCATION, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_HARD_LINK_CHANGE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::mft::FRN_MASK;
use crate::volume::{rescan_ntfs_volume, to_wide, NtfsVolumeHandle};

const GENERIC_READ_ACCESS: u32 = 0x8000_0000;
const ERROR_JOURNAL_ENTRY_DELETED: u32 = 1181;
const ERROR_JOURNAL_NOT_ACTIVE: u32 = 1179;

#[derive(Debug, Clone)]
pub struct ParsedUsnRecord {
    pub record_len: usize,
    pub frn: u64,
    pub parent_frn: u64,
    pub timestamp_ft: i64,
    pub reason: u32,
    pub file_attrs: u32,
    pub name: String,
}

/// Safely parses either `USN_RECORD_V2` (`MajorVersion == 2`) or `USN_RECORD_V3` (`MajorVersion == 3`).
pub fn parse_usn_record(buf: &[u8]) -> Option<ParsedUsnRecord> {
    if buf.len() < 8 {
        return None;
    }
    let record_len = u32::from_le_bytes(buf[0..4].try_into().ok()?) as usize;
    if record_len < 60 || record_len > buf.len() {
        return None;
    }
    let major = u16::from_le_bytes(buf[4..6].try_into().ok()?);

    let (frn, parent_frn, timestamp_ft, reason, file_attrs, name_len, name_off) = match major {
        2 => {
            if record_len < 60 {
                return None;
            }
            let frn = u64::from_le_bytes(buf[8..16].try_into().ok()?) & FRN_MASK;
            let parent_frn = u64::from_le_bytes(buf[16..24].try_into().ok()?) & FRN_MASK;
            let timestamp_ft = i64::from_le_bytes(buf[32..40].try_into().ok()?);
            let reason = u32::from_le_bytes(buf[40..44].try_into().ok()?);
            let file_attrs = u32::from_le_bytes(buf[52..56].try_into().ok()?);
            let name_len = u16::from_le_bytes(buf[56..58].try_into().ok()?) as usize;
            let name_off = u16::from_le_bytes(buf[58..60].try_into().ok()?) as usize;
            (
                frn,
                parent_frn,
                timestamp_ft,
                reason,
                file_attrs,
                name_len,
                name_off,
            )
        }
        3 => {
            if record_len < 76 {
                return None;
            }
            let frn = u64::from_le_bytes(buf[8..16].try_into().ok()?) & FRN_MASK;
            let parent_frn = u64::from_le_bytes(buf[24..32].try_into().ok()?) & FRN_MASK;
            let timestamp_ft = i64::from_le_bytes(buf[48..56].try_into().ok()?);
            let reason = u32::from_le_bytes(buf[56..60].try_into().ok()?);
            let file_attrs = u32::from_le_bytes(buf[68..72].try_into().ok()?);
            let name_len = u16::from_le_bytes(buf[72..74].try_into().ok()?) as usize;
            let name_off = u16::from_le_bytes(buf[74..76].try_into().ok()?) as usize;
            (
                frn,
                parent_frn,
                timestamp_ft,
                reason,
                file_attrs,
                name_len,
                name_off,
            )
        }
        _ => return None,
    };

    let even_len = name_len & !1;
    let name = if name_off + even_len <= record_len {
        let mut utf16 = Vec::with_capacity(even_len / 2);
        for ch in buf[name_off..name_off + even_len].chunks_exact(2) {
            utf16.push(u16::from_le_bytes([ch[0], ch[1]]));
        }
        String::from_utf16_lossy(&utf16)
    } else {
        String::new()
    };

    Some(ParsedUsnRecord {
        record_len,
        frn,
        parent_frn,
        timestamp_ft,
        reason,
        file_attrs,
        name,
    })
}

/// Drains all USN Change Journal deltas recorded since `saved.next_usn` up to the live head
/// for `volume_id`. Returns `Ok(true)` if caught up incrementally, or `Ok(false)` if the journal
/// wrapped/changed ID and that single volume requires a fresh `$MFT` rescan.
pub fn catchup_usn_since_snapshot(
    index: &Arc<RwLock<SearchIndex>>,
    vol: &NtfsVolumeHandle,
    volume_id: u16,
) -> bool {
    let (saved_jid, mut next_usn, root_label, dev_path) = {
        let idx = index.read();
        let Some(v) = idx.volumes.get(volume_id as usize) else {
            return false;
        };
        (
            v.journal_id,
            v.next_usn,
            v.root_label.clone(),
            vol.device_path.clone(),
        )
    };
    if saved_jid == 0 {
        return false;
    }

    let wide = to_wide(&dev_path);
    let Ok(handle) = (unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ_ACCESS,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }) else {
        return false;
    };

    let Some((live_jid, live_next_usn)) = crate::volume::query_usn_journal(handle) else {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return false;
    };
    if live_jid != saved_jid || next_usn > live_next_usn {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return false;
    }

    let mut buf = vec![0u8; 64 * 1024];
    let mut batches = 0usize;
    let mut caught_up = true;
    while next_usn < live_next_usn && batches < 4096 {
        let read_data = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: next_usn,
            ReasonMask: USN_REASON_FILE_CREATE
                | USN_REASON_FILE_DELETE
                | USN_REASON_RENAME_OLD_NAME
                | USN_REASON_RENAME_NEW_NAME
                | USN_REASON_HARD_LINK_CHANGE
                | USN_REASON_DATA_EXTEND
                | USN_REASON_DATA_OVERWRITE
                | USN_REASON_DATA_TRUNCATION
                | USN_REASON_BASIC_INFO_CHANGE
                | USN_REASON_CLOSE,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: live_jid,
        };
        let mut bytes_ret = 0u32;
        let res = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_READ_USN_JOURNAL,
                Some(&read_data as *const _ as *const _),
                std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                Some(buf.as_mut_ptr() as *mut _),
                buf.len() as u32,
                Some(&mut bytes_ret),
                None,
            )
        };
        if res.is_err() {
            let code = unsafe { GetLastError() }.0;
            if code == ERROR_JOURNAL_ENTRY_DELETED || code == ERROR_JOURNAL_NOT_ACTIVE {
                caught_up = false;
            }
            break;
        }
        if bytes_ret <= 8 {
            break;
        }
        let new_next_usn = i64::from_le_bytes(buf[0..8].try_into().unwrap());
        apply_usn_batch(index, volume_id, &buf[8..bytes_ret as usize], new_next_usn);
        if new_next_usn <= next_usn {
            break;
        }
        next_usn = new_next_usn;
        batches += 1;
    }

    unsafe {
        let _ = CloseHandle(handle);
    }
    if caught_up {
        info!(volume = %root_label, batches, "caught up USN journal from snapshot");
    }
    caught_up
}

/// Spawns a background thread tailing the NTFS USN Change Journal for `vol`.
pub fn spawn_usn_watcher(
    index: Arc<RwLock<SearchIndex>>,
    vol: NtfsVolumeHandle,
    volume_id: u16,
    stop_flag: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("usn-watcher-{}", vol.letter))
        .spawn(move || {
            let wide = to_wide(&vol.device_path);
            let handle = match unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_READ_ACCESS,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            } {
                Ok(h) => h,
                Err(e) => {
                    warn!(volume = %vol.root_label, error = %e, "USN watcher failed to open volume");
                    return;
                }
            };

            let mut buf = vec![0u8; 64 * 1024];
            let (mut journal_id, mut next_usn) = {
                let idx = index.read();
                let v = &idx.volumes[volume_id as usize];
                (v.journal_id, v.next_usn)
            };

            while !stop_flag.load(Ordering::Relaxed) {
                if journal_id == 0 {
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }

                let read_data = READ_USN_JOURNAL_DATA_V0 {
                    StartUsn: next_usn,
                    ReasonMask: USN_REASON_FILE_CREATE
                        | USN_REASON_FILE_DELETE
                        | USN_REASON_RENAME_OLD_NAME
                        | USN_REASON_RENAME_NEW_NAME
                        | USN_REASON_HARD_LINK_CHANGE
                        | USN_REASON_DATA_EXTEND
                        | USN_REASON_DATA_OVERWRITE
                        | USN_REASON_DATA_TRUNCATION
                        | USN_REASON_BASIC_INFO_CHANGE
                        | USN_REASON_CLOSE,
                    ReturnOnlyOnClose: 0,
                    Timeout: 0,
                    BytesToWaitFor: 0,
                    UsnJournalID: journal_id,
                };

                let mut bytes_ret = 0u32;
                let res = unsafe {
                    DeviceIoControl(
                        handle,
                        FSCTL_READ_USN_JOURNAL,
                        Some(&read_data as *const _ as *const _),
                        std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                        Some(buf.as_mut_ptr() as *mut _),
                        buf.len() as u32,
                        Some(&mut bytes_ret),
                        None,
                    )
                };

                if let Err(err) = res {
                    let code = unsafe { GetLastError() }.0;
                    if code == ERROR_JOURNAL_ENTRY_DELETED || code == ERROR_JOURNAL_NOT_ACTIVE {
                        warn!(volume = %vol.root_label, code, "USN journal stale or inactive; rescanning volume in-place");
                        let mut guard = index.write();
                        match rescan_ntfs_volume(&mut guard, volume_id, &vol) {
                            Ok(stats) => {
                                let v = &guard.volumes[volume_id as usize];
                                journal_id = v.journal_id;
                                next_usn = v.next_usn;
                                info!(volume = %vol.root_label, entries = stats.entries, "USN rescan complete");
                            }
                            Err(e) => {
                                warn!(volume = %vol.root_label, error = %e, "USN rescan failed");
                                std::thread::sleep(Duration::from_millis(1000));
                            }
                        }
                    } else {
                        warn!(volume = %vol.root_label, error = %err, "FSCTL_READ_USN_JOURNAL error");
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    continue;
                }

                if bytes_ret <= 8 {
                    std::thread::sleep(Duration::from_millis(120));
                    continue;
                }

                let new_next_usn = i64::from_le_bytes(buf[0..8].try_into().unwrap());
                apply_usn_batch(&index, volume_id, &buf[8..bytes_ret as usize], new_next_usn);
                next_usn = new_next_usn;
            }

            unsafe {
                let _ = CloseHandle(handle);
            }
        })
        .expect("spawn usn watcher")
}

/// Applies a raw `FSCTL_READ_USN_JOURNAL` record slice (`V2` or `V3`) to `SearchIndex`.
pub fn apply_usn_batch(
    index: &Arc<RwLock<SearchIndex>>,
    volume_id: u16,
    records: &[u8],
    new_next_usn: i64,
) {
    let mut offset = 0usize;
    let mut pending_meta_refresh: Vec<u32> = Vec::new();
    let mut old_renames: FxHashMap<u64, (Option<u32>, String)> = FxHashMap::default();

    {
        let mut idx = index.write();
        while offset < records.len() {
            let Some(rec) = parse_usn_record(&records[offset..]) else {
                break;
            };
            offset += rec.record_len;

            if rec.frn < 24 {
                continue;
            }

            let reason = rec.reason;
            let parent_id_opt = idx
                .frn_maps
                .get(volume_id as usize)
                .and_then(|m| m.get(rec.parent_frn));
            let parent_id = parent_id_opt.unwrap_or(NO_PARENT);

            if reason & USN_REASON_FILE_DELETE != 0 {
                let name_opt = (!rec.name.is_empty()).then_some(rec.name.as_str());
                idx.remove_hardlink(volume_id, rec.frn, parent_id_opt, name_opt);
                continue;
            }

            if reason & USN_REASON_RENAME_OLD_NAME != 0 && !rec.name.is_empty() {
                old_renames.insert(rec.frn, (parent_id_opt, rec.name.clone()));
            }

            if reason & USN_REASON_RENAME_NEW_NAME != 0 {
                let candidates = idx.entries_for_frn(volume_id, rec.frn);
                if candidates.is_empty() {
                    if !rec.name.is_empty() {
                        let flags = attrs_to_flags(rec.file_attrs);
                        let mtime = filetime_to_unix_secs(rec.timestamp_ft);
                        let id = idx.insert_entry(
                            volume_id,
                            Some(rec.frn),
                            parent_id,
                            &rec.name,
                            0,
                            mtime,
                            flags,
                        );
                        pending_meta_refresh.push(id);
                    }
                } else {
                    let old_info = old_renames.remove(&rec.frn);
                    let target = if candidates.len() == 1 {
                        candidates[0]
                    } else if let Some((old_p, ref old_n)) = old_info {
                        candidates
                            .iter()
                            .copied()
                            .find(|&id| {
                                let p_ok = old_p.map(|p| idx.parents[id as usize] == p).unwrap_or(true);
                                p_ok && idx.name(id).eq_ignore_ascii_case(old_n)
                            })
                            .unwrap_or(candidates[0])
                    } else {
                        candidates[0]
                    };
                    idx.rename_entry(target, parent_id, &rec.name);
                    pending_meta_refresh.push(target);
                }
            } else if reason & USN_REASON_HARD_LINK_CHANGE != 0 && !rec.name.is_empty() {
                let candidates = idx.entries_for_frn(volume_id, rec.frn);
                let exists = candidates.iter().any(|&id| {
                    idx.parents[id as usize] == parent_id
                        && idx.name(id).eq_ignore_ascii_case(&rec.name)
                });
                if !exists {
                    let flags = attrs_to_flags(rec.file_attrs);
                    let mtime = filetime_to_unix_secs(rec.timestamp_ft);
                    let id = idx.insert_entry(
                        volume_id,
                        Some(rec.frn),
                        parent_id,
                        &rec.name,
                        0,
                        mtime,
                        flags,
                    );
                    pending_meta_refresh.push(id);
                }
            } else if reason & USN_REASON_FILE_CREATE != 0 {
                if !idx.frn_maps[volume_id as usize].contains_key(rec.frn) && !rec.name.is_empty() {
                    let flags = attrs_to_flags(rec.file_attrs);
                    let mtime = filetime_to_unix_secs(rec.timestamp_ft);
                    let id = idx.insert_entry(
                        volume_id,
                        Some(rec.frn),
                        parent_id,
                        &rec.name,
                        0,
                        mtime,
                        flags,
                    );
                    pending_meta_refresh.push(id);
                }
            } else if reason
                & (USN_REASON_DATA_EXTEND
                    | USN_REASON_DATA_OVERWRITE
                    | USN_REASON_DATA_TRUNCATION
                    | USN_REASON_BASIC_INFO_CHANGE
                    | USN_REASON_CLOSE)
                != 0
            {
                for entry_id in idx.entries_for_frn(volume_id, rec.frn) {
                    idx.flags[entry_id as usize] = attrs_to_flags(rec.file_attrs);
                    pending_meta_refresh.push(entry_id);
                }
            }
        }

        if let Some(v) = idx.volumes.get_mut(volume_id as usize) {
            v.next_usn = new_next_usn;
        }
        idx.compact_if_needed();
    }

    // Deduplicate and refresh exact file sizes & timestamps outside the write lock.
    if !pending_meta_refresh.is_empty() {
        pending_meta_refresh.sort_unstable();
        pending_meta_refresh.dedup();

        let paths: Vec<(u32, String)> = {
            let idx = index.read();
            pending_meta_refresh
                .into_iter()
                .filter(|&id| idx.is_live(id))
                .map(|id| (id, idx.full_path(id).to_string_lossy().into_owned()))
                .collect()
        };

        let mut updates: Vec<(u32, u64, u64, i64, u8)> = Vec::new();
        for (id, path) in paths {
            if let Some((size, disk_size, mtime, flags)) = stat_single_file(&path) {
                updates.push((id, size, disk_size, mtime, flags));
            }
        }

        if !updates.is_empty() {
            let mut idx = index.write();
            for (id, size, disk_size, mtime, flags) in updates {
                idx.set_entry_metadata(id, size, disk_size, mtime, flags);
            }
        }
    }
}

#[inline]
fn attrs_to_flags(attrs: u32) -> u8 {
    let mut flags = 0u8;
    if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
        flags |= FLAG_DIR;
    }
    if attrs & FILE_ATTRIBUTE_HIDDEN.0 != 0 {
        flags |= FLAG_HIDDEN;
    }
    if attrs & FILE_ATTRIBUTE_SYSTEM.0 != 0 {
        flags |= FLAG_SYSTEM;
    }
    flags
}

fn stat_single_file(path: &str) -> Option<(u64, u64, i64, u8)> {
    const WIN_ATTR_OFFLINE: u32 = 0x0000_1000;
    const WIN_ATTR_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const WIN_ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    let wide = to_wide(path);
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    let ok = unsafe {
        GetFileAttributesExW(
            PCWSTR(wide.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut _,
        )
    }
    .is_ok();
    if !ok {
        return None;
    }
    let flags = attrs_to_flags(data.dwFileAttributes);
    let size = if flags & FLAG_DIR != 0 {
        0
    } else {
        ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64)
    };
    let is_cloud = data.dwFileAttributes
        & (WIN_ATTR_OFFLINE | WIN_ATTR_RECALL_ON_OPEN | WIN_ATTR_RECALL_ON_DATA_ACCESS)
        != 0;
    let disk_size = if is_cloud { 0 } else { size };
    let ft = ((data.ftLastWriteTime.dwHighDateTime as i64) << 32)
        | (data.ftLastWriteTime.dwLowDateTime as u32 as i64);
    Some((size, disk_size, filetime_to_unix_secs(ft), flags))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anything_core::VolumeInfo;

    fn make_usn_v2_record(frn: u64, parent_frn: u64, reason: u32, attrs: u32, name: &str) -> Vec<u8> {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let name_bytes = utf16.len() * 2;
        let rec_len = ((60 + name_bytes + 7) / 8) * 8;
        let mut buf = vec![0u8; rec_len];
        buf[0..4].copy_from_slice(&(rec_len as u32).to_le_bytes());
        buf[4..6].copy_from_slice(&2u16.to_le_bytes()); // MajorVersion = 2
        buf[8..16].copy_from_slice(&frn.to_le_bytes());
        buf[16..24].copy_from_slice(&parent_frn.to_le_bytes());
        buf[40..44].copy_from_slice(&reason.to_le_bytes());
        buf[52..56].copy_from_slice(&attrs.to_le_bytes());
        buf[56..58].copy_from_slice(&(name_bytes as u16).to_le_bytes());
        buf[58..60].copy_from_slice(&60u16.to_le_bytes());
        for (i, ch) in utf16.iter().enumerate() {
            buf[60 + i * 2..60 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
        }
        buf
    }

    fn make_usn_v3_record(frn: u64, parent_frn: u64, reason: u32, attrs: u32, name: &str) -> Vec<u8> {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let name_bytes = utf16.len() * 2;
        let rec_len = ((76 + name_bytes + 7) / 8) * 8;
        let mut buf = vec![0u8; rec_len];
        buf[0..4].copy_from_slice(&(rec_len as u32).to_le_bytes());
        buf[4..6].copy_from_slice(&3u16.to_le_bytes()); // MajorVersion = 3
        buf[8..16].copy_from_slice(&frn.to_le_bytes());
        buf[24..32].copy_from_slice(&parent_frn.to_le_bytes());
        buf[56..60].copy_from_slice(&reason.to_le_bytes());
        buf[68..72].copy_from_slice(&attrs.to_le_bytes());
        buf[72..74].copy_from_slice(&(name_bytes as u16).to_le_bytes());
        buf[74..76].copy_from_slice(&76u16.to_le_bytes());
        for (i, ch) in utf16.iter().enumerate() {
            buf[76 + i * 2..76 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
        }
        buf
    }

    #[test]
    fn parses_v2_and_v3_and_applies_hardlink_usn_batch() {
        let mut raw = SearchIndex::with_capacity(16);
        let vol = raw.add_volume(VolumeInfo {
            id: 0,
            root_label: "C:".into(),
            volume_guid: "g".into(),
            journal_id: 1,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: true,
        });
        let root = raw.insert_entry(vol, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        let d1 = raw.insert_entry(vol, Some(30), root, "a", 0, 0, FLAG_DIR);
        let d2 = raw.insert_entry(vol, Some(31), root, "b", 0, 0, FLAG_DIR);
        let _l1 = raw.insert_entry(vol, Some(40), d1, "one.txt", 10, 0, 0);
        let l2 = raw.insert_entry(vol, Some(40), d2, "two.txt", 10, 0, 0);

        let index = Arc::new(RwLock::new(raw));
        let mut batch = Vec::new();
        // Delete only link one.txt via V2 record
        batch.extend(make_usn_v2_record(40, 30, USN_REASON_FILE_DELETE, 0x20, "one.txt"));
        // Create new file via V3 record
        batch.extend(make_usn_v3_record(41, 31, USN_REASON_FILE_CREATE, 0x20, "v3file.rs"));

        apply_usn_batch(&index, vol, &batch, 999);

        let idx = index.read();
        assert_eq!(idx.entries_for_frn(vol, 40), vec![l2]);
        assert!(idx.is_live(l2));
        assert_eq!(idx.name(l2), "two.txt");
        assert_eq!(idx.volumes[0].next_usn, 999);
        let v3_id = idx.frn_maps[0].get(41).expect("v3 file inserted");
        assert_eq!(idx.name(v3_id), "v3file.rs");
        assert_eq!(idx.parents[v3_id as usize], d2);
    }
}
