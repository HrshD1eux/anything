mod http_server;

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Parser;
use parking_lot::{Mutex, RwLock};
use anything_core::{load_snapshot, save_snapshot, SearchIndex};
use anything_ipc::pipe::{serve_single_connection, PipeHandle};
use anything_ipc::{
    IpcDiskUsageEntry, IpcDuplicateGroup, IpcExportFormat, IpcRequest, IpcResponse, IpcRow,
    IpcSearchModes, PipeServer,
};
#[cfg(windows)]
use anything_fs::usn::spawn_usn_watcher;
#[cfg(windows)]
use anything_fs::volume::query_usn_journal;
use anything_fs::{
    enumerate_non_ntfs_fixed_roots, enumerate_ntfs_volumes, index_directory_walk_with_id,
    index_ntfs_volume, is_elevated, spawn_directory_watcher,
};
use anything_query::{
    collect_duplicate_size_candidates, compute_all_folder_totals, execute_query_ids_with_lock,
    execute_query_ids_with_lock_cap, finalize_duplicates, materialize_rows, query_disk_usage,
    CachedFolderTotals, CachedQueryIds, DupeMode, SortDir, SortField,
};
use tracing::{error, info, warn};
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::CloseHandle;
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
#[cfg(windows)]
use windows_service::{
    define_windows_service,
    service::{
        ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};

#[cfg(windows)]
const SERVICE_NAME: &str = "AnythingService";
const IPC_WORKER_COUNT: usize = 8;
const IPC_QUEUE_CAPACITY: usize = 128;
const SNAPSHOT_INTERVAL_SECS: u64 = 300;

#[derive(Parser, Debug, Clone)]
#[command(name = "anything-service", version, about = "Anything indexing daemon")]
struct Args {
    /// Run in foreground console mode instead of Windows Service Control Manager.
    #[arg(long)]
    console: bool,
    /// Install and start AnythingService in Windows Service Control Manager (requires Admin).
    #[arg(long)]
    install: bool,
    /// Stop and uninstall AnythingService from Windows Service Control Manager (requires Admin).
    #[arg(long)]
    uninstall: bool,
    /// Index a specific directory without elevation (testing / non-NTFS mode).
    #[arg(long)]
    walk: Option<PathBuf>,
    /// Additional non-NTFS or network directories to include alongside fixed drives.
    #[arg(long = "include")]
    includes: Vec<PathBuf>,
    /// Override snapshot file location.
    #[arg(long)]
    snapshot: Option<PathBuf>,
    /// Start built-in HTTP/JSON web search server on host:port (e.g. 127.0.0.1:8088).
    #[arg(long)]
    http: Option<String>,
}

#[cfg(windows)]
define_windows_service!(ffi_service_main, windows_service_main);

#[cfg(windows)]
fn windows_service_main(_arguments: Vec<std::ffi::OsString>) {
    if let Err(e) = run_service_mode() {
        error!(error = %e, "service failed");
    }
}

fn main() -> Result<()> {
    install_panic_hook("service_crash.log");
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    #[cfg(windows)]
    {
        if args.install {
            return install_service();
        }
        if args.uninstall {
            return uninstall_service();
        }
        if args.console || args.walk.is_some() {
            let stop = Arc::new(AtomicBool::new(false));
            run_daemon(args.walk, args.includes, args.snapshot, args.http, stop)
        } else {
            service_dispatcher::start(SERVICE_NAME, ffi_service_main).map_err(|e| {
                anyhow::anyhow!(
                    "failed to start as Windows Service ({e}); run with `--console`, `--install`, or `--walk <path>`"
                )
            })
        }
    }
    #[cfg(not(windows))]
    {
        if args.install || args.uninstall {
            anyhow::bail!("--install / --uninstall are Windows Service commands; run `anything-service --console` on macOS/Linux.");
        }
        if args.console || args.walk.is_some() {
            let stop = Arc::new(AtomicBool::new(false));
            run_daemon(args.walk, args.includes, args.snapshot, args.http, stop)
        } else {
            println!("Anything indexing daemon. Run with `--console` or `--walk <path>` (see `--help`).");
            Ok(())
        }
    }
}

#[cfg(windows)]
fn install_service() -> Result<()> {
    if !is_elevated() {
        anyhow::bail!("installing Windows service requires Administrator privileges");
    }
    let exe_path = std::env::current_exe()?;
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )?;
    let info = ServiceInfo {
        name: std::ffi::OsString::from(SERVICE_NAME),
        display_name: std::ffi::OsString::from("Anything Indexing Service"),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe_path,
        launch_arguments: Vec::new(),
        dependencies: Vec::new(),
        account_name: None,
        account_password: None,
    };
    let service = manager.create_service(
        &info,
        ServiceAccess::CHANGE_CONFIG | ServiceAccess::START,
    )?;
    let _ = service.set_description(
        "Maintains a real-time NTFS MFT and USN Change Journal index for Anything.",
    );
    service.start(&[] as &[&str])?;
    println!("Installed and started {SERVICE_NAME}");
    Ok(())
}

#[cfg(windows)]
fn uninstall_service() -> Result<()> {
    if !is_elevated() {
        anyhow::bail!("uninstalling Windows service requires Administrator privileges");
    }
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(
        SERVICE_NAME,
        ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
    )?;
    let _ = service.stop();
    service.delete()?;
    println!("Stopped and uninstalled {SERVICE_NAME}");
    Ok(())
}

#[cfg(windows)]
fn run_service_mode() -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_handler = Arc::clone(&stop);

    let status_handle =
        service_control_handler::register(SERVICE_NAME, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                stop_handler.store(true, Ordering::SeqCst);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        })?;

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    let res = run_daemon(None, Vec::new(), None, None, stop);

    let _ = status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(if res.is_ok() { 0 } else { 1 }),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    });

    res
}

fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            PathBuf::from(local).join("Anything")
        } else {
            PathBuf::from(r"C:\ProgramData\Anything")
        }
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/tmp"))
            .join("Library")
            .join("Application Support")
            .join("Anything")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
            .unwrap_or_else(|_| PathBuf::from("/tmp"))
            .join("anything")
    }
}

fn default_snapshot_path() -> PathBuf {
    default_data_dir().join("index.bin")
}

fn default_includes_path() -> PathBuf {
    default_data_dir().join("includes.txt")
}

fn load_saved_includes(path: &PathBuf) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('#') && !out.contains(&trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn save_saved_includes(path: &PathBuf, list: &[String]) {
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let body = list.join("\n");
    let _ = std::fs::write(path, body);
}

#[derive(Clone, PartialEq, Eq)]
struct CacheKey {
    query: String,
    sort_field: SortField,
    sort_dir: SortDir,
    fuzzy: bool,
    modes: IpcSearchModes,
    excludes: Vec<String>,
    revision: u64,
}

struct CachedQueryEntry {
    key: CacheKey,
    data: Arc<CachedQueryIds>,
}

struct HttpServerState {
    enabled: bool,
    bind_addr: String,
    handle: Option<http_server::HttpServerHandle>,
}

struct IncludedWatch {
    path: String,
    norm_key: String,
    vol_id: u16,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

struct DaemonState {
    index: Arc<RwLock<SearchIndex>>,
    indexing: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    includes_path: PathBuf,
    custom_includes: Mutex<Vec<IncludedWatch>>,
    query_cache: Mutex<Option<CachedQueryEntry>>,
    totals_cache: Mutex<Option<CachedFolderTotals>>,
    http_server: Mutex<HttpServerState>,
    active_cancel: Mutex<Option<Arc<AtomicBool>>>,
    active_dupe_cancel: Mutex<Option<Arc<AtomicBool>>>,
}

fn run_daemon(
    walk_root: Option<PathBuf>,
    includes: Vec<PathBuf>,
    snapshot_override: Option<PathBuf>,
    http_bind: Option<String>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let snapshot_path = snapshot_override.unwrap_or_else(default_snapshot_path);
    let includes_path = default_includes_path();
    let index = Arc::new(RwLock::new(SearchIndex::with_capacity(250_000)));
    let indexing_flag = Arc::new(AtomicBool::new(true));

    let initial_bind = http_bind
        .as_deref()
        .unwrap_or("127.0.0.1:8088")
        .to_string();
    let initial_http_handle = if let Some(ref addr) = http_bind {
        match http_server::spawn_http_server(Arc::clone(&index), addr.clone()) {
            Ok(h) => Some(h),
            Err(e) => {
                warn!(addr = %addr, error = %e, "failed to bind HTTP server");
                None
            }
        }
    } else {
        None
    };

    let state = Arc::new(DaemonState {
        index: Arc::clone(&index),
        indexing: Arc::clone(&indexing_flag),
        stop: Arc::clone(&stop),
        includes_path: includes_path.clone(),
        custom_includes: Mutex::new(Vec::new()),
        query_cache: Mutex::new(None),
        totals_cache: Mutex::new(None),
        http_server: Mutex::new(HttpServerState {
            enabled: initial_http_handle.is_some(),
            bind_addr: initial_bind,
            handle: initial_http_handle,
        }),
        active_cancel: Mutex::new(None),
        active_dupe_cancel: Mutex::new(None),
    });

    // Bounded worker pool for IPC requests (prevents unbounded OS thread spawning).
    let (conn_tx, conn_rx) = mpsc::sync_channel::<PipeHandle>(IPC_QUEUE_CAPACITY);
    let conn_rx = Arc::new(Mutex::new(conn_rx));
    let mut worker_handles = Vec::with_capacity(IPC_WORKER_COUNT);
    for i in 0..IPC_WORKER_COUNT {
        let rx = Arc::clone(&conn_rx);
        let st = Arc::clone(&state);
        worker_handles.push(
            std::thread::Builder::new()
                .name(format!("ipc-worker-{i}"))
                .spawn(move || loop {
                    let handle = {
                        let guard = rx.lock();
                        guard.recv()
                    };
                    match handle {
                        Ok(h) => serve_single_connection(h, |req| handle_request(&st, req)),
                        Err(_) => break,
                    }
                })?,
        );
    }

    let ipc_stop = Arc::clone(&stop);
    let acceptor_handle = std::thread::Builder::new()
        .name("ipc-acceptor".into())
        .spawn(move || {
            let server = PipeServer::new();
            while !ipc_stop.load(Ordering::Relaxed) {
                match server.accept_next(&ipc_stop) {
                    Ok(Some(handle)) => {
                        if conn_tx.try_send(handle).is_err() {
                            warn!("IPC queue full; dropping excess connection");
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        warn!(error = %e, "pipe accept error");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        })?;

    let mut watcher_handles = Vec::new();
    let mut watched_walk_dirs: Vec<(u16, PathBuf)> = Vec::new();
    let saved_includes = load_saved_includes(&includes_path);

    if let Some(root) = walk_root {
        info!(path = %root.display(), "indexing directory via walker");
        let mut guard = index.write();
        let (stats, vid) = index_directory_walk_with_id(&mut guard, &root)?;
        info!(entries = stats.entries, elapsed_ms = stats.elapsed_ms, "walk complete");
        watched_walk_dirs.push((vid, root));
        indexing_flag.store(false, Ordering::SeqCst);
    } else if cfg!(windows) && !is_elevated() {
        indexing_flag.store(false, Ordering::SeqCst);
        stop.store(true, Ordering::SeqCst);
        if let Some(h) = state.http_server.lock().handle.take() {
        h.stop_and_join();
    }
    let _ = acceptor_handle.join();
        anyhow::bail!(
            "anything-service requires Administrator privileges for raw NTFS MFT/USN access (or pass --walk <dir> for unprivileged indexing)"
        );
    } else {
        let ntfs_volumes = enumerate_ntfs_volumes();
        let non_ntfs_roots = enumerate_non_ntfs_fixed_roots();
        let mut loaded_valid = false;

        if !ntfs_volumes.is_empty() && snapshot_path.exists() {
            if let Ok(loaded) = load_snapshot(&snapshot_path) {
                if snapshot_matches_journals(&loaded, &ntfs_volumes) {
                    info!(entries = loaded.live_count, "loaded valid snapshot");
                    *index.write() = loaded;
                    loaded_valid = true;
                } else {
                    info!("snapshot USN journal mismatch; performing full MFT scan");
                }
            }
        }

        if !loaded_valid {
            let mut fresh = SearchIndex::with_capacity(1_000_000);
            for vol in &ntfs_volumes {
                match index_ntfs_volume(&mut fresh, vol) {
                    Ok(stats) => {
                        info!(
                            volume = %stats.volume,
                            entries = stats.entries,
                            elapsed_ms = stats.elapsed_ms,
                            raw_mft = stats.used_raw_mft,
                            "NTFS volume indexed"
                        );
                    }
                    Err(e) => error!(volume = %vol.root_label, error = %e, "volume scan failed"),
                }
            }
            for root in non_ntfs_roots {
                match index_directory_walk_with_id(&mut fresh, &root) {
                    Ok((stats, vid)) => {
                        info!(path = %stats.volume, entries = stats.entries, "non-NTFS root indexed");
                        watched_walk_dirs.push((vid, root));
                    }
                    Err(e) => warn!(path = %root.display(), error = %e, "walk failed"),
                }
            }
            *index.write() = fresh;
            if let Err(e) = save_snapshot(&index.read(), &snapshot_path) {
                warn!(error = %e, "failed to save initial snapshot");
            }
        }

        let mut all_includes: Vec<PathBuf> = saved_includes.into_iter().map(PathBuf::from).collect();
        for cli_inc in includes {
            if !all_includes.iter().any(|p| p == &cli_inc) {
                all_includes.push(cli_inc);
            }
        }
        if !all_includes.is_empty() {
            let inc_strs: Vec<String> = all_includes
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let _ = apply_custom_includes(&state, inc_strs, false);
        }

        indexing_flag.store(false, Ordering::SeqCst);

        #[cfg(windows)]
        {
            let vol_entries: Vec<(u16, String)> = {
                let idx = index.read();
                idx.volumes
                    .iter()
                    .filter(|v| v.is_ntfs)
                    .map(|v| (v.id, v.root_label.clone()))
                    .collect()
            };
            for vol in ntfs_volumes {
                if let Some((vid, _)) = vol_entries.iter().find(|(_, lbl)| *lbl == vol.root_label) {
                    watcher_handles.push(spawn_usn_watcher(
                        Arc::clone(&index),
                        vol,
                        *vid,
                        Arc::clone(&stop),
                    ));
                }
            }
        }
        #[cfg(not(windows))]
        let _ = ntfs_volumes;
    }

    for (vid, dir) in watched_walk_dirs {
        watcher_handles.push(spawn_directory_watcher(
            Arc::clone(&index),
            vid,
            dir,
            Arc::clone(&stop),
        ));
    }

    info!("Anything daemon ready");
    let mut last_saved_rev = index.read().revision;
    let mut ticks_since_save = 0u64;

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        ticks_since_save += 1;
        if ticks_since_save >= SNAPSHOT_INTERVAL_SECS * 4 {
            ticks_since_save = 0;
            let cur_rev = index.read().revision;
            if cur_rev != last_saved_rev {
                if let Err(e) = save_snapshot(&index.read(), &snapshot_path) {
                    warn!(error = %e, "periodic snapshot save failed");
                } else {
                    last_saved_rev = cur_rev;
                }
            }
        }
    }

    if let Some(c) = state.active_cancel.lock().take() {
        c.store(true, Ordering::Relaxed);
    }
    if let Some(c) = state.active_dupe_cancel.lock().take() {
        c.store(true, Ordering::Relaxed);
    }
    for mut inc in state.custom_includes.lock().drain(..) {
        inc.stop.store(true, Ordering::Relaxed);
        if let Some(h) = inc.handle.take() {
            let _ = h.join();
        }
    }
    if let Some(h) = state.http_server.lock().handle.take() {
        h.stop_and_join();
    }
    let _ = acceptor_handle.join();
    drop(worker_handles);
    for h in watcher_handles {
        let _ = h.join();
    }
    let _ = save_snapshot(&index.read(), &snapshot_path);
    Ok(())
}

fn apply_custom_includes(
    state: &Arc<DaemonState>,
    requested: Vec<String>,
    persist: bool,
) -> (Vec<String>, usize) {
    let mut cleaned: Vec<(String, String)> = Vec::new();
    for raw in requested {
        let trimmed = if raw.trim() == "/" {
            "/"
        } else {
            raw.trim().trim_end_matches(['\\', '/'])
        };
        if trimmed.is_empty() {
            continue;
        }
        let norm = trimmed.to_ascii_lowercase();
        if !cleaned.iter().any(|(_, k)| k == &norm) {
            cleaned.push((trimmed.to_string(), norm));
        }
    }

    let mut watches = state.custom_includes.lock();
    let mut i = 0usize;
    while i < watches.len() {
        let keep = cleaned.iter().any(|(_, k)| k == &watches[i].norm_key);
        if !keep {
            let mut removed = watches.remove(i);
            removed.stop.store(true, Ordering::Relaxed);
            if let Some(h) = removed.handle.take() {
                let _ = h.join();
            }
            state.index.write().clear_volume(removed.vol_id);
        } else {
            i += 1;
        }
    }

    let mut added_entries = 0usize;
    for (path_str, norm_key) in &cleaned {
        if state.stop.load(Ordering::Relaxed) {
            break;
        }
        if watches.iter().any(|w| &w.norm_key == norm_key) {
            continue;
        }
        let pb = PathBuf::from(path_str);
        if !pb.exists() {
            continue;
        }
        // Hold write lock only during the folder walk on a fresh volume ID.
        let walk_res = {
            let mut idx = state.index.write();
            index_directory_walk_with_id(&mut idx, &pb)
        };
        match walk_res {
            Ok((stats, vid)) => {
                added_entries += stats.entries;
                let wstop = Arc::new(AtomicBool::new(false));
                let h = spawn_directory_watcher(
                    Arc::clone(&state.index),
                    vid,
                    pb,
                    Arc::clone(&wstop),
                );
                watches.push(IncludedWatch {
                    path: path_str.clone(),
                    norm_key: norm_key.clone(),
                    vol_id: vid,
                    stop: wstop,
                    handle: Some(h),
                });
            }
            Err(e) => warn!(path = %path_str, error = %e, "include walk failed"),
        }
    }

    let active_paths: Vec<String> = watches.iter().map(|w| w.path.clone()).collect();
    if persist {
        save_saved_includes(&state.includes_path, &active_paths);
    }
    (active_paths, added_entries)
}

fn install_panic_hook(filename: &str) {
    let fname = filename.to_string();
    std::panic::set_hook(Box::new(move |info| {
        let dir = default_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(&fname), format!("{info}\n"));
    }));
}

#[cfg(not(windows))]
fn snapshot_matches_journals(_loaded: &SearchIndex, _volumes: &[anything_fs::NtfsVolumeHandle]) -> bool {
    false
}

#[cfg(windows)]
fn snapshot_matches_journals(loaded: &SearchIndex, volumes: &[anything_fs::NtfsVolumeHandle]) -> bool {
    let loaded_ntfs: Vec<_> = loaded.volumes.iter().filter(|v| v.is_ntfs).collect();
    if loaded_ntfs.len() != volumes.len() {
        return false;
    }
    for (saved, live) in loaded_ntfs.iter().zip(volumes.iter()) {
        if saved.root_label != live.root_label || saved.journal_id == 0 {
            return false;
        }
        let wide: Vec<u16> = live
            .device_path
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                0x8000_0000,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        let Ok(h) = handle else {
            return false;
        };
        let current = query_usn_journal(h);
        unsafe {
            let _ = CloseHandle(h);
        }
        match current {
            Some((jid, _)) if jid == saved.journal_id => {}
            _ => return false,
        }
    }
    true
}

fn handle_request(state: &Arc<DaemonState>, req: IpcRequest) -> IpcResponse {
    let is_indexing = state.indexing.load(Ordering::Relaxed);
    match req {
        IpcRequest::Ping => IpcResponse::Pong,
        IpcRequest::Status => {
            let idx = state.index.read();
            IpcResponse::Status {
                total_indexed: idx.live_count,
                volumes: idx.volumes.iter().map(|v| v.root_label.clone()).collect(),
                indexing: is_indexing,
                memory_mb: idx.estimated_bytes() as f64 / (1024.0 * 1024.0),
                revision: idx.revision,
            }
        }
        IpcRequest::GetIncludes => {
            let paths = state
                .custom_includes
                .lock()
                .iter()
                .map(|w| w.path.clone())
                .collect();
            IpcResponse::Includes {
                paths,
                added_entries: 0,
            }
        }
        IpcRequest::SetIncludes { paths } => {
            let (active, added) = apply_custom_includes(state, paths, true);
            IpcResponse::Includes {
                paths: active,
                added_entries: added,
            }
        }
        IpcRequest::Query {
            query,
            sort_field,
            sort_dir,
            fuzzy,
            modes,
            excludes,
            offset,
            limit,
        } => {
            let sf: SortField = sort_field.into();
            let sd: SortDir = sort_dir.into();
            let clamped_limit = limit.min(2000);

            let rev_before = state.index.read().revision;
            let key = CacheKey {
                query: query.clone(),
                sort_field: sf,
                sort_dir: sd,
                fuzzy,
                modes,
                excludes: excludes.clone(),
                revision: rev_before,
            };

            let cached_hit = {
                let guard = state.query_cache.lock();
                guard
                    .as_ref()
                    .filter(|entry| entry.key == key)
                    .map(|entry| Arc::clone(&entry.data))
            };

            let cached = if let Some(hit) = cached_hit {
                hit
            } else {
                let my_cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut active = state.active_cancel.lock();
                    if let Some(prev) = active.replace(Arc::clone(&my_cancel)) {
                        prev.store(true, Ordering::Relaxed);
                    }
                }

                let Some(fresh) = execute_query_ids_with_lock(
                    &state.index,
                    &query,
                    sf,
                    sd,
                    fuzzy,
                    modes.into(),
                    &excludes,
                    Some(&my_cancel),
                ) else {
                    let live_cnt = state.index.read().live_count;
                    return IpcResponse::QueryResult {
                        total_indexed: live_cnt,
                        total_hits: 0,
                        elapsed_us: 0,
                        rows: Vec::new(),
                        indexing: is_indexing,
                    };
                };

                let arc_fresh = Arc::new(fresh);
                *state.query_cache.lock() = Some(CachedQueryEntry {
                    key,
                    data: Arc::clone(&arc_fresh),
                });
                arc_fresh
            };

            let idx = state.index.read();
            let rows = materialize_rows(&idx, &cached, offset, clamped_limit);
            IpcResponse::QueryResult {
                total_indexed: cached.total_indexed,
                total_hits: cached.total_hits,
                elapsed_us: cached.elapsed_us,
                rows: rows.into_iter().map(IpcRow::from).collect(),
                indexing: is_indexing,
            }
        }
        IpcRequest::ExportQuery {
            query,
            sort_field,
            sort_dir,
            fuzzy,
            modes,
            excludes,
            format,
            output_path,
        } => {
            let t0 = Instant::now();
            let Some(all) = execute_query_ids_with_lock_cap(
                &state.index,
                &query,
                sort_field.into(),
                sort_dir.into(),
                fuzzy,
                modes.into(),
                &excludes,
                usize::MAX,
                None,
            ) else {
                return IpcResponse::Error("Export cancelled".into());
            };
            let idx = state.index.read();
            match write_streaming_export(&idx, &all.matched_ids, format, &output_path) {
                Ok(exported_count) => IpcResponse::Exported {
                    exported_count,
                    elapsed_us: t0.elapsed().as_micros() as u64,
                    output_path,
                },
                Err(e) => IpcResponse::Error(format!("Export failed: {e}")),
            }
        }
        IpcRequest::GetHttpConfig => {
            let guard = state.http_server.lock();
            IpcResponse::HttpConfig {
                enabled: guard.enabled,
                bind_addr: guard.bind_addr.clone(),
                running: guard.handle.is_some(),
            }
        }
        IpcRequest::SetHttpConfig { enabled, bind_addr } => {
            let mut guard = state.http_server.lock();
            if let Some(old) = guard.handle.take() {
                old.stop_and_join();
            }
            let addr = if bind_addr.trim().is_empty() {
                "127.0.0.1:8088".to_string()
            } else {
                bind_addr.trim().to_string()
            };
            if enabled && !http_server::is_loopback_bind(&addr) {
                guard.enabled = false;
                return IpcResponse::Error(
                    "UI toggles only allow loopback HTTP binds (127.0.0.1:8088 / localhost:8088). Use CLI --http for custom addresses.".into(),
                );
            }
            guard.bind_addr = addr.clone();
            guard.enabled = enabled;
            if enabled {
                match http_server::spawn_http_server(Arc::clone(&state.index), addr) {
                    Ok(h) => guard.handle = Some(h),
                    Err(e) => {
                        guard.enabled = false;
                        return IpcResponse::Error(format!("Failed to bind HTTP server: {e}"));
                    }
                }
            }
            IpcResponse::HttpConfig {
                enabled: guard.enabled,
                bind_addr: guard.bind_addr.clone(),
                running: guard.handle.is_some(),
            }
        }
        IpcRequest::DiskUsage {
            parent_entry_id,
            limit,
        } => {
            let idx = state.index.read();
            let mut guard = state.totals_cache.lock();
            let (needs_full, _base_rev, deltas) = idx.delta_log.lock().take_for_sync(idx.revision);
            let totals = match guard.as_mut() {
                Some(cached) if !needs_full => {
                    if !deltas.ancestor_deltas.is_empty() || deltas.global_bytes_delta != 0 {
                        cached.apply_deltas(&idx, &deltas);
                    } else {
                        cached.sync_revision = idx.revision;
                    }
                    cached
                }
                _ => {
                    let fresh = compute_all_folder_totals(&idx);
                    guard.insert(fresh)
                }
            };
            let du = query_disk_usage(&idx, totals, parent_entry_id, limit.min(1000));
            IpcResponse::DiskUsage {
                current_entry_id: du.current_entry_id,
                current_path: du.current_path,
                parent_entry_id: du.parent_entry_id,
                total_size: du.total_size,
                elapsed_us: du.elapsed_us,
                items: du.items.into_iter().map(IpcDiskUsageEntry::from).collect(),
            }
        }
        IpcRequest::FindDuplicates {
            query,
            excludes,
            mode,
            max_groups,
            max_hash_mb,
        } => {
            let dupe_cancel = Arc::new(AtomicBool::new(false));
            {
                let mut active = state.active_dupe_cancel.lock();
                if let Some(prev) = active.replace(Arc::clone(&dupe_cancel)) {
                    prev.store(true, Ordering::Relaxed);
                }
            }
            let dmode: DupeMode = mode.into();
            // `max_groups == 0` means unlimited groups.
            let max_g = max_groups;
            let scan_cap = if max_g == 0 {
                0
            } else if matches!(dmode, DupeMode::ExactBlake3) {
                max_g.saturating_mul(2)
            } else {
                max_g
            };
            // Collect candidates under read lock, then release lock BEFORE any disk I/O!
            let (candidates, scan_us) = {
                let idx = state.index.read();
                collect_duplicate_size_candidates(
                    &idx,
                    &query,
                    &excludes,
                    scan_cap,
                    dmode,
                    Some(&dupe_cancel),
                )
            };
            let out = finalize_duplicates(
                candidates,
                dmode,
                max_g,
                max_hash_mb,
                scan_us,
                Some(&dupe_cancel),
            );
            IpcResponse::Duplicates {
                total_groups: out.total_groups,
                total_wasted_bytes: out.total_wasted_bytes,
                elapsed_us: out.elapsed_us,
                groups: out
                    .groups
                    .into_iter()
                    .map(IpcDuplicateGroup::from)
                    .collect(),
            }
        }
    }
}

fn write_streaming_export(
    index: &SearchIndex,
    ids: &[u32],
    format: IpcExportFormat,
    output_path: &str,
) -> std::io::Result<usize> {
    let file = std::fs::File::create(output_path)?;
    let mut w = std::io::BufWriter::with_capacity(256 * 1024, file);
    match format {
        IpcExportFormat::Csv => {
            writeln!(w, "Name,Path,Size,ModifiedUnix,Type")?;
            for &id in ids {
                let name = index.name(id);
                let parent = index.parent_path(id);
                let is_dir = index.is_dir(id);
                let sz = index.sizes[id as usize];
                let dm = index.modified[id as usize];
                writeln!(
                    w,
                    "{},{},{},{},{}",
                    csv_escape(name),
                    csv_escape(&parent),
                    sz,
                    dm,
                    if is_dir { "Folder" } else { "File" }
                )?;
            }
        }
        IpcExportFormat::Efu => {
            writeln!(w, "Filename,Size,Date Modified,Date Created,Attributes")?;
            for &id in ids {
                let full = index.full_path(id);
                let full_s = full.to_string_lossy();
                let is_dir = index.is_dir(id);
                let sz = if is_dir { 0 } else { index.sizes[id as usize] };
                let ft = (index.modified[id as usize] + 11_644_473_600) * 10_000_000;
                let attrs = if is_dir { 16 } else { 32 };
                writeln!(w, "{},{},{},{},{}", csv_escape(&full_s), sz, ft, ft, attrs)?;
            }
        }
        IpcExportFormat::Txt => {
            for &id in ids {
                writeln!(w, "{}", index.full_path(id).to_string_lossy())?;
            }
        }
        IpcExportFormat::M3u8 => {
            writeln!(w, "#EXTM3U")?;
            for &id in ids {
                if !index.is_dir(id) {
                    writeln!(w, "{}", index.full_path(id).to_string_lossy())?;
                }
            }
        }
        IpcExportFormat::Json => {
            writeln!(w, "[")?;
            for (i, &id) in ids.iter().enumerate() {
                let comma = if i + 1 < ids.len() { "," } else { "" };
                let full = index.full_path(id);
                let full_s = full.to_string_lossy();
                writeln!(
                    w,
                    "  {{\"path\":{},\"size\":{},\"modified\":{},\"is_dir\":{}}}{}",
                    json_escape(&full_s),
                    index.sizes[id as usize],
                    index.modified[id as usize],
                    index.is_dir(id),
                    comma
                )?;
            }
            writeln!(w, "]")?;
        }
    }
    w.flush()?;
    Ok(ids.len())
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
