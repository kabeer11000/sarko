//! An MSE track: coded samples from a SourceBuffer's `Feed` (fmp4.rs) decoded by Media
//! Foundation's H.264 / AAC decoder transforms, handed to the player as the same IMFSamples a
//! source reader produces (BGRA video frames, float PCM audio). Runs on the player thread
//! (COM initialised there), outside arenas.
//!
//! No file parser sits in between, so playback starts as soon as samples are appended and
//! never waits for read-ahead the page will not append (see fmp4.rs).
// ponytail: software decode, NV12 -> BGRA on the CPU (fine to 1080p30); hand the decoder the
// player's D3D11 manager and keep frames on the GPU if 4K / 60 fps matter.

use super::fmp4::{self, Codec};
use super::mse::Feed;
use std::sync::Arc;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::core::Result;

pub enum Next {
    /// Presentation time (s) and a decoded sample.
    Sample(f64, IMFSample),
    /// Nothing decodable yet: the page has not appended the next samples.
    Wait,
    /// endOfStream() and the decoder is drained.
    End,
}

pub struct MseTrack {
    feed: Arc<Feed>,
    mft: IMFTransform,
    codec: Codec,
    /// Next sample (in append order) to give the decoder.
    next: usize,
    /// A seek to a time not appended yet: pick its keyframe once that media arrives.
    target: Option<f64>,
    drained: bool,
    /// Decoder output: allocate samples ourselves unless the decoder provides them.
    provides: bool,
    out_size: u32,
    /// Video: decoder frame geometry (NV12, padded) and the displayed size.
    frame: (u32, u32),
    stride: u32,
    display: (u32, u32),
    /// The output media type (float PCM for audio; the player sizes WASAPI from it).
    pub out_type: IMFMediaType,
}

fn hr<T>(r: Result<T>) -> Option<T> {
    r.ok()
}

impl MseTrack {
    pub fn new(feed: Arc<Feed>) -> Option<MseTrack> {
        let codec = feed.init()?.codec?;
        // Safety: COM calls on the player thread; every interface is owned by the track.
        unsafe {
            let (clsid, input) = match &codec {
                Codec::Avc { width, height, .. } => {
                    let t = hr(MFCreateMediaType())?;
                    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
                    t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).ok()?;
                    t.SetUINT64(&MF_MT_FRAME_SIZE, ((*width as u64) << 32) | *height as u64).ok()?;
                    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ok()?;
                    (CLSID_MSH264DecoderMFT, t)
                }
                Codec::Aac { asc, channels, rate } => {
                    let t = hr(MFCreateMediaType())?;
                    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ok()?;
                    t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).ok()?;
                    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, *rate).ok()?;
                    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, *channels).ok()?;
                    t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ok()?;
                    t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).ok()?; // raw AAC frames
                    // HEAACWAVEINFO after WAVEFORMATEX: payload type 0, profile-level 0xFE
                    // (unspecified), struct type 0, reserved; then the AudioSpecificConfig.
                    let mut user = vec![0u8, 0, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                    user.extend_from_slice(asc);
                    t.SetBlob(&MF_MT_USER_DATA, &user).ok()?;
                    (CLSID_MSAACDecMFT, t)
                }
            };
            let mft: IMFTransform = hr(CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER))?;
            mft.SetInputType(0, &input, 0).ok()?;
            let video = matches!(codec, Codec::Avc { .. });
            let display = match &codec {
                Codec::Avc { width, height, .. } => (*width, *height),
                _ => (0, 0),
            };
            let mut t = MseTrack { feed, mft, codec, next: 0, target: None, drained: false, provides: false, out_size: 0, frame: display, stride: display.0, display, out_type: hr(MFCreateMediaType())? };
            t.set_output(if video { MFVideoFormat_NV12 } else { MFAudioFormat_Float })?;
            let _ = t.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = t.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            Some(t)
        }
    }

    /// Pick the decoder's output type with `subtype` (NV12 / float PCM) and record its geometry.
    fn set_output(&mut self, subtype: windows::core::GUID) -> Option<()> {
        // Safety: as in `new`.
        unsafe {
            let mut i = 0;
            let ty = loop {
                let t = hr(self.mft.GetOutputAvailableType(0, i))?;
                if t.GetGUID(&MF_MT_SUBTYPE).is_ok_and(|g| g == subtype) {
                    break t;
                }
                i += 1;
            };
            self.mft.SetOutputType(0, &ty, 0).ok()?;
            if let Ok(size) = ty.GetUINT64(&MF_MT_FRAME_SIZE) {
                self.frame = ((size >> 32) as u32, size as u32);
                self.stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(self.frame.0, |s| s as i32 as u32);
            }
            let info = hr(self.mft.GetOutputStreamInfo(0))?;
            self.provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            self.out_size = info.cbSize;
            self.out_type = ty;
            Some(())
        }
    }

    pub fn is_video(&self) -> bool {
        matches!(self.codec, Codec::Avc { .. })
    }
    /// The displayed video size.
    pub fn size(&self) -> (u32, u32) {
        self.display
    }

    /// Decode until a sample comes out, more input is needed and not appended yet, or the end.
    pub fn next(&mut self) -> Next {
        if let Some(t) = self.target {
            if !self.feed.buffered(t) {
                return Next::Wait;
            }
            self.next = self.feed.keyframe_for(t);
            self.target = None;
        }
        loop {
            match self.output() {
                Ok(Some((pts, s))) => return Next::Sample(pts, s),
                Ok(None) => {}
                Err(()) => return Next::End,
            }
            if self.drained {
                return Next::End;
            }
            match self.feed.sample(self.next) {
                Some((s, bytes)) => {
                    self.next += 1;
                    let data = match &self.codec {
                        Codec::Avc { sps, pps, nal_len, .. } => fmp4::avc_annexb(&bytes, s.key, sps, pps, *nal_len),
                        Codec::Aac { .. } => bytes,
                    };
                    if self.input(&data, s.pts, s.dur).is_none() {
                        return Next::End;
                    }
                }
                None if self.feed.ended() && self.next >= self.feed.sample_count() => {
                    // Safety: as in `new`.
                    let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) };
                    self.drained = true;
                }
                None => return Next::Wait,
            }
        }
    }

    fn input(&mut self, data: &[u8], pts: f64, dur: f64) -> Option<()> {
        // Safety: the buffer is ours and filled before ProcessInput takes a reference to it.
        unsafe {
            let buf = hr(MFCreateMemoryBuffer(data.len() as u32))?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).ok()?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buf.Unlock().ok()?;
            buf.SetCurrentLength(data.len() as u32).ok()?;
            let s = hr(MFCreateSample())?;
            s.AddBuffer(&buf).ok()?;
            s.SetSampleTime((pts * 1e7) as i64).ok()?;
            s.SetSampleDuration((dur * 1e7) as i64).ok()?;
            match self.mft.ProcessInput(0, &s, 0) {
                Ok(()) => Some(()),
                // MF_E_NOTACCEPTING: output first, then the same input again.
                Err(e) if e.code().0 as u32 == 0xC00D36B5 => {
                    while let Ok(Some(_)) = self.output() {}
                    self.mft.ProcessInput(0, &s, 0).ok()
                }
                Err(_) => None,
            }
        }
    }

    /// One decoded sample if the decoder has one: Ok(None) when it needs more input, Err at a
    /// hard error.
    fn output(&mut self) -> std::result::Result<Option<(f64, IMFSample)>, ()> {
        // Safety: MFT_OUTPUT_DATA_BUFFER holds COM pointers we take back after the call.
        unsafe {
            for _ in 0..2 {
                let ours = if self.provides {
                    None
                } else {
                    let buf = MFCreateMemoryBuffer(self.out_size.max(1)).map_err(|_| ())?;
                    let s = MFCreateSample().map_err(|_| ())?;
                    s.AddBuffer(&buf).map_err(|_| ())?;
                    Some(s)
                };
                let mut db = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: std::mem::ManuallyDrop::new(ours), dwStatus: 0, pEvents: std::mem::ManuallyDrop::new(None) };
                let mut status = 0u32;
                let r = self.mft.ProcessOutput(0, std::slice::from_mut(&mut db), &mut status);
                let sample = std::mem::ManuallyDrop::take(&mut db.pSample);
                drop(std::mem::ManuallyDrop::take(&mut db.pEvents));
                match r {
                    Ok(()) => {
                        let Some(s) = sample else { return Ok(None) };
                        let pts = s.GetSampleTime().unwrap_or(0) as f64 / 1e7;
                        return Ok(Some((pts, if self.is_video() { self.bgra(&s).ok_or(())? } else { s })));
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        // New frame size / format: take the output type again, then retry.
                        let sub = if self.is_video() { MFVideoFormat_NV12 } else { MFAudioFormat_Float };
                        self.set_output(sub).ok_or(())?;
                    }
                    Err(_) => return Err(()),
                }
            }
            Ok(None)
        }
    }

    /// The decoder's NV12 frame as a BGRA sample of the displayed size (BT.601 below 720p,
    /// BT.709 above, limited range), keeping its time and duration.
    fn bgra(&self, s: &IMFSample) -> Option<IMFSample> {
        let (w, h) = self.display;
        let (fw, fh) = self.frame;
        let stride = self.stride.max(fw) as usize;
        // Safety: the decoder's buffer holds an NV12 frame of `stride` x `fh` (+ chroma).
        unsafe {
            let src = hr(s.ConvertToContiguousBuffer())?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            src.Lock(&mut p, None, Some(&mut len)).ok()?;
            let nv12 = std::slice::from_raw_parts(p, len as usize);
            let out = nv12_to_bgra(nv12, stride, fh as usize, w as usize, h as usize);
            src.Unlock().ok()?;
            let out = out?;
            let buf = hr(MFCreateMemoryBuffer(out.len() as u32))?;
            let mut q = std::ptr::null_mut();
            buf.Lock(&mut q, None, None).ok()?;
            std::ptr::copy_nonoverlapping(out.as_ptr(), q, out.len());
            buf.Unlock().ok()?;
            buf.SetCurrentLength(out.len() as u32).ok()?;
            let o = hr(MFCreateSample())?;
            o.AddBuffer(&buf).ok()?;
            o.SetSampleTime(s.GetSampleTime().unwrap_or(0)).ok()?;
            o.SetSampleDuration(s.GetSampleDuration().unwrap_or(0)).ok()?;
            Some(o)
        }
    }

    /// Seek: restart decoding at the keyframe for `t` (the player skips frames before `t`).
    pub fn seek(&mut self, t: f64) {
        // Safety: as in `new`.
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        self.next = self.feed.keyframe_for(t);
        self.target = Some(t);
        self.drained = false;
    }
}

/// NV12 (Y plane `stride` x `fh`, then interleaved UV at half resolution) to BGRA `w` x `h`.
fn nv12_to_bgra(nv12: &[u8], stride: usize, fh: usize, w: usize, h: usize) -> Option<Vec<u8>> {
    let uv = stride * fh;
    if nv12.len() < uv + stride * fh.div_ceil(2) || w > stride || h > fh {
        return None;
    }
    // Y'CbCr limited range to RGB: BT.709 for HD, BT.601 otherwise (fixed point, 1 << 10).
    let (rv, gu, gv, bu) = if h >= 720 { (1836, 218, 546, 2163) } else { (1634, 401, 832, 2066) };
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let yrow = &nv12[y * stride..];
        let crow = &nv12[uv + (y / 2) * stride..];
        let orow = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let yy = (yrow[x] as i32 - 16) * 1192;
            let u = crow[x & !1] as i32 - 128;
            let v = crow[(x & !1) + 1] as i32 - 128;
            let c = |n: i32| (n >> 10).clamp(0, 255) as u8;
            orow[x * 4] = c(yy + bu * u);
            orow[x * 4 + 1] = c(yy - gu * u - gv * v);
            orow[x * 4 + 2] = c(yy + rv * v);
            orow[x * 4 + 3] = 255;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn nv12_grey_and_colour() {
        // 2x2 frame: Y = 126 (mid grey, limited range), UV neutral.
        let mut f = vec![126u8; 4];
        f.extend_from_slice(&[128, 128]);
        let px = super::nv12_to_bgra(&f, 2, 2, 2, 2).unwrap();
        assert!(px.chunks(4).all(|p| p[0] == p[1] && p[1] == p[2] && (126..=129).contains(&p[0]) && p[3] == 255), "{px:?}");
        // Pure red in BT.601 limited range: Y 81, Cb 90, Cr 240.
        let mut r = vec![81u8; 4];
        r.extend_from_slice(&[90, 240]);
        let px = super::nv12_to_bgra(&r, 2, 2, 2, 2).unwrap();
        assert!(px[2] > 240 && px[1] < 20 && px[0] < 20, "{:?}", &px[..4]);
    }
}
