use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;

use crate::arena::StringArena;
use crate::index::{
    CacheDeltaLog, FolderDeltaBatch, FolderDeltaLog, FrnTable, SearchIndex, VolumeInfo,
};

const SNAPSHOT_MAGIC: &[u8; 8] = b"ANYIDX09";
const SNAPSHOT_END_MAGIC: &[u8; 8] = b"ANYEND09";
const IO_CHUNK_BYTES: usize = 256 * 1024;

#[inline]
fn write_u16(w: &mut impl Write, v: u16) -> Result<()> {
    w.write_all(&v.to_le_bytes())?;
    Ok(())
}

#[inline]
fn write_u32(w: &mut impl Write, v: u32) -> Result<()> {
    w.write_all(&v.to_le_bytes())?;
    Ok(())
}

#[inline]
fn write_u64(w: &mut impl Write, v: u64) -> Result<()> {
    w.write_all(&v.to_le_bytes())?;
    Ok(())
}

#[inline]
fn write_i64(w: &mut impl Write, v: i64) -> Result<()> {
    w.write_all(&v.to_le_bytes())?;
    Ok(())
}

fn write_str(w: &mut impl Write, s: &str) -> Result<()> {
    let b = s.as_bytes();
    write_u32(w, b.len() as u32)?;
    w.write_all(b)?;
    Ok(())
}

fn write_u16_slice(w: &mut impl Write, slice: &[u16], scratch: &mut Vec<u8>) -> Result<()> {
    #[cfg(target_endian = "little")]
    {
        let _ = scratch;
        if !slice.is_empty() {
            // SAFETY: `u16` has no padding, valid bit patterns for all values, and target is little-endian.
            let bytes =
                unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, slice.len() * 2) };
            w.write_all(bytes)?;
        }
        return Ok(());
    }
    #[cfg(not(target_endian = "little"))]
    {
        let chunk_elems = IO_CHUNK_BYTES / 2;
        for chunk in slice.chunks(chunk_elems) {
            scratch.clear();
            for &v in chunk {
                scratch.extend_from_slice(&v.to_le_bytes());
            }
            w.write_all(scratch)?;
        }
        Ok(())
    }
}

fn write_u32_slice(w: &mut impl Write, slice: &[u32], scratch: &mut Vec<u8>) -> Result<()> {
    #[cfg(target_endian = "little")]
    {
        let _ = scratch;
        if !slice.is_empty() {
            // SAFETY: `u32` has no padding, valid bit patterns for all values, and target is little-endian.
            let bytes =
                unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, slice.len() * 4) };
            w.write_all(bytes)?;
        }
        return Ok(());
    }
    #[cfg(not(target_endian = "little"))]
    {
        let chunk_elems = IO_CHUNK_BYTES / 4;
        for chunk in slice.chunks(chunk_elems) {
            scratch.clear();
            for &v in chunk {
                scratch.extend_from_slice(&v.to_le_bytes());
            }
            w.write_all(scratch)?;
        }
        Ok(())
    }
}

#[inline]
fn read_u8(r: &mut impl Read) -> Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

#[inline]
fn read_u16(r: &mut impl Read) -> Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}

#[inline]
fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

#[inline]
fn read_u64(r: &mut impl Read) -> Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

#[inline]
fn read_i64(r: &mut impl Read) -> Result<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(i64::from_le_bytes(b))
}

fn read_str(r: &mut impl Read) -> Result<String> {
    let len = read_u32(r)? as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    String::from_utf8(buf).context("invalid UTF-8 string in snapshot")
}

fn read_u16_vec(r: &mut impl Read, count: usize, scratch: &mut Vec<u8>) -> Result<Vec<u16>> {
    #[cfg(target_endian = "little")]
    {
        let _ = scratch;
        let mut out = vec![0u16; count];
        if count > 0 {
            // SAFETY: `u16` has no padding, valid bit patterns for all values, and target is little-endian.
            let bytes =
                unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, count * 2) };
            r.read_exact(bytes)?;
        }
        return Ok(out);
    }
    #[cfg(not(target_endian = "little"))]
    {
        let mut out = Vec::with_capacity(count);
        let chunk_elems = IO_CHUNK_BYTES / 2;
        let mut rem = count;
        while rem > 0 {
            let take = rem.min(chunk_elems);
            scratch.resize(take * 2, 0);
            r.read_exact(scratch)?;
            for c in scratch.chunks_exact(2) {
                out.push(u16::from_le_bytes([c[0], c[1]]));
            }
            rem -= take;
        }
        Ok(out)
    }
}

fn read_u32_vec(r: &mut impl Read, count: usize, scratch: &mut Vec<u8>) -> Result<Vec<u32>> {
    #[cfg(target_endian = "little")]
    {
        let _ = scratch;
        let mut out = vec![0u32; count];
        if count > 0 {
            // SAFETY: `u32` has no padding, valid bit patterns for all values, and target is little-endian.
            let bytes =
                unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, count * 4) };
            r.read_exact(bytes)?;
        }
        return Ok(out);
    }
    #[cfg(not(target_endian = "little"))]
    {
        let mut out = Vec::with_capacity(count);
        let chunk_elems = IO_CHUNK_BYTES / 4;
        let mut rem = count;
        while rem > 0 {
            let take = rem.min(chunk_elems);
            scratch.resize(take * 4, 0);
            r.read_exact(scratch)?;
            for c in scratch.chunks_exact(4) {
                out.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
            }
            rem -= take;
        }
        Ok(out)
    }
}

/// Persists a `SearchIndex` snapshot cleanly via streaming I/O (zero full-index cloning).
pub fn save_snapshot(index: &SearchIndex, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_path = path.with_extension("tmp");
    {
        let file = File::create(&tmp_path)
            .with_context(|| format!("failed to create snapshot {}", tmp_path.display()))?;
        let mut w = BufWriter::with_capacity(IO_CHUNK_BYTES, file);
        let mut scratch = Vec::with_capacity(IO_CHUNK_BYTES);

        w.write_all(SNAPSHOT_MAGIC)?;
        write_u64(&mut w, index.live_count as u64)?;
        write_u64(&mut w, index.dead_name_bytes as u64)?;

        write_u32(&mut w, index.volumes.len() as u32)?;
        for v in &index.volumes {
            write_u16(&mut w, v.id)?;
            write_str(&mut w, &v.root_label)?;
            write_str(&mut w, &v.volume_guid)?;
            write_u64(&mut w, v.journal_id)?;
            write_i64(&mut w, v.next_usn)?;
            write_u32(&mut w, v.root_entry_id)?;
            w.write_all(&[u8::from(v.is_ntfs)])?;
        }

        let name_bytes = index.names.as_bytes();
        write_u64(&mut w, name_bytes.len() as u64)?;
        w.write_all(name_bytes)?;

        let entry_count = index.name_offsets.len();
        write_u64(&mut w, entry_count as u64)?;
        write_u32_slice(&mut w, &index.name_offsets, &mut scratch)?;
        write_u16_slice(&mut w, &index.name_lens, &mut scratch)?;
        write_u32_slice(&mut w, &index.parents, &mut scratch)?;
        write_u32_slice(&mut w, &index.first_child, &mut scratch)?;
        write_u32_slice(&mut w, &index.next_sibling, &mut scratch)?;
        write_u32_slice(&mut w, &index.sizes_lo, &mut scratch)?;
        write_u32_slice(&mut w, &index.modified, &mut scratch)?;
        w.write_all(&index.flags)?;
        write_u16_slice(&mut w, &index.volume_ids, &mut scratch)?;
        write_u32_slice(&mut w, &index.ext_hashes, &mut scratch)?;

        write_u32(&mut w, index.large_size_overrides.len() as u32)?;
        for (&k, &v) in &index.large_size_overrides {
            write_u32(&mut w, k)?;
            write_u64(&mut w, v)?;
        }

        write_u32(&mut w, index.disk_size_overrides.len() as u32)?;
        for (&k, &v) in &index.disk_size_overrides {
            write_u32(&mut w, k)?;
            write_u64(&mut w, v)?;
        }

        write_u32(&mut w, index.frn_maps.len() as u32)?;
        for tbl in &index.frn_maps {
            let pages: Vec<(usize, &[u32])> = tbl.non_empty_pages().collect();
            let max_page = pages.last().map(|(i, _)| i + 1).unwrap_or(0) as u32;
            write_u32(&mut w, max_page)?;
            write_u32(&mut w, pages.len() as u32)?;
            for (page_idx, slice) in pages {
                write_u32(&mut w, page_idx as u32)?;
                write_u32_slice(&mut w, slice, &mut scratch)?;
            }
            let over = tbl.overflow_map();
            write_u32(&mut w, over.len() as u32)?;
            for (&frn, &eid) in over {
                write_u64(&mut w, frn)?;
                write_u32(&mut w, eid)?;
            }
        }

        write_u32(&mut w, index.extra_hardlinks.len() as u32)?;
        for map in &index.extra_hardlinks {
            write_u32(&mut w, map.len() as u32)?;
            for (&frn, vec) in map {
                write_u64(&mut w, frn)?;
                write_u32(&mut w, vec.len() as u32)?;
                write_u32_slice(&mut w, vec, &mut scratch)?;
            }
        }

        write_u32(&mut w, index.free_list.len() as u32)?;
        write_u32_slice(&mut w, &index.free_list, &mut scratch)?;

        write_u32(&mut w, index.deferred_free.len() as u32)?;
        for &(vid, eid) in &index.deferred_free {
            write_u16(&mut w, vid)?;
            write_u32(&mut w, eid)?;
        }

        w.write_all(SNAPSHOT_END_MAGIC)?;
        w.flush()?;
    }
    std::fs::rename(&tmp_path, path)
        .with_context(|| format!("failed to finalize snapshot {}", path.display()))?;
    Ok(())
}

/// Loads a persisted `SearchIndex` snapshot from disk without buffering the entire file twice.
pub fn load_snapshot(path: &Path) -> Result<SearchIndex> {
    let file = File::open(path)
        .with_context(|| format!("failed to open snapshot {}", path.display()))?;
    let mut r = BufReader::with_capacity(IO_CHUNK_BYTES, file);
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != SNAPSHOT_MAGIC {
        anyhow::bail!("snapshot header mismatch");
    }

    let mut scratch = Vec::with_capacity(IO_CHUNK_BYTES);
    let live_count = read_u64(&mut r)? as usize;
    let dead_name_bytes = read_u64(&mut r)? as usize;

    let vol_count = read_u32(&mut r)? as usize;
    let mut volumes = Vec::with_capacity(vol_count);
    for _ in 0..vol_count {
        volumes.push(VolumeInfo {
            id: read_u16(&mut r)?,
            root_label: read_str(&mut r)?,
            volume_guid: read_str(&mut r)?,
            journal_id: read_u64(&mut r)?,
            next_usn: read_i64(&mut r)?,
            root_entry_id: read_u32(&mut r)?,
            is_ntfs: read_u8(&mut r)? != 0,
        });
    }

    let name_bytes_len = read_u64(&mut r)? as usize;
    let mut name_bytes = vec![0u8; name_bytes_len];
    r.read_exact(&mut name_bytes)?;
    // Validate UTF-8 invariant once on load so `StringArena::get_slice` stays sound.
    if std::str::from_utf8(&name_bytes).is_err() {
        anyhow::bail!("snapshot name arena contains invalid UTF-8");
    }
    let names = StringArena::from_bytes(name_bytes);

    let entry_count = read_u64(&mut r)? as usize;
    let name_offsets = read_u32_vec(&mut r, entry_count, &mut scratch)?;
    let name_lens = read_u16_vec(&mut r, entry_count, &mut scratch)?;
    let parents = read_u32_vec(&mut r, entry_count, &mut scratch)?;
    let first_child = read_u32_vec(&mut r, entry_count, &mut scratch)?;
    let next_sibling = read_u32_vec(&mut r, entry_count, &mut scratch)?;
    let sizes_lo = read_u32_vec(&mut r, entry_count, &mut scratch)?;
    let modified = read_u32_vec(&mut r, entry_count, &mut scratch)?;
    let mut flags = vec![0u8; entry_count];
    r.read_exact(&mut flags)?;
    let volume_ids = read_u16_vec(&mut r, entry_count, &mut scratch)?;
    let ext_hashes = read_u32_vec(&mut r, entry_count, &mut scratch)?;

    let large_cnt = read_u32(&mut r)? as usize;
    let mut large_size_overrides = FxHashMap::with_capacity_and_hasher(large_cnt, Default::default());
    for _ in 0..large_cnt {
        let k = read_u32(&mut r)?;
        let v = read_u64(&mut r)?;
        large_size_overrides.insert(k, v);
    }

    let disk_cnt = read_u32(&mut r)? as usize;
    let mut disk_size_overrides = FxHashMap::with_capacity_and_hasher(disk_cnt, Default::default());
    for _ in 0..disk_cnt {
        let k = read_u32(&mut r)?;
        let v = read_u64(&mut r)?;
        disk_size_overrides.insert(k, v);
    }

    let frn_map_cnt = read_u32(&mut r)? as usize;
    let mut frn_maps = Vec::with_capacity(frn_map_cnt);
    let page_len = FrnTable::page_len();
    for _ in 0..frn_map_cnt {
        let max_page = read_u32(&mut r)? as usize;
        let page_cnt = read_u32(&mut r)? as usize;
        let mut pages_in = Vec::with_capacity(page_cnt);
        for _ in 0..page_cnt {
            let page_idx = read_u32(&mut r)? as usize;
            let page = read_u32_vec(&mut r, page_len, &mut scratch)?;
            pages_in.push((page_idx, page));
        }
        let over_cnt = read_u32(&mut r)? as usize;
        let mut overflow = FxHashMap::with_capacity_and_hasher(over_cnt, Default::default());
        for _ in 0..over_cnt {
            let frn = read_u64(&mut r)?;
            let eid = read_u32(&mut r)?;
            overflow.insert(frn, eid);
        }
        frn_maps.push(FrnTable::from_paged_parts(max_page, pages_in, overflow));
    }

    let ext_hl_cnt = read_u32(&mut r)? as usize;
    let mut extra_hardlinks = Vec::with_capacity(ext_hl_cnt);
    for _ in 0..ext_hl_cnt {
        let map_len = read_u32(&mut r)? as usize;
        let mut map = FxHashMap::with_capacity_and_hasher(map_len, Default::default());
        for _ in 0..map_len {
            let frn = read_u64(&mut r)?;
            let vec_len = read_u32(&mut r)? as usize;
            let vec = read_u32_vec(&mut r, vec_len, &mut scratch)?;
            map.insert(frn, vec);
        }
        extra_hardlinks.push(map);
    }

    let free_len = read_u32(&mut r)? as usize;
    let free_list = read_u32_vec(&mut r, free_len, &mut scratch)?;

    let def_len = read_u32(&mut r)? as usize;
    let mut deferred_free = Vec::with_capacity(def_len);
    for _ in 0..def_len {
        deferred_free.push((read_u16(&mut r)?, read_u32(&mut r)?));
    }

    let mut end_magic = [0u8; 8];
    r.read_exact(&mut end_magic)?;
    if &end_magic != SNAPSHOT_END_MAGIC {
        anyhow::bail!("snapshot footer mismatch (corrupt or truncated snapshot)");
    }

    let mut idx = SearchIndex {
        volumes,
        names,
        name_offsets,
        name_lens,
        parents,
        first_child,
        next_sibling,
        sizes_lo,
        large_size_overrides,
        disk_size_overrides,
        modified,
        flags,
        volume_ids,
        ext_hashes,
        frn_maps,
        extra_hardlinks,
        free_list,
        deferred_free,
        live_count,
        dead_name_bytes,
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
    };
    idx.shrink_to_fit();
    Ok(idx)
}
