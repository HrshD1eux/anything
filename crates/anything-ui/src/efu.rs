use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anything_core::{SearchIndex, VolumeInfo, FLAG_DIR, FLAG_HIDDEN, FLAG_SYSTEM, NO_PARENT};

/// Parses an `.efu` file list (`Filename,Size,Date Modified,Date Created,Attributes`)
/// into an in-memory `SearchIndex` with full folder hierarchy preserved.
pub fn load_efu_index(path: &Path) -> Result<SearchIndex, String> {
    let file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let reader = BufReader::new(file);

    let mut idx = SearchIndex::with_capacity(4096);
    let mut vol_cache: HashMap<String, (u16, u32)> = HashMap::new();
    let mut dir_cache: HashMap<(u16, String), u32> = HashMap::new();

    for (line_no, line_res) in reader.lines().enumerate() {
        let line = line_res.map_err(|e| format!("read error at line {}: {e}", line_no + 1))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if line_no == 0 && trimmed.to_ascii_lowercase().starts_with("filename,") {
            continue;
        }
        let cols = parse_csv_row(trimmed);
        if cols.is_empty() || cols[0].is_empty() {
            continue;
        }
        let full_path = &cols[0];
        let size = cols.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let ft = cols.get(2).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        let modified = if ft >= 116_444_736_000_000_000 {
            (ft / 10_000_000) - 11_644_473_600
        } else {
            ft.max(0)
        };
        let attrs = cols.get(4).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let mut flags = 0u8;
        if attrs & 16 != 0 {
            flags |= FLAG_DIR;
        }
        if attrs & 2 != 0 {
            flags |= FLAG_HIDDEN;
        }
        if attrs & 4 != 0 {
            flags |= FLAG_SYSTEM;
        }

        let (vol_label, rel_parts) = split_volume_and_parts(full_path);
        let (vol_id, root_entry) = if let Some(&pair) = vol_cache.get(&vol_label) {
            pair
        } else {
            let vid = idx.add_volume(VolumeInfo {
                id: 0,
                root_label: vol_label.clone(),
                volume_guid: String::new(),
                journal_id: 0,
                next_usn: 0,
                root_entry_id: 0,
                is_ntfs: false,
            });
            let rid = idx.insert_entry(vid, None, NO_PARENT, ".", 0, 0, FLAG_DIR);
            idx.volumes[vid as usize].root_entry_id = rid;
            vol_cache.insert(vol_label.clone(), (vid, rid));
            (vid, rid)
        };

        if rel_parts.is_empty() {
            continue;
        }

        let mut parent_id = root_entry;
        let mut accum = String::new();
        for (i, part) in rel_parts.iter().enumerate() {
            let is_last = i + 1 == rel_parts.len();
            if !accum.is_empty() {
                accum.push('/');
            }
            accum.push_str(part);

            if is_last {
                let id = idx.insert_entry(vol_id, None, parent_id, part, size, modified, flags);
                if flags & FLAG_DIR != 0 {
                    dir_cache.insert((vol_id, accum.to_ascii_lowercase()), id);
                }
            } else {
                let key = (vol_id, accum.to_ascii_lowercase());
                if let Some(&existing_dir) = dir_cache.get(&key) {
                    parent_id = existing_dir;
                } else {
                    let did = idx.insert_entry(vol_id, None, parent_id, part, 0, 0, FLAG_DIR);
                    dir_cache.insert(key, did);
                    parent_id = did;
                }
            }
        }
    }

    idx.shrink_to_fit();
    Ok(idx)
}

fn split_volume_and_parts(full: &str) -> (String, Vec<String>) {
    let clean = full.replace('\\', "/");
    if clean.len() >= 2 && clean.as_bytes()[1] == b':' {
        let drive = format!("{}:", clean.as_bytes()[0] as char);
        let rest = clean[2..].trim_start_matches('/');
        let parts = rest
            .split('/')
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        (drive, parts)
    } else if clean.starts_with('/') {
        let parts = clean
            .trim_start_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        ("/".into(), parts)
    } else {
        let parts = clean
            .split('/')
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        ("EFU:".into(), parts)
    }
}

fn parse_csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' && cur.is_empty() {
            in_quotes = true;
        } else if c == ',' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use anything_query::{execute_query, QueryOptions};
    use std::io::Write;

    #[test]
    fn parses_efu_and_supports_instant_query() {
        let dir = std::env::temp_dir().join(format!("anything_efu_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let efu_path = dir.join("sample.efu");
        let mut f = File::create(&efu_path).unwrap();
        writeln!(f, "Filename,Size,Date Modified,Date Created,Attributes").unwrap();
        writeln!(
            f,
            "\"C:\\Projects\\Anything\\notes, v1.txt\",2048,133500000000000000,133500000000000000,32"
        )
        .unwrap();
        writeln!(f, "\"C:\\Projects\\Anything\\docs\",0,0,0,16").unwrap();

        let idx = load_efu_index(&efu_path).unwrap();
        let out = execute_query(&idx, "notes", &QueryOptions::default(), None);
        assert_eq!(out.total_hits, 1);
        assert_eq!(out.rows[0].name, "notes, v1.txt");
        assert_eq!(out.rows[0].size, 2048);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
