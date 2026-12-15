//! The system clipboard (Win32 CF_UNICODETEXT), or an in-memory one for tests and other
//! platforms. Process-wide, on the system heap: callers inside a tab arena go through
//! `arena::outside`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

static CLIP_OWNER: AtomicUsize = AtomicUsize::new(0);
pub(super) static FAKE_CLIP: Mutex<Option<String>> = Mutex::new(None);
static FAKE_CLIP_ON: AtomicBool = AtomicBool::new(false);

/// Window that owns clipboard writes (Win32 needs one for SetClipboardData).
pub fn set_clipboard_owner(hwnd: usize) {
    CLIP_OWNER.store(hwnd, Relaxed);
}

/// Tests: keep the clipboard in memory instead of touching the user's.
pub fn use_fake_clipboard() {
    FAKE_CLIP_ON.store(true, Relaxed);
}

/// Process mode: the content process has no clipboard of its own; its broker's is used
/// (Some(text) writes, None reads). Set once at start, outside arenas.
type Remote = Box<dyn Fn(Option<&str>) -> Option<String> + Send + Sync>;
static REMOTE: std::sync::OnceLock<Remote> = std::sync::OnceLock::new();

pub fn set_clipboard_remote(f: Remote) {
    let _ = REMOTE.set(f);
}

// ponytail: off Windows the clipboard is in-process only; X11/Wayland selections come with a
// native window layer (tasks/linux-port.md).
pub fn clip_set(s: &str) {
    if let Some(r) = REMOTE.get() {
        r(Some(s));
        return;
    }
    if FAKE_CLIP_ON.load(Relaxed) || cfg!(not(windows)) {
        *FAKE_CLIP.lock().unwrap() = Some(s.to_owned());
        return;
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::DataExchange::*;
        use windows_sys::Win32::System::Memory::*;
        let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
        if OpenClipboard(CLIP_OWNER.load(Relaxed) as _) == 0 {
            return;
        }
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
        if !h.is_null() {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                GlobalUnlock(h);
                SetClipboardData(13, h); // CF_UNICODETEXT; the system owns h from here
            }
        }
        CloseClipboard();
    }
}

pub fn clip_get() -> Option<String> {
    if let Some(r) = REMOTE.get() {
        return r(None);
    }
    if FAKE_CLIP_ON.load(Relaxed) || cfg!(not(windows)) {
        return FAKE_CLIP.lock().unwrap().clone();
    }
    win_clip_get()
}

#[cfg(not(windows))]
fn win_clip_get() -> Option<String> {
    None
}

#[cfg(windows)]
fn win_clip_get() -> Option<String> {
    unsafe {
        use windows_sys::Win32::System::DataExchange::*;
        use windows_sys::Win32::System::Memory::*;
        if OpenClipboard(CLIP_OWNER.load(Relaxed) as _) == 0 {
            return None;
        }
        let mut out = None;
        let h = GetClipboardData(13);
        if !h.is_null() {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut n = 0;
                while *p.add(n) != 0 {
                    n += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)).replace("\r\n", "\n"));
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}
