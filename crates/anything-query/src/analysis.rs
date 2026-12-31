use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use image::imageops::FilterType;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use anything_core::arena::{fnv1a_64_ci, hash_ext_str};
use anything_core::{
    query_volume_space_bytes, FolderDeltaBatch, SearchIndex, FLAG_DELETED, FLAG_DIR, NO_PARENT,
};

use crate::exec::{collect_matching_file_ids, is_cloud_placeholder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DupeMode {
    SameSizeAndName,
    SameSizeOnly,
    FuzzyName,
    SimilarImages,
    AudioTags,
    ExactBlake3,
}

#[derive(Debug, Clone)]
pub struct CachedFolderTotals {
    /// Sorted EntryIds of indexed directories (so ~88% non-directory files take 0 bytes).
    dir_ids: Vec<u32>,
    folder_sizes: Vec<u64>,
    item_counts: Vec<u32>,
    pub total_bytes: u64,
    pub sync_revision: u64,
}

impl CachedFolderTotals {
    #[inline]
    pub fn folder_size(&self, entry_id: u32) -> u64 {
        self.dir_ids
            .binary_search(&entry_id)
            .map(|pos| self.folder_sizes[pos])
            .unwrap_or(0)
    }

    #[inline]
    pub fn item_count(&self, entry_id: u32) -> u32 {
        self.dir_ids
            .binary_search(&entry_id)
            .map(|pos| self.item_counts[pos])
            .unwrap_or(0)
    }

    /// Applies an incremental ancestor delta batch from `SearchIndex` in O(touched folders).
    pub fn apply_deltas(&mut self, index: &SearchIndex, batch: &FolderDeltaBatch) {
        if batch.global_bytes_delta > 0 {
            self.total_bytes = self
                .total_bytes
                .saturating_add(batch.global_bytes_delta as u64);
        } else if batch.global_bytes_delta < 0 {
            self.total_bytes = self
                .total_bytes
                .saturating_sub((-batch.global_bytes_delta) as u64);
        }

        let mut inserted_new = false;
        let n = index.len();
        for (&anc_id, &(bytes_delta, items_delta)) in &batch.ancestor_deltas {
            if (anc_id as usize) >= n {
                continue;
            }
            let pos = match self.dir_ids.binary_search(&anc_id) {
                Ok(p) => p,
                Err(_) => {
                    let p = self.dir_ids.len();
                    self.dir_ids.push(anc_id);
                    self.folder_sizes.push(0);
                    self.item_counts.push(0);
                    inserted_new = true;
                    p
                }
            };
            if bytes_delta > 0 {
                self.folder_sizes[pos] =
                    self.folder_sizes[pos].saturating_add(bytes_delta as u64);
            } else if bytes_delta < 0 {
                self.folder_sizes[pos] =
                    self.folder_sizes[pos].saturating_sub((-bytes_delta) as u64);
            }
            if items_delta > 0 {
                self.item_counts[pos] = self.item_counts[pos].saturating_add(items_delta as u32);
            } else if items_delta < 0 {
                self.item_counts[pos] =
                    self.item_counts[pos].saturating_sub((-items_delta) as u32);
            }
        }
        if inserted_new {
            let mut entries: Vec<(u32, u64, u32)> = self
                .dir_ids
                .iter()
                .zip(self.folder_sizes.iter())
                .zip(self.item_counts.iter())
                .map(|((&id, &sz), &cnt)| (id, sz, cnt))
                .collect();
            entries.sort_unstable_by_key(|&(id, _, _)| id);
            self.dir_ids.clear();
            self.folder_sizes.clear();
            self.item_counts.clear();
            for (id, sz, cnt) in entries {
                self.dir_ids.push(id);
                self.folder_sizes.push(sz);
                self.item_counts.push(cnt);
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
            if let Some(primary) = index.frn_maps.get(vol_idx).and_then(|m| m.get(frn)) {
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
        let sz = if is_dir { 0 } else { index.disk_size(id) };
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
                if let Some(primary) = index.frn_maps.get(vol_idx).and_then(|m| m.get(frn)) {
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
                    .map(|&id| index.disk_size(id))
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

    let mut dir_ids = Vec::with_capacity(n / 8);
    let mut compact_sizes = Vec::with_capacity(n / 8);
    let mut compact_counts = Vec::with_capacity(n / 8);
    for idx in 0..n {
        if index.flags[idx] & (FLAG_DIR | FLAG_DELETED) == FLAG_DIR {
            dir_ids.push(idx as u32);
            compact_sizes.push(folder_sizes[idx]);
            compact_counts.push(item_counts[idx]);
        }
    }
    dir_ids.shrink_to_fit();
    compact_sizes.shrink_to_fit();
    compact_counts.shrink_to_fit();

    index.delta_log.lock().reset_at(index.revision);
    CachedFolderTotals {
        dir_ids,
        folder_sizes: compact_sizes,
        item_counts: compact_counts,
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
                        size: totals.folder_size(rid),
                        item_count: totals.item_count(rid),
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
                            totals.folder_size(cur)
                        } else {
                            index.disk_size(cur)
                        };
                        let item_count = if is_dir { totals.item_count(cur) } else { 1 };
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
            let total_size = if tidx < index.len() && (index.flags[tidx] & FLAG_DIR != 0) {
                totals.folder_size(target_id)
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
    pub size: u64,
    pub modified_unix: i64,
}

/// Stage 1 (in-memory only, zero SSD reads): finds candidate duplicate groups
/// (exact size/name buckets, normalized fuzzy filename groups, or image candidates for dHash)
/// across the index so all disk I/O runs after releasing the index read lock.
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

    if matches!(mode, DupeMode::SimilarImages | DupeMode::AudioTags) {
        const MAX_MEDIA_CANDIDATES: usize = 25_000;
        let exts: &[u32] = if matches!(mode, DupeMode::SimilarImages) {
            &[
                hash_ext_str("png"),
                hash_ext_str("jpg"),
                hash_ext_str("jpeg"),
                hash_ext_str("gif"),
                hash_ext_str("bmp"),
                hash_ext_str("webp"),
            ]
        } else {
            &[
                hash_ext_str("mp3"),
                hash_ext_str("flac"),
                hash_ext_str("m4a"),
                hash_ext_str("ogg"),
                hash_ext_str("opus"),
                hash_ext_str("aac"),
                hash_ext_str("mp4"),
            ]
        };
        let mut media_ids: Vec<u32> = Vec::new();
        for (step, id) in ids.into_iter().enumerate() {
            if step & 4095 == 0 && cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return (Vec::new(), t0.elapsed().as_micros() as u64);
            }
            if skip_hardlinks.contains(&id) {
                continue;
            }
            let sz = index.entry_size(id);
            if sz == 0 {
                continue;
            }
            let eh = index.ext_hashes[id as usize];
            if exts.contains(&eh) {
                media_ids.push(id);
                if media_ids.len() >= MAX_MEDIA_CANDIDATES {
                    break;
                }
            }
        }
        let candidates: Vec<DupeCandidate> = media_ids
            .into_iter()
            .map(|id| DupeCandidate {
                entry_id: id,
                name: index.name(id).to_string(),
                parent_path: index.parent_path(id),
                full_path: index.full_path(id),
                size: index.entry_size(id),
                modified_unix: index.modified_unix(id),
            })
            .collect();
        let groups = if candidates.len() >= 2 {
            vec![(0, candidates)]
        } else {
            Vec::new()
        };
        return (groups, t0.elapsed().as_micros() as u64);
    }

    if matches!(mode, DupeMode::FuzzyName) {
        let mut buckets: FxHashMap<u64, Vec<u32>> = FxHashMap::default();
        for (step, id) in ids.into_iter().enumerate() {
            if step & 4095 == 0 && cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return (Vec::new(), t0.elapsed().as_micros() as u64);
            }
            if skip_hardlinks.contains(&id) {
                continue;
            }
            if let Some(stem_hash) = fuzzy_stem_signature(index.name(id)) {
                buckets.entry(stem_hash).or_default().push(id);
            }
        }
        let mut candidate_groups: Vec<(u64, Vec<u32>)> = buckets
            .into_values()
            .filter(|v| v.len() >= 2)
            .map(|v| {
                let mut total = 0u64;
                let mut max_sz = 0u64;
                for &id in &v {
                    let s = index.entry_size(id);
                    total = total.saturating_add(s);
                    max_sz = max_sz.max(s);
                }
                let wasted = total.saturating_sub(max_sz);
                (wasted, v)
            })
            .collect();
        candidate_groups.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.len().cmp(&a.1.len())));
        if max_groups > 0 {
            candidate_groups.truncate(max_groups);
        }
        let materialized = candidate_groups
            .into_iter()
            .map(|(_, mut group_ids)| {
                group_ids.sort_unstable_by(|a, b| {
                    index.entry_size(*b).cmp(&index.entry_size(*a))
                });
                let max_sz = group_ids
                    .first()
                    .map(|&id| index.entry_size(id))
                    .unwrap_or(0);
                let items = group_ids
                    .into_iter()
                    .map(|id| DupeCandidate {
                        entry_id: id,
                        name: index.name(id).to_string(),
                        parent_path: index.parent_path(id),
                        full_path: index.full_path(id),
                        size: index.entry_size(id),
                        modified_unix: index.modified_unix(id),
                    })
                    .collect();
                (max_sz, items)
            })
            .collect();
        return (materialized, t0.elapsed().as_micros() as u64);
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
        let sz = index.entry_size(id);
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
                    size: index.entry_size(id),
                    modified_unix: index.modified_unix(id),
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
    let max_bytes = if max_hash_mb == 0 {
        u64::MAX
    } else {
        max_hash_mb.saturating_mul(1024 * 1024)
    };

    if matches!(mode, DupeMode::SimilarImages) {
        let all_imgs: Vec<DupeCandidate> = candidates
            .into_iter()
            .flat_map(|(_, items)| items)
            .filter(|c| c.size <= max_bytes)
            .collect();
        groups = cluster_similar_images(all_imgs, max_groups, cancel);
    } else if matches!(mode, DupeMode::AudioTags) {
        let all_audio: Vec<DupeCandidate> = candidates
            .into_iter()
            .flat_map(|(_, items)| items)
            .filter(|c| c.size <= max_bytes)
            .collect();
        groups = cluster_audio_tags(all_audio, max_groups, cancel);
    } else if matches!(mode, DupeMode::FuzzyName) {
        for (sz, items) in candidates {
            let total: u64 = items.iter().map(|i| i.size).sum();
            let wasted = total.saturating_sub(sz);
            groups.push(DuplicateGroup {
                size: sz,
                wasted_bytes: wasted,
                hash_hex: Some("fuzzy-name".into()),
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
    } else if !matches!(mode, DupeMode::ExactBlake3) {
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

/// Normalizes a filename stem into canonical tokens while ignoring copy/numbered suffixes
/// like `photo (1).jpg`, `report - Copy.docx`, `banner_v2.png` -> comparable stem key.
fn fuzzy_stem_signature(name: &str) -> Option<u64> {
    let stem = match name.rfind('.') {
        Some(idx) if idx > 0 => &name[..idx],
        _ => name,
    };
    let lower = stem.to_ascii_lowercase();
    let mut tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    while let Some(&last) = tokens.last() {
        let is_copy_noise = matches!(last, "copy" | "edited" | "final" | "backup" | "dup")
            || (last.len() <= 3 && last.bytes().all(|b| b.is_ascii_digit()));
        if tokens.len() > 1 && is_copy_noise {
            tokens.pop();
        } else {
            break;
        }
    }
    let joined_len: usize = tokens.iter().map(|t| t.len()).sum();
    if joined_len < 3 {
        return None;
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for tok in tokens {
        for b in tok.bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= b'|' as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some(hash)
}

/// Computes a 64-bit perceptual difference hash (`dHash`: 9x8 luminance horizontal gradient).
pub fn compute_image_dhash(path: &Path) -> Option<u64> {
    if is_cloud_placeholder(path) {
        return None;
    }
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let img = reader.decode().ok()?;
    let gray = img.resize_exact(9, 8, FilterType::Triangle).into_luma8();
    let mut hash = 0u64;
    for y in 0..8u32 {
        for x in 0..8u32 {
            let left = gray.get_pixel(x, y).0[0];
            let right = gray.get_pixel(x + 1, y).0[0];
            if left > right {
                hash |= 1u64 << (y * 8 + x);
            }
        }
    }
    Some(hash)
}

fn cluster_similar_images(
    items: Vec<DupeCandidate>,
    max_groups: usize,
    cancel: Option<&AtomicBool>,
) -> Vec<DuplicateGroup> {
    const MAX_HAMMING_DIST: u32 = 6;
    if items.len() < 2 {
        return Vec::new();
    }

    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build();
    let hashes: Vec<Option<u64>> = match &pool {
        Ok(p) => p.install(|| {
            items
                .par_iter()
                .map(|c| {
                    if cancel.map(|f| f.load(Ordering::Relaxed)).unwrap_or(false) {
                        return None;
                    }
                    compute_image_dhash(&c.full_path)
                })
                .collect()
        }),
        Err(_) => items
            .iter()
            .map(|c| compute_image_dhash(&c.full_path))
            .collect(),
    };

    let valid: Vec<(usize, u64)> = hashes
        .into_iter()
        .enumerate()
        .filter_map(|(i, h)| h.map(|v| (i, v)))
        .collect();
    if valid.len() < 2 {
        return Vec::new();
    }

    // Pigeonhole LSH over 7 non-overlapping chunks covering 64 bits:
    // Hamming distance <= 6 guarantees >= 1 exact matching band chunk!
    const BAND_SHIFTS: [u32; 7] = [0, 9, 18, 27, 36, 45, 54];
    const BAND_MASKS: [u64; 7] = [0x1ff, 0x1ff, 0x1ff, 0x1ff, 0x1ff, 0x1ff, 0x3ff];
    let mut parent: Vec<usize> = (0..valid.len()).collect();

    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    fn union(p: &mut [usize], a: usize, b: usize) {
        let ra = find(p, a);
        let rb = find(p, b);
        if ra != rb {
            p[rb] = ra;
        }
    }

    for band in 0..7 {
        if cancel.map(|f| f.load(Ordering::Relaxed)).unwrap_or(false) {
            break;
        }
        let mut buckets: FxHashMap<u16, Vec<usize>> = FxHashMap::default();
        for (vi, &(_, h)) in valid.iter().enumerate() {
            let key = ((h >> BAND_SHIFTS[band]) & BAND_MASKS[band]) as u16;
            buckets.entry(key).or_default().push(vi);
        }
        for idxs in buckets.into_values() {
            if idxs.len() < 2 || idxs.len() > 256 {
                continue;
            }
            for i in 0..idxs.len() {
                let a = idxs[i];
                let ha = valid[a].1;
                for &b in &idxs[i + 1..] {
                    let hb = valid[b].1;
                    if (ha ^ hb).count_ones() <= MAX_HAMMING_DIST {
                        union(&mut parent, a, b);
                    }
                }
            }
        }
    }

    let mut clusters: FxHashMap<usize, Vec<(usize, u64)>> = FxHashMap::default();
    for (vi, &(item_idx, h)) in valid.iter().enumerate() {
        let root = find(&mut parent, vi);
        clusters.entry(root).or_default().push((item_idx, h));
    }

    let mut groups: Vec<DuplicateGroup> = clusters
        .into_values()
        .filter(|c| c.len() >= 2)
        .map(|mut c| {
            c.sort_unstable_by(|a, b| items[b.0].size.cmp(&items[a.0].size));
            let total: u64 = c.iter().map(|&(idx, _)| items[idx].size).sum();
            let largest = items[c[0].0].size;
            let rep_hash = c[0].1;
            DuplicateGroup {
                size: largest,
                wasted_bytes: total.saturating_sub(largest),
                hash_hex: Some(format!("dhash:{rep_hash:016x}")),
                items: c
                    .into_iter()
                    .map(|(idx, _)| DuplicateItem {
                        entry_id: items[idx].entry_id,
                        name: items[idx].name.clone(),
                        parent_path: items[idx].parent_path.clone(),
                        modified_unix: items[idx].modified_unix,
                    })
                    .collect(),
            }
        })
        .collect();

    groups.sort_unstable_by(|a, b| b.wasted_bytes.cmp(&a.wasted_bytes));
    if max_groups > 0 {
        groups.truncate(max_groups);
    }
    groups
}

fn cluster_audio_tags(
    items: Vec<DupeCandidate>,
    max_groups: usize,
    cancel: Option<&AtomicBool>,
) -> Vec<DuplicateGroup> {
    if items.len() < 2 {
        return Vec::new();
    }
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build();
    let sigs: Vec<Option<(u64, String)>> = match &pool {
        Ok(p) => p.install(|| {
            items
                .par_iter()
                .map(|c| {
                    if cancel.map(|f| f.load(Ordering::Relaxed)).unwrap_or(false) {
                        return None;
                    }
                    crate::audio_tags::audio_tag_signature(&c.full_path)
                })
                .collect()
        }),
        Err(_) => items
            .iter()
            .map(|c| crate::audio_tags::audio_tag_signature(&c.full_path))
            .collect(),
    };

    let mut buckets: FxHashMap<u64, (String, Vec<usize>)> = FxHashMap::default();
    for (idx, sig_opt) in sigs.into_iter().enumerate() {
        if let Some((hash, label)) = sig_opt {
            buckets
                .entry(hash)
                .or_insert_with(|| (label, Vec::new()))
                .1
                .push(idx);
        }
    }

    let mut groups: Vec<DuplicateGroup> = buckets
        .into_values()
        .filter(|(_, idxs)| idxs.len() >= 2)
        .map(|(label, mut idxs)| {
            idxs.sort_unstable_by(|a, b| items[*b].size.cmp(&items[*a].size));
            let total: u64 = idxs.iter().map(|&i| items[i].size).sum();
            let largest = items[idxs[0]].size;
            DuplicateGroup {
                size: largest,
                wasted_bytes: total.saturating_sub(largest),
                hash_hex: Some(format!("tag:{label}")),
                items: idxs
                    .into_iter()
                    .map(|i| DuplicateItem {
                        entry_id: items[i].entry_id,
                        name: items[i].name.clone(),
                        parent_path: items[i].parent_path.clone(),
                        modified_unix: items[i].modified_unix,
                    })
                    .collect(),
            }
        })
        .collect();

    groups.sort_unstable_by(|a, b| b.wasted_bytes.cmp(&a.wasted_bytes));
    if max_groups > 0 {
        groups.truncate(max_groups);
    }
    groups
}

#[cfg(test)]
mod dupe_tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    #[test]
    fn dhash_matches_resized_and_recompressed_image() {
        let dir = std::env::temp_dir().join(format!("anything_dhash_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(256, 256, |x, y| {
            let r = ((x as f32 * 0.9 + (y as f32 * 0.25)) as u32 % 255) as u8;
            let g = (((255 - x) as f32 * 0.5 + y as f32 * 0.5) as u32 % 255) as u8;
            let b = ((y as f32 * 0.8) as u32 % 255) as u8;
            Rgb([r, g, b])
        });
        let p_png = dir.join("orig.png");
        let p_jpg = dir.join("recompressed_small.jpg");
        img.save(&p_png).unwrap();
        let resized = image::DynamicImage::ImageRgb8(img).resize_exact(128, 128, FilterType::Lanczos3);
        resized.save(&p_jpg).unwrap();

        let h1 = compute_image_dhash(&p_png).unwrap();
        let h2 = compute_image_dhash(&p_jpg).unwrap();
        let dist = (h1 ^ h2).count_ones();
        assert!(dist <= 6, "expected similar dHash <= 6, got {dist}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
