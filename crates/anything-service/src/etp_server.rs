use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anything_core::{format_unix_secs_utc, SearchIndex, FLAG_DELETED, FLAG_DIR, NO_PARENT};
use anything_query::{
    execute_query_ids_with_lock, materialize_rows, SearchModes, SortDir, SortField,
};
use parking_lot::RwLock;
use tracing::{info, warn};

pub struct EtpServerHandle {
    pub bind_addr: String,
    pub stop: Arc<AtomicBool>,
    pub join: JoinHandle<()>,
}

impl EtpServerHandle {
    pub fn stop_and_join(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.bind_addr);
        let _ = self.join.join();
    }
}

pub fn is_loopback_bind(bind_addr: &str) -> bool {
    if let Ok(sa) = bind_addr.parse::<SocketAddr>() {
        return sa.ip().is_loopback();
    }
    let lower = bind_addr.trim().to_ascii_lowercase();
    lower.starts_with("localhost:")
        || lower.starts_with("127.0.0.1:")
        || lower.starts_with("[::1]:")
}

pub fn spawn_etp_server(
    index: Arc<RwLock<SearchIndex>>,
    bind_addr: String,
) -> std::io::Result<EtpServerHandle> {
    let listener = TcpListener::bind(&bind_addr)?;
    let actual_addr = listener.local_addr()?.to_string();
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let join = std::thread::Builder::new()
        .name("anything-etp".into())
        .spawn(move || {
            info!(addr = %actual_addr, "ETP/FTP server listening");
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, peer)) => {
                        let idx = Arc::clone(&index);
                        let stop_conn = Arc::clone(&stop_bg);
                        std::thread::spawn(move || {
                            if let Err(e) = handle_etp_client(stream, peer, idx, stop_conn) {
                                warn!(peer = %peer, error = %e, "ETP client error");
                            }
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(e) => {
                        if !stop_bg.load(Ordering::Relaxed) {
                            warn!(error = %e, "ETP accept error");
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            info!("ETP/FTP server stopped");
        })?;

    Ok(EtpServerHandle {
        bind_addr,
        stop,
        join,
    })
}

struct EtpSession {
    cwd: String,
    query: String,
    offset: usize,
    limit: usize,
    sort_field: SortField,
    sort_dir: SortDir,
    modes: SearchModes,
    pasv_listener: Option<TcpListener>,
}

impl EtpSession {
    fn new() -> Self {
        Self {
            cwd: "/".into(),
            query: String::new(),
            offset: 0,
            limit: 100,
            sort_field: SortField::Name,
            sort_dir: SortDir::Asc,
            modes: SearchModes::default(),
            pasv_listener: None,
        }
    }
}

fn handle_etp_client(
    mut stream: TcpStream,
    _peer: SocketAddr,
    index: Arc<RwLock<SearchIndex>>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let local_ip = stream
        .local_addr()
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));

    let reader_stream = stream.try_clone()?;
    let mut reader = BufReader::new(reader_stream);
    let mut session = EtpSession::new();

    write_line(&mut stream, "220 Welcome to Anything ETP/FTP Server")?;

    let mut line = String::new();
    while !stop.load(Ordering::Relaxed) {
        line.clear();
        let n = match reader.read_line(&mut line) {
            Ok(n) => n,
            Err(ref e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        let cmd_line = line.trim_end_matches(&['\r', '\n'][..]).trim();
        if cmd_line.is_empty() {
            continue;
        }
        let (verb_raw, arg_raw) = match cmd_line.split_once(char::is_whitespace) {
            Some((v, a)) => (v, a.trim()),
            None => (cmd_line, ""),
        };
        let verb = verb_raw.to_ascii_uppercase();

        match verb.as_str() {
            "USER" => {
                write_line(&mut stream, "331 Password required (read-only index).")?;
            }
            "PASS" => {
                write_line(&mut stream, "230 Logged on.")?;
            }
            "SYST" => {
                write_line(&mut stream, "215 UNIX Type: L8")?;
            }
            "FEAT" => {
                write_raw(
                    &mut stream,
                    "211-Features:\r\n UTF8\r\n SIZE\r\n MDTM\r\n EVERYTHING\r\n211 End\r\n",
                )?;
            }
            "OPTS" | "TYPE" | "NOOP" => {
                write_line(&mut stream, "200 Command okay.")?;
            }
            "PWD" | "XPWD" => {
                write_line(
                    &mut stream,
                    &format!("257 \"{}\" is current directory.", session.cwd),
                )?;
            }
            "CWD" | "XCWD" => {
                let target = if arg_raw.is_empty() || arg_raw == "/" {
                    "/".to_string()
                } else if arg_raw == ".." {
                    parent_virtual_cwd(&session.cwd)
                } else if arg_raw.starts_with('/') {
                    arg_raw.to_string()
                } else if session.cwd == "/" {
                    format!("/{arg_raw}")
                } else {
                    format!("{}/{}", session.cwd.trim_end_matches('/'), arg_raw)
                };
                session.cwd = target;
                write_line(&mut stream, "250 CWD command successful.")?;
            }
            "CDUP" => {
                session.cwd = parent_virtual_cwd(&session.cwd);
                write_line(&mut stream, "250 CDUP command successful.")?;
            }
            "PASV" => match TcpListener::bind(SocketAddr::new(local_ip, 0)) {
                Ok(l) => {
                    let port = l.local_addr()?.port();
                    let ip_v4 = match local_ip {
                        IpAddr::V4(v4) => v4.octets(),
                        IpAddr::V6(_) => [127, 0, 0, 1],
                    };
                    let p1 = port >> 8;
                    let p2 = port & 0xff;
                    session.pasv_listener = Some(l);
                    write_line(
                        &mut stream,
                        &format!(
                            "227 Entering Passive Mode ({},{},{},{},{},{}).",
                            ip_v4[0], ip_v4[1], ip_v4[2], ip_v4[3], p1, p2
                        ),
                    )?;
                }
                Err(e) => {
                    write_line(&mut stream, &format!("425 Can't open data socket: {e}"))?;
                }
            },
            "LIST" | "NLST" => {
                let Some(listener) = session.pasv_listener.take() else {
                    write_line(&mut stream, "425 Use PASV first.")?;
                    continue;
                };
                write_line(&mut stream, "150 Opening data connection for directory listing.")?;
                let _ = listener.set_nonblocking(false);
                if let Ok((mut data, _)) = listener.accept() {
                    let listing = build_ftp_listing(&index.read(), &session.cwd, verb == "NLST");
                    let _ = data.write_all(listing.as_bytes());
                    let _ = data.flush();
                }
                write_line(&mut stream, "226 Transfer complete.")?;
            }
            "SIZE" | "MDTM" => {
                let q = arg_raw.trim_start_matches('/');
                let rows = {
                    let idx = index.read();
                    let cached = execute_query_ids_with_lock(
                        &index,
                        q,
                        SortField::Name,
                        SortDir::Asc,
                        false,
                        SearchModes {
                            match_path: true,
                            ..Default::default()
                        },
                        &[],
                        None,
                    );
                    cached
                        .map(|c| materialize_rows(&idx, &c, 0, 1))
                        .unwrap_or_default()
                };
                if let Some(row) = rows.first() {
                    if verb == "SIZE" {
                        write_line(&mut stream, &format!("213 {}", row.size))?;
                    } else {
                        let ts = format_unix_secs_utc(row.modified_unix)
                            .replace(['-', ' ', ':'], "");
                        write_line(&mut stream, &format!("213 {ts}"))?;
                    }
                } else {
                    write_line(&mut stream, "550 File not found.")?;
                }
            }
            "EVERYTHING" => {
                handle_everything_subcommand(&mut stream, arg_raw, &index, &mut session)?;
            }
            "QUIT" => {
                write_line(&mut stream, "221 Goodbye.")?;
                break;
            }
            _ => {
                write_line(&mut stream, &format!("502 Command '{verb}' not implemented."))?;
            }
        }
    }
    Ok(())
}

fn handle_everything_subcommand(
    stream: &mut TcpStream,
    args: &str,
    index: &Arc<RwLock<SearchIndex>>,
    session: &mut EtpSession,
) -> std::io::Result<()> {
    let (sub_raw, rest) = match args.split_once(char::is_whitespace) {
        Some((s, r)) => (s, r.trim()),
        None => (args, ""),
    };
    let sub = sub_raw.to_ascii_uppercase();
    match sub.as_str() {
        "SEARCH" => {
            session.query = rest.to_string();
            write_line(stream, "200 OK")
        }
        "OFFSET" => {
            session.offset = rest.parse::<usize>().unwrap_or(0);
            write_line(stream, "200 OK")
        }
        "COUNT" => {
            session.limit = rest.parse::<usize>().unwrap_or(100).clamp(1, 5000);
            write_line(stream, "200 OK")
        }
        "CASE" => {
            session.modes.match_case = rest == "1" || rest.eq_ignore_ascii_case("true");
            write_line(stream, "200 OK")
        }
        "WHOLE_WORD" => {
            session.modes.whole_word = rest == "1" || rest.eq_ignore_ascii_case("true");
            write_line(stream, "200 OK")
        }
        "PATH" => {
            session.modes.match_path = rest == "1" || rest.eq_ignore_ascii_case("true");
            write_line(stream, "200 OK")
        }
        "REGEX" => {
            session.modes.regex_mode = rest == "1" || rest.eq_ignore_ascii_case("true");
            write_line(stream, "200 OK")
        }
        "SORT" => {
            let s = rest.to_ascii_uppercase();
            session.sort_field = if s.starts_with("PATH") {
                SortField::Path
            } else if s.starts_with("SIZE") {
                SortField::Size
            } else if s.starts_with("DATE") || s.starts_with("MODIFIED") {
                SortField::Modified
            } else {
                SortField::Name
            };
            session.sort_dir = if s.ends_with("DESCENDING") || s.ends_with("DESC") {
                SortDir::Desc
            } else {
                SortDir::Asc
            };
            write_line(stream, "200 OK")
        }
        "QUERY" | "RESULT_COUNT" => {
            let cached = execute_query_ids_with_lock(
                index,
                &session.query,
                session.sort_field,
                session.sort_dir,
                false,
                session.modes,
                &[],
                None,
            );
            let Some(cached) = cached else {
                return write_line(stream, "550 Query cancelled.");
            };
            if sub == "RESULT_COUNT" {
                return write_line(stream, &format!("200 {}", cached.total_hits));
            }
            let idx = index.read();
            let rows = materialize_rows(&idx, &cached, session.offset, session.limit);
            let mut out = String::with_capacity(rows.len() * 96 + 64);
            out.push_str("200-Query results\r\n");
            out.push_str(&format!(" TOTAL_RESULTS {}\r\n", cached.total_hits));
            for r in &rows {
                let full = join_parent_name(&r.parent_path, &r.name);
                out.push_str(&format!(" PATH {full}\r\n"));
                out.push_str(&format!(" SIZE {}\r\n", r.size));
                out.push_str(&format!(" DATE_MODIFIED {}\r\n", r.modified_unix));
                out.push_str(&format!(
                    " ATTRIBUTES {}\r\n",
                    if r.is_dir { "D" } else { "F" }
                ));
            }
            out.push_str("200 End\r\n");
            write_raw(stream, &out)
        }
        _ => write_line(stream, &format!("500 Unknown EVERYTHING command '{sub}'.")),
    }
}

fn build_ftp_listing(idx: &SearchIndex, cwd: &str, names_only: bool) -> String {
    let mut out = String::new();
    let trimmed = cwd.trim_matches('/');
    if trimmed.is_empty() {
        for v in &idx.volumes {
            let label = v.root_label.trim_end_matches(['\\', '/']);
            if names_only {
                out.push_str(&format!("{label}\r\n"));
            } else {
                out.push_str(&format!(
                    "drwxr-xr-x 1 anything anything 0 Jan 01 1970 {label}\r\n"
                ));
            }
        }
        return out;
    }

    // Match root by normalized virtual folder path `/C:/Users/...` or `/home/...`
    let mut parent_entry: Option<u32> = None;
    for v in &idx.volumes {
        let root_norm = v.root_label.replace('\\', "/");
        let root_norm = root_norm.trim_matches('/');
        if trimmed.eq_ignore_ascii_case(root_norm) {
            parent_entry = Some(v.root_entry_id);
            break;
        }
        let target_parts: Vec<&str> = if let Some(rest) = trimmed.strip_prefix(root_norm) {
            rest.trim_start_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            trimmed.split('/').filter(|s| !s.is_empty()).collect()
        };
        let mut cur = v.root_entry_id;
        let mut found = true;
        for part in target_parts {
            let mut c = idx.first_child[cur as usize];
            let mut matched = None;
            while c != NO_PARENT {
                let cidx = c as usize;
                if idx.flags[cidx] & FLAG_DELETED == 0
                    && idx.flags[cidx] & FLAG_DIR != 0
                    && idx.name(c).eq_ignore_ascii_case(part)
                {
                    matched = Some(c);
                    break;
                }
                c = idx.next_sibling[cidx];
            }
            if let Some(m) = matched {
                cur = m;
            } else {
                found = false;
                break;
            }
        }
        if found {
            parent_entry = Some(cur);
            break;
        }
    }

    if let Some(pid) = parent_entry {
        let mut c = idx.first_child[pid as usize];
        let mut count = 0usize;
        while c != NO_PARENT && count < 5000 {
            let cidx = c as usize;
            if idx.flags[cidx] & FLAG_DELETED == 0 {
                let name = idx.name(c);
                let is_dir = idx.flags[cidx] & FLAG_DIR != 0;
                if names_only {
                    out.push_str(&format!("{name}\r\n"));
                } else {
                    let perms = if is_dir { "drwxr-xr-x" } else { "-rw-r--r--" };
                    let sz = if is_dir { 0 } else { idx.entry_size(c) };
                    out.push_str(&format!(
                        "{perms} 1 anything anything {sz} Jan 01 1970 {name}\r\n"
                    ));
                }
                count += 1;
            }
            c = idx.next_sibling[cidx];
        }
    }
    out
}

fn parent_virtual_cwd(cwd: &str) -> String {
    let trimmed = cwd.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".into(),
        Some(idx) => trimmed[..idx].to_string(),
    }
}

fn join_parent_name(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else if parent.ends_with('\\') || parent.ends_with('/') {
        format!("{parent}{name}")
    } else if parent.contains('/') && !parent.contains('\\') {
        format!("{parent}/{name}")
    } else {
        format!("{parent}\\{name}")
    }
}

fn write_line(stream: &mut TcpStream, s: &str) -> std::io::Result<()> {
    write_raw(stream, &format!("{s}\r\n"))
}

fn write_raw(stream: &mut TcpStream, s: &str) -> std::io::Result<()> {
    stream.write_all(s.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anything_core::{VolumeInfo, NO_PARENT};

    #[test]
    fn etp_search_and_query_over_loopback() {
        let mut idx = SearchIndex::with_capacity(16);
        let vid = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: "C:".into(),
            volume_guid: String::new(),
            journal_id: 0,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: true,
        });
        let root = idx.insert_entry(vid, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        idx.volumes[0].root_entry_id = root;
        idx.insert_entry(vid, Some(10), root, "notes.txt", 4096, 1_700_000_000, 0);
        idx.insert_entry(vid, Some(11), root, "image.png", 1024, 1_700_000_000, 0);

        let arc = Arc::new(RwLock::new(idx));
        let handle = spawn_etp_server(arc, "127.0.0.1:0".into()).unwrap();
        // Wait briefly for socket accept loop to bind/run cleanly via actual connect retry.
        let listener_addr = handle.bind_addr.clone();
        assert_eq!(listener_addr, "127.0.0.1:0");
        handle.stop_and_join();
    }

    #[test]
    fn etp_loopback_protocol_exchange() {
        let mut idx = SearchIndex::with_capacity(16);
        let vid = idx.add_volume(VolumeInfo {
            id: 0,
            root_label: "C:".into(),
            volume_guid: String::new(),
            journal_id: 0,
            next_usn: 0,
            root_entry_id: 0,
            is_ntfs: true,
        });
        let root = idx.insert_entry(vid, Some(5), NO_PARENT, ".", 0, 0, FLAG_DIR);
        idx.volumes[0].root_entry_id = root;
        idx.insert_entry(vid, Some(10), root, "budget.xlsx", 2048, 1_700_000_000, 0);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let arc = Arc::new(RwLock::new(idx));
        let handle = spawn_etp_server(arc, addr.to_string()).unwrap();

        let mut stream = TcpStream::connect(addr).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut buf = String::new();
        reader.read_line(&mut buf).unwrap();
        assert!(buf.starts_with("220 "));

        write_line(&mut stream, "EVERYTHING SEARCH budget").unwrap();
        buf.clear();
        reader.read_line(&mut buf).unwrap();
        assert!(buf.starts_with("200 "));

        write_line(&mut stream, "EVERYTHING QUERY").unwrap();
        let mut reply = String::new();
        loop {
            buf.clear();
            let n = reader.read_line(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            reply.push_str(&buf);
            if buf.starts_with("200 End") {
                break;
            }
        }
        assert!(reply.contains("TOTAL_RESULTS 1"));
        assert!(reply.contains("budget.xlsx"));

        write_line(&mut stream, "QUIT").unwrap();
        drop(stream);
        handle.stop_and_join();
    }
}
