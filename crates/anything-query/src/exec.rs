use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use memchr::memmem;
use nucleo_matcher::{Config, Matcher, Utf32Str};
use parking_lot::RwLock;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use anything_core::arena::{
    cmp_str_ci, contains_ci, ends_with_ci, eq_str_ci, starts_with_ci, to_lowercase_fast,
    write_lowercase_into,
};
use anything_core::{
    CachedDirRanks, CachedExcludeMask, CachedNameOrder, SearchIndex, FLAG_DELETED, FLAG_DIR,
    NO_PARENT,
};

use crate::parser::{
    find_all_match_spans, parse_query_with_options, CmpOp, FilterPred, QueryExpr, SearchModes,
};

const MAX_CONTENT_SCAN_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum number of matches materialized and sorted for display/pagination.
pub const MAX_DISPLAY_HITS: usize = 50_000;

/// Returns `true` if `path` is a cloud-only placeholder / offline file whose read could trigger
/// unwanted OneDrive/iCloud/network hydration downloads.
#[inline]
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn is_cloud_placeholder(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            let attrs = meta.file_attributes();
            return attrs
                & (FILE_ATTRIBUTE_OFFLINE
                    | FILE_ATTRIBUTE_RECALL_ON_OPEN
                    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
                != 0;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortField {
    Name,
    Path,
    Size,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone)]
pub struct QueryOptions {
    pub sort_field: SortField,
    pub sort_dir: SortDir,
    pub fuzzy_mode: bool,
    pub modes: SearchModes,
    pub excludes: Vec<String>,
    pub offset: usize,
    pub limit: usize,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            sort_field: SortField::Name,
            sort_dir: SortDir::Asc,
            fuzzy_mode: false,
            modes: SearchModes::default(),
            excludes: Vec::new(),
            offset: 0,
            limit: 100,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResultRow {
    pub entry_id: u32,
    pub name: String,
    pub parent_path: String,
    pub size: u64,
    pub modified_unix: i64,
    pub is_dir: bool,
    pub flags: u8,
    pub highlight_spans: Vec<(u16, u16)>,
}

#[derive(Debug, Clone)]
pub struct QueryOutput {
    pub total_indexed: usize,
    pub total_hits: usize,
    pub elapsed_us: u64,
    pub rows: Vec<ResultRow>,
    pub cancelled: bool,
}

#[derive(Debug, Clone)]
pub struct CachedQueryIds {
    pub total_indexed: usize,
    pub total_hits: usize,
    pub matched_ids: Vec<u32>,
    pub highlight_terms: Vec<String>,
    pub elapsed_us: u64,
}

struct MatchCtx {
    matcher: Matcher,
    utf32_buf: Vec<char>,
    lower_buf: String,
    path_buf: String,
    parent_buf: String,
    cached_parent_key: u64,
    fuzzy_score: u32,
}

impl MatchCtx {
    fn new() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT.match_paths()),
            utf32_buf: Vec::with_capacity(128),
            lower_buf: String::with_capacity(128),
            path_buf: String::with_capacity(192),
            parent_buf: String::with_capacity(160),
            cached_parent_key: u64::MAX,
            fuzzy_score: 0,
        }
    }

    #[inline]
    fn populate_full_path(&mut self, index: &SearchIndex, id: u32) {
        let idx = id as usize;
        let parent_id = index.parents[idx];
        if parent_id == NO_PARENT {
            index.write_full_path_into(id, &mut self.path_buf);
            return;
        }
        let vol_id = index.volume_ids[idx];
        let key = ((vol_id as u64) << 32) | (parent_id as u64);
        if self.cached_parent_key != key {
            index.write_dir_path_into(parent_id, vol_id, &mut self.parent_buf);
            self.cached_parent_key = key;
        }
        self.path_buf.clear();
        self.path_buf.push_str(&self.parent_buf);
        let sep = if self.path_buf.starts_with('/') { '/' } else { '\\' };
        if !self.path_buf.ends_with(sep) {
            self.path_buf.push(sep);
        }
        self.path_buf.push_str(index.name(id));
    }
}

struct DiskPrecomp {
    contents: Vec<(String, bool, bool)>,
    dims: Option<(u32, u32)>,
}

#[derive(Clone, Copy)]
enum ContentPolicy<'a> {
    InlineDisk,
    AssumeConst(bool),
    Precomputed(&'a DiskPrecomp),
}

pub fn execute_query_ids(
    index: &SearchIndex,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    fuzzy_mode: bool,
    excludes: &[String],
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    execute_query_ids_with_modes(
        index,
        query,
        sort_field,
        sort_dir,
        fuzzy_mode,
        SearchModes::default(),
        excludes,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn execute_query_ids_with_modes(
    index: &SearchIndex,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    fuzzy_mode: bool,
    modes: SearchModes,
    excludes: &[String],
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    let t0 = Instant::now();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let expr = parse_query_with_options(query, now_secs, fuzzy_mode, modes);
    let mut highlight_terms = Vec::new();
    expr.primary_highlight_terms(&mut highlight_terms);

    execute_query_ids_in_memory_cap(
        index,
        &expr,
        highlight_terms,
        excludes,
        sort_field,
        sort_dir,
        MAX_DISPLAY_HITS,
        t0,
        cancel,
    )
}

/// Executes a query against `Arc<RwLock<SearchIndex>>`. When the query includes `content:`,
/// it gathers candidate file paths under `read()`, drops the lock BEFORE opening files on disk,
/// and briefly re-acquires `read()` only to sort final matching IDs so USN updates never stall.
#[allow(clippy::too_many_arguments)]
pub fn execute_query_ids_with_lock(
    lock: &RwLock<SearchIndex>,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    fuzzy_mode: bool,
    modes: SearchModes,
    excludes: &[String],
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    execute_query_ids_with_lock_cap(
        lock,
        query,
        sort_field,
        sort_dir,
        fuzzy_mode,
        modes,
        excludes,
        MAX_DISPLAY_HITS,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn execute_query_ids_with_lock_and_content(
    lock: &RwLock<SearchIndex>,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    fuzzy_mode: bool,
    modes: SearchModes,
    excludes: &[String],
    content_index: Option<&crate::content_index::ScopedContentIndex>,
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    execute_query_ids_with_lock_cap_and_content(
        lock,
        query,
        sort_field,
        sort_dir,
        fuzzy_mode,
        modes,
        excludes,
        MAX_DISPLAY_HITS,
        content_index,
        cancel,
    )
}

/// Runs a query and, for fast non-empty/non-fuzzy/non-content queries with at most
/// `max_narrow_ids` matches, also returns the full matching ID set for incremental prefix narrowing.
#[allow(clippy::too_many_arguments)]
pub fn execute_query_ids_with_lock_and_narrow(
    lock: &RwLock<SearchIndex>,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    fuzzy_mode: bool,
    modes: SearchModes,
    excludes: &[String],
    content_index: Option<&crate::content_index::ScopedContentIndex>,
    max_narrow_ids: usize,
    cancel: Option<&AtomicBool>,
) -> Option<(CachedQueryIds, Option<Vec<u32>>)> {
    let t0 = Instant::now();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let expr = parse_query_with_options(query, now_secs, fuzzy_mode, modes);
    let mut highlight_terms = Vec::new();
    expr.primary_highlight_terms(&mut highlight_terms);

    if !expr.has_content_pred()
        && !expr.has_fuzzy_pred()
        && !matches!(expr, QueryExpr::Pred(FilterPred::MatchAll))
        && !modes.regex_mode
        && matches!(
            sort_field,
            SortField::Name | SortField::Path | SortField::Size | SortField::Modified
        )
        && collect_path_excludes(excludes).is_empty()
    {
        let idx = lock.read();
        return collect_fast_topk_in_memory_impl(
            &idx,
            &expr,
            highlight_terms,
            excludes,
            sort_field,
            sort_dir,
            MAX_DISPLAY_HITS,
            max_narrow_ids,
            t0,
            cancel,
        );
    }

    let cached = execute_query_ids_with_lock_cap_and_content(
        lock,
        query,
        sort_field,
        sort_dir,
        fuzzy_mode,
        modes,
        excludes,
        MAX_DISPLAY_HITS,
        content_index,
        cancel,
    )?;
    Some((cached, None))
}

/// Same as `execute_query_ids_with_lock`, with a caller-specified sort/result cap
/// (`usize::MAX` for unlimited streaming exports).
#[allow(clippy::too_many_arguments)]
pub fn execute_query_ids_with_lock_cap(
    lock: &RwLock<SearchIndex>,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    fuzzy_mode: bool,
    modes: SearchModes,
    excludes: &[String],
    max_cap: usize,
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    execute_query_ids_with_lock_cap_and_content(
        lock,
        query,
        sort_field,
        sort_dir,
        fuzzy_mode,
        modes,
        excludes,
        max_cap,
        None,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn execute_query_ids_with_lock_cap_and_content(
    lock: &RwLock<SearchIndex>,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    fuzzy_mode: bool,
    modes: SearchModes,
    excludes: &[String],
    max_cap: usize,
    content_index: Option<&crate::content_index::ScopedContentIndex>,
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    let t0 = Instant::now();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let expr = parse_query_with_options(query, now_secs, fuzzy_mode, modes);
    let mut highlight_terms = Vec::new();
    expr.primary_highlight_terms(&mut highlight_terms);

    if !expr.has_content_pred() {
        let idx = lock.read();
        return execute_query_ids_in_memory_cap(
            &idx,
            &expr,
            highlight_terms,
            excludes,
            sort_field,
            sort_dir,
            max_cap,
            t0,
            cancel,
        );
    }

    // Collect conservative candidate paths under read lock, then drop lock before ANY disk I/O!
    let mut content_needles: Vec<(String, String, bool)> = Vec::new();
    collect_content_needles(&expr, &mut content_needles);
    let need_dims = expr_has_dims(&expr);

    let candidates: Vec<(u32, u32, PathBuf, bool, bool)> = {
        let idx = lock.read();
        let raw_cands = collect_candidate_ids_any_content(&idx, &expr, excludes, cancel)?;
        raw_cands
            .into_iter()
            .map(|(id, score)| {
                let is_file = idx.flags[id as usize] & FLAG_DIR == 0;
                let sz = idx.entry_size(id);
                let content_ok =
                    is_file && sz > 0 && sz <= MAX_CONTENT_SCAN_BYTES && !content_needles.is_empty();
                let dims_ok = is_file && need_dims && sz > 8;
                (
                    id,
                    score,
                    idx.full_path(id),
                    content_ok,
                    dims_ok,
                )
            })
            .collect()
    };

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    // Evaluate content & image-header filters completely outside the index lock.
    let disk_results: Vec<(u32, u32, DiskPrecomp)> = candidates
        .into_par_iter()
        .filter_map(|(id, score, path, content_ok, dims_ok)| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return None;
            }
            let cloud = (content_ok || dims_ok) && is_cloud_placeholder(&path);
            let contents = if cloud || !content_ok {
                content_needles
                    .iter()
                    .map(|(_, l, mc)| (l.clone(), *mc, false))
                    .collect()
            } else {
                content_needles
                    .iter()
                    .map(|(raw, lower, mc)| {
                        if let Some(ci) = content_index {
                            if matches!(ci.trigram_prune(&path, lower.as_str()), Some(false)) {
                                return (lower.clone(), *mc, false);
                            }
                        }
                        let needle = if *mc { raw.as_bytes() } else { lower.as_bytes() };
                        (lower.clone(), *mc, file_contains(&path, needle, *mc))
                    })
                    .collect()
            };
            let dims = if cloud || !dims_ok {
                None
            } else {
                read_image_dimensions(&path)
            };
            Some((id, score, DiskPrecomp { contents, dims }))
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    let idx = lock.read();
    let mut mctx = MatchCtx::new();
    let mut surviving: Vec<(u32, u32)> = Vec::new();
    for (id, score, precomp) in disk_results {
        if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return None;
        }
        if !idx.is_live(id) {
            continue;
        }
        mctx.fuzzy_score = score;
        if eval_expr(
            &idx,
            id,
            &expr,
            &mut mctx,
            ContentPolicy::Precomputed(&precomp),
        ) {
            surviving.push((id, mctx.fuzzy_score));
        }
    }

    finish_sort_cached_cap(
        &idx,
        surviving,
        &expr,
        highlight_terms,
        sort_field,
        sort_dir,
        max_cap,
        t0,
        cancel,
    )
}

fn collect_content_needles(expr: &QueryExpr, out: &mut Vec<(String, String, bool)>) {
    match expr {
        QueryExpr::Pred(FilterPred::Content {
            raw,
            lower,
            match_case,
        }) => {
            if !out.iter().any(|(_, l, mc)| l == lower && mc == match_case) {
                out.push((raw.clone(), lower.clone(), *match_case));
            }
        }
        QueryExpr::Not(inner) => collect_content_needles(inner, out),
        QueryExpr::And(items) | QueryExpr::Or(items) => {
            for e in items {
                collect_content_needles(e, out);
            }
        }
        QueryExpr::Pred(_) => {}
    }
}

fn expr_has_dims(expr: &QueryExpr) -> bool {
    match expr {
        QueryExpr::Pred(FilterPred::Width { .. } | FilterPred::Height { .. }) => true,
        QueryExpr::Not(inner) => expr_has_dims(inner),
        QueryExpr::And(items) | QueryExpr::Or(items) => items.iter().any(expr_has_dims),
        _ => false,
    }
}

fn collect_candidate_ids_any_content(
    index: &SearchIndex,
    expr: &QueryExpr,
    excludes: &[String],
    cancel: Option<&AtomicBool>,
) -> Option<Vec<(u32, u32)>> {
    let mask = get_or_build_exclude_mask(index, excludes);
    let path_excludes = collect_path_excludes(excludes);
    let is_match_all = matches!(expr, QueryExpr::Pred(FilterPred::MatchAll));

    let total = index.len();
    const CHUNK_SIZE: usize = 16_384;
    let chunk_count = (total + CHUNK_SIZE - 1) / CHUNK_SIZE;

    let mut ids: Vec<(u32, u32)> = (0..chunk_count)
        .into_par_iter()
        .flat_map(|chunk_idx| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return Vec::new();
            }
            let start = chunk_idx * CHUNK_SIZE;
            let end = (start + CHUNK_SIZE).min(total);
            let mut local = Vec::new();
            let mut mctx = MatchCtx::new();
            if is_match_all {
                for id in start..end {
                    let uid = id as u32;
                    if index.parents[id] != NO_PARENT && !mask.is_hidden(uid) {
                        local.push((uid, 0));
                    }
                }
            } else {
                for id in start..end {
                    let flags = index.flags[id];
                    if flags & FLAG_DELETED != 0 || index.parents[id] == NO_PARENT {
                        continue;
                    }
                    let uid = id as u32;
                    mctx.fuzzy_score = 0;
                    let pass_t = eval_expr(index, uid, expr, &mut mctx, ContentPolicy::AssumeConst(true));
                    let score_t = mctx.fuzzy_score;
                    let pass = pass_t || eval_expr(index, uid, expr, &mut mctx, ContentPolicy::AssumeConst(false));
                    if pass && !mask.is_hidden(uid) {
                        local.push((uid, score_t.max(mctx.fuzzy_score)));
                    }
                }
            }
            local
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    if !path_excludes.is_empty() {
        ids = filter_path_excludes(index, ids, &path_excludes, |(id, _)| id);
    }

    Some(ids)
}

/// Executes a query restricting evaluation to an exact superset `candidate_ids` slice
/// (used for incremental prefix narrowing when a prior search returned all matches).
#[allow(clippy::too_many_arguments)]
pub fn execute_query_ids_narrowed(
    lock: &RwLock<SearchIndex>,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    modes: SearchModes,
    candidate_ids: &[u32],
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    execute_query_ids_narrowed_with_superset(
        lock,
        query,
        sort_field,
        sort_dir,
        modes,
        candidate_ids,
        0,
        cancel,
    )
    .map(|(cached, _)| cached)
}

/// Executes incremental narrowing over `candidate_ids` and optionally returns the narrowed
/// matching ID list when `total_hits <= max_narrow_ids` for subsequent keystrokes.
#[allow(clippy::too_many_arguments)]
pub fn execute_query_ids_narrowed_with_superset(
    lock: &RwLock<SearchIndex>,
    query: &str,
    sort_field: SortField,
    sort_dir: SortDir,
    modes: SearchModes,
    candidate_ids: &[u32],
    max_narrow_ids: usize,
    cancel: Option<&AtomicBool>,
) -> Option<(CachedQueryIds, Option<Vec<u32>>)> {
    let t0 = Instant::now();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let expr = parse_query_with_options(query, now_secs, false, modes);
    if expr.has_content_pred() || expr.has_fuzzy_pred() {
        return None;
    }
    let mut highlight_terms = Vec::new();
    expr.primary_highlight_terms(&mut highlight_terms);

    let idx = lock.read();
    let mut ids: Vec<u32> = candidate_ids
        .par_iter()
        .chunks(4096)
        .flat_map(|chunk| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return Vec::new();
            }
            let mut mctx = MatchCtx::new();
            let mut local = Vec::new();
            for &id in chunk {
                if !idx.is_live(id) {
                    continue;
                }
                if eval_expr(&idx, id, &expr, &mut mctx, ContentPolicy::InlineDisk) {
                    local.push(id);
                }
            }
            local
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    let total_hits = ids.len();
    let narrow_ids = if max_narrow_ids > 0 && total_hits > MAX_DISPLAY_HITS && total_hits <= max_narrow_ids {
        Some(ids.clone())
    } else {
        None
    };
    sort_matches_capped(&idx, &mut ids, sort_field, sort_dir, MAX_DISPLAY_HITS);
    Some((
        CachedQueryIds {
            total_indexed: idx.live_count,
            total_hits,
            matched_ids: ids,
            highlight_terms,
            elapsed_us: t0.elapsed().as_micros() as u64,
        },
        narrow_ids,
    ))
}

fn execute_query_ids_in_memory_cap(
    index: &SearchIndex,
    expr: &QueryExpr,
    highlight_terms: Vec<String>,
    excludes: &[String],
    sort_field: SortField,
    sort_dir: SortDir,
    max_cap: usize,
    t0: Instant,
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    if !expr.has_fuzzy_pred()
        && max_cap < usize::MAX
        && matches!(
            sort_field,
            SortField::Name | SortField::Path | SortField::Size | SortField::Modified
        )
        && collect_path_excludes(excludes).is_empty()
    {
        return collect_fast_topk_in_memory(
            index,
            expr,
            highlight_terms,
            excludes,
            sort_field,
            sort_dir,
            max_cap,
            t0,
            cancel,
        );
    }

    let scored_ids = collect_scored_ids_in_memory(
        index,
        expr,
        excludes,
        ContentPolicy::InlineDisk,
        cancel,
    )?;

    finish_sort_cached_cap(
        index,
        scored_ids,
        expr,
        highlight_terms,
        sort_field,
        sort_dir,
        max_cap,
        t0,
        cancel,
    )
}

/// Packs `(is_file, first 7 lowercased UTF-8 bytes)` into a strictly order-preserving `u64` key
/// for `SortField::Name` ascending comparisons without heap lookups in the common non-tying case.
#[inline]
fn pack_name_sort_key(index: &SearchIndex, id: u32) -> u64 {
    let idx = id as usize;
    let top_bit = if index.flags[idx] & FLAG_DIR != 0 {
        0u64
    } else {
        1u64 << 63
    };
    let s = index.name(id);
    let b = s.as_bytes();
    let prefix_len = b.len().min(7);
    let mut packed = 0u64;
    let mut i = 0;
    while i < prefix_len {
        let byte = b[i];
        if byte >= 0x80 {
            packed = 0;
            let mut pos = 0usize;
            let mut enc = [0u8; 4];
            'outer: for ch in s.chars() {
                for lc in ch.to_lowercase() {
                    for &ub in lc.encode_utf8(&mut enc).as_bytes() {
                        packed |= (ub as u64) << (48 - pos * 8);
                        pos += 1;
                        if pos == 7 {
                            break 'outer;
                        }
                    }
                }
            }
            return top_bit | packed;
        }
        packed |= (byte.to_ascii_lowercase() as u64) << (48 - i * 8);
        i += 1;
    }
    top_bit | packed
}

fn get_or_build_dir_ranks(index: &SearchIndex) -> Arc<CachedDirRanks> {
    {
        let guard = index.dir_rank_cache.lock();
        if let Some(c) = guard.as_ref() {
            if c.revision == index.struct_revision && c.len == index.len() {
                return Arc::clone(c);
            }
        }
    }

    let total = index.len();
    const DIR_CHUNK: usize = 65_536;
    let d_chunks = (total + DIR_CHUNK - 1) / DIR_CHUNK;
    let mut ranked_dirs: Vec<(u32, String)> = (0..d_chunks)
        .into_par_iter()
        .flat_map(|ci| {
            let s = ci * DIR_CHUNK;
            let e = (s + DIR_CHUNK).min(total);
            let mut out = Vec::new();
            let mut path_buf = String::with_capacity(160);
            for id in s..e {
                let flags = index.flags[id];
                if flags & FLAG_DIR != 0 && flags & FLAG_DELETED == 0 {
                    let uid = id as u32;
                    index.write_full_path_into(uid, &mut path_buf);
                    out.push((uid, to_lowercase_fast(&path_buf)));
                }
            }
            out
        })
        .collect();
    ranked_dirs.par_sort_unstable_by(|a, b| a.1.cmp(&b.1));
    let mut ranks = vec![0u32; total];
    for (rank, (uid, _)) in ranked_dirs.into_iter().enumerate() {
        ranks[uid as usize] = (rank + 1) as u32;
    }

    let built = Arc::new(CachedDirRanks {
        revision: index.struct_revision,
        len: total,
        ranks,
    });
    *index.dir_rank_cache.lock() = Some(Arc::clone(&built));
    built
}

#[inline]
fn cmp_entry_by_name_order(index: &SearchIndex, a: u32, b: u32) -> std::cmp::Ordering {
    index
        .is_dir(b)
        .cmp(&index.is_dir(a))
        .then_with(|| cmp_str_ci(index.name(a), index.name(b)))
}

/// Builds (or incrementally patches) the cached `(is_dir desc, name asc)` index order.
/// When only a small batch of entries were created/renamed via USN, updates ONLY `tail` and
/// `stale` without re-sorting or cloning the multi-million `Arc<Vec<u32>>` base array.
pub fn get_or_build_name_order(index: &SearchIndex) -> Arc<CachedNameOrder> {
    let mut cache_guard = index.name_order_cache.lock();
    let mut delta_guard = index.name_order_deltas.lock();

    if let Some(c) = cache_guard.as_ref() {
        if c.struct_revision == index.struct_revision {
            delta_guard.reset_at(index.struct_revision);
            return Arc::clone(c);
        }
        if !delta_guard.needs_full_rebuild
            && delta_guard.base_revision == c.struct_revision
            && (c.stale.len() + delta_guard.dirty_ids.len()) <= 8_192
        {
            let ids = Arc::clone(&c.ids);
            let mut stale = c.stale.clone();
            let mut tail = c.tail.clone();
            let mut touched: Vec<u32> = delta_guard.dirty_ids.clone();
            touched.sort_unstable();
            touched.dedup();
            for &id in &touched {
                stale.insert(id);
            }
            if !tail.is_empty() {
                tail.retain(|id| touched.binary_search(id).is_err());
            }
            for id in touched {
                let idx = id as usize;
                if idx < index.len()
                    && (index.flags[idx] & FLAG_DELETED == 0)
                    && index.parents[idx] != NO_PARENT
                {
                    tail.push(id);
                }
            }
            if tail.len() > 1 {
                tail.sort_unstable_by(|&a, &b| cmp_entry_by_name_order(index, a, b));
            }
            let updated = Arc::new(CachedNameOrder {
                struct_revision: index.struct_revision,
                ids,
                stale,
                tail,
            });
            *cache_guard = Some(Arc::clone(&updated));
            delta_guard.reset_at(index.struct_revision);
            return updated;
        }
    }

    let total = index.len();
    const CHUNK: usize = 65_536;
    let chunks = (total + CHUNK - 1) / CHUNK;
    let mut pairs: Vec<(u64, u32)> = (0..chunks)
        .into_par_iter()
        .flat_map(|ci| {
            let s = ci * CHUNK;
            let e = (s + CHUNK).min(total);
            let mut out = Vec::with_capacity(e - s);
            for id in s..e {
                if (index.flags[id] & FLAG_DELETED == 0) && index.parents[id] != NO_PARENT {
                    let uid = id as u32;
                    out.push((pack_name_sort_key(index, uid), uid));
                }
            }
            out
        })
        .collect();

    pairs.par_sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| cmp_str_ci(index.name(a.1), index.name(b.1)))
    });
    let sorted_ids: Vec<u32> = pairs.into_iter().map(|(_, id)| id).collect();
    let built = Arc::new(CachedNameOrder {
        struct_revision: index.struct_revision,
        ids: Arc::new(sorted_ids),
        stale: FxHashSet::default(),
        tail: Vec::new(),
    });
    *cache_guard = Some(Arc::clone(&built));
    delta_guard.reset_at(index.struct_revision);
    built
}

/// Pre-warms `CachedExcludeMask` and `CachedNameOrder` at daemon startup so the very first
/// empty or default query answers in sub-millisecond time.
pub fn warm_empty_caches(index: &SearchIndex, excludes: &[String]) {
    let _ = get_or_build_exclude_mask(index, excludes);
    let _ = get_or_build_name_order(index);
}

fn collect_topk_from_name_order(
    index: &SearchIndex,
    order: &CachedNameOrder,
    mask: &CachedExcludeMask,
    desc: bool,
    max_cap: usize,
    cancel: Option<&AtomicBool>,
) -> Option<Vec<u32>> {
    if max_cap == 0 {
        return Some(Vec::new());
    }
    let want = max_cap.min(mask.visible_count);
    let mut out = Vec::with_capacity(want);
    let has_stale = !order.stale.is_empty();
    let base = order.ids.as_slice();
    let tail = order.tail.as_slice();

    if tail.is_empty() {
        if !desc {
            for (step, &id) in base.iter().enumerate() {
                if (step & 16_383) == 0 && cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false)
                {
                    return None;
                }
                if !mask.is_hidden(id) && (!has_stale || !order.stale.contains(&id)) {
                    out.push(id);
                    if out.len() == max_cap {
                        break;
                    }
                }
            }
        } else {
            for (step, &id) in base.iter().rev().enumerate() {
                if (step & 16_383) == 0 && cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false)
                {
                    return None;
                }
                if !mask.is_hidden(id) && (!has_stale || !order.stale.contains(&id)) {
                    out.push(id);
                    if out.len() == max_cap {
                        break;
                    }
                }
            }
        }
        return Some(out);
    }

    // 2-way merge between the immutable sorted base array and the tiny sorted USN tail.
    let mut bi = 0usize;
    let mut ti = 0usize;
    let blen = base.len();
    let tlen = tail.len();
    let mut steps = 0usize;

    let next_base = |bi: &mut usize| -> Option<u32> {
        while *bi < blen {
            let id = if desc { base[blen - 1 - *bi] } else { base[*bi] };
            *bi += 1;
            if !mask.is_hidden(id) && (!has_stale || !order.stale.contains(&id)) {
                return Some(id);
            }
        }
        None
    };
    let next_tail = |ti: &mut usize| -> Option<u32> {
        while *ti < tlen {
            let id = if desc { tail[tlen - 1 - *ti] } else { tail[*ti] };
            *ti += 1;
            if !mask.is_hidden(id) {
                return Some(id);
            }
        }
        None
    };

    let mut cur_b = next_base(&mut bi);
    let mut cur_t = next_tail(&mut ti);
    while out.len() < max_cap {
        steps += 1;
        if (steps & 16_383) == 0 && cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return None;
        }
        match (cur_b, cur_t) {
            (Some(b_id), Some(t_id)) => {
                let ord = cmp_entry_by_name_order(index, b_id, t_id);
                let take_b = if desc {
                    ord != std::cmp::Ordering::Less
                } else {
                    ord != std::cmp::Ordering::Greater
                };
                if take_b {
                    out.push(b_id);
                    cur_b = next_base(&mut bi);
                } else {
                    out.push(t_id);
                    cur_t = next_tail(&mut ti);
                }
            }
            (Some(b_id), None) => {
                out.push(b_id);
                while out.len() < max_cap {
                    let Some(nxt) = next_base(&mut bi) else {
                        break;
                    };
                    out.push(nxt);
                }
                break;
            }
            (None, Some(t_id)) => {
                out.push(t_id);
                while out.len() < max_cap {
                    let Some(nxt) = next_tail(&mut ti) else {
                        break;
                    };
                    out.push(nxt);
                }
                break;
            }
            (None, None) => break,
        }
    }
    Some(out)
}

#[inline]
fn compare_packed_pairs(
    index: &SearchIndex,
    field: SortField,
    desc: bool,
    a: &(u64, u32),
    b: &(u64, u32),
) -> std::cmp::Ordering {
    let ord = match field {
        SortField::Name | SortField::Path => a
            .0
            .cmp(&b.0)
            .then_with(|| cmp_str_ci(index.name(a.1), index.name(b.1))),
        SortField::Size | SortField::Modified => a.0.cmp(&b.0),
    };
    if desc { ord.reverse() } else { ord }
}

fn finish_topk_pairs(
    index: &SearchIndex,
    mut pairs: Vec<(u64, u32)>,
    field: SortField,
    dir: SortDir,
    max_cap: usize,
) -> Vec<u32> {
    if max_cap == 0 || pairs.is_empty() {
        return Vec::new();
    }
    let desc = dir == SortDir::Desc;
    if pairs.len() > max_cap {
        pairs.select_nth_unstable_by(max_cap, |a, b| {
            compare_packed_pairs(index, field, desc, a, b)
        });
        pairs.truncate(max_cap);
    }
    pairs.par_sort_unstable_by(|a, b| compare_packed_pairs(index, field, desc, a, b));
    pairs.into_iter().map(|(_, id)| id).collect()
}

#[allow(clippy::too_many_arguments)]
fn collect_fast_topk_in_memory(
    index: &SearchIndex,
    expr: &QueryExpr,
    highlight_terms: Vec<String>,
    excludes: &[String],
    sort_field: SortField,
    sort_dir: SortDir,
    max_cap: usize,
    t0: Instant,
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    collect_fast_topk_in_memory_impl(
        index,
        expr,
        highlight_terms,
        excludes,
        sort_field,
        sort_dir,
        max_cap,
        0,
        t0,
        cancel,
    )
    .map(|(cached, _)| cached)
}

#[allow(clippy::too_many_arguments)]
fn collect_fast_topk_in_memory_impl(
    index: &SearchIndex,
    expr: &QueryExpr,
    highlight_terms: Vec<String>,
    excludes: &[String],
    sort_field: SortField,
    sort_dir: SortDir,
    max_cap: usize,
    max_narrow_ids: usize,
    t0: Instant,
    cancel: Option<&AtomicBool>,
) -> Option<(CachedQueryIds, Option<Vec<u32>>)> {
    let mask = get_or_build_exclude_mask(index, excludes);
    let is_match_all = matches!(expr, QueryExpr::Pred(FilterPred::MatchAll));
    let desc = sort_dir == SortDir::Desc;

    if is_match_all && sort_field == SortField::Name {
        let order = get_or_build_name_order(index);
        let matched_ids =
            collect_topk_from_name_order(index, &order, &mask, desc, max_cap, cancel)?;
        return Some((
            CachedQueryIds {
                total_indexed: index.live_count,
                total_hits: mask.visible_count,
                matched_ids,
                highlight_terms,
                elapsed_us: t0.elapsed().as_micros() as u64,
            },
            None,
        ));
    }

    let total = index.len();
    const CHUNK_SIZE: usize = 65_536;
    let chunk_count = (total + CHUNK_SIZE - 1) / CHUNK_SIZE;

    let dir_ranks = if sort_field == SortField::Path {
        Some(get_or_build_dir_ranks(index))
    } else {
        None
    };

    #[inline]
    fn key_for(
        index: &SearchIndex,
        sort_field: SortField,
        dir_ranks: Option<&[u32]>,
        uid: u32,
    ) -> u64 {
        match sort_field {
            SortField::Name => pack_name_sort_key(index, uid),
            SortField::Size => index.entry_size(uid),
            SortField::Modified => index.modified[uid as usize] as u64,
            SortField::Path => {
                let pa = index.parents[uid as usize];
                if pa == NO_PARENT {
                    0
                } else {
                    dir_ranks
                        .and_then(|r| r.get(pa as usize).copied())
                        .unwrap_or(0) as u64
                }
            }
        }
    }

    let collect_narrow = max_narrow_ids > 0 && !is_match_all;
    let narrow_total = AtomicUsize::new(0);
    let dir_ranks_slice = dir_ranks.as_ref().map(|r| r.ranks.as_slice());

    struct WorkerAcc {
        hits: usize,
        top: Vec<(u64, u32)>,
        cutoff_active: bool,
        cutoff_key: u64,
        narrow: Vec<u32>,
        mctx: MatchCtx,
    }

    let trim_threshold = max_cap.saturating_mul(2).max(2);
    let cmp_pair = |a: &(u64, u32), b: &(u64, u32)| {
        compare_packed_pairs(index, sort_field, desc, a, b)
    };

    let mut acc_chunks: Vec<(usize, Vec<(u64, u32)>, Vec<u32>)> = (0..chunk_count)
        .into_par_iter()
        .fold(
            || WorkerAcc {
                hits: 0,
                top: Vec::with_capacity(if max_cap > 0 { trim_threshold.min(131_072) } else { 0 }),
                cutoff_active: false,
                cutoff_key: if desc { 0 } else { u64::MAX },
                narrow: Vec::new(),
                mctx: MatchCtx::new(),
            },
            |mut acc, chunk_idx| {
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    return acc;
                }
                let start = chunk_idx * CHUNK_SIZE;
                let end = (start + CHUNK_SIZE).min(total);
                let mut track_narrow = collect_narrow
                    && narrow_total.load(Ordering::Relaxed) <= max_narrow_ids;
                let mut chunk_narrow_hits = 0usize;

                let push_hit = |acc: &mut WorkerAcc,
                                track_narrow: &mut bool,
                                chunk_narrow_hits: &mut usize,
                                uid: u32| {
                    acc.hits += 1;
                    if *track_narrow {
                        acc.narrow.push(uid);
                        *chunk_narrow_hits += 1;
                    }
                    if max_cap == 0 {
                        return;
                    }
                    let k = key_for(index, sort_field, dir_ranks_slice, uid);
                    if acc.cutoff_active {
                        if (!desc && k > acc.cutoff_key) || (desc && k < acc.cutoff_key) {
                            return;
                        }
                    }
                    acc.top.push((k, uid));
                    if acc.top.len() >= trim_threshold {
                        acc.top.select_nth_unstable_by(max_cap - 1, cmp_pair);
                        acc.cutoff_key = acc.top[max_cap - 1].0;
                        acc.cutoff_active = true;
                        acc.top.truncate(max_cap);
                    }
                };

                if is_match_all {
                    for id in start..end {
                        let uid = id as u32;
                        if index.parents[id] != NO_PARENT && !mask.is_hidden(uid) {
                            push_hit(&mut acc, &mut track_narrow, &mut chunk_narrow_hits, uid);
                        }
                    }
                } else {
                    for id in start..end {
                        let flags = index.flags[id];
                        if flags & FLAG_DELETED != 0 || index.parents[id] == NO_PARENT {
                            continue;
                        }
                        let uid = id as u32;
                        acc.mctx.fuzzy_score = 0;
                        if eval_expr(index, uid, expr, &mut acc.mctx, ContentPolicy::InlineDisk)
                            && !mask.is_hidden(uid)
                        {
                            push_hit(&mut acc, &mut track_narrow, &mut chunk_narrow_hits, uid);
                        }
                    }
                }

                if track_narrow && chunk_narrow_hits > 0 {
                    if narrow_total.fetch_add(chunk_narrow_hits, Ordering::Relaxed)
                        + chunk_narrow_hits
                        > max_narrow_ids
                    {
                        acc.narrow = Vec::new();
                    }
                }
                acc
            },
        )
        .map(|mut acc| {
            if max_cap > 0 && acc.top.len() > max_cap {
                acc.top.select_nth_unstable_by(max_cap, cmp_pair);
                acc.top.truncate(max_cap);
            }
            (acc.hits, acc.top, acc.narrow)
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    let mut total_hits = 0usize;
    let mut top_pairs: Vec<(u64, u32)> = Vec::new();
    let keep_narrow =
        collect_narrow && narrow_total.load(Ordering::Relaxed) <= max_narrow_ids;
    let mut all_narrow: Vec<u32> = if keep_narrow {
        Vec::with_capacity(narrow_total.load(Ordering::Relaxed))
    } else {
        Vec::new()
    };

    for (h, tp, nw) in acc_chunks.drain(..) {
        total_hits += h;
        top_pairs.extend(tp);
        if max_cap > 0 && top_pairs.len() >= trim_threshold {
            top_pairs.select_nth_unstable_by(max_cap, cmp_pair);
            top_pairs.truncate(max_cap);
        }
        if keep_narrow {
            all_narrow.extend(nw);
        }
    }

    let matched_ids = finish_topk_pairs(index, top_pairs, sort_field, sort_dir, max_cap);
    let narrow_ids = if keep_narrow && total_hits > matched_ids.len() && all_narrow.len() == total_hits
    {
        Some(all_narrow)
    } else {
        None
    };

    Some((
        CachedQueryIds {
            total_indexed: index.live_count,
            total_hits,
            matched_ids,
            highlight_terms,
            elapsed_us: t0.elapsed().as_micros() as u64,
        },
        narrow_ids,
    ))
}

fn collect_scored_ids_in_memory(
    index: &SearchIndex,
    expr: &QueryExpr,
    excludes: &[String],
    policy: ContentPolicy<'_>,
    cancel: Option<&AtomicBool>,
) -> Option<Vec<(u32, u32)>> {
    let mask = get_or_build_exclude_mask(index, excludes);
    let path_excludes = collect_path_excludes(excludes);
    let is_match_all = matches!(expr, QueryExpr::Pred(FilterPred::MatchAll));

    let total = index.len();
    const CHUNK_SIZE: usize = 16_384;
    let chunk_count = (total + CHUNK_SIZE - 1) / CHUNK_SIZE;

    let mut scored_ids: Vec<(u32, u32)> = (0..chunk_count)
        .into_par_iter()
        .flat_map(|chunk_idx| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return Vec::new();
            }
            let start = chunk_idx * CHUNK_SIZE;
            let end = (start + CHUNK_SIZE).min(total);
            let mut local = Vec::new();
            let mut mctx = MatchCtx::new();
            if is_match_all {
                for id in start..end {
                    let uid = id as u32;
                    if index.parents[id] != NO_PARENT && !mask.is_hidden(uid) {
                        local.push((uid, 0));
                    }
                }
            } else {
                for id in start..end {
                    let flags = index.flags[id];
                    if flags & FLAG_DELETED != 0 || index.parents[id] == NO_PARENT {
                        continue;
                    }
                    let uid = id as u32;
                    mctx.fuzzy_score = 0;
                    if eval_expr(index, uid, expr, &mut mctx, policy) && !mask.is_hidden(uid) {
                        local.push((uid, mctx.fuzzy_score));
                    }
                }
            }
            local
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    if !path_excludes.is_empty() {
        scored_ids = filter_path_excludes(index, scored_ids, &path_excludes, |(id, _)| id);
    }

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    Some(scored_ids)
}

#[allow(clippy::too_many_arguments)]
fn finish_sort_cached_cap(
    index: &SearchIndex,
    mut scored_ids: Vec<(u32, u32)>,
    expr: &QueryExpr,
    highlight_terms: Vec<String>,
    sort_field: SortField,
    sort_dir: SortDir,
    max_cap: usize,
    t0: Instant,
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    let has_fuzzy = expr.has_fuzzy_pred();
    let total_hits = scored_ids.len();

    let matched_ids: Vec<u32> =
        if has_fuzzy && sort_field == SortField::Name && sort_dir == SortDir::Asc {
            if scored_ids.len() > max_cap {
                scored_ids.select_nth_unstable_by(max_cap, |a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| cmp_str_ci(index.name(a.0), index.name(b.0)))
                });
                scored_ids.truncate(max_cap);
            }
            scored_ids.par_sort_unstable_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| cmp_str_ci(index.name(a.0), index.name(b.0)))
            });
            scored_ids.into_iter().map(|(id, _)| id).collect()
        } else {
            let mut ids: Vec<u32> = scored_ids.into_iter().map(|(id, _)| id).collect();
            sort_matches_capped(index, &mut ids, sort_field, sort_dir, max_cap);
            ids
        };

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    Some(CachedQueryIds {
        total_indexed: index.live_count,
        total_hits,
        matched_ids,
        highlight_terms,
        elapsed_us: t0.elapsed().as_micros() as u64,
    })
}

fn collect_path_excludes(excludes: &[String]) -> Vec<String> {
    excludes
        .iter()
        .map(|s| to_lowercase_fast(&s.trim().replace('/', "\\")))
        .filter(|s| s.contains('\\'))
        .collect()
}

fn collect_name_excludes(excludes: &[String]) -> Vec<String> {
    excludes
        .iter()
        .map(|s| to_lowercase_fast(s.trim()))
        .filter(|s| !s.is_empty() && !s.contains('\\'))
        .collect()
}

enum CompiledNameExclude {
    Exact(String),
    Prefix(String),
    Suffix(String),
    Contains(String),
}

impl CompiledNameExclude {
    fn from_pattern(pat: &str) -> Self {
        if !pat.contains('*') {
            Self::Exact(pat.to_string())
        } else if pat.starts_with('*') && pat.ends_with('*') && pat.len() >= 2 {
            Self::Contains(pat[1..pat.len() - 1].to_string())
        } else if let Some(suf) = pat.strip_prefix('*') {
            Self::Suffix(suf.to_string())
        } else if let Some(pre) = pat.strip_suffix('*') {
            Self::Prefix(pre.to_string())
        } else {
            Self::Exact(pat.to_string())
        }
    }

    #[inline]
    fn matches_raw(&self, name: &str, scratch: &mut String) -> bool {
        match self {
            Self::Exact(p) => eq_str_ci(name, p, scratch),
            Self::Prefix(p) => starts_with_ci(name, p, scratch),
            Self::Suffix(p) => ends_with_ci(name, p, scratch),
            Self::Contains(p) => contains_ci(name, p, scratch),
        }
    }
}

#[inline]
fn set_mask_bit(bits: &mut [u64], visible_count: &mut usize, id: u32, hide: bool) {
    let idx = id as usize;
    let word = idx >> 6;
    let mask = 1u64 << (idx & 63);
    let was = (bits[word] & mask) != 0;
    if was != hide {
        if hide {
            bits[word] |= mask;
            *visible_count = visible_count.saturating_sub(1);
        } else {
            bits[word] &= !mask;
            *visible_count += 1;
        }
    }
}

#[inline]
fn should_hide_with_ancestors(
    index: &SearchIndex,
    id: u32,
    name_excludes: &[CompiledNameExclude],
    scratch: &mut String,
) -> bool {
    let idx = id as usize;
    let total = index.len();
    if idx >= total || index.parents[idx] == NO_PARENT || (index.flags[idx] & FLAG_DELETED != 0) {
        return true;
    }
    if !name_excludes.is_empty() {
        let own_name = index.name(id);
        if name_excludes
            .iter()
            .any(|pat| pat.matches_raw(own_name, scratch))
        {
            return true;
        }
    }
    let mut cur = index.parents[idx];
    let mut depth = 0u32;
    while cur != NO_PARENT && depth < 256 {
        let cidx = cur as usize;
        if cidx >= total || (index.flags[cidx] & FLAG_DELETED != 0) {
            return true;
        }
        // Volume root `.` (`parents == NO_PARENT`) is not an excluded folder name.
        if index.parents[cidx] == NO_PARENT {
            return false;
        }
        if !name_excludes.is_empty() && (index.flags[cidx] & FLAG_DIR != 0) {
            let cname = index.name(cur);
            if name_excludes
                .iter()
                .any(|pat| pat.matches_raw(cname, scratch))
            {
                return true;
            }
        }
        cur = index.parents[cidx];
        depth += 1;
    }
    false
}

fn update_subtree_mask(
    index: &SearchIndex,
    bits: &mut [u64],
    visible_count: &mut usize,
    dir_id: u32,
    dir_hidden: bool,
    name_excludes: &[CompiledNameExclude],
    scratch: &mut String,
) {
    let total = index.len();
    let mut stack: Vec<(u32, bool)> = Vec::with_capacity(64);
    stack.push((dir_id, dir_hidden));
    while let Some((cur_dir, cur_hidden)) = stack.pop() {
        let mut child = index.first_child[cur_dir as usize];
        while child != NO_PARENT {
            let cidx = child as usize;
            if cidx >= total {
                break;
            }
            let cflags = index.flags[cidx];
            let child_hidden = cur_hidden
                || (cflags & FLAG_DELETED != 0)
                || (!name_excludes.is_empty() && {
                    let cname = index.name(child);
                    name_excludes
                        .iter()
                        .any(|pat| pat.matches_raw(cname, scratch))
                });
            set_mask_bit(bits, visible_count, child, child_hidden);
            if (cflags & FLAG_DIR != 0) && index.first_child[cidx] != NO_PARENT {
                stack.push((child, child_hidden));
            }
            child = index.next_sibling[cidx];
        }
    }
}

fn get_or_build_exclude_mask(index: &SearchIndex, excludes: &[String]) -> Arc<CachedExcludeMask> {
    let mut cache_guard = index.exclude_cache.lock();
    let mut delta_guard = index.exclude_deltas.lock();

    if let Some(c) = cache_guard.as_ref() {
        if c.excludes.as_slice() == excludes {
            if c.revision == index.struct_revision && c.len == index.len() {
                delta_guard.reset_at(index.struct_revision);
                return Arc::clone(c);
            }
            if !delta_guard.needs_full_rebuild && delta_guard.base_revision == c.revision {
                let name_excludes: Vec<CompiledNameExclude> = collect_name_excludes(excludes)
                    .into_iter()
                    .map(|p| CompiledNameExclude::from_pattern(&p))
                    .collect();
                let new_len = index.len();
                let new_words = (new_len + 63) / 64;
                let mut bits = c.hidden_bits.clone();
                bits.resize(new_words, 0);
                // Mark newly appended slots as hidden initially so `visible_count` stays exact
                // as `dirty_ids` flips each new live visible entry to `false`.
                for id in c.len..new_len {
                    bits[id >> 6] |= 1u64 << (id & 63);
                }
                let mut visible_count = c.visible_count;
                let mut lower_buf = String::with_capacity(64);
                let mut dirty = delta_guard.dirty_ids.clone();
                dirty.sort_unstable();
                dirty.dedup();
                for id in dirty {
                    let idx = id as usize;
                    if idx >= new_len {
                        continue;
                    }
                    let hide = should_hide_with_ancestors(index, id, &name_excludes, &mut lower_buf);
                    set_mask_bit(&mut bits, &mut visible_count, id, hide);
                    if (index.flags[idx] & FLAG_DIR != 0)
                        && (index.flags[idx] & FLAG_DELETED == 0)
                        && index.first_child[idx] != NO_PARENT
                    {
                        update_subtree_mask(
                            index,
                            &mut bits,
                            &mut visible_count,
                            id,
                            hide,
                            &name_excludes,
                            &mut lower_buf,
                        );
                    }
                }
                let updated = Arc::new(CachedExcludeMask {
                    revision: index.struct_revision,
                    len: new_len,
                    excludes: c.excludes.clone(),
                    hidden_bits: bits,
                    visible_count,
                });
                *cache_guard = Some(Arc::clone(&updated));
                delta_guard.reset_at(index.struct_revision);
                return updated;
            }
        }
    }

    let name_excludes: Vec<CompiledNameExclude> = collect_name_excludes(excludes)
        .into_iter()
        .map(|p| CompiledNameExclude::from_pattern(&p))
        .collect();

    let total = index.len();
    let total_words = (total + 63) / 64;
    const CHUNK_ENTRIES: usize = 16_384; // Exact multiple of 64 bits (256 u64 words).
    let chunk_count = (total + CHUNK_ENTRIES - 1) / CHUNK_ENTRIES;

    // Pass 1 (parallel): mark self-deleted slots and self name_exclude matches using zero-alloc
    // ASCII checks, and gather directories that have children plus NO_PARENT roots.
    let self_chunks: Vec<(Vec<u64>, Vec<u32>, Vec<u32>)> = (0..chunk_count)
        .into_par_iter()
        .map(|chunk_idx| {
            let start = chunk_idx * CHUNK_ENTRIES;
            let end = (start + CHUNK_ENTRIES).min(total);
            let word_cnt = (end - start + 63) / 64;
            let mut words = vec![0u64; word_cnt];
            let mut bad_roots = Vec::new();
            let mut no_parents = Vec::new();
            let mut lower_buf = String::with_capacity(64);
            for id in start..end {
                let flags = index.flags[id];
                let is_del = flags & FLAG_DELETED != 0;
                if index.parents[id] == NO_PARENT {
                    no_parents.push(id as u32);
                }
                let mut hit = is_del;
                if !hit && !name_excludes.is_empty() {
                    let name = index.name(id as u32);
                    hit = name_excludes
                        .iter()
                        .any(|pat| pat.matches_raw(name, &mut lower_buf));
                }
                if hit {
                    let rel = id - start;
                    words[rel >> 6] |= 1u64 << (rel & 63);
                    if (is_del || (flags & FLAG_DIR != 0)) && index.first_child[id] != NO_PARENT {
                        bad_roots.push(id as u32);
                    }
                }
            }
            (words, bad_roots, no_parents)
        })
        .collect();

    let mut hidden_bits = Vec::with_capacity(total_words);
    let mut bad_roots = Vec::new();
    let mut no_parents = Vec::new();
    for (w, br, np) in self_chunks {
        hidden_bits.extend(w);
        bad_roots.extend(br);
        no_parents.extend(np);
    }

    // Pass 2 (downward subtree propagation): only walk descendants of excluded/deleted dirs.
    if !bad_roots.is_empty() {
        let mut stack: Vec<u32> = Vec::with_capacity(1024);
        for root in bad_roots {
            let mut child = index.first_child[root as usize];
            while child != NO_PARENT {
                let cidx = child as usize;
                if cidx >= total {
                    break;
                }
                let word = cidx >> 6;
                let bit = 1u64 << (cidx & 63);
                if (hidden_bits[word] & bit) == 0 {
                    hidden_bits[word] |= bit;
                    if index.first_child[cidx] != NO_PARENT {
                        stack.push(child);
                    }
                }
                child = index.next_sibling[cidx];
            }
            while let Some(dir) = stack.pop() {
                let mut ch = index.first_child[dir as usize];
                while ch != NO_PARENT {
                    let cidx = ch as usize;
                    if cidx >= total {
                        break;
                    }
                    let word = cidx >> 6;
                    let bit = 1u64 << (cidx & 63);
                    if (hidden_bits[word] & bit) == 0 {
                        hidden_bits[word] |= bit;
                        if index.first_child[cidx] != NO_PARENT {
                            stack.push(ch);
                        }
                    }
                    ch = index.next_sibling[cidx];
                }
            }
        }
    }

    // Mark NO_PARENT placeholders/roots AFTER Pass 2 so roots don't hide their live children.
    for id in no_parents {
        let idx = id as usize;
        hidden_bits[idx >> 6] |= 1u64 << (idx & 63);
    }
    let hidden_total: usize = hidden_bits.iter().map(|w| w.count_ones() as usize).sum();
    let visible_count = total.saturating_sub(hidden_total);

    let built = Arc::new(CachedExcludeMask {
        revision: index.struct_revision,
        len: total,
        excludes: excludes.to_vec(),
        hidden_bits,
        visible_count,
    });
    *cache_guard = Some(Arc::clone(&built));
    delta_guard.reset_at(index.struct_revision);
    built
}

#[inline]
fn matches_no_path_excludes(
    index: &SearchIndex,
    id: u32,
    path_excludes: &[String],
    path_buf: &mut String,
    lower_buf: &mut String,
) -> bool {
    index.write_full_path_into(id, path_buf);
    !path_excludes
        .iter()
        .any(|p| contains_ci(path_buf, p, lower_buf))
}

fn filter_path_excludes<T: Copy + Send + Sync>(
    index: &SearchIndex,
    items: Vec<T>,
    path_excludes: &[String],
    get_id: impl Fn(T) -> u32 + Sync,
) -> Vec<T> {
    items
        .par_chunks(4096)
        .flat_map(|chunk| {
            let mut path_buf = String::with_capacity(192);
            let mut lower_buf = String::with_capacity(192);
            chunk
                .iter()
                .copied()
                .filter(|&item| {
                    matches_no_path_excludes(
                        index,
                        get_id(item),
                        path_excludes,
                        &mut path_buf,
                        &mut lower_buf,
                    )
                })
                .collect::<Vec<T>>()
        })
        .collect()
}

pub fn materialize_rows(
    index: &SearchIndex,
    cached: &CachedQueryIds,
    offset: usize,
    limit: usize,
) -> Vec<ResultRow> {
    let avail = cached.matched_ids.len();
    let slice_start = offset.min(avail);
    let slice_end = (slice_start + limit).min(avail);
    let mut lower_buf = String::with_capacity(64);

    cached.matched_ids[slice_start..slice_end]
        .iter()
        .filter(|&&id| index.is_live(id))
        .map(|&id| {
            let idx = id as usize;
            let name = index.name(id).to_string();
            let highlight_spans = if cached.highlight_terms.is_empty() {
                Vec::new()
            } else {
                write_lowercase_into(&name, &mut lower_buf);
                find_all_match_spans(&lower_buf, &cached.highlight_terms)
            };
            ResultRow {
                entry_id: id,
                name,
                parent_path: index.parent_path(id),
                size: index.entry_size(id),
                modified_unix: index.modified_unix(id),
                is_dir: index.flags[idx] & FLAG_DIR != 0,
                flags: index.flags[idx],
                highlight_spans,
            }
        })
        .collect()
}

pub fn execute_query(
    index: &SearchIndex,
    query: &str,
    opts: &QueryOptions,
    cancel: Option<&AtomicBool>,
) -> QueryOutput {
    let t0 = Instant::now();
    let Some(cached) = execute_query_ids_with_modes(
        index,
        query,
        opts.sort_field,
        opts.sort_dir,
        opts.fuzzy_mode,
        opts.modes,
        &opts.excludes,
        cancel,
    ) else {
        return QueryOutput {
            total_indexed: index.live_count,
            total_hits: 0,
            elapsed_us: t0.elapsed().as_micros() as u64,
            rows: Vec::new(),
            cancelled: true,
        };
    };

    let rows = materialize_rows(index, &cached, opts.offset, opts.limit);
    QueryOutput {
        total_indexed: cached.total_indexed,
        total_hits: cached.total_hits,
        elapsed_us: cached.elapsed_us,
        rows,
        cancelled: false,
    }
}

fn eval_expr(
    index: &SearchIndex,
    id: u32,
    expr: &QueryExpr,
    mctx: &mut MatchCtx,
    policy: ContentPolicy<'_>,
) -> bool {
    match expr {
        QueryExpr::Pred(pred) => eval_pred(index, id, pred, mctx, policy),
        QueryExpr::Not(inner) => !eval_expr(index, id, inner, mctx, policy),
        QueryExpr::And(items) => items.iter().all(|e| eval_expr(index, id, e, mctx, policy)),
        QueryExpr::Or(items) => items.iter().any(|e| eval_expr(index, id, e, mctx, policy)),
    }
}

#[inline]
fn eval_pred(
    index: &SearchIndex,
    id: u32,
    pred: &FilterPred,
    mctx: &mut MatchCtx,
    policy: ContentPolicy<'_>,
) -> bool {
    let idx = id as usize;
    match pred {
        FilterPred::MatchAll => true,
        FilterPred::FilesOnly => index.flags[idx] & FLAG_DIR == 0,
        FilterPred::DirsOnly => index.flags[idx] & FLAG_DIR != 0,
        FilterPred::Extensions(hashes) => {
            let h = index.ext_hashes[idx];
            h != 0 && hashes.contains(&h)
        }
        FilterPred::Size { op, bytes } => {
            if index.flags[idx] & FLAG_DIR != 0 {
                return false;
            }
            cmp_u64(index.entry_size(id), *op, *bytes)
        }
        FilterPred::Modified { op, unix_secs } => cmp_i64(index.modified_unix(id), *op, *unix_secs),
        FilterPred::Substring {
            raw,
            lower,
            match_case,
            match_path,
            whole_word,
        } => {
            if *match_path {
                mctx.populate_full_path(index, id);
                if !*match_case && !*whole_word {
                    return contains_ci(&mctx.path_buf, lower, &mut mctx.lower_buf);
                }
                let needle = if *match_case {
                    raw.as_bytes()
                } else {
                    lower.as_bytes()
                };
                let hay = if *match_case {
                    mctx.path_buf.as_bytes()
                } else {
                    write_lowercase_into(&mctx.path_buf, &mut mctx.lower_buf);
                    mctx.lower_buf.as_bytes()
                };
                if *whole_word {
                    contains_whole_word(hay, needle)
                } else {
                    memmem::find(hay, needle).is_some()
                }
            } else {
                let name = index.name(id);
                if !*match_case && !*whole_word {
                    return contains_ci(name, lower, &mut mctx.lower_buf);
                }
                let needle = if *match_case {
                    raw.as_bytes()
                } else {
                    lower.as_bytes()
                };
                let hay = if *match_case {
                    name.as_bytes()
                } else {
                    write_lowercase_into(name, &mut mctx.lower_buf);
                    mctx.lower_buf.as_bytes()
                };
                if *whole_word {
                    contains_whole_word(hay, needle)
                } else {
                    memmem::find(hay, needle).is_some()
                }
            }
        }
        FilterPred::Fuzzy(fuzzy) => {
            mctx.utf32_buf.clear();
            let hay = Utf32Str::new(index.name(id), &mut mctx.utf32_buf);
            if let Some(score) = fuzzy.pattern.score(hay, &mut mctx.matcher) {
                mctx.fuzzy_score = mctx.fuzzy_score.saturating_add(score);
                true
            } else {
                false
            }
        }
        FilterPred::Wildcard { regex, match_path } | FilterPred::Regex { regex, match_path } => {
            if *match_path {
                mctx.populate_full_path(index, id);
                regex.is_match(&mctx.path_buf)
            } else {
                regex.is_match(index.name(id))
            }
        }
        FilterPred::PathContains {
            raw,
            lower,
            match_case,
        } => {
            mctx.populate_full_path(index, id);
            if *match_case {
                mctx.path_buf.contains(raw.as_str())
            } else {
                contains_ci(&mctx.path_buf, lower, &mut mctx.lower_buf)
            }
        }
        FilterPred::Empty => {
            if index.flags[idx] & FLAG_DIR != 0 {
                index.first_child[idx] == NO_PARENT
            } else {
                index.entry_size(id) == 0
            }
        }
        FilterPred::ChildCount { op, count } => {
            if index.flags[idx] & FLAG_DIR == 0 {
                return false;
            }
            let mut n = 0u32;
            let mut cur = index.first_child[idx];
            while cur != NO_PARENT {
                let cidx = cur as usize;
                if cidx >= index.len() {
                    break;
                }
                if index.flags[cidx] & FLAG_DELETED == 0 {
                    n += 1;
                }
                cur = index.next_sibling[cidx];
            }
            cmp_u64(n as u64, *op, *count as u64)
        }
        FilterPred::Depth { op, depth } => {
            let mut d = 0u32;
            let mut cur = index.parents[idx];
            while cur != NO_PARENT && d < 256 {
                let cidx = cur as usize;
                if cidx >= index.len() || index.parents[cidx] == NO_PARENT {
                    break;
                }
                d += 1;
                cur = index.parents[cidx];
            }
            cmp_u64(d as u64, *op, *depth as u64)
        }
        FilterPred::Attribs { mask } => (index.flags[idx] & *mask) == *mask,
        FilterPred::Width { op, px } => match policy {
            ContentPolicy::AssumeConst(v) => v,
            ContentPolicy::Precomputed(pre) => pre
                .dims
                .map(|(w, _)| cmp_u64(w as u64, *op, *px as u64))
                .unwrap_or(false),
            ContentPolicy::InlineDisk => {
                if index.flags[idx] & FLAG_DIR != 0 {
                    return false;
                }
                let path = index.full_path(id);
                if is_cloud_placeholder(&path) {
                    return false;
                }
                read_image_dimensions(&path)
                    .map(|(w, _)| cmp_u64(w as u64, *op, *px as u64))
                    .unwrap_or(false)
            }
        },
        FilterPred::Height { op, px } => match policy {
            ContentPolicy::AssumeConst(v) => v,
            ContentPolicy::Precomputed(pre) => pre
                .dims
                .map(|(_, h)| cmp_u64(h as u64, *op, *px as u64))
                .unwrap_or(false),
            ContentPolicy::InlineDisk => {
                if index.flags[idx] & FLAG_DIR != 0 {
                    return false;
                }
                let path = index.full_path(id);
                if is_cloud_placeholder(&path) {
                    return false;
                }
                read_image_dimensions(&path)
                    .map(|(_, h)| cmp_u64(h as u64, *op, *px as u64))
                    .unwrap_or(false)
            }
        },
        FilterPred::Content {
            raw,
            lower,
            match_case,
        } => match policy {
            ContentPolicy::AssumeConst(v) => v,
            ContentPolicy::Precomputed(pre) => pre
                .contents
                .iter()
                .find(|(l, mc, _)| l == lower && mc == match_case)
                .map(|(_, _, ok)| *ok)
                .unwrap_or(false),
            ContentPolicy::InlineDisk => {
                let sz = index.entry_size(id);
                if index.flags[idx] & FLAG_DIR != 0 || sz == 0 {
                    return false;
                }
                if sz > MAX_CONTENT_SCAN_BYTES {
                    return false;
                }
                let path = index.full_path(id);
                if is_cloud_placeholder(&path) {
                    return false;
                }
                let needle = if *match_case {
                    raw.as_bytes()
                } else {
                    lower.as_bytes()
                };
                file_contains(&path, needle, *match_case)
            }
        },
    }
}

#[inline]
fn contains_whole_word(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    let finder = memmem::Finder::new(needle);
    let mut start = 0usize;
    while let Some(pos) = finder.find(&hay[start..]) {
        let abs = start + pos;
        let left_ok = abs == 0 || !is_word_byte(hay[abs - 1]);
        let right = abs + needle.len();
        let right_ok = right >= hay.len() || !is_word_byte(hay[right]);
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

#[inline]
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn collect_matching_file_ids(
    index: &SearchIndex,
    query: &str,
    excludes: &[String],
    cancel: Option<&AtomicBool>,
) -> Option<Vec<u32>> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let expr = parse_query_with_options(query, now_secs, false, SearchModes::default());
    let mask = get_or_build_exclude_mask(index, excludes);
    let path_excludes = collect_path_excludes(excludes);
    let is_match_all = matches!(expr, QueryExpr::Pred(FilterPred::MatchAll));

    let total = index.len();
    const CHUNK_SIZE: usize = 16_384;
    let chunk_count = (total + CHUNK_SIZE - 1) / CHUNK_SIZE;

    let ids: Vec<u32> = (0..chunk_count)
        .into_par_iter()
        .flat_map(|chunk_idx| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return Vec::new();
            }
            let start = chunk_idx * CHUNK_SIZE;
            let end = (start + CHUNK_SIZE).min(total);
            let mut local = Vec::new();
            let mut mctx = MatchCtx::new();
            if is_match_all {
                for id in start..end {
                    let flags = index.flags[id];
                    let uid = id as u32;
                    if flags & (FLAG_DELETED | FLAG_DIR) == 0
                        && index.parents[id] != NO_PARENT
                        && !mask.is_hidden(uid)
                        && index.entry_size(uid) > 0
                    {
                        local.push(uid);
                    }
                }
            } else {
                for id in start..end {
                    let flags = index.flags[id];
                    let uid = id as u32;
                    if flags & (FLAG_DELETED | FLAG_DIR) != 0
                        || index.parents[id] == NO_PARENT
                        || index.entry_size(uid) == 0
                    {
                        continue;
                    }
                    mctx.fuzzy_score = 0;
                    if eval_expr(index, uid, &expr, &mut mctx, ContentPolicy::InlineDisk)
                        && !mask.is_hidden(uid)
                    {
                        local.push(uid);
                    }
                }
            }
            local
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    let filtered: Vec<u32> = if path_excludes.is_empty() {
        ids
    } else {
        filter_path_excludes(index, ids, &path_excludes, |id| id)
    };

    Some(filtered)
}

fn file_contains(path: &Path, needle: &[u8], match_case: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let finder = memmem::Finder::new(needle);
    let overlap = needle.len().saturating_sub(1);
    let mut buf = vec![0u8; 64 * 1024 + overlap];
    let mut carry = 0usize;
    let mut is_utf16_le = false;
    let mut is_utf16_be = false;
    let mut first_chunk = true;
    let mut utf16_scratch: Vec<u8> = Vec::new();

    // If needle is non-empty UTF-8, also build its UTF-16LE/BE byte needle for fast BOM/no-BOM match?
    // Decoding UTF-16 chunks directly via `String::from_utf16_lossy` handles both ASCII and non-ASCII needles accurately.
    loop {
        let Ok(n) = f.read(&mut buf[carry..]) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        let total = carry + n;
        if first_chunk {
            first_chunk = false;
            if total >= 2 {
                if buf[0] == 0xFF && buf[1] == 0xFE {
                    is_utf16_le = true;
                } else if buf[0] == 0xFE && buf[1] == 0xFF {
                    is_utf16_be = true;
                } else if total >= 8
                    && buf[1] == 0
                    && buf[3] == 0
                    && buf[5] == 0
                    && buf[0].is_ascii_graphic()
                {
                    is_utf16_le = true;
                }
            }
        }

        if is_utf16_le || is_utf16_be {
            let mut u16_words = Vec::with_capacity(total / 2);
            let even = total & !1;
            for pair in buf[..even].chunks_exact(2) {
                let w = if is_utf16_le {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                };
                u16_words.push(w);
            }
            let decoded = String::from_utf16_lossy(&u16_words);
            utf16_scratch.extend_from_slice(decoded.as_bytes());
            if !match_case {
                for b in &mut utf16_scratch {
                    *b = b.to_ascii_lowercase();
                }
            }
            if finder.find(&utf16_scratch).is_some() {
                return true;
            }
            let keep = utf16_scratch.len().min(overlap);
            let start = utf16_scratch.len() - keep;
            utf16_scratch.copy_within(start.., 0);
            utf16_scratch.truncate(keep);

            if even < total {
                buf[0] = buf[even];
                carry = 1;
            } else {
                carry = 0;
            }
            continue;
        }

        if !match_case {
            for b in &mut buf[carry..total] {
                *b = b.to_ascii_lowercase();
            }
        }
        if finder.find(&buf[..total]).is_some() {
            return true;
        }
        if total > overlap {
            buf.copy_within(total - overlap..total, 0);
            carry = overlap;
        } else {
            carry = total;
        }
    }
}

/// Reads up to 64 KB from an image header (`PNG`, `JPEG`, `GIF`, `BMP`, `WebP`)
/// to extract `(width, height)` without decoding pixel payloads.
fn read_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let ext = path.extension().and_then(|s| s.to_str())?.to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp"
    ) {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let mut buf = [0u8; 65_536];
    let n = f.read(&mut buf).ok()?;
    let b = &buf[..n];

    // PNG
    if n >= 24 && b.starts_with(b"\x89PNG\r\n\x1a\n") && &b[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
        return Some((w, h));
    }
    // GIF
    if n >= 10 && (b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([b[6], b[7]]) as u32;
        let h = u16::from_le_bytes([b[8], b[9]]) as u32;
        return Some((w, h));
    }
    // BMP
    if n >= 26 && b.starts_with(b"BM") {
        let dib_sz = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
        if dib_sz >= 12 {
            let w = i32::from_le_bytes([b[18], b[19], b[20], b[21]]).unsigned_abs();
            let h = i32::from_le_bytes([b[22], b[23], b[24], b[25]]).unsigned_abs();
            return Some((w, h));
        }
    }
    // WebP
    if n >= 30 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        let chunk = &b[12..16];
        if chunk == b"VP8X" && n >= 30 {
            let w = 1 + (b[24] as u32 | ((b[25] as u32) << 8) | ((b[26] as u32) << 16));
            let h = 1 + (b[27] as u32 | ((b[28] as u32) << 8) | ((b[29] as u32) << 16));
            return Some((w, h));
        }
        if chunk == b"VP8 " && n >= 30 && b[23] == 0x9d && b[24] == 0x01 && b[25] == 0x2a {
            let w = u16::from_le_bytes([b[26], b[27]]) as u32 & 0x3fff;
            let h = u16::from_le_bytes([b[28], b[29]]) as u32 & 0x3fff;
            return Some((w, h));
        }
        if chunk == b"VP8L" && n >= 25 && b[20] == 0x2f {
            let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
            let w = (bits & 0x3fff) + 1;
            let h = ((bits >> 14) & 0x3fff) + 1;
            return Some((w, h));
        }
    }
    // JPEG
    if n >= 4 && b[0] == 0xFF && b[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < n {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < n && b[i] == 0xFF {
                i += 1;
            }
            if i >= n {
                break;
            }
            let marker = b[i];
            i += 1;
            if marker == 0x00 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
                continue;
            }
            if i + 2 > n {
                break;
            }
            let seg_len = u16::from_be_bytes([b[i], b[i + 1]]) as usize;
            if matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            ) && i + 7 <= n
            {
                let h = u16::from_be_bytes([b[i + 3], b[i + 4]]) as u32;
                let w = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                return Some((w, h));
            }
            if seg_len < 2 {
                break;
            }
            i += seg_len;
        }
    }
    None
}

#[inline]
fn cmp_u64(lhs: u64, op: CmpOp, rhs: u64) -> bool {
    match op {
        CmpOp::Eq => lhs == rhs,
        CmpOp::Gt => lhs > rhs,
        CmpOp::Ge => lhs >= rhs,
        CmpOp::Lt => lhs < rhs,
        CmpOp::Le => lhs <= rhs,
    }
}

#[inline]
fn cmp_i64(lhs: i64, op: CmpOp, rhs: i64) -> bool {
    match op {
        CmpOp::Eq => lhs == rhs,
        CmpOp::Gt => lhs > rhs,
        CmpOp::Ge => lhs >= rhs,
        CmpOp::Lt => lhs < rhs,
        CmpOp::Le => lhs <= rhs,
    }
}

fn sort_matches_capped(
    index: &SearchIndex,
    ids: &mut Vec<u32>,
    field: SortField,
    dir: SortDir,
    cap: usize,
) {
    if ids.len() <= 1 || cap == 0 {
        if cap == 0 {
            ids.clear();
        }
        return;
    }
    let pairs: Vec<(u64, u32)> = match field {
        SortField::Name => ids
            .par_iter()
            .map(|&id| (pack_name_sort_key(index, id), id))
            .collect(),
        SortField::Size => ids
            .par_iter()
            .map(|&id| (index.entry_size(id), id))
            .collect(),
        SortField::Modified => ids
            .par_iter()
            .map(|&id| (index.modified[id as usize] as u64, id))
            .collect(),
        SortField::Path => {
            let cached_ranks = {
                let guard = index.dir_rank_cache.lock();
                guard
                    .as_ref()
                    .filter(|c| c.revision == index.struct_revision && c.len == index.len())
                    .cloned()
            };
            if let Some(ranks) = cached_ranks {
                ids.par_iter()
                    .map(|&id| {
                        let pa = index.parents[id as usize];
                        let r = if pa == NO_PARENT {
                            0
                        } else {
                            ranks.ranks.get(pa as usize).copied().unwrap_or(0)
                        };
                        (r as u64, id)
                    })
                    .collect()
            } else if ids.len() <= 25_000 {
                let mut unique_parents: Vec<u32> =
                    ids.iter().map(|&id| index.parents[id as usize]).collect();
                unique_parents.par_sort_unstable();
                unique_parents.dedup();

                let mut ranked_dirs: Vec<(u32, String)> = unique_parents
                    .into_par_iter()
                    .map(|pid| {
                        let mut pbuf = String::with_capacity(128);
                        if pid != NO_PARENT {
                            index.write_full_path_into(pid, &mut pbuf);
                        }
                        (pid, to_lowercase_fast(&pbuf))
                    })
                    .collect();
                ranked_dirs.par_sort_unstable_by(|a, b| a.1.cmp(&b.1));

                let mut rank_map: FxHashMap<u32, u32> =
                    FxHashMap::with_capacity_and_hasher(ranked_dirs.len(), Default::default());
                for (rank, (pid, _)) in ranked_dirs.into_iter().enumerate() {
                    rank_map.insert(pid, rank as u32);
                }

                ids.par_iter()
                    .map(|&id| {
                        let r = rank_map.get(&index.parents[id as usize]).copied().unwrap_or(0);
                        (r as u64, id)
                    })
                    .collect()
            } else {
                let ranks = get_or_build_dir_ranks(index);
                ids.par_iter()
                    .map(|&id| {
                        let pa = index.parents[id as usize];
                        let r = if pa == NO_PARENT {
                            0
                        } else {
                            ranks.ranks.get(pa as usize).copied().unwrap_or(0)
                        };
                        (r as u64, id)
                    })
                    .collect()
            }
        }
    };
    *ids = finish_topk_pairs(index, pairs, field, dir, cap);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{
        collect_duplicate_size_candidates, compute_all_folder_totals, find_duplicates,
        query_disk_usage, DupeMode,
    };
    use anything_core::VolumeInfo;

    fn build_sample_index() -> SearchIndex {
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
        let src = idx.insert_entry(vol, Some(10), root, "src", 0, 1000, FLAG_DIR);
        let git = idx.insert_entry(vol, Some(20), root, ".git", 0, 1000, FLAG_DIR);
        idx.insert_entry(vol, Some(21), git, "config", 128, 1000, 0);
        idx.insert_entry(vol, Some(11), src, "main.rs", 2048, 2000, 0);
        idx.insert_entry(vol, Some(12), src, "lib.rs", 10_485_760, 3000, 0);
        idx.insert_entry(vol, Some(13), root, "Cargo.toml", 512, 4000, 0);
        idx.insert_entry(vol, Some(14), root, "notes.txt", 512, 5000, 0);
        idx.insert_entry(vol, Some(15), root, "hosts.txt", 256, 5000, 0);
        idx
    }

    #[test]
    fn query_filters_boolean_ext_size_fuzzy_and_excludes() {
        let idx = build_sample_index();
        let hosts = execute_query(&idx, "hosts.txt", &QueryOptions::default(), None);
        assert_eq!(hosts.total_hits, 1);
        assert_eq!(hosts.rows[0].name, "hosts.txt");

        let out = execute_query(&idx, "ext:rs size:>1mb", &QueryOptions::default(), None);
        assert_eq!(out.total_hits, 1);
        assert_eq!(out.rows[0].name, "lib.rs");

        let out_or = execute_query(&idx, "Cargo | notes !txt", &QueryOptions::default(), None);
        assert_eq!(out_or.total_hits, 1);
        assert_eq!(out_or.rows[0].name, "Cargo.toml");

        let out_fuzzy = execute_query(
            &idx,
            "ctml",
            &QueryOptions {
                fuzzy_mode: true,
                ..Default::default()
            },
            None,
        );
        assert_eq!(out_fuzzy.total_hits, 1);
        assert_eq!(out_fuzzy.rows[0].name, "Cargo.toml");

        let out_excl = execute_query(
            &idx,
            "config",
            &QueryOptions {
                excludes: vec![".git".into()],
                ..Default::default()
            },
            None,
        );
        assert_eq!(out_excl.total_hits, 0);

        let out_wild_excl = execute_query(
            &idx,
            "",
            &QueryOptions {
                excludes: vec![".git".into(), "*.txt".into(), "*go*".into()],
                ..Default::default()
            },
            None,
        );
        assert!(out_wild_excl
            .rows
            .iter()
            .all(|r| r.name != "notes.txt" && r.name != "Cargo.toml"));

        // Match case and whole word modes
        let out_case = execute_query(
            &idx,
            "cargo",
            &QueryOptions {
                modes: SearchModes {
                    match_case: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
        );
        assert_eq!(out_case.total_hits, 0);

        let out_ww = execute_query(
            &idx,
            "main",
            &QueryOptions {
                modes: SearchModes {
                    whole_word: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
        );
        assert_eq!(out_ww.total_hits, 1);
    }

    #[test]
    fn deleted_parent_hides_orphaned_children_and_disk_usage_totals() {
        let mut idx = build_sample_index();
        let totals = compute_all_folder_totals(&idx);
        let root_du = query_disk_usage(&idx, &totals, Some(0), 20);
        assert_eq!(root_du.total_size, 2048 + 10_485_760 + 512 + 512 + 128 + 256);
        assert_eq!(root_du.items[0].name, "src");
        assert_eq!(root_du.items[0].size, 2048 + 10_485_760);

        let (size_only_dupes, _) =
            collect_duplicate_size_candidates(&idx, "", &[], 20, DupeMode::SameSizeOnly, None);
        assert_eq!(size_only_dupes.len(), 1);
        assert_eq!(size_only_dupes[0].0, 512);

        // Hardlinks sharing an FRN must count once at shared ancestors / volume root
        let d_a = idx.insert_entry(0, Some(90), 0, "winsxs", 0, 0, FLAG_DIR);
        let d_b = idx.insert_entry(0, Some(91), 0, "sys32", 0, 0, FLAG_DIR);
        idx.insert_entry(0, Some(92), d_a, "shared.dll", 10_000_000, 1, 0);
        idx.insert_entry(0, Some(92), d_b, "shared.dll", 10_000_000, 1, 0);
        let totals_hl = compute_all_folder_totals(&idx);
        let root_hl = query_disk_usage(&idx, &totals_hl, Some(0), 20);
        assert_eq!(
            root_hl.total_size,
            2048 + 10_485_760 + 512 + 512 + 128 + 256 + 10_000_000
        );

        // Delete `src` directory (FRN 10) recursively
        idx.remove_by_frn(0, 10);
        assert_eq!(idx.live_count, 10);
        let out = execute_query(&idx, "ext:rs", &QueryOptions::default(), None);
        assert_eq!(out.total_hits, 0);
    }

    #[test]
    fn content_search_and_blake3_dupe_work_on_real_temp_files() {
        let dir = std::env::temp_dir().join("anything_query_content_dupe_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("alpha.txt");
        let f2 = dir.join("beta.txt");
        let f3 = dir.join("gamma.txt");
        std::fs::write(&f1, b"Hello Anything Engine\n").unwrap();
        std::fs::write(&f2, b"Hello Anything Engine\n").unwrap();
        std::fs::write(&f3, b"Different contents here\n").unwrap();

        let mut idx = SearchIndex::with_capacity(8);
        let vol = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: dir.to_string_lossy().into_owned(),
            volume_guid: String::new(),
            journal_id: 0,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: false,
        });
        let root = idx.insert_entry(vol, None, NO_PARENT, ".", 0, 0, FLAG_DIR);
        idx.insert_entry(vol, None, root, "alpha.txt", 24, 1, 0);
        idx.insert_entry(vol, None, root, "beta.txt", 24, 1, 0);
        idx.insert_entry(vol, None, root, "gamma.txt", 24, 1, 0);

        let lock = RwLock::new(idx);
        let content_cached = execute_query_ids_with_lock(
            &lock,
            "content:\"anything engine\"",
            SortField::Name,
            SortDir::Asc,
            false,
            SearchModes::default(),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(content_cached.total_hits, 2);

        let idx_guard = lock.read();
        let hash_dupes = find_duplicates(&idx_guard, "", &[], DupeMode::ExactBlake3, 10, 512, None);
        assert_eq!(hash_dupes.total_groups, 1);
        assert_eq!(hash_dupes.groups[0].items.len(), 2);
        assert!(hash_dupes.groups[0].hash_hex.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_folder_totals_deltas_match_full_rebuild() {
        let mut idx = SearchIndex::with_capacity(32);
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
        let d1 = idx.insert_entry(vol, Some(10), root, "src", 0, 0, FLAG_DIR);
        let d2 = idx.insert_entry(vol, Some(11), root, "dst", 0, 0, FLAG_DIR);
        let f1 = idx.insert_entry(vol, Some(12), d1, "a.rs", 1000, 10, 0);
        idx.insert_entry(vol, Some(13), d2, "b.rs", 500, 10, 0);

        let mut inc_totals = compute_all_folder_totals(&idx);

        // 1. Insert new file into d1
        let f2 = idx.insert_entry(vol, Some(14), d1, "c.rs", 250, 20, 0);
        // 2. Resize existing file f1
        idx.set_entry_metadata(f1, 2200, 2200, 30, 0);
        // 3. Move f2 from d1 -> d2
        idx.rename_entry(f2, d2, "c_moved.rs");
        // 4. Create subfolder under d1, put file inside, then delete subfolder tree
        let sub = idx.insert_entry(vol, Some(15), d1, "sub", 0, 40, FLAG_DIR);
        idx.insert_entry(vol, Some(16), sub, "tmp.bin", 900, 40, 0);
        idx.mark_deleted_tree(sub);

        let (needs_full, _, deltas) = idx.delta_log.lock().take_for_sync(idx.revision);
        assert!(!needs_full);
        assert!(!deltas.ancestor_deltas.is_empty());
        inc_totals.apply_deltas(&idx, &deltas);

        let exact_totals = compute_all_folder_totals(&idx);
        assert_eq!(inc_totals.total_bytes, exact_totals.total_bytes);
        for check_dir in [root, d1, d2] {
            assert_eq!(
                inc_totals.folder_sizes[check_dir as usize],
                exact_totals.folder_sizes[check_dir as usize],
                "size mismatch on dir {check_dir}"
            );
            assert_eq!(
                inc_totals.item_counts[check_dir as usize],
                exact_totals.item_counts[check_dir as usize],
                "item count mismatch on dir {check_dir}"
            );
        }
    }

    #[test]
    fn property_filters_width_height_depth_childcount_empty_attrib_and_utf16_content() {
        let dir = std::env::temp_dir().join("anything_query_props_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Write a minimal 16x9 PNG header (signature + IHDR chunk)
        let img_path = dir.join("banner.png");
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&16u32.to_be_bytes());
        png.extend_from_slice(&9u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        std::fs::write(&img_path, &png).unwrap();

        // Write a UTF-16LE BOM text file
        let u16_path = dir.join("unicode.reg");
        let mut u16_bytes = vec![0xFFu8, 0xFEu8];
        for cu in "Windows Registry\r\nHello UTF16 Needle".encode_utf16() {
            u16_bytes.extend_from_slice(&cu.to_le_bytes());
        }
        std::fs::write(&u16_path, &u16_bytes).unwrap();

        let mut idx = SearchIndex::with_capacity(16);
        let vol = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: dir.to_string_lossy().into_owned(),
            volume_guid: String::new(),
            journal_id: 0,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: false,
        });
        let root = idx.insert_entry(vol, None, NO_PARENT, ".", 0, 0, FLAG_DIR);
        let sub = idx.insert_entry(vol, None, root, "assets", 0, 1, FLAG_DIR);
        idx.insert_entry(vol, None, root, "empty_dir", 0, 1, FLAG_DIR);
        idx.insert_entry(vol, None, root, ".hidden_cfg", 12, 1, anything_core::FLAG_HIDDEN);
        idx.insert_entry(vol, None, sub, "banner.png", png.len() as u64, 1, 0);
        idx.insert_entry(vol, None, sub, "unicode.reg", u16_bytes.len() as u64, 1, 0);

        let lock = RwLock::new(idx);

        // Copy banner.png into dir/assets so full_path resolves cleanly
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::rename(&img_path, dir.join("assets").join("banner.png")).unwrap();
        std::fs::rename(&u16_path, dir.join("assets").join("unicode.reg")).unwrap();

        let w_res = execute_query_ids_with_lock(
            &lock,
            "width:16 height:=9",
            SortField::Name,
            SortDir::Asc,
            false,
            SearchModes::default(),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(w_res.total_hits, 1);

        let u16_res = execute_query_ids_with_lock(
            &lock,
            "content:\"utf16 needle\"",
            SortField::Name,
            SortDir::Asc,
            false,
            SearchModes::default(),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(u16_res.total_hits, 1);

        let idx_guard = lock.read();
        assert_eq!(execute_query(&idx_guard, "empty: dir:", &QueryOptions::default(), None).total_hits, 1);
        assert_eq!(execute_query(&idx_guard, "childcount:=2", &QueryOptions::default(), None).total_hits, 1);
        assert_eq!(execute_query(&idx_guard, "depth:1", &QueryOptions::default(), None).total_hits, 2);
        assert_eq!(execute_query(&idx_guard, "attrib:h", &QueryOptions::default(), None).total_hits, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cjk_and_unicode_queries_do_not_panic_and_match_correctly() {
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
        let docs = idx.insert_entry(vol, Some(10), root, "项目文档", 0, 1000, FLAG_DIR);
        idx.insert_entry(vol, Some(11), docs, "数据报告.txt", 128, 2000, 0);
        idx.insert_entry(vol, Some(12), docs, "論文メモ.md", 64, 2000, 0);
        idx.insert_entry(vol, Some(13), docs, "보고서.pdf", 256, 2000, 0);

        for q in ["数据", "论文", "文件", "报告", "ext:txt 数据", "path:项目 报告", "論文", "보고서"] {
            let res = execute_query(&idx, q, &QueryOptions::default(), None);
            if q == "数据" || q == "ext:txt 数据" {
                assert_eq!(res.total_hits, 1, "query `{q}`");
            }
        }
    }

    #[test]
    fn exclude_bitmap_cache_handles_nested_dirs_and_rebuilds_on_revision() {
        let mut idx = build_sample_index();
        let git_id = 2u32;
        let sub_under_git = idx.insert_entry(0, Some(99), git_id, "objects", 0, 1000, FLAG_DIR);
        idx.insert_entry(0, Some(100), sub_under_git, "pack.idx", 64, 1000, 0);

        let opts = QueryOptions {
            excludes: vec![".git".into(), "*.txt".into()],
            ..Default::default()
        };
        let r1 = execute_query(&idx, "pack.idx", &opts, None);
        assert_eq!(r1.total_hits, 0);
        assert!(idx.exclude_cache.lock().is_some());

        // Switching excludes invalidates cleanly
        let r2 = execute_query(&idx, "pack.idx", &QueryOptions::default(), None);
        assert_eq!(r2.total_hits, 1);

        // Switching back hits cache and mutating index invalidates via revision
        let _ = execute_query(&idx, "", &opts, None);
        let root_id = 0u32;
        idx.insert_entry(0, Some(101), root_id, "fresh.rs", 32, 3000, 0);
        let r3 = execute_query(&idx, "fresh.rs", &opts, None);
        assert_eq!(r3.total_hits, 1);
    }

    #[test]
    fn fast_topk_cap_preserves_exact_total_hits_and_sort_order() {
        let mut idx = build_sample_index();
        let root_id = 0u32;
        for (i, name) in ["zebra.txt", "alpha.txt", "middle.txt", "beta.txt"]
            .into_iter()
            .enumerate()
        {
            idx.insert_entry(0, Some(500 + i as u64), root_id, name, 100 + i as u64, 5000, 0);
        }

        let expr = parse_query_with_options("", 0, false, SearchModes::default());
        let uncapped = execute_query_ids_in_memory_cap(
            &idx,
            &expr,
            Vec::new(),
            &[],
            SortField::Name,
            SortDir::Asc,
            usize::MAX,
            Instant::now(),
            None,
        )
        .unwrap();
        let capped = execute_query_ids_in_memory_cap(
            &idx,
            &expr,
            Vec::new(),
            &[],
            SortField::Name,
            SortDir::Asc,
            3,
            Instant::now(),
            None,
        )
        .unwrap();

        assert!(uncapped.total_hits > 3);
        assert_eq!(capped.total_hits, uncapped.total_hits);
        assert_eq!(capped.matched_ids.len(), 3);
        assert_eq!(capped.matched_ids, uncapped.matched_ids[..3]);
    }

    #[test]
    fn incremental_narrowed_query_matches_full_query() {
        let mut idx = build_sample_index();
        let root_id = 0u32;
        for (i, name) in [
            "report_2025.pdf",
            "report_2026.pdf",
            "readme.md",
            "release.zip",
            "notes.txt",
        ]
        .into_iter()
        .enumerate()
        {
            idx.insert_entry(0, Some(600 + i as u64), root_id, name, 256, 6000, 0);
        }

        let lock = RwLock::new(idx);
        let r_res = execute_query_ids_with_lock(
            &lock,
            "r",
            SortField::Name,
            SortDir::Asc,
            false,
            SearchModes::default(),
            &[],
            None,
        )
        .unwrap();
        let re_narrowed = execute_query_ids_narrowed(
            &lock,
            "re",
            SortField::Name,
            SortDir::Asc,
            SearchModes::default(),
            &r_res.matched_ids,
            None,
        )
        .unwrap();
        let re_full = execute_query_ids_with_lock(
            &lock,
            "re",
            SortField::Name,
            SortDir::Asc,
            false,
            SearchModes::default(),
            &[],
            None,
        )
        .unwrap();

        assert_eq!(re_narrowed.total_hits, re_full.total_hits);
        assert_eq!(re_narrowed.matched_ids, re_full.matched_ids);

        let rep_narrowed = execute_query_ids_narrowed(
            &lock,
            "rep",
            SortField::Name,
            SortDir::Asc,
            SearchModes::default(),
            &re_narrowed.matched_ids,
            None,
        )
        .unwrap();
        let rep_full = execute_query_ids_with_lock(
            &lock,
            "rep",
            SortField::Name,
            SortDir::Asc,
            false,
            SearchModes::default(),
            &[],
            None,
        )
        .unwrap();

        assert_eq!(rep_narrowed.total_hits, 2);
        assert_eq!(rep_narrowed.matched_ids, rep_full.matched_ids);
    }

    #[test]
    fn fast_topk_path_sort_matches_uncapped_path_sort() {
        let mut idx = build_sample_index();
        let root_id = 0u32;
        let dir_z = idx.insert_entry(0, Some(700), root_id, "z_folder", 0, 1000, FLAG_DIR);
        let dir_a = idx.insert_entry(0, Some(701), root_id, "a_folder", 0, 1000, FLAG_DIR);
        idx.insert_entry(0, Some(702), dir_z, "item_z.txt", 10, 1000, 0);
        idx.insert_entry(0, Some(703), dir_a, "item_a.txt", 20, 1000, 0);
        idx.insert_entry(0, Some(704), dir_a, "item_b.txt", 30, 1000, 0);

        let expr = parse_query_with_options("", 0, false, SearchModes::default());
        for dir in [SortDir::Asc, SortDir::Desc] {
            let uncapped = execute_query_ids_in_memory_cap(
                &idx,
                &expr,
                Vec::new(),
                &[],
                SortField::Path,
                dir,
                usize::MAX,
                Instant::now(),
                None,
            )
            .unwrap();
            let capped = execute_query_ids_in_memory_cap(
                &idx,
                &expr,
                Vec::new(),
                &[],
                SortField::Path,
                dir,
                4,
                Instant::now(),
                None,
            )
            .unwrap();
            assert_eq!(capped.total_hits, uncapped.total_hits);
            assert_eq!(capped.matched_ids.len(), 4);
            assert_eq!(capped.matched_ids, uncapped.matched_ids[..4]);
        }
    }

    #[test]
    fn packed_name_keys_and_subtree_excludes_match_exact_semantics() {
        let mut idx = build_sample_index();
        let root_id = 0u32;
        let nm = idx.insert_entry(0, Some(800), root_id, "node_modules", 0, 1000, FLAG_DIR);
        let sub = idx.insert_entry(0, Some(801), nm, "pkg", 0, 1000, FLAG_DIR);
        let nested_git = idx.insert_entry(0, Some(802), sub, ".git", 0, 1000, FLAG_DIR);
        idx.insert_entry(0, Some(803), nested_git, "HEAD", 16, 1000, 0);
        idx.insert_entry(0, Some(804), root_id, "prefix_long_a.rs", 10, 1000, 0);
        idx.insert_entry(0, Some(805), root_id, "prefix_long_B.rs", 10, 1000, 0);
        idx.insert_entry(0, Some(806), root_id, "Kelvin_test.txt", 10, 1000, 0);
        idx.insert_entry(0, Some(807), root_id, "zebra.tmp", 10, 1000, 0);

        let excludes = vec!["node_modules".into(), ".git".into(), "*.tmp".into()];
        let expr = parse_query_with_options("", 0, false, SearchModes::default());
        for dir in [SortDir::Asc, SortDir::Desc] {
            let uncapped = execute_query_ids_in_memory_cap(
                &idx,
                &expr,
                Vec::new(),
                &excludes,
                SortField::Name,
                dir,
                usize::MAX,
                Instant::now(),
                None,
            )
            .unwrap();
            let capped = execute_query_ids_in_memory_cap(
                &idx,
                &expr,
                Vec::new(),
                &excludes,
                SortField::Name,
                dir,
                4,
                Instant::now(),
                None,
            )
            .unwrap();
            assert_eq!(capped.total_hits, uncapped.total_hits);
            assert_eq!(capped.matched_ids, uncapped.matched_ids[..4]);
            for id in &uncapped.matched_ids {
                let p = idx.full_path(*id).to_string_lossy().to_string();
                assert!(!p.contains("node_modules") && !p.ends_with(".tmp"));
            }
        }

        let path_out = execute_query(
            &idx,
            "path:src\\main",
            &QueryOptions::default(),
            None,
        );
        assert_eq!(path_out.total_hits, 1);
        assert_eq!(path_out.rows[0].name, "main.rs");
    }

    #[test]
    fn incremental_exclude_mask_and_name_order_stay_exact() {
        let mut idx = build_sample_index();
        let root_id = 0u32;
        let excludes = vec![".git".into(), "node_modules".into(), "*.tmp".into()];

        // Build caches upfront
        warm_empty_caches(&idx, &excludes);

        // 1. Add visible dir + files, an excluded file, and a folder under node_modules
        let nm = idx.insert_entry(0, Some(900), root_id, "node_modules", 0, 1000, FLAG_DIR);
        let nm_child = idx.insert_entry(0, Some(901), nm, "hidden.js", 42, 1000, 0);
        let docs = idx.insert_entry(0, Some(902), root_id, "docs", 0, 1000, FLAG_DIR);
        let doc_a = idx.insert_entry(0, Some(903), docs, "aaa_guide.md", 100, 1000, 0);
        let tmp_f = idx.insert_entry(0, Some(904), docs, "scratch.tmp", 10, 1000, 0);
        let top_new = idx.insert_entry(0, Some(905), root_id, "000_first.txt", 10, 1000, 0);

        // 2. Rename docs into node_modules (should hide docs + aaa_guide.md), then delete tmp_f
        idx.rename_entry(docs, nm, "docs");
        idx.mark_deleted(tmp_f);

        let opts_asc = QueryOptions {
            sort_field: SortField::Name,
            sort_dir: SortDir::Asc,
            excludes: excludes.clone(),
            limit: 100,
            ..Default::default()
        };
        let hidden_out = execute_query(&idx, "", &opts_asc, None);
        assert!(!hidden_out.rows.iter().any(|r| r.entry_id == nm_child || r.entry_id == doc_a));
        assert!(hidden_out.rows.iter().any(|r| r.entry_id == top_new));

        // 3. Move docs back out to root (should reveal docs + aaa_guide.md in both visible_count & results)
        idx.rename_entry(docs, root_id, "docs");
        // Also delete + reuse a slot cleanly
        idx.mark_deleted(top_new);
        let reused = idx.insert_entry(0, Some(906), root_id, "000_reused.rs", 25, 2000, 0);

        for dir in [SortDir::Asc, SortDir::Desc] {
            let inc_out = execute_query(
                &idx,
                "",
                &QueryOptions {
                    sort_field: SortField::Name,
                    sort_dir: dir,
                    excludes: excludes.clone(),
                    limit: 100,
                    ..Default::default()
                },
                None,
            );
            // Force a fresh brute-force rebuild on a clean delta state and confirm 100% parity
            *idx.exclude_cache.lock() = None;
            *idx.name_order_cache.lock() = None;
            idx.exclude_deltas.get_mut().mark_full_rebuild();
            idx.name_order_deltas.get_mut().mark_full_rebuild();

            let fresh_out = execute_query(
                &idx,
                "",
                &QueryOptions {
                    sort_field: SortField::Name,
                    sort_dir: dir,
                    excludes: excludes.clone(),
                    limit: 100,
                    ..Default::default()
                },
                None,
            );

            assert_eq!(inc_out.total_hits, fresh_out.total_hits);
            let inc_ids: Vec<u32> = inc_out.rows.iter().map(|r| r.entry_id).collect();
            let fresh_ids: Vec<u32> = fresh_out.rows.iter().map(|r| r.entry_id).collect();
            assert_eq!(inc_ids, fresh_ids, "mismatch for dir={dir:?}");
            assert!(inc_ids.contains(&doc_a));
            assert!(inc_ids.contains(&reused));
        }
    }
}
