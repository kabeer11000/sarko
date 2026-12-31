//! One decode thread per media element, outside every arena (invariant 4): a Media Foundation
//! source reader (D3D11 hardware decode + GPU colour conversion when available, software
//! otherwise) produces BGRA frames and float PCM; WASAPI shared mode plays the audio and its
//! clock drives video presentation (A/V sync on the audio clock; wall clock without audio).
//!
//! A player nobody watches or hears (out of view, or paused) is suspended after a while: its
//! readers, decoders, surfaces and audio client go, the last frame and the clock stay, and it
//! reopens where it was when wanted again (as Chromium does). Without that, every <video> on a
//! page kept a full decoder stack for as long as the element lived.
//!
//! The thread owns every COM object. The page side talks to it through `Cmd`s and reads
//! `Shared` (state the JS API reports, plus the latest frame for the renderer).

use super::mse::Feed;
use crate::render::video::{Out, Picture};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use vello::peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, IStream, CLSCTX_ALL, COINIT_MULTITHREADED, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::System::Variant::VT_I8;

/// HTMLMediaElement.readyState values.
pub const HAVE_METADATA: u8 = 1;
pub const HAVE_ENOUGH_DATA: u8 = 4;
/// The thread stops by itself when nobody asked for its state for this long (page gone).
/// Longer than the script watchdog: a blocked page does not poll, and its video plays on.
const ORPHAN: Duration = Duration::from_secs(15);
/// Unwanted this long, a player is suspended: out of view, or paused in view (a resume costs a
/// reopen, so a paused video the user is looking at waits longer).
const SUSPEND_HIDDEN: Duration = Duration::from_secs(3);
const SUSPEND_PAUSED: Duration = Duration::from_secs(15);
/// Audio queued ahead in the device buffer.
const AUDIO_AHEAD: f64 = 0.2;

pub enum Src {
    Url(String),
    /// The whole file (data: and blob: URLs).
    Bytes(Vec<u8>),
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
    pub seeking: bool,
    /// Media time the next decoded frame is due (NaN if unknown): the page polls then.
    pub next_due: f64,
    pub frame: Option<ImageData>,
    pub serial: u64,
    pub last_poll: Option<Instant>,
    /// The tab is hidden (media::set_visibility): presented frames are not converted.
    pub hidden: bool,
    /// The element is out of view or its tab hidden (media::set_visibility): with nothing
    /// audible, video is not decoded at all (`Decoder::video_idle`).
    pub offscreen: bool,
    pub hw: bool,
    pub frames: u64,
    pub dropped: u64,
    /// Total time spent reading + converting presented frames.
    pub frame_us: u64,
    /// The element's content box in device pixels at the last paint (0 = not painted yet):
    /// hardware frames are scaled down to it on the GPU (no readback beyond the shown size).
    pub want: (u32, u32),
}

/// SARKO_MEDIA_LOG=1: trace the player's steps on stderr (open, tracks, seeks, preroll).
fn trace(msg: std::fmt::Arguments) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("SARKO_MEDIA_LOG").is_some()) {
        log::info!(target: "media", "{msg}");
    }
}

pub struct Player {
    tx: Sender<Cmd>,
    pub shared: Arc<Mutex<Shared>>,
    /// Frames for the render thread.
    pub out: Arc<Out>,
}

impl Player {
    /// Must be called with no arena active (thread, channel and state on the system heap).
    pub fn spawn(src: Src) -> Player {
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Shared { last_poll: Some(Instant::now()), duration: f64::NAN, ..Default::default() }));
        let sh = shared.clone();
        let out = Arc::new(Out::default());
        let o = out.clone();
        std::thread::Builder::new()
            .name("sarko-media".into())
            .spawn(move || {
                // ponytail: no playback in a sandboxed content process until media is brokered
                // (tasks/process2.md section 5); COM would fault there.
                if crate::ipc::os::com_blocked() {
                    sh.lock().unwrap().error = 4;
                    return;
                }
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if !platform() {
                    sh.lock().unwrap().error = 4;
                    return;
                }
                let mut d = Decoder::new(sh, rx, o);
                let url = match src {
                    Src::Url(u) => Some(u),
                    Src::Bytes(b) => {
                        d.held = held(&b);
                        Some(String::new())
                    }
                    Src::Mse => None,
                };
                if let Some(u) = url {
                    d.url = Some(u.clone());
                    d.open_url(&u);
                }
                d.run();
            })
            .expect("spawn media thread");
        Player { tx, shared, out }
    }

    /// A content process's stand-in for a player in its broker (proxy.rs): no thread.
    pub fn proxy() -> Player {
        let out = Arc::new(Out::default());
        // The broker's render thread shows new frames: the page repaints for geometry only.
        out.set_live(true);
        Player { tx: channel().0, shared: Arc::new(Mutex::new(Shared { duration: f64::NAN, ..Default::default() })), out }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

/// `bytes` as a stream Media Foundation reads, with the type its first bytes say.
/// ponytail: a transparent WebM plays opaque from here (alpha.rs loads by address).
fn held(bytes: &[u8]) -> Option<(IStream, &'static str)> {
    let mime = match bytes {
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "video/mp4",
        [0x1A, 0x45, 0xDF, 0xA3, ..] => "video/webm",
        [b'O', b'g', b'g', b'S', ..] => "audio/ogg",
        [b'R', b'I', b'F', b'F', ..] => "audio/wav",
        [b'f', b'L', b'a', b'C', ..] => "audio/flac",
        [0xFF, x, ..] if x & 0xF6 == 0xF0 => "audio/aac",
        [b'I', b'D', b'3', ..] | [0xFF, 0xE0..=0xFF, ..] => "audio/mpeg",
        _ => return None,
    };
    if u32::try_from(bytes.len()).is_err() {
        return None;
    }
    // SAFETY: copies the bytes into a stream of its own.
    unsafe { SHCreateMemStream(Some(bytes)) }.map(|s| (s, mime))
}

/// A source reader over `s` from its start (the reader before it is gone).
fn held_reader(s: &IStream, mime: &str, attrs: Option<&IMFAttributes>) -> windows::core::Result<IMFSourceReader> {
    // SAFETY: plain calls on live objects; the byte stream keeps the stream alive.
    unsafe {
        s.Seek(0, STREAM_SEEK_SET, None)?;
        let b = MFCreateMFByteStreamOnStream(s)?;
        if let Ok(a) = b.cast::<IMFAttributes>() {
            let _ = a.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(mime));
        }
        MFCreateSourceReaderFromByteStream(&b, attrs)
    }
}

/// Media Foundation and the MTA, started by the first player and kept for the process: shutting
/// them down with the last player unloads DLLs that an HTTP source's pending callbacks still
/// run in (a crash in Windows.Networking.Connectivity.dll on closing a tab with a web video).
fn platform() -> bool {
    static UP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // SAFETY: plain start-up calls; the MTA cookie is deliberately never given back.
    *UP.get_or_init(|| unsafe {
        let _ = windows::Win32::System::Com::CoIncrementMTAUsage();
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok()
    })
}

/// Where a track's samples come from: a Media Foundation source reader (URLs, files) or an
/// MSE SourceBuffer decoded by transforms (mft.rs).
enum TrackKind {
    Reader(IMFSourceReader),
    Mse(Box<super::mft::MseTrack>),
}

struct Track {
    kind: TrackKind,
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
    frames: Arc<Out>,
    /// SourceBuffers waiting for their init segment before a media source can be made.
    pending: Vec<(bool, Arc<Feed>)>,
    rx: Receiver<Cmd>,
    video: Option<Track>,
    /// The second decoder of a video with transparency (alpha.rs).
    alpha: Option<super::alpha::Alpha>,
    audio: Option<Track>,
    out: Option<Audio>,
    dxgi: Option<Arc<Device>>,
    /// What a suspended player reopens: the URL, or the SourceBuffers (is video, bytes).
    url: Option<String>,
    /// The media itself and its type, for a source with no address (`url` is empty then).
    held: Option<(IStream, &'static str)>,
    parked: Vec<(bool, Arc<Feed>)>,
    suspended: bool,
    /// The suspended player had an audio track (an unmuted one that plays is reopened).
    had_audio: bool,
    unwanted_since: Option<Instant>,
    /// Scales file frames down to the element's size.
    vp: Option<super::vp::Vp>,
    /// Frames shared with the renderer (share.rs).
    producer: Option<share::Producer>,
    w: u32,
    /// RGB32 output: force alpha to 255 when copying.
    opaque: bool,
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
    /// MSE: media at the current time has not been appended; the clock holds (readyState
    /// HAVE_METADATA, "waiting") until it is.
    stalled: bool,
    next: Option<(f64, IMFSample)>,
    /// Video is not being decoded (out of view, nothing audible): `update_idle`.
    video_idle: bool,
}

impl Decoder {
    fn new(sh: Arc<Mutex<Shared>>, rx: Receiver<Cmd>, frames: Arc<Out>) -> Decoder {
        Decoder { alpha: None, producer: None, frames, sh, pending: Vec::new(), rx, video: None, audio: None, out: None, dxgi: None, url: None, held: None, parked: Vec::new(), suspended: false, had_audio: false, unwanted_since: None, vp: None, opaque: false, staging: None, w: 0, h: 0, playing: false, volume: 1.0, rate: 1.0, base: 0.0, wall: Instant::now(), mark: 0, audio_clock: false, skip_until: 0.0, stalled: false, next: None, video_idle: false }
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
                let _ = a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &m.0);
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
        let reader = match &self.held {
            Some((s, mime)) => held_reader(s, mime, attrs.as_ref()),
            None if url.is_empty() => return self.fail(),
            None => unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(url), attrs.as_ref()) },
        };
        let Ok(reader) = reader else { return self.fail() };
        let dur = unsafe { reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) }
            .map_or(f64::NAN, |v| unsafe { v.Anonymous.Anonymous.Anonymous.uhVal } as f64 / 1e7);
        self.sh.lock().unwrap().duration = dur;
        if super::alpha::is_vp9(&reader)
            && let Some(feeds) = super::alpha::load(url)
        {
            // Played from the feeds from here on, also after a suspension.
            self.url = None;
            self.pending.extend(feeds);
            return self.open_ready();
        }
        let v = self.track(&reader, true, None);
        let a = self.track(&reader, false, None);
        if !v && !a {
            return self.fail();
        }
        self.after_open();
        // Not one picture in the whole file (Windows decodes no H.264 under 48x48): an error, or
        // the element would wait for ever.
        if self.video.as_ref().is_some_and(|v| v.eos) && self.sh.lock().unwrap().frame.is_none() && self.base == 0.0 {
            self.fail();
        }
    }

    /// Open an MSE SourceBuffer's bytes. Blocks until the init segment has arrived.
    /// Open the pending SourceBuffers once every one has its init segment (MSE: HAVE_NOTHING
    /// until then). Video first: an audio track alone would read as ready to play.
    fn open_ready(&mut self) {
        if !self.pending.iter().all(|(_, f)| f.has_init()) {
            return;
        }
        let mut ready = std::mem::take(&mut self.pending);
        ready.sort_by_key(|(video, _)| !video);
        for (video, f) in ready {
            self.open_feed(video, f);
        }
    }

    /// An MSE SourceBuffer whose init segment has arrived: decode it with a transform.
    fn open_feed(&mut self, video: bool, feed: Arc<Feed>) {
        if video && self.dxgi.is_none() {
            self.dxgi = d3d_manager();
        }
        let Some(m) = super::mft::MseTrack::new(feed.clone(), if video { self.dxgi.as_ref().map(|d| &d.0) } else { None }) else {
            trace(format_args!("open_feed video={video}: no decoder for this init segment"));
            return self.fail();
        };
        trace(format_args!("open_feed video={video}: decoder ready {:?} hw={}", m.size(), m.hw));
        let mut m = m;
        if self.base > 0.0 {
            m.seek(self.base); // a seek asked for before this track existed (revive, early seek)
        }
        if m.is_video() {
            (self.w, self.h) = m.size();
            let mut s = self.sh.lock().unwrap();
            (s.w, s.h, s.hw) = (self.w, self.h, m.hw);
            drop(s);
            self.alpha = super::alpha::Alpha::new(&feed);
            if let Some(a) = self.alpha.as_mut().filter(|_| self.base > 0.0) {
                a.seek(self.base);
            }
            self.video = Some(Track { kind: TrackKind::Mse(Box::new(m)), stream: 0, eos: false, feed: Some(feed) });
        } else {
            self.out = wasapi(&m.out_type);
            self.audio = Some(Track { kind: TrackKind::Mse(Box::new(m)), stream: 0, eos: false, feed: Some(feed) });
        }
        self.after_open();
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
                self.opaque = ok;
            }
            if !ok {
                let _ = reader.SetStreamSelection(first, false);
                return false;
            }
            let Ok(cur) = reader.GetCurrentMediaType(first) else { return false };
            let t = Track { kind: TrackKind::Reader(reader.clone()), stream: first, eos: false, feed };
            if video {
                let size = cur.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                (self.w, self.h) = ((size >> 32) as u32, size as u32);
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
        trace(format_args!("after_open (video {}, audio {})", self.video.is_some(), self.audio.is_some()));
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
        trace(format_args!("fail"));
        self.sh.lock().unwrap().error = 4;
    }

    fn run(&mut self) {
        loop {
            // Playing: wake when the next frame is due (audio is queued 200 ms ahead), at most 10 ms.
            let wait = if self.suspended {
                Duration::from_millis(if self.playing { 100 } else { 500 })
            } else if self.stalled || !self.pending.is_empty() || (self.video.is_some() && self.sh.lock().unwrap().frame.is_none()) {
                Duration::from_millis(10) // a SourceBuffer waits for its init segment
            } else if self.playing && self.video_idle {
                Duration::from_millis(10) // only the clock (currentTime) moves
            } else if self.playing {
                let due = self.next.as_ref().map_or(0.004, |(pts, _)| pts - self.clock());
                Duration::from_secs_f64(due.clamp(0.001, 0.010))
            } else {
                Duration::from_millis(500)
            };
            match self.rx.recv_timeout(wait) {
                Ok(c) => self.command(c),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            while let Ok(c) = self.rx.try_recv() {
                self.command(c);
            }
            if !self.pending.is_empty() {
                self.open_ready();
            }
            // MSE: the first frame can arrive after open; show it while paused (canplay).
            if !self.playing && self.video.is_some() && self.sh.lock().unwrap().frame.is_none() {
                self.preroll(self.base);
            }
            self.update_stall();
            if self.sh.lock().unwrap().last_poll.is_some_and(|t| t.elapsed() > ORPHAN) {
                break;
            }
            if self.playing {
                self.step();
            }
            self.update_suspend();
        }
        for f in [&self.video, &self.audio].into_iter().flatten().filter_map(|t| t.feed.as_ref()).chain(self.parked.iter().map(|p| &p.1)) {
            f.close();
        }
        self.stop_audio();
    }

    fn command(&mut self, c: Cmd) {
        match c {
            Cmd::Play if !self.playing => {
                if self.suspended && !self.sh.lock().unwrap().offscreen {
                    self.resume();
                }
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
            Cmd::Feed(video, f) => {
                self.pending.push((video, f));
                self.open_ready();
            }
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
        if !self.playing || self.stalled {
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

    /// MSE: hold the clock while media at the current time is missing (an underrun, or a seek
    /// past what was appended), resume when it arrives.
    fn update_stall(&mut self) {
        let t = self.clock();
        // Playing before there is any track (MSE init segments still to come) holds the clock too.
        let unopened = self.playing && !self.suspended && (!self.pending.is_empty() || self.video.is_none() && self.audio.is_none());
        let starved = unopened
            || [&self.video, &self.audio]
                .into_iter()
                .flatten()
                .any(|tr| matches!(tr.kind, TrackKind::Mse(_)) && tr.feed.as_ref().is_some_and(|f| !f.buffered(t)));
        if starved == self.stalled {
            return;
        }
        trace(format_args!("{} at {t:.3}", if starved { "stall" } else { "resume" }));
        if starved {
            self.rebase();
            self.stalled = true;
            self.stop_audio();
            self.audio_clock = false;
            let mut s = self.sh.lock().unwrap();
            s.ready = s.ready.min(HAVE_METADATA);
            return;
        }
        (self.wall, self.mark, self.stalled) = (Instant::now(), self.device_pos(), false);
        if self.playing {
            self.start_audio();
        } else {
            self.preroll(self.base);
        }
        let mut s = self.sh.lock().unwrap();
        if self.video.is_none() || s.frame.is_some() {
            s.ready = HAVE_ENOUGH_DATA;
        }
    }

    fn start_audio(&mut self) {
        self.rebase();
        let usable = !self.stalled && self.rate == 1.0 && self.audio.as_ref().is_some_and(|a| !a.eos);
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
        self.update_idle();
        let clock = self.clock();
        self.present(clock);
        // Not decoding: the video counts as done once the clock reaches its end (`past_end`).
        let video_done = self.video_idle || self.video.as_ref().is_none_or(|v| v.eos) && self.next.is_none();
        let mut s = self.sh.lock().unwrap();
        let dur = s.duration;
        s.pos = if dur.is_finite() { clock.min(dur) } else { clock };
        let open = self.video.is_some() || self.audio.is_some() || self.suspended;
        let past_end = !dur.is_finite() || self.video.is_none() && !self.suspended || clock >= dur - 0.05;
        if audio_done && video_done && past_end && open {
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

    /// Stop decoding video while the element is out of view (or its tab hidden) and nothing is
    /// audible, as Chrome does for muted autoplay video; the clock and currentTime run on.
    /// Back in view, the reader moves to the current time without a seek the page sees.
    /// ponytail: file/URL sources only (MSE feeds stay as they are); audible media keeps
    /// decoding video too (one reader serves both tracks, a reposition would cut the audio).
    fn update_idle(&mut self) {
        let file = self.video.as_ref().is_some_and(|v| matches!(v.kind, TrackKind::Reader(_)));
        let audible = self.audio.is_some() && self.volume > 0.0;
        let idle = file && !audible && self.sh.lock().unwrap().offscreen;
        if idle == self.video_idle {
            return;
        }
        self.video_idle = idle;
        if idle {
            trace(format_args!("video out of view: decoding stops at {:.3}", self.clock()));
            self.next = None;
        } else {
            let t = self.clock();
            trace(format_args!("video back in view at {t:.3}"));
            self.reposition(t);
        }
    }

    /// Suspend a player that has been neither seen nor heard for a while, or reopen one that is
    /// wanted again (playing and in view, or audible).
    fn update_suspend(&mut self) {
        let (offscreen, ready) = {
            let s = self.sh.lock().unwrap();
            (s.offscreen, s.ready == HAVE_ENOUGH_DATA && !s.seeking && s.error == 0)
        };
        let has_audio = if self.suspended { self.had_audio } else { self.audio.is_some() };
        let wanted = self.playing && (!offscreen || has_audio && self.volume > 0.0);
        if wanted {
            self.unwanted_since = None;
            if self.suspended {
                self.resume();
            }
            return;
        }
        let open = self.video.is_some() || self.audio.is_some();
        if self.suspended {
            return self.shrink_frame(); // the element's size may be known only now
        }
        if !open || !ready || self.stalled || !self.pending.is_empty() {
            return;
        }
        let since = *self.unwanted_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= if offscreen { SUSPEND_HIDDEN } else { SUSPEND_PAUSED } {
            self.suspend();
        }
    }

    fn suspend(&mut self) {
        trace(format_args!("suspend at {:.3}", self.clock()));
        self.rebase();
        self.stop_audio();
        self.had_audio = self.audio.is_some();
        for (video, t) in [(true, self.video.take()), (false, self.audio.take())] {
            if let Some(f) = t.and_then(|t| t.feed) {
                self.parked.push((video, f));
            }
        }
        self.unshare();
        (self.next, self.out, self.staging, self.vp, self.producer, self.alpha) = (None, None, None, None, None, None);
        if let Some(d) = self.dxgi.take() {
            d.trim();
        }
        (self.audio_clock, self.video_idle, self.suspended) = (false, false, true);
        self.sh.lock().unwrap().next_due = f64::NAN;
        self.shrink_frame();
    }

    /// A suspended player's frame stays; hold it no larger than twice the element (it is full
    /// size if decoded before the first paint).
    fn shrink_frame(&mut self) {
        let mut s = self.sh.lock().unwrap();
        // ponytail: never painted (size unknown) keeps at most 1600x1600; a paused video larger
        // than that on screen stays soft until it plays.
        let (ww, wh) = if s.want.0 == 0 { (800, 800) } else { s.want };
        let big = |f: &ImageData| if s.want.0 == 0 { f.width.max(f.height) > 2 * ww } else { f.width >= 2 * ww && f.height >= 2 * wh };
        if let Some(f) = s.frame.as_ref().filter(|f| big(f)) {
            // One step per tick (the loop comes back): 2880 -> 1440 -> 720.
            let half = crate::render_mirror::half(f);
            self.frames.publish(Picture::Pixels(half.clone()), 0.0);
            s.frame = Some(half);
            s.serial += 1;
        }
    }

    fn resume(&mut self) {
        let t = self.clock();
        trace(format_args!("resume at {t:.3}"));
        (self.suspended, self.unwanted_since, self.base) = (false, None, t);
        match self.url.clone() {
            Some(u) => self.open_url(&u),
            None => {
                self.pending.append(&mut self.parked);
                self.open_ready();
            }
        }
        self.reposition(t);
    }

    /// Show the latest frame due at `clock`; frames that were due earlier are dropped.
    fn present(&mut self, clock: f64) {
        if self.video_idle {
            self.sh.lock().unwrap().next_due = f64::NAN;
            return;
        }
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
        let hidden = self.sh.lock().unwrap().hidden;
        // A hidden tab still gets its first frame: `playing` waits for it.
        if let Some((pts, s)) = show.filter(|_| !hidden || self.sh.lock().unwrap().frame.is_none()) {
            self.publish(&s, clock - pts);
        }
        let mut sh = self.sh.lock().unwrap();
        sh.dropped += dropped;
        sh.next_due = self.next.as_ref().map_or(f64::NAN, |(pts, _)| *pts);
    }

    /// Seek every reader, discard queued media, show the first frame at or after `t`.
    fn seek(&mut self, t: f64) {
        trace(format_args!("seek {t:.3}"));
        if self.suspended {
            // Out of view only the clock moves (a looping video seeks to 0 at every end).
            if self.sh.lock().unwrap().offscreen {
                (self.base, self.wall, self.mark) = (t, Instant::now(), 0);
                let mut s = self.sh.lock().unwrap();
                (s.pos, s.seeking, s.ended) = (t, false, false);
                return;
            }
            self.resume();
        }
        self.sh.lock().unwrap().seeking = true;
        self.reposition(t);
    }

    /// `seek` without the page seeing one (no `seeking` state): readers, queues and clocks
    /// move to `t` and the frame covering it is shown.
    fn reposition(&mut self, t: f64) {
        let pv = time(t);
        let mut seen: Vec<*mut core::ffi::c_void> = Vec::new();
        for tr in [&mut self.video, &mut self.audio].into_iter().flatten() {
            match &mut tr.kind {
                TrackKind::Reader(r) => {
                    if !seen.contains(&r.as_raw()) {
                        seen.push(r.as_raw());
                        let _ = unsafe { r.SetCurrentPosition(&GUID::zeroed(), &pv) };
                    }
                }
                TrackKind::Mse(m) => m.seek(t),
            }
            tr.eos = false;
        }
        self.next = None;
        if let Some(a) = &mut self.alpha {
            a.seek(t);
        }
        if let Some(o) = &mut self.out {
            o.pending.clear();
            unsafe {
                let _ = o.client.Stop();
                let _ = o.client.Reset();
            }
            o.started = false;
        }
        (self.base, self.wall, self.mark) = (t, Instant::now(), 0);
        self.stalled = false;
        self.update_stall();
        self.preroll(t);
        if self.playing {
            self.start_audio();
        }
        let mut s = self.sh.lock().unwrap();
        (s.pos, s.seeking, s.ended) = (t, false, false);
    }

    /// Decode up to the frame covering `t` and show it (poster frame / seek target).
    fn preroll(&mut self, t: f64) {
        trace(format_args!("preroll to {t:.3}"));
        self.skip_until = t;
        while let Some((pts, s)) = self.video.as_mut().and_then(read) {
            let dur = unsafe { s.GetSampleDuration() }.unwrap_or(0) as f64 / 1e7;
            if pts + dur.max(0.001) > t {
                self.publish(&s, 0.0);
                break;
            }
        }
    }

    /// Copy a decoded frame into a BGRA image for the renderer.
    fn publish(&mut self, s: &IMFSample, late: f64) {
        let t0 = Instant::now();
        // Composited by the render thread: hand it the frame on the GPU, no CPU copy. A source's
        // first frame goes through pixels (`Shared::frame` and readiness come from it).
        if self.frames.live()
            && self.alpha.is_none()
            && self.sh.lock().unwrap().frame.is_some()
            && let Some(surface) = self.share(s)
        {
            self.frames.publish(Picture::Surface(surface), late);
            let mut sh = self.sh.lock().unwrap();
            sh.serial += 1;
            sh.frames += 1;
            sh.frame_us += t0.elapsed().as_micros() as u64;
            return;
        }
        // The image's own size: MSE hardware frames are scaled to the element (not the video size).
        let px = match self.video.as_mut().map(|t| &mut t.kind) {
            // MSE: the decoder's NV12 frame, converted now that it is shown (the size can
            // change with a new init segment).
            Some(TrackKind::Mse(m)) => {
                let size = m.size_of(s);
                if size != (self.w, self.h) {
                    (self.w, self.h) = size;
                    let mut sh = self.sh.lock().unwrap();
                    (sh.w, sh.h) = size;
                }
                let want = self.sh.lock().unwrap().want;
                m.bgra(s, want)
            }
            _ => {
                let (w, h) = (self.w as usize, self.h as usize);
                let want = self.sh.lock().unwrap().want;
                let out = super::mft::fit_within((self.w, self.h), want);
                unsafe { self.gpu_pixels(s, w, h, out) }.or_else(|| unsafe { pixels(s, w, h) }.map(|px| (px, (self.w, self.h))))
            }
        };
        let Some((mut px, (w, h))) = px else {
            let (w, h) = (self.w, self.h);
            trace(format_args!("publish {w}x{h}: no pixels (gpu and cpu paths failed)"));
            return;
        };
        if self.opaque {
            px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        }
        if let Some(a) = &mut self.alpha {
            // SAFETY: reading the time of a live sample.
            let pts = unsafe { s.GetSampleTime() }.unwrap_or(0) as f64 / 1e7;
            a.apply(pts, &mut px, (w, h));
        }
        let img = ImageData { data: Blob::from(px), format: ImageFormat::Bgra8, alpha_type: ImageAlphaType::Alpha, width: w as u32, height: h as u32 };
        self.frames.publish(Picture::Pixels(img.clone()), late);
        let mut sh = self.sh.lock().unwrap();
        sh.frame = Some(img);
        sh.ready = HAVE_ENOUGH_DATA; // a frame to show (MSE: may come after open)
        sh.serial += 1;
        sh.frames += 1;
        sh.frame_us += t0.elapsed().as_micros() as u64;
    }
}

impl Decoder {
    /// Hardware path: copy the decoder's D3D11 texture into a staging texture we keep, then map
    /// it. (Lock2D on a DXGI buffer allocates a staging surface per frame: ~15 ms at 1080p.)
    /// Returns the pixels and their size: `out` when the video processor scaled them.
    unsafe fn gpu_pixels(&mut self, s: &IMFSample, w: usize, h: usize, out_size: (u32, u32)) -> Option<(Vec<u8>, (u32, u32))> {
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
            if desc.Format != windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM || (desc.Width as usize) < w {
                return None;
            }
            let video = (w as u32, h as u32);
            if out_size != video && !self.opaque {
                let input = (desc.Width, desc.Height);
                if self.vp.as_ref().is_none_or(|v| !v.fits(input, video, out_size)) {
                    self.vp = super::vp::Vp::new(&dev, input, video, out_size, true);
                }
                if let Some(px) = self.vp.as_mut().and_then(|v| v.convert(&tex, sub)) {
                    return Some((px, out_size));
                }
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
                row.copy_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w * 4));
            }
            ctx.Unmap(st, 0);
            Some((out, video))
        }
    }
}

/// Next sample of a track as (presentation time in seconds, sample); None at end or error.
fn read(t: &mut Track) -> Option<(f64, IMFSample)> {
    let reader = match &mut t.kind {
        TrackKind::Reader(r) => r.clone(),
        TrackKind::Mse(m) => {
            if t.eos {
                return None;
            }
            return match m.next() {
                super::mft::Next::Sample(pts, s) => Some((pts, s)),
                super::mft::Next::Wait => None, // not appended yet: try again later
                super::mft::Next::End => {
                    t.eos = true;
                    None
                }
            };
        }
    };
    loop {
        if t.eos {
            return None;
        }
        let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
        let r = unsafe { reader.ReadSample(t.stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)) };
        if r.is_err() || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || flags & 1 != 0 {
            trace(format_args!("read stream {}: end (result {r:?}, flags {flags:#x})", t.stream));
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
    let buf = unsafe { s.GetBufferByIndex(0) }.ok()?;
    let mut out = vec![0u8; w * h * 4];
    if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
        let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
        unsafe { b2.Lock2D(&mut p, &mut pitch) }.ok()?;
        for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
            // SAFETY: Lock2D maps h rows of |pitch| >= w * 4 bytes starting at scanline 0.
            let src = unsafe { std::slice::from_raw_parts(p.offset(y as isize * pitch as isize), w * 4) };
            row.copy_from_slice(src);
        }
        let _ = unsafe { b2.Unlock2D() };
    } else {
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        unsafe { buf.Lock(&mut p, None, Some(&mut len)) }.ok()?;
        let n = out.len().min(len as usize);
        // SAFETY: Lock maps `len` bytes.
        out[..n].copy_from_slice(unsafe { std::slice::from_raw_parts(p, n) });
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

/// The video device, shared by every player while any holds it.
pub(super) struct Device(pub(super) IMFDXGIDeviceManager, ID3D11Device);
// SAFETY: a D3D11 device and its DXGI manager are free-threaded (every player thread is in the
// MTA), and `new_device` turns on the device context's multithread protection.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

impl Device {
    /// Ask the driver to free what it keeps for surfaces already released (other players
    /// may keep the device alive for the rest of the page's life).
    fn trim(&self) {
        // SAFETY: the device is live and its immediate context is multithread protected.
        // Flush first: D3D11 defers the destruction of released objects until then.
        unsafe {
            if let Ok(c) = self.1.GetImmediateContext() {
                c.Flush();
            }
            if let Ok(d) = self.1.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice3>() {
                d.Trim();
            }
        }
    }
}

pub(super) fn d3d_manager() -> Option<Arc<Device>> {
    static DEVICE: Mutex<Weak<Device>> = Mutex::new(Weak::new());
    let mut shared = DEVICE.lock().unwrap();
    if let Some(d) = shared.upgrade().filter(|d| unsafe { d.1.GetDeviceRemovedReason() }.is_ok()) {
        return Some(d);
    }
    let d = Arc::new(new_device()?);
    *shared = Arc::downgrade(&d);
    Some(d)
}

/// DXGI device manager over a new hardware D3D11 device with video support.
fn new_device() -> Option<Device> {
    if std::env::var("SARKO_MEDIA_HW").is_ok_and(|v| v == "0") {
        return None;
    }
    unsafe {
        let mut dev = None;
        // The renderer's adapter where known, so frames can be shared (hybrid laptops).
        // ponytail: a device made before the GPU renderer opened may sit on another adapter and
        // reads back until the player suspends; recreate it on an adapter change if that shows up.
        let luid = crate::render::video::adapter();
        let adapter: Option<IDXGIAdapter> = (luid != 0)
            .then(|| CreateDXGIFactory1::<IDXGIFactory4>().ok()?.EnumAdapterByLuid(LUID { HighPart: (luid >> 32) as i32, LowPart: luid as u32 }).ok())
            .flatten();
        let kind = if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
        D3D11CreateDevice(adapter.as_ref(), kind, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None).ok()?;
        let dev = dev?;
        if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let (mut token, mut mgr) = (0u32, None);
        MFCreateDXGIDeviceManager(&mut token, &mut mgr).ok()?;
        let mgr = mgr?;
        mgr.ResetDevice(&dev, token).ok()?;
        Some(Device(mgr, dev))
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

#[path = "share.rs"]
mod share;
pub(super) use share::selfcheck as share_selfcheck;
