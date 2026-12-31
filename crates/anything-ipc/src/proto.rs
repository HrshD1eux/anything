use serde::{Deserialize, Serialize};
use anything_query::{
    DiskUsageEntry, DupeMode, DuplicateGroup, DuplicateItem, ResultRow, SearchModes, SortDir,
    SortField,
};

pub const PIPE_NAME: &str = r"\\.\pipe\anything";
pub const IPC_PROTOCOL_VERSION: u32 = 7;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IpcSearchModes {
    pub match_case: bool,
    pub match_path: bool,
    pub whole_word: bool,
    pub regex_mode: bool,
}

impl From<IpcSearchModes> for SearchModes {
    fn from(v: IpcSearchModes) -> Self {
        Self {
            match_case: v.match_case,
            match_path: v.match_path,
            whole_word: v.whole_word,
            regex_mode: v.regex_mode,
        }
    }
}

impl From<SearchModes> for IpcSearchModes {
    fn from(v: SearchModes) -> Self {
        Self {
            match_case: v.match_case,
            match_path: v.match_path,
            whole_word: v.whole_word,
            regex_mode: v.regex_mode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IpcDupeMode {
    SameSizeAndName,
    SameSizeOnly,
    FuzzyName,
    SimilarImages,
    AudioTags,
    ExactBlake3,
}

impl Default for IpcDupeMode {
    fn default() -> Self {
        Self::SameSizeAndName
    }
}

impl From<IpcDupeMode> for DupeMode {
    fn from(v: IpcDupeMode) -> Self {
        match v {
            IpcDupeMode::SameSizeAndName => DupeMode::SameSizeAndName,
            IpcDupeMode::SameSizeOnly => DupeMode::SameSizeOnly,
            IpcDupeMode::FuzzyName => DupeMode::FuzzyName,
            IpcDupeMode::SimilarImages => DupeMode::SimilarImages,
            IpcDupeMode::AudioTags => DupeMode::AudioTags,
            IpcDupeMode::ExactBlake3 => DupeMode::ExactBlake3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IpcSortField {
    Name,
    Path,
    Size,
    Modified,
}

impl From<IpcSortField> for SortField {
    fn from(v: IpcSortField) -> Self {
        match v {
            IpcSortField::Name => SortField::Name,
            IpcSortField::Path => SortField::Path,
            IpcSortField::Size => SortField::Size,
            IpcSortField::Modified => SortField::Modified,
        }
    }
}

impl From<SortField> for IpcSortField {
    fn from(v: SortField) -> Self {
        match v {
            SortField::Name => IpcSortField::Name,
            SortField::Path => IpcSortField::Path,
            SortField::Size => IpcSortField::Size,
            SortField::Modified => IpcSortField::Modified,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IpcSortDir {
    Asc,
    Desc,
}

impl From<IpcSortDir> for SortDir {
    fn from(v: IpcSortDir) -> Self {
        match v {
            IpcSortDir::Asc => SortDir::Asc,
            IpcSortDir::Desc => SortDir::Desc,
        }
    }
}

impl From<SortDir> for IpcSortDir {
    fn from(v: SortDir) -> Self {
        match v {
            SortDir::Asc => IpcSortDir::Asc,
            SortDir::Desc => IpcSortDir::Desc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IpcExportFormat {
    Csv,
    Efu,
    Txt,
    M3u8,
    Json,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcRequest {
    Query {
        query: String,
        sort_field: IpcSortField,
        sort_dir: IpcSortDir,
        fuzzy: bool,
        modes: IpcSearchModes,
        excludes: Vec<String>,
        offset: usize,
        limit: usize,
    },
    ExportChunk {
        query: String,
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
        limit: usize,
    },
    FindDuplicates {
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
    TrimMemory,
    Shutdown,
    Status,
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcRow {
    pub entry_id: u32,
    pub name: String,
    pub parent_path: String,
    pub size: u64,
    pub modified_unix: i64,
    pub is_dir: bool,
    pub flags: u8,
    pub highlight_spans: Vec<(u16, u16)>,
}

impl From<ResultRow> for IpcRow {
    fn from(r: ResultRow) -> Self {
        Self {
            entry_id: r.entry_id,
            name: r.name,
            parent_path: r.parent_path,
            size: r.size,
            modified_unix: r.modified_unix,
            is_dir: r.is_dir,
            flags: r.flags,
            highlight_spans: r.highlight_spans,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcDiskUsageEntry {
    pub entry_id: u32,
    pub name: String,
    pub full_path: String,
    pub size: u64,
    pub item_count: u32,
    pub is_dir: bool,
    pub is_volume_root: bool,
    pub volume_total_bytes: u64,
    pub volume_free_bytes: u64,
}

impl From<DiskUsageEntry> for IpcDiskUsageEntry {
    fn from(e: DiskUsageEntry) -> Self {
        Self {
            entry_id: e.entry_id,
            name: e.name,
            full_path: e.full_path,
            size: e.size,
            item_count: e.item_count,
            is_dir: e.is_dir,
            is_volume_root: e.is_volume_root,
            volume_total_bytes: e.volume_total_bytes,
            volume_free_bytes: e.volume_free_bytes,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcDuplicateItem {
    pub entry_id: u32,
    pub name: String,
    pub parent_path: String,
    pub modified_unix: i64,
}

impl From<DuplicateItem> for IpcDuplicateItem {
    fn from(i: DuplicateItem) -> Self {
        Self {
            entry_id: i.entry_id,
            name: i.name,
            parent_path: i.parent_path,
            modified_unix: i.modified_unix,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcDuplicateGroup {
    pub size: u64,
    pub wasted_bytes: u64,
    pub hash_hex: Option<String>,
    pub items: Vec<IpcDuplicateItem>,
}

impl From<DuplicateGroup> for IpcDuplicateGroup {
    fn from(g: DuplicateGroup) -> Self {
        Self {
            size: g.size,
            wasted_bytes: g.wasted_bytes,
            hash_hex: g.hash_hex,
            items: g.items.into_iter().map(IpcDuplicateItem::from).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    QueryResult {
        total_indexed: usize,
        total_hits: usize,
        elapsed_us: u64,
        rows: Vec<IpcRow>,
        indexing: bool,
    },
    DiskUsage {
        current_entry_id: Option<u32>,
        current_path: String,
        parent_entry_id: Option<u32>,
        total_size: u64,
        elapsed_us: u64,
        items: Vec<IpcDiskUsageEntry>,
    },
    Duplicates {
        total_groups: usize,
        total_wasted_bytes: u64,
        elapsed_us: u64,
        groups: Vec<IpcDuplicateGroup>,
    },
    Status {
        total_indexed: usize,
        volumes: Vec<String>,
        indexing: bool,
        memory_mb: f64,
        revision: u64,
    },
    Includes {
        paths: Vec<String>,
        added_entries: usize,
    },
    ContentRoots {
        paths: Vec<String>,
        indexed_files: usize,
    },
    Exported {
        exported_count: usize,
        elapsed_us: u64,
        output_path: String,
    },
    HttpConfig {
        enabled: bool,
        bind_addr: String,
        running: bool,
    },
    EtpConfig {
        enabled: bool,
        bind_addr: String,
        running: bool,
    },
    MemoryTrimmed,
    ShuttingDown,
    Pong,
    Error(String),
}
