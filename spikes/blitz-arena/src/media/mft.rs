//! An MSE track: coded samples from a SourceBuffer's `Feed` (fmp4.rs) decoded by Media
//! Foundation's H.264 / AAC decoder transforms, handed to the player as the same IMFSamples a
//! source reader produces (BGRA video frames, float PCM audio). Runs on the player thread
//! (COM initialised there), outside arenas.
//!
//! No file parser sits in between, so playback starts as soon as samples are appended and
//! never waits for read-ahead the page will not append (see fmp4.rs).
//!
//! H.264 decodes on the GPU when the player has a D3D11 device (the decoder outputs NV12
//! textures, vp.rs converts the frame that is shown); otherwise in software, converted on the
//! CPU. Either way only presented frames are converted to BGRA; late frames are dropped first.

use super::fmp4::{self, Codec};
use super::mse::Feed;
use std::sync::Arc;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::core::Result;

/// Attributes `output` puts on every decoded video sample, the geometry of that frame: the
/// displayed size (w << 32 | h) and the NV12 layout (stride << 32 | rows of the Y plane). The
/// decoder's current type is not enough: it holds frames back (40 seen), and the player looks
/// one frame ahead, so a sample is often converted after the next quality level is already in.
const SHOWN: windows::core::GUID = windows::core::GUID::from_u128(0x7a1c0f52_6d2b_4b7e_9a53_2f1d8c4e5b01);
const LAYOUT: windows::core::GUID = windows::core::GUID::from_u128(0x7a1c0f52_6d2b_4b7e_9a53_2f1d8c4e5b02);

fn pack(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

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
    /// Decode position: the next frame to feed has dts >= `from` and follows one ending at
    /// `expect` (a gap means the media is not appended yet).
    from: f64,
    expect: f64,
    /// Init segment of the last frame fed (a new one brings new parameter sets).
    cur_init: usize,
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
    /// The decoder outputs D3D11 textures (hardware decode).
    pub hw: bool,
    vp: Option<super::vp::Vp>,
}

fn hr<T>(r: Result<T>) -> Option<T> {
    r.ok()
}

impl MseTrack {
    /// `dxgi`: the player's D3D11 device manager, for hardware H.264 decoding.
    pub fn new(feed: Arc<Feed>, dxgi: Option<&IMFDXGIDeviceManager>) -> Option<MseTrack> {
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
                    (Some(CLSID_MSH264DecoderMFT), t)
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
                    (Some(CLSID_MSAACDecMFT), t)
                }
                // VP9 / AV1: the decoders of the Store video extensions, found by enumeration.
                Codec::Vp9 { width, height } | Codec::Av1 { width, height, .. } => {
                    let t = hr(MFCreateMediaType())?;
                    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
                    t.SetGUID(&MF_MT_SUBTYPE, if matches!(codec, Codec::Vp9 { .. }) { &MFVideoFormat_VP90 } else { &MFVideoFormat_AV1 }).ok()?;
                    if *width > 0 && *height > 0 {
                        t.SetUINT64(&MF_MT_FRAME_SIZE, ((*width as u64) << 32) | *height as u64).ok()?;
                    }
                    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ok()?;
                    (None, t)
                }
                // Opus: Windows' Opus decoder, configured by the identification header.
                Codec::Opus { head, channels, .. } => {
                    let t = hr(MFCreateMediaType())?;
                    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ok()?;
                    t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Opus).ok()?;
                    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000).ok()?; // Opus decodes at 48 kHz
                    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, *channels).ok()?;
                    t.SetBlob(&MF_MT_USER_DATA, head).ok()?;
                    (None, t)
                }
            };
            let mft: IMFTransform = match clsid {
                Some(clsid) => hr(CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER))?,
                None => decoder(codec.video(), input.GetGUID(&MF_MT_SUBTYPE).ok()?)?,
            };
            let video = codec.video();
            // Hardware decode: hand the decoder our D3D11 device before any media type is set.
            let d3d_aware = mft.GetAttributes().ok().and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok()).unwrap_or(0) != 0;
            let mut hw = video && d3d_aware && dxgi.is_some_and(|m| mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, m.as_raw() as usize).is_ok());
            if mft.SetInputType(0, &input, 0).is_err() {
                if !hw {
                    return None;
                }
                // The GPU cannot decode this stream: software.
                let _ = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                mft.SetInputType(0, &input, 0).ok()?;
                hw = false;
            }
            let display = codec.size();
            let mut t = MseTrack { feed, mft, codec, from: f64::NEG_INFINITY, expect: f64::INFINITY, cur_init: 0, target: None, drained: false, provides: false, out_size: 0, frame: display, stride: display.0, display, out_type: hr(MFCreateMediaType())?, hw, vp: None };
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
                // VP9/AV1 inits may not carry the size: the decoder's picture (its aperture) is it.
                if self.display.0 == 0 || !matches!(self.codec, Codec::Avc { .. }) {
                    self.display = aperture(&ty).unwrap_or(self.frame);
                }
            }
            let info = hr(self.mft.GetOutputStreamInfo(0))?;
            self.provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            self.out_size = info.cbSize;
            self.out_type = ty;
            Some(())
        }
    }

    pub fn is_video(&self) -> bool {
        self.codec.video()
    }
    /// The displayed video size.
    pub fn size(&self) -> (u32, u32) {
        self.display
    }
    /// The displayed size of the decoded frame `s`.
    pub fn size_of(&self, s: &IMFSample) -> (u32, u32) {
        // Safety: reading an attribute of a live sample.
        unsafe { s.GetUINT64(&SHOWN) }.map_or(self.display, |v| ((v >> 32) as u32, v as u32))
    }

    /// Decode until a sample comes out, more input is needed and not appended yet, or the end.
    pub fn next(&mut self) -> Next {
        if let Some(t) = self.target {
            if !self.feed.buffered(t) {
                return Next::Wait;
            }
            if let Some(k) = self.feed.keyframe_for(t) {
                (self.from, self.expect) = (k.dts, f64::INFINITY);
            }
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
            match self.feed.next_frame(self.from, self.expect) {
                Some(f) => {
                    (self.from, self.expect) = (f.dts + 1e-7, f.dts + f.dur);
                    if f.init != self.cur_init {
                        self.switch_init(f.init);
                    }
                    let data = match &self.codec {
                        Codec::Avc { sps, pps, nal_len, .. } => fmp4::avc_annexb(f.bytes(), f.key, sps, pps, *nal_len),
                        // AV1: the configuration OBUs (sequence header) lead each keyframe.
                        Codec::Av1 { config, .. } if f.key && config.len() > 4 => [&config[4..], f.bytes()].concat(),
                        Codec::Aac { .. } | Codec::Vp9 { .. } | Codec::Av1 { .. } | Codec::Opus { .. } => f.bytes().to_vec(),
                    };
                    if self.input(&data, f.pts, f.dur).is_none() {
                        return Next::End;
                    }
                }
                None if self.feed.ended() && !self.feed.has_after(self.from) => {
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
                        if self.is_video() {
                            let _ = s.SetUINT64(&SHOWN, pack(self.display.0, self.display.1));
                            let _ = s.SetUINT64(&LAYOUT, pack(self.stride, self.frame.1));
                        }
                        return Ok(Some((pts, s)));
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        // New frame size / format: take the output type again, then retry.
                        let sub = if self.is_video() { MFVideoFormat_NV12 } else { MFAudioFormat_Float };
                        self.set_output(sub).ok_or(())?;
                        // Every older frame is out: this is the new picture size.
                        if self.is_video() {
                            let t = &self.out_type;
                            self.display = aperture(t).unwrap_or(self.frame);
                        }
                    }
                    Err(_) => return Err(()),
                }
            }
            Ok(None)
        }
    }

    /// A new init segment (quality switch in the same SourceBuffer): its parameter sets go in
    /// front of keyframes from now on; the decoder reports the new frame size as a stream change
    /// (`output`), after the frames of the old one.
    fn switch_init(&mut self, i: usize) {
        self.cur_init = i;
        // ponytail: same codec family only (changeType to another codec keeps the decoder).
        if let Some(c) = self.feed.init_at(i).and_then(|n| n.codec) {
            if self.is_video() && std::mem::discriminant(&c) == std::mem::discriminant(&self.codec) {
                self.codec = c;
            }
        }
    }

    /// A decoded video frame as top-down BGRA rows of the displayed size (BT.601 below 720p,
    /// BT.709 above, limited range): on the GPU for hardware frames, else on the CPU.
    /// Hardware frames come out scaled down (aspect kept) to fit `want`, the element's device
    /// size, when that is smaller than the video. Returns the pixels and their size.
    pub fn bgra(&mut self, s: &IMFSample, want: (u32, u32)) -> Option<(Vec<u8>, (u32, u32))> {
        let (w, h) = self.size_of(s);
        // Safety: the decoder's sample holds either a D3D11 texture (hardware) or an NV12 frame
        // of `stride` x `fh` (+ chroma) in memory.
        unsafe {
            let buf = hr(s.GetBufferByIndex(0))?;
            if self.hw {
                if let Ok(dx) = buf.cast::<IMFDXGIBuffer>() {
                    let mut raw = std::ptr::null_mut();
                    dx.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
                    let tex = ID3D11Texture2D::from_raw(raw);
                    let sub = hr(dx.GetSubresourceIndex())?;
                    let out = fit_within((w, h), want);
                    let mut desc = Default::default();
                    tex.GetDesc(&mut desc);
                    let (fw, fh) = (desc.Width, desc.Height);
                    if self.vp.as_ref().is_none_or(|v| !v.fits((fw, fh), (w, h), out)) {
                        self.vp = super::vp::Vp::new(&hr(tex.GetDevice())?, (fw, fh), (w, h), out, false);
                    }
                    return self.vp.as_mut()?.convert(&tex, sub).map(|px| (px, out));
                }
            }
            let layout = s.GetUINT64(&LAYOUT).unwrap_or(pack(self.stride, self.frame.1));
            let (stride, fh) = ((layout >> 32) as u32, layout as u32);
            let stride = stride.max(w) as usize;
            let src = hr(s.ConvertToContiguousBuffer())?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            src.Lock(&mut p, None, Some(&mut len)).ok()?;
            let out = nv12_to_bgra(std::slice::from_raw_parts(p, len as usize), stride, fh as usize, w as usize, h as usize);
            src.Unlock().ok()?;
            out.map(|px| (px, (w, h)))
        }
    }

    /// The luma plane of a software-decoded frame: (bytes, stride, displayed size).
    pub fn luma(&self, s: &IMFSample, f: impl FnOnce(&[u8], usize, (u32, u32))) {
        let size = self.size_of(s);
        // SAFETY: the reading of `bgra`'s software path; the buffer stays locked over `f`.
        unsafe {
            let stride = (s.GetUINT64(&LAYOUT).unwrap_or(pack(self.stride, self.frame.1)) >> 32) as usize;
            let Ok(buf) = s.ConvertToContiguousBuffer() else { return };
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            if buf.Lock(&mut p, None, Some(&mut len)).is_ok() {
                f(std::slice::from_raw_parts(p, len as usize), stride.max(size.0 as usize), size);
                let _ = buf.Unlock();
            }
        }
    }

    /// Seek: restart decoding at the keyframe for `t` (the player skips frames before `t`).
    pub fn seek(&mut self, t: f64) {
        // Safety: as in `new`.
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        self.target = Some(t);
        self.drained = false;
    }
}

/// The picture inside a decoder output type (MF_MT_MINIMUM_DISPLAY_APERTURE), if set.
fn aperture(ty: &IMFMediaType) -> Option<(u32, u32)> {
    let mut a = MFVideoArea::default();
    // Safety: the attribute is a blob holding one MFVideoArea (a plain struct).
    unsafe {
        let p = std::slice::from_raw_parts_mut(&mut a as *mut MFVideoArea as *mut u8, std::mem::size_of::<MFVideoArea>());
        ty.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, p, None).ok()?;
    }
    (a.Area.cx > 0 && a.Area.cy > 0).then_some((a.Area.cx as u32, a.Area.cy as u32))
}

/// Synchronous decoder transforms for `subtype`, best first (MFTEnumEx sorts hardware and
/// preferred decoders first): their activation objects.
fn decoders(video: bool, subtype: windows::core::GUID) -> Vec<IMFActivate> {
    let category = if video { MFT_CATEGORY_VIDEO_DECODER } else { MFT_CATEGORY_AUDIO_DECODER };
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: if video { MFMediaType_Video } else { MFMediaType_Audio }, guidSubtype: subtype };
    let mut out = Vec::new();
    // Safety: MFTEnumEx returns a CoTaskMem array of `n` activation objects we take over.
    unsafe {
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        let r = MFTEnumEx(category, flags, Some(&input), None, &mut list, &mut n);
        if std::env::var_os("SARKO_MEDIA_LOG").is_some() {
            log::info!(target: "media", "MFTEnumEx {subtype:?}: {r:?}, {n} decoder(s)");
        }
        if r.is_ok() && !list.is_null() {
            out.extend(std::slice::from_raw_parts_mut(list, n as usize).iter_mut().filter_map(Option::take));
            windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        }
    }
    out
}

/// The best installed decoder transform for `subtype`.
fn decoder(video: bool, subtype: windows::core::GUID) -> Option<IMFTransform> {
    // Safety: activating a transform the enumeration returned.
    decoders(video, subtype).into_iter().find_map(|a| unsafe { a.ActivateObject::<IMFTransform>().ok() })
}

static FOUND: std::sync::OnceLock<[bool; 3]> = std::sync::OnceLock::new();

/// Take another process's answer as this one's ([`installed`]).
pub fn preset(found: [bool; 3]) {
    let _ = FOUND.set(found);
}

/// Which of VP9, AV1 and Opus have a decoder here (VP9 and AV1 come from Store extensions, so
/// canPlayType/isTypeSupported must ask). Probed once per process, outside arenas. A sandboxed
/// content process cannot probe (COM does not load there): the shell passes its answer in
/// ([`preset`], ipc/content.rs).
pub fn installed() -> [bool; 3] {
    *FOUND.get_or_init(|| {
        if crate::ipc::os::com_blocked() {
            return [false; 3];
        }
        crate::arena::outside(|| {
            // On a thread of its own: enumeration needs COM and Media Foundation started, which
            // the page thread asking does not have.
            std::thread::spawn(|| {
                // Safety: COM and MF are initialised and shut down on this thread.
                unsafe {
                    let com = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED).is_ok();
                    let mf = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
                    // AV1 only with a GPU decoder (SARKO_MEDIA_AV1=1: also in software, for tests):
                    // the AV1 extension falls back to software,
                    // which drops ~12% of 720p60 frames here (YouTube picks AV1 when offered).
                    // ponytail: the upgrade is MediaCapabilities.decodingInfo reporting
                    // smooth/powerEfficient per codec, so pages choose, plus faster software output.
                    let av1 = !decoders(true, MFVideoFormat_AV1).is_empty() && (gpu_decodes(windows::Win32::Graphics::Direct3D11::D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0) || std::env::var_os("SARKO_MEDIA_AV1").is_some());
                    let found = [!decoders(true, MFVideoFormat_VP90).is_empty(), av1, !decoders(false, MFAudioFormat_Opus).is_empty()];
                    if mf {
                        let _ = MFShutdown();
                    }
                    if com {
                        windows::Win32::System::Com::CoUninitialize();
                    }
                    found
                }
            })
            .join()
            .unwrap_or([false; 3])
        })
    })
}

/// Whether the GPU has a hardware decoder for the D3D11 decoder `profile`.
fn gpu_decodes(profile: windows::core::GUID) -> bool {
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    // Safety: a throwaway hardware device; profile enumeration only reads driver caps.
    unsafe {
        let mut dev = None;
        if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, windows::Win32::Foundation::HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None).is_err() {
            return false;
        }
        let Some(vdev) = dev.and_then(|d| d.cast::<ID3D11VideoDevice>().ok()) else { return false };
        (0..vdev.GetVideoDecoderProfileCount()).any(|i| vdev.GetVideoDecoderProfile(i).is_ok_and(|g| g == profile))
    }
}

/// `size` scaled down (aspect kept, even dimensions) to fit inside `want`; `size` itself when
/// `want` is unknown (0) or not smaller.
pub(super) fn fit_within(size: (u32, u32), want: (u32, u32)) -> (u32, u32) {
    let (w, h) = size;
    if want.0 == 0 || want.1 == 0 || (want.0 >= w && want.1 >= h) || w == 0 || h == 0 {
        return size;
    }
    let k = (want.0 as f64 / w as f64).min(want.1 as f64 / h as f64);
    (((w as f64 * k) as u32).max(2) & !1, ((h as f64 * k) as u32).max(2) & !1)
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
    /// A quality switch mid-stream: every decoded frame converts at its own size, also the old
    /// ones still in the decoder when the new init segment goes in, and when converted later (the
    /// player looks one frame ahead).
    #[test]
    fn resolution_switch_keeps_each_frames_size() {
        use super::*;
        // SAFETY: COM and Media Foundation on this test thread.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_LITE).unwrap();
        }
        let dir = crate::tests_dir().join("media");
        let (small, big) = (std::fs::read(dir.join("v.mp4")).unwrap(), std::fs::read(dir.join("v360.mp4")).unwrap());
        let device = super::super::player::d3d_manager();
        for dxgi in [None, device.as_ref().map(|d| &d.0)] {
            let feed = Arc::new(Feed::mp4(true));
            feed.append(&small, 0.0);
            feed.append(&big, 4.0);
            // Past the big clip's last frame (B-frames present it 2 frames late): no overlap.
            feed.append(&small, 5.08);
            feed.end();
            let mut track = MseTrack::new(feed, dxgi).unwrap();
            let mut samples = Vec::new();
            // Hold one back, as the player does, so a later decode cannot change its size.
            let mut held: Option<(f64, IMFSample)> = None;
            loop {
                let next = match track.next() {
                    Next::Sample(pts, s) => Some((pts, s)),
                    _ => None,
                };
                let done = next.is_none();
                if let Some((pts, s)) = std::mem::replace(&mut held, next) {
                    let got = track.bgra(&s, (0, 0)).map(|(px, size)| (size, px.len()));
                    samples.push((pts, got));
                }
                if done {
                    break;
                }
            }
            let wrong: Vec<_> = samples
                .iter()
                .filter(|(pts, got)| {
                    let (w, h) = if (3.99..5.07).contains(pts) { (640, 360) } else { (320, 240) };
                    *got != Some(((w, h), (w * h * 4) as usize))
                })
                .collect();
            assert!(samples.len() > 250 && wrong.is_empty(), "hw={}: {} frames, {} wrong: {:?}", dxgi.is_some(), samples.len(), wrong.len(), &wrong[..wrong.len().min(6)]);
        }
    }

    #[test]
    fn fit_within_keeps_aspect() {
        assert_eq!(super::fit_within((1920, 1080), (0, 0)), (1920, 1080));
        assert_eq!(super::fit_within((1920, 1080), (2560, 1440)), (1920, 1080));
        assert_eq!(super::fit_within((1920, 1080), (1188, 668)), (1186, 668));
        assert_eq!(super::fit_within((1920, 1080), (400, 1000)), (400, 224));
    }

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
