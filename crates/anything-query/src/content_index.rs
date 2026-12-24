use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use memchr::memchr;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::exec::is_cloud_placeholder;

const MAX_INDEXED_FILE_BYTES: u64 = 2 * 1024 * 1024;
const SKIP_DIR_NAMES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".hg",
    ".svn",
    "__pycache__",
];

#[derive(Debug, Clone, Default)]
pub struct ScopedContentIndex {
    roots: Vec<PathBuf>,
    root_norms: Vec<String>,
    files: Vec<PathBuf>,
    file_to_id: FxHashMap<String, u32>,
    skipped_binary_or_large: FxHashSet<String>,
    postings: FxHashMap<[u8; 3], Vec<u32>>,
}

impl ScopedContentIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn indexed_file_count(&self) -> usize {
        self.files.len()
    }

    /// Rebuilds the in-memory 3-byte ASCII-lowercased trigram index for the given directories.
    pub fn rebuild(roots: &[PathBuf]) -> Self {
        let mut clean_roots: Vec<PathBuf> = Vec::new();
        let mut root_norms: Vec<String> = Vec::new();
        let mut seen_roots = FxHashSet::default();

        for root in roots {
            if !root.is_dir() {
                continue;
            }
            let norm = normalize_path_key(root);
            if seen_roots.insert(norm.clone()) {
                clean_roots.push(root.clone());
                root_norms.push(ensure_trailing_sep(&norm));
            }
        }

        let mut files: Vec<PathBuf> = Vec::new();
        let mut file_to_id: FxHashMap<String, u32> = FxHashMap::default();
        let mut skipped_binary_or_large: FxHashSet<String> = FxHashSet::default();
        let mut postings: FxHashMap<[u8; 3], Vec<u32>> = FxHashMap::default();

        let mut stack: Vec<PathBuf> = clean_roots.iter().cloned().collect();
        let mut buf = Vec::with_capacity(64 * 1024);

        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for ent in entries.flatten() {
                let path = ent.path();
                let Ok(ft) = ent.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    let name_lc = ent
                        .file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase();
                    if SKIP_DIR_NAMES.iter().any(|s| *s == name_lc) {
                        continue;
                    }
                    stack.push(path);
                    continue;
                }
                if !ft.is_file() || is_cloud_placeholder(&path) {
                    continue;
                }
                let norm = normalize_path_key(&path);
                if file_to_id.contains_key(&norm) || skipped_binary_or_large.contains(&norm) {
                    continue;
                }
                let Ok(meta) = ent.metadata() else {
                    continue;
                };
                if meta.len() > MAX_INDEXED_FILE_BYTES || meta.len() < 3 {
                    skipped_binary_or_large.insert(norm);
                    continue;
                }
                let Ok(mut f) = File::open(&path) else {
                    continue;
                };
                buf.clear();
                if f.read_to_end(&mut buf).is_err() {
                    continue;
                }
                let probe_len = buf.len().min(4096);
                if memchr(0, &buf[..probe_len]).is_some() {
                    skipped_binary_or_large.insert(norm);
                    continue;
                }

                let file_id = files.len() as u32;
                files.push(path);
                file_to_id.insert(norm, file_id);

                // ASCII-fold in place and push each trigram into its sorted posting list.
                for b in &mut buf {
                    if b.is_ascii_uppercase() {
                        *b += 32;
                    }
                }
                for w in buf.windows(3) {
                    let tri = [w[0], w[1], w[2]];
                    let list = postings.entry(tri).or_default();
                    if list.last().copied() != Some(file_id) {
                        list.push(file_id);
                    }
                }
            }
        }

        Self {
            roots: clean_roots,
            root_norms,
            files,
            file_to_id,
            skipped_binary_or_large,
            postings,
        }
    }

    /// Returns:
    /// - `Some(false)` if `path` is definitely covered by the index and either does NOT contain
    ///   all trigrams of `needle` or was skipped as binary/oversized. Zero disk I/O needed.
    /// - `None` if `path` is outside indexed roots, newly created since last rebuild, too short a
    ///   needle (`< 3` bytes), or all trigrams matched (verify exact match / case on disk).
    pub fn trigram_prune(&self, path: &Path, needle: &str) -> Option<bool> {
        if self.root_norms.is_empty() || needle.len() < 3 {
            return None;
        }
        let norm = normalize_path_key(path);
        if !self.is_under_indexed_root(&norm) {
            return None;
        }
        if self.skipped_binary_or_large.contains(&norm) {
            return Some(false);
        }
        let fid = *self.file_to_id.get(&norm)?;
        let mut lower: Vec<u8> = needle.as_bytes().to_vec();
        for b in &mut lower {
            if b.is_ascii_uppercase() {
                *b += 32;
            }
        }
        for w in lower.windows(3) {
            let tri = [w[0], w[1], w[2]];
            let Some(list) = self.postings.get(&tri) else {
                return Some(false);
            };
            if list.binary_search(&fid).is_err() {
                return Some(false);
            }
        }
        None
    }

    #[inline]
    fn is_under_indexed_root(&self, norm: &str) -> bool {
        self.root_norms.iter().any(|r| {
            let r_trimmed = r.trim_end_matches('/');
            norm == r_trimmed || norm.starts_with(r.as_str())
        })
    }
}

fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        raw.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw
    }
}

fn ensure_trailing_sep(s: &str) -> String {
    if s.ends_with('/') {
        s.to_string()
    } else {
        format!("{s}/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigram_prunes_non_matching_and_keeps_matching_files() {
        let dir = std::env::temp_dir().join(format!("anything_trigram_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let f_hit = dir.join("alpha.txt");
        let f_miss = dir.join("beta.txt");
        let f_bin = dir.join("bin.dat");
        std::fs::write(&f_hit, "Hello Rust Trigram Search World!").unwrap();
        std::fs::write(&f_miss, "Completely unrelated log lines here").unwrap();
        std::fs::write(&f_bin, b"\x00\x01\x02Rust Trigram\x00").unwrap();

        let idx = ScopedContentIndex::rebuild(std::slice::from_ref(&dir));
        assert_eq!(idx.indexed_file_count(), 2);
        assert_eq!(idx.trigram_prune(&f_hit, "trigram"), None);
        assert_eq!(idx.trigram_prune(&f_miss, "trigram"), Some(false));
        assert_eq!(idx.trigram_prune(&f_bin, "trigram"), Some(false));

        let outside = std::env::temp_dir().join("outside_anything_test.txt");
        assert_eq!(idx.trigram_prune(&outside, "trigram"), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
