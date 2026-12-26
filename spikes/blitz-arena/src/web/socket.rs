//! WebSocket (RFC 6455 client, text/binary, ping/pong, close codes) and EventSource.
//!
//! Connections run on threads outside any arena (a WebSocket has one for writes and one for
//! reads, web/wire.rs) and post events for their tab (mod.rs `post`, which wakes the event
//! loop); the page or worker that opened them gets them on the main thread in `tick`. On hibernate every
//! socket is closed with 1001 and the page sees its close event before the snapshot (pages
//! reconnect after revive); EventSource streams are stopped and reopened after revive.

use super::wire::{self, connect, Conn};
use super::{next_id, post, state, to_owner, Data, Key};
use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

enum Cmd {
    Text(String),
    Bin(Vec<u8>),
    /// close(): the socket stays until the server answers (at most CLOSE_WAIT).
    Close(u16, String),
    /// The page is gone or hibernating: close with 1001, wait for nothing.
    Drop,
    /// From the reader: answer a ping; the server closed (code, and a note for the log).
    Pong(Vec<u8>),
    Closed(u16, String),
    /// The connection broke, or the reader gives up on it: then with the code to close with.
    Broken(Option<u16>, String),
}

/// "No status received" (RFC 6455 7.4.1): a close frame without a code, never sent as one.
const NO_STATUS: u16 = 1005;
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// Largest message taken from a server; a longer one fails the connection (1009).
const MAX_MESSAGE: usize = 128 << 20;
/// Shortest wait before an EventSource connects again, whatever the server's `retry:` says.
const MIN_RETRY: Duration = Duration::from_secs(1);

/// Open sockets and streams of every tab, with the tab life they belong to (`sweep`).
static SOCKETS: Mutex<Option<HashMap<u32, (Key, Sender<Cmd>)>>> = Mutex::new(None);
static STREAMS: Mutex<Option<HashMap<u32, (Key, Arc<AtomicBool>)>>> = Mutex::new(None);

/// An open EventSource, kept in the arena so it can be reopened after revive.
pub struct Stream {
    id: u32,
    url: String,
    /// The realm's origin and `withCredentials`, for CORS and cookies.
    origin: String,
    credentials: bool,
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
    if let Some(ck) = crate::net::socket_cookies(&http_url, origin) {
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
    crate::net::store_socket_cookies(&http_url, origin, &cookies);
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

/// A frame's header: (payload length, header length without the mask). The length is the
/// server's word, up to 2^64 - 1.
fn frame_len(buf: &[u8]) -> Option<(u64, usize)> {
    Some(match buf.get(1)? & 0x7f {
        126 => (u16::from_be_bytes(buf.get(2..4)?.try_into().ok()?) as u64, 4),
        127 => (u64::from_be_bytes(buf.get(2..10)?.try_into().ok()?), 10),
        n => (n as u64, 2),
    })
}

/// Parse one complete frame from the front of `buf`: (fin, opcode, payload, consumed). None if
/// it is not all there yet, or longer than the caller lets through (`MAX_MESSAGE`).
fn parse(buf: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    let (len, mut i) = frame_len(buf)?;
    let mask: Option<[u8; 4]> = if buf[1] & 0x80 != 0 {
        i += 4;
        Some(buf.get(i - 4..i)?.try_into().ok()?)
    } else {
        None
    };
    let end = i.checked_add(usize::try_from(len).ok()?)?;
    let data = buf.get(i..end)?;
    let payload = match mask {
        Some(m) => data.iter().enumerate().map(|(k, b)| b ^ m[k % 4]).collect(),
        None => data.to_vec(),
    };
    Some((buf[0] & 0x80 != 0, buf[0] & 0x0f, payload, end))
}

/// Whether the frame at the front of `buf` makes a message of more than MAX_MESSAGE with the
/// `have` bytes before it.
fn too_long(buf: &[u8], have: usize) -> bool {
    frame_len(buf).is_some_and(|(n, _)| n > (MAX_MESSAGE - have.min(MAX_MESSAGE)) as u64)
}

/// A subprotocol list as net.js sends it: tokens (RFC 7230) joined by ", ". Checked here too: page
/// script can change what that code calls, and this text goes into the request's head.
fn valid_protocols(list: &str) -> bool {
    list.is_empty() || list.split(", ").all(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)))
}

fn close_payload(code: u16, reason: &str) -> Vec<u8> {
    if code == NO_STATUS {
        return Vec::new();
    }
    let mut v = code.to_be_bytes().to_vec();
    v.extend_from_slice(reason.as_bytes());
    v
}

/// Who opened a socket and where to, for the log: failures here are the only trace a page's
/// broken connection leaves. The host is quoted: telemetry signatures drop quoted text.
struct Label {
    host: String,
    realm: String,
}

impl Label {
    fn failed(&self, why: &str) {
        log::warn!(target: "net", "websocket \"{}\" ({}) failed: {why}", self.host, self.realm);
    }
}

/// A connection: this thread does the handshake, then every write and the logging;
/// `ws_reader` reads and posts the one close event.
fn ws_thread(key: Key, id: u32, url: String, protocols: String, origin: String, label: Label, tx: Sender<Cmd>, rx: Receiver<Cmd>) {
    let t0 = Instant::now();
    let mut seed = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64)) ^ (id as u64) << 32 | 1;
    let opened = handshake(&url, &protocols, &origin, &mut seed).and_then(|(c, proto, rest)| Ok((c.split().map_err(|e| e.to_string())?, proto, rest)));
    let ((rd, mut wr), proto, rest) = match opened {
        Ok(x) => x,
        Err(e) => {
            label.failed(&format!("{e} ({} ms)", t0.elapsed().as_millis()));
            post(key, id, "ws:error", Data::none());
            post(key, id, "ws:close", Data::Text("1006\n0\n".into()));
            return;
        }
    };
    log::info!(target: "net", "websocket \"{}\" ({}) open in {} ms", label.host, label.realm, t0.elapsed().as_millis());
    post(key, id, "ws:open", Data::Text(proto));
    std::thread::spawn(move || ws_reader(key, id, rd, rest, tx));
    let mut closing: Option<Instant> = None;
    loop {
        // The reader holds a sender: `recv` fails only once it is gone.
        let cmd = match closing {
            None => rx.recv().ok(),
            Some(t) => rx.recv_timeout(CLOSE_WAIT.saturating_sub(t.elapsed())).ok(),
        };
        let sent = match cmd {
            Some(Cmd::Text(t)) if closing.is_none() => wr.write(&frame(1, t.as_bytes(), &mut seed)),
            Some(Cmd::Bin(b)) if closing.is_none() => wr.write(&frame(2, &b, &mut seed)),
            Some(Cmd::Pong(p)) => wr.write(&frame(10, &p, &mut seed)),
            Some(Cmd::Close(code, reason)) if closing.is_none() => {
                closing = Some(Instant::now());
                wr.write(&frame(8, &close_payload(code, &reason), &mut seed))
            }
            // The server's close frame, already posted: answer it and go.
            Some(Cmd::Closed(code, note)) => {
                if closing.is_none() {
                    let _ = wr.write(&frame(8, &close_payload(code, ""), &mut seed));
                    if !matches!(code, 1000 | 1001 | NO_STATUS) {
                        label.failed(&format!("the server closed it, code {code}, {note}"));
                    }
                }
                break;
            }
            Some(Cmd::Broken(code, why)) => {
                if let Some(c) = code {
                    let _ = wr.write(&frame(8, &close_payload(c, ""), &mut seed));
                }
                if closing.is_none() {
                    label.failed(&why);
                }
                break;
            }
            Some(Cmd::Drop) => {
                let _ = wr.write(&frame(8, &close_payload(1001, ""), &mut seed));
                break;
            }
            Some(_) => Ok(()),
            None => break, // the reader is gone, or the server never answered our close
        };
        if let Err(e) = sent {
            label.failed(&format!("write: {e}"));
            break;
        }
    }
    wr.shutdown();
}

fn ws_reader(key: Key, id: u32, mut rd: wire::Reader, mut buf: Vec<u8>, tx: Sender<Cmd>) {
    let t0 = Instant::now();
    let mut partial: Option<(u8, Vec<u8>)> = None;
    let mut frames = 0u32;
    loop {
        // Frames first: some may have arrived in the same packet as the handshake response.
        while let Some((fin, op, payload, used)) = parse(&buf) {
            buf.drain(..used);
            frames += 1;
            match op {
                0 | 1 | 2 => {
                    let (kind, data) = match (op, partial.take()) {
                        (0, Some((k, mut d))) => {
                            d.extend_from_slice(&payload);
                            (k, d)
                        }
                        (0, None) => continue,
                        _ => (op, payload),
                    };
                    if !fin {
                        partial = Some((kind, data));
                    } else if kind == 1 {
                        post(key, id, "ws:msg", Data::Text(String::from_utf8_lossy(&data).into_owned()));
                    } else {
                        post(key, id, "ws:bin", Data::Bytes(data));
                    }
                }
                8 => {
                    let code = if payload.len() >= 2 { u16::from_be_bytes([payload[0], payload[1]]) } else { NO_STATUS };
                    let reason = String::from_utf8_lossy(payload.get(2..).unwrap_or(&[])).into_owned();
                    // The reason is the server's text and may hold user data: only its length is logged.
                    let _ = tx.send(Cmd::Closed(code, format!("reason of {} bytes, after {} s, {frames} frames", reason.len(), t0.elapsed().as_secs())));
                    post(key, id, "ws:close", Data::Text(format!("{code}\n1\n{reason}")));
                    return;
                }
                9 => {
                    let _ = tx.send(Cmd::Pong(payload));
                }
                _ => {}
            }
        }
        if too_long(&buf, partial.as_ref().map_or(0, |p| p.1.len())) {
            let _ = tx.send(Cmd::Broken(Some(1009), format!("message over {} MB (after {frames} frames)", MAX_MESSAGE >> 20)));
            post(key, id, "ws:error", Data::none());
            post(key, id, "ws:close", Data::Text("1006\n0\n".into()));
            return;
        }
        let why = match rd.read(&mut buf) {
            Ok(true) => continue,
            Ok(false) => "connection ended without a close frame".to_string(),
            Err(e) => e.to_string(),
        };
        let _ = tx.send(Cmd::Broken(None, format!("{why} (after {} s, {frames} frames)", t0.elapsed().as_secs())));
        post(key, id, "ws:close", Data::Text("1006\n0\n".into()));
        return;
    }
}

// ---------------------------------------------------------------------------------------
// EventSource

fn sse_thread(key: Key, id: u32, url: String, origin: String, credentials: bool, stop: Arc<AtomicBool>) {
    let mut last_id = String::new();
    let mut retry = Duration::from_secs(3);
    while !stop.load(Ordering::Relaxed) {
        let mut headers = vec![("accept".to_string(), "text/event-stream".to_string()), ("cache-control".to_string(), "no-cache".to_string())];
        if !last_id.is_empty() {
            headers.push(("last-event-id".into(), last_id.clone()));
        }
        match crate::net::open_stream(&url, &headers, &origin, credentials) {
            Ok((200, ct, body)) if ct.to_ascii_lowercase().starts_with("text/event-stream") => {
                post(key, id, "sse:open", Data::none());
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
                            post(key, id, "sse:msg", Data::Text(format!("{ty}\n{last_id}\n{data}")));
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
                                retry = Duration::from_millis(ms).max(MIN_RETRY);
                            }
                        }
                        _ => {}
                    }
                }
                post(key, id, "sse:error", Data::Text("reconnect".into()));
            }
            Ok(_) => {
                post(key, id, "sse:error", Data::Text("fatal".into()));
                return;
            }
            Err(_) => post(key, id, "sse:error", Data::Text("reconnect".into())),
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

fn start_sse(key: Key, st: &Stream) {
    let (id, credentials) = (st.id, st.credentials);
    arena::outside(move || {
        // The thread's copies are made here, on the system heap: it outlives the tab's arena.
        let (url, origin) = (st.url.as_str().to_owned(), st.origin.as_str().to_owned());
        let stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut m) = STREAMS.lock() {
            m.get_or_insert_with(HashMap::new).insert(id, (key, stop.clone()));
        }
        std::thread::spawn(move || sse_thread(key, id, url, origin, credentials, stop));
    });
}

fn stop_sse(id: u32) {
    arena::outside(|| {
        if let Some((_, s)) = STREAMS.lock().ok().and_then(|mut m| m.as_mut().and_then(|m| m.remove(&id))) {
            s.store(true, Ordering::Relaxed);
        }
    });
}

fn send_cmd(id: u32, cmd: Cmd) {
    arena::outside(|| {
        if let Some((_, tx)) = SOCKETS.lock().ok().as_ref().and_then(|m| m.as_ref()).and_then(|m| m.get(&id)) {
            let _ = tx.send(cmd);
        }
    });
}

/// Forget socket `id`, closing it if it is still open (`Cmd::Drop`).
fn drop_socket(id: u32) {
    arena::outside(|| {
        if let Some((_, tx)) = SOCKETS.lock().ok().and_then(|mut m| m.as_mut().and_then(|m| m.remove(&id))) {
            let _ = tx.send(Cmd::Drop);
        }
    });
}

/// The close event of socket `id` was delivered.
pub(super) fn closed(p: *mut Root, id: u32) {
    state(p).sockets.retain(|&s| s != id);
    super::disown(p, id);
    drop_socket(id);
}

/// Whatever `id` is (socket, stream), its realm is gone: end it, no event.
pub(super) fn abandon(p: *mut Root, id: u32) {
    let s = state(p);
    s.sockets.retain(|&x| x != id);
    s.streams.retain(|x| x.id != id);
    drop_socket(id);
    stop_sse(id);
}

/// End the sockets and streams of tab lives not in `live`: tabs closed or navigated away.
pub(super) fn sweep(live: &[Key]) {
    let dead = |m: Vec<(u32, Key)>| m.into_iter().filter(|(_, k)| !live.contains(k)).map(|(id, _)| id).collect::<Vec<_>>();
    let sockets = SOCKETS.lock().ok().and_then(|m| m.as_ref().map(|m| m.iter().map(|(id, v)| (*id, v.0)).collect()));
    let streams = STREAMS.lock().ok().and_then(|m| m.as_ref().map(|m| m.iter().map(|(id, v)| (*id, v.0)).collect()));
    dead(sockets.unwrap_or_default()).into_iter().for_each(drop_socket);
    dead(streams.unwrap_or_default()).into_iter().for_each(stop_sse);
}

pub(super) fn freeze(p: *mut Root) {
    for id in std::mem::take(&mut state(p).sockets) {
        drop_socket(id);
        to_owner(p, id, "ws:close", "1001\n0\n");
        super::disown(p, id);
    }
    for st in &state(p).streams {
        stop_sse(st.id);
    }
}

pub(super) fn revive(p: *mut Root) {
    let s = state(p);
    let key = s.key();
    for st in &s.streams {
        start_sse(key, st);
    }
    // Opened while `freeze` delivered close events: their threads went with the old life.
    for &id in &s.sockets {
        post(key, id, "ws:error", Data::none());
        post(key, id, "ws:close", arena::outside(|| Data::Text("1006\n0\n".into())));
    }
}

/// The calling realm's origin: the creating document's also for a worker's connections (its host
/// is that document), except in a data: worker.
fn realm_origin(p: *mut Root) -> String {
    if super::worker::opaque(p) { "null".into() } else { crate::frames::origin_str(p) }
}

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    // Ids from script: only what this realm opened.
    if matches!(op, 331 | 332 | 334) && !super::owns(p, arg(0).num() as u32) {
        return Ret::Undef;
    }
    match op {
        330 => {
            if !valid_protocols(arg(1).str()) {
                return Ret::Throw("SyntaxError: invalid subprotocol".into()); // net.js throws first
            }
            let url = super::resolve(p, arg(0).str());
            let origin = realm_origin(p);
            let realm = super::realm_name(p);
            let label = arena::outside(|| Label { host: url::Url::parse(&url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default(), realm: realm.as_str().to_owned() });
            let s = state(p);
            let (key, id) = (s.key(), next_id());
            s.sockets.push(id);
            super::own(p, id);
            let protocols = arg(1).string();
            arena::outside(|| {
                let (tx, rx) = channel();
                if let Ok(mut m) = SOCKETS.lock() {
                    m.get_or_insert_with(HashMap::new).insert(id, (key, tx.clone()));
                }
                // The thread outlives the tab's arena (hibernation, close): it gets system-heap
                // copies. Arena strings moved into it were dropped after the unmap (crash).
                let (url, protocols, origin) = (url.as_str().to_owned(), protocols.as_str().to_owned(), origin.as_str().to_owned());
                std::thread::spawn(move || ws_thread(key, id, url, protocols, origin, label, tx, rx));
            });
            Ret::Num(id as f64)
        }
        331 => {
            // Text, or bytes (ArrayBuffer, view).
            let cmd = arena::outside(|| match arg(1) {
                Arg::Bytes(b) => Cmd::Bin(b.as_slice().to_vec()),
                a => Cmd::Text(a.str().to_owned()),
            });
            send_cmd(arg(0).num() as u32, cmd);
            Ret::Undef
        }
        332 => {
            // The socket keeps its owner until its close event is delivered (`closed`).
            let reason = arena::outside(|| arg(2).str().to_owned());
            send_cmd(arg(0).num() as u32, Cmd::Close(arg(1).num() as u16, reason));
            Ret::Undef
        }
        333 => {
            let url = super::resolve(p, arg(0).str());
            let s = state(p);
            let (key, id) = (s.key(), next_id());
            let st = Stream { id, url, origin: realm_origin(p), credentials: arg(1).int() != 0 };
            start_sse(key, &st);
            s.streams.push(st);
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
        start_sse((0, 0), &Stream { id, url: "http://127.0.0.1:9/events".into(), origin: "null".into(), credentials: false });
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
    // Lengths a hostile server can claim: nothing overflows, nothing is waited for.
    for len in [u64::MAX, u64::MAX - 9, MAX_MESSAGE as u64 + 1] {
        let mut h = vec![0x82, 127];
        h.extend_from_slice(&len.to_be_bytes());
        assert!(parse(&h).is_none() && too_long(&h, 0));
    }
    assert!(!too_long(&f, 0) && too_long(&f, MAX_MESSAGE - 4) && !too_long(&f, MAX_MESSAGE - 5));
}

#[test]
fn subprotocols_cannot_add_headers() {
    assert!(valid_protocols("") && valid_protocols("mqtt") && valid_protocols("v1.chat, a-b_c"));
    for bad in ["a\r\nOrigin: https://x", "a b", "a,b", ", ", "a, ", "\u{e9}", "a\n"] {
        assert!(!valid_protocols(bad), "{bad:?}");
    }
}
