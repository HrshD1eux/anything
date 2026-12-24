use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use anything_core::{SearchIndex, VolumeInfo, FLAG_DELETED, FLAG_DIR, NO_PARENT};

/// Exports a `SearchIndex` volume root in standard `ncdu` JSON export v1 format,
/// readable both by `anything-cli --du -f` and upstream `ncdu -f`.
pub fn export_ncdu_json(index: &SearchIndex, out_path: &Path) -> Result<usize> {
    let file = File::create(out_path)
        .with_context(|| format!("failed to create {}", out_path.display()))?;
    let mut w = BufWriter::with_capacity(128 * 1024, file);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ver = env!("CARGO_PKG_VERSION");

    write!(
        w,
        "[1,0,{{\"progname\":\"anything\",\"progver\":\"{ver}\",\"timestamp\":{ts}}}"
    )?;

    let mut written_items = 0usize;
    if let Some(vol) = index.volumes.first() {
        let rid = vol.root_entry_id;
        let root_name = if vol.root_label.is_empty() {
            "/"
        } else {
            vol.root_label.as_str()
        };
        write!(w, ",[{{\"name\":{}}}", json_escape(root_name))?;
        written_items += write_dir_children_iterative(index, rid, &mut w)?;
        write!(w, "]")?;
    }
    write!(w, "]")?;
    w.flush()?;
    Ok(written_items)
}

fn write_dir_children_iterative(
    index: &SearchIndex,
    root_dir_id: u32,
    w: &mut BufWriter<File>,
) -> Result<usize> {
    enum Step {
        Visit(u32),
        CloseDir,
    }
    let mut stack: Vec<Step> = Vec::new();
    let push_children = |dir_id: u32, st: &mut Vec<Step>| {
        let mut children = Vec::new();
        let mut c = index.first_child[dir_id as usize];
        while c != NO_PARENT {
            if index.is_live(c) {
                children.push(c);
            }
            c = index.next_sibling[c as usize];
        }
        for &cid in children.iter().rev() {
            st.push(Step::Visit(cid));
        }
    };

    push_children(root_dir_id, &mut stack);
    let mut count = 0usize;

    while let Some(step) = stack.pop() {
        match step {
            Step::CloseDir => write!(w, "]")?,
            Step::Visit(id) => {
                let idx = id as usize;
                if idx >= index.flags.len() || (index.flags[idx] & FLAG_DELETED != 0) {
                    continue;
                }
                count += 1;
                let name = index.name(id);
                if index.is_dir(id) {
                    write!(w, ",[{{\"name\":{}}}", json_escape(name))?;
                    stack.push(Step::CloseDir);
                    push_children(id, &mut stack);
                } else {
                    let asize = index.entry_size(id);
                    let dsize = index.disk_size(id);
                    write!(
                        w,
                        ",{{\"name\":{},\"asize\":{asize},\"dsize\":{dsize}}}",
                        json_escape(name)
                    )?;
                }
            }
        }
    }
    Ok(count)
}

/// Imports a standard `ncdu` v1 JSON scan file (`[1, 0, {...}, [...]]`) into an in-memory `SearchIndex`.
pub fn import_ncdu_json(path: &Path) -> Result<SearchIndex> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut buf = String::new();
    BufReader::new(file).read_to_string(&mut buf)?;

    let mut p = JsonParser {
        bytes: buf.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    p.expect_byte(b'[')?;
    let _major = p.parse_u64()?;
    p.expect_comma()?;
    let _minor = p.parse_u64()?;
    p.expect_comma()?;
    p.skip_value(0)?; // metadata header object

    let mut index = SearchIndex::with_capacity(16_384);
    p.skip_ws();
    if p.peek() == Some(b',') {
        p.pos += 1;
        p.parse_ncdu_root(&mut index)?;
    }
    index.shrink_to_fit();
    Ok(index)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\n' | b'\r' | b'\t') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<()> {
        self.skip_ws();
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            other => anyhow::bail!("expected '{}', found {:?} at {}", expected as char, other, self.pos),
        }
    }

    fn expect_comma(&mut self) -> Result<()> {
        self.expect_byte(b',')
    }

    fn parse_u64(&mut self) -> Result<u64> {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])?;
        Ok(s.parse::<u64>()?)
    }

    fn parse_string(&mut self) -> Result<String> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let esc = self
                    .peek()
                    .ok_or_else(|| anyhow::anyhow!("unterminated JSON escape"))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'u' => {
                        if self.pos + 4 <= self.bytes.len() {
                            let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])?;
                            self.pos += 4;
                            if let Ok(code) = u32::from_str_radix(hex, 16) {
                                if let Some(ch) = char::from_u32(code) {
                                    out.push(ch);
                                }
                            }
                        }
                    }
                    other => out.push(other as char),
                }
            } else if b < 0x80 {
                out.push(b as char);
            } else {
                // Decode multi-byte UTF-8 sequence cleanly
                let seq_start = self.pos - 1;
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] >= 0x80
                    && (self.bytes[self.pos] & 0xC0) == 0x80
                {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.bytes[seq_start..self.pos])
                    .unwrap_or("\u{FFFD}");
                out.push_str(s);
            }
        }
        anyhow::bail!("unterminated JSON string")
    }

    fn parse_item_obj(&mut self) -> Result<(String, u64, u64)> {
        self.expect_byte(b'{')?;
        let mut name = String::new();
        let mut asize = 0u64;
        let mut dsize: Option<u64> = None;

        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok((name, asize, 0));
        }

        loop {
            let key = self.parse_string()?;
            self.expect_byte(b':')?;
            match key.as_str() {
                "name" => name = self.parse_string()?,
                "asize" => asize = self.parse_u64()?,
                "dsize" => dsize = Some(self.parse_u64()?),
                _ => self.skip_value(0)?,
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                other => anyhow::bail!("malformed object near {:?}", other),
            }
        }
        Ok((name, asize, dsize.unwrap_or(asize)))
    }

    fn parse_ncdu_root(&mut self, index: &mut SearchIndex) -> Result<()> {
        self.expect_byte(b'[')?;
        let (root_name, _, _) = self.parse_item_obj()?;
        let label = if root_name.is_empty() {
            "/".to_string()
        } else {
            root_name
        };
        let vid = index.add_volume(VolumeInfo {
            id: 0,
            root_label: label,
            volume_guid: String::new(),
            journal_id: 0,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: false,
        });
        let root_id = index.insert_entry(vid, None, NO_PARENT, ".", 0, 0, FLAG_DIR);
        index.volumes[vid as usize].root_entry_id = root_id;
        self.parse_dir_children(index, vid, root_id, 1)
    }

    fn parse_dir_children(
        &mut self,
        index: &mut SearchIndex,
        vid: u16,
        parent_id: u32,
        depth: usize,
    ) -> Result<()> {
        if depth > 256 {
            anyhow::bail!("ncdu JSON nesting exceeded max depth");
        }
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    match self.peek() {
                        Some(b'[') => {
                            self.pos += 1;
                            let (dir_name, _, _) = self.parse_item_obj()?;
                            let did = if dir_name.is_empty() {
                                parent_id
                            } else {
                                index.insert_entry(vid, None, parent_id, &dir_name, 0, 0, FLAG_DIR)
                            };
                            self.parse_dir_children(index, vid, did, depth + 1)?;
                        }
                        Some(b'{') => {
                            let (fname, asize, dsize) = self.parse_item_obj()?;
                            if !fname.is_empty() {
                                let fid =
                                    index.insert_entry(vid, None, parent_id, &fname, asize, 0, 0);
                                if dsize != asize {
                                    index.set_disk_size(fid, dsize);
                                }
                            }
                        }
                        other => anyhow::bail!("unexpected item in ncdu dir array: {:?}", other),
                    }
                }
                other => anyhow::bail!("unexpected token in ncdu dir: {:?}", other),
            }
        }
    }

    fn skip_value(&mut self, depth: usize) -> Result<()> {
        if depth > 128 {
            anyhow::bail!("JSON nesting too deep");
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let _ = self.parse_string()?;
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    let _ = self.parse_string()?;
                    self.expect_byte(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            break;
                        }
                        other => anyhow::bail!("malformed skipped object near {:?}", other),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        other => anyhow::bail!("malformed skipped array near {:?}", other),
                    }
                }
            }
            Some(_) => {
                while let Some(b) = self.peek() {
                    if matches!(b, b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t') {
                        break;
                    }
                    self.pos += 1;
                }
            }
            None => anyhow::bail!("unexpected EOF in JSON"),
        }
        Ok(())
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use anything_query::{compute_all_folder_totals, query_disk_usage};

    #[test]
    fn ncdu_json_export_and_import_roundtrip() {
        let mut idx = SearchIndex::with_capacity(16);
        let vid = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: "/var/log".into(),
            volume_guid: String::new(),
            journal_id: 0,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: false,
        });
        let root = idx.insert_entry(vid, None, NO_PARENT, ".", 0, 0, FLAG_DIR);
        idx.volumes[0].root_entry_id = root;
        let nginx = idx.insert_entry(vid, None, root, "nginx", 0, 0, FLAG_DIR);
        let f1 = idx.insert_entry(vid, None, nginx, "access.log", 2048, 0, 0);
        idx.set_disk_size(f1, 4096);
        let _f2 = idx.insert_entry(vid, None, root, "syslog", 1024, 0, 0);

        let p = std::env::temp_dir().join(format!("anything_ncdu_{}.json", std::process::id()));
        let count = export_ncdu_json(&idx, &p).unwrap();
        assert_eq!(count, 3);

        let loaded = import_ncdu_json(&p).unwrap();
        let _ = std::fs::remove_file(&p);

        assert_eq!(loaded.volumes[0].root_label, "/var/log");
        assert_eq!(loaded.live_count, 4);
        let totals = compute_all_folder_totals(&loaded);
        let du = query_disk_usage(&loaded, &totals, Some(loaded.volumes[0].root_entry_id), 100);
        assert_eq!(du.total_size, 5120);
        assert_eq!(du.items.len(), 2);
    }
}
