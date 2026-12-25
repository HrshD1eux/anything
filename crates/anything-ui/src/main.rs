#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod efu;
mod i18n;
mod icons;
mod preview;
mod shell;
mod theme;
mod tray;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Key, Pos2, Rect, Stroke, Vec2};
use egui_extras::{Column, TableBuilder};
use regex::RegexBuilder;
use anything_core::{
    format_size, format_size_with_unit, format_unix_secs, SearchIndex, SizeDisplayUnit,
    FLAG_HIDDEN, FLAG_SYSTEM,
};
use anything_ipc::{
    connect_and_send, IpcDiskUsageEntry, IpcDupeMode, IpcDuplicateGroup, IpcExportFormat,
    IpcRequest, IpcResponse, IpcRow, IpcSearchModes, IpcSortDir, IpcSortField,
};
use anything_query::{
    compute_all_folder_totals, execute_query, find_duplicates, query_disk_usage, QueryOptions,
    MAX_DISPLAY_HITS,
};

use crate::config::{
    default_custom_filters, default_excludes, AppConfig, Bookmark, CustomFilter, HotkeyChoice,
    ThemeKind,
};
use crate::i18n::LocaleCatalog;
use crate::icons::{
    app_icon_data, paint_search_icon, paint_sort_chevron, paint_status_dot, paint_typed_entry_icon,
};
use crate::preview::{ItemPreview, PreviewWorker};
use crate::theme::{apply_theme, install_fonts, ThemePalette};
use crate::tray::{acquire_single_instance, TrayEvent, TrayHost};

pub const APP_ID: &str = "com.hrshd1eux.anything";
const PAGE_WINDOW: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppView {
    Search,
    DiskUsage,
    Duplicates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypeFilter {
    All,
    Folders,
    Files,
    Documents,
    Images,
    Audio,
    Video,
    Archives,
    Code,
}

impl TypeFilter {
    const QUICK: [Self; 5] = [Self::All, Self::Folders, Self::Files, Self::Documents, Self::Images];

    const ALL: [TypeFilter; 9] = [
        TypeFilter::All,
        TypeFilter::Folders,
        TypeFilter::Files,
        TypeFilter::Documents,
        TypeFilter::Images,
        TypeFilter::Audio,
        TypeFilter::Video,
        TypeFilter::Archives,
        TypeFilter::Code,
    ];

    fn label_key(self) -> &'static str {
        match self {
            TypeFilter::All => "filter.all",
            TypeFilter::Folders => "filter.folders",
            TypeFilter::Files => "filter.files",
            TypeFilter::Documents => "filter.documents",
            TypeFilter::Images => "filter.images",
            TypeFilter::Audio => "filter.audio",
            TypeFilter::Video => "filter.video",
            TypeFilter::Archives => "filter.archives",
            TypeFilter::Code => "filter.code",
        }
    }

    fn label(self) -> &'static str {
        match self {
            TypeFilter::All => "All",
            TypeFilter::Folders => "Folders",
            TypeFilter::Files => "Files",
            TypeFilter::Documents => "Documents",
            TypeFilter::Images => "Images",
            TypeFilter::Audio => "Audio",
            TypeFilter::Video => "Video",
            TypeFilter::Archives => "Archives",
            TypeFilter::Code => "Code",
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            TypeFilter::All => "",
            TypeFilter::Folders => "dir:",
            TypeFilter::Files => "file:",
            TypeFilter::Documents => "ext:pdf;doc;docx;txt;md;rtf;odt;xlsx;csv;pptx",
            TypeFilter::Images => "ext:png;jpg;jpeg;webp;gif;bmp;svg;ico;tiff",
            TypeFilter::Audio => "ext:mp3;wav;flac;aac;ogg;m4a;opus",
            TypeFilter::Video => "ext:mp4;mkv;avi;mov;webm;wmv",
            TypeFilter::Archives => "ext:zip;7z;rar;tar;gz;xz;zst",
            TypeFilter::Code => "ext:rs;py;ts;tsx;js;jsx;c;cpp;h;hpp;go;java;cs;toml;json;yaml;sql",
        }
    }
}

#[derive(Clone)]
enum WorkerReq {
    Search {
        generation: u64,
        effective_query: String,
        sort_field: IpcSortField,
        sort_dir: IpcSortDir,
        fuzzy: bool,
        modes: IpcSearchModes,
        excludes: Vec<String>,
        offset: usize,
        limit: usize,
    },
    DiskUsage {
        parent_entry_id: Option<u32>,
    },
    Duplicates {
        query: String,
        excludes: Vec<String>,
        mode: IpcDupeMode,
        max_groups: usize,
        max_hash_mb: u64,
    },
    GetIncludes,
    SetIncludes {
        paths: Vec<String>,
    },
    GetContentRoots,
    SetContentRoots {
        paths: Vec<String>,
    },
    ExportQuery {
        effective_query: String,
        sort_field: IpcSortField,
        sort_dir: IpcSortDir,
        fuzzy: bool,
        modes: IpcSearchModes,
        excludes: Vec<String>,
        format: IpcExportFormat,
        output_path: String,
    },
    GetHttpConfig,
    SetHttpConfig {
        enabled: bool,
        bind_addr: String,
    },
    GetEtpConfig,
    SetEtpConfig {
        enabled: bool,
        bind_addr: String,
    },
    OpenFileList(String),
    CloseFileList,
}

enum WorkerResp {
    Search {
        generation: u64,
        effective_query: String,
        sort_field: IpcSortField,
        sort_dir: IpcSortDir,
        fuzzy: bool,
        modes: IpcSearchModes,
        offset: usize,
        total_indexed: usize,
        total_hits: usize,
        elapsed_us: u64,
        rows: Vec<IpcRow>,
        indexing: bool,
        error: Option<String>,
    },
    DiskUsage {
        current_entry_id: Option<u32>,
        current_path: String,
        parent_entry_id: Option<u32>,
        total_size: u64,
        elapsed_us: u64,
        items: Vec<IpcDiskUsageEntry>,
        error: Option<String>,
    },
    Duplicates {
        total_groups: usize,
        total_wasted_bytes: u64,
        elapsed_us: u64,
        groups: Vec<IpcDuplicateGroup>,
        error: Option<String>,
    },
    Includes {
        paths: Vec<String>,
        added_entries: usize,
        error: Option<String>,
    },
    ContentRoots {
        paths: Vec<String>,
        indexed_files: usize,
        error: Option<String>,
    },
    Exported {
        exported_count: usize,
        elapsed_us: u64,
        output_path: String,
        error: Option<String>,
    },
    HttpConfig {
        enabled: bool,
        bind_addr: String,
        running: bool,
        error: Option<String>,
    },
    EtpConfig {
        enabled: bool,
        bind_addr: String,
        running: bool,
        error: Option<String>,
    },
    FileListStatus {
        path: Option<String>,
        entries: usize,
        error: Option<String>,
    },
}

struct DaemonStatusInfo {
    total_indexed: usize,
    volumes: Vec<String>,
    indexing: bool,
    memory_mb: f64,
    revision: u64,
    error: Option<String>,
}

struct DiskUsageState {
    loading: bool,
    current_entry_id: Option<u32>,
    current_path: String,
    parent_entry_id: Option<u32>,
    total_size: u64,
    elapsed_us: u64,
    items: Arc<Vec<IpcDiskUsageEntry>>,
    error: Option<String>,
}

impl Default for DiskUsageState {
    fn default() -> Self {
        Self {
            loading: false,
            current_entry_id: None,
            current_path: "All Volumes".into(),
            parent_entry_id: None,
            total_size: 0,
            elapsed_us: 0,
            items: Arc::new(Vec::new()),
            error: None,
        }
    }
}

struct DuplicatesState {
    loading: bool,
    mode: IpcDupeMode,
    max_groups: usize,
    max_hash_mb: u64,
    total_groups: usize,
    total_wasted_bytes: u64,
    elapsed_us: u64,
    groups: Arc<Vec<IpcDuplicateGroup>>,
    error: Option<String>,
}

impl Default for DuplicatesState {
    fn default() -> Self {
        Self {
            loading: false,
            mode: IpcDupeMode::SameSizeAndName,
            max_groups: 500,
            max_hash_mb: 2048,
            total_groups: 0,
            total_wasted_bytes: 0,
            elapsed_us: 0,
            groups: Arc::new(Vec::new()),
            error: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Csv,
    Efu,
    Txt,
    M3u8,
    Json,
}

impl ExportFormat {
    fn ext(self) -> &'static str {
        match self {
            ExportFormat::Csv => "csv",
            ExportFormat::Efu => "efu",
            ExportFormat::Txt => "txt",
            ExportFormat::M3u8 => "m3u8",
            ExportFormat::Json => "json",
        }
    }

    fn to_ipc(self) -> IpcExportFormat {
        match self {
            ExportFormat::Csv => IpcExportFormat::Csv,
            ExportFormat::Efu => IpcExportFormat::Efu,
            ExportFormat::Txt => IpcExportFormat::Txt,
            ExportFormat::M3u8 => IpcExportFormat::M3u8,
            ExportFormat::Json => IpcExportFormat::Json,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RenameCaseMode {
    Keep,
    Lower,
    Upper,
}

#[derive(Clone)]
struct BatchRenameState {
    /// `(full_path, original_name)` pairs.
    items: Vec<(String, String)>,
    find: String,
    replace: String,
    use_regex: bool,
    prefix: String,
    suffix: String,
    counter_start: u32,
    counter_pad: usize,
    case_mode: RenameCaseMode,
}

#[derive(Clone)]
struct SearchTab {
    query: String,
    type_filter: TypeFilter,
    active_custom_filter: Option<usize>,
    fuzzy_mode: bool,
    search_modes: IpcSearchModes,
    sort_field: IpcSortField,
    sort_dir: IpcSortDir,
    total_hits: usize,
    elapsed_us: u64,
    cached_offset: usize,
    cached_rows: Vec<IpcRow>,
    selected_idx: Option<usize>,
    selection_anchor: Option<usize>,
    selected_rows: BTreeSet<usize>,
}

impl Default for SearchTab {
    fn default() -> Self {
        Self {
            query: String::new(),
            type_filter: TypeFilter::All,
            active_custom_filter: None,
            fuzzy_mode: false,
            search_modes: IpcSearchModes::default(),
            sort_field: IpcSortField::Name,
            sort_dir: IpcSortDir::Asc,
            total_hits: 0,
            elapsed_us: 0,
            cached_offset: 0,
            cached_rows: Vec::new(),
            selected_idx: Some(0),
            selection_anchor: Some(0),
            selected_rows: BTreeSet::new(),
        }
    }
}

struct SearchApp {
    config: AppConfig,
    pal: ThemePalette,
    view: AppView,
    query: String,
    type_filter: TypeFilter,
    active_custom_filter: Option<usize>,
    fuzzy_mode: bool,
    search_modes: IpcSearchModes,
    sort_field: IpcSortField,
    sort_dir: IpcSortDir,
    generation: u64,
    last_applied_generation: u64,

    total_indexed: usize,
    total_hits: usize,
    elapsed_us: u64,
    indexing: bool,
    status_error: Option<String>,
    is_standalone_walk: bool,

    cached_offset: usize,
    cached_rows: Vec<IpcRow>,
    selected_idx: Option<usize>,
    selection_anchor: Option<usize>,
    selected_rows: BTreeSet<usize>,
    hovered_row: Option<usize>,
    scroll_to_selected: bool,

    show_details_pane: bool,
    search_menu_open: bool,
    show_status_dialog: bool,
    show_excludes_dialog: bool,
    show_bookmarks_dialog: bool,
    show_custom_filters_dialog: bool,
    show_options_dialog: bool,
    show_help_dialog: bool,
    show_export_dialog: bool,
    show_efu_dialog: bool,

    new_exclude_draft: String,
    new_bookmark_name: String,
    new_filter_name: String,
    new_filter_query: String,
    new_include_draft: String,
    include_paths: Vec<String>,
    includes_loading: bool,
    new_content_root_draft: String,
    content_root_paths: Vec<String>,
    content_indexed_files: usize,
    content_roots_loading: bool,
    explorer_menu_enabled: bool,
    tabs: Vec<SearchTab>,
    active_tab: usize,
    locale: Arc<LocaleCatalog>,
    available_locales: Vec<(String, String)>,
    export_path_draft: String,
    export_format: ExportFormat,
    export_loading: bool,
    efu_path_draft: String,
    active_efu_path: Option<String>,
    http_enabled: bool,
    http_bind_addr: String,
    http_running: bool,
    etp_enabled: bool,
    etp_bind_addr: String,
    etp_running: bool,
    daemon_status: Option<DaemonStatusInfo>,

    rename_target: Option<(String, String)>,
    rename_needs_focus: bool,
    batch_rename: Option<BatchRenameState>,
    rename_undo_stack: Vec<Vec<(String, String)>>,
    delete_targets: Vec<(String, String)>,
    toast: Option<(String, Instant)>,

    disk_usage: DiskUsageState,
    duplicates: DuplicatesState,

    preview_cache: Option<ItemPreview>,
    preview_worker: PreviewWorker,
    tray_host: TrayHost,
    window_visible: bool,
    applied_initial_topmost: bool,
    rev_rx: Receiver<(u64, bool)>,
    last_seen_revision: u64,
    last_auto_refresh: Instant,
    in_flight_window: Option<(usize, usize)>,

    req_tx: Sender<WorkerReq>,
    res_rx: Receiver<WorkerResp>,
    focus_search: bool,
    blur_search: bool,
    search_has_focus: bool,
    search_widget_id: Option<egui::Id>,
}

struct LaunchOptions {
    initial_query: Option<String>,
    initial_view: AppView,
    theme_override: Option<ThemeKind>,
}

impl SearchApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        local_index: Option<Arc<SearchIndex>>,
        launch: LaunchOptions,
    ) -> Self {
        let mut config = AppConfig::load();
        if let Some(t) = launch.theme_override {
            config.theme = t;
        }
        install_fonts(&cc.egui_ctx);
        let pal = apply_theme(&cc.egui_ctx, config.theme);
        let locale = Arc::new(LocaleCatalog::load(&config.language));
        let available_locales = LocaleCatalog::discover_available();

        let is_standalone_walk = local_index.is_some();
        let (req_tx, req_rx) = mpsc::channel::<WorkerReq>();
        let (res_tx, res_rx) = mpsc::channel::<WorkerResp>();
        let (rev_tx, rev_rx) = mpsc::channel::<(u64, bool)>();
        let ctx_clone = cc.egui_ctx.clone();
        let ctx_rev = cc.egui_ctx.clone();

        std::thread::Builder::new()
            .name("anything-query-worker".into())
            .spawn(move || worker_loop(req_rx, res_tx, ctx_clone, local_index))
            .expect("spawn query worker");

        if !is_standalone_walk {
            std::thread::Builder::new()
                .name("anything-rev-poller".into())
                .spawn(move || {
                    let mut last_rev = 0u64;
                    let mut was_online = false;
                    loop {
                        std::thread::sleep(Duration::from_millis(5000));
                        match connect_and_send(&IpcRequest::Status) {
                            Ok(IpcResponse::Status { revision, .. }) => {
                                if !was_online || (revision != 0 && revision != last_rev) {
                                    was_online = true;
                                    last_rev = revision;
                                    if rev_tx.send((revision, true)).is_err() {
                                        break;
                                    }
                                    ctx_rev.request_repaint();
                                }
                            }
                            _ => {
                                was_online = false;
                            }
                        }
                    }
                })
                .expect("spawn revision poller");
        }

        let preview_worker = PreviewWorker::spawn(cc.egui_ctx.clone());
        let tray_host = TrayHost::spawn(cc.egui_ctx.clone(), config.hotkey);
        let default_export = std::env::var("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("Desktop")
            .join("anything_export.csv")
            .to_string_lossy()
            .into_owned();

        let initial_query = launch.initial_query.unwrap_or_default();
        let initial_tab = SearchTab {
            query: initial_query.clone(),
            ..SearchTab::default()
        };
        let mut app = Self {
            config,
            pal,
            view: launch.initial_view,
            query: initial_query,
            type_filter: TypeFilter::All,
            active_custom_filter: None,
            fuzzy_mode: false,
            search_modes: IpcSearchModes::default(),
            sort_field: IpcSortField::Name,
            sort_dir: IpcSortDir::Asc,
            generation: 0,
            last_applied_generation: 0,
            total_indexed: 0,
            total_hits: 0,
            elapsed_us: 0,
            indexing: false,
            status_error: None,
            is_standalone_walk,
            cached_offset: 0,
            cached_rows: Vec::new(),
            selected_idx: None,
            selection_anchor: None,
            selected_rows: BTreeSet::new(),
            hovered_row: None,
            scroll_to_selected: false,
            show_details_pane: false,
            search_menu_open: false,
            show_status_dialog: false,
            show_excludes_dialog: false,
            show_bookmarks_dialog: false,
            show_custom_filters_dialog: false,
            show_options_dialog: false,
            show_help_dialog: false,
            show_export_dialog: false,
            show_efu_dialog: false,
            new_exclude_draft: String::new(),
            new_bookmark_name: String::new(),
            new_filter_name: String::new(),
            new_filter_query: String::new(),
            new_include_draft: String::new(),
            include_paths: Vec::new(),
            includes_loading: false,
            new_content_root_draft: String::new(),
            content_root_paths: Vec::new(),
            content_indexed_files: 0,
            content_roots_loading: false,
            explorer_menu_enabled: shell::is_explorer_menu_enabled(),
            tabs: vec![initial_tab],
            active_tab: 0,
            locale,
            available_locales,
            export_path_draft: default_export,
            export_format: ExportFormat::Csv,
            export_loading: false,
            efu_path_draft: String::new(),
            active_efu_path: None,
            http_enabled: false,
            http_bind_addr: "127.0.0.1:8088".into(),
            http_running: false,
            etp_enabled: false,
            etp_bind_addr: "127.0.0.1:2121".into(),
            etp_running: false,
            daemon_status: None,
            rename_target: None,
            rename_needs_focus: false,
            batch_rename: None,
            rename_undo_stack: Vec::new(),
            delete_targets: Vec::new(),
            toast: None,
            disk_usage: DiskUsageState::default(),
            duplicates: DuplicatesState::default(),
            preview_cache: None,
            preview_worker,
            tray_host,
            window_visible: true,
            applied_initial_topmost: false,
            rev_rx,
            last_seen_revision: 0,
            last_auto_refresh: Instant::now(),
            in_flight_window: None,
            req_tx,
            res_rx,
            focus_search: true,
            blur_search: false,
            search_has_focus: true,
            search_widget_id: None,
        };
        match app.view {
            AppView::Search => {
                app.select_single_row(Some(0));
                app.dispatch_fetch(0);
            }
            AppView::DiskUsage => app.dispatch_disk_usage(None),
            AppView::Duplicates => app.dispatch_duplicates(),
        }
        app
    }

    fn tr<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        self.locale.tr(key, fallback)
    }

    fn tr_fmt(&self, key: &str, fallback: &str, vars: &[(&str, &str)]) -> String {
        self.locale.tr_fmt(key, fallback, vars)
    }

    fn set_theme(&mut self, ctx: &egui::Context, kind: ThemeKind) {
        self.config.theme = kind;
        self.pal = apply_theme(ctx, kind);
        self.config.save();
    }

    fn set_always_on_top(&mut self, ctx: &egui::Context, on_top: bool) {
        self.config.always_on_top = on_top;
        self.config.save();
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if on_top {
            egui::WindowLevel::AlwaysOnTop
        } else {
            egui::WindowLevel::Normal
        }));
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn active_filter_label(&self) -> Option<String> {
        if let Some(idx) = self.active_custom_filter {
            if let Some(cf) = self.config.custom_filters.get(idx) {
                return Some(self.tr_fmt(
                    "banner.filter_prefix",
                    "Filter: {name}",
                    &[("name", &cf.name)],
                ));
            }
        }
        if self.type_filter != TypeFilter::All {
            let lbl = self.tr(self.type_filter.label_key(), self.type_filter.label());
            return Some(self.tr_fmt("banner.filter_prefix", "Filter: {name}", &[("name", lbl)]));
        }
        None
    }

    fn has_active_narrowing(&self) -> bool {
        self.active_custom_filter.is_some()
            || self.type_filter != TypeFilter::All
            || self.fuzzy_mode
            || self.search_modes != IpcSearchModes::default()
    }

    fn reset_active_filters(&mut self) {
        self.type_filter = TypeFilter::All;
        self.active_custom_filter = None;
        self.fuzzy_mode = false;
        self.search_modes = IpcSearchModes::default();
        self.select_single_row(Some(0));
        self.dispatch_fetch(0);
    }

    fn effective_query(&self) -> String {
        let prefix = if let Some(idx) = self.active_custom_filter {
            self.config
                .custom_filters
                .get(idx)
                .map(|f| f.query.as_str())
                .unwrap_or("")
        } else {
            self.type_filter.prefix()
        };
        let q = self.query.trim();
        if prefix.is_empty() {
            q.to_string()
        } else if q.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix} {q}")
        }
    }

    fn select_single_row(&mut self, idx: Option<usize>) {
        self.selected_idx = idx;
        self.selection_anchor = idx;
        self.selected_rows.clear();
        if let Some(i) = idx {
            self.selected_rows.insert(i);
        }
    }

    fn toggle_row_selection(&mut self, idx: usize) {
        if self.selected_rows.contains(&idx) {
            self.selected_rows.remove(&idx);
            if self.selected_idx == Some(idx) {
                self.selected_idx = self.selected_rows.iter().next_back().copied();
            }
        } else {
            self.selected_rows.insert(idx);
            self.selected_idx = Some(idx);
            self.selection_anchor = Some(idx);
        }
    }

    fn range_select_to(&mut self, idx: usize) {
        let anchor = self.selection_anchor.unwrap_or(idx);
        let (lo, hi) = if anchor <= idx {
            (anchor, idx)
        } else {
            (idx, anchor)
        };
        self.selected_rows.clear();
        for i in lo..=hi {
            self.selected_rows.insert(i);
        }
        self.selected_idx = Some(idx);
    }

    fn selected_items_with_names(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for &idx in &self.selected_rows {
            if idx >= self.cached_offset && idx < self.cached_offset + self.cached_rows.len() {
                let r = &self.cached_rows[idx - self.cached_offset];
                out.push((join_parent_name(&r.parent_path, &r.name), r.name.clone()));
            }
        }
        if out.is_empty() {
            if let Some(r) = self.selected_row() {
                out.push((join_parent_name(&r.parent_path, &r.name), r.name.clone()));
            }
        }
        out
    }

    fn dispatch_fetch(&mut self, offset: usize) {
        self.generation = self.generation.wrapping_add(1);
        let eff = self.effective_query();
        self.in_flight_window = Some((offset, offset + PAGE_WINDOW));
        let _ = self.req_tx.send(WorkerReq::Search {
            generation: self.generation,
            effective_query: eff,
            sort_field: self.sort_field,
            sort_dir: self.sort_dir,
            fuzzy: self.fuzzy_mode,
            modes: self.search_modes,
            excludes: self.config.active_excludes(),
            offset,
            limit: PAGE_WINDOW,
        });
    }

    fn dispatch_disk_usage(&mut self, parent_entry_id: Option<u32>) {
        self.disk_usage.loading = true;
        self.disk_usage.error = None;
        let _ = self.req_tx.send(WorkerReq::DiskUsage { parent_entry_id });
    }

    fn dispatch_duplicates(&mut self) {
        self.duplicates.loading = true;
        self.duplicates.error = None;
        let _ = self.req_tx.send(WorkerReq::Duplicates {
            query: self.effective_query(),
            excludes: self.config.active_excludes(),
            mode: self.duplicates.mode,
            max_groups: self.duplicates.max_groups,
            max_hash_mb: self.duplicates.max_hash_mb,
        });
    }

    fn dispatch_get_includes(&mut self) {
        if self.is_standalone_walk {
            return;
        }
        self.includes_loading = true;
        let _ = self.req_tx.send(WorkerReq::GetIncludes);
    }

    fn dispatch_set_includes(&mut self, paths: Vec<String>) {
        if self.is_standalone_walk {
            return;
        }
        self.includes_loading = true;
        let _ = self.req_tx.send(WorkerReq::SetIncludes { paths });
    }

    fn dispatch_get_content_roots(&mut self) {
        if self.is_standalone_walk {
            return;
        }
        self.content_roots_loading = true;
        let _ = self.req_tx.send(WorkerReq::GetContentRoots);
    }

    fn dispatch_set_content_roots(&mut self, paths: Vec<String>) {
        if self.is_standalone_walk {
            return;
        }
        self.content_roots_loading = true;
        let _ = self.req_tx.send(WorkerReq::SetContentRoots { paths });
    }

    fn save_active_tab_state(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.query = self.query.clone();
            tab.type_filter = self.type_filter;
            tab.active_custom_filter = self.active_custom_filter;
            tab.fuzzy_mode = self.fuzzy_mode;
            tab.search_modes = self.search_modes;
            tab.sort_field = self.sort_field;
            tab.sort_dir = self.sort_dir;
            tab.total_hits = self.total_hits;
            tab.elapsed_us = self.elapsed_us;
            tab.cached_offset = self.cached_offset;
            tab.cached_rows = self.cached_rows.clone();
            tab.selected_idx = self.selected_idx;
            tab.selection_anchor = self.selection_anchor;
            tab.selected_rows = self.selected_rows.clone();
        }
    }

    fn load_tab_state(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.get(idx).cloned() {
            self.active_tab = idx;
            self.query = tab.query;
            self.type_filter = tab.type_filter;
            self.active_custom_filter = tab.active_custom_filter;
            self.fuzzy_mode = tab.fuzzy_mode;
            self.search_modes = tab.search_modes;
            self.sort_field = tab.sort_field;
            self.sort_dir = tab.sort_dir;
            self.total_hits = tab.total_hits;
            self.elapsed_us = tab.elapsed_us;
            self.cached_offset = tab.cached_offset;
            self.cached_rows = tab.cached_rows;
            self.selected_idx = tab.selected_idx;
            self.selection_anchor = tab.selection_anchor;
            self.selected_rows = tab.selected_rows;
            self.focus_search = true;
            self.dispatch_fetch(self.cached_offset);
        }
    }

    fn switch_to_tab(&mut self, idx: usize) {
        if idx == self.active_tab || idx >= self.tabs.len() {
            return;
        }
        self.save_active_tab_state();
        self.load_tab_state(idx);
    }

    fn new_tab(&mut self) {
        self.save_active_tab_state();
        self.tabs.push(SearchTab::default());
        let new_idx = self.tabs.len() - 1;
        self.load_tab_state(new_idx);
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() <= 1 || idx >= self.tabs.len() {
            return;
        }
        self.save_active_tab_state();
        self.tabs.remove(idx);
        let next_idx = if idx < self.active_tab {
            self.active_tab - 1
        } else if idx == self.active_tab {
            idx.min(self.tabs.len() - 1)
        } else {
            self.active_tab
        };
        self.load_tab_state(next_idx);
    }

    fn dispatch_export_query(&mut self) {
        self.export_loading = true;
        let _ = self.req_tx.send(WorkerReq::ExportQuery {
            effective_query: self.effective_query(),
            sort_field: self.sort_field,
            sort_dir: self.sort_dir,
            fuzzy: self.fuzzy_mode,
            modes: self.search_modes,
            excludes: self.config.active_excludes(),
            format: self.export_format.to_ipc(),
            output_path: self.export_path_draft.clone(),
        });
    }

    fn dispatch_get_http_config(&mut self) {
        if self.is_standalone_walk {
            return;
        }
        let _ = self.req_tx.send(WorkerReq::GetHttpConfig);
    }

    fn dispatch_set_http_config(&mut self, enabled: bool, bind_addr: String) {
        if self.is_standalone_walk {
            return;
        }
        let _ = self.req_tx.send(WorkerReq::SetHttpConfig { enabled, bind_addr });
    }

    fn dispatch_get_etp_config(&mut self) {
        if self.is_standalone_walk {
            return;
        }
        let _ = self.req_tx.send(WorkerReq::GetEtpConfig);
    }

    fn dispatch_set_etp_config(&mut self, enabled: bool, bind_addr: String) {
        if self.is_standalone_walk {
            return;
        }
        let _ = self.req_tx.send(WorkerReq::SetEtpConfig { enabled, bind_addr });
    }

    fn dispatch_open_efu(&mut self, path: String) {
        let _ = self.req_tx.send(WorkerReq::OpenFileList(path));
    }

    fn dispatch_close_efu(&mut self) {
        let _ = self.req_tx.send(WorkerReq::CloseFileList);
    }

    fn open_rename_for_selection(&mut self) {
        let items = self.selected_items_with_names();
        if items.len() > 1 {
            self.batch_rename = Some(BatchRenameState {
                items,
                find: String::new(),
                replace: String::new(),
                use_regex: false,
                prefix: String::new(),
                suffix: String::new(),
                counter_start: 1,
                counter_pad: 3,
                case_mode: RenameCaseMode::Keep,
            });
        } else if let Some((full, name)) = items.into_iter().next() {
            self.rename_target = Some((full, name));
            self.rename_needs_focus = true;
        }
    }

    fn undo_last_rename(&mut self) {
        let Some(ops) = self.rename_undo_stack.pop() else {
            self.set_toast(self.tr("toast.nothing_to_undo", "Nothing to undo").to_owned());
            return;
        };
        let mut undone = 0usize;
        let mut failed = 0usize;
        for (current_full, orig_name) in ops.iter().rev() {
            if shell::rename_item(current_full, orig_name).is_ok() {
                undone += 1;
            } else {
                failed += 1;
            }
        }
        if failed == 0 {
            self.set_toast(self.tr_fmt(
                "toast.undid_renames",
                "Undid {count} rename(s)",
                &[("count", &undone.to_string())],
            ));
        } else {
            self.set_toast(self.tr_fmt(
                "toast.undid_renames_partial",
                "Undid {done} rename(s), {failed} failed",
                &[
                    ("done", &undone.to_string()),
                    ("failed", &failed.to_string()),
                ],
            ));
        }
        self.dispatch_fetch(self.cached_offset);
    }

    fn drain_results(&mut self) {
        if let Some(prev) = self.preview_worker.try_recv_latest() {
            if let Some(expected_path) = self.selected_full_path() {
                if prev.full_path == expected_path {
                    self.preview_cache = Some(prev);
                }
            }
        }

        let mut latest_rev = None;
        while let Ok((rev, came_online)) = self.rev_rx.try_recv() {
            latest_rev = Some((rev, came_online));
        }
        if let Some((rev, came_online)) = latest_rev {
            let daemon_reconnected = self.status_error.is_some()
                || (came_online && self.last_seen_revision == 0);
            let small_live_update = self.last_seen_revision != 0
                && rev != self.last_seen_revision
                && self.total_hits <= 5_000
                && self.last_auto_refresh.elapsed() >= Duration::from_secs(4);
            self.last_seen_revision = rev;

            if (daemon_reconnected || small_live_update)
                && self.window_visible
                && self.in_flight_window.is_none()
            {
                self.last_auto_refresh = Instant::now();
                match self.view {
                    AppView::Search => self.dispatch_fetch(self.cached_offset),
                    AppView::DiskUsage => self.dispatch_disk_usage(self.disk_usage.current_entry_id),
                    AppView::Duplicates => {}
                }
            }
        }

        let current_eff = self.effective_query();
        while let Ok(resp) = self.res_rx.try_recv() {
            match resp {
                WorkerResp::Search {
                    generation,
                    effective_query,
                    sort_field,
                    sort_dir,
                    fuzzy,
                    modes,
                    offset,
                    total_indexed,
                    total_hits,
                    elapsed_us,
                    rows,
                    indexing,
                    error,
                } => {
                    if generation < self.last_applied_generation
                        || effective_query != current_eff
                        || (sort_field, sort_dir, fuzzy, modes)
                            != (
                                self.sort_field,
                                self.sort_dir,
                                self.fuzzy_mode,
                                self.search_modes,
                            )
                    {
                        continue;
                    }
                    self.last_applied_generation = generation;
                    self.in_flight_window = None;
                    if let Some(err) = error {
                        self.status_error = Some(err);
                        continue;
                    }
                    self.status_error = None;
                    self.total_indexed = total_indexed;
                    self.total_hits = total_hits;
                    self.elapsed_us = elapsed_us;
                    self.indexing = indexing;
                    self.cached_offset = offset;
                    self.cached_rows = rows;

                    let display_cap = self.total_hits.min(MAX_DISPLAY_HITS);
                    self.selected_rows.retain(|&i| i < display_cap);
                    if display_cap == 0 {
                        self.select_single_row(None);
                        self.preview_cache = None;
                    } else if let Some(sel) = self.selected_idx {
                        if sel >= display_cap {
                            self.select_single_row(Some(display_cap - 1));
                        }
                    } else {
                        self.select_single_row(Some(0));
                    }
                    self.refresh_preview_if_needed();
                }
                WorkerResp::DiskUsage {
                    current_entry_id,
                    current_path,
                    parent_entry_id,
                    total_size,
                    elapsed_us,
                    items,
                    error,
                } => {
                    self.disk_usage.loading = false;
                    self.disk_usage.error = error;
                    if self.disk_usage.error.is_none() {
                        self.disk_usage.current_entry_id = current_entry_id;
                        self.disk_usage.current_path = current_path;
                        self.disk_usage.parent_entry_id = parent_entry_id;
                        self.disk_usage.total_size = total_size;
                        self.disk_usage.elapsed_us = elapsed_us;
                        self.disk_usage.items = Arc::new(items);
                    }
                }
                WorkerResp::Duplicates {
                    total_groups,
                    total_wasted_bytes,
                    elapsed_us,
                    groups,
                    error,
                } => {
                    self.duplicates.loading = false;
                    self.duplicates.error = error;
                    if self.duplicates.error.is_none() {
                        self.duplicates.total_groups = total_groups;
                        self.duplicates.total_wasted_bytes = total_wasted_bytes;
                        self.duplicates.elapsed_us = elapsed_us;
                        self.duplicates.groups = Arc::new(groups);
                    }
                }
                WorkerResp::Includes {
                    paths,
                    added_entries,
                    error,
                } => {
                    self.includes_loading = false;
                    if let Some(e) = error {
                        self.set_toast(self.tr_fmt(
                            "toast.include_failed",
                            "Include update failed: {error}",
                            &[("error", &e)],
                        ));
                    } else {
                        self.include_paths = paths;
                        if added_entries > 0 {
                            self.set_toast(self.tr_fmt(
                                "toast.includes_indexed",
                                "Indexed {count} new entries from included folders",
                                &[("count", &added_entries.to_string())],
                            ));
                            self.dispatch_fetch(self.cached_offset);
                        }
                    }
                }
                WorkerResp::ContentRoots {
                    paths,
                    indexed_files,
                    error,
                } => {
                    self.content_roots_loading = false;
                    if let Some(e) = error {
                        self.set_toast(self.tr_fmt(
                            "toast.content_error",
                            "Content index error: {error}",
                            &[("error", &e)],
                        ));
                    } else {
                        self.content_root_paths = paths;
                        self.content_indexed_files = indexed_files;
                    }
                }
                WorkerResp::Exported {
                    exported_count,
                    elapsed_us,
                    output_path,
                    error,
                } => {
                    self.export_loading = false;
                    if let Some(e) = error {
                        self.set_toast(self.tr_fmt(
                            "toast.export_failed",
                            "Export failed: {error}",
                            &[("error", &e)],
                        ));
                    } else {
                        let cnt_s = format_thousands(exported_count);
                        let ms_s = format!("{:.1}", elapsed_us as f64 / 1000.0);
                        self.set_toast(self.tr_fmt(
                            "toast.exported",
                            "Exported {count} rows in {ms} ms to {path}",
                            &[("count", &cnt_s), ("ms", &ms_s), ("path", &output_path)],
                        ));
                        self.show_export_dialog = false;
                    }
                }
                WorkerResp::HttpConfig {
                    enabled,
                    bind_addr,
                    running,
                    error,
                } => {
                    if let Some(e) = error {
                        self.set_toast(self.tr_fmt(
                            "toast.http_error",
                            "HTTP server error: {error}",
                            &[("error", &e)],
                        ));
                    } else {
                        self.http_enabled = enabled;
                        self.http_bind_addr = bind_addr;
                        self.http_running = running;
                    }
                }
                WorkerResp::EtpConfig {
                    enabled,
                    bind_addr,
                    running,
                    error,
                } => {
                    if let Some(e) = error {
                        self.set_toast(self.tr_fmt(
                            "toast.etp_error",
                            "ETP server error: {error}",
                            &[("error", &e)],
                        ));
                    } else {
                        self.etp_enabled = enabled;
                        self.etp_bind_addr = bind_addr;
                        self.etp_running = running;
                    }
                }
                WorkerResp::FileListStatus {
                    path,
                    entries,
                    error,
                } => {
                    if let Some(e) = error {
                        self.set_toast(self.tr_fmt(
                            "toast.efu_error",
                            "File list error: {error}",
                            &[("error", &e)],
                        ));
                    } else if let Some(p) = path {
                        self.active_efu_path = Some(p.clone());
                        self.show_efu_dialog = false;
                        let cnt_s = format_thousands(entries);
                        self.set_toast(self.tr_fmt(
                            "toast.efu_opened",
                            "Opened file list ({count} entries)",
                            &[("count", &cnt_s)],
                        ));
                        self.select_single_row(Some(0));
                        self.dispatch_fetch(0);
                    } else {
                        self.active_efu_path = None;
                        self.set_toast(
                            self.tr("toast.efu_closed", "Closed file list; resumed live index")
                                .to_owned(),
                        );
                        self.select_single_row(Some(0));
                        self.dispatch_fetch(0);
                    }
                }
            }
        }
    }

    fn selected_row(&self) -> Option<&IpcRow> {
        let idx = self.selected_idx?;
        if idx >= self.cached_offset && idx < self.cached_offset + self.cached_rows.len() {
            Some(&self.cached_rows[idx - self.cached_offset])
        } else {
            None
        }
    }

    fn selected_full_path(&self) -> Option<String> {
        let r = self.selected_row()?;
        Some(join_parent_name(&r.parent_path, &r.name))
    }

    fn refresh_preview_if_needed(&mut self) {
        if !self.show_details_pane || self.view != AppView::Search {
            return;
        }
        let Some(row) = self.selected_row().cloned() else {
            self.preview_cache = None;
            return;
        };
        let full = join_parent_name(&row.parent_path, &row.name);
        if self
            .preview_cache
            .as_ref()
            .map(|p| p.full_path == full)
            .unwrap_or(false)
        {
            return;
        }
        self.preview_cache = Some(ItemPreview {
            full_path: full.clone(),
            text_snippet: None,
            note: None,
            is_dir: row.is_dir,
            child_count: None,
            loading: true,
        });
        self.preview_worker.request(full, row.is_dir);
    }

    fn row_at(&mut self, global_idx: usize) -> Option<&IpcRow> {
        if global_idx >= self.cached_offset
            && global_idx < self.cached_offset + self.cached_rows.len()
        {
            return Some(&self.cached_rows[global_idx - self.cached_offset]);
        }

        let target_offset = global_idx.saturating_sub(PAGE_WINDOW / 4);
        let already_fetching = self
            .in_flight_window
            .map(|(s, e)| global_idx >= s && global_idx < e)
            .unwrap_or(false);
        if !already_fetching {
            self.dispatch_fetch(target_offset);
        }
        None
    }

    fn toggle_sort(&mut self, field: IpcSortField) {
        if self.sort_field == field {
            self.sort_dir = match self.sort_dir {
                IpcSortDir::Asc => IpcSortDir::Desc,
                IpcSortDir::Desc => IpcSortDir::Asc,
            };
        } else {
            self.sort_field = field;
            self.sort_dir = match field {
                IpcSortField::Size | IpcSortField::Modified => IpcSortDir::Desc,
                IpcSortField::Name | IpcSortField::Path => IpcSortDir::Asc,
            };
        }
        self.dispatch_fetch(0);
    }

    fn query_daemon_status(&mut self) {
        if self.is_standalone_walk {
            self.daemon_status = Some(DaemonStatusInfo {
                total_indexed: self.total_indexed,
                volumes: vec!["Local Directory Walk".into()],
                indexing: false,
                memory_mb: 0.0,
                revision: 1,
                error: None,
            });
            return;
        }
        self.daemon_status = Some(match connect_and_send(&IpcRequest::Status) {
            Ok(IpcResponse::Status {
                total_indexed,
                volumes,
                indexing,
                memory_mb,
                revision,
            }) => DaemonStatusInfo {
                total_indexed,
                volumes,
                indexing,
                memory_mb,
                revision,
                error: None,
            },
            Ok(other) => DaemonStatusInfo {
                total_indexed: 0,
                volumes: Vec::new(),
                indexing: false,
                memory_mb: 0.0,
                revision: 0,
                error: Some(format!("Unexpected response: {other:?}")),
            },
            Err(e) => DaemonStatusInfo {
                total_indexed: 0,
                volumes: Vec::new(),
                indexing: false,
                memory_mb: 0.0,
                revision: 0,
                error: Some(e.to_string()),
            },
        });
    }

    fn apply_bookmark(&mut self, bm: &Bookmark) {
        self.view = AppView::Search;
        self.query = bm.query.clone();
        self.fuzzy_mode = bm.fuzzy;
        self.type_filter = TypeFilter::All;
        self.active_custom_filter = None;
        self.select_single_row(Some(0));
        self.dispatch_fetch(0);
        self.focus_search = true;
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let modifiers = ctx.input(|i| i.modifiers);

        if ctx.input(|i| i.key_pressed(Key::F1)) {
            self.show_help_dialog = !self.show_help_dialog;
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::L) || i.key_pressed(Key::F)) {
            self.focus_search = true;
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::P)) {
            self.show_options_dialog = !self.show_options_dialog;
            if self.show_options_dialog {
                self.explorer_menu_enabled = shell::is_explorer_menu_enabled();
                self.available_locales = LocaleCatalog::discover_available();
                self.dispatch_get_includes();
                self.dispatch_get_content_roots();
                self.dispatch_get_http_config();
                self.dispatch_get_etp_config();
            }
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::T)) && self.view == AppView::Search {
            self.new_tab();
        }
        if modifiers.ctrl
            && ctx.input(|i| i.key_pressed(Key::W))
            && self.view == AppView::Search
            && self.tabs.len() > 1
        {
            self.close_tab(self.active_tab);
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::O)) && self.view == AppView::Search {
            self.show_efu_dialog = !self.show_efu_dialog;
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::S)) && self.view == AppView::Search {
            self.show_export_dialog = true;
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::D)) {
            self.new_bookmark_name = if self.query.trim().is_empty() {
                "New Bookmark".into()
            } else {
                self.query.trim().to_string()
            };
            self.show_bookmarks_dialog = true;
        }
        if modifiers.ctrl && modifiers.shift && ctx.input(|i| i.key_pressed(Key::B)) {
            self.show_bookmarks_dialog = !self.show_bookmarks_dialog;
        }
        if modifiers.ctrl && modifiers.shift && ctx.input(|i| i.key_pressed(Key::F)) {
            self.show_custom_filters_dialog = !self.show_custom_filters_dialog;
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::I)) {
            self.search_modes.match_case = !self.search_modes.match_case;
            self.dispatch_fetch(0);
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::U)) {
            self.search_modes.match_path = !self.search_modes.match_path;
            self.dispatch_fetch(0);
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::B)) && !modifiers.shift {
            self.search_modes.whole_word = !self.search_modes.whole_word;
            self.dispatch_fetch(0);
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::R)) {
            self.search_modes.regex_mode = !self.search_modes.regex_mode;
            self.dispatch_fetch(0);
        }
        if modifiers.alt && ctx.input(|i| i.key_pressed(Key::P)) {
            self.show_details_pane = !self.show_details_pane;
            self.refresh_preview_if_needed();
        }
        if ctx.input(|i| i.key_pressed(Key::F5)) {
            match self.view {
                AppView::Search => self.dispatch_fetch(self.cached_offset),
                AppView::DiskUsage => self.dispatch_disk_usage(self.disk_usage.current_entry_id),
                AppView::Duplicates => self.dispatch_duplicates(),
            }
        }
        // Let Escape dismiss the open menu before it clears the search.
        if ctx.input(|i| i.key_pressed(Key::Escape))
            && !self.search_menu_open
            && !ctx.is_context_menu_open()
        {
            if self.rename_target.is_some()
                || self.batch_rename.is_some()
                || !self.delete_targets.is_empty()
                || self.show_status_dialog
                || self.show_excludes_dialog
                || self.show_bookmarks_dialog
                || self.show_custom_filters_dialog
                || self.show_options_dialog
                || self.show_help_dialog
                || self.show_export_dialog
                || self.show_efu_dialog
            {
                self.rename_target = None;
                self.batch_rename = None;
                self.delete_targets.clear();
                self.show_status_dialog = false;
                self.show_excludes_dialog = false;
                self.show_bookmarks_dialog = false;
                self.show_custom_filters_dialog = false;
                self.show_options_dialog = false;
                self.show_help_dialog = false;
                self.show_export_dialog = false;
                self.show_efu_dialog = false;
            } else if !self.query.is_empty() || self.has_active_narrowing() {
                self.query.clear();
                self.type_filter = TypeFilter::All;
                self.active_custom_filter = None;
                self.fuzzy_mode = false;
                self.search_modes = IpcSearchModes::default();
                self.select_single_row(Some(0));
                self.dispatch_fetch(0);
            }
            self.focus_search = true;
        }

        let display_cap = self.total_hits.min(MAX_DISPLAY_HITS);
        if self.view != AppView::Search
            || self.rename_target.is_some()
            || self.batch_rename.is_some()
            || !self.delete_targets.is_empty()
            || self.show_excludes_dialog
            || self.show_bookmarks_dialog
            || self.show_custom_filters_dialog
            || self.show_options_dialog
            || self.show_help_dialog
            || self.show_export_dialog
            || self.show_efu_dialog
        {
            return;
        }

        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::Z)) && !self.search_has_focus {
            self.undo_last_rename();
        }

        // Ctrl+A selects all currently cached rows when table is focused (or Ctrl+Shift+A anywhere)
        if modifiers.ctrl
            && ctx.input(|i| i.key_pressed(Key::A))
            && (!self.search_has_focus || modifiers.shift)
            && !self.cached_rows.is_empty()
        {
            self.selected_rows.clear();
            let start = self.cached_offset;
            let end = self.cached_offset + self.cached_rows.len();
            for i in start..end {
                self.selected_rows.insert(i);
            }
            self.selected_idx = Some(start);
            self.selection_anchor = Some(start);
            self.set_toast(self.tr_fmt(
                "toast.selected_loaded",
                "Selected {count} loaded items",
                &[("count", &self.selected_rows.len().to_string())],
            ));
        }

        // Down arrow in search box moves directly into the results table for effortless keyboard navigation
        let down_pressed = ctx.input(|i| i.key_pressed(Key::ArrowDown));
        if self.search_has_focus && down_pressed && display_cap > 0 {
            self.blur_search = true;
            if self.selected_idx.is_none() {
                self.select_single_row(Some(0));
            }
            self.scroll_to_selected = true;
            self.refresh_preview_if_needed();
            return;
        }

        if down_pressed && display_cap > 0 {
            let next = match self.selected_idx {
                Some(i) => (i + 1).min(display_cap - 1),
                None => 0,
            };
            if modifiers.shift {
                self.range_select_to(next);
            } else {
                self.select_single_row(Some(next));
            }
            self.scroll_to_selected = true;
            self.refresh_preview_if_needed();
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && display_cap > 0 {
            let prev = match self.selected_idx {
                Some(i) => i.saturating_sub(1),
                None => 0,
            };
            if modifiers.shift {
                self.range_select_to(prev);
            } else {
                self.select_single_row(Some(prev));
            }
            self.scroll_to_selected = true;
            self.refresh_preview_if_needed();
        }
        if ctx.input(|i| i.key_pressed(Key::PageDown)) && display_cap > 0 {
            let next = match self.selected_idx {
                Some(i) => (i + 20).min(display_cap - 1),
                None => 0,
            };
            self.select_single_row(Some(next));
            self.scroll_to_selected = true;
            self.refresh_preview_if_needed();
        }
        if ctx.input(|i| i.key_pressed(Key::PageUp)) && display_cap > 0 {
            let prev = match self.selected_idx {
                Some(i) => i.saturating_sub(20),
                None => 0,
            };
            self.select_single_row(Some(prev));
            self.scroll_to_selected = true;
            self.refresh_preview_if_needed();
        }
        if !self.search_has_focus && ctx.input(|i| i.key_pressed(Key::Home)) && display_cap > 0 {
            self.select_single_row(Some(0));
            self.scroll_to_selected = true;
            self.refresh_preview_if_needed();
        }
        if !self.search_has_focus && ctx.input(|i| i.key_pressed(Key::End)) && display_cap > 0 {
            self.select_single_row(Some(display_cap - 1));
            self.scroll_to_selected = true;
            self.refresh_preview_if_needed();
        }
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            if let Some(full) = self.selected_full_path() {
                if modifiers.ctrl {
                    shell::reveal_in_explorer(&full);
                } else {
                    shell::open_item(&full);
                }
            }
        }
        if ctx.input(|i| i.key_pressed(Key::F2)) {
            self.open_rename_for_selection();
        }
        if !self.search_has_focus && ctx.input(|i| i.key_pressed(Key::Delete)) {
            let items = self.selected_items_with_names();
            if !items.is_empty() {
                self.delete_targets = items;
            }
        }
        if modifiers.ctrl && ctx.input(|i| i.key_pressed(Key::C)) {
            let items = self.selected_items_with_names();
            if modifiers.shift {
                if !items.is_empty() {
                    let paths: Vec<String> = items.into_iter().map(|(p, _)| p).collect();
                    let count = paths.len();
                    ctx.copy_text(paths.join("\n"));
                    self.set_toast(if count > 1 {
                        format!("Copied {count} full paths")
                    } else {
                        self.tr("toast.copied_path", "Copied full path").to_owned()
                    });
                }
            } else if !self.search_has_focus && !items.is_empty() {
                let paths: Vec<String> = items.into_iter().map(|(p, _)| p).collect();
                let count = paths.len();
                if shell::copy_files_hdrop(&paths) {
                    self.set_toast(if count > 1 {
                        self.tr_fmt(
                            "toast.copied_files",
                            "Copied {count} files to clipboard",
                            &[("count", &count.to_string())],
                        )
                    } else {
                        self.tr("toast.copied_file", "Copied file to clipboard").to_owned()
                    });
                }
            }
        }
    }

    fn render_nav_pills(&mut self, ui: &mut egui::Ui) {
        let p = self.pal;
        egui::Frame::NONE
            .fill(p.bg_pill_track)
            .corner_radius(CornerRadius::same(7))
            .inner_margin(egui::Margin::same(3))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (mode, label) in [
                    (AppView::Search, self.tr("nav.search", "Search").to_string()),
                    (AppView::DiskUsage, self.tr("nav.disk_usage", "Disk Usage").to_string()),
                    (AppView::Duplicates, self.tr("nav.duplicates", "Duplicates").to_string()),
                ] {
                    let active = self.view == mode;
                    let btn = egui::Button::new(
                        egui::RichText::new(&label)
                            .size(12.5)
                            .color(if active { p.text_primary } else { p.text_secondary }),
                    )
                    .fill(if active { p.bg_surface } else { Color32::TRANSPARENT })
                    .stroke(if active {
                        Stroke::new(1.0, p.border_subtle)
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(CornerRadius::same(5));

                    if ui.add(btn).clicked() {
                        self.view = mode;
                        match mode {
                            AppView::Search => self.dispatch_fetch(self.cached_offset),
                            AppView::DiskUsage => {
                                if self.disk_usage.items.is_empty() {
                                    self.dispatch_disk_usage(None);
                                }
                            }
                            AppView::Duplicates => {
                                if self.duplicates.groups.is_empty() {
                                    self.dispatch_duplicates();
                                }
                            }
                        }
                    }
                }
            });
    }

    fn render_search_input(&mut self, ui: &mut egui::Ui, box_w: f32) {
        let p = self.pal;
        let border_col = if self.search_has_focus {
            p.accent_blue
        } else {
            p.border_input
        };
        let frame_w = box_w.max(120.0);
        egui::Frame::NONE
            .fill(p.bg_surface)
            .corner_radius(CornerRadius::same(7))
            .stroke(Stroke::new(
                if self.search_has_focus { 1.5 } else { 1.0 },
                border_col,
            ))
            .inner_margin(egui::Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.set_width((frame_w - 24.0).max(100.0));
                ui.horizontal(|ui| {
                    paint_search_icon(
                        ui,
                        if self.search_has_focus {
                            p.accent_blue
                        } else {
                            p.text_muted
                        },
                    );
                    let clear = self.tr("header.clear", "Clear").to_owned();
                    let reserve = if self.query.is_empty() {
                        0.0
                    } else {
                        let font = egui::FontId::proportional(11.5);
                        ui.fonts(|fonts| fonts.layout_no_wrap(clear.clone(), font, p.text_muted).size().x)
                            + ui.spacing().item_spacing.x
                    };
                    let edit_w = (ui.available_width() - reserve).max(60.0);
                    let search_hint = self
                        .tr(
                            "header.search_hint",
                            "Search files (ext:rs, size:>10mb, content:\"TODO\", fuzzy:...)",
                        )
                        .to_string();
                    let edit = egui::TextEdit::singleline(&mut self.query)
                        .frame(false)
                        .desired_width(edit_w)
                        .hint_text(egui::RichText::new(search_hint).color(p.text_muted))
                        .font(egui::FontId::proportional(14.0))
                        .text_color(p.text_primary);
                    let resp = ui.add(edit);
                    self.search_widget_id = Some(resp.id);
                    self.search_has_focus = resp.has_focus();
                    if self.blur_search {
                        resp.surrender_focus();
                        self.blur_search = false;
                    } else if self.focus_search {
                        resp.request_focus();
                        self.focus_search = false;
                    }
                    if resp.changed() && self.view == AppView::Search {
                        self.select_single_row(Some(0));
                        self.dispatch_fetch(0);
                    }

                    if !self.query.is_empty() {
                        let clr = ui.add(
                            egui::Button::new(
                                egui::RichText::new(clear)
                                    .size(11.5)
                                    .color(p.text_muted),
                            )
                            .frame(false),
                        );
                        if clr.clicked() {
                            self.query.clear();
                            self.select_single_row(Some(0));
                            if self.view == AppView::Search {
                                self.dispatch_fetch(0);
                            }
                            self.focus_search = true;
                        }
                    }
                });
            });
    }

    fn render_header_system_buttons(&mut self, ui: &mut egui::Ui) {
        let p = self.pal;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let status_btn = egui::Button::new(
                egui::RichText::new(self.tr("header.index", "Index")).size(12.0).color(p.text_secondary),
            )
            .corner_radius(CornerRadius::same(6));
            if ui.add(status_btn).clicked() {
                self.query_daemon_status();
                self.show_status_dialog = true;
            }

            let help_btn = toggle_pill(self.tr("header.help", "Help"), self.show_help_dialog, p);
            if ui
                .add(help_btn)
                .on_hover_text(self.tr("header.help_tooltip", "Keyboard shortcuts & query syntax (F1)"))
                .clicked()
            {
                self.show_help_dialog = !self.show_help_dialog;
            }

            let opts_btn = toggle_pill(self.tr("header.options", "Options"), self.show_options_dialog, p);
            if ui
                .add(opts_btn)
                .on_hover_text(self.tr("header.options_tooltip", "Theme, Hotkey, HTTP/ETP Servers, Columns & Includes (Ctrl+P)"))
                .clicked()
            {
                self.show_options_dialog = !self.show_options_dialog;
                if self.show_options_dialog {
                    self.explorer_menu_enabled = shell::is_explorer_menu_enabled();
                    self.available_locales = LocaleCatalog::discover_available();
                    self.dispatch_get_includes();
                    self.dispatch_get_content_roots();
                    self.dispatch_get_http_config();
                    self.dispatch_get_etp_config();
                }
            }
        });
    }

    fn render_top_header(&mut self, ctx: &egui::Context) {
        let p = self.pal;
        egui::TopBottomPanel::top("modern_header")
            .frame(
                egui::Frame::NONE
                    .fill(p.bg_chrome)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .stroke(Stroke::new(1.0, p.border_subtle)),
            )
            .show(ctx, |ui| {
                if self.view == AppView::Search {
                    self.render_search_toolbar(ui, ctx);
                    return;
                }

                // Row 1: Responsive top bar (Nav | Search Input | Options Help Index)
                let avail_w = ui.available_width();
                if avail_w >= 760.0 {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        self.render_nav_pills(ui);
                        let right_reserve = 190.0;
                        let search_w = (ui.available_width() - right_reserve - 8.0).max(160.0);
                        self.render_search_input(ui, search_w);
                        self.render_header_system_buttons(ui);
                    });
                } else {
                    ui.horizontal(|ui| {
                        self.render_nav_pills(ui);
                        self.render_header_system_buttons(ui);
                    });
                    ui.add_space(6.0);
                    let full_w = ui.available_width();
                    self.render_search_input(ui, full_w);
                }

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    let excl_label = if self.config.excludes_enabled {
                        self.tr_fmt(
                            "mode.excludes_n",
                            "Excludes ({count})",
                            &[("count", &self.config.excludes.len().to_string())],
                        )
                    } else {
                        self.tr("mode.excludes_off", "Excludes (Off)").into()
                    };
                    if ui
                        .add(toggle_pill(&excl_label, self.config.excludes_enabled, p))
                        .clicked()
                    {
                        self.show_excludes_dialog = !self.show_excludes_dialog;
                    }

                    if ui
                        .add(toggle_pill(
                            self.tr("mode.bookmarks", "Bookmarks"),
                            self.show_bookmarks_dialog,
                            p,
                        ))
                        .on_hover_text(self.tr(
                            "mode.bookmarks_tooltip",
                            "Saved search bookmarks",
                        ))
                        .clicked()
                    {
                        self.show_bookmarks_dialog = !self.show_bookmarks_dialog;
                    }

                    if ui
                        .add(toggle_pill(
                            self.tr("mode.pin", "Pin"),
                            self.config.always_on_top,
                            p,
                        ))
                        .on_hover_text(self.tr("mode.pin_tooltip", "Keep window always on top"))
                        .clicked()
                    {
                        let next = !self.config.always_on_top;
                        self.set_always_on_top(ctx, next);
                    }

                    let next_theme = match self.config.theme {
                        ThemeKind::Light => ThemeKind::Dark,
                        ThemeKind::Dark => ThemeKind::Classic,
                        ThemeKind::Classic => ThemeKind::Light,
                    };
                    let theme_lbl = self.tr_fmt(
                        "mode.theme",
                        "Theme: {name}",
                        &[("name", self.config.theme.label())],
                    );
                    let theme_btn = egui::Button::new(
                        egui::RichText::new(theme_lbl)
                            .size(11.5)
                            .color(p.text_secondary),
                    )
                    .corner_radius(CornerRadius::same(6));
                    if ui.add(theme_btn).clicked() {
                        self.set_theme(ctx, next_theme);
                    }
                });
            });
    }

    fn render_search_toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.pal;
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.spacing_mut().button_padding = Vec2::new(8.0, 3.0);
        ui.horizontal(|ui| {
            self.render_nav_pills(ui);
            if self.tabs.len() == 1
                && ui
                    .add(
                        egui::Button::new(self.tr("tab.add", "+ Tab"))
                            .stroke(Stroke::NONE)
                            .fill(Color32::TRANSPARENT),
                    )
                    .on_hover_text(self.tr("tab.add_tooltip", "Open a new search tab (Ctrl+T)"))
                    .clicked()
            {
                self.new_tab();
            }
            self.render_header_system_buttons(ui);
        });
        self.render_search_tabs(ui);
        self.render_search_input(ui, ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
            for filter in TypeFilter::QUICK {
                let active = self.type_filter == filter && self.active_custom_filter.is_none();
                let text = self.tr(filter.label_key(), filter.label());
                let color = if active { p.accent_blue } else { p.text_secondary };
                let tab =
                    ui.add(egui::Button::new(egui::RichText::new(text).color(color)).stroke(Stroke::NONE));
                if active {
                    let rect = tab.rect.shrink2(Vec2::new(6.0, 0.0));
                    ui.painter()
                        .hline(rect.x_range(), rect.bottom(), Stroke::new(2.0_f32, color));
                }
                if tab.clicked() {
                    self.select_filter(filter, None);
                }
            }

            if ui.available_width() < 248.0 {
                ui.end_row();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let tools = self.tr("header.tools", "Tools").to_owned();
                toolbar_menu(ui, &tools, false, p, |ui| self.search_tools_menu(ui, ctx));
                if ui
                    .add(
                        egui::Button::new(self.tr("mode.details", "Details"))
                            .selected(self.show_details_pane)
                            .stroke(Stroke::NONE),
                    )
                    .on_hover_text(self.tr("mode.details_tooltip", "Toggle Preview pane (Alt+P)"))
                    .clicked()
                {
                    self.show_details_pane = !self.show_details_pane;
                    self.refresh_preview_if_needed();
                }
                let extra_type =
                    self.active_custom_filter.is_some() || !TypeFilter::QUICK.contains(&self.type_filter);
                let modes = self.search_modes;
                let count = [
                    extra_type,
                    self.fuzzy_mode,
                    modes.match_case,
                    modes.match_path,
                    modes.whole_word,
                    modes.regex_mode,
                ]
                .into_iter()
                .filter(|v| *v)
                .count();
                let mut title = self.tr("header.filter", "Filter").to_owned();
                if count > 0 {
                    title.push_str(&format!(" ({count})"));
                }
                toolbar_menu(ui, &title, count > 0, p, |ui| self.search_filter_menu(ui));
                // In egui 0.31 the menu response only carries a value on close.
                self.search_menu_open = egui::menu::BarState::load(ctx, ui.id()).is_some();
            });
        });
    }

    fn select_filter(&mut self, filter: TypeFilter, custom: Option<usize>) {
        self.type_filter = filter;
        self.active_custom_filter = custom;
        self.select_single_row(Some(0));
        self.dispatch_fetch(0);
    }

    fn search_filter_menu(&mut self, ui: &mut egui::Ui) {
        let p = self.pal;
        ui.set_width(254.0);
        ui.spacing_mut().button_padding = Vec2::new(6.0, 3.0);
        ui.label(
            egui::RichText::new(self.tr("header.more_types", "More file types"))
                .small()
                .color(p.text_muted),
        );
        ui.horizontal_wrapped(|ui| {
            for filter in TypeFilter::ALL {
                if TypeFilter::QUICK.contains(&filter) {
                    continue;
                }
                let active = self.type_filter == filter && self.active_custom_filter.is_none();
                if ui
                    .selectable_label(active, self.tr(filter.label_key(), filter.label()))
                    .clicked()
                {
                    self.select_filter(if active { TypeFilter::All } else { filter }, None);
                    ui.close_menu();
                }
            }
        });
        egui::ScrollArea::vertical().max_height(86.0).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for i in 0..self.config.custom_filters.len() {
                    let cf = &self.config.custom_filters[i];
                    let active = self.active_custom_filter == Some(i);
                    if ui
                        .selectable_label(active, &cf.name)
                        .on_hover_text(&cf.query)
                        .clicked()
                    {
                        self.select_filter(TypeFilter::All, (!active).then_some(i));
                        ui.close_menu();
                    }
                }
                if ui
                    .button(self.tr("filter.custom_add", "+ Custom"))
                    .on_hover_text(self.tr("filter.custom_add_tooltip", "Add or edit custom filters"))
                    .clicked()
                {
                    self.show_custom_filters_dialog = true;
                    ui.close_menu();
                }
            });
        });
        ui.separator();
        let old = (self.search_modes, self.fuzzy_mode);
        let locale = &self.locale;
        egui::Grid::new("search_modes")
            .num_columns(2)
            .spacing([18.0, 5.0])
            .show(ui, |ui| {
                ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border_input);
                ui.checkbox(&mut self.search_modes.match_case, locale.tr("mode.case", "Case"))
                    .on_hover_text(locale.tr("mode.case_tooltip", "Match Case (Ctrl+I)"));
                ui.checkbox(&mut self.search_modes.match_path, locale.tr("mode.path", "Path"))
                    .on_hover_text(locale.tr("mode.path_tooltip", "Match full path (Ctrl+U)"));
                ui.end_row();
                ui.checkbox(&mut self.search_modes.whole_word, locale.tr("mode.word", "Word"))
                    .on_hover_text(locale.tr("mode.word_tooltip", "Match Whole Word (Ctrl+B)"));
                ui.checkbox(
                    &mut self.search_modes.regex_mode,
                    locale.tr("mode.regex", "Regex"),
                )
                .on_hover_text(locale.tr("mode.regex_tooltip", "Regular expression (Ctrl+R)"));
                ui.end_row();
                ui.checkbox(&mut self.fuzzy_mode, locale.tr("mode.fuzzy", "Fuzzy"));
            });
        if old != (self.search_modes, self.fuzzy_mode) {
            self.select_single_row(Some(0));
            self.dispatch_fetch(0);
        }
        ui.separator();
        let excludes = if self.config.excludes_enabled {
            self.tr_fmt(
                "mode.excludes",
                "Excludes ({count})",
                &[("count", &self.config.excludes.len().to_string())],
            )
        } else {
            self.tr("mode.excludes_off", "Excludes (Off)").into()
        };
        if ui.button(excludes).clicked() {
            self.show_excludes_dialog = true;
            ui.close_menu();
        }
        if ui
            .add_enabled(
                self.has_active_narrowing(),
                egui::Button::new(self.tr("banner.reset_filters", "Reset Active Filters")),
            )
            .clicked()
        {
            self.reset_active_filters();
            ui.close_menu();
        }
    }

    fn search_tools_menu(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.set_min_width(200.0);
        ui.spacing_mut().button_padding = Vec2::new(6.0, 3.0);
        if ui
            .add(egui::Button::new(self.tr("mode.bookmarks", "Bookmarks")).shortcut_text("Ctrl+Shift+B"))
            .on_hover_text(self.tr("mode.bookmarks_tooltip", "Saved search bookmarks"))
            .clicked()
        {
            self.show_bookmarks_dialog = true;
            ui.close_menu();
        }
        if ui
            .add(egui::Button::new(self.tr("mode.export", "Export")).shortcut_text("Ctrl+S"))
            .on_hover_text(self.tr("mode.export_tooltip", "Export results"))
            .clicked()
        {
            self.show_export_dialog = true;
            ui.close_menu();
        }
        if self.active_efu_path.is_some() {
            if ui
                .button(self.tr("dialog.efu.close", "Close Active File List"))
                .clicked()
            {
                self.dispatch_close_efu();
                ui.close_menu();
            }
        } else if ui
            .add(
                egui::Button::new(self.tr("dialog.efu.title", "Open File List (.efu)"))
                    .shortcut_text("Ctrl+O"),
            )
            .clicked()
        {
            self.show_efu_dialog = true;
            ui.close_menu();
        }
        ui.separator();
        if ui
            .selectable_label(
                self.config.always_on_top,
                self.tr("mode.pin_tooltip", "Keep window always on top"),
            )
            .clicked()
        {
            self.set_always_on_top(ctx, !self.config.always_on_top);
            ui.close_menu();
        }
        let theme = self.tr_fmt(
            "mode.theme",
            "Theme: {name}",
            &[("name", self.config.theme.label())],
        );
        if ui.button(theme).clicked() {
            let next = match self.config.theme {
                ThemeKind::Light => ThemeKind::Dark,
                ThemeKind::Dark => ThemeKind::Classic,
                ThemeKind::Classic => ThemeKind::Light,
            };
            self.set_theme(ctx, next);
            ui.close_menu();
        }
    }

    fn render_search_tabs(&mut self, ui: &mut egui::Ui) {
        let p = self.pal;
        if self.tabs.len() > 1 {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                let mut switch_idx = None;
                let mut close_idx = None;
                let mut open_new = false;
                for i in 0..self.tabs.len() {
                    let is_cur = i == self.active_tab;
                    let raw_q = if is_cur { &self.query } else { &self.tabs[i].query }.trim();
                    let lbl = if raw_q.is_empty() {
                        self.tr_fmt("tab.default_name", "Tab {num}", &[("num", &(i + 1).to_string())])
                    } else {
                        let short: String = raw_q.chars().take(18).collect();
                        if raw_q.chars().count() > 18 {
                            format!("{short}...")
                        } else {
                            short
                        }
                    };
                    egui::Frame::NONE
                        .fill(if is_cur { p.bg_pill_active } else { p.bg_surface })
                        .stroke(Stroke::new(
                            1.0,
                            if is_cur { p.accent_blue } else { p.border_subtle },
                        ))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(7, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let t_btn = egui::Button::new(
                                    egui::RichText::new(&lbl).size(11.5).color(if is_cur {
                                        p.accent_blue
                                    } else {
                                        p.text_secondary
                                    }),
                                )
                                .frame(false);
                                if ui.add(t_btn).clicked() {
                                    switch_idx = Some(i);
                                }
                                let x_btn = egui::Button::new(
                                    egui::RichText::new("×").size(13.0).color(p.text_muted),
                                )
                                .frame(false);
                                if ui
                                    .add(x_btn)
                                    .on_hover_text(self.tr("tab.close_tooltip", "Close tab (Ctrl+W)"))
                                    .clicked()
                                {
                                    close_idx = Some(i);
                                }
                            });
                        });
                }
                if ui
                    .small_button("+")
                    .on_hover_text(self.tr("tab.new_tooltip", "New tab (Ctrl+T)"))
                    .clicked()
                {
                    open_new = true;
                }
                if let Some(ci) = close_idx {
                    self.close_tab(ci);
                } else if let Some(si) = switch_idx {
                    self.switch_to_tab(si);
                } else if open_new {
                    self.new_tab();
                }
            });
        }
    }

    fn render_status_bar(&mut self, ctx: &egui::Context) {
        if let Some((_, when)) = &self.toast {
            if when.elapsed() > Duration::from_secs(3) {
                self.toast = None;
            }
        }
        let p = self.pal;

        let loc = Arc::clone(&self.locale);
        egui::TopBottomPanel::bottom("status_bar")
            .frame(
                egui::Frame::NONE
                    .fill(p.bg_chrome)
                    .inner_margin(egui::Margin::symmetric(12, 5))
                    .stroke(Stroke::new(1.0, p.border_subtle)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let dot_color = if self.status_error.is_some() {
                        p.status_err
                    } else if self.indexing {
                        p.status_warn
                    } else {
                        p.status_ok
                    };
                    paint_status_dot(ui, dot_color);

                    let left_text = if let Some((msg, _)) = &self.toast {
                        msg.clone()
                    } else if self.status_error.is_some() {
                        loc.tr(
                            "status.disconnected",
                            "Background indexing service not connected",
                        )
                        .to_string()
                    } else {
                        match self.view {
                            AppView::Search => {
                                let ms_s = format!("{:.2}", self.elapsed_us as f64 / 1000.0);
                                let mode = if self.is_standalone_walk {
                                    loc.tr("status.mode_local", "Local")
                                } else if self.indexing {
                                    loc.tr("status.mode_indexing", "Indexing")
                                } else {
                                    loc.tr("status.mode_usn", "Live USN")
                                };
                                let cap_note = if self.total_hits > MAX_DISPLAY_HITS {
                                    format!(" (top {})", format_thousands(MAX_DISPLAY_HITS))
                                } else {
                                    String::new()
                                };
                                let sel_note = if self.selected_rows.len() > 1 {
                                    format!("   |   {} selected", self.selected_rows.len())
                                } else {
                                    String::new()
                                };
                                loc.tr_fmt(
                                    "status.summary",
                                    "{total} objects   |   {hits} matches{cap}{sel}   |   {ms} ms   |   {mode}",
                                    &[
                                        ("total", &format_thousands(self.total_indexed)),
                                        ("hits", &format_thousands(self.total_hits)),
                                        ("cap", &cap_note),
                                        ("sel", &sel_note),
                                        ("ms", &ms_s),
                                        ("mode", mode),
                                    ],
                                )
                            }
                            AppView::DiskUsage => loc.tr_fmt(
                                "status.du_summary",
                                "{path}   |   {total} total   |   {ms} ms",
                                &[
                                    ("path", &self.disk_usage.current_path),
                                    ("total", &format_size(self.disk_usage.total_size, false)),
                                    ("ms", &format!("{:.2}", self.disk_usage.elapsed_us as f64 / 1000.0)),
                                ],
                            ),
                            AppView::Duplicates => loc.tr_fmt(
                                "status.dupes_summary",
                                "{groups} duplicate groups   |   {reclaim} reclaimable   |   {ms} ms",
                                &[
                                    ("groups", &self.duplicates.total_groups.to_string()),
                                    ("reclaim", &format_size(self.duplicates.total_wasted_bytes, false)),
                                    ("ms", &format!("{:.2}", self.duplicates.elapsed_us as f64 / 1000.0)),
                                ],
                            ),
                        }
                    };
                    ui.label(egui::RichText::new(left_text).size(11.5).color(p.text_secondary));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let hk_status = if self.tray_host.is_hotkey_registered() {
                            self.config.hotkey.label().to_string()
                        } else {
                            format!("{} (hotkey conflict!)", self.config.hotkey.label())
                        };
                        ui.label(
                            egui::RichText::new(format!(
                                "{}{hk_status}  |  F1 Help  |  Ctrl+O EFU  |  Ctrl+P Options  |  Ctrl+S Export",
                                if self.active_efu_path.is_some() { "[EFU]  |  " } else { "" }
                            ))
                            .size(11.0)
                            .color(if self.tray_host.is_hotkey_registered() {
                                p.text_muted
                            } else {
                                p.status_warn
                            }),
                        );
                    });
                });
            });
    }

    fn render_details_pane(&mut self, ctx: &egui::Context) {
        if !self.show_details_pane || self.view != AppView::Search || self.status_error.is_some() {
            return;
        }
        let p = self.pal;
        let loc = Arc::clone(&self.locale);
        let default_w = (ctx.screen_rect().width() * 0.25).clamp(220.0, 290.0);
        egui::SidePanel::right("details_pane")
            .resizable(true)
            .default_width(default_w)
            .min_width(210.0)
            .max_width(480.0)
            .frame(
                egui::Frame::NONE
                    .fill(p.bg_panel)
                    .inner_margin(egui::Margin::same(12))
                    .stroke(Stroke::new(1.0, p.border_subtle)),
            )
            .show(ctx, |ui| {
                let Some(row) = self.selected_row().cloned() else {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            egui::RichText::new(loc.tr("details.empty", "Select an item to inspect"))
                                .size(12.5)
                                .color(p.text_muted),
                        );
                    });
                    return;
                };

                let full_path = join_parent_name(&row.parent_path, &row.name);

                ui.horizontal(|ui| {
                    paint_typed_entry_icon(ui, &row.name, row.is_dir);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&row.name)
                                .size(14.5)
                                .strong()
                                .color(p.text_primary),
                        )
                        .wrap(),
                    );
                });

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                    if ui.button(loc.tr("details.open", "Open")).clicked() {
                        shell::open_item(&full_path);
                    }
                    if ui
                        .button(loc.tr("details.reveal", "Show in File Explorer"))
                        .clicked()
                    {
                        shell::reveal_in_explorer(&full_path);
                    }
                    if ui.button(loc.tr("details.copy_file", "Copy File")).clicked() {
                        if shell::copy_file_hdrop(&full_path) {
                            self.set_toast(loc.tr("toast.copied_file", "Copied file to clipboard").to_owned());
                        }
                    }
                    if ui.button(loc.tr("details.rename", "Rename")).clicked() {
                        self.rename_target = Some((full_path.clone(), row.name.clone()));
                        self.rename_needs_focus = true;
                    }
                    if ui.button(loc.tr("details.delete", "Delete")).clicked() {
                        self.delete_targets = vec![(full_path.clone(), row.name.clone())];
                    }
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);

                egui::Grid::new("detail_props")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(loc.tr("details.type", "Type")).size(12.0).color(p.text_muted));
                        ui.label(
                            egui::RichText::new(if row.is_dir {
                                loc.tr("details.type_folder", "Folder")
                            } else {
                                loc.tr("details.type_file", "File")
                            })
                                .size(12.0)
                                .color(p.text_primary),
                        );
                        ui.end_row();

                        if !row.is_dir {
                            ui.label(egui::RichText::new(loc.tr("details.size", "Size")).size(12.0).color(p.text_muted));
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!(
                                        "{} ({} B / {})",
                                        format_size_with_unit(row.size, false, self.config.size_unit),
                                        format_thousands(row.size as usize),
                                        format_size_with_unit(row.size, false, SizeDisplayUnit::AutoBits),
                                    ))
                                    .size(12.0)
                                    .color(p.text_primary),
                                )
                                .wrap(),
                            );
                            ui.end_row();
                        }

                        ui.label(egui::RichText::new(loc.tr("details.modified", "Modified")).size(12.0).color(p.text_muted));
                        ui.label(
                            egui::RichText::new(format_unix_secs(row.modified_unix))
                                .size(12.0)
                                .color(p.text_primary),
                        );
                        ui.end_row();

                        ui.label(egui::RichText::new(loc.tr("details.folder", "Folder")).size(12.0).color(p.text_muted));
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&row.parent_path)
                                    .size(11.5)
                                    .color(p.text_secondary),
                            )
                            .wrap(),
                        );
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(egui::RichText::new(loc.tr("details.preview", "Preview")).size(12.0).strong().color(p.text_secondary));
                ui.add_space(4.0);

                if let Some(prev) = &self.preview_cache {
                    if prev.loading {
                        ui.label(
                            egui::RichText::new(loc.tr("details.loading_preview", "Loading preview..."))
                                .size(12.0)
                                .color(p.text_muted),
                        );
                    } else if prev.is_dir {
                        let count_str = match prev.child_count {
                            Some(n) => loc.tr_fmt(
                                "details.folder_items",
                                "{count} direct items in folder",
                                &[("count", &n.to_string())],
                            ),
                            None => loc
                                .tr("details.folder_inaccessible", "Folder contents inaccessible")
                                .to_string(),
                        };
                        ui.label(egui::RichText::new(count_str).size(12.0).color(p.text_muted));
                    } else if let Some(text) = &prev.text_snippet {
                        egui::Frame::NONE
                            .fill(p.bg_surface)
                            .corner_radius(CornerRadius::same(6))
                            .stroke(Stroke::new(1.0, p.border_subtle))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                egui::ScrollArea::both()
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(text)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(p.text_primary),
                                            )
                                            .extend(),
                                        );
                                    });
                            });
                    } else if let Some(note) = &prev.note {
                        let loc_note = match note.as_str() {
                            "File unreadable or inaccessible." => {
                                loc.tr("preview.unreadable", note)
                            }
                            "Failed to read file contents." => loc.tr("preview.read_failed", note),
                            "Binary file (text preview unavailable)." => {
                                loc.tr("preview.binary", note)
                            }
                            other => other,
                        };
                        ui.label(egui::RichText::new(loc_note).size(12.0).color(p.text_muted));
                    }
                }
            });
    }

    fn render_offline_card(&mut self, ui: &mut egui::Ui, err: &str) {
        let p = self.pal;
        let loc = Arc::clone(&self.locale);
        ui.add_space(48.0);
        ui.vertical_centered(|ui| {
            egui::Frame::NONE
                .fill(p.bg_panel)
                .corner_radius(CornerRadius::same(10))
                .stroke(Stroke::new(1.0, p.border_subtle))
                .inner_margin(egui::Margin::same(24))
                .show(ui, |ui| {
                    ui.set_max_width(480.0);
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "service.title",
                            "Complete Desktop Indexing Requires the Background Service",
                        ))
                        .size(15.0)
                        .strong()
                        .color(p.text_primary),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(
                            "Anything indexes all local drives via NTFS MFT & USN Journal in a privileged background service so this desktop app launches instantaneously without UAC prompts.",
                        )
                        .size(12.5)
                        .color(p.text_secondary),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        let primary = egui::Button::new(
                            egui::RichText::new(loc.tr(
                                "service.install_btn",
                                "Install & Start Service (Admin)",
                            ))
                            .size(12.5)
                            .color(Color32::WHITE),
                        )
                        .fill(p.accent_blue)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6));
                        if ui.add(primary).clicked() {
                            match shell::launch_elevated_service("--install") {
                                Ok(()) => self.set_toast(
                                    loc.tr(
                                        "service.install_toast",
                                        "Installing service; connecting automatically...",
                                    )
                                    .to_owned(),
                                ),
                                Err(e) => self.set_toast(e),
                            }
                        }

                        if ui
                            .button(loc.tr(
                                "service.console_btn",
                                "Run Console Indexer (Admin)",
                            ))
                            .clicked()
                        {
                            match shell::launch_elevated_service("--console") {
                                Ok(()) => self.set_toast(
                                    loc.tr(
                                        "service.console_toast",
                                        "Started console indexer; connecting...",
                                    )
                                    .to_owned(),
                                ),
                                Err(e) => self.set_toast(e),
                            }
                        }

                        if ui.button(loc.tr("service.retry_btn", "Retry")).clicked() {
                            self.dispatch_fetch(0);
                        }
                    });
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(err).size(11.0).color(p.text_muted));
                });
        });
    }

    fn render_search_table(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = self.status_error.clone() {
            self.render_offline_card(ui, &err);
            return;
        }

        let p = self.pal;
        let loc = Arc::clone(&self.locale);
        if self.total_hits == 0 && self.in_flight_window.is_none() && !self.indexing {
            ui.add_space(48.0);
            ui.vertical_centered(|ui| {
                egui::Frame::NONE
                    .fill(p.bg_panel)
                    .corner_radius(CornerRadius::same(10))
                    .stroke(Stroke::new(1.0, p.border_subtle))
                    .inner_margin(egui::Margin::same(22))
                    .show(ui, |ui| {
                        ui.set_max_width(480.0);
                        ui.label(
                            egui::RichText::new(if self.query.trim().is_empty() {
                                "No matching items in the current view".to_string()
                            } else {
                                format!("No matches for \"{}\"", self.query.trim())
                            })
                            .size(14.5)
                            .strong()
                            .color(p.text_primary),
                        );
                        let mut hints = Vec::new();
                        if let Some(f) = self.active_filter_label() {
                            hints.push(f);
                        }
                        if self.fuzzy_mode {
                            hints.push(loc.tr("banner.fuzzy_mode", "Fuzzy mode").into());
                        }
                        if self.search_modes.match_case {
                            hints.push("Match Case".into());
                        }
                        if self.search_modes.match_path {
                            hints.push("Match Path".into());
                        }
                        if self.search_modes.whole_word {
                            hints.push("Whole Word".into());
                        }
                        if self.search_modes.regex_mode {
                            hints.push(loc.tr("mode.regex", "Regex").into());
                        }
                        if self.config.excludes_enabled && !self.config.excludes.is_empty() {
                            hints.push(loc.tr_fmt(
                                "mode.excludes_n",
                                "Excludes ({count})",
                                &[("count", &self.config.excludes.len().to_string())],
                            ));
                        }
                        if !hints.is_empty() {
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(loc.tr_fmt(
                                    "banner.active_narrowing",
                                    "Active narrowing: {items}",
                                    &[("items", &hints.join("  |  "))],
                                ))
                                .size(12.0)
                                .color(p.text_secondary),
                            );
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                if self.has_active_narrowing()
                                    && ui
                                        .button(loc.tr(
                                            "banner.reset_filters",
                                            "Reset Active Filters",
                                        ))
                                        .clicked()
                                {
                                    self.reset_active_filters();
                                }
                                if self.config.excludes_enabled
                                    && ui
                                        .button(loc.tr(
                                            "banner.disable_excludes",
                                            "Disable Excludes",
                                        ))
                                        .clicked()
                                {
                                    self.config.excludes_enabled = false;
                                    self.config.save();
                                    self.dispatch_fetch(0);
                                }
                            });
                        }
                    });
            });
            return;
        }
        // A narrow pane should still expose every column enabled from the header menu.
        egui::ScrollArea::horizontal()
            .auto_shrink([false, false])
            .drag_to_scroll(false)
            .show(ui, |ui| self.render_result_rows(ui));
    }

    fn render_result_rows(&mut self, ui: &mut egui::Ui) {
        let p = self.pal;
        // Selectable labels would capture clicks and drags before the row receives them.
        ui.style_mut().interaction.selectable_labels = false;
        ui.visuals_mut().widgets.noninteractive.bg_stroke = Stroke::NONE;
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let show_ext = self.config.show_ext_col;
        let show_attr = self.config.show_attr_col;
        let show_pathlen = self.config.show_pathlen_col;
        let show_size = self.config.show_size_col;
        let show_mod = self.config.show_mod_col;
        let avail_w = ui.available_width() - ui.spacing().scroll.allocated_width();
        let width_id = ui.id().with("result_viewport_width");
        let resized = ui.data_mut(|data| {
            let old = data.get_temp::<f32>(width_id);
            data.insert_temp(width_id, avail_w);
            old != Some(avail_w)
        });
        let ext_w = if show_ext { 64.0 } else { 0.0 };
        let attr_w = if show_attr { 54.0 } else { 0.0 };
        let pathlen_w = if show_pathlen { 68.0 } else { 0.0 };
        let size_w = if show_size { 92.0 } else { 0.0 };
        let mod_w = if show_mod { 138.0 } else { 0.0 };
        let rem = (avail_w - ext_w - attr_w - pathlen_w - size_w - mod_w - 1.0).max(240.0);
        let name_w = (rem * 0.42).max(120.0);
        let path_w = (rem - name_w).max(120.0);

        let table_ctx = ui.ctx().clone();
        let scroll_target = if self.scroll_to_selected {
            self.scroll_to_selected = false;
            self.selected_idx
        } else {
            None
        };

        let mut table = TableBuilder::new(ui)
            .striped(false)
            .resizable(true)
            .sense(egui::Sense::click_and_drag())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(name_w).at_least(120.0).clip(true));
        if show_ext {
            table = table.column(Column::initial(ext_w).at_least(48.0).clip(true));
        }
        table = table.column(Column::initial(path_w).at_least(120.0).clip(true));
        if show_attr {
            table = table.column(Column::initial(attr_w).at_least(44.0).clip(true));
        }
        if show_pathlen {
            table = table.column(Column::initial(pathlen_w).at_least(54.0).clip(true));
        }
        if show_size {
            table = table.column(Column::initial(size_w).at_least(75.0).clip(true));
        }
        if show_mod {
            table = table.column(Column::initial(mod_w).at_least(115.0).clip(true));
        }

        // Keep manual column widths during searches and refit on viewport changes.
        if resized {
            table.reset();
        }
        if let Some(target_row) = scroll_target {
            table = table.scroll_to_row(target_row, None);
        }

        let display_rows = self.total_hits.min(MAX_DISPLAY_HITS);
        let prev_hovered = self.hovered_row;
        self.hovered_row = None;

        let loc = Arc::clone(&self.locale);
        table
            .header(28.0, |mut header| {
                let mut cols: Vec<(&str, &str, Option<IpcSortField>, bool)> = vec![(
                    "Name",
                    loc.tr("table.col.name", "Name"),
                    Some(IpcSortField::Name),
                    false,
                )];
                if show_ext {
                    cols.push(("Ext", loc.tr("table.col.ext", "Ext"), None, false));
                }
                cols.push((
                    "Path",
                    loc.tr("table.col.path", "Path"),
                    Some(IpcSortField::Path),
                    false,
                ));
                if show_attr {
                    cols.push(("Attr", loc.tr("table.col.attr", "Attr"), None, false));
                }
                if show_pathlen {
                    cols.push((
                        "Path Len",
                        loc.tr("table.col.path_len", "Path Len"),
                        None,
                        true,
                    ));
                }
                if show_size {
                    cols.push((
                        "Size",
                        loc.tr("table.col.size", "Size"),
                        Some(IpcSortField::Size),
                        true,
                    ));
                }
                if show_mod {
                    cols.push((
                        "Date Modified",
                        loc.tr("table.col.modified", "Date Modified"),
                        Some(IpcSortField::Modified),
                        true,
                    ));
                }

                for (id_key, label, field_opt, right_align) in cols {
                    header.col(|ui| {
                        let rect = ui.max_rect();
                        let click_rect = Rect::from_min_max(
                            Pos2::new(rect.left() + 2.0, rect.top()),
                            Pos2::new((rect.right() - 5.0).max(rect.left() + 2.0), rect.bottom()),
                        );
                        let hdr_resp = ui.interact(
                            click_rect,
                            ui.id().with(("search_hdr", id_key)),
                            egui::Sense::click(),
                        );
                        let hovered = hdr_resp.hovered() && field_opt.is_some();
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::ZERO,
                            if hovered { p.bg_hover } else { p.bg_header },
                        );
                        ui.painter().line_segment(
                            [rect.left_bottom(), rect.right_bottom()],
                            Stroke::new(1.0, p.border_subtle),
                        );
                        if hovered {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }

                        let layout = if right_align {
                            egui::Layout::right_to_left(egui::Align::Center)
                        } else {
                            egui::Layout::left_to_right(egui::Align::Center)
                        };
                        let header_title = if field_opt == Some(IpcSortField::Size)
                            && self.config.size_unit != SizeDisplayUnit::AutoBytes
                        {
                            loc.tr_fmt(
                                "table.col.size_with_unit",
                                "Size ({unit})",
                                &[("unit", self.config.size_unit.id_str())],
                            )
                        } else {
                            label.to_string()
                        };
                        ui.with_layout(layout, |ui| {
                            ui.add_space(if field_opt == Some(IpcSortField::Name) { 14.0 } else { 8.0 });
                            let is_active = field_opt.is_some_and(|f| self.sort_field == f);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(header_title)
                                        .size(12.0)
                                        .strong()
                                        .color(if is_active {
                                            p.text_primary
                                        } else {
                                            p.text_secondary
                                        }),
                                )
                                .sense(egui::Sense::hover()),
                            );
                            if is_active {
                            ui.add_space(5.0);
                                paint_sort_chevron(
                                    ui,
                                    self.sort_dir == IpcSortDir::Asc,
                                    p.text_muted,
                                );
                            }
                        });
                        if let Some(field) = field_opt {
                            if hdr_resp.clicked() {
                                self.toggle_sort(field);
                            }
                        }
                        hdr_resp.context_menu(|ui| {
                            ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border_input);
                            ui.label(
                                egui::RichText::new(loc.tr("table.menu.visible_columns", "Visible Columns"))
                                    .strong()
                                    .size(11.5),
                            );
                            ui.separator();
                            let mut save_cols = false;
                            save_cols |= ui
                                .checkbox(
                                    &mut self.config.show_ext_col,
                                    loc.tr("table.menu.col_ext", "Extension (Ext)"),
                                )
                                .changed();
                            save_cols |= ui
                                .checkbox(
                                    &mut self.config.show_attr_col,
                                    loc.tr("table.menu.col_attr", "Attributes (Attr)"),
                                )
                                .changed();
                            save_cols |= ui
                                .checkbox(
                                    &mut self.config.show_pathlen_col,
                                    loc.tr("table.menu.col_path_len", "Path Length"),
                                )
                                .changed();
                            save_cols |= ui
                                .checkbox(
                                    &mut self.config.show_size_col,
                                    loc.tr("table.menu.col_size", "Size"),
                                )
                                .changed();
                            save_cols |= ui
                                .checkbox(
                                    &mut self.config.show_mod_col,
                                    loc.tr("table.menu.col_modified", "Date Modified"),
                                )
                                .changed();
                            if save_cols {
                                self.config.save();
                            }
                            if field_opt == Some(IpcSortField::Size) {
                                ui.separator();
                                ui.label(
                                    egui::RichText::new(loc.tr("table.menu.size_unit", "Size Display Unit"))
                                        .strong()
                                        .size(11.5),
                                );
                                let mut picked = None;
                                for unit in SizeDisplayUnit::ALL {
                                    if ui
                                        .selectable_label(self.config.size_unit == unit, unit.label())
                                        .clicked()
                                    {
                                        picked = Some(unit);
                                        ui.close_menu();
                                    }
                                }
                                if let Some(u) = picked {
                                    self.config.size_unit = u;
                                    self.config.save();
                                }
                            }
                        });
                    });
                }
            })
            .body(|body| {
                body.rows(28.0, display_rows, |mut row_ui| {
                    let row_idx = row_ui.index();
                    let is_primary = self.selected_idx == Some(row_idx);
                    let is_selected = is_primary || self.selected_rows.contains(&row_idx);
                    row_ui.set_selected(is_selected);

                    let row_data = self.row_at(row_idx).cloned();
                    let Some(r) = row_data else {
                        row_ui.col(|ui| {
                            ui.label(
                                egui::RichText::new(loc.tr("table.loading", "Loading..."))
                                    .color(p.text_muted),
                            );
                        });
                        if show_ext {
                            row_ui.col(|_| {});
                        }
                        row_ui.col(|_| {});
                        if show_attr {
                            row_ui.col(|_| {});
                        }
                        if show_pathlen {
                            row_ui.col(|_| {});
                        }
                        if show_size {
                            row_ui.col(|_| {});
                        }
                        if show_mod {
                            row_ui.col(|_| {});
                        }
                        return;
                    };

                    let is_hovered = prev_hovered == Some(row_idx);
                    let row_bg = if is_selected {
                        p.bg_selected
                    } else if is_hovered {
                        p.bg_hover
                    } else {
                        p.bg_surface
                    };

                    let full_path = join_parent_name(&r.parent_path, &r.name);
                    let mut double_clicked = false;
                    let mut drag_started = false;
                    let mut action_req: Option<RowAction> = None;

                    row_ui.col(|ui| {
                        let rect = ui.max_rect();
                        ui.painter().rect_filled(rect, CornerRadius::ZERO, row_bg);
                        if is_selected {
                            let accent_bar = Rect::from_min_max(
                                rect.left_top(),
                                Pos2::new(rect.left() + 3.0, rect.bottom()),
                            );
                            ui.painter().rect_filled(accent_bar, CornerRadius::ZERO, p.accent_blue);
                        }
                        ui.add_space(14.0);
                        paint_typed_entry_icon(ui, &r.name, r.is_dir);
                        ui.add_space(7.0);
                        let job = build_highlighted_job(&r.name, &r.highlight_spans, p);
                        ui.add(
                            egui::Label::new(job)
                                .truncate()
                                .sense(egui::Sense::hover()),
                        );
                    });

                    if show_ext {
                        let ext_str = if r.is_dir {
                            ""
                        } else {
                            match r.name.rfind('.') {
                                Some(dot) if dot > 0 && dot + 1 < r.name.len() => &r.name[dot + 1..],
                                _ => "",
                            }
                        };
                        row_ui.col(|ui| {
                            ui.painter().rect_filled(ui.max_rect(), CornerRadius::ZERO, row_bg);
                            ui.add_space(8.0);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(ext_str)
                                        .size(11.5)
                                        .color(p.text_muted),
                                )
                                .truncate()
                                .sense(egui::Sense::hover()),
                            );
                        });
                    }

                    row_ui.col(|ui| {
                        ui.painter().rect_filled(ui.max_rect(), CornerRadius::ZERO, row_bg);
                        ui.add_space(8.0);
                        let font = egui::FontId::proportional(12.5);
                        let width = ui.available_width() - 8.0;
                        let path = ui.fonts(|fonts| {
                            compact_path(&r.parent_path, width, |ch| fonts.glyph_width(&font, ch))
                        });
                        let shortened = path != r.parent_path;
                        let text = egui::RichText::new(path).font(font).color(p.text_secondary);
                        let response = ui.add(egui::Label::new(text).truncate().sense(egui::Sense::hover()));
                        if shortened {
                            response.on_hover_text(&r.parent_path);
                        }
                    });

                    if show_attr {
                        let attr_str = format!(
                            "{}{}{}",
                            if r.is_dir { 'D' } else { '-' },
                            if r.flags & FLAG_HIDDEN != 0 { 'H' } else { '-' },
                            if r.flags & FLAG_SYSTEM != 0 { 'S' } else { '-' }
                        );
                        row_ui.col(|ui| {
                            ui.painter().rect_filled(ui.max_rect(), CornerRadius::ZERO, row_bg);
                            ui.add_space(8.0);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(attr_str)
                                        .monospace()
                                        .size(11.5)
                                        .color(p.text_muted),
                                )
                                .sense(egui::Sense::hover()),
                            );
                        });
                    }

                    if show_pathlen {
                        let plen = full_path.chars().count();
                        row_ui.col(|ui| {
                            ui.painter().rect_filled(ui.max_rect(), CornerRadius::ZERO, row_bg);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(plen.to_string())
                                            .size(11.5)
                                            .color(p.text_muted),
                                    )
                                    .sense(egui::Sense::hover()),
                                );
                            });
                        });
                    }

                    if show_size {
                        row_ui.col(|ui| {
                            ui.painter().rect_filled(ui.max_rect(), CornerRadius::ZERO, row_bg);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                let sz = format_size_with_unit(r.size, r.is_dir, self.config.size_unit);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(sz).size(12.0).color(p.text_secondary),
                                    )
                                    .truncate()
                                    .sense(egui::Sense::hover()),
                                );
                            });
                        });
                    }

                    if show_mod {
                        row_ui.col(|ui| {
                            ui.painter().rect_filled(ui.max_rect(), CornerRadius::ZERO, row_bg);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(10.0);
                                let dt = format_unix_secs(r.modified_unix);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(dt).size(12.0).color(p.text_secondary),
                                    )
                                    .truncate()
                                    .sense(egui::Sense::hover()),
                                );
                            });
                        });
                    }

                    let row_resp = row_ui.response();
                    if row_resp.hovered() {
                        self.hovered_row = Some(row_idx);
                    }
                    let mods = table_ctx.input(|i| i.modifiers);
                    if row_resp.clicked() {
                        if mods.shift {
                            self.range_select_to(row_idx);
                        } else if mods.ctrl {
                            self.toggle_row_selection(row_idx);
                        } else {
                            self.select_single_row(Some(row_idx));
                        }
                        self.refresh_preview_if_needed();
                    } else if row_resp.secondary_clicked() && !self.selected_rows.contains(&row_idx) {
                        self.select_single_row(Some(row_idx));
                        self.refresh_preview_if_needed();
                    }
                    if row_resp.double_clicked() {
                        double_clicked = true;
                    }
                    if row_resp.drag_started_by(egui::PointerButton::Primary) {
                        drag_started = true;
                    }
                    row_resp.context_menu(|ui| {
                        action_req = context_menu_items(ui, &r.name, &full_path, &loc);
                    });

                    if drag_started {
                        shell::start_drag_drop(full_path.clone());
                    }
                    if double_clicked {
                        shell::open_item(&full_path);
                    }
                    if let Some(act) = action_req {
                        match act {
                            RowAction::CopyFile => {
                                let paths: Vec<String> = self
                                    .selected_items_with_names()
                                    .into_iter()
                                    .map(|(p, _)| p)
                                    .collect();
                                let cnt = paths.len();
                                if shell::copy_files_hdrop(&paths) {
                                    self.set_toast(if cnt > 1 {
                                        loc.tr_fmt(
                                            "toast.copied_files",
                                            "Copied {count} files to clipboard",
                                            &[("count", &cnt.to_string())],
                                        )
                                    } else {
                                        loc.tr("toast.copied_file", "Copied file to clipboard")
                                            .to_owned()
                                    });
                                }
                            }
                            RowAction::CopyPath => {
                                let paths: Vec<String> = self
                                    .selected_items_with_names()
                                    .into_iter()
                                    .map(|(p, _)| p)
                                    .collect();
                                let cnt = paths.len();
                                table_ctx.copy_text(paths.join("\n"));
                                self.set_toast(if cnt > 1 {
                                    format!("Copied {cnt} full paths")
                                } else {
                                    loc.tr("toast.copied_path", "Copied full path").to_owned()
                                });
                            }
                            RowAction::Rename => {
                                self.open_rename_for_selection();
                            }
                            RowAction::OpenTerminal => {
                                shell::open_terminal_here(&full_path);
                            }
                            RowAction::Delete => {
                                let items = self.selected_items_with_names();
                                self.delete_targets = if items.is_empty() {
                                    vec![(full_path, r.name)]
                                } else {
                                    items
                                };
                            }
                        }
                    }
                });
            });
    }

    fn render_disk_usage_view(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = self.disk_usage.error.clone() {
            self.render_offline_card(ui, &err);
            return;
        }
        let p = self.pal;
        let loc = Arc::clone(&self.locale);
        let is_all_volumes = self.disk_usage.current_entry_id.is_none();
        let items = Arc::clone(&self.disk_usage.items);

        let sum_vol_total: u64 = items.iter().map(|i| i.volume_total_bytes).sum();
        let sum_vol_free: u64 = items.iter().map(|i| i.volume_free_bytes).sum();
        let sum_vol_used: u64 = items
            .iter()
            .map(|i| {
                if i.volume_total_bytes > 0 {
                    i.volume_total_bytes.saturating_sub(i.volume_free_bytes)
                } else {
                    i.size
                }
            })
            .sum();
        let sum_indexed: u64 = items.iter().map(|i| i.size).sum();

        egui::Frame::NONE
            .fill(p.bg_panel)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .stroke(Stroke::new(1.0, p.border_subtle))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                    let can_up = !is_all_volumes;
                    if ui
                        .add_enabled(can_up, egui::Button::new(loc.tr("du.up", "Up")))
                        .clicked()
                    {
                        self.dispatch_disk_usage(self.disk_usage.parent_entry_id);
                    }
                    if ui.button(loc.tr("du.all_volumes", "All Volumes")).clicked() {
                        self.dispatch_disk_usage(None);
                    }
                    if ui.button(loc.tr("du.refresh", "Refresh")).clicked() {
                        self.dispatch_disk_usage(self.disk_usage.current_entry_id);
                    }
                    ui.separator();
                    ui.label(
                        egui::RichText::new(&self.disk_usage.current_path)
                            .size(13.0)
                            .strong()
                            .color(p.text_primary),
                    );
                    if self.disk_usage.loading {
                        ui.label(
                            egui::RichText::new(loc.tr("du.calculating", "Calculating..."))
                                .color(p.text_muted),
                        );
                    } else if is_all_volumes && !items.is_empty() && sum_vol_total > 0 {
                        let used_pct = (sum_vol_used as f64 / sum_vol_total as f64) * 100.0;
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "{}: {}   |   {}: {} ({:.1}%)   |   {}: {}   |   {}: {}",
                                loc.tr("du.col.total_space", "Total Space"),
                                format_size(sum_vol_total, false),
                                loc.tr("du.col.used_space", "Used Space"),
                                format_size(sum_vol_used, false),
                                used_pct,
                                loc.tr("du.col.free_space", "Free Space"),
                                format_size(sum_vol_free, false),
                                loc.tr("du.col.total_size", "Total Size"),
                                format_size(sum_indexed, false),
                            ))
                            .size(12.0)
                            .color(p.text_secondary),
                        );
                    }
                });
            });

        let total = self.disk_usage.total_size.max(1);
        let avail_w = ui.available_width();
        let du_ctx = ui.ctx().clone();

        if is_all_volumes {
            let count_w = 88.0;
            let cap_w = 100.0;
            let free_w = 100.0;
            let used_w = 100.0;
            let bar_w = (avail_w * 0.24).clamp(140.0, 230.0);
            let name_w = (avail_w - bar_w - used_w - free_w - cap_w - count_w - 40.0).max(110.0);
            let track_w = (bar_w - 58.0).clamp(52.0, 140.0);

            TableBuilder::new(ui)
                .striped(false)
                .resizable(true)
                .sense(egui::Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(name_w).at_least(100.0).clip(true))
                .column(Column::initial(bar_w).at_least(130.0).clip(true))
                .column(Column::initial(used_w).at_least(80.0).clip(true))
                .column(Column::initial(free_w).at_least(80.0).clip(true))
                .column(Column::initial(cap_w).at_least(80.0).clip(true))
                .column(Column::initial(count_w).at_least(70.0).clip(true))
                .header(28.0, |mut h| {
                    for (lbl, right) in [
                        (loc.tr("table.col.name", "Name"), false),
                        (loc.tr("du.col.share", "Share"), false),
                        (loc.tr("du.col.used_space", "Used Space"), true),
                        (loc.tr("du.col.free_space", "Free Space"), true),
                        (loc.tr("du.col.total_space", "Total Space"), true),
                        (loc.tr("du.col.items", "Items"), true),
                    ] {
                        h.col(|ui| {
                            let rect = ui.max_rect();
                            ui.painter().rect_filled(rect, CornerRadius::ZERO, p.bg_header);
                            ui.painter().line_segment(
                                [rect.left_bottom(), rect.right_bottom()],
                                Stroke::new(1.0, p.border_subtle),
                            );
                            let layout = if right {
                                egui::Layout::right_to_left(egui::Align::Center)
                            } else {
                                egui::Layout::left_to_right(egui::Align::Center)
                            };
                            ui.with_layout(layout, |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(lbl)
                                        .size(12.0)
                                        .strong()
                                        .color(p.text_secondary),
                                );
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(30.0, items.len(), |mut row_ui| {
                        let item = &items[row_ui.index()];
                        let has_cap = item.volume_total_bytes > 0;
                        let used = if has_cap {
                            item.volume_total_bytes.saturating_sub(item.volume_free_bytes)
                        } else {
                            item.size
                        };
                        let pct = if has_cap {
                            (used as f64 / item.volume_total_bytes as f64).clamp(0.0, 1.0)
                        } else {
                            (item.size as f64 / total as f64).clamp(0.0, 1.0)
                        };
                        let mut drill = false;

                        row_ui.col(|ui| {
                            ui.add_space(8.0);
                            paint_typed_entry_icon(ui, &item.name, item.is_dir);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&item.name)
                                        .size(13.0)
                                        .strong()
                                        .color(p.text_primary),
                                )
                                .truncate()
                                .sense(egui::Sense::hover()),
                            );
                        });

                        row_ui.col(|ui| {
                            ui.horizontal(|ui| {
                                let (track, _) = ui.allocate_exact_size(
                                    Vec2::new(track_w, 8.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter()
                                    .rect_filled(track, CornerRadius::same(4), p.bg_bar_track);
                                let fill_w = (track.width() * pct as f32)
                                    .max(if used > 0 { 3.0 } else { 0.0 });
                                let fill = Rect::from_min_max(
                                    track.left_top(),
                                    Pos2::new(track.left() + fill_w, track.bottom()),
                                );
                                ui.painter()
                                    .rect_filled(fill, CornerRadius::same(4), p.bg_bar_fill);
                                ui.label(
                                    egui::RichText::new(format!("{:.1}%", pct * 100.0))
                                        .size(11.5)
                                        .color(p.text_secondary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(format_size_with_unit(
                                        used,
                                        false,
                                        self.config.size_unit,
                                    ))
                                    .size(12.0)
                                    .strong()
                                    .color(p.text_primary),
                                )
                                .on_hover_text(format!(
                                    "Indexed user/system files: {}",
                                    format_size_with_unit(item.size, false, self.config.size_unit)
                                ));
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                let free_str = if has_cap {
                                    format_size_with_unit(
                                        item.volume_free_bytes,
                                        false,
                                        self.config.size_unit,
                                    )
                                } else {
                                    "-".into()
                                };
                                ui.label(
                                    egui::RichText::new(free_str)
                                        .size(12.0)
                                        .color(p.text_secondary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                let cap_str = if has_cap {
                                    format_size_with_unit(
                                        item.volume_total_bytes,
                                        false,
                                        self.config.size_unit,
                                    )
                                } else {
                                    "-".into()
                                };
                                ui.label(
                                    egui::RichText::new(cap_str)
                                        .size(12.0)
                                        .color(p.text_secondary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(format_thousands(item.item_count as usize))
                                        .size(12.0)
                                        .color(p.text_muted),
                                );
                            });
                        });

                        let row_resp = row_ui.response();
                        if row_resp.double_clicked() || (item.is_dir && row_resp.clicked()) {
                            drill = true;
                        }
                        let mut copy_du_path = false;
                        row_resp.context_menu(|ui| {
                            if ui.button(loc.tr("menu.open", "Open")).clicked() {
                                shell::open_item(&item.full_path);
                                ui.close_menu();
                            }
                            if ui
                                .button(loc.tr("menu.reveal", "Show in File Explorer"))
                                .clicked()
                            {
                                shell::reveal_in_explorer(&item.full_path);
                                ui.close_menu();
                            }
                            if ui.button(loc.tr("details.copy_path", "Copy Full Path")).clicked() {
                                copy_du_path = true;
                                ui.close_menu();
                            }
                            if ui.button(loc.tr("menu.properties", "Properties")).clicked() {
                                shell::show_properties(&item.full_path);
                                ui.close_menu();
                            }
                        });
                        if copy_du_path {
                            du_ctx.copy_text(item.full_path.clone());
                            self.set_toast(loc.tr("toast.copied_path", "Copied full path").to_owned());
                        }

                        if drill {
                            if item.is_dir {
                                self.dispatch_disk_usage(Some(item.entry_id));
                            } else {
                                shell::open_item(&item.full_path);
                            }
                        }
                    });
                });
        } else {
            let bar_w = (avail_w * 0.24).clamp(140.0, 220.0);
            let size_w = 100.0;
            let count_w = 90.0;
            let name_w = (avail_w - bar_w - size_w - count_w - 32.0).max(140.0);
            let track_w = (bar_w - 58.0).clamp(52.0, 140.0);

            TableBuilder::new(ui)
                .striped(false)
                .resizable(true)
                .sense(egui::Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(name_w).at_least(120.0).clip(true))
                .column(Column::initial(bar_w).at_least(120.0).clip(true))
                .column(Column::initial(size_w).at_least(80.0).clip(true))
                .column(Column::initial(count_w).at_least(70.0).clip(true))
                .header(28.0, |mut h| {
                    for (lbl, right) in [
                        (loc.tr("table.col.name", "Name"), false),
                        (loc.tr("du.col.share", "Share"), false),
                        (loc.tr("table.col.size", "Size"), true),
                        (loc.tr("du.col.items", "Items"), true),
                    ] {
                        h.col(|ui| {
                            let rect = ui.max_rect();
                            ui.painter().rect_filled(rect, CornerRadius::ZERO, p.bg_header);
                            ui.painter().line_segment(
                                [rect.left_bottom(), rect.right_bottom()],
                                Stroke::new(1.0, p.border_subtle),
                            );
                            let layout = if right {
                                egui::Layout::right_to_left(egui::Align::Center)
                            } else {
                                egui::Layout::left_to_right(egui::Align::Center)
                            };
                            ui.with_layout(layout, |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(lbl)
                                        .size(12.0)
                                        .strong()
                                        .color(p.text_secondary),
                                );
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(28.0, items.len(), |mut row_ui| {
                        let item = &items[row_ui.index()];
                        let pct = (item.size as f64 / total as f64).clamp(0.0, 1.0);
                        let mut drill = false;

                        row_ui.col(|ui| {
                            ui.add_space(8.0);
                            paint_typed_entry_icon(ui, &item.name, item.is_dir);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&item.name)
                                        .size(13.0)
                                        .color(p.text_primary),
                                )
                                .truncate()
                                .sense(egui::Sense::hover()),
                            );
                        });

                        row_ui.col(|ui| {
                            ui.horizontal(|ui| {
                                let (track, _) = ui.allocate_exact_size(
                                    Vec2::new(track_w, 8.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter()
                                    .rect_filled(track, CornerRadius::same(4), p.bg_bar_track);
                                let fill_w = (track.width() * pct as f32)
                                    .max(if item.size > 0 { 3.0 } else { 0.0 });
                                let fill = Rect::from_min_max(
                                    track.left_top(),
                                    Pos2::new(track.left() + fill_w, track.bottom()),
                                );
                                ui.painter()
                                    .rect_filled(fill, CornerRadius::same(4), p.bg_bar_fill);
                                ui.label(
                                    egui::RichText::new(format!("{:.1}%", pct * 100.0))
                                        .size(11.5)
                                        .color(p.text_secondary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(format_size_with_unit(
                                        item.size,
                                        false,
                                        self.config.size_unit,
                                    ))
                                    .size(12.0)
                                    .color(p.text_primary),
                                );
                            });
                        });

                        row_ui.col(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(format_thousands(item.item_count as usize))
                                        .size(12.0)
                                        .color(p.text_muted),
                                );
                            });
                        });

                        let row_resp = row_ui.response();
                        if row_resp.double_clicked() || (item.is_dir && row_resp.clicked()) {
                            drill = true;
                        }
                        let mut copy_du_path = false;
                        row_resp.context_menu(|ui| {
                            if ui.button(loc.tr("menu.open", "Open")).clicked() {
                                shell::open_item(&item.full_path);
                                ui.close_menu();
                            }
                            if ui
                                .button(loc.tr("menu.reveal", "Show in File Explorer"))
                                .clicked()
                            {
                                shell::reveal_in_explorer(&item.full_path);
                                ui.close_menu();
                            }
                            if ui.button(loc.tr("details.copy_path", "Copy Full Path")).clicked() {
                                copy_du_path = true;
                                ui.close_menu();
                            }
                            if ui.button(loc.tr("menu.properties", "Properties")).clicked() {
                                shell::show_properties(&item.full_path);
                                ui.close_menu();
                            }
                        });
                        if copy_du_path {
                            du_ctx.copy_text(item.full_path.clone());
                            self.set_toast(loc.tr("toast.copied_path", "Copied full path").to_owned());
                        }

                        if drill {
                            if item.is_dir {
                                self.dispatch_disk_usage(Some(item.entry_id));
                            } else {
                                shell::open_item(&item.full_path);
                            }
                        }
                    });
                });
        }
    }

    fn render_duplicates_view(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = self.duplicates.error.clone() {
            self.render_offline_card(ui, &err);
            return;
        }
        let p = self.pal;
        let loc = Arc::clone(&self.locale);

        egui::Frame::NONE
            .fill(p.bg_panel)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .stroke(Stroke::new(1.0, p.border_subtle))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let scan_btn = egui::Button::new(
                        egui::RichText::new(loc.tr("dupes.scan", "Scan Duplicates"))
                            .size(12.5)
                            .color(Color32::WHITE),
                    )
                    .fill(p.accent_blue)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(6));
                    if ui.add(scan_btn).clicked() {
                        self.dispatch_duplicates();
                    }

                    ui.separator();
                    for (mode, label) in [
                        (IpcDupeMode::SameSizeAndName, loc.tr("dupes.mode.size_name", "Size + Name")),
                        (IpcDupeMode::SameSizeOnly, loc.tr("dupes.mode.size_only", "Size Only")),
                        (IpcDupeMode::FuzzyName, loc.tr("dupes.mode.fuzzy_name", "Fuzzy Name")),
                        (IpcDupeMode::SimilarImages, loc.tr("dupes.mode.similar_images", "Similar Images")),
                        (IpcDupeMode::AudioTags, loc.tr("dupes.mode.audio_tags", "Audio Tags")),
                        (IpcDupeMode::ExactBlake3, loc.tr("dupes.mode.blake3", "BLAKE3 Exact")),
                    ] {
                        let active = self.duplicates.mode == mode;
                        if ui.add(toggle_pill(label, active, p)).clicked() {
                            self.duplicates.mode = mode;
                        }
                    }

                    ui.separator();
                    let max_lbl = if self.duplicates.max_groups == 0 {
                        loc.tr("dupes.max_all", "Max: All").to_string()
                    } else {
                        loc.tr_fmt(
                            "dupes.max_n",
                            "Max: {count}",
                            &[("count", &self.duplicates.max_groups.to_string())],
                        )
                    };
                    egui::ComboBox::from_id_salt("dupe_max_groups")
                        .selected_text(max_lbl)
                        .width(88.0)
                        .show_ui(ui, |ui| {
                            for g in [200usize, 500, 1000] {
                                ui.selectable_value(
                                    &mut self.duplicates.max_groups,
                                    g,
                                    loc.tr_fmt(
                                        "dupes.groups_n",
                                        "{count} groups",
                                        &[("count", &g.to_string())],
                                    ),
                                );
                            }
                            ui.selectable_value(
                                &mut self.duplicates.max_groups,
                                0,
                                loc.tr("dupes.all_unlimited", "All (Unlimited)"),
                            );
                        });

                    if matches!(
                        self.duplicates.mode,
                        IpcDupeMode::ExactBlake3 | IpcDupeMode::SimilarImages | IpcDupeMode::AudioTags
                    ) {
                        let cap_lbl = if self.duplicates.max_hash_mb == 0 {
                            loc.tr("dupes.cap_all", "Cap: All sizes").to_string()
                        } else {
                            loc.tr_fmt(
                                "dupes.cap_mb",
                                "Cap: {mb} MB",
                                &[("mb", &self.duplicates.max_hash_mb.to_string())],
                            )
                        };
                        egui::ComboBox::from_id_salt("dupe_hash_cap")
                            .selected_text(cap_lbl)
                            .width(105.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.duplicates.max_hash_mb,
                                    512,
                                    loc.tr("dupes.cap_512mb", "Up to 512 MB"),
                                );
                                ui.selectable_value(
                                    &mut self.duplicates.max_hash_mb,
                                    2048,
                                    loc.tr("dupes.cap_2gb", "Up to 2 GB"),
                                );
                                ui.selectable_value(
                                    &mut self.duplicates.max_hash_mb,
                                    0,
                                    loc.tr("dupes.all_sizes", "All sizes"),
                                );
                            });
                    }

                    if self.duplicates.loading {
                        ui.label(
                            egui::RichText::new(loc.tr("dupes.scanning", "Scanning duplicates..."))
                                .color(p.accent_blue),
                        );
                    } else {
                        let scope = self.effective_query();
                        let scope_str = if scope.is_empty() {
                            loc.tr("du.all_volumes", "All Volumes").to_string()
                        } else {
                            format!("Scope: {scope}")
                        };
                        ui.label(
                            egui::RichText::new(scope_str)
                                .size(11.5)
                                .color(p.text_muted),
                        );
                    }
                });
            });

        let groups = Arc::clone(&self.duplicates.groups);
        if groups.is_empty() && !self.duplicates.loading {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(loc.tr(
                        "dupes.none_found",
                        "No duplicate files found for the current scope.",
                    ))
                    .size(13.0)
                    .color(p.text_muted),
                );
            });
            return;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(8.0);
                for g in groups.iter() {
                    egui::Frame::NONE
                        .fill(p.bg_surface)
                        .corner_radius(CornerRadius::same(8))
                        .stroke(Stroke::new(1.0, p.border_subtle))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} copies  |  {} each  |  {} wasted",
                                        g.items.len(),
                                        format_size(g.size, false),
                                        format_size(g.wasted_bytes, false)
                                    ))
                                    .size(12.5)
                                    .strong()
                                    .color(p.text_primary),
                                );
                                if let Some(h) = &g.hash_hex {
                                    let lbl = if h.contains(':') || h == "fuzzy-name" {
                                        h.clone()
                                    } else {
                                        format!("blake3:{h}")
                                    };
                                    ui.label(
                                        egui::RichText::new(lbl)
                                            .monospace()
                                            .size(11.5)
                                            .color(p.text_muted),
                                    );
                                }
                            });
                            ui.add_space(4.0);
                            for item in &g.items {
                                let full = join_parent_name(&item.parent_path, &item.name);
                                ui.horizontal(|ui| {
                                    paint_typed_entry_icon(ui, &item.name, false);
                                    ui.label(
                                        egui::RichText::new(&full)
                                            .size(12.0)
                                            .color(p.text_secondary),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button(loc.tr("details.delete", "Delete"))
                                                .clicked()
                                            {
                                                self.delete_targets =
                                                    vec![(full.clone(), item.name.clone())];
                                            }
                                            if ui
                                                .small_button(loc.tr(
                                                    "details.reveal",
                                                    "Show in File Explorer",
                                                ))
                                                .clicked()
                                            {
                                                shell::reveal_in_explorer(&full);
                                            }
                                            if ui
                                                .small_button(loc.tr("details.open", "Open"))
                                                .clicked()
                                            {
                                                shell::open_item(&full);
                                            }
                                        },
                                    );
                                });
                            }
                        });
                    ui.add_space(6.0);
                }
            });
    }

    fn render_dialogs(&mut self, ctx: &egui::Context) {
        let p = self.pal;
        let loc = Arc::clone(&self.locale);

        if self.show_excludes_dialog {
            let mut open = self.show_excludes_dialog;
            let mut changed = false;
            egui::Window::new(loc.tr("dialog.excludes.title", "Exclude Filters"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(420.0, 320.0))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .checkbox(&mut self.config.excludes_enabled, "Enable exclude filters")
                            .changed()
                        {
                            changed = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(loc.tr("dialog.excludes.reset", "Reset Defaults"))
                                .clicked()
                            {
                                self.config.excludes = default_excludes();
                                self.config.excludes_enabled = true;
                                changed = true;
                            }
                        });
                    });
                    ui.label(
                        egui::RichText::new(
                            "Exact names (.git, node_modules), wildcards (!*, ~$*, *.tmp, *~1*), or paths:",
                        )
                        .size(11.5)
                        .color(p.text_muted),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_exclude_draft)
                                .desired_width(290.0),
                        );
                        if ui.button(loc.tr("dialog.common.add", "Add")).clicked() {
                            let val = self.new_exclude_draft.trim().to_string();
                            if !val.is_empty() && !self.config.excludes.contains(&val) {
                                self.config.excludes.push(val);
                                self.new_exclude_draft.clear();
                                changed = true;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
                        let mut remove_idx = None;
                        for (i, item) in self.config.excludes.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(item).monospace().size(12.0));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button(loc.tr("dialog.common.remove", "Remove"))
                                            .clicked()
                                        {
                                            remove_idx = Some(i);
                                        }
                                    },
                                );
                            });
                        }
                        if let Some(i) = remove_idx {
                            self.config.excludes.remove(i);
                            changed = true;
                        }
                    });
                });
            if !open {
                self.show_excludes_dialog = false;
            }
            if changed {
                self.config.save();
                self.dispatch_fetch(0);
            }
        }

        if self.show_bookmarks_dialog {
            let mut open = self.show_bookmarks_dialog;
            let mut changed = false;
            egui::Window::new(loc.tr("dialog.bookmarks.title", "Saved Bookmarks"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(430.0, 300.0))
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(loc.tr_fmt(
                            "dialog.bookmarks.current",
                            "Current query: \"{query}\"",
                            &[("query", &self.query)],
                        ))
                        .size(12.0)
                        .color(p.text_secondary),
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_bookmark_name)
                                .desired_width(280.0)
                                .hint_text(loc.tr("dialog.bookmarks.name_hint", "Bookmark name")),
                        );
                        if ui
                            .button(loc.tr("dialog.bookmarks.save_current", "Save Current"))
                            .clicked()
                        {
                            let name = self.new_bookmark_name.trim().to_string();
                            if !name.is_empty() {
                                self.config.bookmarks.push(Bookmark {
                                    name,
                                    query: self.query.clone(),
                                    fuzzy: self.fuzzy_mode,
                                });
                                self.new_bookmark_name.clear();
                                changed = true;
                            }
                        }
                    });
                    ui.separator();
                    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                        let mut remove_idx = None;
                        let mut load_bm: Option<Bookmark> = None;
                        for (i, bm) in self.config.bookmarks.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui.button(&bm.name).clicked() {
                                    load_bm = Some(bm.clone());
                                }
                                ui.label(
                                    egui::RichText::new(&bm.query)
                                        .monospace()
                                        .size(11.5)
                                        .color(p.text_muted),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button(loc.tr("details.delete", "Delete"))
                                            .clicked()
                                        {
                                            remove_idx = Some(i);
                                        }
                                    },
                                );
                            });
                        }
                        if let Some(bm) = load_bm {
                            self.apply_bookmark(&bm);
                            self.show_bookmarks_dialog = false;
                        }
                        if let Some(i) = remove_idx {
                            self.config.bookmarks.remove(i);
                            changed = true;
                        }
                    });
                });
            if !open {
                self.show_bookmarks_dialog = false;
            }
            if changed {
                self.config.save();
            }
        }

        if let Some((old_full, mut draft)) = self.rename_target.clone() {
            let mut close = false;
            let mut commit = false;
            egui::Window::new(loc.tr("dialog.rename.title", "Rename Item"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(380.0, 110.0))
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(loc.tr("dialog.rename.label", "New name:"))
                            .size(12.0)
                            .color(p.text_secondary),
                    );
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut draft)
                            .desired_width(f32::INFINITY)
                            .font(egui::FontId::proportional(13.5)),
                    );
                    if self.rename_needs_focus {
                        resp.request_focus();
                        self.rename_needs_focus = false;
                    }
                    if ctx.input(|i| i.key_pressed(Key::Enter)) {
                        commit = true;
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(loc.tr("details.rename", "Rename")).clicked() {
                            commit = true;
                        }
                        if ui.button(loc.tr("dialog.common.cancel", "Cancel")).clicked() {
                            close = true;
                        }
                    });
                });

            if commit {
                let old_name = std::path::Path::new(&old_full)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                match shell::rename_item(&old_full, &draft) {
                    Ok(new_full) => {
                        if !old_name.is_empty() {
                            self.rename_undo_stack.push(vec![(new_full, old_name)]);
                        }
                        self.set_toast(loc.tr_fmt(
                            "toast.renamed",
                            "Renamed to {name} (Ctrl+Z to undo)",
                            &[("name", &draft)],
                        ));
                        self.rename_target = None;
                        self.dispatch_fetch(self.cached_offset);
                    }
                    Err(e) => {
                        self.set_toast(loc.tr_fmt(
                            "toast.rename_failed",
                            "Rename failed: {error}",
                            &[("error", &e)],
                        ));
                        self.rename_target = None;
                    }
                }
            } else if close {
                self.rename_target = None;
            } else {
                self.rename_target = Some((old_full, draft));
            }
        }

        if let Some(mut batch) = self.batch_rename.take() {
            let mut close = false;
            let mut commit = false;
            let preview_names = compute_batch_rename_preview(&batch);
            let mut open = true;

            egui::Window::new(loc.tr_fmt(
                "dialog.batch_rename.title",
                "Batch Rename ({count} items)",
                &[("count", &batch.items.len().to_string())],
            ))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(Vec2::new(620.0, 420.0))
            .show(ctx, |ui| {
                egui::Grid::new("batch_rename_grid")
                    .num_columns(4)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(loc.tr("dialog.batch_rename.find", "Find:"));
                        ui.add(egui::TextEdit::singleline(&mut batch.find).desired_width(170.0));
                        ui.label(loc.tr("dialog.batch_rename.replace", "Replace:"));
                        ui.add(egui::TextEdit::singleline(&mut batch.replace).desired_width(170.0));
                        ui.end_row();

                        ui.label(loc.tr("dialog.batch_rename.prefix", "Prefix:"));
                        ui.add(egui::TextEdit::singleline(&mut batch.prefix).desired_width(170.0));
                        ui.label(loc.tr(
                            "dialog.batch_rename.suffix",
                            "Suffix (before ext):",
                        ));
                        ui.add(egui::TextEdit::singleline(&mut batch.suffix).desired_width(170.0));
                        ui.end_row();
                    });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.checkbox(
                        &mut batch.use_regex,
                        loc.tr("dialog.batch_rename.regex", "Use regex"),
                    );
                    ui.separator();
                    ui.label(loc.tr("dialog.batch_rename.case", "Case:"));
                    for (mode, lbl) in [
                        (
                            RenameCaseMode::Keep,
                            loc.tr("dialog.batch_rename.case_keep", "Keep"),
                        ),
                        (
                            RenameCaseMode::Lower,
                            loc.tr("dialog.batch_rename.case_lower", "lower"),
                        ),
                        (
                            RenameCaseMode::Upper,
                            loc.tr("dialog.batch_rename.case_upper", "UPPER"),
                        ),
                    ] {
                        let active = batch.case_mode == mode;
                        if ui.add(toggle_pill(lbl, active, p)).clicked() {
                            batch.case_mode = mode;
                        }
                    }
                    ui.separator();
                    ui.label(loc.tr("dialog.batch_rename.start", "{n} start:"));
                    ui.add(egui::DragValue::new(&mut batch.counter_start).range(0..=999_999));
                    ui.label(loc.tr("dialog.batch_rename.pad", "pad:"));
                    ui.add(egui::DragValue::new(&mut batch.counter_pad).range(1..=6));
                });
                ui.label(
                    egui::RichText::new(loc.tr(
                        "dialog.batch_rename.tip",
                        "Tip: use {n} in Replace/Prefix/Suffix for sequential numbering (e.g. photo_{n}).",
                    ))
                    .size(11.5)
                    .color(p.text_muted),
                );
                ui.separator();
                egui::ScrollArea::vertical().max_height(210.0).show(ui, |ui| {
                    egui::Grid::new("batch_rename_preview")
                        .num_columns(2)
                        .spacing([18.0, 4.0])
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(loc.tr(
                                    "dialog.batch_rename.col_current",
                                    "Current Name",
                                ))
                                .strong()
                                .size(11.5),
                            );
                            ui.label(
                                egui::RichText::new(loc.tr(
                                    "dialog.batch_rename.col_new",
                                    "New Name",
                                ))
                                .strong()
                                .size(11.5),
                            );
                            ui.end_row();
                            for ((_, old_name), new_name) in batch.items.iter().zip(preview_names.iter()) {
                                ui.label(egui::RichText::new(old_name).size(11.5).color(p.text_secondary));
                                let changed = old_name != new_name;
                                ui.label(
                                    egui::RichText::new(new_name)
                                        .size(11.5)
                                        .color(if changed { p.accent_blue } else { p.text_muted }),
                                );
                                ui.end_row();
                            }
                        });
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(loc.tr("dialog.batch_rename.apply", "Apply Batch Rename"))
                        .clicked()
                    {
                        commit = true;
                    }
                    if ui.button(loc.tr("dialog.common.cancel", "Cancel")).clicked() {
                        close = true;
                    }
                });
            });

            if commit {
                let mut undo_ops = Vec::new();
                let mut renamed = 0usize;
                let mut failed = 0usize;
                for ((old_full, old_name), new_name) in batch.items.iter().zip(preview_names.into_iter()) {
                    if old_name == &new_name {
                        continue;
                    }
                    match shell::rename_item(old_full, &new_name) {
                        Ok(new_full) => {
                            renamed += 1;
                            undo_ops.push((new_full, old_name.clone()));
                        }
                        Err(_) => failed += 1,
                    }
                }
                if !undo_ops.is_empty() {
                    self.rename_undo_stack.push(undo_ops);
                }
                if failed == 0 {
                    self.set_toast(loc.tr_fmt(
                        "toast.batch_renamed",
                        "Batch renamed {count} item(s) (Ctrl+Z to undo)",
                        &[("count", &renamed.to_string())],
                    ));
                } else {
                    self.set_toast(loc.tr_fmt(
                        "toast.batch_renamed_partial",
                        "Batch renamed {done} item(s), {failed} failed",
                        &[
                            ("done", &renamed.to_string()),
                            ("failed", &failed.to_string()),
                        ],
                    ));
                }
                self.dispatch_fetch(self.cached_offset);
            } else if !close && open {
                self.batch_rename = Some(batch);
            }
        }

        if !self.delete_targets.is_empty() {
            let targets = self.delete_targets.clone();
            let mut close = false;
            let mut confirm = false;
            egui::Window::new(loc.tr("dialog.delete.title", "Move to Recycle Bin"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(400.0, 120.0))
                .show(ctx, |ui| {
                    let prompt = if targets.len() == 1 {
                        format!("Move \"{}\" to the Recycle Bin?", targets[0].1)
                    } else {
                        format!("Move {} selected items to the Recycle Bin?", targets.len())
                    };
                    ui.label(egui::RichText::new(prompt).size(13.0).color(p.text_primary));
                    let preview_path = if targets.len() == 1 {
                        targets[0].0.clone()
                    } else {
                        format!("{}, ...", targets[0].0)
                    };
                    ui.label(
                        egui::RichText::new(preview_path)
                            .size(11.5)
                            .color(p.text_muted),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let del_btn = egui::Button::new(
                            egui::RichText::new(loc.tr("details.delete", "Delete"))
                                .color(Color32::WHITE),
                        )
                        .fill(p.status_err)
                        .stroke(Stroke::NONE);
                        if ui.add(del_btn).clicked() {
                            confirm = true;
                        }
                        if ui.button(loc.tr("dialog.common.cancel", "Cancel")).clicked() {
                            close = true;
                        }
                    });
                });

            if confirm {
                let paths: Vec<String> = targets.iter().map(|(p, _)| p.clone()).collect();
                let cnt = paths.len();
                match shell::recycle_items(&paths) {
                    Ok(()) => {
                        self.set_toast(if cnt == 1 {
                            format!("Moved {} to Recycle Bin", targets[0].1)
                        } else {
                            format!("Moved {cnt} items to Recycle Bin")
                        });
                        if self.view == AppView::Duplicates {
                            self.dispatch_duplicates();
                        } else {
                            self.dispatch_fetch(self.cached_offset);
                        }
                    }
                    Err(e) => self.set_toast(e),
                }
                self.delete_targets.clear();
            } else if close {
                self.delete_targets.clear();
            }
        }

        if self.show_custom_filters_dialog {
            let mut open = self.show_custom_filters_dialog;
            let mut changed = false;
            egui::Window::new(loc.tr("dialog.custom_filters.title", "Custom Quick Filters"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(470.0, 340.0))
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(
                            "Add quick pills to the filter bar (e.g. Excel -> ext:xls;xlsx;csv, Word -> ext:doc;docx):",
                        )
                        .size(11.5)
                        .color(p.text_muted),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_filter_name)
                                .desired_width(110.0)
                                .hint_text(loc.tr(
                                    "dialog.custom_filters.name_hint",
                                    "Label (e.g. Excel)",
                                )),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_filter_query)
                                .desired_width(240.0)
                                .hint_text(loc.tr(
                                    "dialog.custom_filters.query_hint",
                                    "Query (e.g. ext:xls;xlsx;csv)",
                                )),
                        );
                        if ui.button(loc.tr("dialog.common.add", "Add")).clicked() {
                            let n = self.new_filter_name.trim().to_string();
                            let q = self.new_filter_query.trim().to_string();
                            if !n.is_empty() && !q.is_empty() {
                                self.config.custom_filters.push(CustomFilter { name: n, query: q });
                                self.new_filter_name.clear();
                                self.new_filter_query.clear();
                                changed = true;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .small_button(loc.tr("dialog.custom_filters.reset", "Reset Presets"))
                            .clicked()
                        {
                            self.config.custom_filters = default_custom_filters();
                            self.active_custom_filter = None;
                            changed = true;
                        }
                    });
                    ui.separator();
                    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                        let mut remove_idx = None;
                        for (i, cf) in self.config.custom_filters.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(&cf.name).strong().size(12.0));
                                ui.label(
                                    egui::RichText::new(&cf.query)
                                        .monospace()
                                        .size(11.5)
                                        .color(p.text_muted),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button(loc.tr("details.delete", "Delete"))
                                            .clicked()
                                        {
                                            remove_idx = Some(i);
                                        }
                                    },
                                );
                            });
                        }
                        if let Some(i) = remove_idx {
                            self.config.custom_filters.remove(i);
                            if self.active_custom_filter == Some(i) {
                                self.active_custom_filter = None;
                            }
                            changed = true;
                        }
                    });
                });
            if !open {
                self.show_custom_filters_dialog = false;
            }
            if changed {
                self.config.save();
                self.dispatch_fetch(0);
            }
        }

        if self.show_options_dialog {
            let mut open = self.show_options_dialog;
            let mut save_cfg = false;
            egui::Window::new(loc.tr("header.options", "Options"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(500.0, 480.0))
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(loc.tr("options.appearance", "Appearance & Window"))
                            .strong()
                            .size(12.5),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(loc.tr("options.theme_label", "Theme:"));
                        for kind in [ThemeKind::Light, ThemeKind::Dark, ThemeKind::Classic] {
                            let active = self.config.theme == kind;
                            if ui.add(toggle_pill(kind.label(), active, p)).clicked() {
                                self.set_theme(ctx, kind);
                            }
                        }
                        let mut top = self.config.always_on_top;
                        if ui
                            .checkbox(&mut top, loc.tr("options.always_on_top", "Always on top"))
                            .changed()
                        {
                            self.set_always_on_top(ctx, top);
                        }
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(loc.tr("options.language_label", "Language:"));
                        let cur_lang_lbl = self
                            .available_locales
                            .iter()
                            .find(|(c, _)| *c == self.config.language)
                            .map(|(_, n)| n.clone())
                            .unwrap_or_else(|| self.locale.display_name.clone());
                        let mut picked_lang = self.config.language.clone();
                        egui::ComboBox::from_id_salt("options_lang_combo")
                            .selected_text(cur_lang_lbl)
                            .width(150.0)
                            .show_ui(ui, |ui| {
                                for (code, disp) in &self.available_locales {
                                    ui.selectable_value(&mut picked_lang, code.clone(), disp);
                                }
                            });
                        if picked_lang != self.config.language {
                            self.config.language = picked_lang.clone();
                            self.locale = Arc::new(LocaleCatalog::load(&picked_lang));
                            save_cfg = true;
                        }
                        if ui.small_button(loc.tr("du.refresh", "Refresh")).clicked() {
                            self.available_locales = LocaleCatalog::discover_available();
                            self.locale = Arc::new(LocaleCatalog::load(&self.config.language));
                        }
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(loc.tr("options.hotkey_label", "Global toggle hotkey:"));
                        let mut hk = self.config.hotkey;
                        egui::ComboBox::from_id_salt("options_hotkey_combo")
                            .selected_text(hk.label())
                            .width(150.0)
                            .show_ui(ui, |ui| {
                                for choice in HotkeyChoice::ALL {
                                    ui.selectable_value(&mut hk, choice, choice.label());
                                }
                            });
                        if hk != self.config.hotkey {
                            self.config.hotkey = hk;
                            self.tray_host.rebind_hotkey(hk);
                            save_cfg = true;
                        }
                        if self.tray_host.is_hotkey_registered() {
                            ui.label(
                                egui::RichText::new(loc.tr("options.hotkey_ok", "Registered"))
                                    .size(11.5)
                                    .color(p.status_ok),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new(loc.tr(
                                    "options.hotkey_conflict",
                                    "In use by another app",
                                ))
                                .size(11.5)
                                .color(p.status_err),
                            );
                        }
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "options.includes.title",
                                "Custom Include Folders (Non-NTFS / Network / Shares)",
                            ))
                            .strong()
                            .size(12.5),
                        );
                        if self.includes_loading {
                            ui.label(
                                egui::RichText::new(loc.tr("options.includes.syncing", "Syncing..."))
                                    .size(11.5)
                                    .color(p.accent_blue),
                            );
                        }
                    });
                    if self.is_standalone_walk {
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "options.includes.requires_service",
                                "Custom includes require running with the background service.",
                            ))
                            .size(11.5)
                            .color(p.text_muted),
                        );
                    } else {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_include_draft)
                                    .desired_width(350.0)
                                    .hint_text(loc.tr(
                                        "options.includes.hint",
                                        r"e.g. Z:\SharedDocs or D:\Archive",
                                    )),
                            );
                            if ui
                                .button(loc.tr("options.includes.add", "Add Folder"))
                                .clicked()
                            {
                                let p_str = self.new_include_draft.trim().to_string();
                                if !p_str.is_empty() && !self.include_paths.contains(&p_str) {
                                    let mut next = self.include_paths.clone();
                                    next.push(p_str);
                                    self.new_include_draft.clear();
                                    self.dispatch_set_includes(next);
                                }
                            }
                        });
                        egui::ScrollArea::vertical().max_height(130.0).show(ui, |ui| {
                            if self.include_paths.is_empty() {
                                ui.label(
                                    egui::RichText::new(loc.tr(
                                        "options.includes.empty",
                                        "All fixed local drives are already indexed automatically.",
                                    ))
                                    .size(11.5)
                                    .color(p.text_muted),
                                );
                            }
                            let mut rem_idx = None;
                            for (i, path_s) in self.include_paths.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(path_s).monospace().size(12.0));
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button(loc.tr("dialog.common.remove", "Remove"))
                                                .clicked()
                                            {
                                                rem_idx = Some(i);
                                            }
                                        },
                                    );
                                });
                            }
                            if let Some(i) = rem_idx {
                                let mut next = self.include_paths.clone();
                                next.remove(i);
                                self.dispatch_set_includes(next);
                            }
                        });
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "options.servers.title",
                            "Built-in HTTP / JSON LAN Search Server",
                        ))
                        .strong()
                        .size(12.5),
                    );
                    if self.is_standalone_walk {
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "options.servers.requires_service",
                                "HTTP server requires running with the background service.",
                            ))
                            .size(11.5)
                            .color(p.text_muted),
                        );
                    } else {
                        ui.horizontal(|ui| {
                            ui.checkbox(
                                &mut self.http_enabled,
                                loc.tr("options.servers.enable_http", "Enable HTTP Server"),
                            );
                            ui.label(loc.tr("options.servers.bind", "Bind:"));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.http_bind_addr)
                                    .desired_width(145.0),
                            );
                            if ui.button(loc.tr("dialog.common.apply", "Apply")).clicked() {
                                let en = self.http_enabled;
                                let addr = self.http_bind_addr.clone();
                                self.dispatch_set_http_config(en, addr);
                            }
                            let dot_col = if self.http_running {
                                p.status_ok
                            } else {
                                p.text_muted
                            };
                            ui.label(
                                egui::RichText::new(if self.http_running {
                                    loc.tr("options.servers.running", "Running")
                                } else {
                                    loc.tr("options.servers.off", "Off")
                                })
                                .size(11.5)
                                .color(dot_col),
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.checkbox(
                                &mut self.etp_enabled,
                                loc.tr("options.servers.enable_etp", "Enable ETP/FTP Server"),
                            );
                            ui.label(loc.tr("options.servers.bind", "Bind:"));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.etp_bind_addr)
                                    .desired_width(145.0),
                            );
                            if ui.button(loc.tr("dialog.common.apply", "Apply")).clicked() {
                                let en = self.etp_enabled;
                                let addr = self.etp_bind_addr.clone();
                                self.dispatch_set_etp_config(en, addr);
                            }
                            let dot_col = if self.etp_running {
                                p.status_ok
                            } else {
                                p.text_muted
                            };
                            ui.label(
                                egui::RichText::new(if self.etp_running {
                                    loc.tr("options.servers.running", "Running")
                                } else {
                                    loc.tr("options.servers.off", "Off")
                                })
                                .size(11.5)
                                .color(dot_col),
                            );
                        });
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "options.content.title",
                                "Fast Content Index Folders (Trigram Index for content:)",
                            ))
                            .strong()
                            .size(12.5),
                        );
                        if self.content_roots_loading {
                            ui.label(
                                egui::RichText::new(loc.tr(
                                    "options.content.building",
                                    "Building...",
                                ))
                                .size(11.5)
                                .color(p.accent_blue),
                            );
                        } else if self.content_indexed_files > 0 {
                            ui.label(
                                egui::RichText::new(loc.tr_fmt(
                                    "options.content.files_count",
                                    "{count} text files indexed",
                                    &[(
                                        "count",
                                        &format_thousands(self.content_indexed_files),
                                    )],
                                ))
                                .size(11.5)
                                .color(p.status_ok),
                            );
                        }
                    });
                    if self.is_standalone_walk {
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "options.content.requires_service",
                                "Fast trigram content indexing requires the background service.",
                            ))
                            .size(11.5)
                            .color(p.text_muted),
                        );
                    } else {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_content_root_draft)
                                    .desired_width(300.0)
                                    .hint_text(loc.tr(
                                        "options.content.hint",
                                        r"e.g. H:\Programming\Main Projects",
                                    )),
                            );
                            if ui
                                .button(loc.tr("options.includes.add", "Add Folder"))
                                .clicked()
                            {
                                let p_str = self.new_content_root_draft.trim().to_string();
                                if !p_str.is_empty() && !self.content_root_paths.contains(&p_str) {
                                    let mut next = self.content_root_paths.clone();
                                    next.push(p_str);
                                    self.new_content_root_draft.clear();
                                    self.dispatch_set_content_roots(next);
                                }
                            }
                            if ui
                                .button(loc.tr("options.content.rebuild", "Rebuild"))
                                .clicked()
                            {
                                let next = self.content_root_paths.clone();
                                self.dispatch_set_content_roots(next);
                            }
                        });
                        egui::ScrollArea::vertical()
                            .id_salt("opt_content_roots_scroll")
                            .max_height(80.0)
                            .show(ui, |ui| {
                                if self.content_root_paths.is_empty() {
                                    ui.label(
                                        egui::RichText::new(loc.tr(
                                            "options.content.empty",
                                            "No scoped content folders configured (content: scans files on demand).",
                                        ))
                                        .size(11.5)
                                        .color(p.text_muted),
                                    );
                                }
                                let mut rem_idx = None;
                                for (i, path_s) in self.content_root_paths.iter().enumerate() {
                                    ui.horizontal(|ui| {
                                        ui.label(egui::RichText::new(path_s).monospace().size(11.5));
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .small_button(loc.tr("dialog.common.remove", "Remove"))
                                                    .clicked()
                                                {
                                                    rem_idx = Some(i);
                                                }
                                            },
                                        );
                                    });
                                }
                                if let Some(i) = rem_idx {
                                    let mut next = self.content_root_paths.clone();
                                    next.remove(i);
                                    self.dispatch_set_content_roots(next);
                                }
                            });
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        save_cfg |= ui
                            .checkbox(
                                &mut self.config.show_ext_col,
                                loc.tr("table.col.ext", "Ext"),
                            )
                            .changed();
                        save_cfg |= ui
                            .checkbox(
                                &mut self.config.show_attr_col,
                                loc.tr("table.col.attr", "Attr"),
                            )
                            .changed();
                        save_cfg |= ui
                            .checkbox(
                                &mut self.config.show_pathlen_col,
                                loc.tr("table.col.path_len", "Path Len"),
                            )
                            .changed();
                        save_cfg |= ui
                            .checkbox(
                                &mut self.config.show_size_col,
                                loc.tr("table.col.size", "Size"),
                            )
                            .changed();
                        save_cfg |= ui
                            .checkbox(
                                &mut self.config.show_mod_col,
                                loc.tr("details.modified", "Modified"),
                            )
                            .changed();
                        ui.add_space(8.0);
                        ui.label(loc.tr("options.unit_label", "Unit:"));
                        egui::ComboBox::from_id_salt("opt_size_unit")
                            .selected_text(self.config.size_unit.label())
                            .width(120.0)
                            .show_ui(ui, |ui| {
                                for unit in SizeDisplayUnit::ALL {
                                    if ui
                                        .selectable_value(&mut self.config.size_unit, unit, unit.label())
                                        .changed()
                                    {
                                        save_cfg = true;
                                    }
                                }
                            });
                    });
                    #[cfg(windows)]
                    {
                        ui.add_space(6.0);
                        let mut ctx_en = self.explorer_menu_enabled;
                        if ui
                            .checkbox(
                                &mut ctx_en,
                                loc.tr(
                                    "options.explorer_menu",
                                    "Add \"Search with Anything\" to Windows Explorer folder context menu",
                                ),
                            )
                            .changed()
                        {
                            match shell::set_explorer_menu_enabled(ctx_en) {
                                Ok(()) => {
                                    self.explorer_menu_enabled = ctx_en;
                                    self.set_toast(if ctx_en {
                                        loc.tr(
                                            "toast.explorer_added",
                                            "Added Explorer context menu entry",
                                        )
                                        .to_owned()
                                    } else {
                                        loc.tr(
                                            "toast.explorer_removed",
                                            "Removed Explorer context menu entry",
                                        )
                                        .to_owned()
                                    });
                                }
                                Err(e) => {
                                    self.set_toast(loc.tr_fmt(
                                        "toast.explorer_error",
                                        "Explorer menu error: {error}",
                                        &[("error", &e)],
                                    ));
                                }
                            }
                        }
                    }
                    if AppConfig::is_portable() {
                        ui.label(
                            egui::RichText::new(loc.tr(
                                "options.portable_active",
                                "Portable Mode active (saving config.ini next to executable)",
                            ))
                            .size(11.0)
                            .color(p.status_ok),
                        );
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(loc.tr("options.manage_excludes", "Manage Excludes..."))
                            .clicked()
                        {
                            self.show_excludes_dialog = true;
                        }
                        if ui
                            .button(loc.tr(
                                "options.manage_filters",
                                "Manage Custom Filters...",
                            ))
                            .clicked()
                        {
                            self.show_custom_filters_dialog = true;
                        }
                        if ui
                            .button(loc.tr("options.manage_bookmarks", "Manage Bookmarks..."))
                            .clicked()
                        {
                            self.show_bookmarks_dialog = true;
                        }
                    });
                });
            if !open {
                self.show_options_dialog = false;
            }
            if save_cfg {
                self.config.save();
            }
        }

        if self.show_export_dialog {
            let mut open = self.show_export_dialog;
            let mut do_export = false;
            egui::Window::new(loc.tr("dialog.export.title", "Export Results"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(500.0, 175.0))
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(loc.tr_fmt(
                            "dialog.export.subtitle",
                            "Export all {count} matched objects cleanly in background",
                            &[("count", &format_thousands(self.total_hits))],
                        ))
                        .size(12.0)
                        .color(p.text_secondary),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(loc.tr("dialog.export.format", "Format:"));
                        for (fmt, lbl) in [
                            (ExportFormat::Csv, "CSV"),
                            (ExportFormat::Efu, "EFU"),
                            (ExportFormat::Txt, "TXT"),
                            (ExportFormat::M3u8, "M3U8"),
                            (ExportFormat::Json, "JSON"),
                        ] {
                            let active = self.export_format == fmt;
                            if ui.add(toggle_pill(lbl, active, p)).clicked() {
                                self.export_format = fmt;
                                let pb = PathBuf::from(&self.export_path_draft);
                                self.export_path_draft =
                                    pb.with_extension(fmt.ext()).to_string_lossy().into_owned();
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.export_path_draft)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !self.export_loading,
                                egui::Button::new(loc.tr("dialog.export.save", "Save All Matches")),
                            )
                            .clicked()
                        {
                            do_export = true;
                        }
                        if self.export_loading {
                            ui.label(
                                egui::RichText::new(loc.tr(
                                    "dialog.export.loading",
                                    "Exporting...",
                                ))
                                .size(11.5)
                                .color(p.accent_blue),
                            );
                        }
                        if ui.button(loc.tr("dialog.common.cancel", "Cancel")).clicked() {
                            self.show_export_dialog = false;
                        }
                    });
                });
            if do_export {
                self.dispatch_export_query();
            } else if !open {
                self.show_export_dialog = false;
            }
        }

        if self.show_efu_dialog {
            let mut open = self.show_efu_dialog;
            let mut do_open = false;
            egui::Window::new(loc.tr("dialog.efu.title", "Open File List (.efu)"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(490.0, 145.0))
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "dialog.efu.desc",
                            "Load an exported .efu snapshot cleanly into memory without touching live disk:",
                        ))
                        .size(12.0)
                        .color(p.text_secondary),
                    );
                    ui.add_space(6.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.efu_path_draft)
                            .desired_width(f32::INFINITY)
                            .hint_text(loc.tr(
                                "dialog.efu.hint",
                                r"Path to .efu file (e.g. C:\Users\...\anything-export.efu)",
                            )),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(loc.tr("dialog.efu.open", "Open File List"))
                            .clicked()
                            && !self.efu_path_draft.trim().is_empty()
                        {
                            do_open = true;
                        }
                        if self.active_efu_path.is_some()
                            && ui
                                .button(loc.tr("dialog.efu.close", "Close Active File List"))
                                .clicked()
                        {
                            self.dispatch_close_efu();
                            self.show_efu_dialog = false;
                        }
                        if ui.button(loc.tr("dialog.common.cancel", "Cancel")).clicked() {
                            self.show_efu_dialog = false;
                        }
                    });
                });
            if do_open {
                let p = self.efu_path_draft.trim().to_string();
                self.dispatch_open_efu(p);
            } else if !open {
                self.show_efu_dialog = false;
            }
        }

        if self.show_help_dialog {
            let mut open = self.show_help_dialog;
            egui::Window::new(loc.tr(
                "help.title",
                "Help: Keyboard Shortcuts & Query Syntax",
            ))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .fixed_size(Vec2::new(560.0, 440.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(loc.tr(
                            "help.shortcuts_title",
                            "Keyboard Navigation & Shortcuts",
                        ))
                        .strong()
                        .size(13.0),
                    );
                    ui.add_space(4.0);
                    egui::Grid::new("help_shortcuts_grid")
                        .num_columns(2)
                        .spacing([20.0, 4.0])
                        .show(ui, |ui| {
                            for (k, v) in [
                                (self.config.hotkey.label(), loc.tr("help.shortcut.toggle", "Show / Hide Anything globally")),
                                ("Ctrl+L / Ctrl+F", loc.tr("help.shortcut.focus", "Focus search box")),
                                ("Ctrl+T / Ctrl+W", loc.tr("help.shortcut.tabs", "New search tab / Close current tab")),
                                ("Down (in search)", loc.tr("help.shortcut.down_focus", "Move focus into results table")),
                                ("Up / Down / PgUp / PgDn", loc.tr("help.shortcut.nav", "Navigate rows (Shift+Arrows range select)")),
                                ("Home / End", loc.tr("help.shortcut.home_end", "Jump to top / bottom result")),
                                ("Ctrl+A / Ctrl+Shift+A", loc.tr("help.shortcut.select_all", "Select all loaded rows")),
                                ("Enter / Ctrl+Enter", loc.tr("help.shortcut.open", "Open selected item / Open folder in Explorer")),
                                ("Ctrl+C / Ctrl+Shift+C", loc.tr("help.shortcut.copy", "Copy selected file(s) / Copy full path(s)")),
                                ("F2 / Ctrl+Z / Del", loc.tr("help.shortcut.rename_del", "Rename or Batch Rename / Undo rename / Recycle Bin")),
                                ("Ctrl+I / Ctrl+U / Ctrl+R", loc.tr("help.shortcut.modes", "Toggle Match Case / Match Path / Regex")),
                                ("Ctrl+B", loc.tr("help.shortcut.word", "Toggle Whole Word match")),
                                ("Ctrl+D / Ctrl+Shift+B", loc.tr("help.shortcut.bookmarks", "Add bookmark / Organize bookmarks")),
                                ("Ctrl+Shift+F", loc.tr("help.shortcut.filters", "Organize custom filter pills")),
                                ("Ctrl+S / Ctrl+O", loc.tr("help.shortcut.export_efu", "Export ALL matches / Open .efu File List")),
                                ("Alt+P", loc.tr("help.shortcut.preview", "Toggle Details & Preview pane")),
                                ("Ctrl+P", loc.tr("help.shortcut.options", "Open Options (Theme, Hotkey, Include folders)")),
                                ("F5 / Esc / F1", loc.tr("help.shortcut.refresh", "Refresh / Clear filters or close / Toggle this Help")),
                            ] {
                                ui.label(egui::RichText::new(k).monospace().size(11.5));
                                ui.label(egui::RichText::new(v).size(11.5).color(p.text_secondary));
                                ui.end_row();
                            }
                        });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(loc.tr("help.syntax_title", "Search Query Syntax"))
                            .strong()
                            .size(13.0),
                    );
                    ui.add_space(4.0);
                    egui::Grid::new("help_syntax_grid")
                        .num_columns(2)
                        .spacing([20.0, 4.0])
                        .show(ui, |ui| {
                            for (k, v) in [
                                ("foo bar | baz !tmp", loc.tr("help.syntax.bool", "AND (space), OR (|), NOT (!), grouping (...)")),
                                ("ext:rs;toml;pdf", loc.tr("help.syntax.ext", "Match one or more file extensions")),
                                ("size:>50mb  size:>1pb", loc.tr("help.syntax.size", "Size filter (b, kb..eb, pib/eib, bit/kbit..ebit)")),
                                ("dm:today  dm:2026-01-01", loc.tr("help.syntax.dm", "Modified date (today, yesterday, thisweek, YYYY-MM-DD)")),
                                ("path:projects", loc.tr("help.syntax.path", "Match substring in full path")),
                                ("file: / dir:", loc.tr("help.syntax.file_dir", "Match files only / folders only")),
                                ("fuzzy:query", loc.tr("help.syntax.fuzzy", "Fuzzy match (or toggle Fuzzy pill)")),
                                ("regex:^lib_.*\\.rs$", loc.tr("help.syntax.regex", "Regular expression match")),
                                ("ww:main  case:README", loc.tr("help.syntax.ww_case", "Inline whole-word / case-sensitive term")),
                                ("content:\"TODO\"", loc.tr("help.syntax.content", "Search UTF-8 / UTF-16 file contents (<= 32 MB, skips cloud files)")),
                                ("width:>=1920 height:1080", loc.tr("help.syntax.dims", "Image dimensions (PNG, JPEG, GIF, BMP, WebP)")),
                                ("empty: / childcount:>10", loc.tr("help.syntax.empty_cc", "Empty folders/files or immediate folder child count")),
                                ("depth:<=3 / attrib:h", loc.tr("help.syntax.depth_attrib", "Folder hierarchy depth or hidden/system/dir flags")),
                            ] {
                                ui.label(egui::RichText::new(k).monospace().size(11.5));
                                ui.label(egui::RichText::new(v).size(11.5).color(p.text_secondary));
                                ui.end_row();
                            }
                        });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(loc.tr("help.about_title", "About & License"))
                            .strong()
                            .size(13.0),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Anything v{} ({}) — GNU GPLv3",
                            env!("CARGO_PKG_VERSION"),
                            APP_ID,
                        ))
                        .size(11.5)
                        .color(p.text_primary),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Copyright (C) 2026 HrshD1eux <hrshd1eux@proton.me>. All rights reserved. Licensed under GNU GPL v3.0.",
                        )
                        .size(11.0)
                        .color(p.text_muted),
                    );
                });
            });
            if !open {
                self.show_help_dialog = false;
            }
        }

        if self.show_status_dialog {
            let mut open = self.show_status_dialog;
            egui::Window::new(loc.tr(
                "dialog.status.title",
                "Index Status & Query Reference",
            ))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .fixed_size(Vec2::new(450.0, 360.0))
            .show(ctx, |ui| {
                if let Some(info) = &self.daemon_status {
                    if let Some(err) = &info.error {
                        ui.label(egui::RichText::new(err).color(p.status_err));
                    } else {
                        egui::Grid::new("status_grid")
                            .num_columns(2)
                            .spacing([16.0, 5.0])
                            .show(ui, |ui| {
                                ui.label(loc.tr("dialog.status.indexed", "Indexed Objects:"));
                                ui.label(format_thousands(info.total_indexed));
                                ui.end_row();
                                ui.label(loc.tr("dialog.status.volumes", "Volumes:"));
                                ui.label(if info.volumes.is_empty() {
                                    "-".into()
                                } else {
                                    info.volumes.join(", ")
                                });
                                ui.end_row();
                                ui.label(loc.tr("dialog.status.memory", "Index Memory:"));
                                ui.label(format!("{:.1} MB", info.memory_mb));
                                ui.end_row();
                                ui.label(loc.tr("dialog.status.revision", "Revision:"));
                                ui.label(info.revision.to_string());
                                ui.end_row();
                                ui.label(loc.tr("dialog.status.state", "State:"));
                                ui.label(if info.indexing {
                                    loc.tr("dialog.status.scanning", "Scanning")
                                } else {
                                    loc.tr("dialog.status.ready", "Ready")
                                });
                                ui.end_row();
                            });
                    }
                }
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                egui::Grid::new("syntax_ref")
                    .num_columns(2)
                    .spacing([14.0, 4.0])
                    .show(ui, |ui| {
                        for (k, v) in [
                            ("ext:rs;toml", loc.tr("help.syntax.ext", "Match one or more file extensions")),
                            ("size:>50mb", loc.tr("help.syntax.size", "Size filter (b, kb..eb, pib/eib, bit/kbit..ebit)")),
                            ("dm:today", loc.tr("help.syntax.dm", "Modified date (today, yesterday, thisweek, YYYY-MM-DD)")),
                            ("fuzzy:main", loc.tr("help.syntax.fuzzy", "Fuzzy match (or toggle Fuzzy pill)")),
                            ("content:\"TODO\"", loc.tr("help.syntax.content", "Search UTF-8 / UTF-16 file contents (<= 32 MB, skips cloud files)")),
                            ("regex:^lib", loc.tr("help.syntax.regex", "Regular expression match")),
                            ("Ctrl+D / F2 / Del", loc.tr("help.shortcut.rename_del", "Rename or Batch Rename / Undo rename / Recycle Bin")),
                            ("Ctrl+C / Drag", loc.tr("help.shortcut.copy", "Copy selected file(s) / Copy full path(s)")),
                        ] {
                            ui.label(egui::RichText::new(k).monospace().size(11.5));
                            ui.label(egui::RichText::new(v).size(11.5).color(p.text_secondary));
                            ui.end_row();
                        }
                    });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(loc.tr("du.refresh", "Refresh")).clicked() {
                        self.query_daemon_status();
                    }
                    if ui
                        .button(loc.tr("dialog.status.hide_tray", "Hide to Tray"))
                        .clicked()
                    {
                        self.window_visible = false;
                        self.show_status_dialog = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    }
                });
            });
            if !open {
                self.show_status_dialog = false;
            }
        }
    }
}

impl eframe::App for SearchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.applied_initial_topmost {
            self.applied_initial_topmost = true;
            if self.config.always_on_top {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
            }
        }

        for ev in self.tray_host.poll_events() {
            match ev {
                TrayEvent::ToggleVisible => {
                    self.window_visible = !self.window_visible;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(!self.window_visible));
                    if self.window_visible {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        self.focus_search = true;
                        if self.view == AppView::Search {
                            self.dispatch_fetch(self.cached_offset);
                        }
                    }
                }
                TrayEvent::Show => {
                    self.window_visible = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.focus_search = true;
                }
                TrayEvent::Exit => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        self.drain_results();
        self.handle_shortcuts(ctx);
        self.search_menu_open = false;

        self.render_top_header(ctx);
        self.render_status_bar(ctx);
        self.render_details_pane(ctx);

        let bg = self.pal.bg_surface;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(bg))
            .show(ctx, |ui| match self.view {
                AppView::Search => self.render_search_table(ui),
                AppView::DiskUsage => self.render_disk_usage_view(ui),
                AppView::Duplicates => self.render_duplicates_view(ui),
            });

        self.render_dialogs(ctx);
    }
}

/// Draw the disclosure arrow without depending on a particular system font.
fn toolbar_menu(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    p: ThemePalette,
    contents: impl FnOnce(&mut egui::Ui),
) {
    let color = if active { p.accent_blue } else { p.text_secondary };
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    let width = galley.size().x + 32.0;
    let button = egui::Button::new("")
        .min_size(Vec2::new(width, ui.spacing().interact_size.y))
        .selected(active)
        .stroke(Stroke::NONE);
    let menu = egui::menu::menu_custom_button(ui, button, contents);
    let r = &menu.response;
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label));
    ui.painter().galley(
        r.rect.left_center() + Vec2::new(8.0, -galley.size().y / 2.0),
        galley,
        color,
    );
    let center = r.rect.right_center() - Vec2::new(11.0, 0.0);
    ui.painter().add(egui::Shape::line(
        vec![
            center + Vec2::new(-3.5, -1.5),
            center + Vec2::new(0.0, 2.0),
            center + Vec2::new(3.5, -1.5),
        ],
        Stroke::new(1.2_f32, color),
    ));
}

/// Keep the drive and as many complete trailing folders as fit. A very long
/// final component is shortened at a Unicode character boundary.
fn compact_path(path: &str, width: f32, glyph_width: impl Fn(char) -> f32) -> std::borrow::Cow<'_, str> {
    let Some(first) = path.find(['/', '\\']) else {
        return path.into();
    };
    let root = &path[..=first];
    let mut remaining = width - root.chars().map(&glyph_width).sum::<f32>();
    let ellipsis = glyph_width('…');
    let mut tail = path.len();
    let mut folder = None;
    for (offset, ch) in path.char_indices().rev() {
        if offset <= first {
            break;
        }
        remaining -= glyph_width(ch);
        if remaining < 0.0 {
            let suffix = &path[folder.unwrap_or(tail)..];
            return format!("{root}…{suffix}").into();
        }
        if remaining >= ellipsis {
            tail = offset;
            if matches!(ch, '/' | '\\') && offset + 1 < path.len() {
                folder = Some(offset);
            }
        }
    }
    path.into()
}

#[cfg(test)]
mod search_table_tests {
    use super::compact_path;

    #[test]
    fn compact_paths_preserve_the_root_and_nearest_directories() {
        let compact = |s, n| compact_path(s, n, |_| 1.0);
        assert_eq!(compact(r"D:\src\ui", 9.0), r"D:\src\ui");
        assert_eq!(compact(r"D:\projects\src\ui", 11.0), r"D:\…\src\ui");
        assert_eq!(compact("/home/user/project", 10.0), "/…/project");
        assert_eq!(
            compact("C:\\parent\\\u{65e5}\u{672c}\u{8a9e}", 6.0),
            "C:\\…\u{672c}\u{8a9e}"
        );
    }
}

fn toggle_pill(label: &str, active: bool, p: ThemePalette) -> egui::Button<'_> {
    egui::Button::new(
        egui::RichText::new(label)
            .size(12.0)
            .color(if active { p.accent_blue } else { p.text_secondary }),
    )
    .fill(if active { p.bg_pill_active } else { p.bg_surface })
    .stroke(Stroke::new(
        1.0,
        if active { p.accent_blue } else { p.border_input },
    ))
    .corner_radius(CornerRadius::same(6))
}

#[derive(Clone, Copy)]
enum RowAction {
    CopyFile,
    CopyPath,
    Rename,
    Delete,
    OpenTerminal,
}

fn context_menu_items(
    ui: &mut egui::Ui,
    name: &str,
    full_path: &str,
    loc: &LocaleCatalog,
) -> Option<RowAction> {
    let mut act = None;
    if ui.button(loc.tr("menu.open", "Open")).clicked() {
        shell::open_item(full_path);
        ui.close_menu();
    }
    if ui
        .button(loc.tr("menu.reveal", "Show in File Explorer"))
        .clicked()
    {
        shell::reveal_in_explorer(full_path);
        ui.close_menu();
    }
    if ui
        .button(loc.tr("menu.open_terminal", "Open Terminal Here"))
        .clicked()
    {
        act = Some(RowAction::OpenTerminal);
        ui.close_menu();
    }
    ui.separator();
    if ui
        .button(loc.tr("menu.copy_file", "Copy File (CF_HDROP)\tCtrl+C"))
        .clicked()
    {
        act = Some(RowAction::CopyFile);
        ui.close_menu();
    }
    if ui
        .button(loc.tr("menu.copy_path", "Copy Full Path\tCtrl+Shift+C"))
        .clicked()
    {
        act = Some(RowAction::CopyPath);
        ui.close_menu();
    }
    if ui.button(loc.tr("menu.copy_name", "Copy Name")).clicked() {
        ui.ctx().copy_text(name.to_string());
        ui.close_menu();
    }
    ui.separator();
    if ui.button(loc.tr("menu.rename", "Rename\tF2")).clicked() {
        act = Some(RowAction::Rename);
        ui.close_menu();
    }
    if ui
        .button(loc.tr("menu.delete", "Move to Recycle Bin\tDel"))
        .clicked()
    {
        act = Some(RowAction::Delete);
        ui.close_menu();
    }
    ui.separator();
    if ui.button(loc.tr("menu.properties", "Properties")).clicked() {
        shell::show_properties(full_path);
        ui.close_menu();
    }
    act
}

fn build_highlighted_job(
    text: &str,
    spans: &[(u16, u16)],
    p: ThemePalette,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let normal = egui::TextFormat {
        font_id: egui::FontId::proportional(13.0),
        color: p.text_primary,
        ..Default::default()
    };
    let highlight = egui::TextFormat {
        font_id: egui::FontId::proportional(13.0),
        color: p.text_primary,
        background: p.bg_match_pill,
        ..Default::default()
    };

    if spans.is_empty() {
        job.append(text, 0.0, normal);
        return job;
    }

    let mut cursor = 0usize;
    for &(s, e) in spans {
        let start = (s as usize).min(text.len());
        let end = (e as usize).min(text.len());
        if start < cursor
            || start >= end
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            continue;
        }
        if start > cursor {
            job.append(&text[cursor..start], 0.0, normal.clone());
        }
        job.append(&text[start..end], 0.0, highlight.clone());
        cursor = end;
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, normal);
    }
    job
}

fn format_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn worker_loop(
    rx: Receiver<WorkerReq>,
    tx: Sender<WorkerResp>,
    ctx: egui::Context,
    local_index: Option<Arc<SearchIndex>>,
) {
    let mut file_list_index: Option<Arc<SearchIndex>> = None;
    while let Ok(mut req) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            req = newer;
        }

        let active_local = file_list_index.as_ref().or(local_index.as_ref());

        let resp = match req {
            WorkerReq::Search {
                generation,
                effective_query,
                sort_field,
                sort_dir,
                fuzzy,
                modes,
                excludes,
                offset,
                limit,
            } => {
                if let Some(idx) = active_local {
                    let opts = QueryOptions {
                        sort_field: sort_field.into(),
                        sort_dir: sort_dir.into(),
                        fuzzy_mode: fuzzy,
                        modes: modes.into(),
                        excludes,
                        offset,
                        limit,
                    };
                    let out = execute_query(idx, &effective_query, &opts, None);
                    WorkerResp::Search {
                        generation,
                        effective_query,
                        sort_field,
                        sort_dir,
                        fuzzy,
                        modes,
                        offset,
                        total_indexed: out.total_indexed,
                        total_hits: out.total_hits,
                        elapsed_us: out.elapsed_us,
                        rows: out.rows.into_iter().map(IpcRow::from).collect(),
                        indexing: false,
                        error: None,
                    }
                } else {
                    let ipc_req = IpcRequest::Query {
                        query: effective_query.clone(),
                        sort_field,
                        sort_dir,
                        fuzzy,
                        modes,
                        excludes,
                        offset,
                        limit,
                    };
                    match connect_and_send(&ipc_req) {
                        Ok(IpcResponse::QueryResult {
                            total_indexed,
                            total_hits,
                            elapsed_us,
                            rows,
                            indexing,
                        }) => WorkerResp::Search {
                            generation,
                            effective_query,
                            sort_field,
                            sort_dir,
                            fuzzy,
                            modes,
                            offset,
                            total_indexed,
                            total_hits,
                            elapsed_us,
                            rows,
                            indexing,
                            error: None,
                        },
                        Ok(IpcResponse::Error(msg)) => WorkerResp::Search {
                            generation,
                            effective_query,
                            sort_field,
                            sort_dir,
                            fuzzy,
                            modes,
                            offset,
                            total_indexed: 0,
                            total_hits: 0,
                            elapsed_us: 0,
                            rows: Vec::new(),
                            indexing: false,
                            error: Some(msg),
                        },
                        Ok(_) => WorkerResp::Search {
                            generation,
                            effective_query,
                            sort_field,
                            sort_dir,
                            fuzzy,
                            modes,
                            offset,
                            total_indexed: 0,
                            total_hits: 0,
                            elapsed_us: 0,
                            rows: Vec::new(),
                            indexing: false,
                            error: Some("unexpected response".into()),
                        },
                        Err(e) => WorkerResp::Search {
                            generation,
                            effective_query,
                            sort_field,
                            sort_dir,
                            fuzzy,
                            modes,
                            offset,
                            total_indexed: 0,
                            total_hits: 0,
                            elapsed_us: 0,
                            rows: Vec::new(),
                            indexing: false,
                            error: Some(e.to_string()),
                        },
                    }
                }
            }
            WorkerReq::DiskUsage { parent_entry_id } => {
                if let Some(idx) = active_local {
                    let totals = compute_all_folder_totals(idx);
                    let du = query_disk_usage(idx, &totals, parent_entry_id, 500);
                    WorkerResp::DiskUsage {
                        current_entry_id: du.current_entry_id,
                        current_path: du.current_path,
                        parent_entry_id: du.parent_entry_id,
                        total_size: du.total_size,
                        elapsed_us: du.elapsed_us,
                        items: du.items.into_iter().map(IpcDiskUsageEntry::from).collect(),
                        error: None,
                    }
                } else {
                    match connect_and_send(&IpcRequest::DiskUsage {
                        parent_entry_id,
                        limit: 500,
                    }) {
                        Ok(IpcResponse::DiskUsage {
                            current_entry_id,
                            current_path,
                            parent_entry_id,
                            total_size,
                            elapsed_us,
                            items,
                        }) => WorkerResp::DiskUsage {
                            current_entry_id,
                            current_path,
                            parent_entry_id,
                            total_size,
                            elapsed_us,
                            items,
                            error: None,
                        },
                        Ok(IpcResponse::Error(e)) => WorkerResp::DiskUsage {
                            current_entry_id: None,
                            current_path: String::new(),
                            parent_entry_id: None,
                            total_size: 0,
                            elapsed_us: 0,
                            items: Vec::new(),
                            error: Some(e),
                        },
                        Err(e) => WorkerResp::DiskUsage {
                            current_entry_id: None,
                            current_path: String::new(),
                            parent_entry_id: None,
                            total_size: 0,
                            elapsed_us: 0,
                            items: Vec::new(),
                            error: Some(e.to_string()),
                        },
                        _ => WorkerResp::DiskUsage {
                            current_entry_id: None,
                            current_path: String::new(),
                            parent_entry_id: None,
                            total_size: 0,
                            elapsed_us: 0,
                            items: Vec::new(),
                            error: Some("unexpected response".into()),
                        },
                    }
                }
            }
            WorkerReq::Duplicates {
                query,
                excludes,
                mode,
                max_groups,
                max_hash_mb,
            } => {
                if let Some(idx) = active_local {
                    let out = find_duplicates(
                        idx,
                        &query,
                        &excludes,
                        mode.into(),
                        max_groups,
                        max_hash_mb,
                        None,
                    );
                    WorkerResp::Duplicates {
                        total_groups: out.total_groups,
                        total_wasted_bytes: out.total_wasted_bytes,
                        elapsed_us: out.elapsed_us,
                        groups: out.groups.into_iter().map(IpcDuplicateGroup::from).collect(),
                        error: None,
                    }
                } else {
                    match connect_and_send(&IpcRequest::FindDuplicates {
                        query,
                        excludes,
                        mode,
                        max_groups,
                        max_hash_mb,
                    }) {
                        Ok(IpcResponse::Duplicates {
                            total_groups,
                            total_wasted_bytes,
                            elapsed_us,
                            groups,
                        }) => WorkerResp::Duplicates {
                            total_groups,
                            total_wasted_bytes,
                            elapsed_us,
                            groups,
                            error: None,
                        },
                        Ok(IpcResponse::Error(e)) => WorkerResp::Duplicates {
                            total_groups: 0,
                            total_wasted_bytes: 0,
                            elapsed_us: 0,
                            groups: Vec::new(),
                            error: Some(e),
                        },
                        Err(e) => WorkerResp::Duplicates {
                            total_groups: 0,
                            total_wasted_bytes: 0,
                            elapsed_us: 0,
                            groups: Vec::new(),
                            error: Some(e.to_string()),
                        },
                        _ => WorkerResp::Duplicates {
                            total_groups: 0,
                            total_wasted_bytes: 0,
                            elapsed_us: 0,
                            groups: Vec::new(),
                            error: Some("unexpected response".into()),
                        },
                    }
                }
            }
            WorkerReq::GetIncludes => match connect_and_send(&IpcRequest::GetIncludes) {
                Ok(IpcResponse::Includes { paths, added_entries }) => WorkerResp::Includes {
                    paths,
                    added_entries,
                    error: None,
                },
                Ok(IpcResponse::Error(e)) => WorkerResp::Includes {
                    paths: Vec::new(),
                    added_entries: 0,
                    error: Some(e),
                },
                Err(e) => WorkerResp::Includes {
                    paths: Vec::new(),
                    added_entries: 0,
                    error: Some(e.to_string()),
                },
                _ => WorkerResp::Includes {
                    paths: Vec::new(),
                    added_entries: 0,
                    error: Some("unexpected response".into()),
                },
            },
            WorkerReq::SetIncludes { paths } => {
                match connect_and_send(&IpcRequest::SetIncludes { paths }) {
                    Ok(IpcResponse::Includes { paths, added_entries }) => WorkerResp::Includes {
                        paths,
                        added_entries,
                        error: None,
                    },
                    Ok(IpcResponse::Error(e)) => WorkerResp::Includes {
                        paths: Vec::new(),
                        added_entries: 0,
                        error: Some(e),
                    },
                    Err(e) => WorkerResp::Includes {
                        paths: Vec::new(),
                        added_entries: 0,
                        error: Some(e.to_string()),
                    },
                    _ => WorkerResp::Includes {
                        paths: Vec::new(),
                        added_entries: 0,
                        error: Some("unexpected response".into()),
                    },
                }
            }
            WorkerReq::GetContentRoots => match connect_and_send(&IpcRequest::GetContentRoots) {
                Ok(IpcResponse::ContentRoots {
                    paths,
                    indexed_files,
                }) => WorkerResp::ContentRoots {
                    paths,
                    indexed_files,
                    error: None,
                },
                Ok(IpcResponse::Error(e)) => WorkerResp::ContentRoots {
                    paths: Vec::new(),
                    indexed_files: 0,
                    error: Some(e),
                },
                Err(e) => WorkerResp::ContentRoots {
                    paths: Vec::new(),
                    indexed_files: 0,
                    error: Some(e.to_string()),
                },
                _ => WorkerResp::ContentRoots {
                    paths: Vec::new(),
                    indexed_files: 0,
                    error: Some("unexpected response".into()),
                },
            },
            WorkerReq::SetContentRoots { paths } => {
                match connect_and_send(&IpcRequest::SetContentRoots { paths }) {
                    Ok(IpcResponse::ContentRoots {
                        paths,
                        indexed_files,
                    }) => WorkerResp::ContentRoots {
                        paths,
                        indexed_files,
                        error: None,
                    },
                    Ok(IpcResponse::Error(e)) => WorkerResp::ContentRoots {
                        paths: Vec::new(),
                        indexed_files: 0,
                        error: Some(e),
                    },
                    Err(e) => WorkerResp::ContentRoots {
                        paths: Vec::new(),
                        indexed_files: 0,
                        error: Some(e.to_string()),
                    },
                    _ => WorkerResp::ContentRoots {
                        paths: Vec::new(),
                        indexed_files: 0,
                        error: Some("unexpected response".into()),
                    },
                }
            }
            WorkerReq::ExportQuery {
                effective_query,
                sort_field,
                sort_dir,
                fuzzy,
                modes,
                excludes,
                format,
                output_path,
            } => {
                let fmt = match format {
                    IpcExportFormat::Csv => ExportFormat::Csv,
                    IpcExportFormat::Efu => ExportFormat::Efu,
                    IpcExportFormat::Txt => ExportFormat::Txt,
                    IpcExportFormat::M3u8 => ExportFormat::M3u8,
                    IpcExportFormat::Json => ExportFormat::Json,
                };
                if let Some(idx) = active_local {
                    let out = execute_query(
                        idx,
                        &effective_query,
                        &QueryOptions {
                            sort_field: sort_field.into(),
                            sort_dir: sort_dir.into(),
                            fuzzy_mode: fuzzy,
                            modes: modes.into(),
                            excludes,
                            offset: 0,
                            limit: usize::MAX,
                        },
                        None,
                    );
                    let rows: Vec<IpcRow> = out.rows.into_iter().map(IpcRow::from).collect();
                    match export_rows_to_path(&output_path, fmt, &rows) {
                        Ok(exported_count) => WorkerResp::Exported {
                            exported_count,
                            elapsed_us: out.elapsed_us,
                            output_path,
                            error: None,
                        },
                        Err(e) => WorkerResp::Exported {
                            exported_count: 0,
                            elapsed_us: 0,
                            output_path,
                            error: Some(e),
                        },
                    }
                } else {
                    let t0 = Instant::now();
                    let mut collected: Vec<IpcRow> = Vec::new();
                    let mut offset = 0usize;
                    let mut err_msg: Option<String> = None;
                    const CHUNK: usize = 25_000;
                    loop {
                        match connect_and_send(&IpcRequest::ExportChunk {
                            query: effective_query.clone(),
                            sort_field,
                            sort_dir,
                            fuzzy,
                            modes,
                            excludes: excludes.clone(),
                            offset,
                            limit: CHUNK,
                        }) {
                            Ok(IpcResponse::QueryResult {
                                total_hits,
                                rows,
                                ..
                            }) => {
                                let got = rows.len();
                                collected.extend(rows);
                                offset += got;
                                if got < CHUNK || collected.len() >= total_hits {
                                    break;
                                }
                            }
                            Ok(IpcResponse::Error(e)) => {
                                err_msg = Some(e);
                                break;
                            }
                            Err(e) => {
                                err_msg = Some(e.to_string());
                                break;
                            }
                            _ => {
                                err_msg = Some("unexpected response".into());
                                break;
                            }
                        }
                    }
                    if let Some(e) = err_msg {
                        WorkerResp::Exported {
                            exported_count: 0,
                            elapsed_us: 0,
                            output_path,
                            error: Some(e),
                        }
                    } else {
                        match export_rows_to_path(&output_path, fmt, &collected) {
                            Ok(exported_count) => WorkerResp::Exported {
                                exported_count,
                                elapsed_us: t0.elapsed().as_micros() as u64,
                                output_path,
                                error: None,
                            },
                            Err(e) => WorkerResp::Exported {
                                exported_count: 0,
                                elapsed_us: 0,
                                output_path,
                                error: Some(e),
                            },
                        }
                    }
                }
            }
            WorkerReq::GetHttpConfig => match connect_and_send(&IpcRequest::GetHttpConfig) {
                Ok(IpcResponse::HttpConfig {
                    enabled,
                    bind_addr,
                    running,
                }) => WorkerResp::HttpConfig {
                    enabled,
                    bind_addr,
                    running,
                    error: None,
                },
                Ok(IpcResponse::Error(e)) => WorkerResp::HttpConfig {
                    enabled: false,
                    bind_addr: String::new(),
                    running: false,
                    error: Some(e),
                },
                Err(e) => WorkerResp::HttpConfig {
                    enabled: false,
                    bind_addr: String::new(),
                    running: false,
                    error: Some(e.to_string()),
                },
                _ => WorkerResp::HttpConfig {
                    enabled: false,
                    bind_addr: String::new(),
                    running: false,
                    error: Some("unexpected response".into()),
                },
            },
            WorkerReq::SetHttpConfig { enabled, bind_addr } => {
                match connect_and_send(&IpcRequest::SetHttpConfig { enabled, bind_addr }) {
                    Ok(IpcResponse::HttpConfig {
                        enabled,
                        bind_addr,
                        running,
                    }) => WorkerResp::HttpConfig {
                        enabled,
                        bind_addr,
                        running,
                        error: None,
                    },
                    Ok(IpcResponse::Error(e)) => WorkerResp::HttpConfig {
                        enabled: false,
                        bind_addr: String::new(),
                        running: false,
                        error: Some(e),
                    },
                    Err(e) => WorkerResp::HttpConfig {
                        enabled: false,
                        bind_addr: String::new(),
                        running: false,
                        error: Some(e.to_string()),
                    },
                    _ => WorkerResp::HttpConfig {
                        enabled: false,
                        bind_addr: String::new(),
                        running: false,
                        error: Some("unexpected response".into()),
                    },
                }
            }
            WorkerReq::GetEtpConfig => match connect_and_send(&IpcRequest::GetEtpConfig) {
                Ok(IpcResponse::EtpConfig {
                    enabled,
                    bind_addr,
                    running,
                }) => WorkerResp::EtpConfig {
                    enabled,
                    bind_addr,
                    running,
                    error: None,
                },
                Ok(IpcResponse::Error(e)) => WorkerResp::EtpConfig {
                    enabled: false,
                    bind_addr: String::new(),
                    running: false,
                    error: Some(e),
                },
                Err(e) => WorkerResp::EtpConfig {
                    enabled: false,
                    bind_addr: String::new(),
                    running: false,
                    error: Some(e.to_string()),
                },
                _ => WorkerResp::EtpConfig {
                    enabled: false,
                    bind_addr: String::new(),
                    running: false,
                    error: Some("unexpected response".into()),
                },
            },
            WorkerReq::SetEtpConfig { enabled, bind_addr } => {
                match connect_and_send(&IpcRequest::SetEtpConfig { enabled, bind_addr }) {
                    Ok(IpcResponse::EtpConfig {
                        enabled,
                        bind_addr,
                        running,
                    }) => WorkerResp::EtpConfig {
                        enabled,
                        bind_addr,
                        running,
                        error: None,
                    },
                    Ok(IpcResponse::Error(e)) => WorkerResp::EtpConfig {
                        enabled: false,
                        bind_addr: String::new(),
                        running: false,
                        error: Some(e),
                    },
                    Err(e) => WorkerResp::EtpConfig {
                        enabled: false,
                        bind_addr: String::new(),
                        running: false,
                        error: Some(e.to_string()),
                    },
                    _ => WorkerResp::EtpConfig {
                        enabled: false,
                        bind_addr: String::new(),
                        running: false,
                        error: Some("unexpected response".into()),
                    },
                }
            }
            WorkerReq::OpenFileList(path) => match efu::load_efu_index(PathBuf::from(&path).as_path()) {
                Ok(idx) => {
                    let entries = idx.live_count;
                    file_list_index = Some(Arc::new(idx));
                    WorkerResp::FileListStatus {
                        path: Some(path),
                        entries,
                        error: None,
                    }
                }
                Err(e) => WorkerResp::FileListStatus {
                    path: None,
                    entries: 0,
                    error: Some(e),
                },
            },
            WorkerReq::CloseFileList => {
                file_list_index = None;
                WorkerResp::FileListStatus {
                    path: None,
                    entries: 0,
                    error: None,
                }
            }
        };

        let _ = tx.send(resp);
        ctx.request_repaint();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn export_rows_to_path(
    path: &str,
    fmt: ExportFormat,
    rows: &[IpcRow],
) -> Result<usize, String> {
    use std::io::Write;
    let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    match fmt {
        ExportFormat::Csv => {
            writeln!(file, "Name,Path,Size,Modified,IsDir").map_err(|e| e.to_string())?;
            for r in rows {
                let full = join_parent_name(&r.parent_path, &r.name);
                writeln!(
                    file,
                    "\"{}\",\"{}\",{},{},{}",
                    r.name.replace('"', "\"\""),
                    full.replace('"', "\"\""),
                    r.size,
                    r.modified_unix,
                    r.is_dir
                )
                .map_err(|e| e.to_string())?;
            }
        }
        ExportFormat::Efu => {
            writeln!(file, "Filename,Size,Date Modified,Date Created,Attributes")
                .map_err(|e| e.to_string())?;
            for r in rows {
                let full = join_parent_name(&r.parent_path, &r.name);
                let attr = if r.is_dir { 16 } else { 32 };
                let ft = if r.modified_unix > 0 {
                    (r.modified_unix + 11_644_473_600) * 10_000_000
                } else {
                    0
                };
                writeln!(
                    file,
                    "\"{}\",{},{},{},{}",
                    full.replace('"', "\"\""),
                    r.size,
                    ft,
                    ft,
                    attr
                )
                .map_err(|e| e.to_string())?;
            }
        }
        ExportFormat::Txt => {
            for r in rows {
                writeln!(file, "{}", join_parent_name(&r.parent_path, &r.name))
                    .map_err(|e| e.to_string())?;
            }
        }
        ExportFormat::M3u8 => {
            writeln!(file, "#EXTM3U").map_err(|e| e.to_string())?;
            for r in rows {
                if !r.is_dir {
                    writeln!(file, "{}", join_parent_name(&r.parent_path, &r.name))
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        ExportFormat::Json => {
            writeln!(file, "[").map_err(|e| e.to_string())?;
            for (i, r) in rows.iter().enumerate() {
                let comma = if i + 1 < rows.len() { "," } else { "" };
                let full = join_parent_name(&r.parent_path, &r.name).replace('\\', "\\\\").replace('"', "\\\"");
                writeln!(
                    file,
                    "  {{\"path\":\"{}\",\"size\":{},\"modified\":{},\"is_dir\":{}}}{}",
                    full, r.size, r.modified_unix, r.is_dir, comma
                )
                .map_err(|e| e.to_string())?;
            }
            writeln!(file, "]").map_err(|e| e.to_string())?;
        }
    }
    Ok(rows.len())
}

fn compute_batch_rename_preview(batch: &BatchRenameState) -> Vec<String> {
    let re = if batch.use_regex && !batch.find.is_empty() {
        RegexBuilder::new(&batch.find).build().ok()
    } else {
        None
    };

    batch
        .items
        .iter()
        .enumerate()
        .map(|(i, (_, orig))| {
            let num = format!(
                "{:0width$}",
                batch.counter_start + i as u32,
                width = batch.counter_pad
            );
            let repl = batch.replace.replace("{n}", &num);
            let pref = batch.prefix.replace("{n}", &num);
            let suff = batch.suffix.replace("{n}", &num);

            let mut out = if let Some(ref r) = re {
                r.replace_all(orig, repl.as_str()).into_owned()
            } else if !batch.find.is_empty() {
                orig.replace(&batch.find, &repl)
            } else {
                orig.clone()
            };

            if !pref.is_empty() {
                out = format!("{pref}{out}");
            }
            if !suff.is_empty() {
                if let Some(dot) = out.rfind('.') {
                    if dot > 0 {
                        let (stem, ext) = out.split_at(dot);
                        out = format!("{stem}{suff}{ext}");
                    } else {
                        out.push_str(&suff);
                    }
                } else {
                    out.push_str(&suff);
                }
            }
            match batch.case_mode {
                RenameCaseMode::Keep => out,
                RenameCaseMode::Lower => out.to_lowercase(),
                RenameCaseMode::Upper => out.to_uppercase(),
            }
        })
        .collect()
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

fn install_ui_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let dir = crate::config::AppConfig::config_path()
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("ui_crash.log"), format!("{info}\n"));
    }));
}

fn main() -> eframe::Result<()> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    for arg in &raw_args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "Anything {}\nUsage: anything [--walk <PATH>] [--query <QUERY>] [--view search|disk|dupes] [--theme light|dark|classic]",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            "-V" | "--version" => {
                println!("anything {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => {}
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!(
            "anything {}: no graphical display detected (DISPLAY/WAYLAND_DISPLAY unset). Use anything-cli or pass --help.",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }

    let mut args = raw_args.into_iter();
    let mut walk_path: Option<PathBuf> = None;
    let mut initial_query: Option<String> = None;
    let mut initial_view = AppView::Search;
    let mut theme_override: Option<ThemeKind> = None;
    let mut new_window = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--new-window" => new_window = true,
            "--walk" => walk_path = args.next().map(PathBuf::from),
            "--query" => initial_query = args.next(),
            "--folder" => {
                if let Some(dir) = args.next() {
                    let clean = dir.trim_end_matches(['\\', '/']);
                    let scoped = if clean.len() == 2 && clean.ends_with(':') {
                        format!("path:\"{clean}\\\\\"")
                    } else if clean.is_empty() {
                        String::new()
                    } else {
                        format!("path:\"{clean}\"")
                    };
                    if !scoped.is_empty() {
                        initial_query = Some(scoped);
                    }
                }
            }
            "--theme" => theme_override = args.next().map(|s| ThemeKind::from_str_lossy(&s)),
            "--view" => {
                if let Some(v) = args.next() {
                    initial_view = match v.trim().to_ascii_lowercase().as_str() {
                        "disk" | "disk-usage" | "diskusage" => AppView::DiskUsage,
                        "dupes" | "duplicates" => AppView::Duplicates,
                        _ => AppView::Search,
                    };
                }
            }
            _ => {}
        }
    }

    install_ui_panic_hook();
    shell::set_app_user_model_id(APP_ID);

    let _single_instance = if new_window {
        None
    } else {
        let Some(guard) = acquire_single_instance() else {
            return Ok(());
        };
        Some(guard)
    };

    let local_index = walk_path.and_then(|p| {
        let mut idx = SearchIndex::with_capacity(64_000);
        anything_fs::index_directory_walk(&mut idx, &p).ok()?;
        Some(Arc::new(idx))
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 740.0])
            .with_min_inner_size([680.0, 420.0])
            .with_icon(Arc::new(app_icon_data()))
            .with_title("Anything"),
        ..Default::default()
    };

    let launch = LaunchOptions {
        initial_query,
        initial_view,
        theme_override,
    };

    eframe::run_native(
        "Anything",
        options,
        Box::new(move |cc| Ok(Box::new(SearchApp::new(cc, local_index, launch)))),
    )
}
