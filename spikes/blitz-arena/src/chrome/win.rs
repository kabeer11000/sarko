//! Window-system bits of the chrome (outside every arena): the Windows app theme, a dark title
//! bar, and the window's placement remembered across runs. Stored in `<data>/ui.txt`, which
//! also holds the settings (settings.rs).

use std::path::Path;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{HWND, RECT};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL, SetWindowPlacement, WINDOWPLACEMENT};

#[cfg(windows)]
/// Auto-reset events that end the browser loop's waits: any input or `wake_window` (0), a key
/// (1). The window is on its own thread (bin/browser_parts/ui_window.rs), so its messages do
/// not reach the loop's queue.
fn event(i: usize) -> *mut core::ffi::c_void {
    use windows_sys::Win32::System::Threading::CreateEventW;
    static EVENTS: std::sync::OnceLock<[usize; 2]> = std::sync::OnceLock::new();
    // SAFETY: FFI; the handles are never closed.
    EVENTS.get_or_init(|| std::array::from_fn(|_| unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) } as usize))[i] as _
}

#[cfg(windows)]
/// Block until input arrives (`wake_window`), this thread has messages, or `ms` pass. The idle
/// browser loop waits here instead of sleeping out its 16 ms, so input is handled when it
/// arrives (it used to wait for the rest of the sleep: 8 ms on average).
pub fn wait_input(ms: u32) {
    wait(0, ms, QS_ALLINPUT);
}

/// Block until a key arrives or `ms` pass: paces painted frames (the CPU renderers' 60 Hz)
/// without delaying typing, which minifb's limiter slept through (up to a frame).
#[cfg(windows)]
pub fn wait_keys(ms: u32) {
    wait(1, ms, 0);
}

/// Wait for our event `i`, a message of `mask` or `ms`, on a high-resolution timer: a plain
/// timeout rounds up to the 15.6 ms system tick (a paced animation frame missed its blank, and
/// CPU-rendered frames with 8 ms of work were shown every 31 ms).
#[cfg(windows)]
fn wait(i: usize, ms: u32, mask: u32) {
    use windows_sys::Win32::System::Threading::{CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer, TIMER_ALL_ACCESS};
    // One timer for the process (only the loop thread waits).
    static TIMER: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // SAFETY: FFI; the handle is never closed.
    let t = *TIMER.get_or_init(|| unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) } as usize) as *mut core::ffi::c_void;
    let due = -(ms as i64 * 10_000); // relative, 100 ns units
    // SAFETY: `t` is the live timer (or null: then only the timeout ends the wait).
    unsafe {
        let timed = !t.is_null() && SetWaitableTimer(t, &due, 0, None, std::ptr::null(), 0) != 0;
        let handles = [event(i), t];
        MsgWaitForMultipleObjectsEx(1 + timed as u32, handles.as_ptr(), if timed { u32::MAX } else { ms }, mask, if mask == 0 { 0 } else { MWMO_INPUTAVAILABLE });
    }
}

#[cfg(windows)]
/// From any thread: end the loop's `wait_input` (input arrived, a content process sent
/// something, a request finished).
pub fn wake_window() {
    // SAFETY: setting our own event.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event(0)) };
}

#[cfg(windows)]
/// A key arrived: end `wait_keys` and `wait_input`.
pub fn wake_keys() {
    // SAFETY: as above.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event(1)) };
    wake_window();
}

#[cfg(windows)]
/// The window is minimized: its tabs are hidden (Page Visibility, throttling: App::visible).
pub fn minimized(hwnd: usize) -> bool {
    // SAFETY: reads the state of a window handle; a stale handle answers false.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hwnd as HWND) != 0 }
}

fn prefs(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("ui.txt")).unwrap_or_default()
}

pub(super) fn pref(dir: &Path, key: &str) -> Option<String> {
    prefs(dir).lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ').map(str::to_owned))
}

fn set_pref(dir: &Path, key: &str, value: &str) {
    set_prefs(dir, &[(key, value.to_string())]);
}

/// Replace these keys in ui.txt (one write).
pub(super) fn set_prefs(dir: &Path, kv: &[(&str, String)]) {
    let mut out: String = prefs(dir).lines().filter(|l| !kv.iter().any(|(k, _)| l.split(' ').next() == Some(*k))).map(|l| format!("{l}\n")).collect();
    for (k, v) in kv {
        out += &format!("{k} {v}\n");
    }
    let _ = std::fs::write(dir.join("ui.txt"), out);
}

/// Dark theme: the user's choice (settings, menu), else the Windows app theme.
pub fn dark_theme(dir: &Path) -> bool {
    match pref(dir, "theme").as_deref() {
        Some("dark") => true,
        Some("light") => false,
        _ => system_dark(),
    }
}

#[cfg(windows)]
/// Windows "app mode" is dark (HKCU ...\Themes\Personalize AppsUseLightTheme = 0).
pub fn system_dark() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (key, name) = (w(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w("AppsUseLightTheme"));
    let (mut v, mut n) = (1u32, 4u32);
    // SAFETY: FFI with NUL-terminated strings and a correctly sized DWORD out buffer.
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut v as *mut u32 as *mut _, &mut n) };
    r == 0 && v == 0
}

#[cfg(windows)]
/// Dark or light title bar to match the chrome (Windows 10 2004+; ignored elsewhere).
pub fn title_bar(hwnd: usize, dark: bool) {
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let v: i32 = dark as i32;
    // SAFETY: FFI; the attribute value is a BOOL-sized int.
    unsafe { DwmSetWindowAttribute(hwnd as HWND, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &v as *const i32 as *const _, 4) };
}

#[cfg(windows)]
/// Restore the saved window placement (size, position, maximized). Windows moves a window
/// whose saved rectangle is off every monitor back onto one.
pub fn restore_placement(dir: &Path, hwnd: usize) {
    let Some(v) = pref(dir, "window") else { return };
    let n: Vec<i32> = v.split(' ').filter_map(|s| s.parse().ok()).collect();
    let [show, l, t, r, b] = n[..] else { return };
    if r - l < 200 || b - t < 150 {
        return;
    }
    let p = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        showCmd: if show == SW_SHOWMAXIMIZED { SW_SHOWMAXIMIZED as u32 } else { SW_SHOWNORMAL as u32 },
        rcNormalPosition: RECT { left: l, top: t, right: r, bottom: b },
        ..Default::default()
    };
    // SAFETY: FFI with a fully initialised WINDOWPLACEMENT.
    unsafe { SetWindowPlacement(hwnd as HWND, &p) };
}

/// The window goes at once when it is closed; the session save runs behind it.
#[cfg(windows)]
pub fn hide(hwnd: usize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetPropW, SW_HIDE, ShowWindow};
    let ending: Vec<u16> = "sarko.ending\0".encode_utf16().collect();
    // SAFETY: plain Win32 calls on our own window.
    unsafe {
        // Windows shutting down (vendor/minifb): a hidden process would not be waited for.
        if GetPropW(hwnd as HWND, ending.as_ptr()).is_null() {
            ShowWindow(hwnd as HWND, SW_HIDE);
        }
    }
}

#[cfg(windows)]
pub fn save_placement(dir: &Path, hwnd: usize) {
    let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    // SAFETY: FFI with a correctly sized out struct.
    if unsafe { GetWindowPlacement(hwnd as HWND, &mut p) } == 0 {
        return;
    }
    let show = if p.showCmd == SW_SHOWMINIMIZED as u32 { SW_SHOWNORMAL as u32 } else { p.showCmd };
    let r = p.rcNormalPosition;
    set_pref(dir, "window", &format!("{show} {} {} {} {}", r.left, r.top, r.right, r.bottom));
}

// Elsewhere: no app theme, title bar or saved placement yet (tasks/platform-ports.md Phase 3).
#[cfg(not(windows))]
mod other {
    pub fn wait_input(ms: u32) {
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    }
    pub fn wait_keys(ms: u32) {
        wait_input(ms);
    }
    pub fn minimized(_hwnd: usize) -> bool {
        false
    }
    pub fn wake_window() {}
    pub fn wake_keys() {}
    pub fn system_dark() -> bool {
        false
    }
    pub fn title_bar(_hwnd: usize, _dark: bool) {}
    pub fn restore_placement(_dir: &std::path::Path, _hwnd: usize) {}
    pub fn save_placement(_dir: &std::path::Path, _hwnd: usize) {}
    pub fn hide(_hwnd: usize) {}
}
#[cfg(not(windows))]
pub use other::*;
