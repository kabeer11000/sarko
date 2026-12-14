//! Headless presentation of embedded views (Linux until a native layer exists; same API as
//! win.rs). A "window" is an id: views render, keep their last frame and take input sent
//! through the protocol, but nothing reaches a screen. Offscreen views (`target:
//! "shared_memory"`, frames.rs) are the way to show pages from an embedder here.
// ponytail: no X11/Wayland child windows (XEmbed-style parenting); add when an embedder needs it.

use super::protocol::Rect;
use crate::input::CursorIcon;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Condvar, Mutex};

pub type Hwnd = isize;
pub use super::Input;

static NEXT: AtomicIsize = AtomicIsize::new(0x1000);
static WINDOWS: Mutex<Vec<Hwnd>> = Mutex::new(Vec::new());
static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn new_window() -> Hwnd {
    let h = NEXT.fetch_add(1, Ordering::Relaxed);
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).push(h);
    h
}

pub fn dpi_aware() {}

/// `SARKO_SCALE`, else 1.
pub fn dpi_scale(_hwnd: Hwnd) -> f64 {
    std::env::var("SARKO_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|s| *s > 0.0).unwrap_or(1.0)
}

pub fn is_window(hwnd: Hwnd) -> bool {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).contains(&hwnd)
}

pub fn create_child(parent: Hwnd, _r: Rect, _visible: bool) -> Result<Hwnd, String> {
    if !is_window(parent) {
        return Err(format!("parent_hwnd {parent:#x} is not a window (headless host: use a sarko-host --test-parent id or target shared_memory)"));
    }
    Ok(new_window())
}

pub fn set_rect(_hwnd: Hwnd, _r: Rect) {}
pub fn set_visible(_hwnd: Hwnd, _visible: bool) {}
pub fn focus(_hwnd: Hwnd) {}

pub fn destroy(hwnd: Hwnd) {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).retain(|&h| h != hwnd);
}

pub fn present(_hwnd: Hwnd, _w: u32, _h: u32, _px: Vec<u32>) {}
pub fn forget_frame(_hwnd: Hwnd) {}
pub fn set_cursor(_hwnd: Hwnd, _c: CursorIcon) {}

/// No OS input: events arrive through the protocol.
pub fn take_input() -> Vec<Input> {
    Vec::new()
}

pub fn pump() -> bool {
    true
}

/// Sleep until `wake` or `ms` pass.
pub fn wait(ms: u32) {
    let (m, c) = &WAKE;
    let g = m.lock().unwrap_or_else(|e| e.into_inner());
    let (mut g, _) = c.wait_timeout_while(g, std::time::Duration::from_millis(ms as u64), |woken| !*woken).unwrap_or_else(|e| e.into_inner());
    *g = false;
}

pub fn thread_id() -> u32 {
    0
}

pub fn wake(_thread: u32) {
    let (m, c) = &WAKE;
    *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
    c.notify_all();
}

/// A stand-in embedder window: an id other views can be children of.
pub fn create_test_parent(_w: i32, _h: i32, _show: bool) -> Hwnd {
    new_window()
}
