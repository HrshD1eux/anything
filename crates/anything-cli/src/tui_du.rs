use std::io::{self, Stdout, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use anything_core::{format_size, SearchIndex};
use anything_fs::index_directory_walk;
use anything_ipc::{connect_and_send, IpcDiskUsageEntry, IpcRequest, IpcResponse};
use anything_query::{compute_all_folder_totals, query_disk_usage, CachedFolderTotals, DiskUsageOutput};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as term_size, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use crossterm::{cursor, execute, style::Attribute};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuSort {
    SizeDesc,
    NameAsc,
    ItemsDesc,
}

impl DuSort {
    pub fn next(self) -> Self {
        match self {
            Self::SizeDesc => Self::NameAsc,
            Self::NameAsc => Self::ItemsDesc,
            Self::ItemsDesc => Self::SizeDesc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SizeDesc => "size",
            Self::NameAsc => "name",
            Self::ItemsDesc => "items",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DuView {
    pub current_entry_id: Option<u32>,
    pub current_path: String,
    pub parent_entry_id: Option<u32>,
    pub total_size: u64,
    pub items: Vec<IpcDiskUsageEntry>,
}

enum DuBackend {
    Daemon,
    Local {
        root: PathBuf,
        index: SearchIndex,
        totals: CachedFolderTotals,
        root_entry_id: Option<u32>,
    },
}

impl DuBackend {
    fn fetch(&mut self, target: Option<u32>) -> Result<DuView> {
        match self {
            DuBackend::Daemon => {
                match connect_and_send(&IpcRequest::DiskUsage {
                    parent_entry_id: target,
                    limit: 5000,
                })? {
                    IpcResponse::DiskUsage {
                        current_entry_id,
                        current_path,
                        parent_entry_id,
                        total_size,
                        items,
                        ..
                    } => Ok(DuView {
                        current_entry_id,
                        current_path,
                        parent_entry_id,
                        total_size,
                        items,
                    }),
                    IpcResponse::Error(e) => anyhow::bail!(e),
                    _ => anyhow::bail!("unexpected IPC response for DiskUsage"),
                }
            }
            DuBackend::Local {
                index,
                totals,
                root_entry_id,
                ..
            } => {
                let effective = target.or(*root_entry_id);
                let out: DiskUsageOutput = query_disk_usage(index, totals, effective, 5000);
                Ok(DuView {
                    current_entry_id: out.current_entry_id,
                    current_path: out.current_path,
                    parent_entry_id: out.parent_entry_id,
                    total_size: out.total_size,
                    items: out.items.into_iter().map(IpcDiskUsageEntry::from).collect(),
                })
            }
        }
    }

    fn reload_local_if_needed(&mut self) -> Result<()> {
        if let DuBackend::Local {
            root,
            index,
            totals,
            root_entry_id,
        } = self
        {
            let mut new_idx = SearchIndex::with_capacity(16_384);
            let _ = index_directory_walk(&mut new_idx, root)?;
            *totals = compute_all_folder_totals(&new_idx);
            *root_entry_id = new_idx.volumes.first().map(|v| v.root_entry_id);
            *index = new_idx;
        }
        Ok(())
    }

    fn remove_entry_from_local(&mut self, entry_id: u32) {
        if let DuBackend::Local { index, totals, .. } = self {
            index.mark_deleted_tree(entry_id);
            *totals = compute_all_folder_totals(index);
        }
    }

    fn export_to_json(&self, path: &Path) -> Result<usize> {
        match self {
            DuBackend::Local { index, .. } => crate::ncdu_json::export_ncdu_json(index, path),
            DuBackend::Daemon => anyhow::bail!("switch to `--walk <PATH>` or `--du -o` to export a standalone scan"),
        }
    }
}

pub struct DuTuiState {
    pub view: DuView,
    pub selected: usize,
    pub scroll: usize,
    pub sort: DuSort,
    pub nav_stack: Vec<Option<u32>>,
    pub confirm_delete: bool,
    pub show_help: bool,
    pub status_msg: Option<String>,
}

impl DuTuiState {
    pub fn new(mut view: DuView, root_target: Option<u32>) -> Self {
        sort_du_items(&mut view.items, DuSort::SizeDesc);
        Self {
            view,
            selected: 0,
            scroll: 0,
            sort: DuSort::SizeDesc,
            nav_stack: vec![root_target],
            confirm_delete: false,
            show_help: false,
            status_msg: None,
        }
    }

    pub fn set_sort(&mut self, sort: DuSort) {
        self.sort = sort;
        sort_du_items(&mut self.view.items, sort);
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn move_by(&mut self, delta: isize, visible_rows: usize) {
        if self.view.items.is_empty() {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        let max_idx = self.view.items.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max_idx as isize) as usize;
        self.selected = next;
        let rows = visible_rows.max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows {
            self.scroll = self.selected + 1 - rows;
        }
    }

    pub fn selected_item(&self) -> Option<&IpcDiskUsageEntry> {
        self.view.items.get(self.selected)
    }
}

pub fn sort_du_items(items: &mut [IpcDiskUsageEntry], sort: DuSort) {
    items.sort_by(|a, b| match sort {
        DuSort::SizeDesc => b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)),
        DuSort::NameAsc => b
            .is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
        DuSort::ItemsDesc => b
            .item_count
            .cmp(&a.item_count)
            .then_with(|| b.size.cmp(&a.size)),
    });
}

pub fn render_bar(fraction: f64, width: usize) -> String {
    let f = fraction.clamp(0.0, 1.0);
    let filled = ((f * width as f64).round() as usize).min(width);
    let mut s = String::with_capacity(width + 2);
    s.push('[');
    for i in 0..width {
        s.push(if i < filled { '#' } else { ' ' });
    }
    s.push(']');
    s
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, cursor::Hide)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), cursor::Show, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

pub fn run_du_tui(target_path: Option<PathBuf>, force_walk: bool) -> Result<()> {
    let (backend, initial_target) = init_backend(target_path, force_walk)?;
    run_du_tui_with_backend(backend, initial_target, false)
}

pub fn run_du_tui_from_index(index: SearchIndex, source_path: PathBuf, read_only: bool) -> Result<()> {
    let totals = compute_all_folder_totals(&index);
    let root_entry_id = index.volumes.first().map(|v| v.root_entry_id);
    let backend = DuBackend::Local {
        root: source_path,
        index,
        totals,
        root_entry_id,
    };
    run_du_tui_with_backend(backend, root_entry_id, read_only)
}

fn run_du_tui_with_backend(
    mut backend: DuBackend,
    initial_target: Option<u32>,
    read_only: bool,
) -> Result<()> {
    let initial_view = backend.fetch(initial_target)?;
    let mut state = DuTuiState::new(initial_view, initial_target);
    if read_only {
        state.status_msg = Some("Loaded saved ncdu scan (read-only)".into());
    }

    let _guard = TerminalGuard::enter()?;
    let mut stdout = io::stdout();

    loop {
        let (cols, rows) = term_size().unwrap_or((100, 30));
        let list_rows = (rows as usize).saturating_sub(5).max(1);
        draw_screen(&mut stdout, &state, cols as usize, list_rows)?;

        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        if state.confirm_delete {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    if let Some(victim) = state.selected_item().cloned() {
                        let del_res = if read_only {
                            Err(anyhow::anyhow!("read-only offline scan file"))
                        } else if victim.is_volume_root {
                            Err(anyhow::anyhow!("refusing to delete volume root"))
                        } else if victim.is_dir {
                            std::fs::remove_dir_all(&victim.full_path).map_err(anyhow::Error::from)
                        } else {
                            std::fs::remove_file(&victim.full_path).map_err(anyhow::Error::from)
                        };
                        match del_res {
                            Ok(()) => {
                                backend.remove_entry_from_local(victim.entry_id);
                                let current = state.view.current_entry_id;
                                match backend.fetch(current) {
                                    Ok(mut v) => {
                                        sort_du_items(&mut v.items, state.sort);
                                        state.view = v;
                                        if state.selected >= state.view.items.len()
                                            && !state.view.items.is_empty()
                                        {
                                            state.selected = state.view.items.len() - 1;
                                        }
                                        state.status_msg = Some(format!("Deleted {}", victim.name));
                                    }
                                    Err(e) => {
                                        state.status_msg = Some(format!("Refresh failed: {e}"));
                                    }
                                }
                            }
                            Err(e) => {
                                state.status_msg = Some(format!("Delete failed: {e}"));
                            }
                        }
                    }
                    state.confirm_delete = false;
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    state.confirm_delete = false;
                    state.status_msg = Some("Delete cancelled".into());
                }
                _ => {}
            }
            continue;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            break;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => break,
            KeyCode::Up | KeyCode::Char('k') => {
                state.status_msg = None;
                state.move_by(-1, list_rows);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                state.status_msg = None;
                state.move_by(1, list_rows);
            }
            KeyCode::PageUp => state.move_by(-(list_rows as isize), list_rows),
            KeyCode::PageDown => state.move_by(list_rows as isize, list_rows),
            KeyCode::Home | KeyCode::Char('g') => {
                state.selected = 0;
                state.scroll = 0;
            }
            KeyCode::End | KeyCode::Char('G') => {
                let len = state.view.items.len();
                if len > 0 {
                    state.selected = len - 1;
                    state.scroll = len.saturating_sub(list_rows);
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(item) = state.selected_item().cloned() {
                    if item.is_dir {
                        state.status_msg = None;
                        let next_id = Some(item.entry_id);
                        match backend.fetch(next_id) {
                            Ok(mut v) => {
                                sort_du_items(&mut v.items, state.sort);
                                state.nav_stack.push(state.view.current_entry_id);
                                state.view = v;
                                state.selected = 0;
                                state.scroll = 0;
                            }
                            Err(e) => state.status_msg = Some(format!("Open failed: {e}")),
                        }
                    }
                }
            }
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => {
                state.status_msg = None;
                let prev = if let Some(popped) = state.nav_stack.pop() {
                    if popped == state.view.current_entry_id {
                        state.view.parent_entry_id
                    } else {
                        popped
                    }
                } else {
                    state.view.parent_entry_id
                };
                if prev != state.view.current_entry_id || state.view.current_entry_id.is_some() {
                    match backend.fetch(prev) {
                        Ok(mut v) => {
                            sort_du_items(&mut v.items, state.sort);
                            state.view = v;
                            state.selected = 0;
                            state.scroll = 0;
                        }
                        Err(e) => state.status_msg = Some(format!("Up failed: {e}")),
                    }
                }
            }
            KeyCode::Char('s') => state.set_sort(state.sort.next()),
            KeyCode::Char('n') => state.set_sort(DuSort::NameAsc),
            KeyCode::Char('c') => state.set_sort(DuSort::ItemsDesc),
            KeyCode::Char('r') => {
                if read_only {
                    state.status_msg = Some("Offline scan file loaded (no live rescan)".into());
                } else if let Err(e) = backend.reload_local_if_needed() {
                    state.status_msg = Some(format!("Rescan failed: {e}"));
                } else if let Ok(mut v) = backend.fetch(state.view.current_entry_id) {
                    sort_du_items(&mut v.items, state.sort);
                    state.view = v;
                    state.selected = state.selected.min(state.view.items.len().saturating_sub(1));
                    state.status_msg = Some("Refreshed".into());
                }
            }
            KeyCode::Char('w') => {
                let out_path = PathBuf::from("anything-du-scan.json");
                match backend.export_to_json(&out_path) {
                    Ok(n) => state.status_msg = Some(format!("Saved {n} entries to anything-du-scan.json")),
                    Err(e) => state.status_msg = Some(format!("Save failed: {e}")),
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                if read_only {
                    state.status_msg = Some("Offline scan file is read-only".into());
                } else if state.selected_item().is_some() {
                    state.confirm_delete = true;
                }
            }
            KeyCode::Char('?') => state.show_help = !state.show_help,
            _ => {}
        }
    }

    Ok(())
}

fn init_backend(target_path: Option<PathBuf>, force_walk: bool) -> Result<(DuBackend, Option<u32>)> {
    if !force_walk {
        if let Some(ref p) = target_path {
            let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            if let Ok(Some(entry_id)) = resolve_daemon_dir(&abs) {
                return Ok((DuBackend::Daemon, Some(entry_id)));
            }
        } else if connect_and_send(&IpcRequest::Ping).is_ok() {
            return Ok((DuBackend::Daemon, None));
        }
    }

    let walk_dir = target_path.unwrap_or_else(|| PathBuf::from("."));
    let abs_root = std::fs::canonicalize(&walk_dir).unwrap_or(walk_dir);
    eprintln!("Scanning {} ...", abs_root.display());
    let mut index = SearchIndex::with_capacity(32_768);
    let _ = index_directory_walk(&mut index, &abs_root)?;
    let totals = compute_all_folder_totals(&index);
    let root_entry_id = index.volumes.first().map(|v| v.root_entry_id);
    Ok((
        DuBackend::Local {
            root: abs_root,
            index,
            totals,
            root_entry_id,
        },
        root_entry_id,
    ))
}

fn resolve_daemon_dir(abs_path: &Path) -> Result<Option<u32>> {
    let norm_target = normalize_path_str(&abs_path.to_string_lossy());
    let mut current: Option<u32> = None;

    for _depth in 0..64 {
        let resp = connect_and_send(&IpcRequest::DiskUsage {
            parent_entry_id: current,
            limit: 5000,
        })?;
        let IpcResponse::DiskUsage {
            current_path,
            items,
            ..
        } = resp
        else {
            return Ok(None);
        };

        if current.is_some() && normalize_path_str(&current_path) == norm_target {
            return Ok(current);
        }

        let mut next: Option<u32> = None;
        for item in items {
            if !item.is_dir {
                continue;
            }
            let item_norm = normalize_path_str(&item.full_path);
            if item_norm == norm_target {
                return Ok(Some(item.entry_id));
            }
            if norm_target.starts_with(&item_norm)
                && (norm_target.len() == item_norm.len()
                    || norm_target.as_bytes().get(item_norm.len()) == Some(&b'/'))
            {
                next = Some(item.entry_id);
                break;
            }
        }
        let Some(id) = next else {
            return Ok(None);
        };
        current = Some(id);
    }
    Ok(None)
}

fn normalize_path_str(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    if s.starts_with("//?/") {
        s = s[4..].to_string();
    }
    while s.len() > 1 && s.ends_with('/') {
        if s.len() == 3 && s.as_bytes()[1] == b':' {
            break;
        }
        s.pop();
    }
    #[cfg(windows)]
    {
        s.make_ascii_lowercase();
    }
    s
}

fn draw_screen(
    out: &mut Stdout,
    state: &DuTuiState,
    cols: usize,
    list_rows: usize,
) -> io::Result<()> {
    let w = cols.max(40);
    write!(out, "\x1b[H\x1b[2J")?;

    // Header line 1
    let header = format!(
        " anything du | {} | {} | sort: {}",
        state.view.current_path,
        format_size(state.view.total_size, false),
        state.sort.label()
    );
    write!(
        out,
        "{}{:<width$}{}\r\n",
        Attribute::Reverse,
        truncate_chars(&header, w),
        Attribute::Reset,
        width = w
    )?;

    // Header line 2
    write!(
        out,
        " {:<19} {:>10} {:>9}  {}\r\n",
        "Share", "Size", "Items", "Name"
    )?;
    write!(out, "{}\r\n", "-".repeat(w))?;

    let denom = state.view.total_size.max(1) as f64;
    if state.view.items.is_empty() {
        write!(out, " (empty directory)\r\n")?;
    } else {
        let end = (state.scroll + list_rows).min(state.view.items.len());
        for idx in state.scroll..end {
            let item = &state.view.items[idx];
            let frac = item.size as f64 / denom;
            let bar = render_bar(frac, 10);
            let pct = frac * 100.0;
            let sz = format_size(item.size, false);
            let suffix = if item.is_dir && !item.name.ends_with('/') && !item.name.ends_with('\\') {
                "/"
            } else {
                ""
            };
            let cap_info = if item.is_volume_root && item.volume_total_bytes > 0 {
                let used = item
                    .volume_total_bytes
                    .saturating_sub(item.volume_free_bytes);
                format!(
                    "  [{} used / {} total]",
                    format_size(used, false),
                    format_size(item.volume_total_bytes, false)
                )
            } else {
                String::new()
            };
            let line = format!(
                "{}{} {:>5.1}% {:>10} {:>9}  {}{}{}",
                if idx == state.selected { ">" } else { " " },
                bar,
                pct,
                sz,
                item.item_count,
                item.name,
                suffix,
                cap_info
            );
            if idx == state.selected {
                write!(
                    out,
                    "{}{:<width$}{}\r\n",
                    Attribute::Reverse,
                    truncate_chars(&line, w),
                    Attribute::Reset,
                    width = w
                )?;
            } else {
                write!(out, "{}\r\n", truncate_chars(&line, w))?;
            }
        }
    }

    // Move to footer row
    let used_rows = state.view.items.len().min(list_rows).max(1);
    for _ in used_rows..list_rows {
        write!(out, "\r\n")?;
    }

    write!(out, "{}\r\n", "-".repeat(w))?;
    let footer = if state.confirm_delete {
        let victim = state
            .selected_item()
            .map(|i| i.name.as_str())
            .unwrap_or("item");
        format!(" Delete '{victim}' permanently? [y/N]")
    } else if state.show_help {
        " Up/k Down/j Move | Enter/l Open | Bksp/h Up | s/n/c Sort | w Save JSON | d Del | r Rescan | q Quit".into()
    } else if let Some(ref msg) = state.status_msg {
        format!(" {msg}  (? help | q quit)")
    } else {
        format!(
            " {}/{} items | Enter:open  Bksp:up  s:sort  w:save  d:del  r:rescan  ?:help  q:quit",
            if state.view.items.is_empty() {
                0
            } else {
                state.selected + 1
            },
            state.view.items.len()
        )
    };
    write!(out, "{}", truncate_chars(&footer, w))?;
    out.flush()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    if max_chars > 0 {
        out.push('~');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(name: &str, size: u64, items: u32, is_dir: bool) -> IpcDiskUsageEntry {
        IpcDiskUsageEntry {
            entry_id: 1,
            name: name.into(),
            full_path: name.into(),
            size,
            item_count: items,
            is_dir,
            is_volume_root: false,
            volume_total_bytes: 0,
            volume_free_bytes: 0,
        }
    }

    #[test]
    fn bar_clamps_bounds() {
        assert_eq!(render_bar(-0.5, 10), "[          ]");
        assert_eq!(render_bar(0.5, 10), "[#####     ]");
        assert_eq!(render_bar(2.0, 10), "[##########]");
    }

    #[test]
    fn state_navigation_and_sorting_work() {
        let view = DuView {
            current_entry_id: Some(1),
            current_path: "/tmp".into(),
            parent_entry_id: None,
            total_size: 1000,
            items: vec![
                sample_entry("small.bin", 100, 1, false),
                sample_entry("logs", 600, 42, true),
                sample_entry("alpha", 300, 5, true),
            ],
        };
        let mut st = DuTuiState::new(view, None);
        assert_eq!(st.view.items[0].name, "logs");

        st.move_by(1, 2);
        assert_eq!(st.selected, 1);
        st.move_by(10, 2);
        assert_eq!(st.selected, 2);
        assert_eq!(st.scroll, 1);

        st.set_sort(DuSort::NameAsc);
        assert_eq!(st.view.items[0].name, "alpha");
        st.set_sort(DuSort::ItemsDesc);
        assert_eq!(st.view.items[0].name, "logs");
    }
}
