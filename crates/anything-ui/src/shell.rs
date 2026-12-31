#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, HWND, POINT};
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
    };
    use windows::Win32::System::Ole::{
        OleInitialize, OleUninitialize, CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_LINK,
        DROPEFFECT_MOVE,
    };
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, StartServiceW,
        SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
        SERVICE_START_PENDING, SERVICE_STATUS,
    };
    use windows::Win32::UI::Shell::{
        ILCreateFromPathW, ILFree, IShellFolder, SHBindToParent, SHDoDragDrop, SHFileOperationW,
        SetCurrentProcessExplicitAppUserModelID, ShellExecuteExW, ShellExecuteW, DROPFILES,
        FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FO_DELETE, SEE_MASK_INVOKEIDLIST,
        SHELLEXECUTEINFOW, SHFILEOPSTRUCTW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    pub fn set_app_user_model_id(app_id: &str) {
        let wide = to_wide(app_id);
        unsafe {
            let _ = SetCurrentProcessExplicitAppUserModelID(PCWSTR(wide.as_ptr()));
        }
    }

    pub fn open_item(full_path: &str) {
        let verb = to_wide("open");
        let file = to_wide(full_path);
        unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn reveal_in_explorer(full_path: &str) {
        let exe = to_wide("explorer.exe");
        let norm = full_path.trim();
        let arg_str = if norm.len() <= 3 && (norm.ends_with('\\') || norm.ends_with('/')) {
            format!("\"{norm}\"")
        } else {
            format!("/select,\"{norm}\"")
        };
        let args = to_wide(&arg_str);
        let verb = to_wide("open");
        unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(exe.as_ptr()),
                PCWSTR(args.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn show_properties(full_path: &str) {
        let verb = to_wide("properties");
        let file = to_wide(full_path);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe {
            let _ = ShellExecuteExW(&mut info);
        }
    }

    /// Copies one or more files/folders as a native multi-item `CF_HDROP` clipboard payload.
    pub fn copy_files_hdrop(full_paths: &[String]) -> bool {
        if full_paths.is_empty() {
            return false;
        }
        let mut wide: Vec<u16> = Vec::new();
        for p in full_paths {
            wide.extend(OsStr::new(p).encode_wide());
            wide.push(0);
        }
        wide.push(0);

        let header_size = std::mem::size_of::<DROPFILES>();
        let total_bytes = header_size + wide.len() * 2;

        unsafe {
            if OpenClipboard(None).is_err() {
                return false;
            }
            let _ = EmptyClipboard();

            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes) else {
                let _ = CloseClipboard();
                return false;
            };

            let ptr = GlobalLock(hmem) as *mut u8;
            if ptr.is_null() {
                let _ = CloseClipboard();
                return false;
            }

            let df = DROPFILES {
                pFiles: header_size as u32,
                pt: POINT::default(),
                fNC: false.into(),
                fWide: true.into(),
            };
            std::ptr::copy_nonoverlapping(&df as *const DROPFILES as *const u8, ptr, header_size);
            std::ptr::copy_nonoverlapping(
                wide.as_ptr() as *const u8,
                ptr.add(header_size),
                wide.len() * 2,
            );
            let _ = GlobalUnlock(hmem);

            let res = SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hmem.0)));
            let _ = CloseClipboard();
            res.is_ok()
        }
    }

    pub fn copy_file_hdrop(full_path: &str) -> bool {
        copy_files_hdrop(&[full_path.to_string()])
    }

    /// Moves one or more files/folders to the Windows Recycle Bin via `SHFileOperationW`.
    pub fn recycle_items(full_paths: &[String]) -> Result<(), String> {
        if full_paths.is_empty() {
            return Ok(());
        }
        let mut double_null: Vec<u16> = Vec::new();
        for p in full_paths {
            double_null.extend(OsStr::new(p).encode_wide());
            double_null.push(0);
        }
        double_null.push(0);

        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(double_null.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI).0 as u16,
            ..Default::default()
        };
        let rc = unsafe { SHFileOperationW(&mut op) };
        if rc == 0 && !op.fAnyOperationsAborted.as_bool() {
            Ok(())
        } else {
            Err(format!("Delete failed (Win32 shell code {rc})"))
        }
    }

    /// Renames a file or folder in-place within its parent directory.
    pub fn rename_item(old_full_path: &str, new_name: &str) -> Result<String, String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains('/') {
            return Err("Invalid filename".into());
        }
        let old_path = Path::new(old_full_path);
        let Some(parent) = old_path.parent() else {
            return Err("Cannot rename volume root".into());
        };
        let new_path = parent.join(trimmed);
        std::fs::rename(old_path, &new_path).map_err(|e| e.to_string())?;
        Ok(new_path.to_string_lossy().into_owned())
    }

    pub fn open_terminal_here(full_path: &str) {
        let p = Path::new(full_path);
        let dir = if p.is_dir() {
            p
        } else {
            p.parent().unwrap_or(p)
        };
        let exe = to_wide("cmd.exe");
        let dir_w = to_wide(&dir.to_string_lossy());
        let verb = to_wide("open");
        unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(exe.as_ptr()),
                PCWSTR::null(),
                PCWSTR(dir_w.as_ptr()),
                SW_SHOWNORMAL,
            );
        }
    }

    /// Initiates a native Windows Shell drag-and-drop operation (`SHDoDragDrop`) on a background
    /// STA OLE thread for `full_path`.
    pub fn start_drag_drop(full_path: String) {
        std::thread::Builder::new()
            .name("anything-drag-drop".into())
            .spawn(move || unsafe {
                if OleInitialize(None).is_err() {
                    return;
                }
                let wide = to_wide(&full_path);
                let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
                if !pidl.is_null() {
                    let mut child_pidl = std::ptr::null_mut();
                    if let Ok(folder) = SHBindToParent::<IShellFolder>(pidl, Some(&mut child_pidl)) {
                        let child_slice = [child_pidl as *const _];
                        if let Ok(data_obj) =
                            folder.GetUIObjectOf::<IDataObject>(HWND::default(), &child_slice, None)
                        {
                            let _ = SHDoDragDrop(
                                None,
                                &data_obj,
                                None,
                                DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
                            );
                        }
                    }
                    ILFree(Some(pidl));
                }
                OleUninitialize();
            })
            .ok();
    }

    /// Launches `anything-service.exe` elevated via UAC (`runas`) with the specified argument (`--install` or `--console`).
    pub fn launch_elevated_service(arg: &str) -> Result<(), String> {
        let Ok(cur_exe) = std::env::current_exe() else {
            return Err("Unable to locate current executable".into());
        };
        let Some(dir) = cur_exe.parent() else {
            return Err("Unable to locate executable directory".into());
        };
        let service_exe = dir.join("anything-service.exe");
        if !service_exe.exists() {
            return Err(format!("{} not found", service_exe.display()));
        }
        let verb = to_wide("runas");
        let exe_w = to_wide(&service_exe.to_string_lossy());
        let arg_w = to_wide(arg);
        let h = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(exe_w.as_ptr()),
                PCWSTR(arg_w.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (h.0 as isize) <= 32 {
            Err("Elevation cancelled or failed".into())
        } else {
            Ok(())
        }
    }

    /// Starts the installed `AnythingService` without UAC prompts when Interactive Users have
    /// `SERVICE_START` permission (configured by `anything-service --install`).
    pub fn start_installed_service_if_needed() -> bool {
        unsafe {
            let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
                return false;
            };
            let svc_name = to_wide("AnythingService");
            let started = if let Ok(svc) = OpenServiceW(
                scm,
                PCWSTR(svc_name.as_ptr()),
                SERVICE_QUERY_STATUS | SERVICE_START,
            ) {
                let mut status = SERVICE_STATUS::default();
                let mut ok = false;
                if QueryServiceStatus(svc, &mut status).is_ok()
                    && (status.dwCurrentState == SERVICE_RUNNING
                        || status.dwCurrentState == SERVICE_START_PENDING)
                {
                    ok = true;
                } else if StartServiceW(svc, None).is_ok() {
                    ok = true;
                }
                let _ = CloseServiceHandle(svc);
                ok
            } else {
                false
            };
            let _ = CloseServiceHandle(scm);
            started
        }
    }

    const CTX_KEY_DIR: &str = r"Software\Classes\Directory\shell\SearchWithAnything";
    const CTX_KEY_BG: &str = r"Software\Classes\Directory\Background\shell\SearchWithAnything";

    pub fn is_explorer_menu_enabled() -> bool {
        let key_w = to_wide(CTX_KEY_DIR);
        let mut hkey = HKEY::default();
        let err = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                Some(0),
                KEY_READ,
                &mut hkey,
            )
        };
        if err.is_ok() {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            true
        } else {
            false
        }
    }

    fn reg_set_sz(subkey: &str, value_name: Option<&str>, data: &str) -> Result<(), String> {
        let subkey_w = to_wide(subkey);
        let mut hkey = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
            .ok()
            .map_err(|e| e.to_string())?;
            let val_w = value_name.map(to_wide);
            let data_w = to_wide(data);
            let bytes = std::slice::from_raw_parts(
                data_w.as_ptr() as *const u8,
                data_w.len() * std::mem::size_of::<u16>(),
            );
            let res = RegSetValueExW(
                hkey,
                val_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
                Some(0),
                REG_SZ,
                Some(bytes),
            );
            let _ = RegCloseKey(hkey);
            res.ok().map_err(|e| e.to_string())
        }
    }

    pub fn set_explorer_menu_enabled(enabled: bool) -> Result<(), String> {
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let exe_s = exe.to_string_lossy();
            let icon_val = format!("\"{exe_s}\",0");
            for (root, arg_var) in [(CTX_KEY_DIR, "%1"), (CTX_KEY_BG, "%V")] {
                reg_set_sz(root, None, "Search with Anything")?;
                reg_set_sz(root, Some("Icon"), &icon_val)?;
                let cmd_key = format!(r"{root}\command");
                let cmd_val = format!("\"{exe_s}\" --new-window --folder \"{arg_var}\"");
                reg_set_sz(&cmd_key, None, &cmd_val)?;
            }
            Ok(())
        } else {
            for root in [CTX_KEY_DIR, CTX_KEY_BG] {
                let key_w = to_wide(root);
                let err = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key_w.as_ptr())) };
                // Ignore ERROR_FILE_NOT_FOUND (2) if already removed.
                if err.is_err() && err.0 != 2 {
                    return err.ok().map_err(|e| e.to_string());
                }
            }
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;
    use std::process::Command;

    pub fn open_item(full_path: &str) {
        #[cfg(target_os = "macos")]
        let _ = Command::new("open").arg(full_path).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let _ = Command::new("xdg-open").arg(full_path).spawn();
    }

    pub fn reveal_in_explorer(full_path: &str) {
        #[cfg(target_os = "macos")]
        let _ = Command::new("open").args(["-R", full_path]).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some(parent) = Path::new(full_path).parent() {
            let _ = Command::new("xdg-open").arg(parent).spawn();
        }
    }

    pub fn show_properties(full_path: &str) {
        reveal_in_explorer(full_path);
    }

    pub fn copy_files_hdrop(_full_paths: &[String]) -> bool {
        false
    }

    pub fn copy_file_hdrop(_full_path: &str) -> bool {
        false
    }

    pub fn recycle_items(full_paths: &[String]) -> Result<(), String> {
        for p in full_paths {
            #[cfg(target_os = "macos")]
            {
                let escaped = p.replace('\\', "\\\\").replace('"', "\\\"");
                let script = format!("tell application \"Finder\" to delete POSIX file \"{escaped}\"");
                let status = Command::new("osascript")
                    .args(["-e", &script])
                    .status()
                    .map_err(|e| e.to_string())?;
                if !status.success() {
                    return Err(format!("Failed to move {p} to Trash"));
                }
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let status = Command::new("gio")
                    .args(["trash", p])
                    .status()
                    .map_err(|e| format!("Trash tool unavailable (`gio`): {e}"))?;
                if !status.success() {
                    return Err(format!("Failed to move {p} to Trash"));
                }
            }
        }
        Ok(())
    }

    pub fn rename_item(old_full_path: &str, new_name: &str) -> Result<String, String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains('/') {
            return Err("Invalid filename".into());
        }
        let old_path = Path::new(old_full_path);
        let Some(parent) = old_path.parent() else {
            return Err("Cannot rename root".into());
        };
        let new_path = parent.join(trimmed);
        std::fs::rename(old_path, &new_path).map_err(|e| e.to_string())?;
        Ok(new_path.to_string_lossy().into_owned())
    }

    pub fn open_terminal_here(full_path: &str) {
        let p = Path::new(full_path);
        let dir = if p.is_dir() {
            p
        } else {
            p.parent().unwrap_or(p)
        };
        #[cfg(target_os = "macos")]
        let _ = Command::new("open").args(["-a", "Terminal"]).arg(dir).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            for term in ["x-terminal-emulator", "gnome-terminal", "konsole", "xfce4-terminal", "xterm"] {
                if Command::new(term).current_dir(dir).spawn().is_ok() {
                    break;
                }
            }
        }
    }

    pub fn start_drag_drop(_full_path: String) {}

    pub fn set_app_user_model_id(_app_id: &str) {}

    pub fn launch_elevated_service(_arg: &str) -> Result<(), String> {
        let Ok(cur_exe) = std::env::current_exe() else {
            return Err("Unable to locate current executable".into());
        };
        let Some(dir) = cur_exe.parent() else {
            return Err("Unable to locate executable directory".into());
        };
        let service_bin = dir.join("anything-service");
        if !service_bin.exists() {
            return Err(format!("{} not found", service_bin.display()));
        }
        Command::new(&service_bin)
            .arg("--console")
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn start_installed_service_if_needed() -> bool {
        launch_elevated_service("--console").is_ok()
    }

    pub fn is_explorer_menu_enabled() -> bool {
        false
    }

    pub fn set_explorer_menu_enabled(_enabled: bool) -> Result<(), String> {
        Err("Explorer context menu integration is Windows-only.".into())
    }
}

pub use imp::*;
