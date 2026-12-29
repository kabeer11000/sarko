//! WebM VP9 with a transparent background (Matroska AlphaMode 1): the alpha plane is a second
//! VP9 stream in each block's BlockAdditions, its luma being the alpha. Media Foundation's
//! source reader drops it, so such a file is loaded whole and played by our demuxer (webm.rs,
//! mse.rs: a sibling `Feed` holds the alpha stream) and decoder transforms; a second, software
//! decoder's luma goes into the alpha byte of each shown frame (straight alpha). Everything else
//! keeps the source reader: only a VP9 source costs one extra ranged read of its header.
//! Runs on the player thread, outside arenas.
// ponytail: CPU frames only for these (no shared GPU surface), the whole file held in memory
// (decorative clips are a few MB); stream it through the feed if large ones show up.

use super::fmp4::Codec;
use super::mft::{MseTrack, Next};
use super::mse::Feed;
use super::webm;
use std::sync::Arc;
use windows::Win32::Media::MediaFoundation::*;

/// Where Tracks must be found.
const HEAD: usize = 64 * 1024;

/// The source reader's video stream is VP9.
pub fn is_vp9(r: &IMFSourceReader) -> bool {
    // SAFETY: reading the native type of a live reader.
    unsafe { r.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0).and_then(|t| t.GetGUID(&MF_MT_SUBTYPE)).is_ok_and(|g| g == MFVideoFormat_VP90) }
}

/// The feeds (is video, feed) of `url` (path or web URL) if it is a WebM with alpha. None also
/// when it has audio our demuxer cannot play (Vorbis): sound beats transparency.
pub fn load(url: &str) -> Option<Vec<(bool, Arc<Feed>)>> {
    let web = url.starts_with("http://") || url.starts_with("https://");
    let (head, whole) = if web {
        let r = crate::net::fetch_with(url, "GET", None, &[("Range".into(), format!("bytes=0-{}", HEAD - 1))]).ok()?;
        let whole = r.status == 200; // the server ignored the range
        (r.body, whole)
    } else {
        let mut head = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(std::fs::File::open(url).ok()?, HEAD as u64), &mut head).ok()?;
        (head, false)
    };
    let tracks = webm::alpha_tracks(&head)?;
    let audio = webm::parse_tracks(tracks, false);
    if audio.track_id != 0 && !matches!(audio.codec, Some(Codec::Opus { .. })) {
        return None;
    }
    let body = match () {
        _ if whole => head.clone(),
        _ if web => crate::net::fetch(url).ok().filter(|r| r.status == 200)?.body,
        // The same cap as a download's (net.rs MAX_BODY): the file is held whole.
        _ if std::fs::metadata(url).ok()?.len() > 32 << 20 => return None,
        _ => std::fs::read(url).ok()?,
    };
    let feed = |video| {
        let f = Arc::new(Feed::webm(video));
        f.append(&body, 0.0);
        // An empty Cues element closes a last Cluster of unknown size (live-muxed files).
        f.append(&[0x1C, 0x53, 0xBB, 0x6B, 0x80], 0.0);
        f.end();
        (video, f)
    };
    let mut out = vec![feed(true)];
    if audio.codec.is_some() {
        out.push(feed(false));
    }
    Some(out)
}

/// The alpha stream's decoder, kept in step with the colour frames that are shown.
pub struct Alpha {
    track: MseTrack,
    /// The last decoded alpha frame and its time.
    held: Option<(f64, IMFSample)>,
}

impl Alpha {
    /// `colour`: the video feed; None if it has no alpha stream.
    pub fn new(colour: &Feed) -> Option<Alpha> {
        // No D3D manager: software decode, the luma plane is read on the CPU.
        Some(Alpha { track: MseTrack::new(colour.alpha()?, None)?, held: None })
    }

    pub fn seek(&mut self, t: f64) {
        self.track.seek(t);
        self.held = None;
    }

    /// Put the alpha of the frame at `pts` into the BGRA image `px` of `size` (which may be
    /// scaled down from the video).
    pub fn apply(&mut self, pts: f64, px: &mut [u8], size: (u32, u32)) {
        while self.held.as_ref().is_none_or(|h| h.0 < pts - 0.001) {
            match self.track.next() {
                Next::Sample(t, s) => self.held = Some((t, s)),
                _ => break,
            }
        }
        if let Some((_, s)) = &self.held {
            self.track.luma(s, |luma, stride, from| merge(px, size, luma, stride, from));
        }
    }
}

/// Luma (`from` pixels, rows `stride` apart) into the alpha bytes of `px` (`to` pixels). Scaled
/// down, each pixel averages the four corners of the source area it covers.
// ponytail: aliases past 3x downscale; a real box filter if that shows.
fn merge(px: &mut [u8], to: (u32, u32), luma: &[u8], stride: usize, from: (u32, u32)) {
    let (w, h, fw, fh) = (to.0 as usize, to.1 as usize, from.0 as usize, from.1 as usize);
    if w == 0 || h == 0 || fw == 0 || fh == 0 || fw > stride || px.len() < w * h * 4 || luma.len() < stride * (fh - 1) + fw {
        return;
    }
    let span = |i: usize, n: usize, of: usize| (i * of / n, (((i + 1) * of).div_ceil(n) - 1).min(of - 1));
    let xs: Vec<(usize, usize)> = if (w, h) == (fw, fh) { Vec::new() } else { (0..w).map(|x| span(x, w, fw)).collect() };
    for (y, row) in px.chunks_exact_mut(w * 4).take(h).enumerate() {
        if xs.is_empty() {
            for (p, &a) in row.chunks_exact_mut(4).zip(&luma[y * stride..y * stride + fw]) {
                p[3] = a;
            }
            continue;
        }
        let (y0, y1) = span(y, h, fh);
        let (top, bottom) = (&luma[y0 * stride..y0 * stride + fw], &luma[y1 * stride..y1 * stride + fw]);
        for (p, &(x0, x1)) in row.chunks_exact_mut(4).zip(&xs) {
            p[3] = ((top[x0] as u32 + top[x1] as u32 + bottom[x0] as u32 + bottom[x1] as u32 + 2) / 4) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_full_and_scaled() {
        // 4x2 luma with a padded stride of 5.
        let luma = [0, 0, 255, 255, 9, 0, 0, 255, 255, 9];
        let mut px = vec![7u8; 4 * 2 * 4];
        merge(&mut px, (4, 2), &luma, 5, (4, 2));
        assert_eq!(px.chunks(4).map(|p| p[3]).collect::<Vec<_>>(), [0, 0, 255, 255, 0, 0, 255, 255]);
        let mut half = vec![7u8; 2 * 4];
        merge(&mut half, (2, 1), &luma, 5, (4, 2));
        assert_eq!([half[3], half[7], half[0]], [0, 255, 7]);
    }

    #[test]
    fn alpha_fixture_demuxes() {
        let path = crate::tests_dir().join("media").join("alpha.webm");
        let feeds = load(&path.display().to_string()).expect("alpha.webm has alpha");
        let colour = &feeds[0].1;
        let alpha = colour.alpha().expect("alpha stream");
        assert_eq!(alpha.ranges(), colour.ranges());
        assert!(alpha.keyframe_for(0.5).is_some_and(|f| !f.bytes().is_empty() && f.key));
        assert!(load(&crate::tests_dir().join("media").join("clip.webm").display().to_string()).is_none());
    }
}
