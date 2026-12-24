use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rkyv::{Archive, Deserialize, Serialize};
use rustc_hash::FxHashMap;

use crate::arena::StringArena;
use crate::index::{FolderDeltaBatch, FolderDeltaLog, FrnTable, SearchIndex, VolumeInfo};

const SNAPSHOT_MAGIC: &[u8; 8] = b"ANYIDX07";

#[derive(Archive, Serialize, Deserialize)]
struct IndexSnapshot {
    volumes: Vec<VolumeInfo>,
    names: StringArena,
    name_offsets: Vec<u32>,
    name_lens: Vec<u16>,
    parents: Vec<u32>,
    first_child: Vec<u32>,
    next_sibling: Vec<u32>,
    sizes_lo: Vec<u32>,
    large_size_pairs: Vec<(u32, u64)>,
    disk_override_pairs: Vec<(u32, u64)>,
    modified: Vec<u32>,
    flags: Vec<u8>,
    volume_ids: Vec<u16>,
    ext_hashes: Vec<u32>,
    frn_pairs: Vec<Vec<(u64, u32)>>,
    extra_hardlink_pairs: Vec<Vec<(u64, Vec<u32>)>>,
    free_list: Vec<u32>,
    deferred_free: Vec<(u16, u32)>,
    live_count: u64,
}

/// Persists a `SearchIndex` snapshot to disk using rkyv.
pub fn save_snapshot(index: &SearchIndex, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let frn_pairs = index
        .frn_maps
        .iter()
        .map(|m| m.iter().collect())
        .collect();

    let extra_hardlink_pairs = index
        .extra_hardlinks
        .iter()
        .map(|m| m.iter().map(|(&k, v)| (k, v.clone())).collect())
        .collect();

    let large_size_pairs = index
        .large_size_overrides
        .iter()
        .map(|(&k, &v)| (k, v))
        .collect();

    let disk_override_pairs = index
        .disk_size_overrides
        .iter()
        .map(|(&k, &v)| (k, v))
        .collect();

    let snapshot = IndexSnapshot {
        volumes: index.volumes.clone(),
        names: index.names.clone(),
        name_offsets: index.name_offsets.clone(),
        name_lens: index.name_lens.clone(),
        parents: index.parents.clone(),
        first_child: index.first_child.clone(),
        next_sibling: index.next_sibling.clone(),
        sizes_lo: index.sizes_lo.clone(),
        large_size_pairs,
        disk_override_pairs,
        modified: index.modified.clone(),
        flags: index.flags.clone(),
        volume_ids: index.volume_ids.clone(),
        ext_hashes: index.ext_hashes.clone(),
        frn_pairs,
        extra_hardlink_pairs,
        free_list: index.free_list.clone(),
        deferred_free: index.deferred_free.clone(),
        live_count: index.live_count as u64,
    };

    let bytes = rkyv::to_bytes::<rkyv::rancor::Error>(&snapshot)
        .map_err(|e| anyhow::anyhow!("rkyv serialize failed: {e}"))?;

    let tmp_path = path.with_extension("tmp");
    {
        let file = File::create(&tmp_path)
            .with_context(|| format!("failed to create snapshot {}", tmp_path.display()))?;
        let mut writer = BufWriter::new(file);
        writer.write_all(SNAPSHOT_MAGIC)?;
        writer.write_all(&bytes)?;
        writer.flush()?;
    }
    std::fs::rename(&tmp_path, path)
        .with_context(|| format!("failed to finalize snapshot {}", path.display()))?;
    Ok(())
}

/// Loads a persisted `SearchIndex` snapshot from disk.
pub fn load_snapshot(path: &Path) -> Result<SearchIndex> {
    let file = File::open(path)
        .with_context(|| format!("failed to open snapshot {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut magic = [0u8; 8];
    reader.read_exact(&mut magic)?;
    if &magic != SNAPSHOT_MAGIC {
        anyhow::bail!("snapshot header mismatch");
    }
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf)?;

    let snapshot = rkyv::from_bytes::<IndexSnapshot, rkyv::rancor::Error>(&buf)
        .map_err(|e| anyhow::anyhow!("rkyv deserialize failed: {e}"))?;

    let frn_maps = snapshot
        .frn_pairs
        .into_iter()
        .map(|pairs| {
            let mut tbl = FrnTable::default();
            for (k, v) in pairs {
                tbl.insert(k, v);
            }
            tbl
        })
        .collect();

    let extra_hardlinks = snapshot
        .extra_hardlink_pairs
        .into_iter()
        .map(|pairs| pairs.into_iter().collect::<FxHashMap<u64, Vec<u32>>>())
        .collect();

    let large_size_overrides: FxHashMap<u32, u64> =
        snapshot.large_size_pairs.into_iter().collect();

    let disk_size_overrides: FxHashMap<u32, u64> =
        snapshot.disk_override_pairs.into_iter().collect();

    let mut idx = SearchIndex {
        volumes: snapshot.volumes,
        names: snapshot.names,
        name_offsets: snapshot.name_offsets,
        name_lens: snapshot.name_lens,
        parents: snapshot.parents,
        first_child: snapshot.first_child,
        next_sibling: snapshot.next_sibling,
        sizes_lo: snapshot.sizes_lo,
        large_size_overrides,
        disk_size_overrides,
        modified: snapshot.modified,
        flags: snapshot.flags,
        volume_ids: snapshot.volume_ids,
        ext_hashes: snapshot.ext_hashes,
        frn_maps,
        extra_hardlinks,
        free_list: snapshot.free_list,
        deferred_free: snapshot.deferred_free,
        live_count: snapshot.live_count as usize,
        dead_name_bytes: 0,
        revision: 1,
        delta_log: Mutex::new(FolderDeltaLog {
            needs_full_rebuild: true,
            base_revision: 0,
            batch: FolderDeltaBatch::default(),
        }),
        exclude_cache: Mutex::new(None),
    };
    idx.shrink_to_fit();
    Ok(idx)
}
