//! Display refresh timing for requestAnimationFrame (tasks/compositor.md): animation frames run
//! once per display refresh, at the display's rate (60, 120, 144 Hz), and every callback of a
//! frame gets that refresh's vblank time as its timestamp, like browsers.
//!
//! Windows: DWM composition timing (refresh period and the last vblank, as performance
//! counter ticks), read on every frame so a monitor or mode change is followed at once.
//! Elsewhere, or if DWM has no timing (remote sessions): 60 Hz and the current time.
//! ponytail: DWM reports the composition clock of the primary output; a window on a secondary
//! monitor with another refresh rate gets the primary's (per-output timing via DXGI
//! `IDXGIOutput::WaitForVBlank` / frame statistics if that matters).
//!
//! Hibernation: nothing here is kept; arena data only ever receives plain timestamps.

/// Refresh period without vblank timing (ms).
pub const FALLBACK_MS: f64 = 1000.0 / 60.0;

/// (refresh period ms, the latest vblank at or before `now`), both on the wall clock of `now`
/// (`jsdom::now_ms`). No vblank: frames are paced by the period alone.
/// Set by the sandboxed content process: win32k lockdown refuses DWM (dwmapi's init calls
/// user32), so it paces at the fallback rate. ponytail: the broker could send the period.
static NO_DWM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn disable_display_timing() {
    NO_DWM.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn timing(now: f64) -> (f64, Option<f64>) {
    if NO_DWM.load(std::sync::atomic::Ordering::Relaxed) {
        return (FALLBACK_MS, None);
    }
    os::timing(now).unwrap_or((FALLBACK_MS, None))
}

/// The OS asks to save energy (anim/presence.rs, set by the browser loop): animation frame
/// callbacks run on every second refresh.
pub static ENERGY_SAVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Refreshes per requestAnimationFrame callback.
pub fn raf_divisor() -> f64 {
    if ENERGY_SAVER.load(std::sync::atomic::Ordering::Relaxed) { 2.0 } else { 1.0 }
}

/// When a content process told the broker that it has something to paint (f64 bits; 0: it was
/// asked for the frame since). Animation frames wait: their changes could not be shown.
static HELD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// ... but no longer than this, for a broker that shows no frames (tests).
const HOLD_MS: f64 = 100.0;

pub fn hold(since: f64) {
    HELD.store(since.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// Animation frames wait until this time (0: they do not).
pub fn held_until() -> f64 {
    let since = f64::from_bits(HELD.load(std::sync::atomic::Ordering::Relaxed));
    if since == 0.0 { 0.0 } else { since + HOLD_MS }
}

/// The refresh period (ms).
pub fn period_ms() -> f64 {
    timing(0.0).0
}

#[cfg(windows)]
mod os {
    use windows_sys::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

    pub fn timing(now: f64) -> Option<(f64, Option<f64>)> {
        let mut info = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..unsafe { std::mem::zeroed() } };
        let (mut freq, mut qpc) = (0i64, 0i64);
        // SAFETY: FFI with correctly sized out structs; a null window asks for the composition
        // timing (the only form Windows 8.1+ accepts).
        let ok = unsafe { DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut info) } == 0
            && unsafe { QueryPerformanceFrequency(&mut freq) } != 0
            && unsafe { QueryPerformanceCounter(&mut qpc) } != 0;
        if !ok || freq <= 0 {
            return None;
        }
        let period = info.qpcRefreshPeriod as f64 * 1000.0 / freq as f64;
        if !(4.0..=50.0).contains(&period) {
            return None; // no sane refresh (e.g. a disconnected display)
        }
        // How long ago the last vblank DWM saw was, then the latest one at or before now.
        let ago = (qpc as f64 - info.qpcVBlank as f64) * 1000.0 / freq as f64;
        let ago = ago.rem_euclid(period);
        Some((period, (now > 0.0).then(|| now - ago)))
    }
}

#[cfg(not(windows))]
mod os {
    // ponytail: 60 Hz everywhere else; use the surface's present timing (VK_GOOGLE_display_timing
    // / presentation-time) when Linux needs other rates.
    pub fn timing(_now: f64) -> Option<(f64, Option<f64>)> {
        None
    }
}
