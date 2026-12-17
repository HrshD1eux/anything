#[cfg(windows)]
mod imp_windows {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use anyhow::{Context, Result};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_BUSY, HANDLE, HLOCAL,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL,
        FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW,
        PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    use crate::proto::{IpcRequest, IpcResponse, IPC_PROTOCOL_VERSION, PIPE_NAME};

    const GENERIC_READ_WRITE: u32 = 0x8000_0000 | 0x4000_0000;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
    const FRAME_MAGIC: [u8; 4] = *b"ANY2";

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

pub struct PipeHandle {
    handle: HANDLE,
    overlapped: bool,
}

// SAFETY: A Windows kernel pipe HANDLE can be transferred across threads for exclusive I/O.
unsafe impl Send for PipeHandle {}

impl PipeHandle {
    pub fn raw(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for PipeHandle {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

struct OwnedEvent(HANDLE);
impl OwnedEvent {
    fn new_manual_reset() -> Result<Self> {
        let h = unsafe { CreateEventW(None, true, false, None) }?;
        Ok(Self(h))
    }
}
impl Drop for OwnedEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub fn write_frame<T: serde::Serialize>(pipe: &PipeHandle, msg: &T) -> Result<()> {
    let payload = bincode::serialize(msg)?;
    let len = u32::try_from(payload.len()).context("IPC payload exceeds 4 GiB")?;
    let mut frame = Vec::with_capacity(12 + payload.len());
    frame.extend_from_slice(&FRAME_MAGIC);
    frame.extend_from_slice(&IPC_PROTOCOL_VERSION.to_le_bytes());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&payload);

    let event = if pipe.overlapped {
        Some(OwnedEvent::new_manual_reset()?)
    } else {
        None
    };

    let mut written_total = 0usize;
    while written_total < frame.len() {
        let slice = &frame[written_total..];
        let written = if let Some(ev) = &event {
            write_chunk_overlapped(pipe.raw(), ev.0, slice)?
        } else {
            let mut w = 0u32;
            unsafe {
                WriteFile(pipe.raw(), Some(slice), Some(&mut w), None)?;
            }
            w
        };
        if written == 0 {
            anyhow::bail!("pipe write returned 0 bytes");
        }
        written_total += written as usize;
    }
    Ok(())
}

pub fn read_frame<T: serde::de::DeserializeOwned>(pipe: &PipeHandle) -> Result<T> {
    let event = if pipe.overlapped {
        Some(OwnedEvent::new_manual_reset()?)
    } else {
        None
    };

    let mut header = [0u8; 12];
    read_exact_pipe(pipe.raw(), event.as_ref().map(|e| e.0), &mut header)?;

    if header[0..4] != FRAME_MAGIC {
        anyhow::bail!(
            "IPC protocol mismatch (unknown frame magic; expected v{}). Restart Anything service (`anything-service.exe`) so UI and service match.",
            IPC_PROTOCOL_VERSION
        );
    }
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    if version != IPC_PROTOCOL_VERSION {
        anyhow::bail!(
            "IPC protocol version mismatch (daemon or client is v{version}, expected v{IPC_PROTOCOL_VERSION}). Restart Anything service (`anything-service.exe`)."
        );
    }

    let len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        anyhow::bail!("invalid IPC frame length: {len}");
    }
    let mut payload = vec![0u8; len];
    read_exact_pipe(pipe.raw(), event.as_ref().map(|e| e.0), &mut payload)?;
    let msg = bincode::deserialize(&payload)?;
    Ok(msg)
}

fn write_chunk_overlapped(handle: HANDLE, event: HANDLE, slice: &[u8]) -> Result<u32> {
    unsafe {
        let _ = ResetEvent(event);
    }
    let mut ov = OVERLAPPED {
        hEvent: event,
        ..Default::default()
    };
    let mut written = 0u32;
    let res = unsafe { WriteFile(handle, Some(slice), Some(&mut written), Some(&mut ov)) };
    if let Err(e) = res {
        let err = unsafe { GetLastError() };
        if err != ERROR_IO_PENDING {
            return Err(e.into());
        }
        unsafe {
            GetOverlappedResult(handle, &ov, &mut written, true)?;
        }
    }
    Ok(written)
}

fn read_exact_pipe(handle: HANDLE, event: Option<HANDLE>, mut buf: &mut [u8]) -> Result<()> {
    while !buf.is_empty() {
        let read = if let Some(ev) = event {
            unsafe {
                let _ = ResetEvent(ev);
            }
            let mut ov = OVERLAPPED {
                hEvent: ev,
                ..Default::default()
            };
            let mut r = 0u32;
            let res = unsafe { ReadFile(handle, Some(buf), Some(&mut r), Some(&mut ov)) };
            if let Err(e) = res {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return Err(e.into());
                }
                unsafe {
                    GetOverlappedResult(handle, &ov, &mut r, true)?;
                }
            }
            r
        } else {
            let mut r = 0u32;
            unsafe {
                ReadFile(handle, Some(buf), Some(&mut r), None)?;
            }
            r
        };

        if read == 0 {
            anyhow::bail!("pipe EOF");
        }
        buf = &mut buf[read as usize..];
    }
    Ok(())
}

/// Client helper: connects to the daemon named pipe, sends one request, and reads the response.
pub fn connect_and_send(req: &IpcRequest) -> Result<IpcResponse> {
    let wide = to_wide(PIPE_NAME);
    let mut busy_retries = 0u32;
    let pipe = loop {
        let res = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ_WRITE,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match res {
            Ok(h) => {
                break PipeHandle {
                    handle: h,
                    overlapped: false,
                }
            }
            Err(e) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_BUSY && busy_retries < 5 {
                    busy_retries += 1;
                    let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 1500) };
                    continue;
                }
                return Err(e).context("Anything service is not running or pipe unavailable");
            }
        }
    };

    write_frame(&pipe, req)?;
    let resp: IpcResponse = read_frame(&pipe)?;
    Ok(resp)
}

/// Overlapped named-pipe server supporting authenticated local users, zero accept-gap pre-listening,
/// and prompt cancellable shutdown via `AtomicBool`.
pub struct PipeServer {
    pipe_wide: Vec<u16>,
    standby: Mutex<Option<usize>>,
}

impl PipeServer {
    pub fn new() -> Self {
        let server = Self {
            pipe_wide: to_wide(PIPE_NAME),
            standby: Mutex::new(None),
        };
        if let Ok(h) = server.create_listening_instance() {
            *server.standby.lock().unwrap() = Some(h.0 as usize);
        }
        server
    }

    fn create_listening_instance(&self) -> Result<HANDLE> {
        // Allow Authenticated Users (AU) read/write, Builtin Admins & SYSTEM full control.
        let sddl = to_wide("D:(A;;GRGW;;;AU)(A;;GA;;;BA)(A;;GA;;;SY)");
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: false.into(),
        };

        let has_sd = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .is_ok()
        };
        if has_sd {
            sa.lpSecurityDescriptor = sd.0;
        }

        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(self.pipe_wide.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                if has_sd { Some(&sa) } else { None },
            )
        };

        if has_sd && !sd.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
        }

        if handle == INVALID_HANDLE_VALUE {
            anyhow::bail!("CreateNamedPipeW failed: {:?}", unsafe { GetLastError() });
        }
        Ok(handle)
    }

    /// Accepts the next client connection while maintaining a pre-listening standby pipe instance
    /// to eliminate zero-listener `ERROR_FILE_NOT_FOUND` windows. Returns `Ok(None)` when `stop` is set.
    pub fn accept_next(&self, stop: &AtomicBool) -> Result<Option<PipeHandle>> {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }

        let curr = {
            let taken = self.standby.lock().unwrap().take();
            match taken {
                Some(raw) => HANDLE(raw as *mut _),
                None => self.create_listening_instance()?,
            }
        };

        // Immediately replenish the standby instance so concurrent clients always see a listener.
        if let Ok(next_h) = self.create_listening_instance() {
            let mut guard = self.standby.lock().unwrap();
            if guard.is_none() {
                *guard = Some(next_h.0 as usize);
            } else {
                unsafe {
                    let _ = CloseHandle(next_h);
                }
            }
        }

        let ev = OwnedEvent::new_manual_reset()?;
        let mut ov = OVERLAPPED {
            hEvent: ev.0,
            ..Default::default()
        };

        let connected = unsafe { ConnectNamedPipe(curr, Some(&mut ov)) };
        if let Err(e) = connected {
            let err = unsafe { GetLastError() };
            if err.0 == ERROR_PIPE_CONNECTED {
                // Client connected before ConnectNamedPipe was called.
            } else if err == ERROR_IO_PENDING {
                loop {
                    if stop.load(Ordering::Relaxed) {
                        unsafe {
                            let _ = CancelIoEx(curr, Some(&ov));
                            let _ = CloseHandle(curr);
                        }
                        return Ok(None);
                    }
                    let wait = unsafe { WaitForSingleObject(ev.0, 150) };
                    if wait == WAIT_OBJECT_0 {
                        let mut dummy = 0u32;
                        if let Err(oe) = unsafe { GetOverlappedResult(curr, &ov, &mut dummy, false) } {
                            unsafe {
                                let _ = CloseHandle(curr);
                            }
                            return Err(oe.into());
                        }
                        break;
                    }
                }
            } else {
                unsafe {
                    let _ = CloseHandle(curr);
                }
                return Err(e.into());
            }
        }

        Ok(Some(PipeHandle {
            handle: curr,
            overlapped: true,
        }))
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        if let Some(raw) = self.standby.lock().unwrap().take() {
            unsafe {
                let _ = CloseHandle(HANDLE(raw as *mut _));
            }
        }
    }
}

impl Default for PipeServer {
    fn default() -> Self {
        Self::new()
    }
}

pub fn serve_single_connection<F>(handle: PipeHandle, handler: F)
where
    F: FnOnce(IpcRequest) -> IpcResponse,
{
    if let Ok(req) = read_frame::<IpcRequest>(&handle) {
        let resp = handler(req);
        let _ = write_frame(&handle, &resp);
        unsafe {
            let _ = FlushFileBuffers(handle.raw());
            let _ = DisconnectNamedPipe(handle.raw());
        }
    }
}
} // mod imp_windows

#[cfg(windows)]
pub use imp_windows::*;

#[cfg(unix)]
mod imp_unix {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use anyhow::{Context, Result};

    use crate::proto::{IpcRequest, IpcResponse, IPC_PROTOCOL_VERSION};

    const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
    const FRAME_MAGIC: [u8; 4] = *b"ANY2";

    fn socket_path() -> PathBuf {
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
            let p = PathBuf::from(dir);
            if p.exists() {
                return p.join("anything.sock");
            }
        }
        let uid = unsafe { libc::geteuid() };
        PathBuf::from(format!("/tmp/anything-{uid}.sock"))
    }

    pub struct PipeHandle(UnixStream);

    pub fn write_frame<T: serde::Serialize>(pipe: &PipeHandle, msg: &T) -> Result<()> {
        let mut stream = &pipe.0;
        let payload = bincode::serialize(msg)?;
        let len = u32::try_from(payload.len()).context("IPC payload exceeds 4 GiB")?;
        let mut frame = Vec::with_capacity(12 + payload.len());
        frame.extend_from_slice(&FRAME_MAGIC);
        frame.extend_from_slice(&IPC_PROTOCOL_VERSION.to_le_bytes());
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&payload);
        stream.write_all(&frame)?;
        stream.flush()?;
        Ok(())
    }

    pub fn read_frame<T: serde::de::DeserializeOwned>(pipe: &PipeHandle) -> Result<T> {
        let mut stream = &pipe.0;
        let mut header = [0u8; 12];
        stream.read_exact(&mut header)?;
        if header[0..4] != FRAME_MAGIC {
            anyhow::bail!(
                "IPC protocol mismatch (unknown frame magic; expected v{}). Restart `anything-service`.",
                IPC_PROTOCOL_VERSION
            );
        }
        let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
        if version != IPC_PROTOCOL_VERSION {
            anyhow::bail!(
                "IPC protocol version mismatch (daemon or client is v{version}, expected v{IPC_PROTOCOL_VERSION}). Restart `anything-service`."
            );
        }
        let len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        if len == 0 || len > MAX_FRAME_BYTES {
            anyhow::bail!("invalid IPC frame length: {len}");
        }
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload)?;
        let msg = bincode::deserialize(&payload)?;
        Ok(msg)
    }

    pub fn connect_and_send(req: &IpcRequest) -> Result<IpcResponse> {
        let path = socket_path();
        let stream = UnixStream::connect(&path)
            .with_context(|| format!("Anything service is not running ({})", path.display()))?;
        let handle = PipeHandle(stream);
        write_frame(&handle, req)?;
        read_frame(&handle)
    }

    pub struct PipeServer {
        listener: Option<UnixListener>,
        path: PathBuf,
    }

    impl PipeServer {
        pub fn new() -> Self {
            let path = socket_path();
            let _ = std::fs::remove_file(&path);
            let listener = UnixListener::bind(&path).ok();
            if let Some(ref l) = listener {
                let _ = l.set_nonblocking(true);
            }
            Self { listener, path }
        }

        pub fn accept_next(&self, stop: &AtomicBool) -> Result<Option<PipeHandle>> {
            let Some(ref listener) = self.listener else {
                anyhow::bail!("failed to bind Unix socket at {}", self.path.display());
            };
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        return Ok(Some(PipeHandle(stream)));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(None)
        }
    }

    impl Drop for PipeServer {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    impl Default for PipeServer {
        fn default() -> Self {
            Self::new()
        }
    }

    pub fn serve_single_connection<F>(handle: PipeHandle, handler: F)
    where
        F: FnOnce(IpcRequest) -> IpcResponse,
    {
        if let Ok(req) = read_frame::<IpcRequest>(&handle) {
            let resp = handler(req);
            let _ = write_frame(&handle, &resp);
        }
    }
}

#[cfg(unix)]
pub use imp_unix::*;

#[cfg(test)]
mod tests {
    use crate::proto::{IpcDupeMode, IpcRequest, IpcSearchModes, IpcSortDir, IpcSortField};

    #[test]
    fn bincode_roundtrip_ipc_messages() {
        let req = IpcRequest::Query {
            query: "ext:rs main".into(),
            sort_field: IpcSortField::Name,
            sort_dir: IpcSortDir::Asc,
            fuzzy: false,
            modes: IpcSearchModes::default(),
            excludes: vec![".git".into()],
            offset: 0,
            limit: 50,
        };
        let bytes = bincode::serialize(&req).unwrap();
        let decoded: IpcRequest = bincode::deserialize(&bytes).unwrap();
        match decoded {
            IpcRequest::Query { query, modes, .. } => {
                assert_eq!(query, "ext:rs main");
                assert!(!modes.match_case);
            }
            _ => panic!("unexpected variant"),
        }
        let dup = IpcRequest::FindDuplicates {
            query: String::new(),
            excludes: Vec::new(),
            mode: IpcDupeMode::ExactBlake3,
            max_groups: 500,
            max_hash_mb: 2048,
        };
        let dup_dec: IpcRequest = bincode::deserialize(&bincode::serialize(&dup).unwrap()).unwrap();
        assert!(matches!(dup_dec, IpcRequest::FindDuplicates { .. }));
    }
}
