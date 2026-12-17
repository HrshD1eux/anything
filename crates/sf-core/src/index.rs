use std::path::PathBuf;

use rkyv::{Archive, Deserialize, Serialize};
use rustc_hash::FxHashMap;

use crate::arena::{hash_extension, NameSpan, StringArena};

pub const NO_PARENT: u32 = u32::MAX;

pub const FLAG_DIR: u8 = 1 << 0;
pub const FLAG_HIDDEN: u8 = 1 << 1;
pub const FLAG_SYSTEM: u8 = 1 << 2;
pub const FLAG_DELETED: u8 = 1 << 3;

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

/// Structure-of-Arrays in-memory index designed for millions of entries in minimal RAM.
#[derive(Debug, Default)]
pub struct SearchIndex {
    pub volumes: Vec<VolumeInfo>,
    pub names: StringArena,
    pub name_spans: Vec<NameSpan>,
    pub parents: Vec<u32>,
    pub first_child: Vec<u32>,
    pub next_sibling: Vec<u32>,
    pub sizes: Vec<u64>,
    /// Physical bytes allocated on disk (handles sparse/VHDX, NTFS compression, WOF, cloud placeholders).
    pub disk_sizes: Vec<u64>,
    pub modified: Vec<i64>,
    pub flags: Vec<u8>,
    pub volume_ids: Vec<u16>,
    pub ext_hashes: Vec<u32>,
    /// Per-volume map from NTFS 48-bit File Reference Number -> EntryId.
    pub frn_maps: Vec<FxHashMap<u64, u32>>,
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
}

impl SearchIndex {
    pub fn with_capacity(estimated_entries: usize) -> Self {
        Self {
            volumes: Vec::new(),
            names: StringArena::with_capacity(estimated_entries * 22),
            name_spans: Vec::with_capacity(estimated_entries),
            parents: Vec::with_capacity(estimated_entries),
            first_child: Vec::with_capacity(estimated_entries),
            next_sibling: Vec::with_capacity(estimated_entries),
            sizes: Vec::with_capacity(estimated_entries),
            disk_sizes: Vec::with_capacity(estimated_entries),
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
        }
    }

    pub fn add_volume(&mut self, mut info: VolumeInfo) -> u16 {
        let id = self.volumes.len() as u16;
        info.id = id;
        self.volumes.push(info);
        self.frn_maps.push(FxHashMap::default());
        self.extra_hardlinks.push(FxHashMap::default());
        self.revision = self.revision.wrapping_add(1);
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
        self.revision = self.revision.wrapping_add(1);
        root_entry_id
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.name_spans.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_count == 0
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

        let entry_id = if let Some(slot) = self.free_list.pop() {
            let idx = slot as usize;
            self.name_spans[idx] = name_span;
            self.parents[idx] = NO_PARENT;
            self.first_child[idx] = NO_PARENT;
            self.next_sibling[idx] = NO_PARENT;
            self.sizes[idx] = size;
            self.disk_sizes[idx] = size;
            self.modified[idx] = modified;
            self.flags[idx] = flags & !FLAG_DELETED;
            self.volume_ids[idx] = volume_id;
            self.ext_hashes[idx] = ext_hash;
            slot
        } else {
            let slot = self.name_spans.len() as u32;
            self.name_spans.push(name_span);
            self.parents.push(NO_PARENT);
            self.first_child.push(NO_PARENT);
            self.next_sibling.push(NO_PARENT);
            self.sizes.push(size);
            self.disk_sizes.push(size);
            self.modified.push(modified);
            self.flags.push(flags & !FLAG_DELETED);
            self.volume_ids.push(volume_id);
            self.ext_hashes.push(ext_hash);
            slot
        };

        if parent_id != NO_PARENT {
            self.link_child(entry_id, parent_id);
        }

        self.live_count += 1;
        self.revision = self.revision.wrapping_add(1);

        if let Some(frn_val) = frn {
            self.register_frn(volume_id, frn_val, entry_id);
        }

        entry_id
    }

    /// Attaches `entry_id` to `parent_id`'s intrusive child list. Assumes `entry_id`
    /// is not currently linked to another parent.
    #[inline]
    pub fn link_child(&mut self, entry_id: u32, parent_id: u32) {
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
        if let Some(&existing) = self.frn_maps[vol].get(&frn) {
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
        if let Some(&primary) = self.frn_maps.get(vol).and_then(|m| m.get(&frn)) {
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
            if let Some(primary) = self.frn_maps[vol].remove(&frn) {
                self.mark_deleted_tree(primary);
            }
            return;
        }

        let mut all = Vec::new();
        if let Some(&primary) = self.frn_maps[vol].get(&frn) {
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
            self.frn_maps[vol].remove(&frn);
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
        if let Some(primary) = self.frn_maps[vol].remove(&frn) {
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
            self.unlink_from_parent(entry_id);
            self.flags[idx] |= FLAG_DELETED;
            self.dead_name_bytes += self.name_spans[idx].len as usize;
            self.free_list.push(entry_id);
            self.live_count = self.live_count.saturating_sub(1);
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Deletes `entry_id` AND recursively tombstones all descendants in its subtree so
    /// `live_count` stays exact and descendant slots are cleanly reclaimed.
    pub fn mark_deleted_tree(&mut self, entry_id: u32) {
        let root_idx = entry_id as usize;
        if root_idx >= self.flags.len() || (self.flags[root_idx] & FLAG_DELETED != 0) {
            return;
        }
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

        self.flags[root_idx] |= FLAG_DELETED;
        self.dead_name_bytes += self.name_spans[root_idx].len as usize;
        self.free_list.push(entry_id);
        self.live_count = self.live_count.saturating_sub(1);

        let had_children = !stack.is_empty();
        while let Some(id) = stack.pop() {
            let idx = id as usize;
            if idx >= self.flags.len() || (self.flags[idx] & FLAG_DELETED != 0) {
                continue;
            }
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
            self.dead_name_bytes += self.name_spans[idx].len as usize;
            let vol_id = self.volume_ids[idx];
            self.deferred_free.push((vol_id, id));
            self.live_count = self.live_count.saturating_sub(1);
        }

        if had_children && self.deferred_free.len() >= 16_384 {
            self.flush_deferred_free();
        }
        self.revision = self.revision.wrapping_add(1);
    }

    /// Prunes stale deleted IDs from `frn_maps` and `extra_hardlinks`, moving deferred slots
    /// safely into `free_list` so reused slots never collide with future MFT FRN reuse.
    pub fn flush_deferred_free(&mut self) {
        if self.deferred_free.is_empty() {
            return;
        }
        let flags = &self.flags;
        for m in &mut self.frn_maps {
            m.retain(|_, &mut eid| (eid as usize) < flags.len() && (flags[eid as usize] & FLAG_DELETED == 0));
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
        if self.parents[idx] != new_parent {
            self.unlink_from_parent(entry_id);
            self.link_child(entry_id, new_parent);
        }
        self.dead_name_bytes += self.name_spans[idx].len as usize;
        self.name_spans[idx] = self.names.push(new_name);
        self.ext_hashes[idx] = if self.flags[idx] & FLAG_DIR != 0 {
            0
        } else {
            hash_extension(new_name)
        };
        self.revision = self.revision.wrapping_add(1);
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

        for idx in 0..self.name_spans.len() {
            if self.flags[idx] & FLAG_DELETED != 0 {
                self.name_spans[idx] = NameSpan::EMPTY;
                continue;
            }
            let s = self.names.get(self.name_spans[idx]);
            self.name_spans[idx] = new_names.push(s);
        }

        self.names = new_names;
        self.dead_name_bytes = 0;
    }

    #[inline]
    pub fn name(&self, entry_id: u32) -> &str {
        self.names.get(self.name_spans[entry_id as usize])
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

    /// Reconstructs the parent directory path (excluding the entry's own name).
    pub fn parent_path(&self, entry_id: u32) -> String {
        let idx = entry_id as usize;
        let vol_id = self.volume_ids[idx] as usize;
        let vol_root = self
            .volumes
            .get(vol_id)
            .map(|v| v.root_label.as_str())
            .unwrap_or("");

        let mut parts: Vec<&str> = Vec::with_capacity(8);
        let mut cur = self.parents[idx];
        let mut depth_guard = 0u32;
        while cur != NO_PARENT && depth_guard < 256 {
            let cidx = cur as usize;
            if cidx >= self.flags.len() || (self.flags[cidx] & FLAG_DELETED != 0) {
                break;
            }
            if self.parents[cidx] == NO_PARENT {
                break;
            }
            parts.push(self.names.get(self.name_spans[cidx]));
            cur = self.parents[cidx];
            depth_guard += 1;
        }

        let sep = if vol_root.starts_with('/') { '/' } else { '\\' };
        let total_len = vol_root.len()
            + 1
            + parts.iter().map(|p| p.len() + 1).sum::<usize>();
        let mut out = String::with_capacity(total_len);
        out.push_str(vol_root);
        if !vol_root.ends_with(sep) {
            out.push(sep);
        }
        for part in parts.iter().rev() {
            out.push_str(part);
            out.push(sep);
        }
        if (sep == '\\' && out.len() > 3 && out.ends_with('\\'))
            || (sep == '/' && out.len() > 1 && out.ends_with('/'))
        {
            out.pop();
        }
        out
    }

    /// Reconstructs the full path including the entry's own filename.
    pub fn full_path(&self, entry_id: u32) -> PathBuf {
        let parent = self.parent_path(entry_id);
        let name = self.name(entry_id);
        let idx = entry_id as usize;
        if self.parents[idx] == NO_PARENT {
            return PathBuf::from(&self.volumes[self.volume_ids[idx] as usize].root_label);
        }
        let mut p = PathBuf::with_capacity(parent.len() + 1 + name.len());
        p.push(parent);
        p.push(name);
        p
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
                if self.flags[idx] & FLAG_DELETED == 0 {
                    self.flags[idx] |= FLAG_DELETED;
                    self.dead_name_bytes += self.name_spans[idx].len as usize;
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
        self.revision = self.revision.wrapping_add(1);
    }

    /// Rough estimate of heap memory currently occupied by the index in bytes.
    pub fn estimated_bytes(&self) -> usize {
        self.names.byte_len()
            + self.name_spans.len() * std::mem::size_of::<NameSpan>()
            + self.parents.len() * 4
            + self.first_child.len() * 4
            + self.next_sibling.len() * 4
            + self.sizes.len() * 8
            + self.disk_sizes.len() * 8
            + self.modified.len() * 8
            + self.flags.len()
            + self.volume_ids.len() * 2
            + self.ext_hashes.len() * 4
            + self
                .frn_maps
                .iter()
                .map(|m| m.capacity() * 16)
                .sum::<usize>()
    }
}
