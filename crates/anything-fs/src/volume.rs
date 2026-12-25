use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;
use anything_core::{
    filetime_to_unix_secs, SearchIndex, VolumeInfo, FLAG_DIR, FLAG_HIDDEN, FLAG_SYSTEM, NO_PARENT,
};
use tracing::{info, warn};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW, ReadFile,
    SetFilePointerEx, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
    FILE_BEGIN, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_GET_RETRIEVAL_POINTERS,
    FSCTL_QUERY_USN_JOURNAL, MFT_ENUM_DATA_V0, NTFS_VOLUME_DATA_BUFFER,
    RETRIEVAL_POINTERS_BUFFER, STARTING_VCN_INPUT_BUFFER, USN_JOURNAL_DATA_V0, USN_RECORD_V2,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::mft::{
    decode_utf16le_into, select_canonical_names, MftChunkBatch, ParsedMftRecord, FRN_MASK,
};
pub use crate::ScanStats;

const DRIVE_FIXED: u32 = 3;
const GENERIC_READ_ACCESS: u32 = 0x8000_0000;

#[derive(Debug, Clone)]
pub struct NtfsVolumeHandle {
    pub letter: char,
    pub root_label: String,
    pub device_path: String,
    pub serial: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MftExtent {
    pub vcn_byte_offset: u64,
    pub disk_offset: Option<u64>,
    pub byte_len: u64,
}

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Checks whether the current process is running with elevated Administrator privileges.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// Lists all fixed local NTFS volumes on the machine.
pub fn enumerate_ntfs_volumes() -> Vec<NtfsVolumeHandle> {
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) } as usize;
    if len == 0 {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut start = 0;
    for i in 0..len {
        if buf[i] == 0 {
            if i > start {
                let drive = String::from_utf16_lossy(&buf[start..i]);
                let wide = to_wide(&drive);
                let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
                if drive_type == DRIVE_FIXED {
                    let mut fs_name = [0u16; 32];
                    let mut serial = 0u32;
                    let ok = unsafe {
                        GetVolumeInformationW(
                            PCWSTR(wide.as_ptr()),
                            None,
                            Some(&mut serial),
                            None,
                            None,
                            Some(&mut fs_name),
                        )
                    }
                    .is_ok();
                    if ok {
                        let fs_len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
                        let fs_str = String::from_utf16_lossy(&fs_name[..fs_len]);
                        if fs_str.eq_ignore_ascii_case("NTFS") {
                            let letter = drive.chars().next().unwrap_or('C').to_ascii_uppercase();
                            result.push(NtfsVolumeHandle {
                                letter,
                                root_label: format!("{letter}:"),
                                device_path: format!("\\\\.\\{letter}:"),
                                serial,
                            });
                        }
                    }
                }
            }
            start = i + 1;
        }
    }
    result
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn open_volume_handle(device_path: &str) -> Result<OwnedHandle> {
    let wide = to_wide(device_path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ_ACCESS,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_SEQUENTIAL_SCAN,
            None,
        )
    };
    match handle {
        Ok(h) => Ok(OwnedHandle(h)),
        Err(e) => {
            let code = unsafe { GetLastError() };
            if code == ERROR_ACCESS_DENIED {
                anyhow::bail!(
                    "access denied opening {device_path}: raw NTFS MFT/USN access requires Administrator privileges"
                );
            }
            Err(e).with_context(|| format!("failed to open volume {device_path}"))
        }
    }
}

pub fn query_usn_journal(volume_handle: HANDLE) -> Option<(u64, i64)> {
    let mut journal = USN_JOURNAL_DATA_V0::default();
    let mut bytes_ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            volume_handle,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut journal as *mut _ as *mut _),
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&mut bytes_ret),
            None,
        )
    }
    .is_ok();
    if ok {
        Some((journal.UsnJournalID, journal.NextUsn))
    } else {
        None
    }
}

/// Reads `$MFT` disk extents via `FSCTL_GET_RETRIEVAL_POINTERS` on `X:\$MFT`,
/// preserving exact VCN byte offsets across any sparse/unallocated gaps (`lcn < 0`).
fn read_mft_extents(letter: char, bytes_per_cluster: u64) -> Result<Vec<MftExtent>> {
    let mft_path = format!("{letter}:\\$MFT");
    let wide = to_wide(&mft_path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0x0080, // FILE_READ_ATTRIBUTES
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .with_context(|| format!("failed to open {mft_path} for retrieval pointers"))?;
    let _owned = OwnedHandle(handle);

    let mut start_vcn = STARTING_VCN_INPUT_BUFFER { StartingVcn: 0 };
    let mut out_buf = vec![0u8; 64 * 1024];
    let mut extents: Vec<MftExtent> = Vec::new();

    loop {
        let mut bytes_ret = 0u32;
        let res = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_GET_RETRIEVAL_POINTERS,
                Some(&start_vcn as *const _ as *const _),
                std::mem::size_of::<STARTING_VCN_INPUT_BUFFER>() as u32,
                Some(out_buf.as_mut_ptr() as *mut _),
                out_buf.len() as u32,
                Some(&mut bytes_ret),
                None,
            )
        };

        let header = unsafe { &*(out_buf.as_ptr() as *const RETRIEVAL_POINTERS_BUFFER) };
        let count = header.ExtentCount as usize;
        let extents_ptr = header.Extents.as_ptr();
        let mut prev_vcn: i64 = header.StartingVcn;

        for i in 0..count {
            let ext = unsafe { &*extents_ptr.add(i) };
            let next_vcn = ext.NextVcn;
            let lcn = ext.Lcn;
            let clusters = (next_vcn - prev_vcn).max(0) as u64;
            if clusters > 0 {
                extents.push(MftExtent {
                    vcn_byte_offset: (prev_vcn.max(0) as u64) * bytes_per_cluster,
                    disk_offset: if lcn >= 0 {
                        Some((lcn as u64) * bytes_per_cluster)
                    } else {
                        None
                    },
                    byte_len: clusters * bytes_per_cluster,
                });
            }
            prev_vcn = next_vcn;
        }

        if res.is_ok() {
            break;
        }
        let err = unsafe { GetLastError() };
        // ERROR_MORE_DATA = 234
        if err.0 == 234 {
            start_vcn.StartingVcn = prev_vcn;
        } else {
            return Err(anyhow::anyhow!(
                "FSCTL_GET_RETRIEVAL_POINTERS failed: {:?}",
                err
            ));
        }
    }

    Ok(extents)
}

/// Indexes a new NTFS volume into `SearchIndex` using raw `$MFT` reads (falling back to
/// `FSCTL_ENUM_USN_DATA` if `$MFT` retrieval pointers are inaccessible).
pub fn index_ntfs_volume(index: &mut SearchIndex, vol: &NtfsVolumeHandle) -> Result<ScanStats> {
    let vol_handle = open_volume_handle(&vol.device_path)?;
    let ntfs_data = query_ntfs_volume_data(vol_handle.0, &vol.root_label)?;
    let (journal_id, next_usn) = query_usn_journal(vol_handle.0).unwrap_or((0, 0));

    let vol_id = index.add_volume(VolumeInfo {
        id: 0,
        root_label: vol.root_label.clone(),
        volume_guid: format!("{:08X}", vol.serial),
        journal_id,
        next_usn,
        root_entry_id: 0,
        is_ntfs: true,
    });
    let root_entry_id = index.insert_entry(vol_id, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
    index.volumes[vol_id as usize].root_entry_id = root_entry_id;

    scan_into_volume(index, vol_id, vol, vol_handle.0, &ntfs_data)
}

/// Rescans an existing `volume_id` in-place (preserving its ID for active USN watchers).
pub fn rescan_ntfs_volume(
    index: &mut SearchIndex,
    vol_id: u16,
    vol: &NtfsVolumeHandle,
) -> Result<ScanStats> {
    let vol_handle = open_volume_handle(&vol.device_path)?;
    let ntfs_data = query_ntfs_volume_data(vol_handle.0, &vol.root_label)?;
    let (journal_id, next_usn) = query_usn_journal(vol_handle.0).unwrap_or((0, 0));

    index.reset_volume_in_place(vol_id, format!("{:08X}", vol.serial), journal_id, next_usn);
    scan_into_volume(index, vol_id, vol, vol_handle.0, &ntfs_data)
}

/// Scans all fixed NTFS volumes concurrently across worker threads (each overlapping disk I/O
/// with parallel Rayon MFT parsing) and merges the resulting per-volume indexes in-place.
pub fn index_ntfs_volumes_parallel(
    vols: &[NtfsVolumeHandle],
) -> (SearchIndex, Vec<(String, Result<ScanStats>)>) {
    if vols.is_empty() {
        return (SearchIndex::with_capacity(0), Vec::new());
    }
    if vols.len() == 1 {
        let mut idx = SearchIndex::with_capacity(0);
        let res = index_ntfs_volume(&mut idx, &vols[0]);
        let label = vols[0].root_label.clone();
        return (idx, vec![(label, res)]);
    }

    let per_vol: Vec<(String, Result<(SearchIndex, ScanStats)>)> = std::thread::scope(|s| {
        let handles: Vec<_> = vols
            .iter()
            .map(|vol| {
                s.spawn(move || {
                    let mut local = SearchIndex::with_capacity(0);
                    let res = index_ntfs_volume(&mut local, vol).map(|stats| (local, stats));
                    (vol.root_label.clone(), res)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let mut indexes = Vec::with_capacity(per_vol.len());
    let mut statuses = Vec::with_capacity(per_vol.len());
    for (label, res) in per_vol {
        match res {
            Ok((idx, stats)) => {
                indexes.push(idx);
                statuses.push((label, Ok(stats)));
            }
            Err(e) => statuses.push((label, Err(e))),
        }
    }

    let merged = SearchIndex::merge_volume_indexes(indexes);
    (merged, statuses)
}

fn query_ntfs_volume_data(
    vol_handle: HANDLE,
    root_label: &str,
) -> Result<NTFS_VOLUME_DATA_BUFFER> {
    let mut ntfs_data = NTFS_VOLUME_DATA_BUFFER::default();
    let mut bytes_ret = 0u32;
    unsafe {
        DeviceIoControl(
            vol_handle,
            FSCTL_GET_NTFS_VOLUME_DATA,
            None,
            0,
            Some(&mut ntfs_data as *mut _ as *mut _),
            std::mem::size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
            Some(&mut bytes_ret),
            None,
        )
    }
    .with_context(|| format!("FSCTL_GET_NTFS_VOLUME_DATA failed on {root_label}"))?;
    Ok(ntfs_data)
}

fn scan_into_volume(
    index: &mut SearchIndex,
    vol_id: u16,
    vol: &NtfsVolumeHandle,
    vol_handle: HANDLE,
    ntfs_data: &NTFS_VOLUME_DATA_BUFFER,
) -> Result<ScanStats> {
    let t0 = Instant::now();
    let bytes_per_cluster = ntfs_data.BytesPerCluster as u64;
    let sector_size = (ntfs_data.BytesPerSector as usize).max(512);
    let record_size = ntfs_data.BytesPerFileRecordSegment as usize;
    let mft_valid_len = ntfs_data.MftValidDataLength as u64;

    if record_size >= 512 && mft_valid_len > 0 {
        if let Ok(extents) = read_mft_extents(vol.letter, bytes_per_cluster) {
            let count = scan_raw_mft_streaming(
                index,
                vol_id,
                vol_handle,
                &extents,
                record_size,
                sector_size,
                mft_valid_len,
            )?;
            let elapsed_ms = t0.elapsed().as_millis();
            info!(
                volume = %vol.root_label,
                entries = count,
                elapsed_ms,
                "indexed volume via streaming raw $MFT"
            );
            return Ok(ScanStats {
                volume: vol.root_label.clone(),
                entries: count,
                elapsed_ms,
                used_raw_mft: true,
            });
        }
    }

    warn!(
        volume = %vol.root_label,
        "raw $MFT extent read unavailable, falling back to FSCTL_ENUM_USN_DATA"
    );
    let count = scan_enum_usn(index, vol_id, vol_handle, ntfs_data.MftValidDataLength)?;
    let elapsed_ms = t0.elapsed().as_millis();
    Ok(ScanStats {
        volume: vol.root_label.clone(),
        entries: count,
        elapsed_ms,
        used_raw_mft: false,
    })
}

struct SendHandle(HANDLE);
// SAFETY: Used exclusively to move a synchronous read handle to a scoped I/O reader thread
// that exits and joins before `OwnedHandle` closes the handle on the owning thread.
unsafe impl Send for SendHandle {}

struct RawMftChunk {
    buf: Vec<u8>,
    usable: usize,
    extent_vcn_byte_offset: u64,
    pos_in_extent: u64,
    new_extent: bool,
}

/// Streams raw `$MFT` extents into `SearchIndex` while overlapping double-buffered sequential
/// `ReadFile` disk I/O with Rayon parallel `MftChunkBatch` parsing.
fn scan_raw_mft_streaming(
    index: &mut SearchIndex,
    vol_id: u16,
    vol_handle: HANDLE,
    extents: &[MftExtent],
    record_size: usize,
    sector_size: usize,
    mft_valid_len: u64,
) -> Result<usize> {
    const CHUNK_SIZE: usize = 8 * 1024 * 1024;
    const RECORDS_PER_SUBBATCH: usize = 512;
    let align_unit = record_size.max(sector_size);
    let chunk_aligned = ((CHUNK_SIZE / align_unit).max(1)) * align_unit;
    let sub_bytes = (RECORDS_PER_SUBBATCH * record_size).max(record_size);

    let est_records = (mft_valid_len / record_size as u64) as usize;
    index.reserve_additional(est_records);

    let mut carry: Vec<u8> = Vec::with_capacity(record_size);
    let mut carry_batch = MftChunkBatch::with_capacity(1);
    let mut pending_parents: Vec<(u32, u64)> = Vec::with_capacity(est_records);
    let mut ext_records: Vec<ParsedMftRecord> = Vec::new();
    let mut base_orphan_meta: rustc_hash::FxHashMap<u64, (bool, bool, i64, Option<u64>, Option<u64>)> =
        rustc_hash::FxHashMap::default();
    let mut inserted = 0usize;

    let reader_handle = SendHandle(vol_handle);
    let (data_tx, data_rx) = std::sync::mpsc::sync_channel::<Result<RawMftChunk>>(2);
    let (reuse_tx, reuse_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(2);
    let _ = reuse_tx.send(vec![0u8; chunk_aligned]);
    let _ = reuse_tx.send(vec![0u8; chunk_aligned]);

    let parse_res: Result<()> = std::thread::scope(|s| {
        let reader_tx = data_tx;
        s.spawn(move || {
            let h = reader_handle;
            let mut spare_buf: Option<Vec<u8>> = None;
            for extent in extents {
                if extent.vcn_byte_offset >= mft_valid_len {
                    break;
                }
                let usable_extent_len = extent
                    .byte_len
                    .min(mft_valid_len - extent.vcn_byte_offset);
                let Some(disk_offset) = extent.disk_offset else {
                    continue;
                };
                if let Err(e) = unsafe {
                    SetFilePointerEx(h.0, disk_offset as i64, None, FILE_BEGIN)
                } {
                    let _ = reader_tx.send(Err(anyhow::Error::from(e)));
                    return;
                }

                let mut pos_in_extent = 0u64;
                let mut first_in_extent = true;
                while pos_in_extent < usable_extent_len {
                    let mut buf = match spare_buf.take() {
                        Some(b) => b,
                        None => match reuse_rx.recv() {
                            Ok(b) => b,
                            Err(_) => return,
                        },
                    };
                    let to_read =
                        ((usable_extent_len - pos_in_extent) as usize).min(chunk_aligned);
                    let aligned_read = ((to_read + sector_size - 1) / sector_size) * sector_size;
                    let read_len = aligned_read.min(buf.len());
                    let mut bytes_read = 0u32;
                    let ok = unsafe {
                        ReadFile(h.0, Some(&mut buf[..read_len]), Some(&mut bytes_read), None)
                    }
                    .is_ok();
                    if !ok || bytes_read == 0 {
                        spare_buf = Some(buf);
                        break;
                    }
                    let usable = (bytes_read as usize).min(to_read);
                    let chunk = RawMftChunk {
                        buf,
                        usable,
                        extent_vcn_byte_offset: extent.vcn_byte_offset,
                        pos_in_extent,
                        new_extent: first_in_extent,
                    };
                    first_in_extent = false;
                    pos_in_extent += usable as u64;
                    if reader_tx.send(Ok(chunk)).is_err() {
                        return;
                    }
                }
            }
        });

        let loop_res: Result<()> = (|| {
            while let Ok(msg) = data_rx.recv() {
                let mut chunk = msg?;
                if chunk.new_extent {
                    carry.clear();
                }

                let usable = chunk.usable;
                let slice = &mut chunk.buf[..usable];

                let mut slice_pos = 0usize;
                if !carry.is_empty() {
                    let needed = record_size - carry.len();
                    if usable >= needed {
                        let record_byte_start =
                            chunk.extent_vcn_byte_offset + chunk.pos_in_extent - carry.len() as u64;
                        let rec_idx = record_byte_start / record_size as u64;
                        carry.extend_from_slice(&slice[..needed]);
                        carry_batch.clear();
                        if carry_batch.parse_record(rec_idx, &mut carry) {
                            process_batch(
                                &carry_batch,
                                index,
                                vol_id,
                                &mut pending_parents,
                                &mut ext_records,
                                &mut base_orphan_meta,
                                &mut inserted,
                            );
                        }
                        carry.clear();
                        slice_pos = needed;
                    } else {
                        carry.extend_from_slice(slice);
                        let _ = reuse_tx.send(chunk.buf);
                        continue;
                    }
                }

                let aligned_end =
                    slice_pos + ((slice.len() - slice_pos) / record_size) * record_size;
                let base_vcn =
                    chunk.extent_vcn_byte_offset + chunk.pos_in_extent + slice_pos as u64;

                let batches: Vec<MftChunkBatch> = slice[slice_pos..aligned_end]
                    .par_chunks_mut(sub_bytes)
                    .enumerate()
                    .map(|(sub_idx, sub_slice)| {
                        let rec_cnt = sub_slice.len() / record_size;
                        let mut batch = MftChunkBatch::with_capacity(rec_cnt);
                        let sub_base_vcn = base_vcn + (sub_idx * sub_bytes) as u64;
                        for (i, rec_slice) in sub_slice.chunks_exact_mut(record_size).enumerate() {
                            let rec_idx =
                                (sub_base_vcn + (i * record_size) as u64) / record_size as u64;
                            batch.parse_record(rec_idx, rec_slice);
                        }
                        batch
                    })
                    .collect();

                for batch in &batches {
                    process_batch(
                        batch,
                        index,
                        vol_id,
                        &mut pending_parents,
                        &mut ext_records,
                        &mut base_orphan_meta,
                        &mut inserted,
                    );
                }

                if aligned_end < slice.len() {
                    carry.extend_from_slice(&slice[aligned_end..]);
                }
                let _ = reuse_tx.send(chunk.buf);
            }
            Ok(())
        })();
        drop(reuse_tx);
        drop(data_rx);
        loop_res
    });
    parse_res?;

    // Apply overflow extension records ($ATTRIBUTE_LIST) onto existing or base-orphan entries.
    for ext in ext_records {
        if ext.base_frn < 24 && ext.base_frn != 5 {
            continue;
        }
        let existing_ids = index.entries_for_frn(vol_id, ext.base_frn);
        let base_meta = base_orphan_meta.get(&ext.base_frn).copied();
        for id in &existing_ids {
            if !index.is_dir(*id) {
                if let Some(sz) = ext.data_size {
                    if index.entry_size(*id) == 0 {
                        index.set_entry_size(*id, sz);
                    }
                }
                if ext.is_cloud_placeholder {
                    index.set_disk_size(*id, 0);
                } else if let Some(asz) = ext.alloc_size {
                    index.set_disk_size(*id, asz);
                }
            }
            if index.modified_unix(*id) == 0 && ext.modified_unix != 0 {
                index.set_modified(*id, ext.modified_unix);
            }
        }
        if !ext.names.is_empty() && ext.base_frn >= 24 {
            let canonical = select_canonical_names(&ext.names);
            let (fallback_size, fallback_alloc, fallback_mtime, base_is_dir, base_cloud) =
                if let Some(&first_id) = existing_ids.first() {
                    (
                        index.entry_size(first_id),
                        index.disk_size(first_id),
                        index.modified_unix(first_id),
                        index.is_dir(first_id),
                        false,
                    )
                } else if let Some((b_dir, b_cloud, b_mtime, b_sz, b_asz)) = base_meta {
                    (b_sz.unwrap_or(0), b_asz.unwrap_or(0), b_mtime, b_dir, b_cloud)
                } else {
                    (0, 0, 0, ext.is_dir, false)
                };
            for fname in canonical {
                if fname.name.is_empty() || fname.name == "." {
                    continue;
                }
                let already_present = existing_ids
                    .iter()
                    .any(|&id| index.name(id) == fname.name);
                if already_present {
                    continue;
                }
                let mut flags = 0u8;
                if base_is_dir || ext.is_dir || (fname.win_attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0) {
                    flags |= FLAG_DIR;
                }
                if fname.win_attrs & FILE_ATTRIBUTE_HIDDEN.0 != 0 {
                    flags |= FLAG_HIDDEN;
                }
                if fname.win_attrs & FILE_ATTRIBUTE_SYSTEM.0 != 0 {
                    flags |= FLAG_SYSTEM;
                }
                let size = if flags & FLAG_DIR != 0 {
                    0
                } else {
                    ext.data_size.unwrap_or(fallback_size.max(fname.fallback_size))
                };
                let disk_sz = if flags & FLAG_DIR != 0 || base_cloud || ext.is_cloud_placeholder {
                    0
                } else if let Some(a) = ext.alloc_size {
                    a
                } else if fallback_alloc > 0 {
                    fallback_alloc
                } else if fname.fallback_alloc_size > 0 {
                    fname.fallback_alloc_size
                } else {
                    size
                };
                let mtime = if ext.modified_unix != 0 {
                    ext.modified_unix
                } else {
                    fallback_mtime.max(fname.fallback_mtime)
                };
                let entry_id = index.insert_entry(
                    vol_id,
                    Some(ext.base_frn),
                    NO_PARENT,
                    &fname.name,
                    size,
                    mtime,
                    flags,
                );
                index.set_disk_size(entry_id, disk_sz);
                pending_parents.push((entry_id, fname.parent_frn));
                inserted += 1;
            }
        }
    }

    for (entry_id, parent_frn) in pending_parents {
        if let Some(parent_id) = index.frn_maps[vol_id as usize].get(parent_frn) {
            index.link_child(entry_id, parent_id);
        }
    }
    index.shrink_to_fit();

    Ok(inserted)
}

#[inline]
fn process_batch(
    batch: &MftChunkBatch,
    index: &mut SearchIndex,
    vol_id: u16,
    pending_parents: &mut Vec<(u32, u64)>,
    ext_records: &mut Vec<ParsedMftRecord>,
    base_orphan_meta: &mut rustc_hash::FxHashMap<u64, (bool, bool, i64, Option<u64>, Option<u64>)>,
    inserted: &mut usize,
) {
    for rec in &batch.records {
        if rec.base_frn != 0 && rec.base_frn != rec.frn {
            ext_records.push(batch.to_parsed_record(rec));
            continue;
        }
        if rec.frn < 24 {
            // Root (5) is already registered; FRNs < 24 are NTFS metadata ($MFT, $LogFile, etc.).
            continue;
        }
        let canonical = batch.record_names(rec);
        if canonical.is_empty() {
            // Base record had its $FILE_NAME attributes spilled into an $ATTRIBUTE_LIST extension record.
            base_orphan_meta.insert(
                rec.frn,
                (
                    rec.is_dir,
                    rec.is_cloud_placeholder,
                    rec.modified_unix,
                    rec.data_size,
                    rec.alloc_size,
                ),
            );
            continue;
        }
        for fname in canonical {
            let name = batch.name_str(fname);
            if name.is_empty() || name == "." {
                continue;
            }
            let mut flags = 0u8;
            if rec.is_dir || (fname.win_attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0) {
                flags |= FLAG_DIR;
            }
            if fname.win_attrs & FILE_ATTRIBUTE_HIDDEN.0 != 0 {
                flags |= FLAG_HIDDEN;
            }
            if fname.win_attrs & FILE_ATTRIBUTE_SYSTEM.0 != 0 {
                flags |= FLAG_SYSTEM;
            }
            let size = if flags & FLAG_DIR != 0 {
                0
            } else {
                rec.data_size.unwrap_or(fname.fallback_size)
            };
            let disk_sz = if flags & FLAG_DIR != 0 || rec.is_cloud_placeholder {
                0
            } else if let Some(a) = rec.alloc_size {
                a
            } else if fname.fallback_alloc_size > 0 {
                fname.fallback_alloc_size
            } else {
                size
            };
            let mtime = if rec.modified_unix != 0 {
                rec.modified_unix
            } else {
                fname.fallback_mtime
            };
            let entry_id =
                index.insert_entry(vol_id, Some(rec.frn), NO_PARENT, name, size, mtime, flags);
            index.set_disk_size(entry_id, disk_sz);
            pending_parents.push((entry_id, fname.parent_frn));
            *inserted += 1;
        }
    }
}

fn scan_enum_usn(
    index: &mut SearchIndex,
    vol_id: u16,
    vol_handle: HANDLE,
    high_usn_hint: i64,
) -> Result<usize> {
    let mut enum_data = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: high_usn_hint.max(i64::MAX / 2),
    };
    let mut out_buf = vec![0u8; 1024 * 1024];
    let mut utf16_scratch = Vec::with_capacity(260);
    let mut name_buf = String::with_capacity(260);
    let mut pending_parents: Vec<(u32, u64)> = Vec::new();
    let mut inserted = 0usize;

    loop {
        let mut bytes_ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                vol_handle,
                FSCTL_ENUM_USN_DATA,
                Some(&enum_data as *const _ as *const _),
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(out_buf.as_mut_ptr() as *mut _),
                out_buf.len() as u32,
                Some(&mut bytes_ret),
                None,
            )
        }
        .is_ok();

        if !ok || bytes_ret <= 8 {
            break;
        }

        let next_frn = u64::from_le_bytes(out_buf[0..8].try_into().unwrap());
        let mut offset = 8usize;
        while offset + std::mem::size_of::<USN_RECORD_V2>() <= bytes_ret as usize {
            let rec = unsafe { &*(out_buf.as_ptr().add(offset) as *const USN_RECORD_V2) };
            if rec.RecordLength == 0 {
                break;
            }
            let frn = rec.FileReferenceNumber & FRN_MASK;
            let parent_frn = rec.ParentFileReferenceNumber & FRN_MASK;
            if frn >= 24 {
                let name_off = offset + rec.FileNameOffset as usize;
                let name_bytes = rec.FileNameLength as usize;
                if name_off + name_bytes <= bytes_ret as usize {
                    name_buf.clear();
                    decode_utf16le_into(
                        &out_buf[name_off..name_off + name_bytes],
                        &mut utf16_scratch,
                        &mut name_buf,
                    );
                    let mut flags = 0u8;
                    if rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                        flags |= FLAG_DIR;
                    }
                    if rec.FileAttributes & FILE_ATTRIBUTE_HIDDEN.0 != 0 {
                        flags |= FLAG_HIDDEN;
                    }
                    if rec.FileAttributes & FILE_ATTRIBUTE_SYSTEM.0 != 0 {
                        flags |= FLAG_SYSTEM;
                    }
                    let mtime = filetime_to_unix_secs(rec.TimeStamp);
                    let entry_id = index.insert_entry(
                        vol_id,
                        Some(frn),
                        NO_PARENT,
                        &name_buf,
                        0,
                        mtime,
                        flags,
                    );
                    pending_parents.push((entry_id, parent_frn));
                    inserted += 1;
                }
            }
            offset += rec.RecordLength as usize;
        }
        enum_data.StartFileReferenceNumber = next_frn;
    }

    for (entry_id, parent_frn) in pending_parents {
        if let Some(parent_id) = index.frn_maps[vol_id as usize].get(parent_frn) {
            index.link_child(entry_id, parent_id);
        }
    }
    Ok(inserted)
}
