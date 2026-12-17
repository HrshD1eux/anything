use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use anything_core::arena::fnv1a_64_ci;
use anything_core::{
    query_volume_space_bytes, FolderDeltaBatch, SearchIndex, FLAG_DELETED, FLAG_DIR, NO_PARENT,
};

use crate::exec::{collect_matching_file_ids, is_cloud_placeholder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DupeMode {
    SameSizeAndName,
    SameSizeOnly,
    ExactBlake3,
}

#[derive(Debug, Clone)]
pub struct CachedFolderTotals {
    pub folder_sizes: Vec<u64>,
    pub item_counts: Vec<u32>,
    pub total_bytes: u64,
    pub sync_revision: u64,
}

impl CachedFolderTotals {
    /// Applies an incremental ancestor delta batch from `SearchIndex` in O(touched folders).
    pub fn apply_deltas(&mut self, index: &SearchIndex, batch: &FolderDeltaBatch) {
        let n = index.len();
        if self.folder_sizes.len() < n {
            self.folder_sizes.resize(n, 0);
            self.item_counts.resize(n, 0);
        }
        if batch.global_bytes_delta > 0 {
            self.total_bytes = self
                .total_bytes
                .saturating_add(batch.global_bytes_delta as u64);
        } else if batch.global_bytes_delta < 0 {
            self.total_bytes = self
                .total_bytes
                .saturating_sub((-batch.global_bytes_delta) as u64);
        }

        for (&anc_id, &(bytes_delta, items_delta)) in &batch.ancestor_deltas {
            let cidx = anc_id as usize;
            if cidx >= n {
                continue;
            }
            if bytes_delta > 0 {
                self.folder_sizes[cidx] =
                    self.folder_sizes[cidx].saturating_add(bytes_delta as u64);
            } else if bytes_delta < 0 {
                self.folder_sizes[cidx] =
                    self.folder_sizes[cidx].saturating_sub((-bytes_delta) as u64);
            }
            if items_delta > 0 {
                self.item_counts[cidx] = self.item_counts[cidx].saturating_add(items_delta as u32);
            } else if items_delta < 0 {
                self.item_counts[cidx] =
                    self.item_counts[cidx].saturating_sub((-items_delta) as u32);
            }
        }
        self.sync_revision = index.revision;
    }
}

#[derive(Debug, Clone)]
pub struct DiskUsageEntry {
    pub entry_id: u32,
    pub name: String,
    pub full_path: String,
    pub size: u64,
    pub item_count: u32,
    pub is_dir: bool,
    pub is_volume_root: bool,
    pub volume_total_bytes: u64,
    pub volume_free_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct DiskUsageOutput {
    pub current_entry_id: Option<u32>,
    pub current_path: String,
    pub parent_entry_id: Option<u32>,
    pub total_size: u64,
    pub elapsed_us: u64,
    pub items: Vec<DiskUsageEntry>,
}

/// Computes recursive physical on-disk byte totals for every directory in `SearchIndex`,
/// deduplicating NTFS hardlinks across shared ancestor directories (e.g. `WinSxS`).
pub fn compute_all_folder_totals(index: &SearchIndex) -> CachedFolderTotals {
    let n = index.len();
    let mut folder_sizes = vec![0u64; n];
    let mut item_counts = vec![0u32; n];
    let mut total_bytes = 0u64;

    let mut multi_link_ids: FxHashSet<u32> = FxHashSet::default();
    for (vol_idx, map) in index.extra_hardlinks.iter().enumerate() {
        for (&frn, extras) in map {
            if extras.is_empty() {
                continue;
            }
            if let Some(&primary) = index.frn_maps.get(vol_idx).and_then(|m| m.get(&frn)) {
                multi_link_ids.insert(primary);
            }
            for &id in extras {
                multi_link_ids.insert(id);
            }
        }
    }

    for idx in 0..n {
        let flags = index.flags[idx];
        if flags & FLAG_DELETED != 0 {
            continue;
        }
        let id = idx as u32;
        if multi_link_ids.contains(&id) {
            continue;
        }
        let is_dir = flags & FLAG_DIR != 0;
        let sz = if is_dir { 0 } else { index.disk_sizes[idx] };
        total_bytes = total_bytes.saturating_add(sz);

        let mut cur = index.parents[idx];
        let mut guard = 0u32;
        while cur != NO_PARENT && guard < 256 {
            let cidx = cur as usize;
            if cidx >= n || (index.flags[cidx] & FLAG_DELETED != 0) {
                break;
            }
            folder_sizes[cidx] = folder_sizes[cidx].saturating_add(sz);
            item_counts[cidx] = item_counts[cidx].saturating_add(1);
            cur = index.parents[cidx];
            guard += 1;
        }
    }

    if !multi_link_ids.is_empty() {
        let mut live_ids: Vec<u32> = Vec::with_capacity(8);
        let mut ancestors: Vec<u32> = Vec::with_capacity(32);
        for (vol_idx, map) in index.extra_hardlinks.iter().enumerate() {
            for (&frn, extras) in map {
                if extras.is_empty() {
                    continue;
                }
                live_ids.clear();
                if let Some(&primary) = index.frn_maps.get(vol_idx).and_then(|m| m.get(&frn)) {
                    if index.is_live(primary) {
                        live_ids.push(primary);
                    }
                }
                for &id in extras {
                    if index.is_live(id) {
                        live_ids.push(id);
                    }
                }
                if live_ids.is_empty() {
                    continue;
                }

                let sz = live_ids
                    .iter()
                    .filter(|&&id| index.flags[id as usize] & FLAG_DIR == 0)
                    .map(|&id| index.disk_sizes[id as usize])
                    .max()
                    .unwrap_or(0);
                total_bytes = total_bytes.saturating_add(sz);

                ancestors.clear();
                for &id in &live_ids {
                    let mut cur = index.parents[id as usize];
                    let mut guard = 0u32;
                    while cur != NO_PARENT && guard < 256 {
                        let cidx = cur as usize;
                        if cidx >= n || (index.flags[cidx] & FLAG_DELETED != 0) {
                            break;
                        }
                        ancestors.push(cur);
                        cur = index.parents[cidx];
                        guard += 1;
                    }
                }
                ancestors.sort_unstable();
                ancestors.dedup();
                for &anc in &ancestors {
                    let aidx = anc as usize;
                    folder_sizes[aidx] = folder_sizes[aidx].saturating_add(sz);
                    item_counts[aidx] = item_counts[aidx].saturating_add(1);
                }
            }
        }
    }

    index.delta_log.lock().reset_at(index.revision);
    CachedFolderTotals {
        folder_sizes,
        item_counts,
        total_bytes,
        sync_revision: index.revision,
    }
}

/// Lists immediate children of `target_entry_id` (or all volume roots if `None`) in O(children) time
/// using the index's intrusive `first_child` / `next_sibling` links, sorted descending by size.
pub fn query_disk_usage(
    index: &SearchIndex,
    totals: &CachedFolderTotals,
    target_entry_id: Option<u32>,
    limit: usize,
) -> DiskUsageOutput {
    let t0 = Instant::now();
    let mut items = Vec::new();

    match target_entry_id {
        None => {
            for vol in &index.volumes {
                let rid = vol.root_entry_id;
                let ridx = rid as usize;
                if ridx < index.len() && index.is_live(rid) {
                    let (volume_total_bytes, volume_free_bytes) =
                        query_volume_space_bytes(&vol.root_label).unwrap_or((0, 0));
                    items.push(DiskUsageEntry {
                        entry_id: rid,
                        name: vol.root_label.clone(),
                        full_path: vol.root_label.clone(),
                        size: totals.folder_sizes[ridx],
                        item_count: totals.item_counts[ridx],
                        is_dir: true,
                        is_volume_root: true,
                        volume_total_bytes,
                        volume_free_bytes,
                    });
                }
            }
            items.sort_unstable_by(|a, b| {
                let used_a = a.volume_total_bytes.saturating_sub(a.volume_free_bytes);
                let used_b = b.volume_total_bytes.saturating_sub(b.volume_free_bytes);
                used_b.max(b.size).cmp(&used_a.max(a.size))
            });
            let total_size = items.iter().map(|i| i.size).sum();
            DiskUsageOutput {
                current_entry_id: None,
                current_path: "All Volumes".into(),
                parent_entry_id: None,
                total_size,
                elapsed_us: t0.elapsed().as_micros() as u64,
                items,
            }
        }
        Some(target_id) => {
            let tidx = target_id as usize;
            let parent_entry_id = if tidx < index.len() && index.parents[tidx] != NO_PARENT {
                Some(index.parents[tidx])
            } else {
                None
            };
            let current_path = if tidx < index.len() {
                index.full_path(target_id).to_string_lossy().into_owned()
            } else {
                String::new()
            };

            if tidx < index.first_child.len() {
                let mut cur = index.first_child[tidx];
                while cur != NO_PARENT {
                    let cidx = cur as usize;
                    if cidx < index.len() && (index.flags[cidx] & FLAG_DELETED == 0) {
                        let is_dir = index.flags[cidx] & FLAG_DIR != 0;
                        let size = if is_dir {
                            totals.folder_sizes[cidx]
                        } else {
                            index.disk_sizes[cidx]
                        };
                        let item_count = if is_dir { totals.item_counts[cidx] } else { 1 };
                        items.push(DiskUsageEntry {
                            entry_id: cur,
                            name: index.name(cur).to_string(),
                            full_path: index.full_path(cur).to_string_lossy().into_owned(),
                            size,
                            item_count,
                            is_dir,
                            is_volume_root: false,
                            volume_total_bytes: 0,
                            volume_free_bytes: 0,
                        });
                    }
                    cur = index.next_sibling[cidx];
                }
            }

            items.sort_unstable_by(|a, b| b.size.cmp(&a.size));
            items.truncate(limit);
            let total_size = if tidx < totals.folder_sizes.len() {
                totals.folder_sizes[tidx]
            } else {
                items.iter().map(|i| i.size).sum()
            };

            DiskUsageOutput {
                current_entry_id: Some(target_id),
                current_path,
                parent_entry_id,
                total_size,
                elapsed_us: t0.elapsed().as_micros() as u64,
                items,
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DuplicateItem {
    pub entry_id: u32,
    pub name: String,
    pub parent_path: String,
    pub modified_unix: i64,
}

#[derive(Debug, Clone)]
pub struct DuplicateGroup {
    pub size: u64,
    pub wasted_bytes: u64,
    pub hash_hex: Option<String>,
    pub items: Vec<DuplicateItem>,
}

#[derive(Debug, Clone)]
pub struct DuplicateOutput {
    pub total_groups: usize,
    pub total_wasted_bytes: u64,
    pub elapsed_us: u64,
    pub groups: Vec<DuplicateGroup>,
}

#[derive(Clone)]
pub struct DupeCandidate {
    pub entry_id: u32,
    pub name: String,
    pub parent_path: String,
    pub full_path: PathBuf,
    pub modified_unix: i64,
}

/// Stage 1 (in-memory only, zero SSD reads): finds same-size (and optional name-hash)
/// duplicate candidate groups across the index.
pub fn collect_duplicate_size_candidates(
    index: &SearchIndex,
    query: &str,
    excludes: &[String],
    max_groups: usize,
    mode: DupeMode,
    cancel: Option<&AtomicBool>,
) -> (Vec<(u64, Vec<DupeCandidate>)>, u64) {
    let t0 = Instant::now();
    let Some(ids) = collect_matching_file_ids(index, query, excludes, cancel) else {
        return (Vec::new(), t0.elapsed().as_micros() as u64);
    };

    let mut skip_hardlinks: FxHashSet<u32> = FxHashSet::default();
    for map in &index.extra_hardlinks {
        for extras in map.values() {
            skip_hardlinks.extend(extras.iter().copied());
        }
    }

    let require_same_name = matches!(mode, DupeMode::SameSizeAndName);
    let mut buckets: FxHashMap<(u64, u64), Vec<u32>> = FxHashMap::default();
    for (step, id) in ids.into_iter().enumerate() {
        if step & 4095 == 0 && cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return (Vec::new(), t0.elapsed().as_micros() as u64);
        }
        if skip_hardlinks.contains(&id) {
            continue;
        }
        let sz = index.sizes[id as usize];
        let name_key = if require_same_name {
            fnv1a_64_ci(index.name(id))
        } else {
            0
        };
        buckets.entry((sz, name_key)).or_default().push(id);
    }

    let mut candidate_groups: Vec<(u64, Vec<u32>)> = buckets
        .into_iter()
        .filter(|(_, v)| v.len() >= 2)
        .map(|((sz, _), v)| (sz, v))
        .collect();

    candidate_groups.sort_unstable_by(|a, b| {
        let wa = a.0.saturating_mul(a.1.len() as u64 - 1);
        let wb = b.0.saturating_mul(b.1.len() as u64 - 1);
        wb.cmp(&wa)
    });
    if max_groups > 0 {
        candidate_groups.truncate(max_groups);
    }

    let materialized = candidate_groups
        .into_iter()
        .map(|(sz, group_ids)| {
            let items = group_ids
                .into_iter()
                .map(|id| DupeCandidate {
                    entry_id: id,
                    name: index.name(id).to_string(),
                    parent_path: index.parent_path(id),
                    full_path: index.full_path(id),
                    modified_unix: index.modified[id as usize],
                })
                .collect();
            (sz, items)
        })
        .collect();

    (materialized, t0.elapsed().as_micros() as u64)
}

/// Stage 2 (runs WITHOUT holding `SearchIndex` lock): optionally verifies candidate groups
/// with a gentle 2-thread BLAKE3 prefix+full hash pass while skipping cloud placeholders.
pub fn finalize_duplicates(
    candidates: Vec<(u64, Vec<DupeCandidate>)>,
    mode: DupeMode,
    max_groups: usize,
    max_hash_mb: u64,
    scan_elapsed_us: u64,
    cancel: Option<&AtomicBool>,
) -> DuplicateOutput {
    let t0 = Instant::now();
    let mut groups: Vec<DuplicateGroup> = Vec::new();
    let verify_hash = matches!(mode, DupeMode::ExactBlake3);
    let max_bytes = if max_hash_mb == 0 {
        u64::MAX
    } else {
        max_hash_mb.saturating_mul(1024 * 1024)
    };

    if !verify_hash {
        for (sz, items) in candidates {
            let wasted = sz.saturating_mul(items.len() as u64 - 1);
            groups.push(DuplicateGroup {
                size: sz,
                wasted_bytes: wasted,
                hash_hex: None,
                items: items
                    .into_iter()
                    .map(|c| DuplicateItem {
                        entry_id: c.entry_id,
                        name: c.name,
                        parent_path: c.parent_path,
                        modified_unix: c.modified_unix,
                    })
                    .collect(),
            });
        }
    } else {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build();
        for (sz, items) in candidates {
            if sz > max_bytes {
                continue;
            }
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                break;
            }

            let prefix_res: Vec<(usize, Option<[u8; 32]>)> = match &pool {
                Ok(p) => p.install(|| {
                    items
                        .par_iter()
                        .enumerate()
                        .map(|(i, c)| {
                            if cancel.map(|flg| flg.load(Ordering::Relaxed)).unwrap_or(false) {
                                return (i, None);
                            }
                            (i, blake3_prefix_hash(&c.full_path))
                        })
                        .collect()
                }),
                Err(_) => items
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i, blake3_prefix_hash(&c.full_path)))
                    .collect(),
            };

            let mut by_prefix: FxHashMap<[u8; 32], Vec<usize>> = FxHashMap::default();
            for (i, h_opt) in prefix_res {
                if let Some(h) = h_opt {
                    by_prefix.entry(h).or_default().push(i);
                }
            }

            for (_, idxs) in by_prefix.into_iter().filter(|(_, v)| v.len() >= 2) {
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    break;
                }
                let full_res: Vec<(usize, Option<[u8; 32]>)> = match &pool {
                    Ok(p) => p.install(|| {
                        idxs.par_iter()
                            .map(|&i| {
                                if cancel.map(|flg| flg.load(Ordering::Relaxed)).unwrap_or(false) {
                                    return (i, None);
                                }
                                (i, blake3_full_hash(&items[i].full_path))
                            })
                            .collect()
                    }),
                    Err(_) => idxs
                        .iter()
                        .map(|&i| (i, blake3_full_hash(&items[i].full_path)))
                        .collect(),
                };

                let mut by_full: FxHashMap<[u8; 32], Vec<usize>> = FxHashMap::default();
                for (i, h_opt) in full_res {
                    if let Some(h) = h_opt {
                        by_full.entry(h).or_default().push(i);
                    }
                }

                for (digest, exact_idxs) in by_full.into_iter().filter(|(_, v)| v.len() >= 2) {
                    let wasted = sz.saturating_mul(exact_idxs.len() as u64 - 1);
                    let dup_items = exact_idxs
                        .into_iter()
                        .map(|i| DuplicateItem {
                            entry_id: items[i].entry_id,
                            name: items[i].name.clone(),
                            parent_path: items[i].parent_path.clone(),
                            modified_unix: items[i].modified_unix,
                        })
                        .collect();
                    groups.push(DuplicateGroup {
                        size: sz,
                        wasted_bytes: wasted,
                        hash_hex: Some(hex_encode_short(&digest)),
                        items: dup_items,
                    });
                }
            }

            if max_groups > 0 && groups.len() >= max_groups {
                break;
            }
        }
        groups.sort_unstable_by(|a, b| b.wasted_bytes.cmp(&a.wasted_bytes));
        if max_groups > 0 {
            groups.truncate(max_groups);
        }
    }

    let total_wasted_bytes = groups.iter().map(|g| g.wasted_bytes).sum();
    let total_groups = groups.len();
    DuplicateOutput {
        total_groups,
        total_wasted_bytes,
        elapsed_us: scan_elapsed_us + t0.elapsed().as_micros() as u64,
        groups,
    }
}

pub fn find_duplicates(
    index: &SearchIndex,
    query: &str,
    excludes: &[String],
    mode: DupeMode,
    max_groups: usize,
    max_hash_mb: u64,
    cancel: Option<&AtomicBool>,
) -> DuplicateOutput {
    let scan_cap = if matches!(mode, DupeMode::ExactBlake3) {
        max_groups.saturating_mul(2).min(1000)
    } else {
        max_groups
    };
    let (candidates, us) =
        collect_duplicate_size_candidates(index, query, excludes, scan_cap, mode, cancel);
    finalize_duplicates(candidates, mode, max_groups, max_hash_mb, us, cancel)
}

fn blake3_prefix_hash(path: &Path) -> Option<[u8; 32]> {
    if is_cloud_placeholder(path) {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let mut buf = [0u8; 64 * 1024];
    let n = f.read(&mut buf).ok()?;
    Some(*blake3::hash(&buf[..n]).as_bytes())
}

fn blake3_full_hash(path: &Path) -> Option<[u8; 32]> {
    if is_cloud_placeholder(path) {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(*hasher.finalize().as_bytes())
}

fn hex_encode_short(digest: &[u8; 32]) -> String {
    let mut s = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}
