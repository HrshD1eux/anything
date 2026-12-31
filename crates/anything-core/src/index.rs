use std::path::PathBuf;

use parking_lot::Mutex;
use rkyv::{Archive, Deserialize, Serialize};
use rustc_hash::FxHashMap;

use crate::arena::{hash_extension, StringArena};

pub const NO_PARENT: u32 = u32::MAX;

pub const FLAG_DIR: u8 = 1 << 0;
pub const FLAG_HIDDEN: u8 = 1 << 1;
pub const FLAG_SYSTEM: u8 = 1 << 2;
pub const FLAG_DELETED: u8 = 1 << 3;
/// Set when physical allocated bytes (`disk_size`) differ from logical `size` (sparse/compressed/cloud files).
pub const FLAG_DISK_OVERRIDE: u8 = 1 << 4;
/// Set when logical `size` exceeds `u32::MAX` (>= 4 GiB) and lives in `large_size_overrides`.
pub const FLAG_LARGE_SIZE: u8 = 1 << 5;

/// Dense-paged FRN lookup table mapping sequential 48-bit NTFS record indices (`< 64M`)
/// in ~4 B/entry instead of ~16–24 B/entry `FxHashMap` buckets, with a fallback map for high FRNs.
#[derive(Debug, Default, Clone)]
pub struct FrnTable {
    pages: Vec<Vec<u32>>,
    overflow: FxHashMap<u64, u32>,
}

impl FrnTable {
    const PAGE_SHIFT: usize = 12;
    const PAGE_SIZE: usize = 1 << Self::PAGE_SHIFT;
    const PAGE_MASK: usize = Self::PAGE_SIZE - 1;
    const MAX_PAGED_FRN: u64 = 64_000_000;
    const EMPTY: u32 = u32::MAX;

    #[inline]
    pub fn get(&self, frn: u64) -> Option<u32> {
        if frn < Self::MAX_PAGED_FRN {
            let page_idx = (frn as usize) >> Self::PAGE_SHIFT;
            let slot_idx = (frn as usize) & Self::PAGE_MASK;
            let page = self.pages.get(page_idx)?;
            if page.is_empty() {
                return None;
            }
            let val = page[slot_idx];
            (val != Self::EMPTY).then_some(val)
        } else {
            self.overflow.get(&frn).copied()
        }
    }

    #[inline]
    pub fn contains_key(&self, frn: u64) -> bool {
        self.get(frn).is_some()
    }

    #[inline]
    pub fn insert(&mut self, frn: u64, entry_id: u32) -> Option<u32> {
        if frn < Self::MAX_PAGED_FRN {
            let page_idx = (frn as usize) >> Self::PAGE_SHIFT;
            let slot_idx = (frn as usize) & Self::PAGE_MASK;
            if page_idx >= self.pages.len() {
                self.pages.resize_with(page_idx + 1, Vec::new);
            }
            let page = &mut self.pages[page_idx];
            if page.is_empty() {
                *page = vec![Self::EMPTY; Self::PAGE_SIZE];
            }
            let prev = page[slot_idx];
            page[slot_idx] = entry_id;
            (prev != Self::EMPTY).then_some(prev)
        } else {
            self.overflow.insert(frn, entry_id)
        }
    }

    #[inline]
    pub fn remove(&mut self, frn: u64) -> Option<u32> {
        if frn < Self::MAX_PAGED_FRN {
            let page_idx = (frn as usize) >> Self::PAGE_SHIFT;
            let slot_idx = (frn as usize) & Self::PAGE_MASK;
            let page = self.pages.get_mut(page_idx)?;
            if page.is_empty() {
                return None;
            }
            let prev = page[slot_idx];
            page[slot_idx] = Self::EMPTY;
            (prev != Self::EMPTY).then_some(prev)
        } else {
            self.overflow.remove(&frn)
        }
    }

    pub fn clear(&mut self) {
        self.pages.clear();
        self.overflow.clear();
    }

    pub fn shrink_to_fit(&mut self) {
        for page in &mut self.pages {
            if !page.is_empty() && page.iter().all(|&v| v == Self::EMPTY) {
                *page = Vec::new();
            } else {
                page.shrink_to_fit();
            }
        }
        while self.pages.last().is_some_and(|p| p.is_empty()) {
            self.pages.pop();
        }
        self.pages.shrink_to_fit();
        self.overflow.shrink_to_fit();
    }

    pub fn retain<F: FnMut(u64, u32) -> bool>(&mut self, mut keep: F) {
        for (page_idx, page) in self.pages.iter_mut().enumerate() {
            if page.is_empty() {
                continue;
            }
            let base = (page_idx as u64) << Self::PAGE_SHIFT;
            for (slot_idx, slot) in page.iter_mut().enumerate() {
                let eid = *slot;
                if eid != Self::EMPTY && !keep(base | slot_idx as u64, eid) {
                    *slot = Self::EMPTY;
                }
            }
        }
        self.overflow.retain(|&frn, &mut eid| keep(frn, eid));
    }

    pub fn iter(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        let paged = self.pages.iter().enumerate().flat_map(|(page_idx, page)| {
            let base = (page_idx as u64) << Self::PAGE_SHIFT;
            page.iter()
                .enumerate()
                .filter_map(move |(slot_idx, &eid)| {
                    (eid != Self::EMPTY).then_some((base | slot_idx as u64, eid))
                })
        });
        let over = self.overflow.iter().map(|(&frn, &eid)| (frn, eid));
        paged.chain(over)
    }

    pub fn allocated_bytes(&self) -> usize {
        self.pages.capacity() * std::mem::size_of::<Vec<u32>>()
            + self.pages.iter().map(|p| p.capacity() * 4).sum::<usize>()
            + self.overflow.capacity() * 16
    }

    pub fn shift_entry_ids(&mut self, delta: u32) {
        if delta == 0 {
            return;
        }
        for page in &mut self.pages {
            for slot in page.iter_mut() {
                if *slot != Self::EMPTY {
                    *slot += delta;
                }
            }
        }
        for eid in self.overflow.values_mut() {
            *eid += delta;
        }
    }

    pub const fn page_len() -> usize {
        Self::PAGE_SIZE
    }

    pub fn non_empty_pages(&self) -> impl Iterator<Item = (usize, &[u32])> + '_ {
        self.pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.len() == Self::PAGE_SIZE)
            .map(|(i, p)| (i, p.as_slice()))
    }

    pub fn overflow_map(&self) -> &FxHashMap<u64, u32> {
        &self.overflow
    }

    pub fn from_paged_parts(
        max_page_len: usize,
        pages_in: Vec<(usize, Vec<u32>)>,
        overflow: FxHashMap<u64, u32>,
    ) -> Self {
        let mut pages = vec![Vec::new(); max_page_len];
        for (idx, p) in pages_in {
            if idx < pages.len() {
                pages[idx] = p;
            }
        }
        Self { pages, overflow }
    }
}

pub type EntryFlags = u8;

/// Metadata for an indexed volume or root directory.
#[derive(Debug, Clone, Archive, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub id: u16,
    /// e.g. "C:" or "D:" or walked root like "H:\\Projects"
    pub root_label: String,
    pub volume_guid: String,
    pub journal_id: u64,
    pub next_usn: i64,
    pub root_entry_id: u32,
    pub is_ntfs: bool,
}

/// Incremental folder-size delta batch accumulated directly along live ancestor chains
/// so `CachedFolderTotals` updates in O(depth) per USN/watcher event even across intermediate deletes.
#[derive(Debug, Clone, Default)]
pub struct FolderDeltaBatch {
    pub ancestor_deltas: FxHashMap<u32, (i128, i64)>,
    pub global_bytes_delta: i128,
}

#[derive(Debug, Default)]
pub struct FolderDeltaLog {
    pub needs_full_rebuild: bool,
    pub base_revision: u64,
    pub batch: FolderDeltaBatch,
}

impl FolderDeltaLog {
    const MAX_ENTRIES: usize = 16_384;

    #[inline]
    pub fn mark_full_rebuild(&mut self) {
        self.needs_full_rebuild = true;
        self.batch.ancestor_deltas.clear();
        self.batch.global_bytes_delta = 0;
    }

    #[inline]
    pub fn record_ancestors(
        &mut self,
        parents: &[u32],
        flags: &[u8],
        start_parent: u32,
        bytes_delta: i128,
        items_delta: i64,
        global_bytes_delta: i128,
    ) {
        if self.needs_full_rebuild {
            return;
        }
        self.batch.global_bytes_delta += global_bytes_delta;
        let mut cur = start_parent;
        let mut guard = 0u32;
        while cur != NO_PARENT && guard < 256 {
            let cidx = cur as usize;
            if cidx >= parents.len() || (flags[cidx] & FLAG_DELETED != 0) {
                break;
            }
            let entry = self.batch.ancestor_deltas.entry(cur).or_insert((0, 0));
            entry.0 += bytes_delta;
            entry.1 += items_delta;
            cur = parents[cidx];
            guard += 1;
        }
        if self.batch.ancestor_deltas.len() >= Self::MAX_ENTRIES {
            self.mark_full_rebuild();
        }
    }

    pub fn take_for_sync(&mut self, current_revision: u64) -> (bool, u64, FolderDeltaBatch) {
        let full = self.needs_full_rebuild;
        let base = self.base_revision;
        let out = std::mem::take(&mut self.batch);
        self.needs_full_rebuild = false;
        self.base_revision = current_revision;
        (full, base, out)
    }

    pub fn reset_at(&mut self, revision: u64) {
        self.needs_full_rebuild = false;
        self.base_revision = revision;
        self.batch.ancestor_deltas.clear();
        self.batch.global_bytes_delta = 0;
    }
}

/// Structure-of-Arrays in-memory index designed for millions of entries in minimal RAM.
#[derive(Debug, Default)]
pub struct SearchIndex {
    pub volumes: Vec<VolumeInfo>,
    pub names: StringArena,
    /// Unpadded split name spans (`offset: u32`, `len: u16` = 6 B/entry vs 8 B padded struct).
    pub name_offsets: Vec<u32>,
    pub name_lens: Vec<u16>,
    pub parents: Vec<u32>,
    pub first_child: Vec<u32>,
    pub next_sibling: Vec<u32>,
    /// Lower 32 bits of logical file size (`< 4 GiB` stored inline = 4 B/entry); `>= 4 GiB` sets
    /// `FLAG_LARGE_SIZE` and uses `large_size_overrides`.
    pub sizes_lo: Vec<u32>,
    pub large_size_overrides: FxHashMap<u32, u64>,
    /// Sparse overrides for entries whose physical bytes on disk differ from logical `size`
    /// (sparse/VHDX, NTFS compression, WOF, cloud placeholders). Saves 8 B/entry for normal files.
    pub disk_size_overrides: FxHashMap<u32, u64>,
    /// Unsigned Unix seconds (`u32`, valid through year 2106 = 4 B/entry).
    pub modified: Vec<u32>,
    pub flags: Vec<u8>,
    pub volume_ids: Vec<u16>,
    pub ext_hashes: Vec<u32>,
    /// Per-volume dense-paged FRN lookup table -> EntryId.
    pub frn_maps: Vec<FrnTable>,
    /// Extra EntryIds for files that have multiple Win32/POSIX hardlinks under the same FRN.
    pub extra_hardlinks: Vec<FxHashMap<u64, Vec<u32>>>,
    /// Reusable tombstoned entry slots from direct single-item deletions.
    pub free_list: Vec<u32>,
    /// Descendant entry slots freed by recursive folder deletions; flushed to `free_list`
    /// once stale `frn_maps` pointers have been pruned in batch.
    pub deferred_free: Vec<(u16, u32)>,
    pub live_count: usize,
    /// Approximate dead bytes accumulated in `names` from renames/deletions.
    pub dead_name_bytes: usize,
    /// Monotonically incremented on any structural or metadata mutation.
    pub revision: u64,
    /// Incremented only on structural/name/delete/parent mutations (unchanged by size/mtime edits).
    pub struct_revision: u64,
    /// O(depth) folder-size delta queue consumed by Disk Usage analysis.
    pub delta_log: Mutex<FolderDeltaLog>,
    /// Incremental ID queue for patching `exclude_cache` without full 4M-entry rebuilds.
    pub exclude_deltas: Mutex<CacheDeltaLog>,
    /// Incremental ID queue for patching `name_order_cache` without re-sorting millions of entries.
    pub name_order_deltas: Mutex<CacheDeltaLog>,
    /// Cached bitset marking hidden entries (deleted/orphaned or excluded) + root placeholders.
    pub exclude_cache: Mutex<Option<std::sync::Arc<CachedExcludeMask>>>,
    /// Cached per-directory sort ranks for `SortField::Path` keyed by `struct_revision`.
    pub dir_rank_cache: Mutex<Option<std::sync::Arc<CachedDirRanks>>>,
    /// Cached live+non-root entry order sorted by `(is_dir desc, name_ci asc)` for instant empty queries.
    pub name_order_cache: Mutex<Option<std::sync::Arc<CachedNameOrder>>>,
}

#[derive(Debug, Default)]
pub struct CacheDeltaLog {
    pub needs_full_rebuild: bool,
    pub base_revision: u64,
    pub dirty_ids: Vec<u32>,
}

impl CacheDeltaLog {
    const MAX_DIRTY: usize = 8_192;

    #[inline]
    pub fn mark_full_rebuild(&mut self) {
        self.needs_full_rebuild = true;
        self.dirty_ids.clear();
    }

    #[inline]
    pub fn record(&mut self, id: u32) {
        if self.needs_full_rebuild {
            return;
        }
        if self.dirty_ids.len() >= Self::MAX_DIRTY {
            self.mark_full_rebuild();
        } else {
            self.dirty_ids.push(id);
        }
    }

    pub fn reset_at(&mut self, struct_revision: u64) {
        self.needs_full_rebuild = false;
        self.base_revision = struct_revision;
        self.dirty_ids.clear();
    }
}

#[derive(Debug, Clone)]
pub struct CachedNameOrder {
    pub struct_revision: u64,
    pub ids: std::sync::Arc<Vec<u32>>,
    pub stale: rustc_hash::FxHashSet<u32>,
    pub tail: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct CachedDirRanks {
    pub revision: u64,
    pub len: usize,
    pub ranks: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct CachedExcludeMask {
    pub revision: u64,
    pub len: usize,
    pub excludes: Vec<String>,
    pub hidden_bits: Vec<u64>,
    pub visible_count: usize,
}

impl CachedExcludeMask {
    #[inline]
    pub fn is_hidden(&self, id: u32) -> bool {
        let idx = id as usize;
        let word = idx >> 6;
        word >= self.hidden_bits.len() || ((self.hidden_bits[word] >> (idx & 63)) & 1) != 0
    }
}

impl SearchIndex {
    pub fn with_capacity(estimated_entries: usize) -> Self {
        Self {
            volumes: Vec::new(),
            names: StringArena::with_capacity(estimated_entries * 22),
            name_offsets: Vec::with_capacity(estimated_entries),
            name_lens: Vec::with_capacity(estimated_entries),
            parents: Vec::with_capacity(estimated_entries),
            first_child: Vec::with_capacity(estimated_entries),
            next_sibling: Vec::with_capacity(estimated_entries),
            sizes_lo: Vec::with_capacity(estimated_entries),
            large_size_overrides: FxHashMap::default(),
            disk_size_overrides: FxHashMap::default(),
            modified: Vec::with_capacity(estimated_entries),
            flags: Vec::with_capacity(estimated_entries),
            volume_ids: Vec::with_capacity(estimated_entries),
            ext_hashes: Vec::with_capacity(estimated_entries),
            frn_maps: Vec::new(),
            extra_hardlinks: Vec::new(),
            free_list: Vec::new(),
            deferred_free: Vec::new(),
            live_count: 0,
            dead_name_bytes: 0,
            revision: 1,
            struct_revision: 1,
            delta_log: Mutex::new(FolderDeltaLog {
                needs_full_rebuild: true,
                base_revision: 0,
                batch: FolderDeltaBatch::default(),
            }),
            exclude_deltas: Mutex::new(CacheDeltaLog {
                needs_full_rebuild: true,
                base_revision: 0,
                dirty_ids: Vec::new(),
            }),
            name_order_deltas: Mutex::new(CacheDeltaLog {
                needs_full_rebuild: true,
                base_revision: 0,
                dirty_ids: Vec::new(),
            }),
            exclude_cache: Mutex::new(None),
            dir_rank_cache: Mutex::new(None),
            name_order_cache: Mutex::new(None),
        }
    }

    #[inline]
    fn bump_struct_revision(&mut self, touch_exclude: Option<u32>, touch_name_order: Option<u32>) {
        self.revision = self.revision.wrapping_add(1);
        self.struct_revision = self.struct_revision.wrapping_add(1);
        if let Some(id) = touch_exclude {
            self.exclude_deltas.get_mut().record(id);
        }
        if let Some(id) = touch_name_order {
            self.name_order_deltas.get_mut().record(id);
        }
    }

    pub fn add_volume(&mut self, mut info: VolumeInfo) -> u16 {
        let id = self.volumes.len() as u16;
        info.id = id;
        self.volumes.push(info);
        self.frn_maps.push(FrnTable::default());
        self.extra_hardlinks.push(FxHashMap::default());
        self.delta_log.get_mut().mark_full_rebuild();
        self.exclude_deltas.get_mut().mark_full_rebuild();
        self.name_order_deltas.get_mut().mark_full_rebuild();
        self.bump_struct_revision(None, None);
        id
    }

    /// Clears an existing volume slot in-place for a clean rescan (keeping its `volume_id` stable)
    /// and re-creates its root `.` entry.
    pub fn reset_volume_in_place(
        &mut self,
        volume_id: u16,
        volume_guid: String,
        journal_id: u64,
        next_usn: i64,
    ) -> u32 {
        self.clear_volume(volume_id);
        let root_entry_id =
            self.insert_entry(volume_id, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        if let Some(v) = self.volumes.get_mut(volume_id as usize) {
            v.volume_guid = volume_guid;
            v.journal_id = journal_id;
            v.next_usn = next_usn;
            v.root_entry_id = root_entry_id;
        }
        self.compact_if_needed();
        self.delta_log.get_mut().mark_full_rebuild();
        self.revision = self.revision.wrapping_add(1);
        root_entry_id
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.name_offsets.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_count == 0
    }

    /// Trims spare vector & hash-table doubling slack across all internal buffers.
    pub fn shrink_to_fit(&mut self) {
        self.names.shrink_to_fit();
        self.name_offsets.shrink_to_fit();
        self.name_lens.shrink_to_fit();
        self.parents.shrink_to_fit();
        self.first_child.shrink_to_fit();
        self.next_sibling.shrink_to_fit();
        self.sizes_lo.shrink_to_fit();
        self.large_size_overrides.shrink_to_fit();
        self.disk_size_overrides.shrink_to_fit();
        self.modified.shrink_to_fit();
        self.flags.shrink_to_fit();
        self.volume_ids.shrink_to_fit();
        self.ext_hashes.shrink_to_fit();
        self.free_list.shrink_to_fit();
        self.deferred_free.shrink_to_fit();
        for m in &mut self.frn_maps {
            m.shrink_to_fit();
        }
        for m in &mut self.extra_hardlinks {
            m.shrink_to_fit();
        }
    }

    /// Pre-reserves SoA column capacity before scanning a known record count.
    pub fn reserve_additional(&mut self, extra_entries: usize) {
        self.names.reserve_bytes(extra_entries.saturating_mul(22));
        self.name_offsets.reserve(extra_entries);
        self.name_lens.reserve(extra_entries);
        self.parents.reserve(extra_entries);
        self.first_child.reserve(extra_entries);
        self.next_sibling.reserve(extra_entries);
        self.sizes_lo.reserve(extra_entries);
        self.modified.reserve(extra_entries);
        self.flags.reserve(extra_entries);
        self.volume_ids.reserve(extra_entries);
        self.ext_hashes.reserve(extra_entries);
    }

    /// Merges multiple single-volume `SearchIndex` instances (built concurrently per drive)
    /// into one `SearchIndex` preserving the original volume order while reusing the
    /// largest volume's buffers in-place without copying it.
    pub fn merge_volume_indexes(mut parts: Vec<SearchIndex>) -> SearchIndex {
        if parts.is_empty() {
            return SearchIndex::with_capacity(0);
        }
        if parts.len() == 1 {
            return parts.pop().unwrap();
        }

        let max_pos = parts
            .iter()
            .enumerate()
            .max_by_key(|(_, idx)| idx.len())
            .map(|(i, _)| i)
            .unwrap_or(0);

        let total_entries: usize = parts.iter().map(|p| p.len()).sum();
        let total_name_bytes: usize = parts.iter().map(|p| p.names.byte_len()).sum();
        let n_vols = parts.len();

        let mut base = std::mem::replace(&mut parts[max_pos], SearchIndex::with_capacity(0));
        let base_vol_id = max_pos as u16;
        base.volume_ids.fill(base_vol_id);

        let extra_entries = total_entries.saturating_sub(base.len());
        let extra_name_bytes = total_name_bytes.saturating_sub(base.names.byte_len());
        base.names.reserve_bytes(extra_name_bytes);
        base.name_offsets.reserve(extra_entries);
        base.name_lens.reserve(extra_entries);
        base.parents.reserve(extra_entries);
        base.first_child.reserve(extra_entries);
        base.next_sibling.reserve(extra_entries);
        base.sizes_lo.reserve(extra_entries);
        base.modified.reserve(extra_entries);
        base.flags.reserve(extra_entries);
        base.volume_ids.reserve(extra_entries);
        base.ext_hashes.reserve(extra_entries);

        let mut merged_vols = Vec::with_capacity(n_vols);
        let mut merged_frns = Vec::with_capacity(n_vols);
        let mut merged_extras = Vec::with_capacity(n_vols);

        let mut base_vol_info = base.volumes.pop();
        let mut base_frn_map = base.frn_maps.pop();
        let mut base_extra_map = base.extra_hardlinks.pop();

        for (slot, part_opt) in parts.into_iter().enumerate() {
            let slot_vid = slot as u16;
            if slot == max_pos {
                if let Some(mut vi) = base_vol_info.take() {
                    vi.id = slot_vid;
                    merged_vols.push(vi);
                }
                merged_frns.push(base_frn_map.take().unwrap_or_default());
                merged_extras.push(base_extra_map.take().unwrap_or_default());
                continue;
            }
            let mut part = part_opt;
            let id_base = base.len() as u32;
            let name_base = base.names.byte_len() as u32;

            base.names.extend_from_arena(&part.names);
            base.name_offsets
                .extend(part.name_offsets.iter().map(|&o| o + name_base));
            base.name_lens.extend_from_slice(&part.name_lens);

            let shift = |x: u32| if x == NO_PARENT { NO_PARENT } else { x + id_base };
            base.parents.extend(part.parents.iter().map(|&p| shift(p)));
            base.first_child
                .extend(part.first_child.iter().map(|&c| shift(c)));
            base.next_sibling
                .extend(part.next_sibling.iter().map(|&s| shift(s)));

            base.sizes_lo.extend_from_slice(&part.sizes_lo);
            base.modified.extend_from_slice(&part.modified);
            base.flags.extend_from_slice(&part.flags);
            base.volume_ids
                .extend(std::iter::repeat_n(slot_vid, part.len()));
            base.ext_hashes.extend_from_slice(&part.ext_hashes);

            for (k, v) in part.large_size_overrides {
                base.large_size_overrides.insert(k + id_base, v);
            }
            for (k, v) in part.disk_size_overrides {
                base.disk_size_overrides.insert(k + id_base, v);
            }
            for fid in part.free_list {
                base.free_list.push(fid + id_base);
            }
            for (_, did) in part.deferred_free {
                base.deferred_free.push((slot_vid, did + id_base));
            }
            base.live_count += part.live_count;
            base.dead_name_bytes += part.dead_name_bytes;
            base.revision = base.revision.wrapping_add(part.revision);

            if let Some(mut vi) = part.volumes.pop() {
                vi.id = slot_vid;
                vi.root_entry_id = shift(vi.root_entry_id);
                merged_vols.push(vi);
            }
            let mut frn_tbl = part.frn_maps.pop().unwrap_or_default();
            frn_tbl.shift_entry_ids(id_base);
            merged_frns.push(frn_tbl);

            let mut ext_hl = part.extra_hardlinks.pop().unwrap_or_default();
            for vec in ext_hl.values_mut() {
                for eid in vec.iter_mut() {
                    *eid += id_base;
                }
            }
            merged_extras.push(ext_hl);
        }

        base.volumes = merged_vols;
        base.frn_maps = merged_frns;
        base.extra_hardlinks = merged_extras;
        *base.exclude_cache.get_mut() = None;
        *base.dir_rank_cache.get_mut() = None;
        *base.name_order_cache.get_mut() = None;
        base.exclude_deltas.get_mut().mark_full_rebuild();
        base.name_order_deltas.get_mut().mark_full_rebuild();
        base.struct_revision = base.struct_revision.wrapping_add(1);
        base.delta_log.get_mut().mark_full_rebuild();
        base.shrink_to_fit();
        base
    }

    /// Inserts an entry, reusing a freed slot if available.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_entry(
        &mut self,
        volume_id: u16,
        frn: Option<u64>,
        parent_id: u32,
        name: &str,
        size: u64,
        modified: i64,
        flags: u8,
    ) -> u32 {
        let name_span = self.names.push(name);
        let ext_hash = if flags & FLAG_DIR != 0 {
            0
        } else {
            hash_extension(name)
        };
        let mut clean_flags = flags & !(FLAG_DELETED | FLAG_DISK_OVERRIDE | FLAG_LARGE_SIZE);
        let is_large = clean_flags & FLAG_DIR == 0 && size > u32::MAX as u64;
        if is_large {
            clean_flags |= FLAG_LARGE_SIZE;
        }
        let size_lo = if clean_flags & FLAG_DIR != 0 { 0 } else { size as u32 };
        let mod_u32 = modified.clamp(0, u32::MAX as i64) as u32;
        let init_disk = if clean_flags & FLAG_DIR != 0 { 0 } else { size };

        let entry_id = if let Some(slot) = self.free_list.pop() {
            let idx = slot as usize;
            self.name_offsets[idx] = name_span.offset;
            self.name_lens[idx] = name_span.len;
            self.parents[idx] = NO_PARENT;
            self.first_child[idx] = NO_PARENT;
            self.next_sibling[idx] = NO_PARENT;
            self.sizes_lo[idx] = size_lo;
            if is_large {
                self.large_size_overrides.insert(slot, size);
            } else {
                self.large_size_overrides.remove(&slot);
            }
            self.disk_size_overrides.remove(&slot);
            self.modified[idx] = mod_u32;
            self.flags[idx] = clean_flags;
            self.volume_ids[idx] = volume_id;
            self.ext_hashes[idx] = ext_hash;
            slot
        } else {
            let slot = self.name_offsets.len() as u32;
            self.name_offsets.push(name_span.offset);
            self.name_lens.push(name_span.len);
            self.parents.push(NO_PARENT);
            self.first_child.push(NO_PARENT);
            self.next_sibling.push(NO_PARENT);
            self.sizes_lo.push(size_lo);
            if is_large {
                self.large_size_overrides.insert(slot, size);
            }
            self.modified.push(mod_u32);
            self.flags.push(clean_flags);
            self.volume_ids.push(volume_id);
            self.ext_hashes.push(ext_hash);
            slot
        };

        if parent_id != NO_PARENT {
            self.link_child_inner(entry_id, parent_id);
        }

        self.live_count += 1;
        self.bump_struct_revision(Some(entry_id), Some(entry_id));
        self.delta_log.get_mut().record_ancestors(
            &self.parents,
            &self.flags,
            parent_id,
            init_disk as i128,
            1,
            init_disk as i128,
        );

        if let Some(frn_val) = frn {
            self.register_frn(volume_id, frn_val, entry_id);
        }

        entry_id
    }

    /// Updates size, physical disk allocation, modified timestamp, and flags for an entry
    /// while recording an O(depth) folder-size delta.
    pub fn set_entry_metadata(
        &mut self,
        entry_id: u32,
        size: u64,
        disk_size: u64,
        modified: i64,
        flags: u8,
    ) {
        let idx = entry_id as usize;
        if idx >= self.flags.len() || (self.flags[idx] & FLAG_DELETED != 0) {
            return;
        }
        let mut clean_flags = flags & !(FLAG_DELETED | FLAG_DISK_OVERRIDE | FLAG_LARGE_SIZE);
        let old_disk = self.disk_size(entry_id);
        let new_disk = if clean_flags & FLAG_DIR != 0 {
            self.disk_size_overrides.remove(&entry_id);
            self.large_size_overrides.remove(&entry_id);
            0
        } else if disk_size != size {
            clean_flags |= FLAG_DISK_OVERRIDE;
            self.disk_size_overrides.insert(entry_id, disk_size);
            disk_size
        } else {
            self.disk_size_overrides.remove(&entry_id);
            size
        };
        let parent_id = self.parents[idx];

        let stored_sz = if clean_flags & FLAG_DIR != 0 { 0 } else { size };
        if stored_sz > u32::MAX as u64 {
            clean_flags |= FLAG_LARGE_SIZE;
            self.large_size_overrides.insert(entry_id, stored_sz);
        } else {
            self.large_size_overrides.remove(&entry_id);
        }
        self.sizes_lo[idx] = stored_sz as u32;
        self.modified[idx] = modified.clamp(0, u32::MAX as i64) as u32;
        self.flags[idx] = clean_flags;
        self.revision = self.revision.wrapping_add(1);

        let delta = new_disk as i128 - old_disk as i128;
        if delta != 0 {
            self.delta_log.get_mut().record_ancestors(
                &self.parents,
                &self.flags,
                parent_id,
                delta,
                0,
                delta,
            );
        }
    }

    #[inline]
    fn link_child_inner(&mut self, entry_id: u32, parent_id: u32) {
        let idx = entry_id as usize;
        if parent_id == NO_PARENT || (parent_id as usize) >= self.first_child.len() {
            self.parents[idx] = NO_PARENT;
            self.next_sibling[idx] = NO_PARENT;
            return;
        }
        let pidx = parent_id as usize;
        self.parents[idx] = parent_id;
        self.next_sibling[idx] = self.first_child[pidx];
        self.first_child[pidx] = entry_id;
    }

    /// Attaches `entry_id` to `parent_id`'s intrusive child list. Assumes `entry_id`
    /// is not currently linked to another parent.
    #[inline]
    pub fn link_child(&mut self, entry_id: u32, parent_id: u32) {
        self.link_child_inner(entry_id, parent_id);
        self.bump_struct_revision(Some(entry_id), Some(entry_id));
    }

    /// Detaches `entry_id` from its current parent's intrusive child list.
    #[inline]
    pub fn unlink_from_parent(&mut self, entry_id: u32) {
        let idx = entry_id as usize;
        if idx >= self.parents.len() {
            return;
        }
        let old_p = self.parents[idx];
        if old_p != NO_PARENT && (old_p as usize) < self.first_child.len() {
            let pidx = old_p as usize;
            let mut prev = NO_PARENT;
            let mut cur = self.first_child[pidx];
            while cur != NO_PARENT {
                let next = self.next_sibling[cur as usize];
                if cur == entry_id {
                    if prev == NO_PARENT {
                        self.first_child[pidx] = next;
                    } else {
                        self.next_sibling[prev as usize] = next;
                    }
                    break;
                }
                prev = cur;
                cur = next;
            }
        }
        self.parents[idx] = NO_PARENT;
        self.next_sibling[idx] = NO_PARENT;
    }

    #[inline]
    pub fn register_frn(&mut self, volume_id: u16, frn: u64, entry_id: u32) {
        let vol = volume_id as usize;
        if let Some(existing) = self.frn_maps[vol].get(frn) {
            if !self.is_live(existing) {
                self.frn_maps[vol].insert(frn, entry_id);
            } else if existing != entry_id {
                self.extra_hardlinks[vol]
                    .entry(frn)
                    .or_default()
                    .push(entry_id);
            }
        } else {
            self.frn_maps[vol].insert(frn, entry_id);
        }
    }

    /// Returns all live entry IDs associated with `frn` on `volume_id`.
    pub fn entries_for_frn(&self, volume_id: u16, frn: u64) -> Vec<u32> {
        let vol = volume_id as usize;
        let mut out = Vec::new();
        if let Some(primary) = self.frn_maps.get(vol).and_then(|m| m.get(frn)) {
            out.push(primary);
        }
        if let Some(extras) = self.extra_hardlinks.get(vol).and_then(|m| m.get(&frn)) {
            out.extend_from_slice(extras);
        }
        out
    }

    /// Removes a specific hardlink matching `(parent_id, name)` if multiple hardlinks share `frn`.
    /// Falls back to removing the sole entry when only one link exists for `frn`.
    pub fn remove_hardlink(
        &mut self,
        volume_id: u16,
        frn: u64,
        parent_id: Option<u32>,
        name: Option<&str>,
    ) {
        let vol = volume_id as usize;
        if vol >= self.frn_maps.len() {
            return;
        }
        let has_extras = self.extra_hardlinks[vol]
            .get(&frn)
            .map(|v| !v.is_empty())
            .unwrap_or(false);

        if !has_extras {
            if let Some(primary) = self.frn_maps[vol].remove(frn) {
                self.mark_deleted_tree(primary);
            }
            return;
        }

        let mut all = Vec::new();
        if let Some(primary) = self.frn_maps[vol].get(frn) {
            if self.is_live(primary) {
                all.push(primary);
            }
        }
        if let Some(extras) = self.extra_hardlinks[vol].get(&frn) {
            all.extend(extras.iter().copied().filter(|&id| self.is_live(id)));
        }

        let target = all.iter().copied().find(|&id| {
            let p_ok = parent_id.map(|p| self.parents[id as usize] == p).unwrap_or(true);
            let n_ok = name
                .map(|n| self.name(id).eq_ignore_ascii_case(n))
                .unwrap_or(true);
            p_ok && n_ok
        });

        let Some(victim) = target else {
            return;
        };

        self.mark_deleted_tree(victim);
        all.retain(|&id| id != victim);
        if all.is_empty() {
            self.frn_maps[vol].remove(frn);
            self.extra_hardlinks[vol].remove(&frn);
        } else {
            self.frn_maps[vol].insert(frn, all[0]);
            if all.len() > 1 {
                self.extra_hardlinks[vol].insert(frn, all[1..].to_vec());
            } else {
                self.extra_hardlinks[vol].remove(&frn);
            }
        }
    }

    /// Marks an entry (and any hardlink siblings / folder descendants for `frn`) as deleted.
    pub fn remove_by_frn(&mut self, volume_id: u16, frn: u64) {
        let vol = volume_id as usize;
        if let Some(primary) = self.frn_maps[vol].remove(frn) {
            self.mark_deleted_tree(primary);
        }
        if let Some(extras) = self.extra_hardlinks[vol].remove(&frn) {
            for id in extras {
                self.mark_deleted_tree(id);
            }
        }
    }

    #[inline]
    pub fn mark_deleted(&mut self, entry_id: u32) {
        let idx = entry_id as usize;
        if idx < self.flags.len() && (self.flags[idx] & FLAG_DELETED == 0) {
            let old_parent = self.parents[idx];
            let disk_b = self.disk_size(entry_id);
            if self.flags[idx] & FLAG_DISK_OVERRIDE != 0 {
                self.disk_size_overrides.remove(&entry_id);
            }
            if self.flags[idx] & FLAG_LARGE_SIZE != 0 {
                self.large_size_overrides.remove(&entry_id);
            }
            self.unlink_from_parent(entry_id);
            self.flags[idx] |= FLAG_DELETED;
            self.dead_name_bytes += self.name_lens[idx] as usize;
            self.free_list.push(entry_id);
            self.live_count = self.live_count.saturating_sub(1);
            self.bump_struct_revision(Some(entry_id), None);
            self.delta_log.get_mut().record_ancestors(
                &self.parents,
                &self.flags,
                old_parent,
                -(disk_b as i128),
                -1,
                -(disk_b as i128),
            );
        }
    }

    /// Computes total live physical bytes & live item count under `entry_id` (inclusive).
    fn subtree_totals(&self, entry_id: u32) -> (u64, u64) {
        let mut total_bytes = 0u64;
        let mut total_items = 0u64;
        let mut stack = vec![entry_id];
        let mut guard = 0usize;
        while let Some(id) = stack.pop() {
            let idx = id as usize;
            if idx >= self.flags.len() || (self.flags[idx] & FLAG_DELETED != 0) {
                continue;
            }
            total_items += 1;
            if self.flags[idx] & FLAG_DIR == 0 {
                total_bytes = total_bytes.saturating_add(self.disk_size(id));
            }
            let mut c = self.first_child[idx];
            while c != NO_PARENT && guard < 2_000_000 {
                stack.push(c);
                c = self.next_sibling[c as usize];
                guard += 1;
            }
        }
        (total_bytes, total_items)
    }

    /// Deletes `entry_id` AND recursively tombstones all descendants in its subtree so
    /// `live_count` stays exact and descendant slots are cleanly reclaimed.
    pub fn mark_deleted_tree(&mut self, entry_id: u32) {
        let root_idx = entry_id as usize;
        if root_idx >= self.flags.len() || (self.flags[root_idx] & FLAG_DELETED != 0) {
            return;
        }
        let old_parent = self.parents[root_idx];
        self.unlink_from_parent(entry_id);

        // Detach and queue root's children before marking root deleted and putting it in free_list.
        let mut stack: Vec<u32> = Vec::new();
        let mut child = self.first_child[root_idx];
        self.first_child[root_idx] = NO_PARENT;
        while child != NO_PARENT {
            let next = self.next_sibling[child as usize];
            self.next_sibling[child as usize] = NO_PARENT;
            stack.push(child);
            child = next;
        }

        let mut deleted_bytes = self.disk_size(entry_id);
        if self.flags[root_idx] & FLAG_DISK_OVERRIDE != 0 {
            self.disk_size_overrides.remove(&entry_id);
        }
        if self.flags[root_idx] & FLAG_LARGE_SIZE != 0 {
            self.large_size_overrides.remove(&entry_id);
        }
        let mut deleted_items = 1i64;

        self.flags[root_idx] |= FLAG_DELETED;
        self.dead_name_bytes += self.name_lens[root_idx] as usize;
        self.free_list.push(entry_id);
        self.live_count = self.live_count.saturating_sub(1);
        self.exclude_deltas.get_mut().record(entry_id);

        let had_children = !stack.is_empty();
        while let Some(id) = stack.pop() {
            let idx = id as usize;
            if idx >= self.flags.len() || (self.flags[idx] & FLAG_DELETED != 0) {
                continue;
            }
            if self.flags[idx] & FLAG_DIR == 0 {
                deleted_bytes = deleted_bytes.saturating_add(self.disk_size(id));
            }
            if self.flags[idx] & FLAG_DISK_OVERRIDE != 0 {
                self.disk_size_overrides.remove(&id);
            }
            if self.flags[idx] & FLAG_LARGE_SIZE != 0 {
                self.large_size_overrides.remove(&id);
            }
            deleted_items += 1;
            let mut c = self.first_child[idx];
            self.first_child[idx] = NO_PARENT;
            while c != NO_PARENT {
                let next = self.next_sibling[c as usize];
                self.next_sibling[c as usize] = NO_PARENT;
                stack.push(c);
                c = next;
            }
            self.parents[idx] = NO_PARENT;
            self.flags[idx] |= FLAG_DELETED;
            self.dead_name_bytes += self.name_lens[idx] as usize;
            self.exclude_deltas.get_mut().record(id);
            let vol_id = self.volume_ids[idx];
            self.deferred_free.push((vol_id, id));
            self.live_count = self.live_count.saturating_sub(1);
        }

        if had_children && self.deferred_free.len() >= 16_384 {
            self.flush_deferred_free();
        }
        self.delta_log.get_mut().record_ancestors(
            &self.parents,
            &self.flags,
            old_parent,
            -(deleted_bytes as i128),
            -deleted_items,
            -(deleted_bytes as i128),
        );
        self.bump_struct_revision(None, None);
    }

    /// Prunes stale deleted IDs from `frn_maps` and `extra_hardlinks`, moving deferred slots
    /// safely into `free_list` so reused slots never collide with future MFT FRN reuse.
    pub fn flush_deferred_free(&mut self) {
        if self.deferred_free.is_empty() {
            return;
        }
        let flags = &self.flags;
        for m in &mut self.frn_maps {
            m.retain(|_, eid| (eid as usize) < flags.len() && (flags[eid as usize] & FLAG_DELETED == 0));
        }
        for m in &mut self.extra_hardlinks {
            m.retain(|_, vec| {
                vec.retain(|&eid| (eid as usize) < flags.len() && (flags[eid as usize] & FLAG_DELETED == 0));
                !vec.is_empty()
            });
        }
        for (_, id) in self.deferred_free.drain(..) {
            self.free_list.push(id);
        }
    }

    /// Updates name and parent for a renamed/moved entry.
    pub fn rename_entry(&mut self, entry_id: u32, new_parent: u32, new_name: &str) {
        let idx = entry_id as usize;
        if idx >= self.flags.len() || (self.flags[idx] & FLAG_DELETED != 0) {
            return;
        }
        let old_parent = self.parents[idx];
        if old_parent != new_parent {
            let should_track = !self.delta_log.get_mut().needs_full_rebuild;
            let (sub_bytes, sub_items) = if should_track {
                self.subtree_totals(entry_id)
            } else {
                (0, 0)
            };
            self.unlink_from_parent(entry_id);
            self.link_child_inner(entry_id, new_parent);
            if should_track {
                let log = self.delta_log.get_mut();
                log.record_ancestors(
                    &self.parents,
                    &self.flags,
                    old_parent,
                    -(sub_bytes as i128),
                    -(sub_items as i64),
                    0,
                );
                log.record_ancestors(
                    &self.parents,
                    &self.flags,
                    new_parent,
                    sub_bytes as i128,
                    sub_items as i64,
                    0,
                );
            }
        }
        self.dead_name_bytes += self.name_lens[idx] as usize;
        let span = self.names.push(new_name);
        self.name_offsets[idx] = span.offset;
        self.name_lens[idx] = span.len;
        self.ext_hashes[idx] = if self.flags[idx] & FLAG_DIR != 0 {
            0
        } else {
            hash_extension(new_name)
        };
        self.bump_struct_revision(Some(entry_id), Some(entry_id));
    }

    /// Rebuilds the string arena when dead bytes accumulate beyond threshold.
    pub fn compact_if_needed(&mut self) {
        const MIN_DEAD_BYTES: usize = 8 * 1024 * 1024;
        if self.dead_name_bytes >= MIN_DEAD_BYTES
            && self.dead_name_bytes * 2 >= self.names.byte_len()
        {
            self.compact_arenas();
        }
    }

    /// Compacts the `names` arena, reclaiming all bytes from deleted/renamed entries.
    pub fn compact_arenas(&mut self) {
        self.flush_deferred_free();
        let live_est = self.live_count * 22;
        let mut new_names = StringArena::with_capacity(live_est);

        for idx in 0..self.name_offsets.len() {
            if self.flags[idx] & FLAG_DELETED != 0 {
                self.name_offsets[idx] = 0;
                self.name_lens[idx] = 0;
                continue;
            }
            let s = self.names.get_slice(self.name_offsets[idx], self.name_lens[idx]);
            let span = new_names.push(s);
            self.name_offsets[idx] = span.offset;
            self.name_lens[idx] = span.len;
        }

        self.names = new_names;
        self.dead_name_bytes = 0;
        self.shrink_to_fit();
    }

    #[inline]
    pub fn name(&self, entry_id: u32) -> &str {
        let idx = entry_id as usize;
        self.names.get_slice(self.name_offsets[idx], self.name_lens[idx])
    }

    #[inline]
    pub fn is_live(&self, entry_id: u32) -> bool {
        self.flags[entry_id as usize] & FLAG_DELETED == 0
    }

    /// Returns `true` only if `entry_id` AND every ancestor up to the volume root are live.
    #[inline]
    pub fn has_live_parent_chain(&self, entry_id: u32) -> bool {
        let idx = entry_id as usize;
        if idx >= self.flags.len() || (self.flags[idx] & FLAG_DELETED != 0) {
            return false;
        }
        let mut cur = self.parents[idx];
        let mut guard = 0u32;
        while cur != NO_PARENT && guard < 256 {
            let cidx = cur as usize;
            if cidx >= self.flags.len() || (self.flags[cidx] & FLAG_DELETED != 0) {
                return false;
            }
            cur = self.parents[cidx];
            guard += 1;
        }
        true
    }

    #[inline]
    pub fn is_dir(&self, entry_id: u32) -> bool {
        self.flags[entry_id as usize] & FLAG_DIR != 0
    }

    #[inline]
    pub fn entry_size(&self, entry_id: u32) -> u64 {
        let idx = entry_id as usize;
        if idx >= self.flags.len() || (self.flags[idx] & FLAG_DIR != 0) {
            return 0;
        }
        if self.flags[idx] & FLAG_LARGE_SIZE != 0 {
            self.large_size_overrides
                .get(&entry_id)
                .copied()
                .unwrap_or(self.sizes_lo[idx] as u64)
        } else {
            self.sizes_lo[idx] as u64
        }
    }

    pub fn set_entry_size(&mut self, entry_id: u32, size: u64) {
        let idx = entry_id as usize;
        if idx >= self.flags.len() {
            return;
        }
        if self.flags[idx] & FLAG_DIR != 0 {
            self.sizes_lo[idx] = 0;
            if self.flags[idx] & FLAG_LARGE_SIZE != 0 {
                self.flags[idx] &= !FLAG_LARGE_SIZE;
                self.large_size_overrides.remove(&entry_id);
            }
            return;
        }
        self.sizes_lo[idx] = size as u32;
        if size > u32::MAX as u64 {
            self.flags[idx] |= FLAG_LARGE_SIZE;
            self.large_size_overrides.insert(entry_id, size);
        } else if self.flags[idx] & FLAG_LARGE_SIZE != 0 {
            self.flags[idx] &= !FLAG_LARGE_SIZE;
            self.large_size_overrides.remove(&entry_id);
        }
    }

    #[inline]
    pub fn modified_unix(&self, entry_id: u32) -> i64 {
        self.modified[entry_id as usize] as i64
    }

    #[inline]
    pub fn set_modified(&mut self, entry_id: u32, modified: i64) {
        self.modified[entry_id as usize] = modified.clamp(0, u32::MAX as i64) as u32;
    }

    #[inline]
    pub fn frn_get(&self, volume_id: u16, frn: u64) -> Option<u32> {
        self.frn_maps.get(volume_id as usize).and_then(|m| m.get(frn))
    }

    #[inline]
    pub fn disk_size(&self, entry_id: u32) -> u64 {
        let idx = entry_id as usize;
        if idx >= self.flags.len() || (self.flags[idx] & FLAG_DIR != 0) {
            return 0;
        }
        if self.flags[idx] & FLAG_DISK_OVERRIDE != 0 {
            self.disk_size_overrides
                .get(&entry_id)
                .copied()
                .unwrap_or_else(|| self.entry_size(entry_id))
        } else {
            self.entry_size(entry_id)
        }
    }

    pub fn set_disk_size(&mut self, entry_id: u32, disk_sz: u64) {
        let idx = entry_id as usize;
        if idx >= self.flags.len() {
            return;
        }
        if self.flags[idx] & FLAG_DIR != 0 || disk_sz == self.entry_size(entry_id) {
            if self.flags[idx] & FLAG_DISK_OVERRIDE != 0 {
                self.flags[idx] &= !FLAG_DISK_OVERRIDE;
                self.disk_size_overrides.remove(&entry_id);
            }
        } else {
            self.flags[idx] |= FLAG_DISK_OVERRIDE;
            self.disk_size_overrides.insert(entry_id, disk_sz);
        }
    }

    /// Writes a directory's path (or volume root if `dir_id == NO_PARENT`) into `out` without
    /// allocating intermediate vectors or strings.
    pub fn write_dir_path_into(&self, dir_id: u32, vol_id: u16, out: &mut String) {
        out.clear();
        let vol_root = self
            .volumes
            .get(vol_id as usize)
            .map(|v| v.root_label.as_str())
            .unwrap_or("");

        let mut parts: [u32; 256] = [0; 256];
        let mut part_len = 0usize;
        let mut cur = dir_id;
        while cur != NO_PARENT && part_len < 256 {
            let cidx = cur as usize;
            if cidx >= self.flags.len() || (self.flags[cidx] & FLAG_DELETED != 0) {
                break;
            }
            if self.parents[cidx] == NO_PARENT {
                break;
            }
            parts[part_len] = cur;
            part_len += 1;
            cur = self.parents[cidx];
        }

        let sep = if vol_root.starts_with('/') { '/' } else { '\\' };
        out.push_str(vol_root);
        if !vol_root.ends_with(sep) {
            out.push(sep);
        }
        for &cid in parts[..part_len].iter().rev() {
            let cidx = cid as usize;
            out.push_str(
                self.names
                    .get_slice(self.name_offsets[cidx], self.name_lens[cidx]),
            );
            out.push(sep);
        }
        if (sep == '\\' && out.len() > 3 && out.ends_with('\\'))
            || (sep == '/' && out.len() > 1 && out.ends_with('/'))
        {
            out.pop();
        }
    }

    /// Writes `entry_id`'s parent directory path into `out`, reusing `out`'s allocation.
    #[inline]
    pub fn write_parent_path_into(&self, entry_id: u32, out: &mut String) {
        let idx = entry_id as usize;
        self.write_dir_path_into(self.parents[idx], self.volume_ids[idx], out);
    }

    /// Writes `entry_id`'s full path into `out`, reusing `out`'s allocation.
    pub fn write_full_path_into(&self, entry_id: u32, out: &mut String) {
        let idx = entry_id as usize;
        let vol_root = self
            .volumes
            .get(self.volume_ids[idx] as usize)
            .map(|v| v.root_label.as_str())
            .unwrap_or("");
        if self.parents[idx] == NO_PARENT {
            out.clear();
            out.push_str(vol_root);
            return;
        }
        self.write_parent_path_into(entry_id, out);
        let sep = if vol_root.starts_with('/') { '/' } else { '\\' };
        if !out.ends_with(sep) {
            out.push(sep);
        }
        out.push_str(self.name(entry_id));
    }

    /// Reconstructs the parent directory path (excluding the entry's own name).
    pub fn parent_path(&self, entry_id: u32) -> String {
        let mut out = String::with_capacity(64);
        self.write_parent_path_into(entry_id, &mut out);
        out
    }

    /// Reconstructs the full path including the entry's own filename.
    pub fn full_path(&self, entry_id: u32) -> PathBuf {
        let mut out = String::with_capacity(96);
        self.write_full_path_into(entry_id, &mut out);
        PathBuf::from(out)
    }

    /// Removes all entries belonging to a volume by marking them deleted.
    /// Used when a USN journal resets and a volume needs a clean rescan.
    pub fn clear_volume(&mut self, volume_id: u16) {
        let vol = volume_id as usize;
        for idx in 0..self.volume_ids.len() {
            if self.volume_ids[idx] == volume_id {
                self.first_child[idx] = NO_PARENT;
                self.next_sibling[idx] = NO_PARENT;
                self.parents[idx] = NO_PARENT;
                if self.flags[idx] & FLAG_DISK_OVERRIDE != 0 {
                    self.flags[idx] &= !FLAG_DISK_OVERRIDE;
                    self.disk_size_overrides.remove(&(idx as u32));
                }
                if self.flags[idx] & FLAG_LARGE_SIZE != 0 {
                    self.flags[idx] &= !FLAG_LARGE_SIZE;
                    self.large_size_overrides.remove(&(idx as u32));
                }
                if self.flags[idx] & FLAG_DELETED == 0 {
                    self.flags[idx] |= FLAG_DELETED;
                    self.dead_name_bytes += self.name_lens[idx] as usize;
                    self.free_list.push(idx as u32);
                    self.live_count = self.live_count.saturating_sub(1);
                }
            }
        }
        self.deferred_free.retain(|&(v, id)| {
            if v == volume_id {
                self.free_list.push(id);
                false
            } else {
                true
            }
        });
        if vol < self.frn_maps.len() {
            self.frn_maps[vol].clear();
        }
        if vol < self.extra_hardlinks.len() {
            self.extra_hardlinks[vol].clear();
        }
        self.delta_log.get_mut().mark_full_rebuild();
        self.exclude_deltas.get_mut().mark_full_rebuild();
        self.name_order_deltas.get_mut().mark_full_rebuild();
        self.bump_struct_revision(None, None);
    }

    /// Accurate estimate of heap memory currently occupied by the index in bytes (including vector/map capacity).
    pub fn estimated_bytes(&self) -> usize {
        self.names.allocated_bytes()
            + self.name_offsets.capacity() * 4
            + self.name_lens.capacity() * 2
            + self.parents.capacity() * 4
            + self.first_child.capacity() * 4
            + self.next_sibling.capacity() * 4
            + self.sizes_lo.capacity() * 4
            + self.large_size_overrides.capacity() * 16
            + self.disk_size_overrides.capacity() * 16
            + self.modified.capacity() * 4
            + self.flags.capacity()
            + self.volume_ids.capacity() * 2
            + self.ext_hashes.capacity() * 4
            + self
                .frn_maps
                .iter()
                .map(|m| m.allocated_bytes())
                .sum::<usize>()
    }
}

#[cfg(test)]
mod ram_tests {
    use super::*;

    #[test]
    fn shrink_to_fit_reclaims_growth_slack() {
        let mut idx = SearchIndex::with_capacity(16);
        let vol = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: "C:".into(),
            volume_guid: String::new(),
            journal_id: 0,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: true,
        });
        let root = idx.insert_entry(vol, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        for i in 0..50_000u64 {
            let name = format!("project_module_{i:05}.rs");
            idx.insert_entry(vol, Some(100 + i), root, &name, 1024 + i, 1_700_000_000, 0);
        }
        let before = idx.estimated_bytes();
        idx.shrink_to_fit();
        let after = idx.estimated_bytes();
        assert!(after <= before, "after={after} before={before}");
        let per_entry = after as f64 / idx.live_count as f64;
        println!(
            "anything-core RAM: {} entries -> before shrink {} KB, after shrink {} KB ({:.2} B/entry, ~{:.0} MB at 6M entries)",
            idx.live_count,
            before / 1024,
            after / 1024,
            per_entry,
            (per_entry * 6_000_000.0) / (1024.0 * 1024.0)
        );
        assert!(per_entry < 70.0, "unexpected bloat: {per_entry:.2} B/entry");
    }

    #[test]
    fn write_full_path_into_matches_full_path() {
        let mut idx = SearchIndex::with_capacity(8);
        let vol = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: "C:".into(),
            volume_guid: String::new(),
            journal_id: 0,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: true,
        });
        let root = idx.insert_entry(vol, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        let dir = idx.insert_entry(vol, Some(10), root, "src", 0, 0, FLAG_DIR);
        let file_top = idx.insert_entry(vol, Some(11), root, "hosts.txt", 12, 0, 0);
        let file_sub = idx.insert_entry(vol, Some(12), dir, "main.rs", 34, 0, 0);

        let mut buf = String::new();
        for id in [root, dir, file_top, file_sub] {
            idx.write_full_path_into(id, &mut buf);
            assert_eq!(buf, idx.full_path(id).to_string_lossy());
        }
    }

    #[test]
    fn merge_volume_indexes_preserves_order_and_paths() {
        let make_vol = |label: &str, files: usize| {
            let mut idx = SearchIndex::with_capacity(files + 2);
            let vol = idx.add_volume(VolumeInfo {
                id: 0,
                root_label: label.into(),
                volume_guid: format!("guid-{label}"),
                journal_id: 1,
                next_usn: 100,
                root_entry_id: 0,
                is_ntfs: true,
            });
            let root = idx.insert_entry(vol, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
            idx.volumes[0].root_entry_id = root;
            for i in 0..files {
                let name = format!("file_{label}_{i}.txt");
                idx.insert_entry(vol, Some(50 + i as u64), root, &name, 1024 + i as u64, 500, 0);
            }
            idx
        };

        let a = make_vol("A:", 2);
        let c = make_vol("C:", 8);
        let h = make_vol("H:", 3);
        let merged = SearchIndex::merge_volume_indexes(vec![a, c, h]);

        assert_eq!(merged.volumes.len(), 3);
        assert_eq!(merged.volumes[0].root_label, "A:");
        assert_eq!(merged.volumes[1].root_label, "C:");
        assert_eq!(merged.volumes[2].root_label, "H:");
        assert_eq!(merged.live_count, 3 + 2 + 8 + 3);
        let a_file = merged.frn_get(0, 51).expect("A file");
        let c_file = merged.frn_get(1, 55).expect("C file");
        let h_file = merged.frn_get(2, 52).expect("H file");
        assert_eq!(merged.full_path(a_file).to_string_lossy(), "A:\\file_A:_1.txt");
        assert_eq!(merged.full_path(c_file).to_string_lossy(), "C:\\file_C:_5.txt");
        assert_eq!(merged.full_path(h_file).to_string_lossy(), "H:\\file_H:_2.txt");
    }
}
