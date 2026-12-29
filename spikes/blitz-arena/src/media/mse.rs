//! Media Source Extensions plumbing outside the arena: a SourceBuffer's track buffer (`Feed`).
//! Appended bytes run through the segment parser loop (MSE 3.5.1): init segments (moov) give
//! the codec configuration, each moof + mdat pair becomes coded frames (fmp4.rs). Frames are
//! kept in decode order by timestamp, not append order, so a seek backwards or a re-append of
//! a range (quality switch, refill after remove) replaces the old frames (coded frame
//! processing, 3.5.8 step 1.14). mft.rs decodes them.
//!
//! Memory: each moof + mdat pair is one shared chunk the frames point into; remove() and
//! overlapping appends drop frames, and a chunk is freed with its last frame.
// ponytail: 'segments' mode only (no 'sequence'), no append window, one track per SourceBuffer,
// an AAC configuration change mid-stream keeps the first decoder.

use super::fmp4::{self, Init};
use super::webm;
use std::sync::{Arc, Mutex};

/// One coded frame: times in seconds (timestampOffset applied), bytes `off..off + len` of `chunk`.
#[derive(Clone)]
pub struct Frame {
    pub pts: f64,
    pub dts: f64,
    pub dur: f64,
    pub key: bool,
    /// Index of the init segment the frame belongs to (`Feed::init_at`).
    pub init: usize,
    chunk: Arc<Chunk>,
    off: usize,
    len: usize,
}

impl Frame {
    pub fn bytes(&self) -> &[u8] {
        self.chunk.bytes.get(self.off..self.off + self.len).unwrap_or(&[])
    }
}

/// A moof + mdat pair as appended (re-appended as is after a revive).
struct Chunk {
    bytes: Vec<u8>,
    init: usize,
}

#[derive(Default)]
struct Data {
    /// Appended bytes not parsed yet (an incomplete box); `buf[0]` is stream offset `pos`.
    buf: Vec<u8>,
    pos: usize,
    /// Every init segment seen: parsed, and its raw moov box.
    inits: Vec<(Init, Vec<u8>)>,
    /// The last moof (raw box and its stream offset), waiting for its mdat.
    moof: Option<(Vec<u8>, usize)>,
    /// Coded frames sorted by dts.
    frames: Vec<Frame>,
    ranges: Vec<(f64, f64)>,
    eos: bool,
    closed: bool,
    /// WebM byte stream (else ISO BMFF), and for WebM: the track kind this buffer plays, the
    /// EBML header and Info element of the current init segment, the Info's TimecodeScale.
    webm: Option<WebmState>,
    /// The kind of track this buffer plays (None: the first decodable one).
    video: Option<bool>,
    /// WebM video with alpha: the alpha stream, a track buffer sharing this one's chunks.
    alpha: Option<Arc<Feed>>,
}

#[derive(Default)]
struct WebmState {
    video: bool,
    ebml: Vec<u8>,
    info: Vec<u8>,
    scale: u64,
}

#[derive(Default)]
pub struct Feed {
    data: Mutex<Data>,
}

/// Gaps below this between frames or fragments count as continuous (timestamp rounding).
const GAP: f64 = 0.1;

impl Feed {
    /// A SourceBuffer for the WebM byte stream format playing its video (or audio) track.
    pub fn webm(video: bool) -> Feed {
        Feed { data: Mutex::new(Data { webm: Some(WebmState { video, scale: 1_000_000, ..Default::default() }), video: Some(video), ..Default::default() }) }
    }
    /// A SourceBuffer for the ISO BMFF byte stream format playing its video (or audio) track.
    pub fn mp4(video: bool) -> Feed {
        Feed { data: Mutex::new(Data { video: Some(video), ..Default::default() }) }
    }

    /// The alpha stream of a WebM video with AlphaMode 1.
    pub fn alpha(&self) -> Option<Arc<Feed>> {
        self.data.lock().unwrap().alpha.clone()
    }

    /// An init segment has arrived, or the stream ended: a decoder can be set up.
    pub fn has_init(&self) -> bool {
        let d = self.data.lock().unwrap();
        !d.inits.is_empty() || d.eos || d.closed
    }

    /// The first init segment (the decoder is configured from it).
    pub fn init(&self) -> Option<Init> {
        self.init_at(0)
    }
    pub fn init_at(&self, i: usize) -> Option<Init> {
        self.data.lock().unwrap().inits.get(i).map(|(n, _)| n.clone())
    }

    /// appendBuffer(): run the segment parser loop over `b`; `offset` is timestampOffset.
    pub fn append(&self, b: &[u8], offset: f64) {
        let mut d = self.data.lock().unwrap();
        d.eos = false;
        if let Some(a) = &d.alpha {
            a.data.lock().unwrap().eos = false;
        }
        d.buf.extend_from_slice(b);
        if d.webm.is_some() {
            scan_webm(&mut d, offset);
        } else {
            scan(&mut d, offset);
        }
    }
    /// abort() / the "reset parser state" algorithm: drop a partly appended box.
    pub fn abort(&self) {
        let mut d = self.data.lock().unwrap();
        let n = d.buf.len();
        d.pos += n;
        d.buf.clear();
        d.moof = None;
    }
    pub fn end(&self) {
        let mut d = self.data.lock().unwrap();
        d.eos = true;
        if let Some(a) = &d.alpha {
            a.end();
        }
    }
    /// Element destroyed or tab hibernating: no more data will come.
    pub fn close(&self) {
        let mut d = self.data.lock().unwrap();
        d.closed = true;
        if let Some(a) = &d.alpha {
            a.close();
        }
    }
    /// endOfStream() was called or the feed was closed.
    pub fn ended(&self) -> bool {
        let d = self.data.lock().unwrap();
        d.eos || d.closed
    }
    /// The buffered media as appendable bytes: init segments and the chunks still holding
    /// frames, in time order (saved into the tab before hibernation, re-appended on revive).
    pub fn bytes(&self) -> Vec<u8> {
        let d = self.data.lock().unwrap();
        let mut out = Vec::new();
        let mut seen: Vec<*const Chunk> = Vec::new();
        let mut cur = usize::MAX;
        for f in &d.frames {
            let p = Arc::as_ptr(&f.chunk);
            if seen.contains(&p) {
                continue;
            }
            seen.push(p);
            if f.chunk.init != cur {
                cur = f.chunk.init;
                out.extend_from_slice(d.inits.get(cur).map_or(&[][..], |(_, raw)| raw));
            }
            out.extend_from_slice(&f.chunk.bytes);
        }
        if out.is_empty() {
            if let Some((_, raw)) = d.inits.first() {
                out.extend_from_slice(raw);
            }
        }
        out
    }
    /// Media at `t` has been appended (or no more will come): playback at `t` need not wait.
    pub fn buffered(&self, t: f64) -> bool {
        let d = self.data.lock().unwrap();
        d.eos || d.closed || d.ranges.iter().any(|&(s, e)| s - GAP <= t && t < e)
    }
    pub fn ranges(&self) -> Vec<(f64, f64)> {
        self.data.lock().unwrap().ranges.clone()
    }

    /// The next frame to decode after one that ended at `expect` (dts >= `from`): None if it has
    /// not been appended yet (a gap before it counts as missing data).
    pub fn next_frame(&self, from: f64, expect: f64) -> Option<Frame> {
        let d = self.data.lock().unwrap();
        let i = d.frames.partition_point(|f| f.dts < from);
        let f = d.frames.get(i)?;
        (f.dts <= expect + GAP).then(|| f.clone())
    }
    /// Frames are appended after the decode position (none at or past `from`).
    pub fn has_after(&self, from: f64) -> bool {
        let d = self.data.lock().unwrap();
        d.frames.last().is_some_and(|f| f.dts >= from)
    }
    /// The keyframe to decode from for a seek to `t`: the latest one presented at or before
    /// `t`, else the earliest keyframe after it.
    pub fn keyframe_for(&self, t: f64) -> Option<Frame> {
        let d = self.data.lock().unwrap();
        let keys = d.frames.iter().filter(|f| f.key);
        let before = keys.clone().filter(|f| f.pts <= t + 1e-6).max_by(|a, b| a.pts.total_cmp(&b.pts));
        before.or_else(|| keys.min_by(|a, b| a.pts.total_cmp(&b.pts))).cloned()
    }

    /// SourceBuffer.remove(): drop the frames presented in [start, end), and the frames that
    /// depend on them up to the next keyframe (MSE 3.5.9 "coded frame removal").
    pub fn remove(&self, start: f64, end: f64) {
        let mut d = self.data.lock().unwrap();
        remove_frames(&mut d.frames, start, end);
        d.ranges = ranges_of(&d.frames);
        if let Some(a) = &d.alpha {
            a.remove(start, end);
        }
    }
}

/// Drop frames presented in [start, end) and their dependents (until the next keyframe).
fn remove_frames(frames: &mut Vec<Frame>, start: f64, end: f64) {
    let mut dropping = false;
    frames.retain(|f| {
        let hit = f.pts >= start && f.pts < end;
        if hit {
            dropping = true;
        } else if f.key {
            dropping = false;
        }
        !(hit || dropping)
    });
}

/// Buffered ranges: presentation intervals merged across gaps under GAP.
fn ranges_of(frames: &[Frame]) -> Vec<(f64, f64)> {
    let mut iv: Vec<(f64, f64)> = frames.iter().map(|f| (f.pts.max(0.0), f.pts + f.dur)).collect();
    iv.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (s, e) in iv {
        match out.last_mut() {
            Some(last) if s <= last.1 + GAP => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// Merge [s, e) into sorted ranges.
fn add_range(r: &mut Vec<(f64, f64)>, s: f64, e: f64) {
    r.push((s, e));
    r.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(r.len());
    for &(s, e) in r.iter() {
        match out.last_mut() {
            Some(last) if s <= last.1 + GAP => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    *r = out;
}

/// The segment parser loop over every complete top-level box in `d.buf`.
fn scan(d: &mut Data, offset: f64) {
    let mut i = 0;
    loop {
        let size = match fmp4::be32(&d.buf, i) as usize {
            1 => fmp4::be64(&d.buf, i + 8) as usize, // 64-bit largesize
            s => s,
        };
        if size < 8 || i + size > d.buf.len() {
            break; // incomplete box: wait for more bytes
        }
        let kind: [u8; 4] = d.buf[i + 4..i + 8].try_into().unwrap();
        let abs = d.pos + i;
        match &kind {
            b"moov" => {
                let init = fmp4::parse_init(&d.buf[i + 8..i + size], d.video);
                let raw = d.buf[i..i + size].to_vec();
                // A repeated identical init segment (YouTube sends one per request) is the same one.
                if d.inits.last().is_none_or(|(_, r)| *r != raw) {
                    d.inits.push((init, raw));
                }
                d.moof = None;
            }
            b"moof" => d.moof = Some((d.buf[i..i + size].to_vec(), abs)),
            b"mdat" => {
                if let Some((moof, moof_abs)) = d.moof.take() {
                    let mut bytes = moof;
                    bytes.extend_from_slice(&d.buf[i..i + size]);
                    add_chunk(d, bytes, moof_abs, offset);
                }
            }
            _ => {} // ftyp, styp, sidx, emsg, free: nothing to keep
        }
        i += size;
    }
    d.buf.drain(..i);
    d.pos += i;
}

/// The segment parser loop for the WebM byte stream format: top-level elements of `d.buf`.
/// The Segment is entered, not waited for (its size covers the whole stream, or is unknown);
/// an init segment is the EBML header + Info + Tracks, a media segment a Cluster.
fn scan_webm(d: &mut Data, offset: f64) {
    let mut i = 0;
    loop {
        let Some((id, il)) = webm::id(&d.buf[i..]) else { break };
        let Some((size, sl)) = webm::size(&d.buf[i + il..]) else { break };
        let start = i + il + sl;
        if id == webm::SEGMENT {
            i = start; // enter
            continue;
        }
        let end = if size != webm::UNKNOWN {
            match start.checked_add(size as usize) {
                Some(e) if e <= d.buf.len() => e,
                _ => break, // incomplete element: wait for more bytes
            }
        } else if id == webm::CLUSTER {
            match webm::unknown_cluster_end(&d.buf, start) {
                Some(e) => e,
                None if d.eos => d.buf.len(),
                None => break,
            }
        } else {
            i = start; // another master of unknown size: enter it
            continue;
        };
        let w = d.webm.as_mut().expect("webm feed");
        match id {
            webm::EBML => w.ebml = d.buf[i..end].to_vec(),
            webm::INFO => {
                w.scale = webm::timecode_scale(&d.buf[start..end]);
                w.info = d.buf[i..end].to_vec();
            }
            webm::TRACKS => {
                let init = webm::parse_tracks(&d.buf[start..end], w.video);
                let alpha = w.video && webm::has_alpha(&d.buf[start..end]);
                // Re-appendable init segment: EBML header, a Segment of unknown size, Info, Tracks.
                let mut raw = w.ebml.clone();
                raw.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
                raw.extend_from_slice(&w.info);
                raw.extend_from_slice(&d.buf[i..end]);
                if d.inits.last().is_none_or(|(_, r)| *r != raw) {
                    d.inits.push((init, raw));
                }
                if alpha && d.alpha.is_none() {
                    d.alpha = Some(Arc::new(Feed::webm(true)));
                }
                // The same init segments, so frames' init indexes match.
                if let Some(a) = &d.alpha {
                    a.data.lock().unwrap().inits = d.inits.clone();
                }
            }
            webm::CLUSTER => {
                if let Some(ii) = d.inits.len().checked_sub(1) {
                    let scale = w.scale;
                    // Kept with an explicit size (an unknown-size cluster re-appends as is).
                    let payload = &d.buf[start..end];
                    let mut bytes = vec![0x1F, 0x43, 0xB6, 0x75, 0x01];
                    bytes.extend_from_slice(&(payload.len() as u64).to_be_bytes()[1..]);
                    let base = bytes.len();
                    bytes.extend_from_slice(payload);
                    let samples = |alpha| {
                        let mut v = webm::parse_cluster(payload, &d.inits[ii].0, scale, alpha);
                        v.iter_mut().for_each(|s| s.off += base);
                        v
                    };
                    let (colour, extra) = (samples(false), d.alpha.clone().map(|a| (a, samples(true))));
                    let chunk = Arc::new(Chunk { bytes, init: ii });
                    if let Some((a, s)) = extra {
                        add_samples(&mut a.data.lock().unwrap(), chunk.clone(), s, offset);
                    }
                    add_samples(d, chunk, colour, offset);
                }
            }
            _ => {} // SeekHead, Cues, Tags, Void: nothing to keep
        }
        i = end;
    }
    d.buf.drain(..i);
    d.pos += i;
}

/// Coded frame processing for one moof + mdat chunk (`bytes`, moof at stream offset `abs`).
fn add_chunk(d: &mut Data, bytes: Vec<u8>, abs: usize, offset: f64) {
    let Some(ii) = d.inits.len().checked_sub(1) else { return };
    let init = &d.inits[ii].0;
    if init.timescale == 0 {
        return;
    }
    let moof_len = fmp4::be32(&bytes, 0) as usize;
    // Offsets are absolute in the stream; the chunk starts at the moof.
    let samples = fmp4::parse_fragment(&bytes[8..moof_len.min(bytes.len())], abs, init).into_iter().filter_map(|mut s| {
        s.off = s.off.checked_sub(abs)?;
        Some(s)
    });
    let samples = samples.collect();
    add_samples(d, Arc::new(Chunk { bytes, init: ii }), samples, offset);
}

/// Coded frame processing (MSE 3.5.8) for the samples of one chunk (offsets within `bytes`).
fn add_samples(d: &mut Data, chunk: Arc<Chunk>, samples: Vec<fmp4::Sample>, offset: f64) {
    let ii = chunk.init;
    let new: Vec<Frame> = samples
        .into_iter()
        .filter(|s| s.off + s.len <= chunk.bytes.len())
        .map(|s| Frame { pts: s.pts + offset, dts: s.dts + offset, dur: s.dur, key: s.key, init: ii, chunk: chunk.clone(), off: s.off, len: s.len })
        .collect();
    if new.is_empty() {
        return;
    }
    let start = new.iter().map(|f| f.pts).fold(f64::INFINITY, f64::min);
    let end = new.iter().map(|f| f.pts + f.dur).fold(f64::NEG_INFINITY, f64::max);
    // Overlap: frames already presented in the new range are replaced.
    let before = d.frames.len();
    remove_frames(&mut d.frames, start, end);
    let replaced = d.frames.len() != before;
    for f in new {
        let at = d.frames.partition_point(|g| g.dts <= f.dts);
        d.frames.insert(at, f);
    }
    if replaced {
        d.ranges = ranges_of(&d.frames);
    } else {
        add_range(&mut d.ranges, start.max(0.0), end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmp4_ranges_and_frames() {
        let dir = crate::tests_dir().join("media");
        let v = std::fs::read(dir.join("v.mp4")).unwrap();
        let f = Feed::default();
        // Split appends mid-box: the scan must wait for whole boxes.
        for c in v.chunks(7000) {
            f.append(c, 0.0);
        }
        let r = f.ranges();
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].0 < 0.05 && (r[0].1 - 4.0).abs() < 0.1, "{r:?}");
        assert!(matches!(f.init().and_then(|i| i.codec), Some(fmp4::Codec::Avc { .. })));
        let first = f.next_frame(f64::NEG_INFINITY, f64::INFINITY).unwrap();
        assert!(first.key && !first.bytes().is_empty());
        assert_eq!(f.keyframe_for(0.0).unwrap().dts, first.dts);
        assert!(f.buffered(1.5) && !f.buffered(70.0));
        // Re-appending the same media replaces it (no duplicate frames, same ranges).
        let n = f.data.lock().unwrap().frames.len();
        f.append(&v, 0.0);
        assert_eq!(f.data.lock().unwrap().frames.len(), n);
        assert_eq!(f.ranges().len(), 1);
        // timestampOffset shifts appended media.
        let g = Feed::default();
        g.append(&v, 10.0);
        assert!(g.buffered(11.5) && !g.buffered(1.5));
        // Hibernation bytes re-append to the same buffer.
        let k = Feed::default();
        k.append(&f.bytes(), 0.0);
        assert_eq!(k.ranges(), f.ranges());
        f.remove(1.0, 2.0);
        assert!(!f.buffered(1.5));
        assert_eq!(f.ranges().len(), 2);
        // A truncated append followed by abort() leaves the parser in sync.
        let h = Feed::default();
        h.append(&v[..v.len() / 2], 0.0);
        h.abort();
        h.append(&v, 0.0);
        assert_eq!(h.ranges().len(), 1, "{:?}", h.ranges());
    }
}
