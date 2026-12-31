mod etp_server;
mod http_server;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Parser;
use parking_lot::{Mutex, RwLock};
use anything_core::{load_snapshot, save_snapshot, trim_current_process_working_set, SearchIndex};
use anything_ipc::pipe::{serve_single_connection, PipeHandle};
use anything_ipc::{
    IpcDiskUsageEntry, IpcDuplicateGroup, IpcRequest, IpcResponse, IpcRow, IpcSearchModes,
    PipeServer,
};
#[cfg(windows)]
use anything_fs::usn::{catchup_usn_since_snapshot, spawn_usn_watcher};
#[cfg(windows)]
use anything_fs::volume::query_usn_journal;
#[cfg(windows)]
use anything_fs::rescan_ntfs_volume;
use anything_fs::{
    enumerate_non_ntfs_fixed_roots, enumerate_ntfs_volumes, index_directory_walk_with_id,
    index_ntfs_volumes_parallel, is_elevated, spawn_directory_watcher,
};
use anything_query::{
    collect_duplicate_size_candidates, compute_all_folder_totals,
    execute_query_ids_narrowed_with_superset, execute_query_ids_with_lock_and_narrow,
    finalize_duplicates, materialize_rows, query_disk_usage, CachedFolderTotals, CachedQueryIds,
    DupeMode, ScopedContentIndex, SortDir, SortField,
};
use tracing::{error, info, warn};
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
#[cfg(windows)]
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, SetServiceObjectSecurity,
    SC_MANAGER_CONNECT, SERVICE_CHANGE_CONFIG, SERVICE_QUERY_STATUS,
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
    /// Directories to trigram-index in memory for sub-5ms `content:` searches.
    #[arg(long = "content-index")]
    content_roots: Vec<PathBuf>,
    /// Override snapshot file location.
    #[arg(long)]
    snapshot: Option<PathBuf>,
    /// Start built-in HTTP/JSON web search server on host:port (e.g. 127.0.0.1:8088).
    #[arg(long)]
    http: Option<String>,
    /// Start built-in ETP/FTP search server on host:port (e.g. 127.0.0.1:2121).
    #[arg(long)]
    etp: Option<String>,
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
            run_daemon(
                args.walk,
                args.includes,
                args.content_roots,
                args.snapshot,
                args.http,
                args.etp,
                stop,
            )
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
            run_daemon(
                args.walk,
                args.includes,
                args.content_roots,
                args.snapshot,
                args.http,
                args.etp,
                stop,
            )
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
        start_type: ServiceStartType::OnDemand,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe_path,
        launch_arguments: Vec::new(),
        dependencies: Vec::new(),
        account_name: None,
        account_password: None,
    };
    let service = match manager.create_service(
        &info,
        ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS,
    ) {
        Ok(s) => s,
        Err(_) => {
            let existing = manager.open_service(
                SERVICE_NAME,
                ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS,
            )?;
            let _ = existing.change_config(&info);
            existing
        }
    };
    let _ = service.set_description(
        "On-demand real-time NTFS MFT and USN Change Journal indexer for Anything (stops when closed to keep idle memory at 0 MB).",
    );
    let _ = grant_interactive_user_service_control();
    let _ = service.start(&[] as &[&str]);
    println!("Installed {SERVICE_NAME} (on-demand with user start/stop access)");
    Ok(())
}

/// Grants Interactive Users (`IU`) `SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS` on
/// `AnythingService` so un-elevated `anything.exe` starts the service cleanly on open with zero
/// UAC prompt and stops it on exit (`0 MB` idle).
#[cfg(windows)]
fn grant_interactive_user_service_control() -> Result<()> {
    use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    const WRITE_DAC_ACCESS: u32 = 0x0004_0000;
    const SDDL_REVISION_1: u32 = 1;
    // SY: full, BA: full, IU: query config/status/interrogate/read + START(RP) + STOP(WP), SU: standard
    let sddl: Vec<u16> = "D:(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWLOCRRPWP;;;IU)(A;;CCLCSWLOCRRC;;;SU)"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )?;
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT);
        if let Ok(scm_h) = scm {
            let svc_name: Vec<u16> = SERVICE_NAME
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(svc_h) = OpenServiceW(
                scm_h,
                PCWSTR(svc_name.as_ptr()),
                SERVICE_CHANGE_CONFIG | SERVICE_QUERY_STATUS | WRITE_DAC_ACCESS,
            ) {
                let _ = SetServiceObjectSecurity(svc_h, DACL_SECURITY_INFORMATION, sd);
                let _ = CloseServiceHandle(svc_h);
            }
            let _ = CloseServiceHandle(scm_h);
        }
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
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

    let res = run_daemon(None, Vec::new(), Vec::new(), None, None, None, stop);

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

fn default_content_roots_path() -> PathBuf {
    default_data_dir().join("content_roots.txt")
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

const MAX_NARROW_CACHE_IDS: usize = 1_000_000;
const IDLE_TRIM_AFTER_MS: u64 = 5_000;
const PERIODIC_WS_TRIM_SECS: u64 = 30;

struct CachedQueryEntry {
    key: CacheKey,
    data: Arc<CachedQueryIds>,
}

struct NarrowCacheEntry {
    query: String,
    modes: IpcSearchModes,
    excludes: Vec<String>,
    revision: u64,
    ids: Arc<Vec<u32>>,
}

struct HttpServerState {
    enabled: bool,
    bind_addr: String,
    handle: Option<http_server::HttpServerHandle>,
}

struct EtpServerState {
    enabled: bool,
    bind_addr: String,
    handle: Option<etp_server::EtpServerHandle>,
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
    started_at: Instant,
    last_activity_ms: AtomicU64,
    caches_trimmed: AtomicBool,
    includes_path: PathBuf,
    content_roots_path: PathBuf,
    content_index: Arc<RwLock<ScopedContentIndex>>,
    custom_includes: Mutex<Vec<IncludedWatch>>,
    empty_query_cache: Mutex<Option<CachedQueryEntry>>,
    query_cache: Mutex<VecDeque<CachedQueryEntry>>,
    narrow_cache: Mutex<VecDeque<NarrowCacheEntry>>,
    totals_cache: Mutex<Option<CachedFolderTotals>>,
    http_server: Mutex<HttpServerState>,
    etp_server: Mutex<EtpServerState>,
    active_cancel: Mutex<Option<Arc<AtomicBool>>>,
    active_dupe_cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl DaemonState {
    #[inline]
    fn touch_activity(&self) {
        let elapsed = self.started_at.elapsed().as_millis() as u64;
        self.last_activity_ms.store(elapsed, Ordering::Relaxed);
        self.caches_trimmed.store(false, Ordering::Relaxed);
    }
}

/// Drops reconstructible secondary caches and trims OS working set while preserving `SearchIndex`
/// and the tiny ~200 KB `empty_query_cache` so waking back up takes <2 ms.
fn trim_daemon_memory(state: &DaemonState) {
    *state.totals_cache.lock() = None;
    state.narrow_cache.lock().clear();
    {
        let mut qc = state.query_cache.lock();
        while qc.len() > 2 {
            qc.pop_front();
        }
        qc.shrink_to_fit();
    }
    {
        let mut nc = state.narrow_cache.lock();
        nc.clear();
        nc.shrink_to_fit();
    }
    {
        let idx = state.index.read();
        *idx.dir_rank_cache.lock() = None;
        *idx.name_order_cache.lock() = None;
    }
    {
        let need_compact = {
            let idx = state.index.read();
            idx.dead_name_bytes >= 1_048_576
        };
        if need_compact {
            let mut idx = state.index.write();
            idx.compact_arenas();
        }
    }
    state.caches_trimmed.store(true, Ordering::Relaxed);
    trim_current_process_working_set();
}

fn run_daemon(
    walk_root: Option<PathBuf>,
    includes: Vec<PathBuf>,
    cli_content_roots: Vec<PathBuf>,
    snapshot_override: Option<PathBuf>,
    http_bind: Option<String>,
    etp_bind: Option<String>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let snapshot_path = snapshot_override.unwrap_or_else(default_snapshot_path);
    let includes_path = default_includes_path();
    let content_roots_path = default_content_roots_path();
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

    let initial_etp_bind = etp_bind
        .as_deref()
        .unwrap_or("127.0.0.1:2121")
        .to_string();
    let initial_etp_handle = if let Some(ref addr) = etp_bind {
        match etp_server::spawn_etp_server(Arc::clone(&index), addr.clone()) {
            Ok(h) => Some(h),
            Err(e) => {
                warn!(addr = %addr, error = %e, "failed to bind ETP server");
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
        started_at: Instant::now(),
        last_activity_ms: AtomicU64::new(0),
        caches_trimmed: AtomicBool::new(false),
        includes_path: includes_path.clone(),
        content_roots_path: content_roots_path.clone(),
        content_index: Arc::new(RwLock::new(ScopedContentIndex::empty())),
        custom_includes: Mutex::new(Vec::new()),
        empty_query_cache: Mutex::new(None),
        query_cache: Mutex::new(VecDeque::with_capacity(16)),
        narrow_cache: Mutex::new(VecDeque::with_capacity(1)),
        totals_cache: Mutex::new(None),
        http_server: Mutex::new(HttpServerState {
            enabled: initial_http_handle.is_some(),
            bind_addr: initial_bind,
            handle: initial_http_handle,
        }),
        etp_server: Mutex::new(EtpServerState {
            enabled: initial_etp_handle.is_some(),
            bind_addr: initial_etp_bind,
            handle: initial_etp_handle,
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
                        Ok(h) => serve_single_connection(h, |req| {
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                handle_request(&st, req)
                            })) {
                                Ok(resp) => resp,
                                Err(_) => {
                                    error!("recovered from panic inside ipc-worker-{i}");
                                    IpcResponse::Error("Internal query error".into())
                                }
                            }
                        }),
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
    let mut initial_content_roots: Vec<PathBuf> = load_saved_includes(&content_roots_path)
        .into_iter()
        .map(PathBuf::from)
        .collect();
    for cli_cr in cli_content_roots {
        if !initial_content_roots.iter().any(|p| p == &cli_cr) {
            initial_content_roots.push(cli_cr);
        }
    }
    if !initial_content_roots.is_empty() {
        let built = ScopedContentIndex::rebuild(&initial_content_roots);
        info!(
            roots = built.roots().len(),
            files = built.indexed_file_count(),
            "scoped trigram content index built"
        );
        *state.content_index.write() = built;
    }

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
        if let Some(h) = state.etp_server.lock().handle.take() {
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

                    // Replay only USN deltas written while Anything was closed instead of full $MFT scan.
                    let vol_entries: Vec<(u16, String)> = {
                        let idx = index.read();
                        idx.volumes
                            .iter()
                            .filter(|v| v.is_ntfs)
                            .map(|v| (v.id, v.root_label.clone()))
                            .collect()
                    };
                    #[cfg(windows)]
                    for vol in &ntfs_volumes {
                        if let Some((vid, _)) =
                            vol_entries.iter().find(|(_, lbl)| *lbl == vol.root_label)
                        {
                            if !catchup_usn_since_snapshot(&index, vol, *vid) {
                                warn!(volume = %vol.root_label, "USN catch-up stale; rescanning volume");
                                let mut guard = index.write();
                                if let Err(e) = rescan_ntfs_volume(&mut guard, *vid, vol) {
                                    warn!(volume = %vol.root_label, error = %e, "single-volume rescan failed");
                                    loaded_valid = false;
                                    break;
                                }
                            }
                        }
                    }
                    #[cfg(not(windows))]
                    let _ = vol_entries;
                } else {
                    info!("snapshot USN journal mismatch; performing full MFT scan");
                }
            }
        }

        if !loaded_valid {
            let (mut fresh, vol_results) = index_ntfs_volumes_parallel(&ntfs_volumes);
            for (label, res) in vol_results {
                match res {
                    Ok(stats) => {
                        info!(
                            volume = %stats.volume,
                            entries = stats.entries,
                            elapsed_ms = stats.elapsed_ms,
                            raw_mft = stats.used_raw_mft,
                            "NTFS volume indexed"
                        );
                    }
                    Err(e) => error!(volume = %label, error = %e, "volume scan failed"),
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

    // Release temporary MFT scan / snapshot load working-set pages immediately after startup.
    trim_current_process_working_set();

    info!("Anything daemon ready");
    let mut last_saved_rev = index.read().revision;
    let mut ticks_since_save = 0u64;
    let mut ticks_since_ws_trim = 0u64;

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        ticks_since_save += 1;
        ticks_since_ws_trim += 1;

        let now_ms = state.started_at.elapsed().as_millis() as u64;
        let idle_ms = now_ms.saturating_sub(state.last_activity_ms.load(Ordering::Relaxed));
        if idle_ms >= IDLE_TRIM_AFTER_MS && !state.caches_trimmed.load(Ordering::Relaxed) {
            trim_daemon_memory(&state);
            ticks_since_ws_trim = 0;
        } else if idle_ms >= IDLE_TRIM_AFTER_MS && ticks_since_ws_trim >= PERIODIC_WS_TRIM_SECS * 4 {
            ticks_since_ws_trim = 0;
            trim_current_process_working_set();
        }

        if ticks_since_save >= SNAPSHOT_INTERVAL_SECS * 4 {
            ticks_since_save = 0;
            let cur_rev = index.read().revision;
            if cur_rev != last_saved_rev {
                if let Err(e) = save_snapshot(&index.read(), &snapshot_path) {
                    warn!(error = %e, "periodic snapshot save failed");
                } else {
                    last_saved_rev = cur_rev;
                }
                trim_current_process_working_set();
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
    if let Some(h) = state.etp_server.lock().handle.take() {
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
    if !matches!(req, IpcRequest::TrimMemory | IpcRequest::Shutdown | IpcRequest::Status) {
        state.touch_activity();
    }
    let is_indexing = state.indexing.load(Ordering::Relaxed);
    match req {
        IpcRequest::Ping => IpcResponse::Pong,
        IpcRequest::TrimMemory => {
            trim_daemon_memory(state);
            IpcResponse::MemoryTrimmed
        }
        IpcRequest::Shutdown => {
            info!("received IPC shutdown request; saving snapshot and stopping daemon");
            state.stop.store(true, Ordering::SeqCst);
            IpcResponse::ShuttingDown
        }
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
        IpcRequest::GetContentRoots => {
            let guard = state.content_index.read();
            IpcResponse::ContentRoots {
                paths: guard
                    .roots()
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                indexed_files: guard.indexed_file_count(),
            }
        }
        IpcRequest::SetContentRoots { paths } => {
            let mut clean_strs: Vec<String> = Vec::new();
            let mut root_pbs: Vec<PathBuf> = Vec::new();
            for raw in paths {
                let trimmed = raw.trim().trim_end_matches(['\\', '/']);
                let pb = if trimmed.is_empty() && raw.trim() == "/" {
                    PathBuf::from("/")
                } else if !trimmed.is_empty() {
                    PathBuf::from(trimmed)
                } else {
                    continue;
                };
                if pb.is_dir() {
                    let s = pb.to_string_lossy().into_owned();
                    if !clean_strs.contains(&s) {
                        clean_strs.push(s);
                        root_pbs.push(pb);
                    }
                }
            }
            save_saved_includes(&state.content_roots_path, &clean_strs);
            let built = ScopedContentIndex::rebuild(&root_pbs);
            let active_paths: Vec<String> = built
                .roots()
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let indexed_files = built.indexed_file_count();
            *state.content_index.write() = built;
            *state.empty_query_cache.lock() = None;
            state.query_cache.lock().clear();
            IpcResponse::ContentRoots {
                paths: active_paths,
                indexed_files,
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
        } => handle_cached_query(
            state,
            is_indexing,
            query,
            sort_field,
            sort_dir,
            fuzzy,
            modes,
            excludes,
            offset,
            limit.min(2000),
        ),
        IpcRequest::ExportChunk {
            query,
            sort_field,
            sort_dir,
            fuzzy,
            modes,
            excludes,
            offset,
            limit,
        } => handle_cached_query(
            state,
            is_indexing,
            query,
            sort_field,
            sort_dir,
            fuzzy,
            modes,
            excludes,
            offset,
            limit.min(25_000),
        ),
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
        IpcRequest::GetEtpConfig => {
            let guard = state.etp_server.lock();
            IpcResponse::EtpConfig {
                enabled: guard.enabled,
                bind_addr: guard.bind_addr.clone(),
                running: guard.handle.is_some(),
            }
        }
        IpcRequest::SetEtpConfig { enabled, bind_addr } => {
            let mut guard = state.etp_server.lock();
            if let Some(old) = guard.handle.take() {
                old.stop_and_join();
            }
            let addr = if bind_addr.trim().is_empty() {
                "127.0.0.1:2121".to_string()
            } else {
                bind_addr.trim().to_string()
            };
            if enabled && !etp_server::is_loopback_bind(&addr) {
                guard.enabled = false;
                return IpcResponse::Error(
                    "UI toggles only allow loopback ETP binds (127.0.0.1:2121 / localhost:2121). Use CLI --etp for custom addresses.".into(),
                );
            }
            guard.bind_addr = addr.clone();
            guard.enabled = enabled;
            if enabled {
                match etp_server::spawn_etp_server(Arc::clone(&state.index), addr) {
                    Ok(h) => guard.handle = Some(h),
                    Err(e) => {
                        guard.enabled = false;
                        return IpcResponse::Error(format!("Failed to bind ETP server: {e}"));
                    }
                }
            }
            IpcResponse::EtpConfig {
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
            } else if matches!(
                dmode,
                DupeMode::ExactBlake3 | DupeMode::SimilarImages | DupeMode::AudioTags
            ) {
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

#[inline]
fn can_narrow_prefix(old_q: &str, new_q: &str) -> bool {
    let old_t = old_q.trim();
    let new_t = new_q.trim();
    if old_t.is_empty() || new_t.len() <= old_t.len() || !new_t.starts_with(old_t) {
        return false;
    }
    const UNSAFE_CHARS: &[char] = &['|', '!', '(', ')', '*', '?', '"'];
    if old_t.contains(UNSAFE_CHARS) || new_t.contains(UNSAFE_CHARS) {
        return false;
    }
    let rest = &new_t[old_t.len()..];
    if rest.contains([':', '/', '\\']) {
        return false;
    }
    // If appending directly onto the trailing token of `old_t`, ensure that token is a plain word.
    if !rest.starts_with(char::is_whitespace) {
        let old_last = old_t.rsplit(char::is_whitespace).next().unwrap_or("");
        if old_last.contains([':', '/', '\\']) {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn handle_cached_query(
    state: &Arc<DaemonState>,
    is_indexing: bool,
    query: String,
    sort_field: anything_ipc::IpcSortField,
    sort_dir: anything_ipc::IpcSortDir,
    fuzzy: bool,
    modes: IpcSearchModes,
    excludes: Vec<String>,
    offset: usize,
    clamped_limit: usize,
) -> IpcResponse {
    let sf: SortField = sort_field.into();
    let sd: SortDir = sort_dir.into();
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

    let is_empty = query.trim().is_empty();
    let cached_hit = if is_empty {
        state
            .empty_query_cache
            .lock()
            .as_ref()
            .filter(|entry| entry.key == key)
            .map(|entry| Arc::clone(&entry.data))
    } else {
        let mut guard = state.query_cache.lock();
        if let Some(pos) = guard.iter().position(|entry| entry.key == key) {
            let entry = guard.remove(pos).unwrap();
            let arc = Arc::clone(&entry.data);
            guard.push_back(entry);
            Some(arc)
        } else {
            None
        }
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

        // Fast incremental narrowing when an exact prefix match is cached (either untruncated
        // <= 50k in `query_cache` or up to 1.5M IDs in `narrow_cache`).
        let narrow_superset: Option<Arc<Vec<u32>>> = if !is_empty && !fuzzy && !modes.regex_mode {
            let best_narrow = {
                let guard = state.narrow_cache.lock();
                guard
                    .iter()
                    .rev()
                    .filter(|e| {
                        e.revision == rev_before
                            && e.modes == modes
                            && e.excludes == excludes
                            && can_narrow_prefix(&e.query, &query)
                    })
                    .min_by_key(|e| e.ids.len())
                    .map(|e| Arc::clone(&e.ids))
            };
            let best_query = {
                let guard = state.query_cache.lock();
                guard
                    .iter()
                    .rev()
                    .filter(|e| {
                        e.key.revision == rev_before
                            && !e.key.fuzzy
                            && e.key.modes == modes
                            && e.key.excludes == excludes
                            && e.data.total_hits == e.data.matched_ids.len()
                            && can_narrow_prefix(&e.key.query, &query)
                    })
                    .min_by_key(|e| e.data.matched_ids.len())
                    .map(|e| e.data.matched_ids.clone())
            };
            match (best_narrow, best_query) {
                (Some(n), Some(q)) => {
                    if q.len() <= n.len() {
                        Some(Arc::new(q))
                    } else {
                        Some(n)
                    }
                }
                (Some(n), None) => Some(n),
                (None, Some(q)) => Some(Arc::new(q)),
                (None, None) => None,
            }
        } else {
            None
        };

        let fresh_opt = narrow_superset
            .as_ref()
            .and_then(|sup| {
                execute_query_ids_narrowed_with_superset(
                    &state.index,
                    &query,
                    sf,
                    sd,
                    modes.into(),
                    sup.as_slice(),
                    MAX_NARROW_CACHE_IDS,
                    Some(&my_cancel),
                )
            })
            .or_else(|| {
                let content_guard = state.content_index.read();
                execute_query_ids_with_lock_and_narrow(
                    &state.index,
                    &query,
                    sf,
                    sd,
                    fuzzy,
                    modes.into(),
                    &excludes,
                    Some(&*content_guard),
                    MAX_NARROW_CACHE_IDS,
                    Some(&my_cancel),
                )
            });

        let Some((fresh, narrow_ids_opt)) = fresh_opt else {
            let live_cnt = state.index.read().live_count;
            return IpcResponse::QueryResult {
                total_indexed: live_cnt,
                total_hits: 0,
                elapsed_us: 0,
                rows: Vec::new(),
                indexing: is_indexing,
            };
        };

        if let Some(narrow_ids) = narrow_ids_opt {
            let mut nguard = state.narrow_cache.lock();
            nguard.retain(|e| {
                !(e.revision == rev_before
                    && e.modes == modes
                    && e.excludes == excludes
                    && e.query == query)
            });
            if nguard.len() >= 1 {
                nguard.pop_front();
            }
            nguard.push_back(NarrowCacheEntry {
                query: query.clone(),
                modes,
                excludes: excludes.clone(),
                revision: rev_before,
                ids: Arc::new(narrow_ids),
            });
        }

        let arc_fresh = Arc::new(fresh);
        if is_empty {
            *state.empty_query_cache.lock() = Some(CachedQueryEntry {
                key,
                data: Arc::clone(&arc_fresh),
            });
        } else {
            let mut guard = state.query_cache.lock();
            if guard.len() >= 16 {
                guard.pop_front();
            }
            guard.push_back(CachedQueryEntry {
                key,
                data: Arc::clone(&arc_fresh),
            });
        }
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
