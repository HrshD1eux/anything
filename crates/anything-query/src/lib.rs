pub mod analysis;
pub mod audio_tags;
pub mod content_index;
pub mod exec;
pub mod parser;

pub use analysis::{
    collect_duplicate_size_candidates, compute_all_folder_totals, finalize_duplicates,
    find_duplicates, query_disk_usage, CachedFolderTotals, DiskUsageEntry, DiskUsageOutput,
    DupeCandidate, DupeMode, DuplicateGroup, DuplicateItem, DuplicateOutput,
};
pub use content_index::ScopedContentIndex;
pub use exec::{
    execute_query, execute_query_ids, execute_query_ids_narrowed,
    execute_query_ids_narrowed_with_superset, execute_query_ids_with_lock,
    execute_query_ids_with_lock_and_content, execute_query_ids_with_lock_and_narrow,
    execute_query_ids_with_lock_cap, execute_query_ids_with_lock_cap_and_content,
    execute_query_ids_with_modes, get_or_build_name_order, is_cloud_placeholder, materialize_rows,
    warm_empty_caches, CachedQueryIds, QueryOptions, QueryOutput, ResultRow, SortDir, SortField,
    MAX_DISPLAY_HITS,
};
pub use parser::{parse_query, parse_query_with_options, QueryExpr, SearchModes};
