use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};

use anyhow::Result;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use anything_core::{SearchIndex, VolumeInfo, FLAG_DIR, NO_PARENT};
use tracing::{debug, warn};
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_IO_PENDING, WAIT_OBJECT_0};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
    ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
    FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
#[cfg(windows)]
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
#[cfg(windows)]
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

#[cfg(windows)]
use crate::volume::to_wide;
use crate::ScanStats;

#[cfg(windows)]
const DRIVE_FIXED: u32 = 3;

/// Lists root paths of fixed non-NTFS volumes (e.g., exFAT, FAT32, ReFS) so the daemon
/// can index the entire desktop, not just NTFS drives.
#[cfg(windows)]
pub fn enumerate_non_ntfs_fixed_roots() -> Vec<PathBuf> {
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) } as usize;
    if len == 0 {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut start = 0;
    for i in 0..len {
        if buf[i] == 0 {
            if i > start {
                let drive = String::from_utf16_lossy(&buf[start..i]);
                let wide = to_wide(&drive);
                let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
                if drive_type == DRIVE_FIXED {
                    let mut fs_name = [0u16; 32];
                    let ok = unsafe {
                        GetVolumeInformationW(
                            PCWSTR(wide.as_ptr()),
                            None,
                            None,
                            None,
                            None,
                            Some(&mut fs_name),
                        )
                    }
                    .is_ok();
                    if ok {
                        let fs_len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
                        let fs_str = String::from_utf16_lossy(&fs_name[..fs_len]);
                        if !fs_str.eq_ignore_ascii_case("NTFS") {
                            result.push(PathBuf::from(drive));
                        }
                    }
                }
            }
            start = i + 1;
        }
    }
    result
}

/// Unprivileged directory-walker for non-NTFS paths or standard-user `--walk` testing.
/// Returns `(ScanStats, volume_id)`.
pub fn index_directory_walk_with_id(
    index: &mut SearchIndex,
    root: &Path,
) -> Result<(ScanStats, u16)> {
    let t0 = Instant::now();
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut root_label = canonical
        .to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_string();
    if cfg!(windows) {
        root_label = root_label.trim_end_matches('\\').to_string();
    } else if root_label.len() > 1 {
        root_label = root_label.trim_end_matches('/').to_string();
    }

    let vol_id = index.add_volume(VolumeInfo {
        id: 0,
        root_label: root_label.clone(),
        volume_guid: String::new(),
        journal_id: 0,
        next_usn: 0,
        root_entry_id: 0,
        is_ntfs: false,
    });

    let root_entry = index.insert_entry(vol_id, None, NO_PARENT, ".", 0, 0, FLAG_DIR);
    index.volumes[vol_id as usize].root_entry_id = root_entry;

    let mut stack: Vec<(PathBuf, u32)> = vec![(canonical, root_entry)];
    let mut count = 0usize;

    while let Some((dir_path, parent_id)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir_path) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            #[cfg(target_os = "linux")]
            if matches!(
                entry_path.to_str(),
                Some("/proc" | "/sys" | "/dev" | "/run")
            ) {
                continue;
            }
            let name_os = entry.file_name();
            let name = name_os.to_string_lossy();
            let Ok(meta) = std::fs::symlink_metadata(&entry_path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let is_dir = meta.is_dir();
            if is_dir
                && matches!(
                    name.as_ref(),
                    ".ssh"
                        | ".gnupg"
                        | ".mozilla"
                        | ".aws"
                        | ".kube"
                        | ".docker"
                        | ".password-store"
                        | "chromium"
                        | "google-chrome"
                        | "BraveSoftware"
                        | "Keychains"
                )
            {
                continue;
            }
            let size = if is_dir { 0 } else { meta.len() };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let flags = if is_dir { FLAG_DIR } else { 0 };

            let id = index.insert_entry(vol_id, None, parent_id, &name, size, mtime, flags);
            count += 1;
            if is_dir {
                stack.push((entry_path, id));
            }
        }
    }

    index.shrink_to_fit();
    debug!(root = %root_label, entries = count, "directory walk indexed");
    Ok((
        ScanStats {
            volume: root_label,
            entries: count,
            elapsed_ms: t0.elapsed().as_millis(),
            used_raw_mft: false,
        },
        vol_id,
    ))
}

#[cfg(not(windows))]
pub fn enumerate_non_ntfs_fixed_roots() -> Vec<PathBuf> {
    if let Ok(home) = std::env::var("HOME") {
        let pb = PathBuf::from(&home);
        if pb.exists() {
            return vec![pb];
        }
    }
    vec![PathBuf::from("/")]
}

pub fn index_directory_walk(index: &mut SearchIndex, root: &Path) -> Result<ScanStats> {
    let (stats, _) = index_directory_walk_with_id(index, root)?;
    Ok(stats)
}

#[cfg(not(windows))]
pub fn spawn_directory_watcher(
    index: Arc<RwLock<SearchIndex>>,
    volume_id: u16,
    root: PathBuf,
    stop_flag: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("dir-watcher-{volume_id}"))
        .spawn(move || {
            use notify::{
                event::{ModifyKind, RenameMode},
                Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
            };

            let canonical = std::fs::canonicalize(&root).unwrap_or(root);
            let mut path_map = build_rel_path_map(&index.read(), volume_id);
            let root_entry_id = index.read().volumes[volume_id as usize].root_entry_id;

            let (tx, rx) = std::sync::mpsc::channel();
            let Ok(mut watcher) = RecommendedWatcher::new(
                move |res| {
                    let _ = tx.send(res);
                },
                Config::default(),
            ) else {
                warn!(path = %canonical.display(), "notify watcher initialization failed");
                return;
            };

            if let Err(e) = watcher.watch(&canonical, RecursiveMode::Recursive) {
                warn!(path = %canonical.display(), error = %e, "notify watch failed");
                return;
            }

            let mut pending_from_rel: Option<String> = None;

            while !stop_flag.load(Ordering::Relaxed) {
                let ev = match rx.recv_timeout(std::time::Duration::from_millis(250)) {
                    Ok(Ok(event)) => event,
                    Ok(Err(e)) => {
                        debug!(error = %e, "notify watcher event error");
                        continue;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };

                match ev.kind {
                    EventKind::Modify(ModifyKind::Name(RenameMode::Both))
                        if ev.paths.len() >= 2 =>
                    {
                        let old_rel = rel_key_from_path(&canonical, &ev.paths[0]);
                        let new_path = &ev.paths[1];
                        let new_rel = rel_key_from_path(&canonical, new_path);
                        let new_name = new_path
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let parent_id = resolve_parent_id(&path_map, root_entry_id, &new_rel);
                        if let Some(id) = path_map.remove(&old_rel) {
                            index.write().rename_entry(id, parent_id, &new_name);
                            path_map.insert(new_rel, id);
                        } else if !new_name.is_empty() {
                            insert_or_update_walked(
                                &index,
                                volume_id,
                                parent_id,
                                &new_name,
                                new_path,
                                new_rel,
                                &mut path_map,
                            );
                        }
                    }
                    EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                        if let Some(p) = ev.paths.first() {
                            pending_from_rel = Some(rel_key_from_path(&canonical, p));
                        }
                    }
                    EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
                        if let Some(new_path) = ev.paths.first() {
                            let new_rel = rel_key_from_path(&canonical, new_path);
                            let new_name = new_path
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let parent_id = resolve_parent_id(&path_map, root_entry_id, &new_rel);
                            if let Some(old_rel) = pending_from_rel.take() {
                                if let Some(id) = path_map.remove(&old_rel) {
                                    index.write().rename_entry(id, parent_id, &new_name);
                                    path_map.insert(new_rel, id);
                                    continue;
                                }
                            }
                            if !new_name.is_empty() {
                                insert_or_update_walked(
                                    &index,
                                    volume_id,
                                    parent_id,
                                    &new_name,
                                    new_path,
                                    new_rel,
                                    &mut path_map,
                                );
                            }
                        }
                    }
                    EventKind::Remove(_) => {
                        for p in &ev.paths {
                            let rel_key = rel_key_from_path(&canonical, p);
                            if let Some(id) = path_map.remove(&rel_key) {
                                index.write().mark_deleted_tree(id);
                                let sub_prefix = format!("{rel_key}/");
                                path_map.retain(|k, _| !k.starts_with(&sub_prefix));
                            }
                        }
                    }
                    EventKind::Create(_) | EventKind::Modify(_) => {
                        for p in &ev.paths {
                            let rel_key = rel_key_from_path(&canonical, p);
                            if rel_key.is_empty() {
                                continue;
                            }
                            if !p.exists() {
                                if let Some(id) = path_map.remove(&rel_key) {
                                    index.write().mark_deleted_tree(id);
                                    let sub_prefix = format!("{rel_key}/");
                                    path_map.retain(|k, _| !k.starts_with(&sub_prefix));
                                }
                                continue;
                            }
                            let name = p
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            if !name.is_empty() {
                                let parent_id =
                                    resolve_parent_id(&path_map, root_entry_id, &rel_key);
                                insert_or_update_walked(
                                    &index,
                                    volume_id,
                                    parent_id,
                                    &name,
                                    p,
                                    rel_key,
                                    &mut path_map,
                                );
                            }
                        }
                    }
                    _ => {}
                }
                index.write().compact_if_needed();
            }
        })
        .expect("spawn directory watcher")
}

#[cfg(not(windows))]
fn rel_key_from_path(root: &Path, full: &Path) -> String {
    full.strip_prefix(root)
        .unwrap_or(full)
        .to_string_lossy()
        .trim_start_matches('/')
        .to_string()
}

/// Spawns a live `ReadDirectoryChangesW` watcher for a walked/non-NTFS directory tree.
#[cfg(windows)]
pub fn spawn_directory_watcher(
    index: Arc<RwLock<SearchIndex>>,
    volume_id: u16,
    root: PathBuf,
    stop_flag: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("dir-watcher-{volume_id}"))
        .spawn(move || {
            let canonical = std::fs::canonicalize(&root).unwrap_or(root);
            let clean_root = canonical
                .to_string_lossy()
                .trim_start_matches("\\\\?\\")
                .to_string();
            let wide = to_wide(&clean_root);

            let dir_handle = match unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    FILE_LIST_DIRECTORY.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                    None,
                )
            } {
                Ok(h) => h,
                Err(e) => {
                    warn!(path = %clean_root, error = %e, "ReadDirectoryChangesW open failed");
                    return;
                }
            };

            let event = match unsafe { CreateEventW(None, true, false, None) } {
                Ok(ev) => ev,
                Err(_) => {
                    unsafe {
                        let _ = CloseHandle(dir_handle);
                    }
                    return;
                }
            };

            let mut path_map = build_rel_path_map(&index.read(), volume_id);
            let root_entry_id = index.read().volumes[volume_id as usize].root_entry_id;
            let mut buf = vec![0u8; 64 * 1024];

            let notify_mask = FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_SIZE
                | FILE_NOTIFY_CHANGE_LAST_WRITE;

            while !stop_flag.load(Ordering::Relaxed) {
                let mut overlapped = OVERLAPPED {
                    hEvent: event,
                    ..Default::default()
                };
                let mut bytes_ret = 0u32;

                let res = unsafe {
                    ReadDirectoryChangesW(
                        dir_handle,
                        buf.as_mut_ptr() as *mut _,
                        buf.len() as u32,
                        true,
                        notify_mask,
                        Some(&mut bytes_ret),
                        Some(&mut overlapped),
                        None,
                    )
                };

                if let Err(err) = res {
                    let code = unsafe { GetLastError() };
                    if code != ERROR_IO_PENDING {
                        warn!(path = %clean_root, error = %err, "ReadDirectoryChangesW failed");
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        continue;
                    }
                }

                // Poll wait in 250ms slices so shutdown exits promptly.
                let mut completed = false;
                while !stop_flag.load(Ordering::Relaxed) {
                    let wait = unsafe { WaitForSingleObject(event, 250) };
                    if wait == WAIT_OBJECT_0 {
                        completed = true;
                        break;
                    }
                }

                if !completed {
                    unsafe {
                        let _ = CancelIoEx(dir_handle, Some(&overlapped));
                        let _ = CloseHandle(event);
                        let _ = CloseHandle(dir_handle);
                    }
                    return;
                }

                let mut transferred = 0u32;
                let ok = unsafe {
                    GetOverlappedResult(dir_handle, &overlapped, &mut transferred, false)
                }
                .is_ok();
                if !ok || transferred == 0 {
                    continue;
                }

                apply_dir_changes(
                    &index,
                    volume_id,
                    root_entry_id,
                    Path::new(&clean_root),
                    &mut path_map,
                    &buf[..transferred as usize],
                );
            }

            unsafe {
                let _ = CloseHandle(event);
                let _ = CloseHandle(dir_handle);
            }
        })
        .expect("spawn directory watcher")
}

fn build_rel_path_map(index: &SearchIndex, volume_id: u16) -> FxHashMap<String, u32> {
    let mut map = FxHashMap::default();
    let root_id = index.volumes[volume_id as usize].root_entry_id;
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let prefix = index.volumes[volume_id as usize]
        .root_label
        .trim_end_matches(sep);

    for idx in 0..index.len() {
        let id = idx as u32;
        if index.volume_ids[idx] != volume_id || !index.is_live(id) || id == root_id {
            continue;
        }
        let full = index.full_path(id);
        let full_s = full.to_string_lossy();
        let raw_rel = full_s.strip_prefix(prefix).unwrap_or(&full_s).trim_start_matches(sep);
        let rel = if cfg!(windows) {
            raw_rel.to_ascii_lowercase()
        } else {
            raw_rel.to_string()
        };
        if !rel.is_empty() {
            map.insert(rel, id);
        }
    }
    map
}

#[cfg(windows)]
fn apply_dir_changes(
    index: &Arc<RwLock<SearchIndex>>,
    volume_id: u16,
    root_entry_id: u32,
    root_dir: &Path,
    path_map: &mut FxHashMap<String, u32>,
    bytes: &[u8],
) {
    let mut offset = 0usize;
    let mut pending_old_rel: Option<String> = None;

    while offset + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() <= bytes.len() {
        let info = unsafe { &*(bytes.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION) };
        let name_bytes = info.FileNameLength as usize;
        let name_start = offset + 12;
        let rel_path = if name_start + name_bytes <= bytes.len() {
            let mut utf16 = Vec::with_capacity(name_bytes / 2);
            for ch in bytes[name_start..name_start + name_bytes].chunks_exact(2) {
                utf16.push(u16::from_le_bytes([ch[0], ch[1]]));
            }
            String::from_utf16_lossy(&utf16)
        } else {
            String::new()
        };

        if !rel_path.is_empty() {
            let rel_key = rel_path.to_ascii_lowercase();
            let full_path = root_dir.join(&rel_path);

            match info.Action {
                x if x == FILE_ACTION_REMOVED => {
                    if let Some(id) = path_map.remove(&rel_key) {
                        index.write().mark_deleted_tree(id);
                        let sub_prefix = format!("{rel_key}\\");
                        path_map.retain(|k, _| !k.starts_with(&sub_prefix));
                    }
                }
                x if x == FILE_ACTION_RENAMED_OLD_NAME => {
                    pending_old_rel = Some(rel_key);
                }
                x if x == FILE_ACTION_RENAMED_NEW_NAME => {
                    let new_name = Path::new(&rel_path)
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| rel_path.clone());
                    let parent_id = resolve_parent_id(path_map, root_entry_id, &rel_key);

                    if let Some(old_key) = pending_old_rel.take() {
                        if let Some(id) = path_map.remove(&old_key) {
                            index.write().rename_entry(id, parent_id, &new_name);
                            path_map.insert(rel_key, id);
                        } else {
                            insert_or_update_walked(
                                index,
                                volume_id,
                                parent_id,
                                &new_name,
                                &full_path,
                                rel_key,
                                path_map,
                            );
                        }
                    } else {
                        insert_or_update_walked(
                            index,
                            volume_id,
                            parent_id,
                            &new_name,
                            &full_path,
                            rel_key,
                            path_map,
                        );
                    }
                }
                x if x == FILE_ACTION_ADDED || x == FILE_ACTION_MODIFIED => {
                    let name = Path::new(&rel_path)
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| rel_path.clone());
                    let parent_id = resolve_parent_id(path_map, root_entry_id, &rel_key);
                    insert_or_update_walked(
                        index,
                        volume_id,
                        parent_id,
                        &name,
                        &full_path,
                        rel_key,
                        path_map,
                    );
                }
                other => {
                    debug!(action = ?other, path = %rel_path, "unhandled dir change action");
                }
            }
        }

        if info.NextEntryOffset == 0 {
            break;
        }
        offset += info.NextEntryOffset as usize;
    }

    index.write().compact_if_needed();
}

fn resolve_parent_id(
    path_map: &FxHashMap<String, u32>,
    root_entry_id: u32,
    rel_key: &str,
) -> u32 {
    let sep = if cfg!(windows) { '\\' } else { '/' };
    match rel_key.rfind(sep) {
        Some(pos) => {
            let parent_rel = &rel_key[..pos];
            path_map.get(parent_rel).copied().unwrap_or(root_entry_id)
        }
        None => root_entry_id,
    }
}

fn insert_or_update_walked(
    index: &Arc<RwLock<SearchIndex>>,
    volume_id: u16,
    parent_id: u32,
    name: &str,
    full_path: &Path,
    rel_key: String,
    path_map: &mut FxHashMap<String, u32>,
) {
    let Ok(meta) = std::fs::metadata(full_path) else {
        return;
    };
    let is_dir = meta.is_dir();
    let size = if is_dir { 0 } else { meta.len() };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let flags = if is_dir { FLAG_DIR } else { 0 };

    let mut idx = index.write();
    if let Some(&existing) = path_map.get(&rel_key) {
        if idx.is_live(existing) {
            idx.set_entry_metadata(existing, size, size, mtime, flags);
            return;
        }
    }
    let id = idx.insert_entry(volume_id, None, parent_id, name, size, mtime, flags);
    path_map.insert(rel_key, id);
}
