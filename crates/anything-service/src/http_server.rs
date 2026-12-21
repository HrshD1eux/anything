use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anything_core::SearchIndex;
use anything_query::{
    execute_query_ids_with_lock, materialize_rows, SearchModes, SortDir, SortField,
};
use parking_lot::RwLock;
use tracing::{info, warn};

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Anything — Local Web Search</title>
<style>
  :root { color-scheme: light; }
  * { box-sizing: border-box; }
  body { margin: 0; font: 13px/1.45 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; background: #f6f8fa; color: #1f2328; }
  header { background: #ffffff; border-bottom: 1px solid #d0d7de; padding: 10px 16px; display: flex; gap: 10px; align-items: center; flex-wrap: wrap; position: sticky; top: 0; }
  header strong { font-size: 14px; letter-spacing: -0.01em; }
  input[type="search"] { flex: 1; min-width: 220px; padding: 7px 11px; border: 1px solid #d0d7de; border-radius: 6px; font-size: 13px; background: #fff; }
  input[type="search"]:focus { outline: 2px solid #0969da; border-color: #0969da; }
  select { padding: 6px 8px; border: 1px solid #d0d7de; border-radius: 6px; background: #fff; font-size: 12px; }
  #meta { font-size: 12px; color: #57606a; margin-left: auto; }
  main { padding: 10px 16px 28px; }
  table { width: 100%; border-collapse: collapse; background: #fff; border: 1px solid #d0d7de; border-radius: 6px; overflow: hidden; }
  th, td { padding: 6px 10px; border-bottom: 1px solid #eaeef2; text-align: left; }
  th { background: #f6f8fa; font-weight: 600; color: #57606a; font-size: 12px; }
  tr:hover td { background: #f3f7fc; }
  td.num { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; color: #57606a; }
  td.path { color: #57606a; word-break: break-all; }
  td.name { font-weight: 500; white-space: nowrap; }
</style>
</head>
<body>
<header>
  <strong>Anything</strong>
  <input id="q" type="search" placeholder="Search indexed files (ext:, size:, content:, width:, fuzzy:, !exclude)..." autofocus />
  <select id="sort">
    <option value="name">Sort: Name</option>
    <option value="path">Sort: Path</option>
    <option value="size">Sort: Size</option>
    <option value="modified">Sort: Modified</option>
  </select>
  <select id="dir">
    <option value="asc">Asc</option>
    <option value="desc">Desc</option>
  </select>
  <span id="meta">Ready</span>
</header>
<main>
  <table>
    <thead><tr><th>Name</th><th>Path</th><th style="text-align:right">Size</th><th style="text-align:right">Modified (Unix)</th></tr></thead>
    <tbody id="rows"></tbody>
  </table>
</main>
<script>
const q = document.getElementById('q');
const sort = document.getElementById('sort');
const dir = document.getElementById('dir');
const rows = document.getElementById('rows');
const meta = document.getElementById('meta');
let timer = null;
function fmtSize(n, isDir) {
  if (isDir) return '';
  if (n < 1024) return n + ' B';
  const u = ['KB','MB','GB','TB'];
  let i = -1; do { n /= 1024; i++; } while (n >= 1024 && i < u.length - 1);
  return n.toFixed(1) + ' ' + u[i];
}
function esc(s) {
  return s.replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}
async function run() {
  const url = `/api/search?q=${encodeURIComponent(q.value)}&sort=${sort.value}&dir=${dir.value}&limit=200`;
  const r = await fetch(url, { credentials: 'same-origin' });
  const d = await r.json();
  meta.textContent = `${d.total_hits.toLocaleString()} matches / ${d.total_indexed.toLocaleString()} objects (${(d.elapsed_us/1000).toFixed(2)} ms)`;
  rows.innerHTML = d.rows.map(x =>
    `<tr><td class="name">${x.is_dir ? '[DIR] ' : ''}${esc(x.name)}</td><td class="path">${esc(x.parent_path)}</td><td class="num">${fmtSize(x.size, x.is_dir)}</td><td class="num">${x.modified_unix}</td></tr>`
  ).join('');
}
q.addEventListener('input', () => { clearTimeout(timer); timer = setTimeout(run, 60); });
sort.addEventListener('change', run);
dir.addEventListener('change', run);
run();
</script>
</body>
</html>"#;

pub struct HttpServerHandle {
    pub bind_addr: String,
    pub stop: Arc<AtomicBool>,
    pub join: JoinHandle<()>,
}

impl HttpServerHandle {
    pub fn stop_and_join(self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(&self.bind_addr);
        let _ = self.join.join();
    }
}

pub fn is_loopback_bind(addr: &str) -> bool {
    let trimmed = addr.trim();
    if trimmed.to_ascii_lowercase().starts_with("localhost:") {
        return true;
    }
    trimmed
        .parse::<SocketAddr>()
        .map(|s| s.ip().is_loopback())
        .unwrap_or(false)
}

pub fn spawn_http_server(
    index: Arc<RwLock<SearchIndex>>,
    bind_addr: String,
) -> std::io::Result<HttpServerHandle> {
    let listener = TcpListener::bind(&bind_addr)?;
    listener.set_nonblocking(true)?;
    let local_loopback = is_loopback_bind(&bind_addr);
    if !local_loopback {
        warn!(addr = %bind_addr, "HTTP server bound to non-loopback address; indexed file metadata is exposed to reachable clients");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let addr_log = bind_addr.clone();

    let join = std::thread::Builder::new()
        .name("anything-http".into())
        .spawn(move || {
            info!(addr = %addr_log, "HTTP/JSON search server listening");
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let idx = Arc::clone(&index);
                        std::thread::spawn(move || {
                            handle_http_client(stream, idx, local_loopback);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(60));
                    }
                    Err(e) => {
                        warn!(error = %e, "HTTP accept error");
                        std::thread::sleep(Duration::from_millis(120));
                    }
                }
            }
        })?;

    Ok(HttpServerHandle {
        bind_addr,
        stop,
        join,
    })
}

fn handle_http_client(
    mut stream: TcpStream,
    index: Arc<RwLock<SearchIndex>>,
    loopback_only: bool,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).is_err() || req_line.is_empty() {
        return;
    }

    let mut host_hdr: Option<String> = None;
    let mut origin_hdr: Option<String> = None;
    let mut fetch_site_hdr: Option<String> = None;
    for _ in 0..64 {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("host") {
                host_hdr = Some(val);
            } else if key.eq_ignore_ascii_case("origin") {
                origin_hdr = Some(val);
            } else if key.eq_ignore_ascii_case("sec-fetch-site") {
                fetch_site_hdr = Some(val);
            }
        }
    }

    // Block cross-site browser requests and DNS-rebinding Host headers.
    if let Some(ref site) = fetch_site_hdr {
        if site.eq_ignore_ascii_case("cross-site") {
            write_forbidden(&mut stream, "Cross-site requests are blocked");
            return;
        }
    }
    if loopback_only {
        if let Some(ref h) = host_hdr {
            let hostname = extract_host_without_port(h);
            if !matches!(
                hostname.to_ascii_lowercase().as_str(),
                "127.0.0.1" | "localhost" | "::1" | "[::1]"
            ) {
                write_forbidden(&mut stream, "Invalid Host header for loopback server");
                return;
            }
        }
    }
    if let Some(ref origin) = origin_hdr {
        let orig_host = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .map(|s| s.split('/').next().unwrap_or(""))
            .unwrap_or("");
        let req_host = host_hdr.as_deref().unwrap_or("");
        if !req_host.is_empty() && !orig_host.eq_ignore_ascii_case(req_host) {
            write_forbidden(&mut stream, "Cross-origin requests are blocked");
            return;
        }
    }

    let path_and_q = req_line.split_whitespace().nth(1).unwrap_or("/");
    let (path, query_str) = match path_and_q.split_once('?') {
        Some((p, q)) => (p, q),
        None => (path_and_q, ""),
    };

    if path == "/" || path == "/index.html" {
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nX-Frame-Options: DENY\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            INDEX_HTML.len(),
            INDEX_HTML
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    if path == "/api/search" || path == "/search" {
        let mut q = String::new();
        let mut limit = 200usize;
        let mut offset = 0usize;
        let mut sort_field = SortField::Name;
        let mut sort_dir = SortDir::Asc;
        let mut excludes: Vec<String> = Vec::new();
        let mut fuzzy = false;

        for pair in query_str.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                let dec = percent_decode(v);
                match k {
                    "q" | "query" => q = dec,
                    "limit" => limit = dec.parse().unwrap_or(200).clamp(1, 2000),
                    "offset" => offset = dec.parse().unwrap_or(0),
                    "fuzzy" => fuzzy = dec == "1" || dec.eq_ignore_ascii_case("true"),
                    "sort" => {
                        sort_field = match dec.to_ascii_lowercase().as_str() {
                            "path" => SortField::Path,
                            "size" => SortField::Size,
                            "modified" | "dm" => SortField::Modified,
                            _ => SortField::Name,
                        }
                    }
                    "dir" => {
                        sort_dir = if dec.eq_ignore_ascii_case("desc") {
                            SortDir::Desc
                        } else {
                            SortDir::Asc
                        }
                    }
                    "excludes" => {
                        excludes = dec
                            .split(';')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect();
                    }
                    _ => {}
                }
            }
        }

        let body = if let Some(cached) = execute_query_ids_with_lock(
            &index,
            &q,
            sort_field,
            sort_dir,
            fuzzy,
            SearchModes::default(),
            &excludes,
            None,
        ) {
            let idx = index.read();
            let rows = materialize_rows(&idx, &cached, offset, limit);
            let mut json = String::with_capacity(4096);
            json.push_str(&format!(
                "{{\"total_indexed\":{},\"total_hits\":{},\"elapsed_us\":{},\"rows\":[",
                cached.total_indexed, cached.total_hits, cached.elapsed_us
            ));
            for (i, r) in rows.iter().enumerate() {
                if i > 0 {
                    json.push(',');
                }
                json.push_str("{\"name\":");
                push_json_str(&mut json, &r.name);
                json.push_str(",\"parent_path\":");
                push_json_str(&mut json, &r.parent_path);
                json.push_str(&format!(
                    ",\"size\":{},\"modified_unix\":{},\"is_dir\":{}}}",
                    r.size, r.modified_unix, r.is_dir
                ));
            }
            json.push_str("]}");
            json
        } else {
            "{\"error\":\"cancelled\"}".to_string()
        };

        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
}

fn write_forbidden(stream: &mut TcpStream, msg: &str) {
    let resp = format!(
        "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        msg.len(),
        msg
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn extract_host_without_port(host: &str) -> &str {
    if host.starts_with('[') {
        host.split(']')
            .next()
            .map(|s| &host[..=s.len()])
            .unwrap_or(host)
    } else {
        host.split(':').next().unwrap_or(host)
    }
}

fn push_json_str(out: &mut String, s: &str) {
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
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
