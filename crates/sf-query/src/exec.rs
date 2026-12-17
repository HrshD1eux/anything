use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use memchr::memmem;
use nucleo_matcher::{Config, Matcher, Utf32Str};
use parking_lot::RwLock;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use sf_core::arena::{cmp_str_ci, to_lowercase_fast, write_lowercase_into};
use sf_core::{SearchIndex, FLAG_DELETED, FLAG_DIR, NO_PARENT};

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
    fuzzy_score: u32,
}

impl MatchCtx {
    fn new() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT.match_paths()),
            utf32_buf: Vec::with_capacity(128),
            lower_buf: String::with_capacity(128),
            fuzzy_score: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum ContentPolicy<'a> {
    InlineDisk,
    AssumeConst(bool),
    Precomputed(&'a [(String, bool, bool)]),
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

    let scored_ids = collect_scored_ids_in_memory(
        index,
        &expr,
        excludes,
        ContentPolicy::InlineDisk,
        cancel,
    )?;

    finish_sort_cached(
        index,
        scored_ids,
        &expr,
        highlight_terms,
        sort_field,
        sort_dir,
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
        let scored_ids = collect_scored_ids_in_memory(
            &idx,
            &expr,
            excludes,
            ContentPolicy::InlineDisk,
            cancel,
        )?;
        return finish_sort_cached(
            &idx,
            scored_ids,
            &expr,
            highlight_terms,
            sort_field,
            sort_dir,
            t0,
            cancel,
        );
    }

    // Collect conservative candidate paths under read lock, then drop lock before ANY disk I/O!
    let mut content_needles: Vec<(String, String, bool)> = Vec::new();
    collect_content_needles(&expr, &mut content_needles);

    let candidates: Vec<(u32, u32, PathBuf, bool, bool)> = {
        let idx = lock.read();
        let raw_cands = collect_candidate_ids_any_content(&idx, &expr, excludes, cancel)?;
        raw_cands
            .into_iter()
            .map(|(id, score)| {
                let flags = idx.flags[id as usize];
                let eligible = (flags & FLAG_DIR == 0)
                    && idx.sizes[id as usize] > 0
                    && idx.sizes[id as usize] <= MAX_CONTENT_SCAN_BYTES;
                (
                    id,
                    score,
                    idx.full_path(id),
                    eligible,
                    true,
                )
            })
            .collect()
    };

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    // Evaluate content filters completely outside the index lock.
    let needle_results: Vec<(u32, u32, Vec<(String, bool, bool)>)> = candidates
        .into_par_iter()
        .filter_map(|(id, score, path, eligible, _)| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return None;
            }
            if !eligible || is_cloud_placeholder(&path) {
                let flags: Vec<(String, bool, bool)> = content_needles
                    .iter()
                    .map(|(_, l, mc)| (l.clone(), *mc, false))
                    .collect();
                return Some((id, score, flags));
            }
            let flags: Vec<(String, bool, bool)> = content_needles
                .iter()
                .map(|(raw, lower, mc)| {
                    let needle = if *mc { raw.as_bytes() } else { lower.as_bytes() };
                    (lower.clone(), *mc, file_contains(&path, needle, *mc))
                })
                .collect();
            Some((id, score, flags))
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    let idx = lock.read();
    let mut mctx = MatchCtx::new();
    let mut surviving: Vec<(u32, u32)> = Vec::new();
    for (id, score, flags) in needle_results {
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
            ContentPolicy::Precomputed(&flags),
        ) {
            surviving.push((id, mctx.fuzzy_score));
        }
    }

    finish_sort_cached(
        &idx,
        surviving,
        &expr,
        highlight_terms,
        sort_field,
        sort_dir,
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

fn collect_candidate_ids_any_content(
    index: &SearchIndex,
    expr: &QueryExpr,
    excludes: &[String],
    cancel: Option<&AtomicBool>,
) -> Option<Vec<(u32, u32)>> {
    let excl_set = build_excluded_dir_set(index, excludes);
    let path_excludes = collect_path_excludes(excludes);
    let name_excludes = collect_name_excludes(excludes);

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
            for id in start..end {
                let flags = index.flags[id];
                if flags & FLAG_DELETED != 0 || index.parents[id] == NO_PARENT {
                    continue;
                }
                if !name_excludes.is_empty() {
                    write_lowercase_into(index.name(id as u32), &mut mctx.lower_buf);
                    if name_excludes
                        .iter()
                        .any(|pat| matches_exclude_pattern(&mctx.lower_buf, pat))
                    {
                        continue;
                    }
                }
                mctx.fuzzy_score = 0;
                let pass_t = eval_expr(index, id as u32, expr, &mut mctx, ContentPolicy::AssumeConst(true));
                let score_t = mctx.fuzzy_score;
                let pass = pass_t || eval_expr(index, id as u32, expr, &mut mctx, ContentPolicy::AssumeConst(false));
                if pass {
                    local.push((id as u32, score_t.max(mctx.fuzzy_score)));
                }
            }
            local
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    ids = ids
        .into_par_iter()
        .filter(|&(id, _)| passes_chain_and_path_excludes(index, id, &excl_set, &path_excludes))
        .collect();

    Some(ids)
}

fn collect_scored_ids_in_memory(
    index: &SearchIndex,
    expr: &QueryExpr,
    excludes: &[String],
    policy: ContentPolicy<'_>,
    cancel: Option<&AtomicBool>,
) -> Option<Vec<(u32, u32)>> {
    let excl_set = build_excluded_dir_set(index, excludes);
    let path_excludes = collect_path_excludes(excludes);
    let name_excludes = collect_name_excludes(excludes);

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
            for id in start..end {
                let flags = index.flags[id];
                if flags & FLAG_DELETED != 0 || index.parents[id] == NO_PARENT {
                    continue;
                }
                if !name_excludes.is_empty() {
                    write_lowercase_into(index.name(id as u32), &mut mctx.lower_buf);
                    if name_excludes
                        .iter()
                        .any(|pat| matches_exclude_pattern(&mctx.lower_buf, pat))
                    {
                        continue;
                    }
                }
                mctx.fuzzy_score = 0;
                if eval_expr(index, id as u32, expr, &mut mctx, policy) {
                    local.push((id as u32, mctx.fuzzy_score));
                }
            }
            local
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    scored_ids = scored_ids
        .into_par_iter()
        .filter(|&(id, _)| passes_chain_and_path_excludes(index, id, &excl_set, &path_excludes))
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    Some(scored_ids)
}

#[allow(clippy::too_many_arguments)]
fn finish_sort_cached(
    index: &SearchIndex,
    mut scored_ids: Vec<(u32, u32)>,
    expr: &QueryExpr,
    highlight_terms: Vec<String>,
    sort_field: SortField,
    sort_dir: SortDir,
    t0: Instant,
    cancel: Option<&AtomicBool>,
) -> Option<CachedQueryIds> {
    let has_fuzzy = expr.has_fuzzy_pred();
    let total_hits = scored_ids.len();

    let matched_ids: Vec<u32> =
        if has_fuzzy && sort_field == SortField::Name && sort_dir == SortDir::Asc {
            if scored_ids.len() > MAX_DISPLAY_HITS {
                scored_ids.select_nth_unstable_by(MAX_DISPLAY_HITS, |a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| cmp_str_ci(index.name(a.0), index.name(b.0)))
                });
                scored_ids.truncate(MAX_DISPLAY_HITS);
            }
            scored_ids.par_sort_unstable_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| cmp_str_ci(index.name(a.0), index.name(b.0)))
            });
            scored_ids.into_iter().map(|(id, _)| id).collect()
        } else {
            let mut ids: Vec<u32> = scored_ids.into_iter().map(|(id, _)| id).collect();
            sort_matches_capped(index, &mut ids, sort_field, sort_dir, MAX_DISPLAY_HITS);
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

#[inline]
fn passes_chain_and_path_excludes(
    index: &SearchIndex,
    id: u32,
    excl_set: &FxHashSet<u32>,
    path_excludes: &[String],
) -> bool {
    if !has_live_unexcluded_chain(index, id, excl_set) {
        return false;
    }
    if !path_excludes.is_empty() {
        let full = to_lowercase_fast(&index.full_path(id).to_string_lossy());
        if path_excludes.iter().any(|p| full.contains(p.as_str())) {
            return false;
        }
    }
    true
}

fn build_excluded_dir_set(index: &SearchIndex, excludes: &[String]) -> FxHashSet<u32> {
    let mut set = FxHashSet::default();
    let dir_names = collect_name_excludes(excludes);
    if dir_names.is_empty() {
        return set;
    }
    let mut lower_buf = String::with_capacity(64);
    for idx in 0..index.len() {
        if index.flags[idx] & FLAG_DELETED != 0 || index.flags[idx] & FLAG_DIR == 0 {
            continue;
        }
        write_lowercase_into(index.name(idx as u32), &mut lower_buf);
        if dir_names
            .iter()
            .any(|pat| matches_exclude_pattern(&lower_buf, pat))
        {
            set.insert(idx as u32);
        }
    }
    set
}

#[inline]
fn matches_exclude_pattern(lower_name: &str, pat: &str) -> bool {
    if !pat.contains('*') {
        return lower_name == pat;
    }
    if pat.starts_with('*') && pat.ends_with('*') && pat.len() >= 2 {
        let mid = &pat[1..pat.len() - 1];
        return lower_name.contains(mid);
    }
    if let Some(suf) = pat.strip_prefix('*') {
        return lower_name.ends_with(suf);
    }
    if let Some(pre) = pat.strip_suffix('*') {
        return lower_name.starts_with(pre);
    }
    lower_name == pat
}

#[inline]
fn has_live_unexcluded_chain(
    index: &SearchIndex,
    entry_id: u32,
    excluded_dirs: &FxHashSet<u32>,
) -> bool {
    let idx = entry_id as usize;
    if idx >= index.flags.len() || (index.flags[idx] & FLAG_DELETED != 0) {
        return false;
    }
    if excluded_dirs.contains(&entry_id) {
        return false;
    }
    let mut cur = index.parents[idx];
    let mut guard = 0u32;
    while cur != NO_PARENT && guard < 256 {
        let cidx = cur as usize;
        if cidx >= index.flags.len() || (index.flags[cidx] & FLAG_DELETED != 0) {
            return false;
        }
        if excluded_dirs.contains(&cur) {
            return false;
        }
        cur = index.parents[cidx];
        guard += 1;
    }
    true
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
                size: index.sizes[idx],
                modified_unix: index.modified[idx],
                is_dir: index.flags[idx] & FLAG_DIR != 0,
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
            cmp_u64(index.sizes[idx], *op, *bytes)
        }
        FilterPred::Modified { op, unix_secs } => cmp_i64(index.modified[idx], *op, *unix_secs),
        FilterPred::Substring {
            raw,
            lower,
            match_case,
            match_path,
            whole_word,
        } => {
            let needle = if *match_case {
                raw.as_bytes()
            } else {
                lower.as_bytes()
            };
            if *match_path {
                let full = index.full_path(id);
                let full_s = full.to_string_lossy();
                let hay = if *match_case {
                    full_s.as_bytes()
                } else {
                    write_lowercase_into(&full_s, &mut mctx.lower_buf);
                    mctx.lower_buf.as_bytes()
                };
                if *whole_word {
                    contains_whole_word(hay, needle)
                } else {
                    memmem::find(hay, needle).is_some()
                }
            } else {
                let name = index.name(id);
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
                let full = index.full_path(id);
                regex.is_match(&full.to_string_lossy())
            } else {
                regex.is_match(index.name(id))
            }
        }
        FilterPred::PathContains {
            raw,
            lower,
            match_case,
        } => {
            let full = index.full_path(id);
            let full_s = full.to_string_lossy();
            if *match_case {
                full_s.contains(raw.as_str())
            } else {
                write_lowercase_into(&full_s, &mut mctx.lower_buf);
                mctx.lower_buf.contains(lower.as_str())
            }
        }
        FilterPred::Content {
            raw,
            lower,
            match_case,
        } => match policy {
            ContentPolicy::AssumeConst(v) => v,
            ContentPolicy::Precomputed(list) => list
                .iter()
                .find(|(l, mc, _)| l == lower && mc == match_case)
                .map(|(_, _, ok)| *ok)
                .unwrap_or(false),
            ContentPolicy::InlineDisk => {
                if index.flags[idx] & FLAG_DIR != 0 || index.sizes[idx] == 0 {
                    return false;
                }
                if index.sizes[idx] > MAX_CONTENT_SCAN_BYTES {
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
    let excl_set = build_excluded_dir_set(index, excludes);
    let path_excludes = collect_path_excludes(excludes);
    let name_excludes = collect_name_excludes(excludes);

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
            for id in start..end {
                let flags = index.flags[id];
                if flags & FLAG_DELETED != 0
                    || flags & FLAG_DIR != 0
                    || index.parents[id] == NO_PARENT
                    || index.sizes[id] == 0
                {
                    continue;
                }
                if !name_excludes.is_empty() {
                    write_lowercase_into(index.name(id as u32), &mut mctx.lower_buf);
                    if name_excludes
                        .iter()
                        .any(|pat| matches_exclude_pattern(&mctx.lower_buf, pat))
                    {
                        continue;
                    }
                }
                mctx.fuzzy_score = 0;
                if eval_expr(index, id as u32, &expr, &mut mctx, ContentPolicy::InlineDisk) {
                    local.push(id as u32);
                }
            }
            local
        })
        .collect();

    if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
        return None;
    }

    let filtered: Vec<u32> = ids
        .into_par_iter()
        .filter(|&id| passes_chain_and_path_excludes(index, id, &excl_set, &path_excludes))
        .collect();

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

    loop {
        let Ok(n) = f.read(&mut buf[carry..]) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        let total = carry + n;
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
    if ids.len() <= 1 {
        return;
    }
    let desc = dir == SortDir::Desc;
    match field {
        SortField::Name => {
            let cmp = |&a: &u32, &b: &u32| {
                let da = index.is_dir(a);
                let db = index.is_dir(b);
                let ord = db
                    .cmp(&da)
                    .then_with(|| cmp_str_ci(index.name(a), index.name(b)));
                if desc { ord.reverse() } else { ord }
            };
            if ids.len() > cap {
                ids.select_nth_unstable_by(cap, cmp);
                ids.truncate(cap);
            }
            ids.par_sort_unstable_by(cmp);
        }
        SortField::Size => {
            let cmp = |&a: &u32, &b: &u32| {
                let ord = index.sizes[a as usize].cmp(&index.sizes[b as usize]);
                if desc { ord.reverse() } else { ord }
            };
            if ids.len() > cap {
                ids.select_nth_unstable_by(cap, cmp);
                ids.truncate(cap);
            }
            ids.par_sort_unstable_by(cmp);
        }
        SortField::Modified => {
            let cmp = |&a: &u32, &b: &u32| {
                let ord = index.modified[a as usize].cmp(&index.modified[b as usize]);
                if desc { ord.reverse() } else { ord }
            };
            if ids.len() > cap {
                ids.select_nth_unstable_by(cap, cmp);
                ids.truncate(cap);
            }
            ids.par_sort_unstable_by(cmp);
        }
        SortField::Path => {
            let mut unique_parents: Vec<u32> =
                ids.iter().map(|&id| index.parents[id as usize]).collect();
            unique_parents.par_sort_unstable();
            unique_parents.dedup();

            let mut ranked_dirs: Vec<(u32, String)> = unique_parents
                .into_par_iter()
                .map(|pid| {
                    let path_str = if pid == NO_PARENT {
                        String::new()
                    } else {
                        to_lowercase_fast(&index.full_path(pid).to_string_lossy())
                    };
                    (pid, path_str)
                })
                .collect();
            ranked_dirs.par_sort_unstable_by(|a, b| a.1.cmp(&b.1));

            let mut rank_map: FxHashMap<u32, u32> =
                FxHashMap::with_capacity_and_hasher(ranked_dirs.len(), Default::default());
            for (rank, (pid, _)) in ranked_dirs.into_iter().enumerate() {
                rank_map.insert(pid, rank as u32);
            }

            let cmp = |&a: &u32, &b: &u32| {
                let ra = rank_map.get(&index.parents[a as usize]).copied().unwrap_or(0);
                let rb = rank_map.get(&index.parents[b as usize]).copied().unwrap_or(0);
                let ord = ra
                    .cmp(&rb)
                    .then_with(|| cmp_str_ci(index.name(a), index.name(b)));
                if desc { ord.reverse() } else { ord }
            };
            if ids.len() > cap {
                ids.select_nth_unstable_by(cap, cmp);
                ids.truncate(cap);
            }
            ids.par_sort_unstable_by(cmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{
        collect_duplicate_size_candidates, compute_all_folder_totals, find_duplicates,
        query_disk_usage, DupeMode,
    };
    use sf_core::VolumeInfo;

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
        let dir = std::env::temp_dir().join("sf_query_content_dupe_test");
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
}
