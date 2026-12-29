use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static RUNNING: AtomicBool = AtomicBool::new(true);
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIGPIPE: i32 = 13;
const SIG_IGN: usize = 1;

extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

extern "C" fn on_signal(_: i32) {
    RUNNING.store(false, Ordering::SeqCst);
}

#[derive(Clone)]
struct Share {
    root: PathBuf,
    is_dir: bool,
}

struct ServerState {
    shares: Mutex<HashMap<String, Share>>,
    port: u16,
    admin_token: String,
    lan_ip: String,
    state_file: PathBuf,
}

// ---------- 通用工具 ----------

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn random_hex(nbytes: usize) -> String {
    let mut buf = vec![0u8; nbytes];
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return hex_encode(&buf);
        }
    }
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(42);
    let mut x = seed ^ (std::process::id() as u64).wrapping_mul(0x9E3779B97F4A7C15);
    for b in &mut buf {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = (x & 0xff) as u8;
    }
    hex_encode(&buf)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// URL 编码（路径段用，斜杠不编码）
fn url_encode_path(s: &str, keep_slash: bool) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if is_unreserved(b) || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// URL 解码；plus_as_space 用于表单编码
fn url_decode(s: &str, plus_as_space: bool) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        if plus_as_space && bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    out
}

fn form_parse(body: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in body.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = String::from_utf8_lossy(&url_decode(k, true)).to_string();
        let val = String::from_utf8_lossy(&url_decode(v, true)).to_string();
        map.insert(key, val);
    }
    map
}

fn human_size(n: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut size = n as f64;
    for u in units {
        if size < 1024.0 || u == "PiB" {
            if u == "B" {
                return format!("{} B", n);
            }
            return format!("{:.1} {}", size, u);
        }
        size /= 1024.0;
    }
    format!("{} B", n)
}

fn lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("192.0.2.1:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

fn share_url(state: &ServerState, token: &str) -> String {
    format!("http://{}:{}/{}", state.lan_ip, state.port, token)
}

/// 对外提供的分享 URL：文件分享在末尾附上原始文件名，便于浏览器/curl 保存原名
fn share_public_url(state: &ServerState, token: &str, sh: &Share) -> String {
    if sh.is_dir {
        return share_url(state, token);
    }
    let name = sh
        .root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    format!("{}/{}", share_url(state, token), url_encode_path(&name, false))
}

fn save_state(state: &ServerState) {
    let shares = state.shares.lock().unwrap();
    let mut items = String::new();
    for (i, (token, sh)) in shares.iter().enumerate() {
        if i > 0 {
            items.push(',');
        }
        items.push_str(&format!(
            "\"{}\": {{\"path\": \"{}\", \"is_dir\": {}, \"url\": \"{}\"}}",
            json_escape(token),
            json_escape(&sh.root.to_string_lossy()),
            sh.is_dir,
            json_escape(&share_public_url(state, token, sh))
        ));
    }
    let content = format!(
        "{{\"pid\": {}, \"port\": {}, \"admin_token\": \"{}\", \"shares\": {{{}}}}}\n",
        std::process::id(),
        state.port,
        json_escape(&state.admin_token),
        items
    );
    if let Some(parent) = state.state_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = state.state_file.with_extension("json.tmp");
    if fs::write(&tmp, &content).is_ok() {
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        let _ = fs::rename(&tmp, &state.state_file);
    }
}

fn mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "txt" | "log" | "md" | "rs" | "c" | "h" | "cpp" | "py" | "sh" | "toml" | "yaml" | "yml" | "xml" => {
            "text/plain; charset=utf-8"
        }
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "7z" => "application/x-7z-compressed",
        "tar" => "application/x-tar",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

// HTTP 日期（Last-Modified）
fn http_date(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let secs_of_day = secs % 86400;
    let hh = secs_of_day / 3600;
    let mm = (secs_of_day % 3600) / 60;
    let ss = secs_of_day % 60;
    // Howard Hinnant 的 civil_from_days 算法
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let wdays = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let wd = wdays[(days % 7) as usize];
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        wd,
        d,
        months[(m - 1) as usize],
        year,
        hh,
        mm,
        ss
    )
}

// ---------- HTTP 响应 ----------

struct HttpRequest {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: String,
}

fn send_response(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    head_only: bool,
) {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
        code,
        reason,
        content_type,
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    head.push_str("Server: share.yazi\r\n\r\n");
    let _ = stream.write_all(head.as_bytes());
    if !head_only {
        let _ = stream.write_all(body);
    }
}

fn send_text(stream: &mut TcpStream, code: u16, reason: &str, text: &str) {
    send_response(stream, code, reason, "text/plain; charset=utf-8", &[], text.as_bytes(), false);
}

fn send_html_error(stream: &mut TcpStream, code: u16, reason: &str, msg: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body><h1>{} {}</h1><p>{}</p></body></html>",
        code,
        code,
        html_escape(reason),
        html_escape(msg)
    );
    send_response(stream, code, reason, "text/html; charset=utf-8", &[], body.as_bytes(), false);
}

fn read_request(stream: &mut TcpStream) -> Option<HttpRequest> {
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    let head_end;
    loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            head_end = pos + 4;
            break;
        }
        if buf.len() > 128 * 1024 {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head_str = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if content_len > 1024 * 1024 {
        return None;
    }
    let mut body_bytes = buf[head_end..].to_vec();
    while body_bytes.len() < content_len {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => body_bytes.extend_from_slice(&chunk[..n]),
        }
    }
    body_bytes.truncate(content_len);
    let (path_part, query) = target.split_once('?').unwrap_or((&target, ""));
    Some(HttpRequest {
        method,
        path: path_part.to_string(),
        query: query.to_string(),
        headers,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

// ---------- 文件与目录服务（含 Range 断点续传）----------

fn parse_range(header: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    let h = header.trim();
    if !h.to_lowercase().starts_with("bytes=") {
        return None;
    }
    let spec = h[6..].trim();
    if spec.contains(',') {
        // 多段 range 不支持，按不支持处理（忽略 range 头返回完整文件，符合 RFC 允许行为）
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        // 后缀形式 bytes=-500
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 || size == 0 {
            return Some(Err(()));
        }
        let len = suffix.min(size);
        return Some(Ok((size - len, size - 1)));
    }
    let start: u64 = start_s.trim().parse().ok()?;
    if start >= size {
        return Some(Err(()));
    }
    let end: u64 = if end_s.trim().is_empty() {
        size - 1
    } else {
        end_s.trim().parse::<u64>().ok()?.min(size - 1)
    };
    if end < start {
        return Some(Err(()));
    }
    Some(Ok((start, end)))
}

fn serve_file(stream: &mut TcpStream, path: &Path, req: &HttpRequest, orig_name: &str, force_download: bool) {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return send_html_error(stream, 403, "Forbidden", "文件无法读取"),
    };
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(_) => return send_html_error(stream, 404, "Not Found", "文件不存在"),
    };
    let size = meta.len();
    let mut status = 200u16;
    let mut reason = "OK";
    let mut start = 0u64;
    let mut end = size.saturating_sub(1);
    let mut extra: Vec<(String, String)> = Vec::new();

    if let Some(range_header) = req.headers.get("range") {
        match parse_range(range_header, size) {
            Some(Ok((s, e))) => {
                status = 206;
                reason = "Partial Content";
                start = s;
                end = e;
            }
            Some(Err(())) => {
                let body = format!("Range Not Satisfiable (size={})", size);
                let cr = format!("bytes */{}", size);
                let mut head = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    cr,
                    body.len(),
                    body
                );
                if req.method == "HEAD" {
                    head = head.replace(&body, "");
                }
                let _ = stream.write_all(head.as_bytes());
                return;
            }
            None => {}
        }
    }

    let length = if size == 0 { 0 } else { end - start + 1 };
    if status == 206 {
        extra.push(("Content-Range".into(), format!("bytes {}-{}/{}", start, end, size)));
    }
    let ctype = mime_type(path);
    let cd = Some(format!(
        "{}; filename*=UTF-8''{}",
        if force_download { "attachment" } else { "inline" },
        url_encode_path(orig_name, false)
    ));

    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
        status, reason, ctype, length
    );
    if let Ok(modified) = meta.modified() {
        if let Ok(d) = modified.duration_since(UNIX_EPOCH) {
            head.push_str(&format!("Last-Modified: {}\r\n", http_date(d.as_secs())));
        }
    }
    for (k, v) in &extra {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    if let Some(cd) = &cd {
        head.push_str(&format!("Content-Disposition: {}\r\n", cd));
    }
    head.push_str("Server: share.yazi\r\n\r\n");
    let _ = stream.write_all(head.as_bytes());

    if req.method == "HEAD" || length == 0 {
        return;
    }
    if file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut remaining = length;
    let mut buf = vec![0u8; 64 * 1024];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break; // 客户端中止，直接断开连接即可
                }
                remaining -= n as u64;
            }
            Err(_) => break,
        }
    }
}

fn render_dir_listing(state: &ServerState, token: &str, share: &Share, rel: &str) -> String {
    let dir_path = if rel.is_empty() {
        share.root.clone()
    } else {
        share.root.join(rel)
    };
    let base_url = share_url(state, token);
    let title = dir_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| rel.to_string());
    let mut out = String::new();
    out.push_str("<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>");
    out.push_str(&html_escape(&title));
    out.push_str(" - share.yazi</title><style>body{font-family:system-ui,sans-serif;max-width:56rem;margin:2rem auto;padding:0 1rem;color:#222}a{text-decoration:none;color:#1a5fb4}a:hover{text-decoration:underline}li{margin:.32rem 0}.size{color:#888;font-size:.85em;margin-left:.6rem}nav{color:#666;margin-bottom:1rem;font-size:.95em}</style></head><body>");

    let share_href = |rel: &str| -> String {
        if rel.is_empty() {
            format!("{}/", base_url)
        } else {
            format!("{}/{}", base_url, url_encode_path(rel, true))
        }
    };

    // 面包屑
    out.push_str("<nav><a href=\"");
    out.push_str(&share_href(""));
    out.push_str("\">");
    out.push_str(&html_escape(&share.root.to_string_lossy()));
    out.push_str("</a>");
    if !rel.is_empty() {
        let mut acc = String::new();
        for seg in rel.split('/') {
            if seg.is_empty() {
                continue;
            }
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            out.push_str(" / <a href=\"");
            out.push_str(&share_href(&acc));
            out.push_str("\">");
            out.push_str(&html_escape(seg));
            out.push_str("</a>");
        }
    }
    out.push_str("</nav><ul>");

    if !rel.is_empty() {
        let parent_rel = match rel.rfind('/') {
            Some(pos) => &rel[..pos],
            None => "",
        };
        out.push_str("<li><a href=\"");
        out.push_str(&share_href(parent_rel));
        out.push_str("\">../</a>（上一级）</li>");
    }

    let mut entries: Vec<_> = match fs::read_dir(&dir_path) {
        Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
        Err(_) => Vec::new(),
    };
    entries.sort_by_key(|e| {
        let is_file = e.file_type().map(|t| !t.is_dir()).unwrap_or(true);
        (is_file, e.file_name().to_string_lossy().to_lowercase())
    });

    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let child_rel = if rel.is_empty() { name.clone() } else { format!("{}/{}", rel, name) };
        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
        out.push_str("<li><a href=\"");
        out.push_str(&share_href(&child_rel));
        if is_dir {
            out.push('/');
        }
        out.push_str("\">");
        if is_dir {
            out.push_str("[目录] ");
        }
        out.push_str(&html_escape(&name));
        if is_dir {
            out.push('/');
        }
        out.push_str("</a>");
        if !is_dir {
            if let Ok(m) = e.metadata() {
                out.push_str(&format!("<span class=\"size\">{}</span>", human_size(m.len())));
            }
            out.push_str(&format!(
                " <a class=\"size\" href=\"{}?download=1\">[下载]</a>",
                share_href(&child_rel)
            ));
        }
        out.push_str("</li>");
    }
    out.push_str("</ul><footer style=\"color:#999;font-size:.85em;margin-top:2rem\">由 share.yazi 提供共享</footer></body></html>");
    out
}

// ---------- 路由与鉴权 ----------

fn handle_client(mut stream: TcpStream, peer_ip: std::net::IpAddr, state: Arc<ServerState>) {
    let req = match read_request(&mut stream) {
        Some(r) => r,
        None => return,
    };
    let head_only = req.method == "HEAD";
    if req.method != "GET" && req.method != "HEAD" && req.method != "POST" {
        return send_html_error(&mut stream, 405, "Method Not Allowed", "仅支持 GET/HEAD/POST");
    }

    // 管理接口：只允许本机回环 + 管理 token
    if req.path.starts_with("/-/api/") {
        let token_ok = req
            .headers
            .get("x-admin-token")
            .map(|t| t == &state.admin_token)
            .unwrap_or(false);
        if !peer_ip.is_loopback() || !token_ok {
            return send_text(&mut stream, 403, "Forbidden", "forbidden");
        }
        let params = if req.method == "POST" {
            form_parse(&req.body)
        } else {
            form_parse(&req.query)
        };
        match req.path.as_str() {
            "/-/api/ping" => send_text(&mut stream, 200, "OK", "ok"),
            "/-/api/list" => {
                let shares = state.shares.lock().unwrap();
                let mut body = String::new();
                for (token, sh) in shares.iter() {
                    body.push_str(&format!(
                        "{}\t{}\t{}\t{}\n",
                        token,
                        share_public_url(&state, token, sh),
                        if sh.is_dir { "dir" } else { "file" },
                        sh.root.to_string_lossy()
                    ));
                }
                send_text(&mut stream, 200, "OK", &body);
            }
            "/-/api/add" => {
                let path_str = match params.get("path") {
                    Some(p) if !p.is_empty() => p.clone(),
                    _ => return send_text(&mut stream, 400, "Bad Request", "missing path"),
                };
                let root = match fs::canonicalize(&path_str) {
                    Ok(r) => r,
                    Err(_) => return send_text(&mut stream, 404, "Not Found", "路径不存在"),
                };
                let meta = match fs::metadata(&root) {
                    Ok(m) => m,
                    Err(_) => return send_text(&mut stream, 404, "Not Found", "路径不存在"),
                };
                let mut shares = state.shares.lock().unwrap();
                // 已分享过的路径直接复用原链接
                for (token, sh) in shares.iter() {
                    if sh.root == root {
                        let out = format!("{}\t{}\n", token, share_public_url(&state, token, sh));
                        drop(shares);
                        return send_text(&mut stream, 200, "OK", &out);
                    }
                }
                let mut new_token = random_hex(16);
                while shares.contains_key(&new_token) {
                    new_token = random_hex(16);
                }
                let sh_new = Share { root: root.clone(), is_dir: meta.is_dir() };
                let public = share_public_url(&state, &new_token, &sh_new);
                shares.insert(new_token.clone(), sh_new);
                drop(shares);
                save_state(&state);
                let out = format!("{}\t{}\n", new_token, public);
                send_text(&mut stream, 200, "OK", &out);
            }
            "/-/api/remove" => {
                let token = params.get("token").cloned().unwrap_or_default();
                let removed = state.shares.lock().unwrap().remove(&token).is_some();
                if removed {
                    save_state(&state);
                }
                send_text(&mut stream, 200, "OK", if removed { "removed" } else { "not found" });
            }
            "/-/api/clear" => {
                state.shares.lock().unwrap().clear();
                save_state(&state);
                send_text(&mut stream, 200, "OK", "ok");
            }
            "/-/api/shutdown" => {
                send_text(&mut stream, 200, "OK", "bye");
                RUNNING.store(false, Ordering::SeqCst);
                let _ = TcpStream::connect(("127.0.0.1", state.port));
            }
            _ => send_text(&mut stream, 404, "Not Found", "unknown api"),
        }
        return;
    }

    if req.method != "GET" && req.method != "HEAD" {
        return send_html_error(&mut stream, 405, "Method Not Allowed", "只读共享，禁止写操作");
    }

    // 分享 URL：/<token>[/子路径]
    let raw_path = req.path.trim_start_matches('/');
    let (token, sub_raw) = match raw_path.split_once('/') {
        Some((t, rest)) => (t.to_string(), format!("/{}", rest)),
        None => (raw_path.to_string(), String::new()),
    };
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return send_html_error(&mut stream, 404, "Not Found", "链接不存在");
    }
    let share = match state.shares.lock().unwrap().get(&token).cloned() {
        Some(s) => s,
        None => return send_html_error(&mut stream, 404, "Not Found", "链接不存在或已被取消"),
    };

    if !share.is_dir {
        let orig_name = share
            .root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        // 文件分享只允许：根 URL、带 /、或 /<原始文件名>；其余路径一律 404
        let sub_trim = sub_raw.trim_start_matches('/');
        if !sub_trim.is_empty() {
            let decoded = String::from_utf8_lossy(&url_decode(sub_trim, false)).to_string();
            if decoded != orig_name {
                return send_html_error(&mut stream, 404, "Not Found", "链接不存在");
            }
        }
        let is_dl = req.query.split('&').any(|kv| kv == "download=1");
        return serve_file(&mut stream, &share.root, &req, &orig_name, is_dl);
    }

    // 目录分享：先 URL 解码，拒绝路径穿越，再做 canonicalize 前缀校验防符号链接逃逸
    let decoded_bytes = url_decode(sub_raw.trim_start_matches('/'), false);
    if decoded_bytes.contains(&0) {
        return send_html_error(&mut stream, 400, "Bad Request", "非法字符");
    }
    let rel = String::from_utf8_lossy(&decoded_bytes).to_string();
    let rel_clean = rel.trim_end_matches('/');
    for seg in rel_clean.split('/') {
        if seg == ".." || seg == "." {
            return send_html_error(&mut stream, 403, "Forbidden", "禁止访问父目录");
        }
    }

    let candidate = if rel_clean.is_empty() {
        share.root.clone()
    } else {
        share.root.join(rel_clean)
    };
    let canonical = match fs::canonicalize(&candidate) {
        Ok(c) => c,
        Err(_) => return send_html_error(&mut stream, 404, "Not Found", "文件不存在"),
    };
    if !canonical.starts_with(&share.root) {
        return send_html_error(&mut stream, 403, "Forbidden", "禁止越界访问");
    }
    let meta = match fs::metadata(&canonical) {
        Ok(m) => m,
        Err(_) => return send_html_error(&mut stream, 404, "Not Found", "文件不存在"),
    };
    if meta.is_dir() {
        let body = render_dir_listing(&state, &token, &share, rel_clean);
        return send_response(
            &mut stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            &[],
            body.as_bytes(),
            head_only,
        );
    }
    let is_dl = req.query.split('&').any(|kv| kv == "download=1");
    let name = canonical.file_name().map(|s| s.to_string_lossy().to_string());
    let fname = name.unwrap_or_else(|| "file".to_string());
    serve_file(&mut stream, &canonical, &req, &fname, is_dl);
}

fn state_dir() -> PathBuf {
    if let Ok(x) = std::env::var("XDG_STATE_HOME") {
        if !x.is_empty() {
            return PathBuf::from(x).join("share.yazi");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".local/state/share.yazi")
}

fn run_server() -> io::Result<()> {
    // 若已有存活的实例，直接退出避免重复
    let state_file = state_dir().join("state.json");
    if let Some((port, token)) = read_state_file(&state_file) {
        if http_ping(port, &token) {
            eprintln!("share.yazi 服务已在运行 (端口 {})", port);
            return Ok(());
        }
        let _ = fs::remove_file(&state_file);
    }

    unsafe {
        signal(SIGINT, on_signal as *const () as usize);
        signal(SIGTERM, on_signal as *const () as usize);
        signal(SIGPIPE, SIG_IGN);
    }

    let listener = TcpListener::bind("0.0.0.0:0")?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;

    let state = Arc::new(ServerState {
        shares: Mutex::new(HashMap::new()),
        port,
        admin_token: random_hex(32),
        lan_ip: lan_ip(),
        state_file: state_file.clone(),
    });
    save_state(&state);

    while RUNNING.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let st = Arc::clone(&state);
                thread::spawn(move || {
                    handle_client(stream, peer.ip(), st);
                });
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(200));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }

    let _ = fs::remove_file(&state_file);
    Ok(())
}


// ---------- 客户端工具（原生 socket，不依赖 curl）----------

fn http_request(
    port: u16,
    token: &str,
    method: &str,
    path: &str,
    form_body: Option<&str>,
) -> io::Result<(u16, String)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let body = form_body.unwrap_or("");
    let req = format!(
        "{} {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Admin-Token: {}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        method,
        path,
        port,
        token,
        body.as_bytes().len(),
        body
    );
    stream.write_all(req.as_bytes())?;
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp)?;
    let text = String::from_utf8_lossy(&resp).to_string();
    let (head, body_out) = text.split_once("\r\n\r\n").unwrap_or(("", text.as_str()));
    let status_line = head.lines().next().unwrap_or("");
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Ok((code, body_out.to_string()))
}

fn http_ping(port: u16, token: &str) -> bool {
    matches!(http_request(port, token, "GET", "/-/api/ping", None), Ok((200, _)))
}

fn read_state_file(path: &Path) -> Option<(u16, String)> {
    let content = fs::read_to_string(path).ok()?;
    let port_key = "\"port\":";
    let pk = content.find(port_key)?;
    let digits: String = content[pk + port_key.len()..]
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let port: u16 = digits.parse().ok()?;
    let token_key = "\"admin_token\": \"";
    let tk = content.find(token_key)?;
    let rest = &content[tk + token_key.len()..];
    let end = rest.find('"')?;
    Some((port, rest[..end].to_string()))
}

// ---------- 纯 Rust 交互式面板 ----------

fn copy_to_clipboard(text: &str) -> bool {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let mut candidates: Vec<Vec<&str>> = Vec::new();
    if session == "wayland" {
        candidates.push(vec!["wl-copy"]);
    }
    #[cfg(target_os = "macos")]
    candidates.push(vec!["pbcopy"]);
    candidates.push(vec!["xclip", "-selection", "clipboard"]);
    candidates.push(vec!["xsel", "-ib"]);

    for cmd in candidates {
        let child = Command::new(cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut c) = child {
            if let Some(mut stdin) = c.stdin.take() {
                if stdin.write_all(text.as_bytes()).is_ok() {
                    drop(stdin);
                    if c.wait().map(|s| s.success()).unwrap_or(false) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

struct RawGuard {
    saved: String,
}

fn stty_base() -> Vec<String> {
    let mut v = vec!["stty".to_string()];
    if cfg!(target_os = "macos") {
        v.push("-f".into());
    } else {
        v.push("-F".into());
    }
    v.push("/dev/tty".to_string());
    v
}

impl RawGuard {
    fn enter() -> Self {
        let saved = Command::new("stty")
            .args(&stty_base()[1..])
            .arg("-g")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let mut args = stty_base();
        args.extend([
            "-icanon".into(), "-echo".into(), "min".into(), "1".into(), "time".into(), "0".into(),
        ]);
        let _ = Command::new(&args[0]).args(&args[1..]).status();
        print!("\x1b[?1049h\x1b[?25l\x1b[H\x1b[J");
        let _ = io::stdout().flush();
        Self { saved }
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        if !self.saved.is_empty() {
            let mut args = stty_base();
            args.push(self.saved.clone());
            let _ = Command::new(&args[0]).args(&args[1..]).status();
        }
        print!("\x1b[?25h\x1b[?1049l");
        let _ = io::stdout().flush();
    }
}

#[derive(Clone)]
struct ShareRow {
    token: String,
    url: String,
    kind: String,
    path: String,
}

fn fetch_rows(port: u16, admin: &str) -> Vec<ShareRow> {
    let mut rows = Vec::new();
    if let Ok((200, body)) = http_request(port, admin, "GET", "/-/api/list", None) {
        for line in body.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() >= 4 {
                rows.push(ShareRow {
                    token: cols[0].to_string(),
                    url: cols[1].to_string(),
                    kind: cols[2].to_string(),
                    path: cols[3].to_string(),
                });
            }
        }
    }
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    rows
}

fn draw_panel(_guard: &mut RawGuard, rows: &[ShareRow], selected: usize, msg: &str) {
    use std::fmt::Write as _;
    let mut buf = String::new();
    let _ = write!(buf, "\x1b[H\x1b[J\x1b[1;36mshare.yazi 分享管理面板\x1b[0m   （共 {} 项）\r\n\r\n", rows.len());
    if rows.is_empty() {
        buf.push_str("  （当前没有进行中的分享）\r\n");
    } else {
        for (i, r) in rows.iter().enumerate() {
            let marker = if i == selected { "\x1b[48;5;237m\x1b[1;33m ▸ " } else { "   " };
            let kind_tag = if r.kind == "dir" { "[目录]" } else { "[文件]" };
            let _ = write!(buf, "{}{} \x1b[0m\x1b[4m{}\x1b[0m\r\n     \x1b[2m{}\x1b[0m\r\n", marker, kind_tag, r.path, r.url);
        }
    }
    let _ = write!(buf, "\r\n\x1b[33m{}\x1b[0m\r\n\x1b[2m↑↓/jk 移动  Enter 复制链接  d 取消  q 退出\x1b[0m", msg);
    let mut out = io::stdout();
    let _ = out.write_all(buf.as_bytes());
    let _ = out.flush();
}

#[repr(C)]
struct PollFd { fd: i32, events: i16, revents: i16 }
extern "C" { fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32; }

fn input_ready(timeout_ms: i32) -> bool {
    let mut pfd = PollFd { fd: 0, events: 1, revents: 0 };
    (unsafe { poll(&mut pfd as *mut PollFd, 1, timeout_ms) }) > 0
}

fn show_message_and_exit(msg: &str) {
    println!("{}\r\n（按回车或 5 秒后自动关闭）", msg);
    if input_ready(5000) {
        let mut b = [0u8; 1];
        let _ = io::stdin().read(&mut b);
    }
}

fn run_panel() -> io::Result<()> {
    let state_file = state_dir().join("state.json");
    let (port, admin) = match read_state_file(&state_file) {
        Some(t) if http_ping(t.0, &t.1) => t,
        _ => {
            show_message_and_exit("分享服务未在运行");
            return Ok(());
        }
    };
    let mut rows = fetch_rows(port, &admin);
    let mut guard = RawGuard::enter();
    if rows.is_empty() {
        drop(guard);
        show_message_and_exit("当前没有进行中的分享");
        return Ok(());
    }
    let mut input = io::stdin().lock();
    let mut selected = 0usize;
    let mut msg = String::from("就绪");
    draw_panel(&mut guard, &rows, selected, &msg);

    loop {
        let mut b = [0u8; 1];
        match input.read(&mut b) {
            Ok(1) => {}
            _ => break,
        }
        match b[0] {
            b'q' | 3 => break,
            27 => {
                if !input_ready(60) {
                    break; // 纯 ESC
                }
                let mut seq = [0u8; 8];
                match input.read(&mut seq) {
                    Ok(n) if n >= 2 && seq[0] == b'[' && (seq[1] == b'A' || seq[1] == b'B') => {
                        if seq[1] == b'A' && selected > 0 {
                            selected -= 1;
                        } else if seq[1] == b'B' && selected + 1 < rows.len() {
                            selected += 1;
                        }
                    }
                    _ => {}
                }
            }
            b'k' => { if selected > 0 { selected -= 1; } }
            b'j' => { if selected + 1 < rows.len() { selected += 1; } }
            13 | 10 => {
                if let Some(r) = rows.get(selected) {
                    msg = if copy_to_clipboard(&r.url) {
                        format!("已复制到剪贴板: {}", r.url)
                    } else {
                        format!("复制失败，链接: {}", r.url)
                    };
                }
            }
            b'd' | 24 => {
                if selected < rows.len() {
                    let tok = rows[selected].token.clone();
                    let body = format!("token={}", tok);
                    let _ = http_request(port, &admin, "POST", "/-/api/remove", Some(&body));
                    rows = fetch_rows(port, &admin);
                    if selected >= rows.len() && selected > 0 {
                        selected -= 1;
                    }
                    msg = "已取消所选分享".to_string();
                }
            }
            _ => {}
        }
        draw_panel(&mut guard, &rows, selected, &msg);
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "serve".to_string());
    match cmd.as_str() {
        "serve" => run_server(),
        "panel" => run_panel(),
        other => {
            eprintln!("未知子命令: {}\n用法: share-yazi [serve|panel]", other);
            std::process::exit(2);
        }
    }
}
