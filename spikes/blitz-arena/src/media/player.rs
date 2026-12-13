//! One decode thread per media element, outside every arena (invariant 4): a Media Foundation
//! source reader (D3D11 hardware decode + GPU colour conversion when available, software
//! otherwise) produces BGRA frames and float PCM; WASAPI shared mode plays the audio and its
//! clock drives video presentation (A/V sync on the audio clock; wall clock without audio).
//!
//! The thread owns every COM object. The page side talks to it through `Cmd`s and reads
//! `Shared` (state the JS API reports, plus the latest frame for the renderer).

use super::mse::{Feed, Stream};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vello::peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VT_I8;

/// HTMLMediaElement.readyState values.
pub const HAVE_METADATA: u8 = 1;
pub const HAVE_ENOUGH_DATA: u8 = 4;
/// The thread stops by itself when nobody asked for its state for this long (page gone).
const ORPHAN: Duration = Duration::from_secs(6);
/// Audio queued ahead in the device buffer.
const AUDIO_AHEAD: f64 = 0.2;

pub enum Src {
    Url(String),
    /// Media Source: SourceBuffers arrive later as `Cmd::Feed`.
    Mse,
}

pub enum Cmd {
    Play,
    Pause,
    Seek(f64),
    Volume(f32),
    Rate(f64),
    /// A SourceBuffer: (is video, bytes).
    Feed(bool, Arc<Feed>),
}

#[derive(Default)]
pub struct Shared {
    pub ready: u8,
    pub duration: f64,
    pub pos: f64,
    pub playing: bool,
    pub ended: bool,
    /// MediaError code (4 = MEDIA_ERR_SRC_NOT_SUPPORTED), 0 if none.
    pub error: u32,
    pub w: u32,
    pub h: u32,
    /// Size the element is painted at (device px), set by the renderer; frames are scaled to it.
    pub want: (u32, u32),
    pub seeking: bool,
    /// Media time the next decoded frame is due (NaN if unknown): the page polls then.
    pub next_due: f64,
    pub frame: Option<ImageData>,
    pub serial: u64,
    pub last_poll: Option<Instant>,
    pub hw: bool,
    pub frames: u64,
    pub dropped: u64,
    /// Total time spent reading + converting presented frames.
    pub frame_us: u64,
}

pub struct Player {
    tx: Sender<Cmd>,
    pub shared: Arc<Mutex<Shared>>,
}

impl Player {
    /// Must be called with no arena active (thread, channel and state on the system heap).
    pub fn spawn(src: Src) -> Player {
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Shared { last_poll: Some(Instant::now()), duration: f64::NAN, ..Default::default() }));
        let sh = shared.clone();
        std::thread::Builder::new()
            .name("sarko-media".into())
            .spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_err() {
                    sh.lock().unwrap().error = 4;
                    return;
                }
                let mut d = Decoder::new(sh, rx);
                if let Src::Url(u) = src {
                    d.open_url(&u);
                }
                d.run();
                drop(d);
                let _ = unsafe { MFShutdown() };
            })
            .expect("spawn media thread");
        Player { tx, shared }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

struct Track {
    reader: IMFSourceReader,
    stream: u32,
    eos: bool,
    /// Bytes of a non-MSE source are not ours to close; MSE feeds are.
    feed: Option<Arc<Feed>>,
}

struct Audio {
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    freq: u64,
    rate: u32,
    ch: usize,
    frames: u32,
    started: bool,
    pending: VecDeque<f32>,
}

struct Decoder {
    sh: Arc<Mutex<Shared>>,
    rx: Receiver<Cmd>,
    video: Option<Track>,
    audio: Option<Track>,
    out: Option<Audio>,
    dxgi: Option<IMFDXGIDeviceManager>,
    w: u32,
    /// Decoded size; `w`/`h` is the output size, scaled towards `Shared::want`.
    native: (u32, u32),
    /// CPU-readable copy target for hardware frames: (texture, width, height).
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    h: u32,
    playing: bool,
    volume: f32,
    rate: f64,
    /// Media time at the last rebase, and the wall / audio device clocks at that moment.
    base: f64,
    wall: Instant,
    mark: u64,
    /// The audio device position drives the clock (audio present, not drained, rate 1).
    audio_clock: bool,
    /// Audio and video before this time are discarded (after a seek).
    skip_until: f64,
    next: Option<(f64, IMFSample)>,
}

impl Decoder {
    fn new(sh: Arc<Mutex<Shared>>, rx: Receiver<Cmd>) -> Decoder {
        Decoder { sh, rx, video: None, audio: None, out: None, dxgi: None, native: (0, 0), staging: None, w: 0, h: 0, playing: false, volume: 1.0, rate: 1.0, base: 0.0, wall: Instant::now(), mark: 0, audio_clock: false, skip_until: 0.0, next: None }
    }

    /// Reader attributes: D3D11 hardware decode + GPU conversion if a device can be made.
    fn attrs(&mut self) -> Option<IMFAttributes> {
        unsafe {
            let mut a = None;
            MFCreateAttributes(&mut a, 4).ok()?;
            let a = a?;
            if self.dxgi.is_none() {
                self.dxgi = d3d_manager();
            }
            if let Some(m) = &self.dxgi {
                let _ = a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, m);
                let _ = a.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
                let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            } else {
                let _ = a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            }
            Some(a)
        }
    }

    fn open_url(&mut self, url: &str) {
        let attrs = self.attrs();
        let reader = unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(url), attrs.as_ref()) };
        let Ok(reader) = reader else { return self.fail() };
        let dur = unsafe { reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) }
            .map_or(f64::NAN, |v| unsafe { v.Anonymous.Anonymous.Anonymous.uhVal } as f64 / 1e7);
        self.sh.lock().unwrap().duration = dur;
        let v = self.track(&reader, true, None);
        let a = self.track(&reader, false, None);
        if !v && !a {
            return self.fail();
        }
        self.after_open();
    }

    /// Open an MSE SourceBuffer's bytes. Blocks until the init segment has arrived.
    fn open_feed(&mut self, video: bool, feed: Arc<Feed>) {
        let stream = Stream::create(feed.clone());
        let attrs = self.attrs();
        let reader = unsafe {
            let Ok(resolver) = MFCreateSourceResolver() else { return self.fail() };
            let mut kind = MF_OBJECT_TYPE::default();
            let mut obj = None;
            let r = resolver.CreateObjectFromByteStream(&stream, &HSTRING::from("sarko-mse.mp4"), MF_RESOLUTION_MEDIASOURCE.0 as u32, None, &mut kind, &mut obj);
            match (r, obj.and_then(|o| o.cast::<IMFMediaSource>().ok())) {
                (Ok(()), Some(src)) => MFCreateSourceReaderFromMediaSource(&src, attrs.as_ref()),
                _ => return self.fail(),
            }
        };
        let Ok(reader) = reader else { return self.fail() };
        if self.track(&reader, video, Some(feed)) {
            self.after_open();
        }
    }

    /// Select and configure the first video (BGRA) or audio (float PCM) stream of `reader`.
    fn track(&mut self, reader: &IMFSourceReader, video: bool, feed: Option<Arc<Feed>>) -> bool {
        let first = if video { MF_SOURCE_READER_FIRST_VIDEO_STREAM } else { MF_SOURCE_READER_FIRST_AUDIO_STREAM }.0 as u32;
        unsafe {
            if feed.is_some() || self.video.is_none() && self.audio.is_none() {
                let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            }
            if reader.SetStreamSelection(first, true).is_err() {
                return false;
            }
            let Ok(mt) = MFCreateMediaType() else { return false };
            let _ = mt.SetGUID(&MF_MT_MAJOR_TYPE, if video { &MFMediaType_Video } else { &MFMediaType_Audio });
            let _ = mt.SetGUID(&MF_MT_SUBTYPE, if video { &MFVideoFormat_ARGB32 } else { &MFAudioFormat_Float });
            let mut ok = reader.SetCurrentMediaType(first, None, &mt).is_ok();
            if !ok && video {
                // The software video processor only outputs RGB32 (alpha byte undefined).
                let _ = mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32);
                ok = reader.SetCurrentMediaType(first, None, &mt).is_ok();
            }
            if !ok {
                let _ = reader.SetStreamSelection(first, false);
                return false;
            }
            let Ok(cur) = reader.GetCurrentMediaType(first) else { return false };
            let t = Track { reader: reader.clone(), stream: first, eos: false, feed };
            if video {
                let size = cur.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                (self.w, self.h) = ((size >> 32) as u32, size as u32);
                self.native = (self.w, self.h);
                let mut s = self.sh.lock().unwrap();
                (s.w, s.h, s.hw) = (self.w, self.h, self.dxgi.is_some());
                self.video = Some(t);
            } else {
                self.out = wasapi(&cur);
                self.audio = Some(t);
            }
        }
        true
    }

    fn after_open(&mut self) {
        {
            let mut s = self.sh.lock().unwrap();
            s.ready = s.ready.max(HAVE_METADATA);
        }
        if self.video.is_some() && self.sh.lock().unwrap().frame.is_none() {
            self.preroll(self.base);
        }
        let mut s = self.sh.lock().unwrap();
        if self.video.is_none() || s.frame.is_some() {
            s.ready = HAVE_ENOUGH_DATA;
        }
    }

    fn fail(&mut self) {
        self.sh.lock().unwrap().error = 4;
    }

    fn run(&mut self) {
        loop {
            // Paused: block until a command (no idle wakeups; the page drops the sender when the
            // element dies). Playing: wake when the next frame is due (audio is queued 200 ms
            // ahead), at most 10 ms.
            if self.playing {
                let due = self.next.as_ref().map_or(0.004, |(pts, _)| pts - self.clock());
                match self.rx.recv_timeout(Duration::from_secs_f64(due.clamp(0.001, 0.010))) {
                    Ok(c) => self.command(c),
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            } else {
                match self.rx.recv() {
                    Ok(c) => self.command(c),
                    Err(_) => break,
                }
            }
            while let Ok(c) = self.rx.try_recv() {
                self.command(c);
            }
            // A playing element is polled by its page; silence means the page is gone.
            if self.playing && self.sh.lock().unwrap().last_poll.is_some_and(|t| t.elapsed() > ORPHAN) {
                break;
            }
            if self.playing {
                self.fit_output();
                self.step();
            }
        }
        for t in [&self.video, &self.audio].into_iter().flatten() {
            if let Some(f) = &t.feed {
                f.close();
            }
        }
        self.stop_audio();
    }

    fn command(&mut self, c: Cmd) {
        match c {
            Cmd::Play if !self.playing => {
                if self.sh.lock().unwrap().ended {
                    self.seek(0.0);
                }
                self.rebase(); // paused: resets the wall clock origin without moving `base`
                self.playing = true;
                self.start_audio();
            }
            Cmd::Pause if self.playing => {
                self.rebase();
                self.playing = false;
                self.stop_audio();
            }
            Cmd::Seek(t) => self.seek(t),
            Cmd::Volume(v) => self.volume = v,
            Cmd::Rate(r) => {
                // ponytail: no time-stretch; audio is muted (wall clock) at rates other than 1.
                self.rebase();
                self.rate = r.clamp(0.0625, 16.0);
                if self.rate != 1.0 {
                    self.stop_audio();
                    self.audio_clock = false;
                } else if self.playing {
                    self.start_audio();
                }
            }
            Cmd::Feed(video, f) => self.open_feed(video, f),
            _ => {}
        }
        let mut s = self.sh.lock().unwrap();
        s.playing = self.playing;
        if self.playing {
            s.ended = false;
        }
    }

    fn device_pos(&self) -> u64 {
        let mut p = 0u64;
        if let Some(o) = &self.out {
            let _ = unsafe { o.clock.GetPosition(&mut p, None) };
        }
        p
    }

    /// Current media time: audio device position while audio drives the clock, else wall time.
    fn clock(&self) -> f64 {
        if !self.playing {
            return self.base;
        }
        match &self.out {
            Some(o) if self.audio_clock => self.base + self.device_pos().saturating_sub(self.mark) as f64 / o.freq as f64,
            _ => self.base + self.wall.elapsed().as_secs_f64() * self.rate,
        }
    }

    /// Restart both clocks from the current media time.
    fn rebase(&mut self) {
        self.base = self.clock();
        self.wall = Instant::now();
        self.mark = self.device_pos();
    }

    fn start_audio(&mut self) {
        self.rebase();
        let usable = self.rate == 1.0 && self.audio.as_ref().is_some_and(|a| !a.eos);
        if self.out.is_none() || !usable {
            self.audio_clock = false;
            return;
        }
        self.fill_audio();
        let o = self.out.as_mut().unwrap();
        o.started = unsafe { o.client.Start() }.is_ok();
        self.audio_clock = o.started;
    }

    fn stop_audio(&mut self) {
        if let Some(o) = &mut self.out {
            let _ = unsafe { o.client.Stop() };
            o.started = false;
        }
    }

    /// Scale the video processor's output to the painted size (never above the decoded size,
    /// aspect kept; enough pixels for object-fit: cover). 4K screen recordings in small boxes
    /// otherwise cost a 33 MB readback per frame and can overflow the GPU renderer's image
    /// atlas, which then skips the frame (the box flashes its background).
    fn fit_output(&mut self) {
        let (want, (nw, nh)) = (self.sh.lock().unwrap().want, self.native);
        if want.0 == 0 || want.1 == 0 || nw == 0 || nh == 0 || self.dxgi.is_none() {
            return;
        }
        let s = (want.0 as f64 / nw as f64).max(want.1 as f64 / nh as f64).min(1.0);
        let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
        let (tw, th) = (even(nw as f64 * s), even(nh as f64 * s));
        let off = |a: u32, b: u32| (a as f64 - b as f64).abs() / b as f64 > 0.15;
        if !(off(tw, self.w) || off(th, self.h)) {
            return;
        }
        let Some(v) = self.video.as_ref() else { return };
        let ok = unsafe {
            MFCreateMediaType().is_ok_and(|mt| {
                let _ = mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
                let _ = mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_ARGB32);
                let _ = mt.SetUINT64(&MF_MT_FRAME_SIZE, (tw as u64) << 32 | th as u64);
                v.reader.SetCurrentMediaType(v.stream, None, &mt).is_ok()
            })
        };
        if ok {
            (self.w, self.h) = (tw, th);
            self.next = None; // decoded at the old size
        } else {
            self.native = (0, 0); // processor cannot scale: stop trying
        }
    }

    fn step(&mut self) {
        if self.audio_clock {
            self.fill_audio();
        }
        let audio_done = self.audio.as_ref().is_none_or(|a| a.eos)
            && self.out.as_ref().is_none_or(|o| !o.started || o.pending.is_empty() && unsafe { o.client.GetCurrentPadding() }.unwrap_or(0) == 0);
        if audio_done && self.audio_clock {
            // Audio drained (shorter than the video): the wall clock takes over.
            self.rebase();
            self.audio_clock = false;
            self.stop_audio();
        }
        let clock = self.clock();
        self.present(clock);
        let video_done = self.video.as_ref().is_none_or(|v| v.eos) && self.next.is_none();
        let mut s = self.sh.lock().unwrap();
        let dur = s.duration;
        s.pos = if dur.is_finite() { clock.min(dur) } else { clock };
        let past_end = !dur.is_finite() || self.video.is_none() || clock >= dur - 0.05;
        if audio_done && video_done && past_end && (self.video.is_some() || self.audio.is_some()) {
            drop(s);
            self.rebase();
            self.playing = false;
            self.stop_audio();
            let mut s = self.sh.lock().unwrap();
            (s.playing, s.ended) = (false, true);
            if dur.is_finite() {
                s.pos = dur;
            }
        }
    }

    /// Keep about AUDIO_AHEAD seconds queued in the device buffer.
    fn fill_audio(&mut self) {
        let (Some(o), Some(t)) = (&mut self.out, &mut self.audio) else { return };
        let padding = unsafe { o.client.GetCurrentPadding() }.unwrap_or(o.frames);
        let want = ((AUDIO_AHEAD * o.rate as f64) as u32).min(o.frames).saturating_sub(padding) as usize;
        while o.pending.len() < want * o.ch && !t.eos {
            match read(t) {
                Some((pts, s)) => {
                    let mut pcm = pcm(&s);
                    if pts < self.skip_until {
                        let drop = ((self.skip_until - pts) * o.rate as f64) as usize * o.ch;
                        pcm.drain(..drop.min(pcm.len()));
                    }
                    o.pending.extend(pcm);
                }
                None => break,
            }
        }
        let n = want.min(o.pending.len() / o.ch);
        if n == 0 {
            return;
        }
        unsafe {
            let Ok(p) = o.render.GetBuffer(n as u32) else { return };
            // SAFETY: GetBuffer returned room for n frames of `ch` f32 samples.
            let out = std::slice::from_raw_parts_mut(p as *mut f32, n * o.ch);
            for (d, s) in out.iter_mut().zip(o.pending.drain(..n * o.ch)) {
                *d = s * self.volume;
            }
            let _ = o.render.ReleaseBuffer(n as u32, 0);
        }
    }

    /// Show the latest frame due at `clock`; frames that were due earlier are dropped.
    fn present(&mut self, clock: f64) {
        let mut show = None;
        let mut dropped = 0;
        loop {
            if self.next.is_none() {
                self.next = self.video.as_mut().and_then(read);
            }
            match &self.next {
                Some((pts, _)) if *pts <= clock + 0.004 => {
                    if show.is_some() {
                        dropped += 1;
                    }
                    show = self.next.take();
                }
                _ => break,
            }
        }
        if let Some((_, s)) = show {
            self.publish(&s);
        }
        let mut sh = self.sh.lock().unwrap();
        sh.dropped += dropped;
        sh.next_due = self.next.as_ref().map_or(f64::NAN, |(pts, _)| *pts);
    }

    /// Seek every reader, discard queued media, show the first frame at or after `t`.
    fn seek(&mut self, t: f64) {
        self.sh.lock().unwrap().seeking = true;
        let pv = time(t);
        let mut seen: Vec<*mut core::ffi::c_void> = Vec::new();
        for tr in [&mut self.video, &mut self.audio].into_iter().flatten() {
            if !seen.contains(&tr.reader.as_raw()) {
                seen.push(tr.reader.as_raw());
                let _ = unsafe { tr.reader.SetCurrentPosition(&GUID::zeroed(), &pv) };
            }
            tr.eos = false;
        }
        self.next = None;
        if let Some(o) = &mut self.out {
            o.pending.clear();
            unsafe {
                let _ = o.client.Stop();
                let _ = o.client.Reset();
            }
            o.started = false;
        }
        (self.base, self.wall, self.mark) = (t, Instant::now(), 0);
        self.preroll(t);
        if self.playing {
            self.start_audio();
        }
        let mut s = self.sh.lock().unwrap();
        (s.pos, s.seeking, s.ended) = (t, false, false);
    }

    /// Decode up to the frame covering `t` and show it (poster frame / seek target).
    fn preroll(&mut self, t: f64) {
        self.skip_until = t;
        while let Some((pts, s)) = self.video.as_mut().and_then(read) {
            let dur = unsafe { s.GetSampleDuration() }.unwrap_or(0) as f64 / 1e7;
            if pts + dur.max(0.001) > t {
                self.publish(&s);
                break;
            }
        }
    }

    /// Copy a decoded frame into a BGRA image for the renderer.
    fn publish(&mut self, s: &IMFSample) {
        let t0 = Instant::now();
        let (w, h) = (self.w as usize, self.h as usize);
        let px = unsafe { self.gpu_pixels(s, w, h) }.or_else(|| unsafe { pixels(s, w, h) });
        let Some(px) = px else { return };
        let img = ImageData { data: Blob::from(px), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w as u32, height: h as u32 };
        let mut sh = self.sh.lock().unwrap();
        sh.frame = Some(img);
        sh.serial += 1;
        sh.frames += 1;
        sh.frame_us += t0.elapsed().as_micros() as u64;
    }
}

impl Decoder {
    /// Hardware path: copy the decoder's D3D11 texture into a staging texture we keep, then map
    /// it. (Lock2D on a DXGI buffer allocates a staging surface per frame: ~15 ms at 1080p.)
    unsafe fn gpu_pixels(&mut self, s: &IMFSample, w: usize, h: usize) -> Option<Vec<u8>> {
        unsafe {
            let dx = s.GetBufferByIndex(0).ok()?.cast::<IMFDXGIBuffer>().ok()?;
            let mut raw = std::ptr::null_mut();
            dx.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
            let tex = ID3D11Texture2D::from_raw(raw);
            let sub = dx.GetSubresourceIndex().ok()?;
            let dev = tex.GetDevice().ok()?;
            let ctx = dev.GetImmediateContext().ok()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            if desc.Format != windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM || (desc.Width as usize, desc.Height as usize) != (w, h) {
                return None;
            }
            if self.staging.as_ref().is_none_or(|(_, sw, sh)| (*sw, *sh) != (desc.Width, desc.Height)) {
                let sd = D3D11_TEXTURE2D_DESC {
                    MipLevels: 1,
                    ArraySize: 1,
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    ..desc
                };
                let mut st = None;
                dev.CreateTexture2D(&sd, None, Some(&mut st)).ok()?;
                self.staging = Some((st?, desc.Width, desc.Height));
            }
            let st = &self.staging.as_ref()?.0;
            ctx.CopySubresourceRegion(st, 0, 0, 0, 0, &tex, sub, None);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut m)).ok()?;
            let mut out = vec![0u8; w * h * 4];
            let rows = h.min(desc.Height as usize);
            for (y, row) in out.chunks_exact_mut(w * 4).take(rows).enumerate() {
                // SAFETY: the mapped staging texture has Height rows of RowPitch >= Width * 4 bytes.
                bgra_to_rgba(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w * 4), row);
            }
            ctx.Unmap(st, 0);
            Some(out)
        }
    }
}

/// Next sample of a track as (presentation time in seconds, sample); None at end or error.
fn read(t: &mut Track) -> Option<(f64, IMFSample)> {
    loop {
        if t.eos {
            return None;
        }
        let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
        let r = unsafe { t.reader.ReadSample(t.stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)) };
        if r.is_err() || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || flags & 1 != 0 {
            t.eos = true;
            return None;
        }
        if let Some(s) = sample {
            return Some((ts as f64 / 1e7, s));
        }
        // Stream tick or media type change without a sample: read again.
    }
}

/// BGRA rows of a video sample, top-down, `w * 4` bytes per row.
unsafe fn pixels(s: &IMFSample, w: usize, h: usize) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }
    let buf = unsafe { s.GetBufferByIndex(0) }.ok()?;
    let mut out = vec![0u8; w * h * 4];
    if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
        let len = unsafe { b2.GetContiguousLength() }.ok()? as usize;
        let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
        unsafe { b2.Lock2D(&mut p, &mut pitch) }.ok()?;
        // A sample decoded before an output resize can be smaller than (w, h): skip it.
        if (pitch.unsigned_abs() as usize) < w * 4 || len < (h - 1) * pitch.unsigned_abs() as usize + w * 4 {
            let _ = unsafe { b2.Unlock2D() };
            return None;
        }
        for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
            // SAFETY: Lock2D maps h rows of |pitch| >= w * 4 bytes starting at scanline 0.
            let src = unsafe { std::slice::from_raw_parts(p.offset(y as isize * pitch as isize), w * 4) };
            bgra_to_rgba(src, row);
        }
        let _ = unsafe { b2.Unlock2D() };
    } else {
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        unsafe { buf.Lock(&mut p, None, Some(&mut len)) }.ok()?;
        let n = out.len().min(len as usize);
        // SAFETY: Lock maps `len` bytes.
        bgra_to_rgba(unsafe { std::slice::from_raw_parts(p, n) }, &mut out[..n]);
        let _ = unsafe { buf.Unlock() };
    }
    Some(out)
}

/// Float samples of an audio sample.
fn pcm(s: &IMFSample) -> Vec<f32> {
    unsafe {
        let Ok(buf) = s.ConvertToContiguousBuffer() else { return Vec::new() };
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        if buf.Lock(&mut p, None, Some(&mut len)).is_err() {
            return Vec::new();
        }
        // SAFETY: the buffer holds `len` bytes of f32 PCM (MFAudioFormat_Float was negotiated).
        let v = std::slice::from_raw_parts(p as *const f32, len as usize / 4).to_vec();
        let _ = buf.Unlock();
        v
    }
}

fn time(t: f64) -> PROPVARIANT {
    let mut pv = PROPVARIANT::default();
    // SAFETY: a VT_I8 PROPVARIANT owns no memory; writing the tag and value is all it needs.
    unsafe {
        let v = &mut pv.Anonymous.Anonymous;
        v.vt = VT_I8;
        v.Anonymous.hVal = (t.max(0.0) * 1e7) as i64;
    }
    pv
}

/// DXGI device manager over a new hardware D3D11 device with video support.
fn d3d_manager() -> Option<IMFDXGIDeviceManager> {
    if std::env::var("SARKO_MEDIA_HW").is_ok_and(|v| v == "0") {
        return None;
    }
    unsafe {
        let mut dev = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None).ok()?;
        let dev = dev?;
        if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let (mut token, mut mgr) = (0u32, None);
        MFCreateDXGIDeviceManager(&mut token, &mut mgr).ok()?;
        let mgr = mgr?;
        mgr.ResetDevice(&dev, token).ok()?;
        Some(mgr)
    }
}

/// Shared-mode WASAPI client on the default device in the decoder's float format (the audio
/// engine converts rate and channel layout).
fn wasapi(mt: &IMFMediaType) -> Option<Audio> {
    unsafe {
        let mut wf = std::ptr::null_mut();
        MFCreateWaveFormatExFromMFMediaType(mt, &mut wf, None, 0).ok()?;
        let (rate, ch) = ((*wf).nSamplesPerSec, (*wf).nChannels as usize);
        let res = (|| {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, wf, None).ok()?;
            let frames = client.GetBufferSize().ok()?;
            let render: IAudioRenderClient = client.GetService().ok()?;
            let clock: IAudioClock = client.GetService().ok()?;
            let freq = clock.GetFrequency().ok()?;
            Some(Audio { client, render, clock, freq, rate, ch, frames, started: false, pending: VecDeque::new() })
        })();
        CoTaskMemFree(Some(wf as *const _));
        res
    }
}

/// BGRA (MF ARGB32/RGB32) to opaque RGBA. The alpha byte is forced: RGB32 leaves it undefined,
/// and some hardware ARGB32 surfaces carry 0 there (frames then blended as near-transparent).
fn bgra_to_rgba(src: &[u8], dst: &mut [u8]) {
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        d.copy_from_slice(&[s[2], s[1], s[0], 255]);
    }
}
