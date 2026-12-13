//! Media Source Extensions plumbing outside the arena: a SourceBuffer's appended bytes (`Feed`),
//! their buffered time ranges (parsed from fragmented-MP4 boxes), and an IMFByteStream that
//! hands the bytes to Media Foundation's MP4 source, blocking reads until more data is appended
//! or the stream ends.
//!
//! Bytes are appended in order and never compacted: the source sees one growing fMP4 file
//! (init segment, then moof/mdat pairs). A seek re-appends later fragments after earlier ones;
//! the player skips samples before the target.
// ponytail: appended bytes are kept until the element dies (no eviction on remove()); fine for
// short clips and minutes of YouTube, evict by moof offsets if memory matters.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{implement, Ref, Result, BOOL};

#[derive(Default)]
struct Data {
    bytes: Vec<u8>,
    /// Bytes [0, parsed) have been scanned for boxes.
    parsed: usize,
    timescale: u32,
    default_duration: u32,
    ranges: Vec<(f64, f64)>,
    eos: bool,
    closed: bool,
}

#[derive(Default)]
pub struct Feed {
    data: Mutex<Data>,
    cv: Condvar,
}

impl Feed {
    pub fn append(&self, b: &[u8]) {
        let mut d = self.data.lock().unwrap();
        d.bytes.extend_from_slice(b);
        scan(&mut d);
        self.cv.notify_all();
    }
    pub fn end(&self) {
        self.data.lock().unwrap().eos = true;
        self.cv.notify_all();
    }
    /// Unblock every reader for good (element destroyed or tab hibernating).
    pub fn close(&self) {
        self.data.lock().unwrap().closed = true;
        self.cv.notify_all();
    }
    pub fn len(&self) -> usize {
        self.data.lock().unwrap().bytes.len()
    }
    pub fn ranges(&self) -> Vec<(f64, f64)> {
        self.data.lock().unwrap().ranges.clone()
    }
    /// SourceBuffer.remove(): forget the metadata for [start, end).
    pub fn remove(&self, start: f64, end: f64) {
        let mut d = self.data.lock().unwrap();
        let old = std::mem::take(&mut d.ranges);
        for (s, e) in old {
            if s < start {
                d.ranges.push((s, e.min(start)));
            }
            if e > end {
                d.ranges.push((s.max(end), e));
            }
        }
        d.ranges.retain(|(s, e)| e > s);
    }

    /// Copy bytes at `pos` into `out`, waiting until `out` can be filled or the stream ends.
    fn read(&self, pos: u64, out: &mut [u8]) -> usize {
        let mut d = self.data.lock().unwrap();
        while !d.closed && !d.eos && (d.bytes.len() as u64) < pos + out.len() as u64 {
            d = self.cv.wait(d).unwrap();
        }
        let start = (pos as usize).min(d.bytes.len());
        let n = (d.bytes.len() - start).min(out.len());
        out[..n].copy_from_slice(&d.bytes[start..start + n]);
        n
    }
}

// ---------------------------------------------------------------------------------------
// fMP4 box scan: timescale from the init segment, [tfdt, tfdt + sum(durations)) per moof.

fn be32(b: &[u8], i: usize) -> u32 {
    b.get(i..i + 4).map_or(0, |s| u32::from_be_bytes(s.try_into().unwrap()))
}
fn be64(b: &[u8], i: usize) -> u64 {
    b.get(i..i + 8).map_or(0, |s| u64::from_be_bytes(s.try_into().unwrap()))
}

/// Children boxes of `b`: (type, payload).
fn boxes(b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut i = 0;
    std::iter::from_fn(move || {
        let size = be32(b, i) as usize;
        if size < 8 || i + size > b.len() {
            return None;
        }
        let item = (&b[i + 4..i + 8], &b[i + 8..i + size]);
        i += size;
        Some(item)
    })
}

fn find<'a>(b: &'a [u8], path: &[&[u8]]) -> Option<&'a [u8]> {
    let (first, rest) = path.split_first()?;
    let (_, payload) = boxes(b).find(|(t, _)| t == first)?;
    if rest.is_empty() { Some(payload) } else { find(payload, rest) }
}

fn scan(d: &mut Data) {
    loop {
        let i = d.parsed;
        let size = be32(&d.bytes, i) as usize;
        if size < 8 || i + size > d.bytes.len() {
            return; // incomplete box: wait for more bytes
        }
        let (kind, payload) = (&d.bytes[i + 4..i + 8], &d.bytes[i + 8..i + size]);
        if kind == b"moov" {
            if let Some(mdhd) = find(payload, &[b"trak", b"mdia", b"mdhd"]) {
                d.timescale = if mdhd[0] == 1 { be32(mdhd, 20) } else { be32(mdhd, 12) };
            }
            if let Some(trex) = find(payload, &[b"mvex", b"trex"]) {
                d.default_duration = be32(trex, 12);
            }
        } else if kind == b"moof" && d.timescale > 0 {
            if let Some((s, e)) = fragment_span(payload, d.default_duration) {
                let ts = d.timescale as f64;
                add_range(&mut d.ranges, s as f64 / ts, e as f64 / ts);
            }
        }
        d.parsed = i + size;
    }
}

/// (start, end) of a moof in timescale units.
fn fragment_span(moof: &[u8], default_duration: u32) -> Option<(u64, u64)> {
    let traf = find(moof, &[b"traf"])?;
    let tfdt = find(traf, &[b"tfdt"])?;
    let start = if tfdt[0] == 1 { be64(tfdt, 4) } else { be32(tfdt, 4) as u64 };
    let mut dur_default = default_duration;
    if let Some(tfhd) = find(traf, &[b"tfhd"]) {
        let flags = be32(tfhd, 0) & 0xff_ffff;
        let mut o = 8; // version/flags + track id
        if flags & 0x1 != 0 { o += 8; }
        if flags & 0x2 != 0 { o += 4; }
        if flags & 0x8 != 0 { dur_default = be32(tfhd, o); }
    }
    let mut total = 0u64;
    for (_, trun) in boxes(traf).filter(|(t, _)| *t == b"trun") {
        let flags = be32(trun, 0) & 0xff_ffff;
        let count = be32(trun, 4) as usize;
        let mut o = 8;
        if flags & 0x1 != 0 { o += 4; }
        if flags & 0x4 != 0 { o += 4; }
        let per = [0x100, 0x200, 0x400, 0x800].iter().filter(|&&f| flags & f != 0).count() * 4;
        for k in 0..count {
            total += if flags & 0x100 != 0 { be32(trun, o + k * per) } else { dur_default } as u64;
        }
    }
    Some((start, start + total))
}

/// Merge [s, e) into sorted ranges; gaps under 0.1 s (rounding between fragments) close.
fn add_range(r: &mut Vec<(f64, f64)>, s: f64, e: f64) {
    r.push((s, e));
    r.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(r.len());
    for &(s, e) in r.iter() {
        match out.last_mut() {
            Some(last) if s <= last.1 + 0.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    *r = out;
}

// ---------------------------------------------------------------------------------------
// IMFByteStream over a Feed.

#[implement(IMFByteStream)]
pub struct Stream {
    feed: Arc<Feed>,
    pos: Arc<AtomicU64>,
    /// Bytes read by finished BeginRead calls, keyed by their IMFAsyncResult.
    done: Arc<Mutex<Vec<(usize, u32)>>>,
}

impl Stream {
    pub fn create(feed: Arc<Feed>) -> IMFByteStream {
        Stream { feed, pos: Arc::default(), done: Arc::default() }.into()
    }
}

const E_NOTIMPL: windows::core::HRESULT = windows::core::HRESULT(0x80004001u32 as i32);

#[allow(non_snake_case)]
impl IMFByteStream_Impl for Stream_Impl {
    fn GetCapabilities(&self) -> Result<u32> {
        Ok(MFBYTESTREAM_IS_READABLE | MFBYTESTREAM_IS_SEEKABLE)
    }
    fn GetLength(&self) -> Result<u64> {
        let d = self.feed.data.lock().unwrap();
        Ok(if d.eos { d.bytes.len() as u64 } else { u64::MAX })
    }
    fn SetLength(&self, _: u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetCurrentPosition(&self) -> Result<u64> {
        Ok(self.pos.load(Ordering::SeqCst))
    }
    fn SetCurrentPosition(&self, p: u64) -> Result<()> {
        self.pos.store(p, Ordering::SeqCst);
        Ok(())
    }
    fn IsEndOfStream(&self) -> Result<BOOL> {
        let d = self.feed.data.lock().unwrap();
        Ok((d.closed || (d.eos && self.pos.load(Ordering::SeqCst) >= d.bytes.len() as u64)).into())
    }
    fn Read(&self, pb: *mut u8, cb: u32, pcbread: *mut u32) -> Result<()> {
        // SAFETY: Media Foundation passes a writable buffer of `cb` bytes.
        let out = unsafe { std::slice::from_raw_parts_mut(pb, cb as usize) };
        let n = self.feed.read(self.pos.load(Ordering::SeqCst), out);
        self.pos.fetch_add(n as u64, Ordering::SeqCst);
        unsafe { *pcbread = n as u32 };
        Ok(())
    }
    fn BeginRead(&self, pb: *mut u8, cb: u32, cb_: Ref<IMFAsyncCallback>, state: Ref<windows::core::IUnknown>) -> Result<()> {
        // The read may block until the page appends more: finish it on its own thread so MF's
        // work queue stays free.
        let result = unsafe { MFCreateAsyncResult(None, cb_.as_ref(), state.as_ref())? };
        let pos = self.pos.load(Ordering::SeqCst);
        let (feed, at, done) = (self.feed.clone(), self.pos.clone(), self.done.clone());
        let key = windows::core::Interface::as_raw(&result) as usize;
        let (pb, res) = (pb as usize, SendCom(result));
        std::thread::spawn(move || {
            let res = res;
            // SAFETY: MF keeps the buffer alive until EndRead.
            let out = unsafe { std::slice::from_raw_parts_mut(pb as *mut u8, cb as usize) };
            let n = feed.read(pos, out);
            at.store(pos + n as u64, Ordering::SeqCst);
            done.lock().unwrap().push((key, n as u32));
            unsafe {
                let _ = res.0.SetStatus(windows::core::HRESULT(0));
                let _ = MFInvokeCallback(&res.0);
            }
        });
        Ok(())
    }
    fn EndRead(&self, r: Ref<IMFAsyncResult>) -> Result<u32> {
        let key = r.as_ref().map_or(0, |r| windows::core::Interface::as_raw(r) as usize);
        let mut done = self.done.lock().unwrap();
        let i = done.iter().position(|(k, _)| *k == key).ok_or_else(|| windows::core::Error::from(E_NOTIMPL))?;
        Ok(done.swap_remove(i).1)
    }
    fn Write(&self, _: *const u8, _: u32) -> Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn BeginWrite(&self, _: *const u8, _: u32, _: Ref<IMFAsyncCallback>, _: Ref<windows::core::IUnknown>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EndWrite(&self, _: Ref<IMFAsyncResult>) -> Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn Seek(&self, origin: MFBYTESTREAM_SEEK_ORIGIN, off: i64, _: u32) -> Result<u64> {
        let base = if origin == msoCurrent { self.pos.load(Ordering::SeqCst) as i64 } else { 0 };
        let p = (base + off).max(0) as u64;
        self.pos.store(p, Ordering::SeqCst);
        Ok(p)
    }
    fn Flush(&self) -> Result<()> {
        Ok(())
    }
    fn Close(&self) -> Result<()> {
        Ok(())
    }
}

/// COM pointer moved to the read thread. MF async results are free-threaded.
struct SendCom<T>(T);
unsafe impl<T> Send for SendCom<T> {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmp4_ranges() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media");
        let v = std::fs::read(dir.join("v.mp4")).unwrap();
        let f = Feed::default();
        // Split appends mid-box: the scan must wait for whole boxes.
        for c in v.chunks(7000) {
            f.append(c);
        }
        let r = f.ranges();
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].0 < 0.05 && (r[0].1 - 4.0).abs() < 0.1, "{r:?}");
        f.remove(1.0, 2.0);
        assert_eq!(f.ranges().len(), 2);
    }
}
