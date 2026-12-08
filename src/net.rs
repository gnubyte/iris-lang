//! Networking for Iris on std alone: an HTTP/1.1 client (plain TCP; https is delegated to the
//! system `curl`, because std has no TLS and we do not hand-roll crypto), a small blocking HTTP
//! server, a `ws://` WebSocket client (enough for localhost DevTools), and codec helpers.
//!
//! Every blocking operation is bounded by a timeout and every failure is an `Err(String)`.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_HEAD: usize = 64 * 1024; // header section of a request or response
const MAX_SERVER_BODY: usize = 64 << 20; // documented limit for incoming request bodies
const MAX_CLIENT_BODY: usize = 1 << 30; // sanity cap so a hostile peer cannot exhaust memory
const MAX_WS_MESSAGE: usize = 1 << 30;
const MAX_REDIRECTS: usize = 5;
const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(30);
const NO_CURL: &str = "https requires the system `curl` executable, which was not found";

// ---------------------------------------------------------------- small shared helpers

/// A poisoned lock only means another thread panicked; the queues and sockets inside stay usable.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// An expired socket timeout is `WouldBlock` on Unix and `TimedOut` on Windows.
fn is_timeout(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

/// `now + ms`, saturating. `Instant + Duration` panics on overflow, and a caller may well pass
/// `u64::MAX` to mean "practically forever".
fn after(ms: u64) -> Instant {
    let now = Instant::now();
    now.checked_add(Duration::from_millis(ms)).unwrap_or(now + Duration::from_secs(365 * 24 * 3600))
}

fn time_left(deadline: Instant) -> Result<Duration, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err("timed out".into())
    } else {
        Ok(left)
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// `thread::spawn` panics when the OS refuses a thread; this reports it instead.
fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<JoinHandle<T>, String> {
    thread::Builder::new().spawn(f).map_err(|e| format!("cannot start thread: {}", e))
}

/// Randomness for WebSocket keys/masks and temp names. Not a security boundary, so a xorshift
/// seeded from the clock, the pid and a process-wide counter is enough (and needs no crate).
fn rand_u64() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let salt = COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    let mut x = (nanos ^ salt ^ ((std::process::id() as u64) << 32)) | 1;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

// ---------------------------------------------------------------- codecs

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let byte = |i: usize| *chunk.get(i).unwrap_or(&0) as u32;
        let n = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..4 {
            // A chunk of k bytes yields k+1 significant characters; the rest is padding.
            out.push(if i <= chunk.len() { B64[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// Ignores whitespace, accepts missing padding and (as a convenience) the URL-safe alphabet.
pub fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3 + 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ if c.is_ascii_whitespace() => continue,
            _ => return Err(format!("invalid base64 character {:?}", c as char)),
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    if bits == 6 {
        return Err("truncated base64 input".into()); // one dangling character cannot encode a byte
    }
    Ok(out)
}

/// Percent-encodes everything except the RFC 3986 unreserved characters.
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// `+` becomes a space, `%XX` a byte; malformed escapes are kept literally; invalid UTF-8 is replaced.
pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push(hi << 4 | lo);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse "a=1&b=x%20y" (query string or form body) into pairs in order.
pub fn parse_query(s: &str) -> Vec<(String, String)> {
    let s = s.strip_prefix('?').unwrap_or(s);
    s.split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            (url_decode(k), url_decode(v))
        })
        .collect()
}

// ---------------------------------------------------------------- URLs and headers

struct Url {
    scheme: &'static str,
    host: String, // without the brackets of an IPv6 literal
    port: u16,
    target: String, // path + query, always starts with '/', safe to put on a request line
}

impl Url {
    fn parse(url: &str, allowed: &[&'static str]) -> Result<Url, String> {
        // Error messages never echo the URL itself: its path or query may hold credentials.
        let (scheme, rest) = url.trim().split_once("://").ok_or_else(|| format!("invalid URL (expected {}://...)", allowed.join(":// or ")))?;
        let scheme = allowed
            .iter()
            .copied()
            .find(|s| s.eq_ignore_ascii_case(scheme))
            .ok_or_else(|| format!("unsupported URL scheme {:?} (expected {})", scheme, allowed.join(" or ")))?;
        let rest = rest.split('#').next().unwrap_or(""); // fragments never go on the wire
        let cut = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(cut);
        if authority.contains('@') {
            return Err("credentials inside a URL are not supported; send an Authorization header".into());
        }
        let (host, port) = match authority.rfind(':') {
            Some(i) if !authority[i..].contains(']') => {
                let port = authority[i + 1..].parse::<u16>().map_err(|_| "invalid port in URL".to_string())?;
                (&authority[..i], port)
            }
            _ => (authority, if scheme == "https" { 443 } else { 80 }),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        // The host ends up in a Host header and in DNS; refusing odd bytes here blocks header injection.
        if host.is_empty() || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b)) {
            return Err("invalid host in URL".into());
        }
        // Escape whatever would break a request line (spaces, control bytes, non-ASCII).
        let mut target = String::from(if tail.starts_with('/') { "" } else { "/" });
        for b in tail.bytes() {
            if b <= 0x20 || b >= 0x7F {
                target.push_str(&format!("%{:02X}", b));
            } else {
                target.push(b as char);
            }
        }
        Ok(Url { scheme, host: host.to_string(), port, target })
    }

    /// `host[:port]` as it belongs in a Host header (default port omitted, IPv6 bracketed).
    fn authority(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        match (self.scheme, self.port) {
            ("https", 443) | ("http", 80) | ("ws", 80) => host,
            (_, port) => format!("{}:{}", host, port),
        }
    }

    fn origin(&self) -> String {
        format!("{}://{}", self.scheme, self.authority())
    }

    fn full(&self) -> String {
        format!("{}{}", self.origin(), self.target)
    }

    /// Resolve a `Location` header against this URL (absolute, scheme-relative, rooted or relative).
    fn join(&self, location: &str, allowed: &[&'static str]) -> Result<Url, String> {
        let loc = location.trim();
        let path = self.target.split('?').next().unwrap_or("/");
        let has_scheme = loc.split_once("://").is_some_and(|(s, _)| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()));
        let absolute = if has_scheme {
            loc.to_string()
        } else if loc.starts_with("//") {
            format!("{}:{}", self.scheme, loc)
        } else if loc.starts_with('/') {
            format!("{}{}", self.origin(), loc)
        } else if loc.starts_with('?') {
            format!("{}{}{}", self.origin(), path, loc)
        } else {
            format!("{}{}{}", self.origin(), &path[..path.rfind('/').map_or(0, |i| i + 1)], loc)
        };
        Url::parse(&absolute, allowed)
    }
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// Headers that describe message framing are always ours: a caller-supplied Content-Length or
/// Transfer-Encoding that disagrees with the bytes we actually send would corrupt the exchange.
fn is_framing(name: &str) -> bool {
    ["content-length", "transfer-encoding", "connection"].iter().any(|h| name.eq_ignore_ascii_case(h))
}

/// Header names/values are written verbatim, so CR/LF in them would let a caller-controlled
/// string smuggle extra headers (or, for curl, extra config lines).
fn check_header(name: &str, value: &str) -> Result<(), String> {
    let bad_name = name.is_empty() || name.bytes().any(|b| b <= b' ' || b == b':' || b >= 0x7F);
    if bad_name || value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
        return Err(format!("invalid HTTP header {:?}", name));
    }
    Ok(())
}

/// Split a header section into its first line and the `Name: value` pairs after it.
fn parse_head(head: &str) -> (String, Vec<(String, String)>) {
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("").trim().to_string();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    (first, headers)
}

fn parse_response_head(head: &str) -> Result<(u16, Vec<(String, String)>), String> {
    let (first, headers) = parse_head(head);
    let mut parts = first.split_whitespace();
    match (parts.next(), parts.next().and_then(|s| s.parse::<u16>().ok())) {
        (Some(version), Some(status)) if version.starts_with("HTTP/") => Ok((status, headers)),
        _ => Err("malformed HTTP response".into()),
    }
}

// ---------------------------------------------------------------- socket plumbing

enum Limit {
    Until(Instant),  // client side: one deadline for the whole exchange
    Idle(Duration), // server side: each read must make progress within this long
}

/// A socket plus a read buffer, so header parsing may over-read without losing body bytes.
struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
    limit: Limit,
}

impl Conn {
    /// Read more bytes into `buf`; `Ok(0)` means the peer closed the connection.
    fn fill(&mut self) -> Result<usize, String> {
        let timeout = match self.limit {
            Limit::Until(deadline) => time_left(deadline)?,
            Limit::Idle(idle) => idle,
        };
        self.stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        let mut tmp = [0u8; 16 * 1024];
        loop {
            match self.stream.read(&mut tmp) {
                Ok(n) => {
                    self.buf.extend_from_slice(&tmp[..n]);
                    return Ok(n);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if is_timeout(&e) => return Err("timed out".into()),
                Err(e) => return Err(format!("read failed: {}", e)),
            }
        }
    }

    /// Everything up to and including the blank line that ends an HTTP header section.
    fn read_head(&mut self) -> Result<String, String> {
        let mut scanned = 0;
        loop {
            if let Some(i) = find(&self.buf[scanned..], b"\r\n\r\n") {
                let head: Vec<u8> = self.buf.drain(..scanned + i + 4).collect();
                return Ok(String::from_utf8_lossy(&head).into_owned());
            }
            if self.buf.len() > MAX_HEAD {
                return Err("header section too large".into());
            }
            scanned = self.buf.len().saturating_sub(3); // the terminator may straddle two reads
            if self.fill()? == 0 {
                return Err("connection closed before the headers were complete".into());
            }
        }
    }

    fn read_line(&mut self) -> Result<String, String> {
        loop {
            if let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                return Ok(String::from_utf8_lossy(&line).trim_end().to_string());
            }
            if self.buf.len() > MAX_HEAD {
                return Err("line too long".into());
            }
            if self.fill()? == 0 {
                return Err("connection closed mid-body".into());
            }
        }
    }

    fn read_exact(&mut self, mut need: usize, out: &mut Vec<u8>) -> Result<(), String> {
        loop {
            let take = need.min(self.buf.len());
            out.extend(self.buf.drain(..take));
            need -= take;
            if need == 0 {
                return Ok(());
            }
            if self.fill()? == 0 {
                return Err("connection closed mid-body".into());
            }
        }
    }

    /// Body framing shared by requests and responses: chunked, else Content-Length, else
    /// (responses only) everything until the peer closes.
    fn read_body(&mut self, headers: &[(String, String)], max: usize, until_close: bool) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let chunked = header(headers, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
        if chunked {
            loop {
                let line = self.read_line()?;
                let size = line.split(';').next().unwrap_or("").trim(); // chunk extensions are ignored
                let size = usize::from_str_radix(size, 16).map_err(|_| "malformed chunked encoding".to_string())?;
                if size > max - out.len() {
                    return Err("body too large".into());
                }
                if size == 0 {
                    // Optional trailers up to a blank line; the body is already complete, so a
                    // peer that closes early here is not an error.
                    while self.read_line().is_ok_and(|l| !l.is_empty()) {}
                    return Ok(out);
                }
                self.read_exact(size, &mut out)?;
                self.read_line()?; // CRLF after the chunk data
            }
        }
        if let Some(len) = header(headers, "content-length") {
            let len = len.trim().parse::<u64>().map_err(|_| "malformed Content-Length".to_string())?;
            if len > max as u64 {
                return Err("body too large".into());
            }
            self.read_exact(len as usize, &mut out)?;
        } else if until_close {
            out.append(&mut self.buf);
            while self.fill()? > 0 {
                if self.buf.len() > max - out.len() {
                    return Err("body too large".into());
                }
                out.append(&mut self.buf);
            }
        }
        Ok(out)
    }
}

fn write_all(stream: &mut TcpStream, mut data: &[u8], deadline: Instant) -> Result<(), String> {
    while !data.is_empty() {
        stream.set_write_timeout(Some(time_left(deadline)?)).map_err(|e| e.to_string())?;
        match stream.write(data) {
            Ok(0) => return Err("connection closed while sending".into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if is_timeout(&e) => return Err("timed out".into()),
            Err(e) => return Err(format!("send failed: {}", e)),
        }
    }
    Ok(())
}

fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, String> {
    let mut addrs: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => {
            // getaddrinfo cannot be given a timeout, so resolve on a helper thread and stop
            // waiting for it at the deadline.
            let (tx, rx) = mpsc::channel();
            let name = host.to_string();
            spawn(move || {
                let _ = tx.send((name.as_str(), port).to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
            })?;
            match rx.recv_timeout(time_left(deadline)?) {
                Ok(Ok(addrs)) => addrs,
                Ok(Err(e)) => return Err(format!("cannot resolve {}: {}", host, e)),
                Err(_) => return Err(format!("timed out resolving {}", host)),
            }
        }
    };
    // IPv4 first: "localhost" usually resolves to ::1 as well, and on Windows a refused loopback
    // connect takes ~2 s to fail, which would stall every request to an IPv4-only local server.
    addrs.sort_by_key(|a| a.is_ipv6());
    let mut last = format!("cannot resolve {}", host);
    for (i, addr) in addrs.iter().enumerate() {
        let share = time_left(deadline)? / (addrs.len() - i) as u32; // leave time for the other addresses
        match TcpStream::connect_timeout(addr, share.max(Duration::from_millis(1))) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(e) if is_timeout(&e) => last = format!("timed out connecting to {}", addr),
            Err(e) => last = format!("cannot connect to {}: {}", addr, e),
        }
    }
    Err(last)
}

// ---------------------------------------------------------------- HTTP client

/// `url` is http:// or https://. Plain http is spoken directly over a `TcpStream` (HTTP/1.1,
/// `Connection: close`, Content-Length and chunked decoding); https is delegated to the system
/// `curl`. `timeout_ms` bounds the whole call, redirects included. GET follows up to 5 redirects.
///
/// Defaults sent: `Host`, `User-Agent: iris/0.1`, and `Content-Length` when `body` is `Some`.
/// Caller headers override the defaults, except the framing headers (`Content-Length`,
/// `Transfer-Encoding`, `Connection`), which are always derived from what is really sent.
/// A redirect to another origin keeps only the caller's `Accept*` and `User-Agent` headers, so
/// API keys are never forwarded to a host the caller did not name.
///
/// Bodies come back exactly as sent (no content decoding, since no `Accept-Encoding` is offered).
/// The plain-http path connects directly and ignores proxy environment variables; curl honours them.
pub fn http_request(method: &str, url: &str, headers: &[(String, String)], body: Option<&[u8]>, timeout_ms: u64) -> Result<HttpResponse, String> {
    const SCHEMES: &[&str] = &["http", "https"];
    let method = method.trim().to_ascii_uppercase();
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(format!("invalid HTTP method {:?}", method));
    }
    for (name, value) in headers {
        check_header(name, value)?;
    }
    let deadline = after(timeout_ms.max(1));
    let mut url = Url::parse(url, SCHEMES)?;
    let mut headers = headers.to_vec();
    for _ in 0..=MAX_REDIRECTS {
        let result = match url.scheme {
            "https" => curl_request(&method, &url, &headers, body, deadline),
            _ => plain_request(&method, &url, &headers, body, deadline),
        };
        // Name the origin only: paths and queries can carry secrets that should not end up in logs.
        let resp = result.map_err(|e| if e == NO_CURL { e } else { format!("{} {}: {}", method, url.origin(), e) })?;
        let redirect = method == "GET" && matches!(resp.status, 301 | 302 | 303 | 307 | 308);
        let next = match resp.header("location") {
            Some(location) if redirect => url.join(location, SCHEMES)?,
            _ => return Ok(resp),
        };
        if next.origin() != url.origin() {
            headers.retain(|(k, _)| k.to_ascii_lowercase().starts_with("accept") || k.eq_ignore_ascii_case("user-agent"));
        }
        url = next;
    }
    Err(format!("{} {}: too many redirects", method, url.origin()))
}

fn plain_request(method: &str, url: &Url, headers: &[(String, String)], body: Option<&[u8]>, deadline: Instant) -> Result<HttpResponse, String> {
    let mut stream = connect(&url.host, url.port, deadline)?;
    let mut head = format!("{} {} HTTP/1.1\r\n", method, url.target);
    if header(headers, "host").is_none() {
        head.push_str(&format!("Host: {}\r\n", url.authority()));
    }
    if header(headers, "user-agent").is_none() {
        head.push_str("User-Agent: iris/0.1\r\n");
    }
    for (k, v) in headers.iter().filter(|(k, _)| !is_framing(k)) {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    write_all(&mut stream, head.as_bytes(), deadline)?;
    write_all(&mut stream, body.unwrap_or(&[]), deadline)?;

    let mut conn = Conn { stream, buf: Vec::new(), limit: Limit::Until(deadline) };
    loop {
        let (status, headers) = parse_response_head(&conn.read_head()?)?;
        if (100..200).contains(&status) {
            continue; // interim response (100 Continue, 103 Early Hints): the real one follows
        }
        let bodyless = method == "HEAD" || status == 204 || status == 304;
        let body = if bodyless { Vec::new() } else { conn.read_body(&headers, MAX_CLIENT_BODY, true)? };
        return Ok(HttpResponse { status, headers, body });
    }
}

/// Removes the directory (and the request body inside it) however the request ends.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Wait for a child to exit, killing it at the deadline (`Child::wait` itself cannot time out).
fn wait_child(child: &mut Child, deadline: Instant) -> Result<ExitStatus, String> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out".into());
            }
            Err(e) => return Err(format!("cannot wait for child process: {}", e)),
        }
    }
}

/// One https request through the system curl.
///
/// SECURITY: argv is readable by every process on the machine, so it carries nothing about the
/// request. URL and headers (API keys!) reach curl as a config file on stdin (`-K -`). The body
/// cannot share stdin with the config, so it is written to a file inside a private (0700 on Unix),
/// freshly created temp directory that is removed when the request ends; curl runs with that
/// directory as its cwd and reads the body by relative name, which also keeps temp paths with
/// non-ASCII characters out of curl's config parser.
fn curl_request(method: &str, url: &Url, headers: &[(String, String)], body: Option<&[u8]>, deadline: Instant) -> Result<HttpResponse, String> {
    let left = time_left(deadline)?;
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    // globoff: send [] {} in URLs literally. suppress-connect-headers: a proxy's CONNECT reply
    // must not be mistaken for the response. Redirects are followed by our caller, not by curl.
    let mut cfg = String::from("silent\nshow-error\ninclude\ngloboff\nsuppress-connect-headers\n");
    // Clamped: 0 would mean "no limit" to curl, and it rejects values beyond a 32-bit millisecond count.
    cfg.push_str(&format!("max-time = {:.3}\nurl = {}\n", left.as_secs_f64().clamp(0.001, 2_000_000.0), quote(&url.full())));
    match method {
        "HEAD" => cfg.push_str("head\n"), // `-X HEAD` would make curl wait for a body
        _ => cfg.push_str(&format!("request = {}\n", quote(method))),
    }
    if header(headers, "user-agent").is_none() {
        cfg.push_str("user-agent = \"iris/0.1\"\n");
    }
    for (k, v) in headers.iter().filter(|(k, _)| !is_framing(k)) {
        // curl syntax: "Name;" sends an empty value, whereas "Name:" would remove the header.
        let line = if v.is_empty() { format!("{};", k) } else { format!("{}: {}", k, v) };
        cfg.push_str(&format!("header = {}\n", quote(&line)));
    }
    let mut dir = None;
    if let Some(body) = body {
        // Stop curl from adding headers the plain-http path does not send (a form Content-Type,
        // and Expect: 100-continue, which can stall large uploads for a second).
        for auto in ["Content-Type", "Expect"].iter().filter(|h| header(headers, h).is_none()) {
            cfg.push_str(&format!("header = \"{}:\"\n", auto));
        }
        let path = std::env::temp_dir().join(format!("iris-http-{}-{:016x}", std::process::id(), rand_u64()));
        // A non-recursive create fails if the path exists, so nobody can pre-plant the directory.
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path).map_err(|e| format!("cannot create temp dir: {}", e))?;
        let guard = TempDir(path);
        std::fs::write(guard.0.join("body"), body).map_err(|e| format!("cannot write request body: {}", e))?;
        cfg.push_str("data-binary = \"@body\"\n");
        dir = Some(guard);
    }

    // On Windows prefer the OS-shipped binary over whatever `curl` comes first on PATH.
    let system_curl = std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32").join("curl.exe"));
    let exe = system_curl.filter(|p| cfg!(windows) && p.is_file()).unwrap_or_else(|| PathBuf::from("curl"));
    let mut cmd = Command::new(exe);
    // -q first: ignore ~/.curlrc, whose options could change what the output looks like.
    cmd.args(["-q", "-K", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = &dir {
        cmd.current_dir(&dir.0);
    }
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // CREATE_NO_WINDOW: no console flash under a GUI host
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        ErrorKind::NotFound => NO_CURL.to_string(),
        _ => format!("cannot start curl: {}", e),
    })?;

    // Pipes have no read timeout, so drain them on helper threads and enforce the deadline by
    // waiting on a channel; killing curl closes the pipes and ends the threads.
    let hard_deadline = deadline.checked_add(Duration::from_secs(2)).unwrap_or(deadline); // curl's own max-time fires first and explains itself better
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (tx, rx) = mpsc::channel();
    let readers = spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.map(|mut s| s.read_to_end(&mut out));
        let _ = tx.send(out);
    })
    .and_then(|_| {
        spawn(move || {
            let mut err = Vec::new();
            let _ = stderr.map(|mut s| s.read_to_end(&mut err));
            err
        })
    });
    let err_reader = match readers {
        Ok(handle) => handle,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    // curl acts only once it has read its config to EOF; a failed write means it already died,
    // and its exit status below tells why.
    let _ = stdin.map(|mut s| s.write_all(cfg.as_bytes()));
    let out = match rx.recv_timeout(hard_deadline.saturating_duration_since(Instant::now())) {
        Ok(out) => out,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("timed out".into());
        }
    };
    let status = wait_child(&mut child, hard_deadline)?;
    let err = err_reader.join().unwrap_or_default();
    drop(dir);
    if !status.success() {
        let msg = String::from_utf8_lossy(&err).trim().to_string();
        return Err(if msg.is_empty() { format!("curl failed ({})", status) } else { msg });
    }
    let mut rest = &out[..];
    loop {
        let end = find(rest, b"\r\n\r\n").ok_or("malformed response from curl")? + 4;
        let (status, headers) = parse_response_head(&String::from_utf8_lossy(&rest[..end]))?;
        rest = &rest[end..];
        if !(100..200).contains(&status) {
            return Ok(HttpResponse { status, headers, body: rest.to_vec() });
        }
    }
}

// ---------------------------------------------------------------- HTTP server

pub struct ServerRequest {
    pub id: u64,
    pub method: String,
    /// Raw request path without the query (not percent-decoded).
    pub path: String,
    /// Raw query string without the '?'.
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// State shared between the server handle, the accept thread and the per-connection threads.
struct Shared {
    /// Connections whose request was delivered and still awaits `respond` (bool: HEAD request).
    pending: Mutex<HashMap<u64, (TcpStream, bool)>>,
    next_id: AtomicU64,
    stop: AtomicBool,
}

pub struct HttpServer {
    port: u16,
    wake: SocketAddr,
    // `Receiver` is not `Sync`; the mutex makes the whole server shareable between threads.
    requests: Mutex<Receiver<ServerRequest>>,
    shared: Arc<Shared>,
    accept: Mutex<Option<JoinHandle<()>>>,
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        // Clients only look at the number; for the rest name at least the class.
        _ => match status / 100 {
            1 => "Informational",
            2 => "Success",
            3 => "Redirection",
            4 => "Client Error",
            _ => "Server Error",
        },
    }
}

fn write_response(stream: &mut TcpStream, status: u16, headers: &[(String, String)], body: &[u8], head_request: bool) -> Result<(), String> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", status, reason(status));
    for (k, v) in headers.iter().filter(|(k, _)| !is_framing(k)) {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    let no_content = status < 200 || status == 204; // these must not even carry a Content-Length
    if !no_content {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    let deadline = Instant::now() + SERVER_IO_TIMEOUT;
    write_all(stream, head.as_bytes(), deadline)?;
    if !(no_content || head_request || status == 304) {
        write_all(stream, body, deadline)?;
    }
    // Half-close so the client sees a clean end of response rather than a reset.
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

/// Read one request from a fresh connection and hand it to `next_request`. Runs on its own thread.
fn serve_connection(stream: TcpStream, shared: Arc<Shared>, tx: Sender<ServerRequest>) {
    let _ = stream.set_nodelay(true);
    let mut conn = Conn { stream, buf: Vec::new(), limit: Limit::Idle(SERVER_IO_TIMEOUT) };
    let reject = |conn: &mut Conn, status: u16| {
        let _ = write_response(&mut conn.stream, status, &[], reason(status).as_bytes(), false);
    };
    let head = match conn.read_head() {
        Ok(head) => head,
        Err(e) if e.contains("too large") => return reject(&mut conn, 431),
        Err(_) => return, // the client went away or stalled: nothing to answer
    };
    let (first, headers) = parse_head(&head);
    let mut parts = first.split_whitespace();
    let (method, target) = match (parts.next(), parts.next(), parts.next()) {
        (Some(method), Some(target), Some(version)) if version.starts_with("HTTP/") => (method, target),
        _ => return reject(&mut conn, 400),
    };
    // Proxies may send the absolute form ("GET http://host/path"); keep only the path part.
    let target = match target.split_once("://") {
        Some((_, rest)) if !target.starts_with('/') => rest.find('/').map_or("/", |i| &rest[i..]),
        _ => target,
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if header(&headers, "expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) {
        // Without this, clients such as curl hold a large body back for about a second.
        let _ = write_all(&mut conn.stream, b"HTTP/1.1 100 Continue\r\n\r\n", Instant::now() + SERVER_IO_TIMEOUT);
    }
    let body = match conn.read_body(&headers, MAX_SERVER_BODY, false) {
        Ok(body) => body,
        Err(e) if e.contains("too large") => return reject(&mut conn, 413),
        Err(e) if e.contains("malformed") => return reject(&mut conn, 400),
        Err(_) => return,
    };
    let id = shared.next_id.fetch_add(1, Ordering::SeqCst);
    let request = ServerRequest { id, method: method.to_string(), path: path.to_string(), query: query.to_string(), headers, body };
    // Park the socket before announcing the request, so an immediate `respond` finds it.
    lock(&shared.pending).insert(id, (conn.stream, method == "HEAD"));
    if tx.send(request).is_err() {
        lock(&shared.pending).remove(&id); // the server was dropped meanwhile
    }
}

impl HttpServer {
    /// `addr` is e.g. "127.0.0.1:8080"; port 0 picks a free port.
    pub fn bind(addr: &str) -> Result<HttpServer, String> {
        let listener = TcpListener::bind(addr).map_err(|e| format!("cannot listen on {}: {}", addr, e))?;
        let mut wake = listener.local_addr().map_err(|e| e.to_string())?;
        let port = wake.port();
        if wake.ip().is_unspecified() {
            // 0.0.0.0 / :: cannot be connected to; shutdown() pokes the loopback address instead.
            wake.set_ip(if wake.is_ipv4() { IpAddr::from([127, 0, 0, 1]) } else { IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1]) });
        }
        let shared = Arc::new(Shared { pending: Mutex::new(HashMap::new()), next_id: AtomicU64::new(1), stop: AtomicBool::new(false) });
        let (tx, rx) = mpsc::channel();
        let state = shared.clone();
        let accept = spawn(move || {
            for stream in listener.incoming() {
                if state.stop.load(Ordering::SeqCst) {
                    break; // dropping the listener closes the port
                }
                match stream {
                    Ok(stream) => {
                        let (state, tx) = (state.clone(), tx.clone());
                        let _ = spawn(move || serve_connection(stream, state, tx));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)), // e.g. out of descriptors: do not spin
                }
            }
        })?;
        Ok(HttpServer { port, wake, requests: Mutex::new(rx), shared, accept: Mutex::new(Some(accept)) })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Blocks until a request arrives, the timeout passes (`None` = wait indefinitely), or the
    /// server is shut down with nothing left in the queue.
    pub fn next_request(&self, timeout_ms: Option<u64>) -> Option<ServerRequest> {
        let deadline = timeout_ms.map(after);
        loop {
            // Wait in short slices: that lets shutdown() release waiters and keeps one waiter
            // from holding the receiver lock for long while other threads want a turn.
            let slice = deadline.map_or(Duration::from_millis(50), |d| d.saturating_duration_since(Instant::now()).min(Duration::from_millis(50)));
            match lock(&self.requests).recv_timeout(slice) {
                Ok(request) => return Some(request),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => {
                    if self.shared.stop.load(Ordering::SeqCst) || deadline.is_some_and(|d| Instant::now() >= d) {
                        return None;
                    }
                }
            }
        }
    }

    /// Writes the response for request `id` and closes the connection. Adds `Content-Length`
    /// and `Connection: close`; each request can be answered once.
    pub fn respond(&self, id: u64, status: u16, headers: &[(String, String)], body: &[u8]) -> Result<(), String> {
        for (name, value) in headers {
            check_header(name, value)?; // before taking the connection, so the caller can still retry
        }
        let entry = lock(&self.shared.pending).remove(&id);
        let (mut stream, head_request) = entry.ok_or_else(|| format!("no pending request with id {}", id))?;
        write_response(&mut stream, status, headers, body, head_request)
    }

    /// Stops accepting connections and frees the port. Requests already delivered can still be
    /// answered. Idempotent; also runs on drop.
    pub fn shutdown(&self) {
        if self.shared.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // accept() cannot time out in std, so poke it with a throwaway connection to make the
        // accept loop notice the stop flag, then give it a moment to release the port.
        let _ = TcpStream::connect_timeout(&self.wake, Duration::from_millis(250));
        if let Some(handle) = lock(&self.accept).take() {
            let start = Instant::now();
            while !handle.is_finished() && start.elapsed() < Duration::from_millis(500) {
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------- WebSocket client

/// Minimal RFC 6455 client for `ws://` URLs (text messages; no TLS, no extensions).
pub struct WebSocket {
    stream: TcpStream,
    /// Bytes received but not yet consumed as whole frames. This buffer is what makes a timeout
    /// in the middle of a frame harmless: the partial frame simply waits here for the rest.
    buf: Vec<u8>,
    /// Payload of a fragmented message collected so far (`Some` while one is in progress).
    partial: Option<Vec<u8>>,
    /// Bound for writes, taken from the connect timeout.
    timeout_ms: u64,
    closed: bool,
}

impl WebSocket {
    /// Opens `ws://host[:port]/path`. Deliberately sends no `Origin` header: browsers' DevTools
    /// endpoints reject connections that carry one.
    pub fn connect(url: &str, timeout_ms: u64) -> Result<WebSocket, String> {
        let timeout_ms = timeout_ms.max(1);
        let deadline = after(timeout_ms);
        let url = Url::parse(url, &["ws"])?;
        let fail = |e: String| format!("websocket {}: {}", url.authority(), e);
        let mut stream = connect(&url.host, url.port, deadline).map_err(fail)?;
        let key = base64_encode(&[rand_u64().to_be_bytes(), rand_u64().to_be_bytes()].concat());
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            url.target,
            url.authority(),
            key
        );
        write_all(&mut stream, request.as_bytes(), deadline).map_err(fail)?;
        let mut conn = Conn { stream, buf: Vec::new(), limit: Limit::Until(deadline) };
        let (status, headers) = parse_response_head(&conn.read_head().map_err(fail)?).map_err(fail)?;
        // The Sec-WebSocket-Accept digest is not verified: that needs SHA-1, and it only guards
        // against confused HTTP caches, which is not a concern for a direct local connection.
        if status != 101 || !header(&headers, "upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket")) {
            return Err(fail(format!("handshake refused (HTTP {})", status)));
        }
        // Frames may arrive right behind the handshake; whatever was over-read stays in `buf`.
        Ok(WebSocket { stream: conn.stream, buf: conn.buf, partial: None, timeout_ms, closed: false })
    }

    /// Client frames must be masked (RFC 6455 section 5.3).
    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        if self.closed {
            return Err("websocket is closed".into());
        }
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode); // FIN: we never fragment
        match payload.len() {
            n if n < 126 => frame.push(0x80 | n as u8),
            n if n <= 0xFFFF => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        let mask = (rand_u64() as u32).to_be_bytes();
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
        write_all(&mut self.stream, &frame, after(self.timeout_ms)).map_err(|e| format!("websocket: {}", e))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send_frame(0x1, text.as_bytes())
    }

    /// Remove one complete frame from `buf` as (fin, opcode, payload); `None` = need more bytes.
    fn pop_frame(&mut self) -> Result<Option<(bool, u8, Vec<u8>)>, String> {
        let b = &self.buf;
        if b.len() < 2 {
            return Ok(None);
        }
        let (fin, opcode, masked) = (b[0] & 0x80 != 0, b[0] & 0x0F, b[1] & 0x80 != 0);
        let (len_bytes, mut len) = match b[1] & 0x7F {
            126 => (2, 0u64),
            127 => (8, 0u64),
            n => (0, n as u64),
        };
        let start = 2 + len_bytes + if masked { 4 } else { 0 };
        if b.len() < start {
            return Ok(None);
        }
        for &byte in &b[2..2 + len_bytes] {
            len = len << 8 | byte as u64;
        }
        if len > MAX_WS_MESSAGE as u64 {
            return Err("websocket: frame too large".into());
        }
        let end = start + len as usize;
        if b.len() < end {
            return Ok(None); // checked from the header alone, so waiting for a big frame stays cheap
        }
        let mut payload = b[start..end].to_vec();
        if masked {
            let mask = [b[start - 4], b[start - 3], b[start - 2], b[start - 1]];
            payload.iter_mut().enumerate().for_each(|(i, byte)| *byte ^= mask[i & 3]);
        }
        self.buf.drain(..end);
        Ok(Some((fin, opcode, payload)))
    }

    /// Pull more bytes from the socket into `buf`; `Ok(false)` = nothing arrived in time. Once
    /// the deadline has passed this still makes one non-blocking attempt, so `recv_text(0)`
    /// works as a pure poll of what the OS has already received.
    fn fill(&mut self, deadline: Instant) -> Result<bool, String> {
        let left = deadline.saturating_duration_since(Instant::now());
        let poll = left.is_zero();
        let mut tmp = [0u8; 64 * 1024];
        let prepared = if poll { self.stream.set_nonblocking(true) } else { self.stream.set_read_timeout(Some(left)) };
        let result = prepared.and_then(|_| self.stream.read(&mut tmp));
        let restored = if poll { self.stream.set_nonblocking(false) } else { Ok(()) };
        match (result, restored) {
            (Ok(0), _) => {
                self.closed = true;
                Err("websocket: connection closed by peer".into())
            }
            (Ok(n), Ok(())) => {
                self.buf.extend_from_slice(&tmp[..n]);
                Ok(true)
            }
            (Err(e), Ok(())) if e.kind() == ErrorKind::Interrupted => Ok(true),
            (Err(e), Ok(())) if is_timeout(&e) => Ok(false),
            // A real I/O error, or a socket stuck in non-blocking mode: either way unusable now.
            (Err(e), _) | (_, Err(e)) => {
                self.closed = true;
                Err(format!("websocket: read failed: {}", e))
            }
        }
    }

    /// Next text message, or `Ok(None)` if none completes within `timeout_ms` (0 = just poll).
    /// A timeout never loses data: partial frames stay buffered for the next call. Reassembles
    /// fragmented messages, answers pings, and returns `Err` once the connection is closed.
    pub fn recv_text(&mut self, timeout_ms: u64) -> Result<Option<String>, String> {
        if self.closed {
            return Err("websocket is closed".into());
        }
        let deadline = after(timeout_ms);
        loop {
            while let Some((fin, opcode, payload)) = self.pop_frame()? {
                match opcode {
                    0x0..=0x2 => {
                        // A data frame continues the message in progress (0x0) or starts one.
                        let mut message = match (opcode, self.partial.take()) {
                            (0x0, Some(partial)) => partial,
                            (0x0, None) => return Err("websocket: unexpected continuation frame".into()),
                            _ => Vec::new(),
                        };
                        if payload.len() > MAX_WS_MESSAGE - message.len() {
                            return Err("websocket: message too large".into());
                        }
                        if message.is_empty() {
                            message = payload; // the common unfragmented case: no copy
                        } else {
                            message.extend_from_slice(&payload);
                        }
                        if !fin {
                            self.partial = Some(message);
                            continue;
                        }
                        let text = String::from_utf8(message).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                        return Ok(Some(text));
                    }
                    0x8 => {
                        let _ = self.send_frame(0x8, &payload); // echo the close, as the RFC asks
                        self.closed = true;
                        let _ = self.stream.shutdown(Shutdown::Both);
                        return Err("websocket: closed by peer".into());
                    }
                    0x9 => self.send_frame(0xA, &payload)?, // ping -> pong
                    0xA => {}                              // unsolicited pong: ignore
                    _ => return Err(format!("websocket: unsupported opcode {}", opcode)),
                }
            }
            if !self.fill(deadline)? {
                return Ok(None);
            }
        }
    }

    /// Sends a close frame (best effort) and shuts the socket down. Idempotent; also runs on drop.
    pub fn close(&mut self) {
        if !self.closed {
            self.timeout_ms = self.timeout_ms.min(500); // never linger over a goodbye
            let _ = self.send_frame(0x8, &1000u16.to_be_bytes());
            self.closed = true;
            let _ = self.stream.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(k: &str, v: &str) -> (String, String) {
        (k.to_string(), v.to_string())
    }

    /// Production only reaches the curl transport through https. Driving it against a local
    /// plain-http server checks the stdin config, the body hand-off and the output parsing
    /// without needing the network. Skipped when the machine has no curl.
    #[test]
    fn curl_transport() {
        let server = HttpServer::bind("127.0.0.1:0").unwrap();
        let far = || Instant::now() + Duration::from_secs(20);
        let url = |tail: &str| Url::parse(&format!("http://127.0.0.1:{}{}", server.port(), tail), &["http"]).unwrap();

        // Awkward header values, glob characters in the URL, and a binary body (NUL, CR, LF, Ctrl-Z).
        let body: Vec<u8> = (0..=255u8).cycle().take(100_000).collect();
        let (target, sent) = (url("/echo path?q=[1]{2}"), body.clone());
        let client = thread::spawn(move || {
            let headers = [pair("X-Api-Key", "s3cr\"et\\ #x"), pair("X-Empty", ""), pair("Content-Length", "5")];
            curl_request("POST", &target, &headers, Some(&sent), far())
        });
        let Some(req) = server.next_request(Some(20_000)) else {
            assert_eq!(client.join().unwrap().err().as_deref(), Some(NO_CURL));
            return;
        };
        assert_eq!((req.method.as_str(), req.path.as_str(), req.query.as_str()), ("POST", "/echo%20path", "q=[1]{2}"));
        assert_eq!(header(&req.headers, "x-api-key"), Some("s3cr\"et\\ #x"));
        assert_eq!(header(&req.headers, "x-empty"), Some(""));
        assert_eq!(header(&req.headers, "user-agent"), Some("iris/0.1"));
        assert_eq!(header(&req.headers, "content-length"), Some("100000"));
        assert!(header(&req.headers, "content-type").is_none() && header(&req.headers, "expect").is_none());
        assert!(req.body == body);
        // A reply body that itself looks like a header block must come back untouched.
        let reply = b"\x00bin\r\n\r\nHTTP/1.1 500 Fake\r\n\r\n";
        server.respond(req.id, 201, &[pair("X-Reply", "yes")], reply).unwrap();
        let resp = client.join().unwrap().unwrap();
        assert_eq!((resp.status, resp.header("x-reply"), &resp.body[..]), (201, Some("yes"), &reply[..]));
        // The private temp dir that held the body is gone.
        let prefix = format!("iris-http-{}-", std::process::id());
        let left = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&prefix)).count();
        assert_eq!(left, 0);

        // GET and HEAD without a body.
        for method in ["GET", "HEAD"] {
            let target = url("/x");
            let client = thread::spawn(move || curl_request(method, &target, &[pair("User-Agent", "custom/1")], None, far()));
            let req = server.next_request(Some(20_000)).unwrap();
            assert_eq!((req.method.as_str(), header(&req.headers, "user-agent"), req.body.len()), (method, Some("custom/1"), 0));
            server.respond(req.id, 200, &[], b"payload").unwrap();
            let resp = client.join().unwrap().unwrap();
            assert_eq!((resp.status, resp.header("content-length")), (200, Some("7")));
            assert_eq!(resp.text(), if method == "HEAD" { "" } else { "payload" });
        }

        // No answer: curl's --max-time ends the wait and the error says so.
        let target = url("/never");
        let start = Instant::now();
        let err = curl_request("GET", &target, &[], None, Instant::now() + Duration::from_millis(400)).err().unwrap();
        assert!(err.contains("timed out") || err.contains("Timeout"), "{}", err);
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());

        // Interim 1xx blocks are skipped, and HTTP errors still come back as responses.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let raw = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut byte = [0u8; 1];
            while !seen.ends_with(b"\r\n\r\n") && s.read(&mut byte).unwrap_or(0) == 1 {
                seen.push(byte[0]);
            }
            let _ = s.write_all(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </x>\r\n\r\nHTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\nnope");
        });
        let target = Url::parse(&format!("http://127.0.0.1:{}/", port), &["http"]).unwrap();
        let resp = curl_request("GET", &target, &[], None, far()).unwrap();
        assert_eq!((resp.status, resp.text().as_str(), resp.header("link")), (404, "nope", None));
        raw.join().unwrap();
    }
}
