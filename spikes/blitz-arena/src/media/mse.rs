//! Media Source Extensions plumbing outside the arena: a SourceBuffer's appended bytes (`Feed`),
//! the init segment's codec configuration and the coded samples indexed from each `moof`
//! (fmp4.rs), and their buffered time ranges. mft.rs decodes the samples.
//!
//! Bytes are appended in order and never compacted. A seek re-appends later fragments after
//! earlier ones; the decoder starts at the keyframe before the target and the player skips
//! samples before it.
// ponytail: appended bytes are kept until the element dies (no eviction on remove()); fine for
// short clips and minutes of YouTube, evict by moof offsets if memory matters.

use super::fmp4::{self, Init, Sample};
use std::sync::Mutex;

#[derive(Default)]
struct Data {
    bytes: Vec<u8>,
    /// Bytes [0, parsed) have been scanned for boxes.
    parsed: usize,
    init: Option<Init>,
    /// Coded samples in append order; `off..off + len` may still be missing (mdat in flight).
    samples: Vec<Sample>,
    ranges: Vec<(f64, f64)>,
    eos: bool,
    closed: bool,
}

#[derive(Default)]
pub struct Feed {
    data: Mutex<Data>,
}

impl Feed {
    /// The init segment (moov) has arrived, or the stream ended: a decoder can be set up.
    pub fn has_init(&self) -> bool {
        let d = self.data.lock().unwrap();
        d.init.is_some() || d.eos || d.closed
    }

    pub fn init(&self) -> Option<Init> {
        self.data.lock().unwrap().init.clone()
    }

    pub fn append(&self, b: &[u8]) {
        let mut d = self.data.lock().unwrap();
        d.bytes.extend_from_slice(b);
        scan(&mut d);
    }
    pub fn end(&self) {
        self.data.lock().unwrap().eos = true;
    }
    /// Element destroyed or tab hibernating: no more data will come.
    pub fn close(&self) {
        self.data.lock().unwrap().closed = true;
    }
    /// endOfStream() was called or the feed was closed.
    pub fn ended(&self) -> bool {
        let d = self.data.lock().unwrap();
        d.eos || d.closed
    }
    /// Every appended byte (saved into the tab before hibernation, re-appended on revive).
    pub fn bytes(&self) -> Vec<u8> {
        self.data.lock().unwrap().bytes.clone()
    }
    pub fn len(&self) -> usize {
        self.data.lock().unwrap().bytes.len()
    }
    /// Media at `t` has been appended (or no more will come): playback at `t` need not wait.
    pub fn buffered(&self, t: f64) -> bool {
        let d = self.data.lock().unwrap();
        d.eos || d.closed || d.ranges.iter().any(|&(s, e)| s - 0.1 <= t && t < e)
    }
    pub fn ranges(&self) -> Vec<(f64, f64)> {
        self.data.lock().unwrap().ranges.clone()
    }

    /// Sample `i` and its bytes, once all of them have been appended.
    pub fn sample(&self, i: usize) -> Option<(Sample, Vec<u8>)> {
        let d = self.data.lock().unwrap();
        let s = *d.samples.get(i)?;
        let bytes = d.bytes.get(s.off..s.off + s.len)?.to_vec();
        Some((s, bytes))
    }
    pub fn sample_count(&self) -> usize {
        self.data.lock().unwrap().samples.len()
    }
    /// Index of the keyframe to decode from for a seek to `t`: the latest keyframe at or before
    /// `t` (the earliest one if none is), 0 without samples.
    pub fn keyframe_for(&self, t: f64) -> usize {
        let d = self.data.lock().unwrap();
        let keys = d.samples.iter().enumerate().filter(|(_, s)| s.key);
        let before = keys.clone().filter(|(_, s)| s.pts <= t + 1e-6).max_by(|a, b| a.1.pts.total_cmp(&b.1.pts));
        before.or_else(|| keys.min_by(|a, b| a.1.pts.total_cmp(&b.1.pts))).map_or(0, |(i, _)| i)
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
}

/// Index every complete top-level box appended since the last scan: the init segment's codec
/// configuration, then each moof's samples and the time range they cover.
fn scan(d: &mut Data) {
    loop {
        let i = d.parsed;
        let size = fmp4::be32(&d.bytes, i) as usize;
        if size < 8 || i + size > d.bytes.len() {
            return; // incomplete box: wait for more bytes
        }
        let kind: [u8; 4] = d.bytes[i + 4..i + 8].try_into().unwrap();
        if &kind == b"moov" {
            d.init = Some(fmp4::parse_init(&d.bytes[i + 8..i + size]));
        } else if &kind == b"moof"
            && let Some(init) = d.init.as_ref().filter(|n| n.timescale > 0)
        {
            let samples = fmp4::parse_fragment(&d.bytes[i + 8..i + size], i, init);
            let start = samples.iter().map(|s| s.pts.min(s.dts)).fold(f64::INFINITY, f64::min);
            let end = samples.iter().map(|s| s.pts + s.dur).fold(f64::NEG_INFINITY, f64::max);
            if start < end {
                add_range(&mut d.ranges, start.max(0.0), end);
            }
            d.samples.extend(samples);
        }
        d.parsed = i + size;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmp4_ranges_and_samples() {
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
        assert!(matches!(f.init().and_then(|i| i.codec), Some(fmp4::Codec::Avc { .. })));
        let n = f.sample_count();
        assert!(n > 50, "{n} samples");
        let (first, bytes) = f.sample(0).unwrap();
        assert!(first.key && bytes.len() == first.len && first.len > 0);
        assert_eq!(f.keyframe_for(0.0), 0);
        assert!(f.buffered(1.5) && !f.buffered(70.0));
        f.remove(1.0, 2.0);
        assert!(!f.buffered(1.5));
        assert_eq!(f.ranges().len(), 2);
    }
}
