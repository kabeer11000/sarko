//! Where real-time Web Audio leaves the engine: [`play`], the one function that takes rendered
//! blocks. It drives the default output device of this process (Windows: WASAPI shared mode,
//! no thread). A sandboxed content process has no device: its blocks go to the broker
//! (`Broker`, media/proxy.rs `audio`), which plays them with `play_for`.
//!
//! Devices live outside tab arenas, keyed by owner (the tab's arena slot, or the content
//! process) and the context's stream id (the address of its graph), and are reopened on
//! demand, e.g. after a revive.
//! Linux and macOS have no device backend yet: `play` answers None there.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Streams one owner may hold; a page with more contexts hears the first ones.
const MAX_STREAMS: usize = 32;

struct Stream {
    owner: usize,
    id: u64,
    format: (u32, u16),
    /// Last call; streams of documents that went away are dropped.
    used: Instant,
    device: Option<Out>,
    /// Last attempt to open the device; retried once a second.
    tried: Instant,
    /// Last non-silent block the device took.
    heard: Option<Instant>,
}

static STREAMS: Mutex<Vec<Stream>> = Mutex::new(Vec::new());

enum Out {
    Device(device::Device),
    Broker(Broker),
}

impl Out {
    fn open(id: u64, rate: u32, channels: u16) -> Option<Out> {
        if crate::media::has_broker() {
            return Some(Out::Broker(Broker { id, rate, channels, queued: 0.0, at: Instant::now(), asked: None }));
        }
        device::open(rate, channels).map(Out::Device)
    }

    fn write(&mut self, block: &[f32]) -> Option<usize> {
        match self {
            Out::Device(d) => d.write(block),
            Out::Broker(b) => b.write(block),
        }
    }
}

/// A stream whose device is in the broker. What is queued there is counted here and asked only
/// a few times a second (the device's clock drifts from ours), so a block costs one message.
struct Broker {
    id: u64,
    rate: u32,
    channels: u16,
    /// Frames queued at `at`.
    queued: f64,
    at: Instant,
    asked: Option<Instant>,
}

impl Broker {
    fn write(&mut self, block: &[f32]) -> Option<usize> {
        let now = Instant::now();
        let ask = self.asked.is_none_or(|t| now - t > Duration::from_millis(250));
        if ask || !block.is_empty() {
            let answer = crate::media::audio(self.id, self.rate, self.channels, block, ask);
            if ask {
                (self.queued, self.at, self.asked) = (answer?, Instant::now(), Some(now));
                return Some(self.queued as usize);
            }
        }
        let played = (now - self.at).as_secs_f64() * self.rate as f64;
        self.queued = (self.queued - played).max(0.0) + (block.len() / self.channels.max(1) as usize) as f64;
        self.at = now;
        Some(self.queued as usize)
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        crate::media::audio(self.id, 0, 0, &[], false);
    }
}

/// Append `interleaved` f32 samples (`channels` per frame, `rate` Hz) to `stream`; an empty
/// block only asks. Returns the frames queued and not yet played, or None without a device.
/// `rate == 0` closes the stream. Never blocks. Call outside tab arenas (`arena::outside`).
pub fn play(stream: u64, rate: u32, channels: u16, interleaved: &[f32]) -> Option<usize> {
    play_for(crate::arena::slot_of(stream as usize).unwrap_or(usize::MAX), stream, rate, channels, interleaved)
}

/// `play` for a stream of `owner` (broker side: `media::owner` of the content process).
pub fn play_for(owner: usize, stream: u64, rate: u32, channels: u16, interleaved: &[f32]) -> Option<usize> {
    let mut all = STREAMS.lock().ok()?;
    let is = |s: &Stream| s.owner == owner && s.id == stream;
    if rate == 0 {
        all.retain(|s| !is(s));
        return None;
    }
    let now = Instant::now();
    let format = (rate, channels);
    all.retain(|s| if is(s) { s.format == format } else { now - s.used < Duration::from_secs(30) });
    let i = match all.iter().position(is) {
        Some(i) => i,
        None if all.iter().filter(|s| s.owner == owner).count() >= MAX_STREAMS => return None,
        None => {
            all.push(Stream { owner, id: stream, format, used: now, device: Out::open(stream, rate, channels), tried: now, heard: None });
            all.len() - 1
        }
    };
    let s = &mut all[i];
    s.used = now;
    if s.device.is_none() && now - s.tried > Duration::from_secs(1) {
        (s.device, s.tried) = (Out::open(stream, rate, channels), now);
    }
    let Some(queued) = s.device.as_mut()?.write(interleaved) else {
        // The device went away (unplugged, default changed): reopen later.
        s.device = None;
        return None;
    };
    if interleaved.iter().any(|&v| v != 0.0) {
        s.heard = Some(now);
    }
    Some(queued)
}

/// The tab in arena `slot` (or the content process it stands for) played sound within the
/// last two seconds (it must not be throttled or put to sleep).
pub fn audible(slot: usize) -> bool {
    crate::arena::outside(|| {
        STREAMS.lock().is_ok_and(|all| all.iter().any(|s| s.owner == slot && s.heard.is_some_and(|t| t.elapsed() < Duration::from_secs(2))))
    })
}

/// A tab was closed: its streams go.
pub fn on_close(slot: usize) {
    crate::arena::outside(|| {
        if let Ok(mut all) = STREAMS.lock() {
            all.retain(|s| s.owner != slot);
        }
    });
}

#[cfg(windows)]
mod device {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    const IEEE_FLOAT: u16 = 3;
    /// Device buffer in 100 ns units: room for the longest lookahead.
    const BUFFER: i64 = 4_000_000;

    pub struct Device {
        client: IAudioClient,
        render: IAudioRenderClient,
        frames: u32,
        channels: usize,
        started: bool,
    }

    // SAFETY: WASAPI interfaces are free-threaded; all calls happen under the STREAMS lock.
    unsafe impl Send for Device {}

    pub fn open(rate: u32, channels: u16) -> Option<Device> {
        let block = channels * 4;
        let format = WAVEFORMATEX { wFormatTag: IEEE_FLOAT, nChannels: channels, nSamplesPerSec: rate, nAvgBytesPerSec: rate * block as u32, nBlockAlign: block, wBitsPerSample: 32, cbSize: 0 };
        // SAFETY: COM calls with a valid format; the page thread may already be in an
        // apartment, in which case CoInitializeEx fails and the existing one is used.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let client: IAudioClient = devices.GetDefaultAudioEndpoint(eRender, eConsole).ok()?.Activate(CLSCTX_ALL, None).ok()?;
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None).ok()?;
            let frames = client.GetBufferSize().ok()?;
            let render: IAudioRenderClient = client.GetService().ok()?;
            Some(Device { client, render, frames, channels: channels as usize, started: false })
        }
    }

    impl Device {
        pub fn write(&mut self, block: &[f32]) -> Option<usize> {
            // SAFETY: GetBuffer returns room for `n` frames of the format given to Initialize;
            // exactly `n * channels` samples are copied before ReleaseBuffer.
            unsafe {
                let queued = self.client.GetCurrentPadding().ok()?;
                let n = ((block.len() / self.channels) as u32).min(self.frames.saturating_sub(queued));
                if n > 0 {
                    let to = self.render.GetBuffer(n).ok()?;
                    std::ptr::copy_nonoverlapping(block.as_ptr(), to.cast::<f32>(), n as usize * self.channels);
                    self.render.ReleaseBuffer(n, 0).ok()?;
                    if !self.started {
                        self.client.Start().ok()?;
                        self.started = true;
                    }
                }
                Some((queued + n) as usize)
            }
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: stopping a client is valid in any state.
            let _ = unsafe { self.client.Stop() };
        }
    }
}

#[cfg(not(windows))]
mod device {
    pub struct Device;

    pub fn open(_rate: u32, _channels: u16) -> Option<Device> {
        None
    }

    impl Device {
        pub fn write(&mut self, _block: &[f32]) -> Option<usize> {
            None
        }
    }
}
