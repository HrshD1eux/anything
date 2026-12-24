use std::path::PathBuf;

mod ncdu_json;
mod tui_du;

use anyhow::Result;
use clap::{Parser, ValueEnum};
use anything_core::{format_size, format_unix_secs, SearchIndex};
use anything_ipc::{connect_and_send, IpcRequest, IpcResponse, IpcSearchModes, IpcSortDir};
use anything_fs::{enumerate_ntfs_volumes, index_directory_walk, index_ntfs_volume};
use anything_query::{execute_query, QueryOptions, SearchModes, SortDir, SortField};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliSort {
    Name,
    Path,
    Size,
    Modified,
}

impl From<CliSort> for SortField {
    fn from(v: CliSort) -> Self {
        match v {
            CliSort::Name => SortField::Name,
            CliSort::Path => SortField::Path,
            CliSort::Size => SortField::Size,
            CliSort::Modified => SortField::Modified,
        }
    }
}

#[derive(Parser, Debug)]
#[command(name = "anything-cli", version, about = "Anything CLI client")]
struct Args {
    /// Search query (instant filter syntax).
    query: Vec<String>,
    /// Maximum number of results to print.
    #[arg(short = 'n', long, default_value_t = 50)]
    limit: usize,
    /// Sort column.
    #[arg(long, value_enum, default_value_t = CliSort::Name)]
    sort: CliSort,
    /// Sort descending.
    #[arg(long)]
    desc: bool,
    /// Enable fuzzy matching (nucleo-matcher).
    #[arg(long)]
    fuzzy: bool,
    /// Case-sensitive search.
    #[arg(long = "case")]
    match_case: bool,
    /// Match against full path as well as filename.
    #[arg(long = "match-path")]
    match_path: bool,
    /// Match whole words only.
    #[arg(long = "whole-word")]
    whole_word: bool,
    /// Treat query terms as regular expressions.
    #[arg(long)]
    regex: bool,
    /// Exclude folder/file names or path substrings (repeatable).
    #[arg(long = "exclude")]
    excludes: Vec<String>,
    /// Standalone mode: scan a specific directory directly without the daemon.
    #[arg(long)]
    walk: Option<PathBuf>,
    /// Standalone mode: scan an NTFS drive letter directly (requires Admin), e.g. C.
    #[arg(long)]
    scan: Option<char>,
    /// Print daemon status.
    #[arg(long)]
    status: bool,
    /// Interactive terminal disk-usage explorer (ncdu replacement), optionally scoped to PATH.
    #[arg(long, num_args = 0..=1, value_name = "PATH")]
    du: Option<Option<PathBuf>>,
    /// Export scanned directory tree to an ncdu-compatible JSON file (use with --du or --walk).
    #[arg(short = 'o', long = "du-out", value_name = "FILE")]
    du_out: Option<PathBuf>,
    /// Open a previously saved ncdu JSON scan file offline in the terminal TUI.
    #[arg(short = 'f', long = "du-file", value_name = "FILE")]
    du_file: Option<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();

    if let Some(ref scan_file) = args.du_file {
        let index = ncdu_json::import_ncdu_json(scan_file)?;
        return tui_du::run_du_tui_from_index(index, scan_file.clone(), true);
    }

    if let Some(ref out_file) = args.du_out {
        let target = args
            .du
            .clone()
            .flatten()
            .or(args.walk.clone())
            .or_else(|| args.query.first().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let abs = std::fs::canonicalize(&target).unwrap_or(target);
        eprintln!("Scanning {} ...", abs.display());
        let mut idx = SearchIndex::with_capacity(32_768);
        let _ = index_directory_walk(&mut idx, &abs)?;
        let count = ncdu_json::export_ncdu_json(&idx, out_file)?;
        println!("Saved {count} entries to {}", out_file.display());
        return Ok(());
    }

    if let Some(du_opt) = args.du {
        let target = du_opt.or(args.walk.clone());
        return tui_du::run_du_tui(target, args.walk.is_some());
    }
    if args
        .query
        .first()
        .is_some_and(|s| s.eq_ignore_ascii_case("ncdu"))
    {
        let target = args.query.get(1).map(PathBuf::from).or(args.walk.clone());
        return tui_du::run_du_tui(target, args.walk.is_some());
    }

    let query_str = args.query.join(" ");

    if args.status && args.walk.is_none() && args.scan.is_none() {
        match connect_and_send(&IpcRequest::Status)? {
            IpcResponse::Status {
                total_indexed,
                volumes,
                indexing,
                memory_mb,
                revision,
            } => {
                println!(
                    "indexed: {} | volumes: {} | memory: {:.1} MB | indexing: {} | rev: {}",
                    total_indexed,
                    volumes.join(", "),
                    memory_mb,
                    indexing,
                    revision
                );
                return Ok(());
            }
            other => anyhow::bail!("unexpected response: {other:?}"),
        }
    }

    if let Some(ref walk_dir) = args.walk {
        let mut idx = SearchIndex::with_capacity(64_000);
        let stats = index_directory_walk(&mut idx, walk_dir)?;
        run_local_query(&idx, &query_str, &args, Some((stats.elapsed_ms, stats.used_raw_mft)));
        return Ok(());
    }

    if let Some(letter) = args.scan {
        let letter_up = letter.to_ascii_uppercase();
        let vols = enumerate_ntfs_volumes();
        let vol = vols
            .into_iter()
            .find(|v| v.letter == letter_up)
            .ok_or_else(|| anyhow::anyhow!("NTFS volume {letter_up}: not found"))?;
        let mut idx = SearchIndex::with_capacity(500_000);
        let stats = index_ntfs_volume(&mut idx, &vol)?;
        run_local_query(&idx, &query_str, &args, Some((stats.elapsed_ms, stats.used_raw_mft)));
        return Ok(());
    }

    let modes = SearchModes {
        match_case: args.match_case,
        match_path: args.match_path,
        whole_word: args.whole_word,
        regex_mode: args.regex,
    };

    let req = IpcRequest::Query {
        query: query_str,
        sort_field: SortField::from(args.sort).into(),
        sort_dir: if args.desc {
            IpcSortDir::Desc
        } else {
            IpcSortDir::Asc
        },
        fuzzy: args.fuzzy,
        modes: IpcSearchModes::from(modes),
        excludes: args.excludes.clone(),
        offset: 0,
        limit: args.limit,
    };

    match connect_and_send(&req)? {
        IpcResponse::QueryResult {
            total_indexed,
            total_hits,
            elapsed_us,
            rows,
            indexing,
        } => {
            for r in &rows {
                let sz = format_size(r.size, r.is_dir);
                let dt = format_unix_secs(r.modified_unix);
                println!("{:<10}  {}  {}", sz, dt, join_parent_name(&r.parent_path, &r.name));
            }
            println!(
                "{} items | {} matches | {:.2} ms{}",
                total_indexed,
                total_hits,
                elapsed_us as f64 / 1000.0,
                if indexing { " | indexing" } else { "" }
            );
        }
        IpcResponse::Error(e) => anyhow::bail!(e),
        _ => anyhow::bail!("unexpected IPC response"),
    }

    Ok(())
}

fn run_local_query(
    idx: &SearchIndex,
    query: &str,
    args: &Args,
    scan_info: Option<(u128, bool)>,
) {
    let opts = QueryOptions {
        sort_field: args.sort.into(),
        sort_dir: if args.desc {
            SortDir::Desc
        } else {
            SortDir::Asc
        },
        fuzzy_mode: args.fuzzy,
        modes: SearchModes {
            match_case: args.match_case,
            match_path: args.match_path,
            whole_word: args.whole_word,
            regex_mode: args.regex,
        },
        excludes: args.excludes.clone(),
        offset: 0,
        limit: args.limit,
    };
    let out = execute_query(idx, query, &opts, None);
    for r in &out.rows {
        let sz = format_size(r.size, r.is_dir);
        let dt = format_unix_secs(r.modified_unix);
        println!("{:<10}  {}  {}", sz, dt, join_parent_name(&r.parent_path, &r.name));
    }
    let extra = match scan_info {
        Some((ms, raw)) => format!(
            " | scan: {} ms ({}) | mem: {:.1} MB",
            ms,
            if raw { "raw $MFT" } else { "walk/usn" },
            idx.estimated_bytes() as f64 / (1024.0 * 1024.0)
        ),
        None => String::new(),
    };
    println!(
        "{} items | {} matches | {:.2} ms{}",
        out.total_indexed,
        out.total_hits,
        out.elapsed_us as f64 / 1000.0,
        extra
    );
}

fn join_parent_name(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else if parent.ends_with('\\') || parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        let sep = if parent.contains('/') && !parent.contains('\\') {
            '/'
        } else {
            std::path::MAIN_SEPARATOR
        };
        format!("{parent}{sep}{name}")
    }
}
