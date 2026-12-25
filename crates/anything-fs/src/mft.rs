use anything_core::filetime_to_unix_secs;

const FILE_RECORD_MAGIC: u32 = 0x454C_4946; // "FILE"
const ATTR_STANDARD_INFORMATION: u32 = 0x10;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;

pub const MFT_FLAG_IN_USE: u16 = 0x0001;
pub const MFT_FLAG_DIRECTORY: u16 = 0x0002;

pub const NAMESPACE_POSIX: u8 = 0;
pub const NAMESPACE_WIN32: u8 = 1;
pub const NAMESPACE_DOS: u8 = 2;
pub const NAMESPACE_WIN32_AND_DOS: u8 = 3;

pub const FRN_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

const ATTR_FLAG_COMPRESSED: u16 = 0x0001;
const ATTR_FLAG_SPARSE: u16 = 0x8000;
const WIN_ATTR_OFFLINE: u32 = 0x0000_1000;
const WIN_ATTR_RECALL_ON_OPEN: u32 = 0x0004_0000;
const WIN_ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

#[derive(Debug, Clone)]
pub struct ParsedFileName {
    pub parent_frn: u64,
    pub name: String,
    pub namespace: u8,
    pub win_attrs: u32,
    pub fallback_size: u64,
    pub fallback_alloc_size: u64,
    pub fallback_mtime: i64,
}

#[derive(Debug, Clone)]
pub struct ParsedMftRecord {
    pub frn: u64,
    pub base_frn: u64,
    pub is_dir: bool,
    pub is_cloud_placeholder: bool,
    pub modified_unix: i64,
    pub data_size: Option<u64>,
    pub alloc_size: Option<u64>,
    pub names: Vec<ParsedFileName>,
}

/// Flat reusable MFT chunk batch eliminating per-record `Vec` / `Vec<u16>` / `String`
/// heap allocations across millions of parsed MFT records.
#[derive(Debug, Clone, Copy)]
pub struct MftBatchRecord {
    pub frn: u64,
    pub base_frn: u64,
    pub is_dir: bool,
    pub is_cloud_placeholder: bool,
    pub modified_unix: i64,
    pub data_size: Option<u64>,
    pub alloc_size: Option<u64>,
    pub names_start: u32,
    pub names_len: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct MftBatchName {
    pub parent_frn: u64,
    pub name_off: u32,
    pub name_len: u16,
    pub namespace: u8,
    pub win_attrs: u32,
    pub fallback_size: u64,
    pub fallback_alloc_size: u64,
    pub fallback_mtime: i64,
}

#[derive(Debug, Clone, Copy)]
struct RawNameSpan {
    parent_frn: u64,
    namespace: u8,
    win_attrs: u32,
    fallback_size: u64,
    fallback_alloc_size: u64,
    fallback_mtime: i64,
    byte_start: usize,
    byte_end: usize,
}

#[derive(Debug, Default)]
pub struct MftChunkBatch {
    pub records: Vec<MftBatchRecord>,
    pub names: Vec<MftBatchName>,
    pub arena: String,
    utf16_scratch: Vec<u16>,
    raw_spans: Vec<RawNameSpan>,
}

impl MftChunkBatch {
    pub fn with_capacity(records_cap: usize) -> Self {
        Self {
            records: Vec::with_capacity(records_cap),
            names: Vec::with_capacity(records_cap),
            arena: String::with_capacity(records_cap * 22),
            utf16_scratch: Vec::with_capacity(260),
            raw_spans: Vec::with_capacity(4),
        }
    }

    pub fn clear(&mut self) {
        self.records.clear();
        self.names.clear();
        self.arena.clear();
    }

    #[inline]
    pub fn record_names(&self, rec: &MftBatchRecord) -> &[MftBatchName] {
        let start = rec.names_start as usize;
        let end = start + rec.names_len as usize;
        &self.names[start..end]
    }

    #[inline]
    pub fn name_str(&self, name: &MftBatchName) -> &str {
        let start = name.name_off as usize;
        let end = start + name.name_len as usize;
        &self.arena[start..end]
    }

    pub fn to_parsed_record(&self, rec: &MftBatchRecord) -> ParsedMftRecord {
        let names = self
            .record_names(rec)
            .iter()
            .map(|n| ParsedFileName {
                parent_frn: n.parent_frn,
                name: self.name_str(n).to_string(),
                namespace: n.namespace,
                win_attrs: n.win_attrs,
                fallback_size: n.fallback_size,
                fallback_alloc_size: n.fallback_alloc_size,
                fallback_mtime: n.fallback_mtime,
            })
            .collect();
        ParsedMftRecord {
            frn: rec.frn,
            base_frn: rec.base_frn,
            is_dir: rec.is_dir,
            is_cloud_placeholder: rec.is_cloud_placeholder,
            modified_unix: rec.modified_unix,
            data_size: rec.data_size,
            alloc_size: rec.alloc_size,
            names,
        }
    }

    /// Parses one MFT record in-place directly into the reusable batch buffers, skipping
    /// DOS 8.3 alias decoding when a Win32/POSIX name exists for the same parent directory.
    pub fn parse_record(&mut self, record_index: u64, record: &mut [u8]) -> bool {
        if !apply_usa_fixup(record) {
            return false;
        }

        let Some(flags_bytes) = record.get(22..24).and_then(|s| s.try_into().ok()) else {
            return false;
        };
        let flags = u16::from_le_bytes(flags_bytes);
        if flags & MFT_FLAG_IN_USE == 0 {
            return false;
        }
        let is_dir = flags & MFT_FLAG_DIRECTORY != 0;

        let Some(used_bytes) = record.get(24..28).and_then(|s| s.try_into().ok()) else {
            return false;
        };
        let bytes_used = u32::from_le_bytes(used_bytes) as usize;
        let max_len = bytes_used.min(record.len());
        let Some(first_bytes) = record.get(20..22).and_then(|s| s.try_into().ok()) else {
            return false;
        };
        let first_attr = u16::from_le_bytes(first_bytes) as usize;
        if first_attr >= max_len {
            return false;
        }

        let Some(base_bytes) = record.get(32..40).and_then(|s| s.try_into().ok()) else {
            return false;
        };
        let base_frn = u64::from_le_bytes(base_bytes) & FRN_MASK;

        let mut modified_unix = 0i64;
        let mut si_attrs = 0u32;
        let mut data_size: Option<u64> = None;
        let mut alloc_size: Option<u64> = None;
        let mut wof_alloc_size: Option<u64> = None;
        self.raw_spans.clear();

        let mut offset = first_attr;
        while offset + 8 <= max_len {
            let attr_type = u32::from_le_bytes(record[offset..offset + 4].try_into().unwrap());
            if attr_type == ATTR_END {
                break;
            }
            let attr_len =
                u32::from_le_bytes(record[offset + 4..offset + 8].try_into().unwrap()) as usize;
            if attr_len < 16 || offset + attr_len > max_len {
                break;
            }

            let attr = &record[offset..offset + attr_len];
            let non_resident = attr[8];
            let attr_name_len = attr[9];

            match attr_type {
                ATTR_STANDARD_INFORMATION if non_resident == 0 && attr.len() >= 24 => {
                    let val_len = u32::from_le_bytes(attr[16..20].try_into().unwrap()) as usize;
                    let val_off = u16::from_le_bytes(attr[20..22].try_into().unwrap()) as usize;
                    if val_len >= 16 && val_off + 16 <= attr.len() {
                        let ft =
                            i64::from_le_bytes(attr[val_off + 8..val_off + 16].try_into().unwrap());
                        modified_unix = filetime_to_unix_secs(ft);
                    }
                    if val_len >= 36 && val_off + 36 <= attr.len() {
                        si_attrs = u32::from_le_bytes(
                            attr[val_off + 32..val_off + 36].try_into().unwrap(),
                        );
                    }
                }
                ATTR_FILE_NAME if non_resident == 0 && attr.len() >= 24 => {
                    let val_len = u32::from_le_bytes(attr[16..20].try_into().unwrap()) as usize;
                    let val_off = u16::from_le_bytes(attr[20..22].try_into().unwrap()) as usize;
                    if val_len >= 66 && val_off + val_len <= attr.len() {
                        let body = &attr[val_off..val_off + val_len];
                        let parent_frn =
                            u64::from_le_bytes(body[0..8].try_into().unwrap()) & FRN_MASK;
                        let fn_mtime_ft = i64::from_le_bytes(body[16..24].try_into().unwrap());
                        let fn_alloc_size = u64::from_le_bytes(body[40..48].try_into().unwrap());
                        let real_size = u64::from_le_bytes(body[48..56].try_into().unwrap());
                        let win_attrs = u32::from_le_bytes(body[56..60].try_into().unwrap());
                        let name_chars = body[64] as usize;
                        let namespace = body[65];

                        let name_byte_start = offset + val_off + 66;
                        let name_byte_end = name_byte_start + name_chars * 2;
                        if 66 + name_chars * 2 <= body.len() {
                            self.raw_spans.push(RawNameSpan {
                                parent_frn,
                                namespace,
                                win_attrs,
                                fallback_size: real_size,
                                fallback_alloc_size: fn_alloc_size,
                                fallback_mtime: filetime_to_unix_secs(fn_mtime_ft),
                                byte_start: name_byte_start,
                                byte_end: name_byte_end,
                            });
                        }
                    }
                }
                ATTR_DATA if attr_name_len == 0 => {
                    if non_resident == 0 && attr.len() >= 20 {
                        let val_len = u32::from_le_bytes(attr[16..20].try_into().unwrap()) as u64;
                        data_size = Some(val_len);
                        alloc_size = Some(val_len);
                    } else if non_resident == 1 && attr.len() >= 56 {
                        let lowest_vcn = i64::from_le_bytes(attr[16..24].try_into().unwrap());
                        if lowest_vcn == 0 {
                            let attr_flags = u16::from_le_bytes(attr[12..14].try_into().unwrap());
                            let run_off =
                                u16::from_le_bytes(attr[32..34].try_into().unwrap()) as usize;
                            let comp_unit = u16::from_le_bytes(attr[34..36].try_into().unwrap());
                            let allocated_len =
                                u64::from_le_bytes(attr[40..48].try_into().unwrap());
                            let real_size = u64::from_le_bytes(attr[48..56].try_into().unwrap());
                            let phys = if (attr_flags & (ATTR_FLAG_COMPRESSED | ATTR_FLAG_SPARSE)
                                != 0)
                                && comp_unit > 0
                                && run_off >= 72
                                && attr.len() >= 72
                            {
                                u64::from_le_bytes(attr[64..72].try_into().unwrap())
                            } else {
                                allocated_len
                            };
                            data_size = Some(real_size);
                            alloc_size = Some(phys);
                        }
                    }
                }
                ATTR_DATA if attr_name_len == 17 && attr.len() >= 24 => {
                    let name_off = u16::from_le_bytes(attr[10..12].try_into().unwrap()) as usize;
                    let name_end = name_off + (attr_name_len as usize) * 2;
                    if name_end <= attr.len()
                        && eq_utf16_ascii(&attr[name_off..name_end], b"WofCompressedData")
                    {
                        if non_resident == 0 && attr.len() >= 20 {
                            let val_len =
                                u32::from_le_bytes(attr[16..20].try_into().unwrap()) as u64;
                            wof_alloc_size = Some(val_len);
                        } else if non_resident == 1 && attr.len() >= 56 {
                            let lowest_vcn = i64::from_le_bytes(attr[16..24].try_into().unwrap());
                            if lowest_vcn == 0 {
                                let attr_flags =
                                    u16::from_le_bytes(attr[12..14].try_into().unwrap());
                                let run_off =
                                    u16::from_le_bytes(attr[32..34].try_into().unwrap()) as usize;
                                let comp_unit =
                                    u16::from_le_bytes(attr[34..36].try_into().unwrap());
                                let phys =
                                    if (attr_flags & (ATTR_FLAG_COMPRESSED | ATTR_FLAG_SPARSE) != 0)
                                        && comp_unit > 0
                                        && run_off >= 72
                                        && attr.len() >= 72
                                    {
                                        u64::from_le_bytes(attr[64..72].try_into().unwrap())
                                    } else {
                                        u64::from_le_bytes(attr[40..48].try_into().unwrap())
                                    };
                                wof_alloc_size = Some(phys);
                            }
                        }
                    }
                }
                _ => {}
            }

            offset += attr_len;
        }

        let has_recall =
            si_attrs & (WIN_ATTR_RECALL_ON_OPEN | WIN_ATTR_RECALL_ON_DATA_ACCESS) != 0;
        let is_cloud_placeholder =
            has_recall || ((si_attrs & WIN_ATTR_OFFLINE != 0) && alloc_size.unwrap_or(0) == 0);

        if is_cloud_placeholder {
            alloc_size = Some(0);
        } else if let Some(wof) = wof_alloc_size {
            if wof > 0 {
                alloc_size = Some(wof);
            }
        }

        let names_start = self.names.len() as u32;
        for span in &self.raw_spans {
            if span.namespace == NAMESPACE_DOS
                && self.raw_spans.iter().any(|other| {
                    other.parent_frn == span.parent_frn && other.namespace != NAMESPACE_DOS
                })
            {
                continue;
            }
            let name_off = self.arena.len() as u32;
            decode_utf16le_into(
                &record[span.byte_start..span.byte_end],
                &mut self.utf16_scratch,
                &mut self.arena,
            );
            let name_len = (self.arena.len() as u32 - name_off) as u16;
            self.names.push(MftBatchName {
                parent_frn: span.parent_frn,
                name_off,
                name_len,
                namespace: span.namespace,
                win_attrs: span.win_attrs,
                fallback_size: span.fallback_size,
                fallback_alloc_size: span.fallback_alloc_size,
                fallback_mtime: span.fallback_mtime,
            });
        }
        let names_len = (self.names.len() as u32 - names_start) as u16;

        self.records.push(MftBatchRecord {
            frn: record_index,
            base_frn,
            is_dir,
            is_cloud_placeholder,
            modified_unix,
            data_size,
            alloc_size,
            names_start,
            names_len,
        });
        true
    }
}

/// Decodes little-endian UTF-16 bytes into `out`, using a zero-scratch ASCII fast path.
#[inline]
pub fn decode_utf16le_into(bytes: &[u8], utf16_scratch: &mut Vec<u16>, out: &mut String) {
    let mut is_ascii = true;
    for chunk in bytes.chunks_exact(2) {
        if chunk[1] != 0 || chunk[0] >= 0x80 {
            is_ascii = false;
            break;
        }
    }
    if is_ascii {
        out.reserve(bytes.len() / 2);
        // SAFETY: verified every code unit is 0x0000..=0x007F (valid single-byte ASCII/UTF-8).
        let buf = unsafe { out.as_mut_vec() };
        for chunk in bytes.chunks_exact(2) {
            buf.push(chunk[0]);
        }
        return;
    }
    utf16_scratch.clear();
    utf16_scratch.reserve(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        utf16_scratch.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    for ch in std::char::decode_utf16(utf16_scratch.iter().copied()) {
        out.push(ch.unwrap_or('\u{FFFD}'));
    }
}

/// Applies the NTFS Update Sequence Array (USA) fixup to a mutable MFT record buffer.
/// Returns `false` if the signature is missing or a sector tail fails verification.
pub fn apply_usa_fixup(record: &mut [u8]) -> bool {
    if record.len() < 48 {
        return false;
    }
    let magic = u32::from_le_bytes(record[0..4].try_into().unwrap());
    if magic != FILE_RECORD_MAGIC {
        return false;
    }

    let usa_offset = u16::from_le_bytes(record[4..6].try_into().unwrap()) as usize;
    let usa_count = u16::from_le_bytes(record[6..8].try_into().unwrap()) as usize;

    if usa_count < 2 || usa_offset + usa_count * 2 > record.len() {
        return false;
    }

    let usn = &record[usa_offset..usa_offset + 2];
    let usn_bytes = [usn[0], usn[1]];

    for sector_idx in 1..usa_count {
        let tail_offset = sector_idx * 512 - 2;
        if tail_offset + 2 > record.len() {
            return false;
        }
        if record[tail_offset] != usn_bytes[0] || record[tail_offset + 1] != usn_bytes[1] {
            return false;
        }
        let fixup_pos = usa_offset + sector_idx * 2;
        record[tail_offset] = record[fixup_pos];
        record[tail_offset + 1] = record[fixup_pos + 1];
    }

    true
}

/// Parses a single MFT record in-place (performing USA fixup first).
/// Returns `None` if the record is unused, corrupt, or invalid.
pub fn parse_mft_record(record_index: u64, record: &mut [u8]) -> Option<ParsedMftRecord> {
    let mut batch = MftChunkBatch::with_capacity(1);
    if !batch.parse_record(record_index, record) {
        return None;
    }
    batch.records.first().map(|rec| batch.to_parsed_record(rec))
}

#[inline]
fn eq_utf16_ascii(utf16_le: &[u8], ascii: &[u8]) -> bool {
    if utf16_le.len() != ascii.len() * 2 {
        return false;
    }
    utf16_le
        .chunks_exact(2)
        .zip(ascii.iter())
        .all(|(pair, &b)| pair[0] == b && pair[1] == 0)
}

/// Filters `$FILE_NAME` attributes so DOS 8.3 short aliases are suppressed whenever a
/// Win32 or POSIX name exists for the same parent directory.
pub fn select_canonical_names(names: &[ParsedFileName]) -> Vec<&ParsedFileName> {
    let mut out = Vec::with_capacity(names.len());
    for candidate in names {
        if candidate.namespace == NAMESPACE_DOS {
            let has_long_sibling = names.iter().any(|other| {
                other.parent_frn == candidate.parent_frn
                    && other.namespace != NAMESPACE_DOS
            });
            if has_long_sibling {
                continue;
            }
        }
        out.push(candidate);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_mft_record_with_usa_fixup_and_dos_suppression() {
        let mut rec = vec![0u8; 1024];
        // "FILE"
        rec[0..4].copy_from_slice(&FILE_RECORD_MAGIC.to_le_bytes());
        // USA offset = 48, USA count = 3 (header + 2 sectors)
        rec[4..6].copy_from_slice(&48u16.to_le_bytes());
        rec[6..8].copy_from_slice(&3u16.to_le_bytes());
        // First attr offset = 56
        rec[20..22].copy_from_slice(&56u16.to_le_bytes());
        // Flags = IN_USE
        rec[22..24].copy_from_slice(&MFT_FLAG_IN_USE.to_le_bytes());

        // Write USA array at 48..54: USN = 0x1234, sector1 tail = 0xABCD, sector2 tail = 0x0000
        rec[48..50].copy_from_slice(&0x1234u16.to_le_bytes());
        rec[50..52].copy_from_slice(&0xABCDu16.to_le_bytes());
        rec[52..54].copy_from_slice(&0x0000u16.to_le_bytes());
        rec[510..512].copy_from_slice(&0x1234u16.to_le_bytes());
        rec[1022..1024].copy_from_slice(&0x1234u16.to_le_bytes());

        let mut pos = 56;
        // $STANDARD_INFORMATION (type 0x10, resident, len 48, val_len 16, val_off 24)
        rec[pos..pos + 4].copy_from_slice(&ATTR_STANDARD_INFORMATION.to_le_bytes());
        rec[pos + 4..pos + 8].copy_from_slice(&48u32.to_le_bytes());
        rec[pos + 16..pos + 20].copy_from_slice(&16u32.to_le_bytes());
        rec[pos + 20..pos + 22].copy_from_slice(&24u16.to_le_bytes());
        // 2023-11-14 22:13:20 UTC -> 1_700_000_000 unix -> FILETIME 133444736000000000
        let ft: i64 = (1_700_000_000 + 11_644_473_600) * 10_000_000;
        rec[pos + 24 + 8..pos + 24 + 16].copy_from_slice(&ft.to_le_bytes());
        pos += 48;

        // Helper to write $FILE_NAME attribute
        let write_fn = |buf: &mut [u8], p: usize, parent: u64, ns: u8, s: &str| -> usize {
            let utf16: Vec<u16> = s.encode_utf16().collect();
            let val_len = 66 + utf16.len() * 2;
            let total_len = ((24 + val_len + 7) / 8) * 8;
            buf[p..p + 4].copy_from_slice(&ATTR_FILE_NAME.to_le_bytes());
            buf[p + 4..p + 8].copy_from_slice(&(total_len as u32).to_le_bytes());
            buf[p + 16..p + 20].copy_from_slice(&(val_len as u32).to_le_bytes());
            buf[p + 20..p + 22].copy_from_slice(&24u16.to_le_bytes());
            let b = p + 24;
            buf[b..b + 8].copy_from_slice(&parent.to_le_bytes());
            buf[b + 56..b + 60].copy_from_slice(&0x20u32.to_le_bytes());
            buf[b + 64] = utf16.len() as u8;
            buf[b + 65] = ns;
            for (i, ch) in utf16.iter().enumerate() {
                buf[b + 66 + i * 2..b + 66 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
            }
            p + total_len
        };

        pos = write_fn(&mut rec, pos, 5, NAMESPACE_DOS, "VERYLO~1.TXT");
        pos = write_fn(&mut rec, pos, 5, NAMESPACE_WIN32, "VeryLongDocument.txt");

        // Non-resident unnamed $DATA (len 64, real size = 123456)
        rec[pos..pos + 4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        rec[pos + 4..pos + 8].copy_from_slice(&64u32.to_le_bytes());
        rec[pos + 8] = 1; // non-resident
        rec[pos + 48..pos + 56].copy_from_slice(&123_456u64.to_le_bytes());
        pos += 64;

        // End marker
        rec[pos..pos + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        let used = (pos + 8) as u32;
        rec[24..28].copy_from_slice(&used.to_le_bytes());

        let parsed = parse_mft_record(42, &mut rec).expect("valid record");
        assert_eq!(parsed.frn, 42);
        assert_eq!(parsed.data_size, Some(123_456));
        assert_eq!(parsed.modified_unix, 1_700_000_000);
        let canonical = select_canonical_names(&parsed.names);
        assert_eq!(canonical.len(), 1);
        assert_eq!(canonical[0].name, "VeryLongDocument.txt");
    }
}
