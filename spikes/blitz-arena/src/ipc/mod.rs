//! Process per tab (tasks/process-model.md): a broker process and one content process per tab.
//! The content process owns one tab arena; hibernating the tab writes its snapshot and ends
//! the process, reviving it maps the snapshot in a fresh one.
//!
//! Wire format: anonymous pipes carrying frames `[u32 len][u8 tag][payload]`, little endian;
//! strings and byte blobs are `[u32 len][bytes]`, lists `[u32 count][items]`. Pixels travel
//! through a shared-memory section (`win::Section`) that the broker creates per process; the
//! content process writes a frame there and then sends `Frame`, so no lock is needed.
//!
//! Everything a content process sends is untrusted: decoding never panics, sizes are capped,
//! and a malformed message ends that process (the broker survives).

pub mod broker;
pub mod win;

use crate::net::Response;
use std::io::{self, Read, Write};

/// Largest accepted frame (a 32 MiB response body plus headers).
pub const MAX_FRAME: usize = 40 << 20;

pub enum Msg {
    // broker -> content
    /// Load `url` as a new tab whose snapshots go to `dir`.
    Open { url: String, dir: String },
    Navigate { url: String },
    /// Map the snapshot at `path` (written by an earlier content process) and make it live.
    Revive { path: String, history: Vec<String>, hist: u32 },
    Click { x: f32, y: f32 },
    Scroll { dy: f32 },
    /// Paint into the shared section; answered by `Frame`.
    Render,
    /// Write the snapshot and exit; answered by `Hibernated` (or `Error` if busy).
    Hibernate,
    FetchDone { id: u32, res: Result<Response, String> },
    /// Test hook: fault inside the content process (crash isolation selftest).
    Crash,
    // content -> broker
    /// Process is initialised (statics prewarmed, fonts mapped). `probe` = sandbox findings.
    Ready { backend: String, fonts: u32, init_us: u64, probe: String },
    State { url: String, title: String, loading: bool },
    /// Network request on the content process's behalf; answered by `FetchDone`.
    Fetch { id: u32, url: String, method: String, kind: String, headers: Vec<(String, String)>, body: Option<Vec<u8>> },
    Frame { w: u32, h: u32, us: u64 },
    Hibernated { path: String, history: Vec<String>, hist: u32, bytes: u64, us: u64 },
    Revived { us: u64 },
    Error { text: String },
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn f32(&mut self, v: f32) -> &mut Self {
        self.u32(v.to_bits())
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        self
    }
    fn str(&mut self, s: &str) -> &mut Self {
        self.bytes(s.as_bytes())
    }
    fn strs(&mut self, v: &[String]) -> &mut Self {
        self.u32(v.len() as u32);
        v.iter().for_each(|s| {
            self.str(s);
        });
        self
    }
}

struct R<'a>(&'a [u8]);

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed ipc message")
}

impl R<'_> {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        if n > self.0.len() {
            return Err(bad());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> io::Result<String> {
        String::from_utf8(self.bytes()?).map_err(|_| bad())
    }
    fn strs(&mut self) -> io::Result<Vec<String>> {
        let n = self.u32()? as usize;
        // Each string costs at least 4 bytes, so a bogus count fails here, not in an allocation.
        if n > self.0.len() / 4 {
            return Err(bad());
        }
        (0..n).map(|_| self.str()).collect()
    }
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Msg::Open { url, dir } => w.u8(1).str(url).str(dir),
            Msg::Navigate { url } => w.u8(2).str(url),
            Msg::Revive { path, history, hist } => w.u8(3).str(path).strs(history).u32(*hist),
            Msg::Click { x, y } => w.u8(4).f32(*x).f32(*y),
            Msg::Scroll { dy } => w.u8(5).f32(*dy),
            Msg::Render => w.u8(6),
            Msg::Hibernate => w.u8(7),
            Msg::FetchDone { id, res } => {
                w.u8(8).u32(*id);
                match res {
                    Ok(r) => w.u8(1).str(&r.url).u32(r.status as u32).str(&r.content_type).bytes(&r.body),
                    Err(e) => w.u8(0).str(e),
                }
            }
            Msg::Crash => w.u8(9),
            Msg::Ready { backend, fonts, init_us, probe } => w.u8(64).str(backend).u32(*fonts).u64(*init_us).str(probe),
            Msg::State { url, title, loading } => w.u8(65).str(url).str(title).u8(*loading as u8),
            Msg::Fetch { id, url, method, kind, headers, body } => {
                w.u8(66).u32(*id).str(url).str(method).str(kind).u32(headers.len() as u32);
                for (k, v) in headers {
                    w.str(k).str(v);
                }
                match body {
                    Some(b) => w.u8(1).bytes(b),
                    None => w.u8(0),
                }
            }
            Msg::Frame { w: fw, h, us } => w.u8(67).u32(*fw).u32(*h).u64(*us),
            Msg::Hibernated { path, history, hist, bytes, us } => w.u8(68).str(path).strs(history).u32(*hist).u64(*bytes).u64(*us),
            Msg::Revived { us } => w.u8(69).u64(*us),
            Msg::Error { text } => w.u8(70).str(text),
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> io::Result<Msg> {
        let mut r = R(b);
        let m = match r.u8()? {
            1 => Msg::Open { url: r.str()?, dir: r.str()? },
            2 => Msg::Navigate { url: r.str()? },
            3 => Msg::Revive { path: r.str()?, history: r.strs()?, hist: r.u32()? },
            4 => Msg::Click { x: r.f32()?, y: r.f32()? },
            5 => Msg::Scroll { dy: r.f32()? },
            6 => Msg::Render,
            7 => Msg::Hibernate,
            8 => {
                let id = r.u32()?;
                let res = if r.u8()? == 1 {
                    Ok(Response { url: r.str()?, status: r.u32()? as u16, content_type: r.str()?, body: r.bytes()? })
                } else {
                    Err(r.str()?)
                };
                Msg::FetchDone { id, res }
            }
            9 => Msg::Crash,
            64 => Msg::Ready { backend: r.str()?, fonts: r.u32()?, init_us: r.u64()?, probe: r.str()? },
            65 => Msg::State { url: r.str()?, title: r.str()?, loading: r.u8()? != 0 },
            66 => {
                let (id, url, method, kind) = (r.u32()?, r.str()?, r.str()?, r.str()?);
                let n = r.u32()? as usize;
                if n > r.0.len() / 8 {
                    return Err(bad());
                }
                let headers = (0..n).map(|_| Ok((r.str()?, r.str()?))).collect::<io::Result<_>>()?;
                let body = if r.u8()? == 1 { Some(r.bytes()?) } else { None };
                Msg::Fetch { id, url, method, kind, headers, body }
            }
            67 => Msg::Frame { w: r.u32()?, h: r.u32()?, us: r.u64()? },
            68 => Msg::Hibernated { path: r.str()?, history: r.strs()?, hist: r.u32()?, bytes: r.u64()?, us: r.u64()? },
            69 => Msg::Revived { us: r.u64()? },
            70 => Msg::Error { text: r.str()? },
            _ => return Err(bad()),
        };
        if !r.0.is_empty() {
            return Err(bad());
        }
        Ok(m)
    }
}

/// Write one framed message (single write call, so concurrent writers holding a lock on
/// the pipe never interleave).
pub fn send(w: &mut impl Write, m: &Msg) -> io::Result<()> {
    let body = m.encode();
    let mut f = Vec::with_capacity(body.len() + 4);
    f.extend((body.len() as u32).to_le_bytes());
    f.extend(body);
    w.write_all(&f)?;
    w.flush()
}

/// Read one framed message; Ok(None) at a clean end of stream.
pub fn recv(r: &mut impl Read) -> io::Result<Option<Msg>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe) => return Ok(None),
        Err(e) => return Err(e),
    }
    let n = u32::from_le_bytes(len) as usize;
    if n == 0 || n > MAX_FRAME {
        return Err(bad());
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b)?;
    Msg::decode(&b).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_garbage() {
        let msgs = [
            Msg::Revive { path: "p".into(), history: vec!["a".into(), "b".into()], hist: 1 },
            Msg::Fetch { id: 7, url: "https://x/".into(), method: "GET".into(), kind: "image".into(), headers: vec![("a".into(), "b".into())], body: Some(vec![1, 2]) },
            Msg::FetchDone { id: 7, res: Ok(Response { url: "u".into(), status: 404, content_type: "t".into(), body: vec![9; 3] }) },
            Msg::FetchDone { id: 8, res: Err("no".into()) },
            Msg::Click { x: 1.5, y: -2.0 },
        ];
        let mut wire = Vec::new();
        for m in &msgs {
            send(&mut wire, m).unwrap();
        }
        let mut r = wire.as_slice();
        for m in &msgs {
            let got = recv(&mut r).unwrap().unwrap();
            assert_eq!(got.encode(), m.encode());
        }
        assert!(recv(&mut r).unwrap().is_none());
        // Truncations, a bogus list count and an unknown tag are errors, never panics.
        let full = msgs[1].encode();
        for n in 0..full.len() {
            assert!(Msg::decode(&full[..n]).is_err());
        }
        assert!(Msg::decode(&[3, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f]).is_err());
        assert!(Msg::decode(&[200]).is_err());
        assert!(recv(&mut &[0xff, 0xff, 0xff, 0xff][..]).is_err());
    }
}
