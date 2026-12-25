//! WebSocket (RFC 6455 client, text/binary, ping/pong, close codes) and EventSource.
//!
//! Each connection runs on its own thread outside any arena and posts events for its tab
//! (mod.rs `post`); the page gets them on the main thread in `tick`. On hibernate every
//! socket is closed with 1001 and the page sees its close event before the snapshot (pages
//! reconnect after revive); EventSource streams are stopped and reopened after revive.

use super::{latin1, next_id, post, state, to_owner, unlatin1};
use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

enum Cmd {
    Text(String),
    Bin(Vec<u8>),
    Close(u16, String),
}

static SOCKETS: Mutex<Option<HashMap<u32, Sender<Cmd>>>> = Mutex::new(None);
static STREAMS: Mutex<Option<HashMap<u32, Arc<AtomicBool>>>> = Mutex::new(None);

/// An open EventSource, kept in the arena so it can be reopened after revive.
pub struct Stream {
    id: u32,
    url: String,
}

// ---------------------------------------------------------------------------------------
// Transport

enum Conn {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Conn {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.read(b),
            Conn::Tls(s) => s.read(b),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(s) => s.write(b),
            Conn::Tls(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Conn::Plain(s) => s.flush(),
            Conn::Tls(s) => s.flush(),
        }
    }
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(cfg)
    })
    .clone()
}

fn connect(u: &url::Url) -> Result<Conn, String> {
    let host = u.host_str().ok_or("no host")?.to_string();
    let tls = matches!(u.scheme(), "wss" | "https");
    let port = u.port().unwrap_or(if tls { 443 } else { 80 });
    let tcp = TcpStream::connect((host.as_str(), port)).map_err(|e| e.to_string())?;
    let _ = tcp.set_nodelay(true);
    tcp.set_read_timeout(Some(Duration::from_secs(20))).map_err(|e| e.to_string())?;
    if !tls {
        return Ok(Conn::Plain(tcp));
    }
    let name = rustls::pki_types::ServerName::try_from(host).map_err(|e| e.to_string())?;
    let conn = rustls::ClientConnection::new(tls_config(), name).map_err(|e| e.to_string())?;
    Ok(Conn::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))))
}

fn tcp(c: &Conn) -> &TcpStream {
    match c {
        Conn::Plain(s) => s,
        Conn::Tls(s) => &s.sock,
    }
}

/// Cheap nonce source (handshake keys, frame masks): not security relevant for a client.
fn nonce(seed: &mut u64) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed as u32
}

pub(super) fn accept_key(key: &str) -> String {
    use base64::Engine;
    let d = ring_sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
    base64::engine::general_purpose::STANDARD.encode(d)
}

/// SHA-1 (only for the handshake's accept check).
fn ring_sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// Opening handshake. Returns the connection and the negotiated subprotocol.
fn handshake(url: &str, protocols: &str, origin: &str, seed: &mut u64) -> Result<(Conn, String, Vec<u8>), String> {
    use base64::Engine;
    let u = url::Url::parse(url).map_err(|e| e.to_string())?;
    if !matches!(u.scheme(), "ws" | "wss") {
        return Err(format!("bad WebSocket URL scheme: {url}"));
    }
    let mut c = connect(&u)?;
    let key_bytes: Vec<u8> = (0..4).flat_map(|_| nonce(seed).to_le_bytes()).collect();
    let key = base64::engine::general_purpose::STANDARD.encode(&key_bytes);
    let host = match u.port() {
        Some(p) => format!("{}:{p}", u.host_str().unwrap_or("")),
        None => u.host_str().unwrap_or("").to_string(),
    };
    let path = match u.query() {
        Some(q) => format!("{}?{q}", u.path()),
        None => u.path().to_string(),
    };
    let http_url = url.replacen("ws", "http", 1);
    let mut req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUser-Agent: {}\r\nOrigin: {origin}\r\n",
        crate::net::user_agent()
    );
    if !protocols.is_empty() {
        req += &format!("Sec-WebSocket-Protocol: {protocols}\r\n");
    }
    if let Some(ck) = crate::net::cookie_header_for(&http_url) {
        req += &format!("Cookie: {ck}\r\n");
    }
    req += "\r\n";
    c.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    c.flush().map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let end = loop {
        let n = c.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("connection closed during handshake".into());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 64 * 1024 {
            return Err("handshake response too large".into());
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let rest = buf[end..].to_vec();
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or("");
    if status.split_whitespace().nth(1) != Some("101") {
        return Err(format!("handshake refused: {status}"));
    }
    let mut proto = String::new();
    let mut accepted = false;
    let mut cookies = Vec::new();
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "sec-websocket-accept" => accepted = v == accept_key(&key),
            "sec-websocket-protocol" => proto = v.to_string(),
            "set-cookie" => cookies.push(v.to_string()),
            _ => {}
        }
    }
    crate::net::store_set_cookies(&http_url, &cookies);
    if !accepted {
        return Err("bad Sec-WebSocket-Accept".into());
    }
    Ok((c, proto, rest))
}

fn frame(op: u8, payload: &[u8], seed: &mut u64) -> Vec<u8> {
    let mut f = vec![0x80 | op];
    let n = payload.len();
    if n < 126 {
        f.push(0x80 | n as u8);
    } else if n < 65536 {
        f.push(0x80 | 126);
        f.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        f.push(0x80 | 127);
        f.extend_from_slice(&(n as u64).to_be_bytes());
    }
    let mask = nonce(seed).to_le_bytes();
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

/// Parse one complete frame from the front of `buf`: (fin, opcode, payload, consumed).
fn parse(buf: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let (fin, op) = (buf[0] & 0x80 != 0, buf[0] & 0x0f);
    let masked = buf[1] & 0x80 != 0;
    let (mut len, mut i) = ((buf[1] & 0x7f) as usize, 2);
    if len == 126 {
        len = u16::from_be_bytes([*buf.get(2)?, *buf.get(3)?]) as usize;
        i = 4;
    } else if len == 127 {
        len = u64::from_be_bytes(buf.get(2..10)?.try_into().ok()?) as usize;
        i = 10;
    }
    let mask = if masked {
        let m: [u8; 4] = buf.get(i..i + 4)?.try_into().ok()?;
        i += 4;
        Some(m)
    } else {
        None
    };
    let data = buf.get(i..i + len)?;
    let payload = match mask {
        Some(m) => data.iter().enumerate().map(|(k, b)| b ^ m[k % 4]).collect(),
        None => data.to_vec(),
    };
    Some((fin, op, payload, i + len))
}

fn close_payload(code: u16, reason: &str) -> Vec<u8> {
    let mut v = code.to_be_bytes().to_vec();
    v.extend_from_slice(reason.as_bytes());
    v
}

fn ws_thread(key: (usize, u64), id: u32, url: String, protocols: String, origin: String, rx: Receiver<Cmd>) {
    let mut seed = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64)) ^ (id as u64) << 32 | 1;
    let closed = |code: u16, reason: &str, clean: bool| post(key, id, "ws:close", format!("{code}\n{reason}\n{}", clean as u8));
    let (mut c, proto, mut buf) = match handshake(&url, &protocols, &origin, &mut seed) {
        Ok(x) => x,
        Err(e) => {
            post(key, id, "ws:error", e);
            closed(1006, "", false);
            return;
        }
    };
    post(key, id, "ws:open", proto);
    // ponytail: one thread polls both directions (20 ms read timeout); a split TLS stream
    // would avoid the polling while a socket is open.
    let _ = tcp(&c).set_read_timeout(Some(Duration::from_millis(20)));
    let mut tmp = vec![0u8; 16384];
    let mut partial: Option<(u8, Vec<u8>)> = None;
    let mut closing: Option<Instant> = None;
    loop {
        loop {
            match rx.try_recv() {
                Ok(Cmd::Text(t)) => {
                    let _ = c.write_all(&frame(1, t.as_bytes(), &mut seed));
                }
                Ok(Cmd::Bin(b)) => {
                    let _ = c.write_all(&frame(2, &b, &mut seed));
                }
                Ok(Cmd::Close(code, reason)) if closing.is_none() => {
                    let _ = c.write_all(&frame(8, &close_payload(code, &reason), &mut seed));
                    closing = Some(Instant::now());
                    if code == 1001 {
                        // Hibernating: the page already saw its close event; just go.
                        return;
                    }
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                // The page dropped the socket: finish a close handshake in progress, else go.
                Err(TryRecvError::Disconnected) if closing.is_some() => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let _ = c.flush();
        if closing.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
            closed(1006, "", false);
            return;
        }
        match c.read(&mut tmp) {
            Ok(0) => {
                closed(1006, "", false);
                return;
            }
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(_) => {
                closed(1006, "", false);
                return;
            }
        }
        while let Some((fin, op, payload, used)) = parse(&buf) {
            buf.drain(..used);
            match op {
                0 | 1 | 2 => {
                    let (kind, mut data) = match (op, partial.take()) {
                        (0, Some((k, mut d))) => {
                            d.extend_from_slice(&payload);
                            (k, d)
                        }
                        (0, None) => continue,
                        _ => (op, payload),
                    };
                    if !fin {
                        partial = Some((kind, std::mem::take(&mut data)));
                        continue;
                    }
                    if kind == 1 {
                        post(key, id, "ws:msg", String::from_utf8_lossy(&data).into_owned());
                    } else {
                        post(key, id, "ws:bin", latin1(&data));
                    }
                }
                8 => {
                    let code = if payload.len() >= 2 { u16::from_be_bytes([payload[0], payload[1]]) } else { 1005 };
                    let reason = String::from_utf8_lossy(payload.get(2..).unwrap_or(&[])).into_owned();
                    if closing.is_none() {
                        let echo = if code == 1005 { Vec::new() } else { close_payload(code, "") };
                        let _ = c.write_all(&frame(8, &echo, &mut seed));
                        let _ = c.flush();
                    }
                    closed(code, &reason, true);
                    return;
                }
                9 => {
                    let _ = c.write_all(&frame(10, &payload, &mut seed));
                }
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// EventSource

fn sse_thread(key: (usize, u64), id: u32, url: String, stop: Arc<AtomicBool>) {
    let mut last_id = String::new();
    let mut retry = Duration::from_secs(3);
    while !stop.load(Ordering::Relaxed) {
        let mut headers = vec![("accept".to_string(), "text/event-stream".to_string()), ("cache-control".to_string(), "no-cache".to_string())];
        if !last_id.is_empty() {
            headers.push(("last-event-id".into(), last_id.clone()));
        }
        match crate::net::open_stream(&url, &headers) {
            Ok((200, ct, body)) if ct.to_ascii_lowercase().starts_with("text/event-stream") => {
                post(key, id, "sse:open", String::new());
                let reader = std::io::BufReader::new(body);
                let (mut data, mut event) = (String::new(), String::new());
                for line in reader.lines() {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let Ok(line) = line else { break };
                    if line.is_empty() {
                        if !data.is_empty() {
                            data.pop();
                            let ty = if event.is_empty() { "message" } else { event.as_str() };
                            post(key, id, "sse:msg", format!("{ty}\n{last_id}\n{data}"));
                        }
                        data.clear();
                        event.clear();
                        continue;
                    }
                    if line.starts_with(':') {
                        continue;
                    }
                    let (field, value) = match line.split_once(':') {
                        Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                        None => (line.as_str(), ""),
                    };
                    match field {
                        "data" => {
                            data.push_str(value);
                            data.push('\n');
                        }
                        "event" => event = value.to_string(),
                        "id" if !value.contains('\0') => last_id = value.to_string(),
                        "retry" => {
                            if let Ok(ms) = value.parse::<u64>() {
                                retry = Duration::from_millis(ms);
                            }
                        }
                        _ => {}
                    }
                }
                post(key, id, "sse:error", "reconnect".into());
            }
            Ok(_) => {
                post(key, id, "sse:error", "fatal".into());
                return;
            }
            Err(_) => post(key, id, "sse:error", "reconnect".into()),
        }
        let t = Instant::now();
        while t.elapsed() < retry {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn start_sse(key: (usize, u64), id: u32, url: &str) {
    arena::outside(move || {
        // The thread's copy is made here, on the system heap: it outlives the tab's arena.
        let url = url.to_string();
        let stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut m) = STREAMS.lock() {
            m.get_or_insert_with(HashMap::new).insert(id, stop.clone());
        }
        std::thread::spawn(move || sse_thread(key, id, url, stop));
    });
}

fn stop_sse(id: u32) {
    arena::outside(|| {
        if let Some(s) = STREAMS.lock().ok().and_then(|mut m| m.as_mut().and_then(|m| m.remove(&id))) {
            s.store(true, Ordering::Relaxed);
        }
    });
}

fn send_cmd(id: u32, cmd: Cmd, forget: bool) -> bool {
    arena::outside(|| {
        let Ok(mut g) = SOCKETS.lock() else { return false };
        let m = g.get_or_insert_with(HashMap::new);
        let ok = m.get(&id).is_some_and(|tx| tx.send(cmd).is_ok());
        if forget {
            m.remove(&id);
        }
        ok
    })
}

pub(super) fn freeze(p: *mut Root) {
    let s = state(p);
    let ids = std::mem::take(&mut s.sockets);
    for id in &ids {
        send_cmd(*id, Cmd::Close(1001, String::new()), true);
    }
    for id in ids {
        to_owner(p, id, "ws:close", "1001\n\n0");
    }
    for st in &state(p).streams {
        stop_sse(st.id);
    }
}

pub(super) fn revive(p: *mut Root) {
    let s = state(p);
    let key = s.key();
    for st in &s.streams {
        start_sse(key, st.id, &st.url);
    }
}

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        330 => {
            let url = super::resolve(p, arg(0).str());
            let origin = url::Url::parse(&super::page_url(p)).map(|u| u.origin().ascii_serialization()).unwrap_or_else(|_| "null".into());
            let s = state(p);
            let (key, id) = (s.key(), next_id());
            s.sockets.push(id);
            super::own(p, id);
            let protocols = arg(1).string();
            arena::outside(|| {
                let (tx, rx) = channel();
                if let Ok(mut m) = SOCKETS.lock() {
                    m.get_or_insert_with(HashMap::new).insert(id, tx);
                }
                // The thread outlives the tab's arena (hibernation, close): it gets system-heap
                // copies. Arena strings moved into it were dropped after the unmap (crash).
                let (url, protocols, origin) = (url.as_str().to_owned(), protocols.as_str().to_owned(), origin.as_str().to_owned());
                std::thread::spawn(move || ws_thread(key, id, url, protocols, origin, rx));
            });
            Ret::Num(id as f64)
        }
        331 => {
            let id = arg(0).num() as u32;
            let cmd = if arg(1).int() == 1 { Cmd::Bin(unlatin1(arg(2).str())) } else { Cmd::Text(arg(2).string()) };
            let cmd = arena::outside(|| match cmd {
                Cmd::Text(t) => Cmd::Text(t.as_str().to_owned()),
                Cmd::Bin(b) => Cmd::Bin(b.as_slice().to_vec()),
                c => c,
            });
            Ret::Bool(send_cmd(id, cmd, false))
        }
        332 => {
            let id = arg(0).num() as u32;
            let reason = arena::outside(|| arg(2).str().to_owned());
            state(p).sockets.retain(|&s| s != id);
            super::disown(p, id);
            send_cmd(id, Cmd::Close(arg(1).num() as u16, reason), true);
            Ret::Undef
        }
        333 => {
            let url = super::resolve(p, arg(0).str());
            let s = state(p);
            let (key, id) = (s.key(), next_id());
            start_sse(key, id, &url);
            s.streams.push(Stream { id, url });
            super::own(p, id);
            Ret::Num(id as f64)
        }
        334 => {
            let id = arg(0).num() as u32;
            state(p).streams.retain(|s| s.id != id);
            super::disown(p, id);
            stop_sse(id);
            Ret::Undef
        }
        _ => Ret::Throw(format!("unknown socket op {op}")),
    }
}

/// The thread of an EventSource started by page code outlives the tab's arena: dropping anything
/// it holds after the unmap is an access violation that takes the test process down.
#[test]
fn sse_thread_outlives_its_arena() {
    let arena = arena::Arena::create().expect("arena");
    let id = next_id();
    arena.enter(|| {
        let url = String::from("http://127.0.0.1:9/events");
        start_sse((0, 0), id, &url);
    });
    std::thread::sleep(Duration::from_millis(100));
    drop(arena);
    stop_sse(id);
    std::thread::sleep(Duration::from_millis(500)); // the thread ends and drops its state
}

#[test]
fn ws_frames_and_sha1() {
    // RFC 6455 section 1.3 example.
    assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    let mut seed = 7;
    let f = frame(1, b"hello", &mut seed);
    let (fin, op, payload, used) = parse(&f).unwrap();
    assert!(fin && op == 1 && payload == b"hello" && used == f.len());
    let big = vec![9u8; 70000];
    assert_eq!(parse(&frame(2, &big, &mut seed)).unwrap().2, big);
    assert!(parse(&f[..3]).is_none());
}
