use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::exec::is_cloud_placeholder;

#[derive(Debug, Default, Clone)]
pub struct AudioTags {
    pub title: String,
    pub artist: String,
    pub album: String,
}

/// Computes a canonical FNV-1a signature + readable label for audio files sharing
/// the same `(artist, title)` tags (or `title` alone when artist tag is missing).
pub fn audio_tag_signature(path: &Path) -> Option<(u64, String)> {
    if is_cloud_placeholder(path) {
        return None;
    }
    let tags = read_audio_tags(path)?;
    let title_clean = normalize_tag_tokens(&tags.title);
    if title_clean.len() < 2 {
        return None;
    }
    let artist_clean = normalize_tag_tokens(&tags.artist);
    let label = if artist_clean.is_empty() {
        tags.title.trim().to_string()
    } else {
        format!("{} - {}", tags.artist.trim(), tags.title.trim())
    };

    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in artist_clean.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= b'|' as u64;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    for b in title_clean.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some((hash, label))
}

fn normalize_tag_tokens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

pub fn read_audio_tags(path: &Path) -> Option<AudioTags> {
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; 64 * 1024];
    let n = f.read(&mut head).ok()?;
    let buf = &head[..n];

    if buf.starts_with(b"ID3") {
        if let Some(tags) = parse_id3v2(buf) {
            if !tags.title.trim().is_empty() {
                return Some(tags);
            }
        }
    } else if buf.starts_with(b"fLaC") {
        if let Some(tags) = parse_flac_vorbis(buf) {
            if !tags.title.trim().is_empty() {
                return Some(tags);
            }
        }
    } else if buf.starts_with(b"OggS") {
        if let Some(tags) = parse_ogg_vorbis(buf) {
            if !tags.title.trim().is_empty() {
                return Some(tags);
            }
        }
    } else if buf.len() >= 12 && &buf[4..8] == b"ftyp" {
        if let Some(tags) = parse_mp4_ilst(&mut f) {
            if !tags.title.trim().is_empty() {
                return Some(tags);
            }
        }
    }

    // Fallback: trailing ID3v1 128-byte tag ("TAG" at EOF - 128)
    let len = f.metadata().ok()?.len();
    if len >= 128 && f.seek(SeekFrom::End(-128)).is_ok() {
        let mut tail = [0u8; 128];
        if f.read_exact(&mut tail).is_ok() && &tail[0..3] == b"TAG" {
            let title = clean_latin1(&tail[3..33]);
            let artist = clean_latin1(&tail[33..63]);
            let album = clean_latin1(&tail[63..93]);
            if !title.is_empty() {
                return Some(AudioTags {
                    title,
                    artist,
                    album,
                });
            }
        }
    }
    None
}

fn parse_id3v2(buf: &[u8]) -> Option<AudioTags> {
    if buf.len() < 10 || &buf[0..3] != b"ID3" {
        return None;
    }
    let ver = buf[3];
    let tag_sz = (((buf[6] as usize) & 0x7f) << 21)
        | (((buf[7] as usize) & 0x7f) << 14)
        | (((buf[8] as usize) & 0x7f) << 7)
        | ((buf[9] as usize) & 0x7f);
    let end = (10 + tag_sz).min(buf.len());
    let mut pos = 10usize;
    let mut tags = AudioTags::default();

    if ver == 2 {
        while pos + 6 <= end {
            let id = &buf[pos..pos + 3];
            if id == [0, 0, 0] {
                break;
            }
            let sz = ((buf[pos + 3] as usize) << 16)
                | ((buf[pos + 4] as usize) << 8)
                | (buf[pos + 5] as usize);
            pos += 6;
            if sz == 0 || pos + sz > end {
                break;
            }
            let payload = &buf[pos..pos + sz];
            pos += sz;
            match id {
                b"TT2" => tags.title = decode_id3_text(payload),
                b"TP1" => tags.artist = decode_id3_text(payload),
                b"TAL" => tags.album = decode_id3_text(payload),
                _ => {}
            }
        }
    } else if ver == 3 || ver == 4 {
        while pos + 10 <= end {
            let id = &buf[pos..pos + 4];
            if id == [0, 0, 0, 0] {
                break;
            }
            let sz = if ver == 4 {
                (((buf[pos + 4] as usize) & 0x7f) << 21)
                    | (((buf[pos + 5] as usize) & 0x7f) << 14)
                    | (((buf[pos + 6] as usize) & 0x7f) << 7)
                    | ((buf[pos + 7] as usize) & 0x7f)
            } else {
                u32::from_be_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize
            };
            pos += 10;
            if sz == 0 || pos + sz > end {
                break;
            }
            let payload = &buf[pos..pos + sz];
            pos += sz;
            match id {
                b"TIT2" => tags.title = decode_id3_text(payload),
                b"TPE1" => tags.artist = decode_id3_text(payload),
                b"TALB" => tags.album = decode_id3_text(payload),
                _ => {}
            }
        }
    }
    Some(tags)
}

fn decode_id3_text(payload: &[u8]) -> String {
    if payload.is_empty() {
        return String::new();
    }
    let enc = payload[0];
    let rest = &payload[1..];
    match enc {
        0 => clean_latin1(rest),
        1 => decode_utf16_with_bom(rest),
        2 => decode_utf16_units(rest, false),
        3 => String::from_utf8_lossy(rest)
            .trim_end_matches('\0')
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

fn decode_utf16_with_bom(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        decode_utf16_units(&bytes[2..], true)
    } else if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        decode_utf16_units(&bytes[2..], false)
    } else {
        decode_utf16_units(bytes, true)
    }
}

fn decode_utf16_units(bytes: &[u8], le: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if le {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        })
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units).trim().to_string()
}

fn clean_latin1(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    bytes[..end]
        .iter()
        .map(|&b| b as char)
        .collect::<String>()
        .trim()
        .to_string()
}

fn parse_flac_vorbis(buf: &[u8]) -> Option<AudioTags> {
    let mut pos = 4usize;
    while pos + 4 <= buf.len() {
        let header = buf[pos];
        let is_last = (header & 0x80) != 0;
        let block_type = header & 0x7F;
        let len = ((buf[pos + 1] as usize) << 16)
            | ((buf[pos + 2] as usize) << 8)
            | (buf[pos + 3] as usize);
        pos += 4;
        if pos + len > buf.len() {
            break;
        }
        if block_type == 4 {
            return parse_vorbis_comment_block(&buf[pos..pos + len]);
        }
        pos += len;
        if is_last {
            break;
        }
    }
    None
}

fn parse_ogg_vorbis(buf: &[u8]) -> Option<AudioTags> {
    if let Some(p) = memchr::memmem::find(buf, b"\x03vorbis") {
        return parse_vorbis_comment_block(&buf[p + 7..]);
    }
    if let Some(p) = memchr::memmem::find(buf, b"OpusTags") {
        return parse_vorbis_comment_block(&buf[p + 8..]);
    }
    None
}

fn parse_vorbis_comment_block(data: &[u8]) -> Option<AudioTags> {
    if data.len() < 8 {
        return None;
    }
    let vendor_len = u32::from_le_bytes(data[0..4].try_into().ok()?) as usize;
    let mut pos = 4usize.checked_add(vendor_len)?;
    if pos + 4 > data.len() {
        return None;
    }
    let count = u32::from_le_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
    pos += 4;
    let mut tags = AudioTags::default();
    for _ in 0..count.min(256) {
        if pos + 4 > data.len() {
            break;
        }
        let item_len = u32::from_le_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        pos += 4;
        if pos + item_len > data.len() {
            break;
        }
        let s = String::from_utf8_lossy(&data[pos..pos + item_len]);
        pos += item_len;
        if let Some((k, v)) = s.split_once('=') {
            if k.eq_ignore_ascii_case("TITLE") {
                tags.title = v.trim().to_string();
            } else if k.eq_ignore_ascii_case("ARTIST") {
                tags.artist = v.trim().to_string();
            } else if k.eq_ignore_ascii_case("ALBUM") {
                tags.album = v.trim().to_string();
            }
        }
    }
    Some(tags)
}

fn parse_mp4_ilst(f: &mut File) -> Option<AudioTags> {
    let file_len = f.metadata().ok()?.len().min(64 * 1024 * 1024);
    f.seek(SeekFrom::Start(0)).ok()?;
    let mut top = vec![0u8; file_len.min(512 * 1024) as usize];
    let n = f.read(&mut top).ok()?;
    let slice = &top[..n];
    // Locate small ilst atoms quickly inside header (`©nam`, `©ART`, `©alb`)
    let mut tags = AudioTags::default();
    for (needle, field) in [
        (b"\xa9nam" as &[u8; 4], 0u8),
        (b"\xa9ART", 1u8),
        (b"\xa9alb", 2u8),
    ] {
        if let Some(pos) = memchr::memmem::find(slice, needle) {
            if let Some(val) = extract_mp4_data_atom(&slice[pos..]) {
                match field {
                    0 => tags.title = val,
                    1 => tags.artist = val,
                    _ => tags.album = val,
                }
            }
        }
    }
    Some(tags)
}

fn extract_mp4_data_atom(slice: &[u8]) -> Option<String> {
    let data_pos = memchr::memmem::find(&slice[..slice.len().min(512)], b"data")?;
    if data_pos < 4 || data_pos + 12 > slice.len() {
        return None;
    }
    let atom_sz = u32::from_be_bytes(slice[data_pos - 4..data_pos].try_into().ok()?) as usize;
    let payload_start = data_pos + 12;
    let payload_end = (data_pos - 4 + atom_sz).min(slice.len());
    if payload_start >= payload_end {
        return None;
    }
    Some(
        String::from_utf8_lossy(&slice[payload_start..payload_end])
            .trim_end_matches('\0')
            .trim()
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn matches_id3v2_mp3_and_flac_vorbis_with_same_artist_and_title() {
        let dir = std::env::temp_dir().join(format!("anything_audio_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Build synthetic ID3v2.3 MP3 with TIT2 + TPE1
        let mp3_path = dir.join("track_v0.mp3");
        let mut frames = Vec::new();
        for (fid, val) in [(b"TIT2", "Around The World"), (b"TPE1", "Daft Punk")] {
            frames.extend_from_slice(fid);
            let payload_len = 1 + val.len();
            frames.extend_from_slice(&(payload_len as u32).to_be_bytes());
            frames.extend_from_slice(&[0, 0]);
            frames.push(3); // UTF-8
            frames.extend_from_slice(val.as_bytes());
        }
        let sz = frames.len();
        let syncsafe = [
            ((sz >> 21) & 0x7f) as u8,
            ((sz >> 14) & 0x7f) as u8,
            ((sz >> 7) & 0x7f) as u8,
            (sz & 0x7f) as u8,
        ];
        let mut mp3 = File::create(&mp3_path).unwrap();
        mp3.write_all(b"ID3\x03\x00\x00").unwrap();
        mp3.write_all(&syncsafe).unwrap();
        mp3.write_all(&frames).unwrap();

        // Build synthetic FLAC with VorbisComment block
        let flac_path = dir.join("07_around_the_world_lossless.flac");
        let mut vc = Vec::new();
        vc.extend_from_slice(&0u32.to_le_bytes()); // empty vendor
        vc.extend_from_slice(&2u32.to_le_bytes()); // 2 comments
        for c in ["TITLE=Around the World!", "ARTIST=daft punk"] {
            vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
            vc.extend_from_slice(c.as_bytes());
        }
        let mut flac = File::create(&flac_path).unwrap();
        flac.write_all(b"fLaC").unwrap();
        let vlen = vc.len();
        flac.write_all(&[
            0x84,
            ((vlen >> 16) & 0xff) as u8,
            ((vlen >> 8) & 0xff) as u8,
            (vlen & 0xff) as u8,
        ])
        .unwrap();
        flac.write_all(&vc).unwrap();

        let sig1 = audio_tag_signature(&mp3_path).unwrap();
        let sig2 = audio_tag_signature(&flac_path).unwrap();
        assert_eq!(sig1.0, sig2.0);
        assert!(sig1.1.contains("Daft Punk"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
