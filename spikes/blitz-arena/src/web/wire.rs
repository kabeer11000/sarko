//! The byte stream under a WebSocket: TCP or TLS (rustls), split after the handshake into a
//! `Reader` and a `Writer` for two threads. Both block (no polling while a socket is open).
//! Everything here lives on connection threads, outside arenas.

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

type Tls = rustls::ClientConnection;

/// The connection during the opening handshake, used by one thread.
pub(super) enum Conn {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<Tls, TcpStream>>),
}

impl Read for Conn {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        match self {
            Conn::Plain(s) => s.read(b),
            Conn::Tls(s) => s.read(b),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        match self {
            Conn::Plain(s) => s.write(b),
            Conn::Tls(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> Result<()> {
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

/// Connect to the first address that answers (RFC 8305, as the HTTP client does): the families
/// take turns, each next address starts 250 ms after the last or as soon as that failed. One
/// after another, a dead IPv6 route cost the OS's connect timeout (21 s) before IPv4 was tried.
fn dial(addrs: Vec<SocketAddr>) -> std::io::Result<TcpStream> {
    let v6 = addrs.first().is_some_and(|a| a.is_ipv6());
    let (first, other): (Vec<SocketAddr>, Vec<_>) = addrs.into_iter().partition(|a| a.is_ipv6() == v6);
    let turns = (0..first.len().max(other.len())).flat_map(|i| [first.get(i).copied(), other.get(i).copied()]).flatten();
    let (tx, rx) = channel();
    let mut error = std::io::Error::other("no address");
    for a in turns {
        let tx = tx.clone();
        std::thread::spawn(move || _ = tx.send(TcpStream::connect_timeout(&a, Duration::from_secs(15))));
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Ok(s)) => return Ok(s),
            Ok(Err(e)) => error = e,
            Err(_) => {}
        }
    }
    drop(tx); // `rx` ends with the last attempt
    for r in rx {
        match r {
            Ok(s) => return Ok(s),
            Err(e) => error = e,
        }
    }
    Err(error)
}

#[test]
fn a_dead_address_does_not_delay_a_live_one() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let t = std::time::Instant::now();
    // 192.0.2.1 (RFC 5737) never answers.
    let s = dial(vec![SocketAddr::from(([192, 0, 2, 1], port)), SocketAddr::from(([127, 0, 0, 1], port))]).unwrap();
    assert!(s.peer_addr().unwrap().ip().is_loopback() && t.elapsed() < Duration::from_secs(2));
    drop(l);
    assert!(dial(vec![SocketAddr::from(([127, 0, 0, 1], port))]).is_err() && dial(Vec::new()).is_err());
}

pub(super) fn connect(u: &url::Url) -> std::result::Result<Conn, String> {
    let host = u.host_str().ok_or("no host")?.to_string();
    let tls = matches!(u.scheme(), "wss" | "https");
    let addrs = u.socket_addrs(|| Some(if tls { 443 } else { 80 })).map_err(|e| format!("resolve: {e}"))?;
    let tcp = dial(addrs).map_err(|e| format!("connect: {e}"))?;
    let _ = tcp.set_nodelay(true);
    let limit = Some(Duration::from_secs(20)); // for the handshake (`split` lifts the read limit)
    tcp.set_read_timeout(limit).and_then(|_| tcp.set_write_timeout(limit)).map_err(|e| e.to_string())?;
    if !tls {
        return Ok(Conn::Plain(tcp));
    }
    let name = rustls::pki_types::ServerName::try_from(host).map_err(|e| e.to_string())?;
    let conn = Tls::new(tls_config(), name).map_err(|e| e.to_string())?;
    Ok(Conn::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))))
}

/// The TLS state both halves share. Locked only to encrypt or decrypt, never during socket
/// I/O, so a blocked read cannot hold up a write or the reverse.
type Shared = Option<Arc<Mutex<Tls>>>;

pub(super) struct Reader {
    tcp: TcpStream,
    tls: Shared,
    raw: Vec<u8>,
}

pub(super) struct Writer {
    tcp: TcpStream,
    tls: Shared,
}

impl Conn {
    pub fn split(self) -> Result<(Reader, Writer)> {
        let (tcp, tls) = match self {
            Conn::Plain(s) => (s, None),
            Conn::Tls(s) => {
                let (mut conn, tcp) = s.into_parts();
                conn.set_buffer_limit(None); // one message is encrypted at a time, whatever its size
                (tcp, Some(Arc::new(Mutex::new(conn))))
            }
        };
        tcp.set_read_timeout(None)?;
        let other = tcp.try_clone()?;
        Ok((Reader { tcp: other, tls: tls.clone(), raw: vec![0; 16384] }, Writer { tcp, tls }))
    }
}

/// Move the decrypted bytes `c` holds into `out`; true once the peer closed the TLS stream.
fn drain(c: &mut Tls, out: &mut Vec<u8>) -> Result<bool> {
    let mut tmp = [0u8; 16384];
    loop {
        match c.reader().read(&mut tmp) {
            Ok(0) => return Ok(true),
            Ok(n) => out.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(false),
            Err(e) => return Err(e),
        }
    }
}

impl Reader {
    /// Append the next bytes to `out`, waiting for some. False at the end of the stream.
    pub fn read(&mut self, out: &mut Vec<u8>) -> Result<bool> {
        let Some(tls) = &self.tls else {
            let n = self.tcp.read(&mut self.raw)?;
            out.extend_from_slice(&self.raw[..n]);
            return Ok(n > 0);
        };
        let had = out.len();
        // First what the handshake's reads already decrypted.
        let mut ended = drain(&mut tls.lock().unwrap_or_else(|e| e.into_inner()), out)?;
        while out.len() == had && !ended {
            let n = self.tcp.read(&mut self.raw)?;
            if n == 0 {
                return Ok(false);
            }
            let mut c = tls.lock().unwrap_or_else(|e| e.into_inner());
            let mut raw = &self.raw[..n];
            while !raw.is_empty() && !ended {
                c.read_tls(&mut raw)?;
                c.process_new_packets().map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
                ended = drain(&mut c, out)?;
            }
        }
        Ok(out.len() > had)
    }
}

impl Writer {
    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let Some(tls) = &self.tls else { return self.tcp.write_all(bytes) };
        let mut wire = Vec::with_capacity(bytes.len() + 64);
        {
            let mut c = tls.lock().unwrap_or_else(|e| e.into_inner());
            c.writer().write_all(bytes)?;
            while c.wants_write() {
                c.write_tls(&mut wire)?;
            }
        }
        self.tcp.write_all(&wire)
    }
    /// End the connection; a blocked `Reader::read` returns.
    pub fn shutdown(&mut self) {
        let _ = self.tcp.shutdown(Shutdown::Both);
    }
}
