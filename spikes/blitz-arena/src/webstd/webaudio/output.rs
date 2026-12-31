//! Where real-time Web Audio leaves the engine: [`play`], the one function that takes rendered
//! blocks. It drives the default output device of this process (Windows: WASAPI shared mode,
//! no thread). A content process has no device; its broker side belongs at the top of `play`.
//!
//! Devices live outside tab arenas, keyed by the context's stream id (the address of its
//! graph, so it names its tab), and are reopened on demand, e.g. after a revive.
//! Linux and macOS have no device backend yet: `play` answers None there.

use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Stream {
    id: u64,
    format: (u32, u16),
    /// Last call; streams of documents that went away are dropped.
    used: Instant,
    device: Option<device::Device>,
    /// Last attempt to open the device; retried once a second.
    tried: Instant,
    /// Last non-silent block the device took.
    heard: Option<Instant>,
}

static STREAMS: Mutex<Vec<Stream>> = Mutex::new(Vec::new());

/// Append `interleaved` f32 samples (`channels` per frame, `rate` Hz) to `stream`; an empty
/// block only asks. Returns the frames queued and not yet played, or None without a device.
/// `rate == 0` closes the stream. Never blocks. Call outside tab arenas (`arena::outside`).
pub fn play(stream: u64, rate: u32, channels: u16, interleaved: &[f32]) -> Option<usize> {
    let mut all = STREAMS.lock().ok()?;
    if rate == 0 {
        all.retain(|s| s.id != stream);
        return None;
    }
    let now = Instant::now();
    let format = (rate, channels);
    all.retain(|s| if s.id == stream { s.format == format } else { now - s.used < Duration::from_secs(30) });
    let i = all.iter().position(|s| s.id == stream).unwrap_or_else(|| {
        all.push(Stream { id: stream, format, used: now, device: device::open(rate, channels), tried: now, heard: None });
        all.len() - 1
    });
    let s = &mut all[i];
    s.used = now;
    if s.device.is_none() && now - s.tried > Duration::from_secs(1) {
        (s.device, s.tried) = (device::open(rate, channels), now);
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

/// The tab in arena `slot` played sound within the last two seconds (it must not be throttled
/// or put to sleep).
pub fn audible(slot: usize) -> bool {
    crate::arena::outside(|| {
        STREAMS.lock().is_ok_and(|all| all.iter().any(|s| crate::arena::slot_of(s.id as usize) == Some(slot) && s.heard.is_some_and(|t| t.elapsed() < Duration::from_secs(2))))
    })
}

/// A tab was closed: its streams go.
pub fn on_close(slot: usize) {
    crate::arena::outside(|| {
        if let Ok(mut all) = STREAMS.lock() {
            all.retain(|s| crate::arena::slot_of(s.id as usize) != Some(slot));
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
