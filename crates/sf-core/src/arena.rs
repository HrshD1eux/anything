use rkyv::{Archive, Deserialize, Serialize};

/// Byte span inside a contiguous UTF-8 arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Archive, Serialize, Deserialize)]
pub struct NameSpan {
    pub offset: u32,
    pub len: u16,
}

impl NameSpan {
    pub const EMPTY: Self = Self { offset: 0, len: 0 };
}

/// Contiguous byte slab storing filenames without per-entry heap allocations.
#[derive(Debug, Default, Clone, Archive, Serialize, Deserialize)]
pub struct StringArena {
    bytes: Vec<u8>,
}

impl StringArena {
    pub fn with_capacity(bytes_cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(bytes_cap),
        }
    }

    /// Appends a UTF-8 string and returns its span.
    /// Names longer than u16::MAX bytes are truncated at a valid UTF-8 boundary.
    pub fn push(&mut self, s: &str) -> NameSpan {
        let mut slice = s.as_bytes();
        if slice.len() > u16::MAX as usize {
            let mut end = u16::MAX as usize;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            slice = &slice[..end];
        }
        let offset = self.bytes.len() as u32;
        let len = slice.len() as u16;
        self.bytes.extend_from_slice(slice);
        NameSpan { offset, len }
    }

    #[inline]
    pub fn get(&self, span: NameSpan) -> &str {
        let start = span.offset as usize;
        let end = start + span.len as usize;
        // SAFETY: only valid UTF-8 slices are pushed via `push`.
        unsafe { std::str::from_utf8_unchecked(&self.bytes[start..end]) }
    }

    #[inline]
    pub fn get_bytes(&self, span: NameSpan) -> &[u8] {
        let start = span.offset as usize;
        let end = start + span.len as usize;
        &self.bytes[start..end]
    }

    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    pub fn clear(&mut self) {
        self.bytes.clear();
    }
}

/// Computes a fast case-insensitive FNV-1a hash of a file's extension (without leading dot).
/// Returns 0 if there is no extension.
#[inline]
pub fn hash_extension(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let Some(dot_pos) = memchr::memrchr(b'.', bytes) else {
        return 0;
    };
    if dot_pos == 0 || dot_pos + 1 >= bytes.len() {
        return 0;
    }
    hash_ext_bytes(&bytes[dot_pos + 1..])
}

/// Computes the exact same lowercase FNV-1a hash directly from an extension string (no dot).
#[inline]
pub fn hash_ext_str(ext: &str) -> u32 {
    let trimmed = ext.strip_prefix('.').unwrap_or(ext);
    if trimmed.is_empty() {
        return 0;
    }
    hash_ext_bytes(trimmed.as_bytes())
}

#[inline]
fn hash_ext_bytes(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in bytes {
        let lower = b.to_ascii_lowercase();
        hash ^= lower as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { 1 } else { hash }
}

/// ASCII-fast lowercase conversion into a reusable scratch buffer or owned String.
#[inline]
pub fn to_lowercase_fast(s: &str) -> String {
    if s.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        s.to_lowercase()
    }
}

/// Writes the lowercase form of `s` into `out` reusing its heap allocation.
#[inline]
pub fn write_lowercase_into(s: &str, out: &mut String) {
    out.clear();
    if s.is_ascii() {
        out.reserve(s.len());
        // SAFETY: lowercasing valid ASCII produces valid UTF-8 bytes.
        let buf = unsafe { out.as_mut_vec() };
        buf.extend(s.bytes().map(|b| b.to_ascii_lowercase()));
    } else {
        for ch in s.chars() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
}

/// Allocation-free case-insensitive comparison optimized for ASCII filenames.
#[inline]
pub fn cmp_str_ci(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        let ab = a.as_bytes().iter().map(|c| c.to_ascii_lowercase());
        let bb = b.as_bytes().iter().map(|c| c.to_ascii_lowercase());
        ab.cmp(bb)
    } else {
        let ac = a.chars().flat_map(char::to_lowercase);
        let bc = b.chars().flat_map(char::to_lowercase);
        ac.cmp(bc)
    }
}

/// Computes an exact 64-bit FNV-1a hash of the lowercase form of `s` without allocating.
#[inline]
pub fn fnv1a_64_ci(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    if s.is_ascii() {
        for b in s.bytes() {
            h ^= b.to_ascii_lowercase() as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    } else {
        let mut buf = [0u8; 4];
        for ch in s.chars().flat_map(char::to_lowercase) {
            for &b in ch.encode_utf8(&mut buf).as_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    h
}
