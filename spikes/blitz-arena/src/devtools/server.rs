//! CDP transport: one listener thread (blocking `accept`) and one reader thread per
//! connection (blocking `read`), both outside every arena (invariant 4). Readers turn HTTP
//! requests and WebSocket text frames into `Msg`s for the main thread, which owns all state
//! and writes every reply itself; nothing here polls, so an idle server costs no CPU.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub type Writer = Arc<Mutex<TcpStream>>;

/// Who may talk to the server. Loopback binding alone is not enough: any web page can open
/// connections to 127.0.0.1.
pub struct Guard {
    /// Random per server: the front end lives under `/devtools/<token>/` and so does the
    /// WebSocket it opens. Without it nothing is served and nothing is driven, unless `open`.
    pub token: String,
    /// `--remote-debugging-port`: also serve discovery (/json) and the token-less WebSocket
    /// paths, as Chrome does for Puppeteer and Playwright. Off for the server F12 starts.
    pub open: bool,
}

impl Guard {
    pub fn new(open: bool) -> Result<Guard, String> {
        use ring::rand::SecureRandom;
        let mut b = [0u8; 16];
        ring::rand::SystemRandom::new().fill(&mut b).map_err(|_| "no random source".to_string())?;
        Ok(Guard { token: b.iter().map(|b| format!("{b:02x}")).collect(), open })
    }

    /// The path to serve for a request, or `None` to refuse it. `Host` must name this
    /// loopback server (DNS rebinding); a browser-sent `Origin` must be this server's or
    /// Chrome's own front end, which no web page can claim. The bool: the token was given.
    fn admit(&self, port: u16, host: &str, origin: Option<&str>, path: &str) -> Option<(String, bool)> {
        let local = |h: &str| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}") || h == format!("[::1]:{port}");
        if !(host.is_empty() || local(host) || matches!(host, "127.0.0.1" | "localhost" | "[::1]")) {
            return None;
        }
        if let Some(o) = origin {
            if !(o.strip_prefix("http://").is_some_and(local) || o == "devtools://devtools") {
                return None;
            }
        }
        match path.strip_prefix("/devtools/").and_then(|p| p.strip_prefix(&self.token)).and_then(|p| p.strip_prefix('/')) {
            Some(rest) => Some((rest.to_string(), true)),
            None => self.open.then(|| (path.to_string(), false)),
        }
    }
}

pub enum Msg {
    /// A plain HTTP request (discovery endpoints); the main thread answers and closes.
    Http { method: String, path: String, stream: TcpStream },
    /// A WebSocket was accepted on `path` (/devtools/browser/.. or /devtools/page/<id>).
    Open { conn: u32, path: String, writer: Writer },
    Text { conn: u32, text: String },
    Closed { conn: u32 },
    /// Network events or a deferred page reply: just wake the main thread.
    Wake,
}

/// Bind 127.0.0.1:`port` (0 = any free port) and start accepting. Returns the bound port.
pub fn listen(port: u16, guard: Arc<Guard>, tx: Sender<Msg>, wake: fn()) -> std::io::Result<u16> {
    let l = TcpListener::bind(("127.0.0.1", port))?;
    let port = l.local_addr()?.port();
    std::thread::Builder::new().name("cdp-accept".into()).spawn(move || {
        let mut next = 1u32;
        for s in l.incoming().flatten() {
            let (tx, conn, guard) = (tx.clone(), next, guard.clone());
            next += 1;
            let _ = std::thread::Builder::new().name("cdp-conn".into()).spawn(move || serve(conn, s, port, &guard, tx, wake));
        }
    })?;
    Ok(port)
}

fn serve(conn: u32, s: TcpStream, port: u16, guard: &Guard, tx: Sender<Msg>, wake: fn()) {
    let _ = s.set_nodelay(true);
    let Ok(read) = s.try_clone() else { return };
    let mut r = BufReader::new(read);
    let mut line = String::new();
    if r.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("/").to_string());
    let (mut key, mut host, mut origin) = (None, String::new(), None);
    loop {
        line.clear();
        if r.read_line(&mut line).map_or(true, |n| n == 0) {
            return;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "sec-websocket-key" => key = Some(v.trim().to_string()),
                "host" => host = v.trim().to_ascii_lowercase(),
                "origin" => origin = Some(v.trim().to_ascii_lowercase()),
                _ => {}
            }
        }
    }
    let mut s = s;
    let refuse = |s: &mut TcpStream, status: &str| {
        let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
    };
    let Some((mut path, token)) = guard.admit(port, &host, origin.as_deref(), &path) else {
        return refuse(&mut s, "403 Forbidden");
    };
    let Some(key) = key else {
        if token {
            // The front end's files, served from this thread.
            let file = super::frontend::file(path.split(['?', '#']).next().unwrap_or(""));
            match file.filter(|_| method == "GET") {
                Some((mime, body)) => {
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n", body.len());
                    let _ = s.write_all(head.as_bytes()).and_then(|()| s.write_all(body));
                }
                None => refuse(&mut s, "404 Not Found"),
            }
        } else {
            let _ = tx.send(Msg::Http { method, path, stream: s });
            wake();
        }
        return;
    };
    if token {
        path = format!("/devtools/{path}"); // /devtools/<token>/page/<id> is /devtools/page/<id>
    }
    let accept = accept_key(&key);
    if s.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").as_bytes()).is_err() {
        return;
    }
    let writer: Writer = Arc::new(Mutex::new(s));
    let _ = tx.send(Msg::Open { conn, path, writer: writer.clone() });
    wake();
    let mut msg = Vec::new();
    while let Some((fin, op, payload)) = read_frame(&mut r) {
        match op {
            0 | 1 | 2 => {
                msg.extend_from_slice(&payload);
                if fin {
                    let text = String::from_utf8_lossy(&std::mem::take(&mut msg)).into_owned();
                    if tx.send(Msg::Text { conn, text }).is_err() {
                        break;
                    }
                    wake();
                }
            }
            8 => {
                let _ = send_frame(&writer, 8, &payload);
                break;
            }
            9 => {
                let _ = send_frame(&writer, 10, &payload);
            }
            _ => {}
        }
    }
    let _ = tx.send(Msg::Closed { conn });
    wake();
}

pub fn accept_key(key: &str) -> String {
    use base64::Engine;
    let d = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
    base64::engine::general_purpose::STANDARD.encode(d.as_ref())
}

/// Messages larger than this close the connection (a screenshot reply goes the other way).
const MAX_FRAME: u64 = 64 << 20;

/// One frame: (fin, opcode, unmasked payload). None on EOF, error or an oversized frame.
pub fn read_frame(r: &mut impl Read) -> Option<(bool, u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    r.read_exact(&mut h).ok()?;
    let (fin, op, masked) = (h[0] & 0x80 != 0, h[0] & 0x0f, h[1] & 0x80 != 0);
    let mut len = (h[1] & 0x7f) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        r.read_exact(&mut b).ok()?;
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        r.read_exact(&mut b).ok()?;
        len = u64::from_be_bytes(b);
    }
    if len > MAX_FRAME {
        return None;
    }
    let mut mask = [0u8; 4];
    if masked {
        r.read_exact(&mut mask).ok()?;
    }
    let mut p = vec![0u8; len as usize];
    r.read_exact(&mut p).ok()?;
    if masked {
        p.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
    }
    Some((fin, op, p))
}

/// Frame header for a payload of `n` bytes; `mask` for client frames (the selftest).
pub fn frame_head(op: u8, n: usize, mask: Option<[u8; 4]>) -> Vec<u8> {
    let bit = if mask.is_some() { 0x80 } else { 0 };
    let mut f = vec![0x80 | op];
    if n < 126 {
        f.push(bit | n as u8);
    } else if n < 65536 {
        f.push(bit | 126);
        f.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        f.push(bit | 127);
        f.extend_from_slice(&(n as u64).to_be_bytes());
    }
    f.extend(mask.into_iter().flatten());
    f
}

pub fn send_frame(w: &Writer, op: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut s = w.lock().unwrap_or_else(|e| e.into_inner());
    s.write_all(&frame_head(op, payload.len(), None))?;
    s.write_all(payload)
}

/// Answer an HTTP discovery request and close the connection.
pub fn http_reply(mut s: TcpStream, status: &str, body: &str) {
    let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json; charset=UTF-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
}
