//! Frameless window: the Windows caption is removed and the tab strip row is the title bar
//! (tasks/chrome-ui.md). The window keeps WS_OVERLAPPEDWINDOW, so DWM still draws the shadow,
//! the rounded corners and the resize borders on the left, right and bottom; only the caption
//! goes (WM_NCCALCSIZE). WM_NCHITTEST then tells Windows what each point of the top row is:
//! the top resize band, the caption (empty strip: drag, double-click to maximize, Aero snap,
//! system menu) and the min/max/close buttons the chrome draws (HTMAXBUTTON gives the
//! Windows 11 snap layouts flyout). Everything else stays client area for minifb.
//!
//! The window procedure runs inside minifb's message pump and cannot reach `App`: the chrome
//! publishes the caption geometry (device px) to atomics after each rebuild (`publish`) and
//! reads the button hover state back (`hover`). No allocation happens here, so it is safe
//! whatever arena the thread is in when Windows calls it.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU8, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Window buttons (CSS px): three per row, the full row height.
pub const BUTTON_W: f32 = 46.0;
/// Tab strip row height (CSS px): the title bar.
pub const ROW_H: f32 = 38.0;
/// Free caption kept right of the new-tab button even with many tabs (CSS px).
pub const MIN_DRAG: f32 = 32.0;

/// The browser window, frameless or not.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// The browser window once frameless.
static HWND_: AtomicIsize = AtomicIsize::new(0);
static ORIG: AtomicIsize = AtomicIsize::new(0);
/// Caption geometry in client device px: row height, [drag x0, buttons x0), tab top.
static ROW: AtomicI32 = AtomicI32::new(0);
static DRAG_X0: AtomicI32 = AtomicI32::new(0);
static BUTTONS_X0: AtomicI32 = AtomicI32::new(i32::MAX);
static BUTTON: AtomicI32 = AtomicI32::new(1);
static TAB_TOP: AtomicI32 = AtomicI32::new(0);
/// A popup covers the top row: no caption while it is open.
static POPUP: AtomicBool = AtomicBool::new(false);
/// Window button under the pointer: 0 none, 1 minimize, 2 maximize, 3 close; +4 while pressed.
static HOVER: AtomicU8 = AtomicU8::new(0);
static CHANGED: AtomicBool = AtomicBool::new(false);

/// True once `install` made this window frameless (the chrome then draws window buttons).
pub fn active() -> bool {
    HWND_.load(Relaxed) != 0
}

/// The browser window handle (0 before `install` or without a window).
pub fn window() -> usize {
    WINDOW.load(Relaxed) as usize
}

pub fn maximized() -> bool {
    let h = HWND_.load(Relaxed);
    // SAFETY: plain FFI query on our own window handle.
    h != 0 && unsafe { IsZoomed(h as HWND) } != 0
}

/// Hovered (1 min, 2 max, 3 close) and pressed window button.
pub fn hover() -> (u8, bool) {
    let v = HOVER.load(Relaxed);
    (v & 3, v & 4 != 0)
}

/// The button hover changed since the last call (the chrome repaints).
pub fn take_changed() -> bool {
    CHANGED.swap(false, Relaxed)
}

/// Publish the caption geometry (CSS px, converted with `scale`): the interactive strip ends at
/// `tabs_end`, tabs start `tab_top` below the window top. `popup`: a menu overlaps the row.
pub fn publish(scale: f32, width_css: f32, tabs_end: f32, tab_top: f32, popup: bool) {
    let d = |v: f32| (v * scale).round() as i32;
    ROW.store(d(ROW_H), Relaxed);
    DRAG_X0.store(d(tabs_end), Relaxed);
    BUTTONS_X0.store(d(width_css - 3.0 * BUTTON_W), Relaxed);
    BUTTON.store(d(BUTTON_W).max(1), Relaxed);
    TAB_TOP.store(d(tab_top), Relaxed);
    POPUP.store(popup, Relaxed);
}

/// Make the window frameless (call once, right after creating it). `SARKO_FRAME=native` keeps
/// the Windows caption.
pub fn install(hwnd: usize) {
    WINDOW.store(hwnd as isize, Relaxed);
    if hwnd == 0 || std::env::var("SARKO_FRAME").as_deref() == Ok("native") {
        return;
    }
    let h = hwnd as HWND;
    // SAFETY: subclassing our own window on its thread; `proc_` forwards everything it does not
    // handle to the original procedure stored first.
    unsafe {
        ORIG.store(GetWindowLongPtrW(h, GWLP_WNDPROC), Relaxed);
        HWND_.store(hwnd as isize, Relaxed);
        SetWindowLongPtrW(h, GWLP_WNDPROC, proc_ as *const () as isize);
        // Windows 11 rounds the corners of captioned windows only by default: ask explicitly.
        use windows_sys::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
        let round = DWMWCP_ROUND;
        DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &round as *const i32 as *const _, 4);
        // Recompute the frame now (WM_NCCALCSIZE).
        SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        // The client grew by the caption but the window did not resize, so no WM_SIZE came:
        // without one minifb (and the swapchain) keep the old height and the frame is
        // stretched vertically (measured: 1px lines went grey at 100%).
        let mut r = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
        GetClientRect(h, &mut r);
        SendMessageW(h, WM_SIZE, SIZE_RESTORED as WPARAM, ((r.bottom as u32 & 0xffff) << 16 | (r.right as u32 & 0xffff)) as LPARAM);
    }
}

/// Resize border thickness (device px) of a captioned window at this DPI.
fn border(h: HWND) -> i32 {
    // SAFETY: plain FFI queries.
    unsafe {
        let dpi = GetDpiForWindow(h);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// What a client point of the top row is (HT* code), or HTCLIENT.
fn hit(h: HWND, x: i32, y: i32) -> u32 {
    let b = border(h);
    if !maximized() && y < b / 2 {
        // The top resize band (the caption took the real one).
        let mut r = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: plain FFI on our window with a valid out pointer.
        unsafe { GetClientRect(h, &mut r) };
        return if x < b { HTTOPLEFT } else if x >= r.right - b { HTTOPRIGHT } else { HTTOP };
    }
    let row = ROW.load(Relaxed);
    if y >= row || POPUP.load(Relaxed) {
        return HTCLIENT;
    }
    let bx = BUTTONS_X0.load(Relaxed);
    if x >= bx {
        return [HTMINBUTTON, HTMAXBUTTON, HTCLOSE][((x - bx) / BUTTON.load(Relaxed)).clamp(0, 2) as usize];
    }
    if x >= DRAG_X0.load(Relaxed) || y < TAB_TOP.load(Relaxed) { HTCAPTION } else { HTCLIENT }
}

fn set_hover(v: u8) {
    if HOVER.swap(v, Relaxed) != v {
        CHANGED.store(true, Relaxed);
    }
}

fn button_of(ht: usize) -> u8 {
    match ht as u32 {
        HTMINBUTTON => 1,
        HTMAXBUTTON => 2,
        HTCLOSE => 3,
        _ => 0,
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: ORIG holds the window procedure minifb registered, stored before subclassing.
    let orig: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(ORIG.load(Relaxed)) };
    let def = || unsafe { CallWindowProcW(orig, h, msg, wp, lp) };
    match msg {
        WM_NCCALCSIZE if wp != 0 => {
            // SAFETY: with wParam TRUE, lParam points to an NCCALCSIZE_PARAMS (Win32 contract).
            let p = lp as *mut NCCALCSIZE_PARAMS;
            let top = unsafe { (*p).rgrc[0].top };
            let r = def(); // left, right and bottom borders as usual
            // No caption: the client starts at the window top; a maximized window hangs its
            // border off the screen, so keep that much out of the client.
            unsafe { (*p).rgrc[0].top = top + if maximized() { border(h) } else { 0 } };
            r
        }
        WM_NCHITTEST => {
            let r = def();
            if r as u32 != HTCLIENT {
                return r; // side and bottom resize borders
            }
            let mut pt = POINT { x: (lp & 0xffff) as i16 as i32, y: ((lp >> 16) & 0xffff) as i16 as i32 };
            // SAFETY: plain FFI on our window.
            unsafe { ScreenToClient(h, &mut pt) };
            hit(h, pt.x, pt.y) as LRESULT
        }
        WM_NCMOUSEMOVE => {
            let b = button_of(wp);
            let pressed = HOVER.load(Relaxed) & 4 != 0 && b == HOVER.load(Relaxed) & 3;
            set_hover(b | if pressed { 4 } else { 0 });
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: h, dwHoverTime: 0 };
            // SAFETY: plain FFI with a correctly sized struct.
            unsafe { TrackMouseEvent(&mut t) };
            if b != 0 { 0 } else { def() }
        }
        WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
            set_hover(0);
            def()
        }
        // Our buttons: no classic button painting, the action on release over the same button.
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if button_of(wp) != 0 => {
            set_hover(button_of(wp) | 4);
            0
        }
        WM_NCLBUTTONUP if button_of(wp) != 0 => {
            let (b, was) = (button_of(wp), HOVER.load(Relaxed));
            set_hover(b);
            if was == b | 4 {
                let cmd = match b {
                    1 => SC_MINIMIZE,
                    2 if maximized() => SC_RESTORE,
                    2 => SC_MAXIMIZE,
                    _ => SC_CLOSE,
                };
                // SAFETY: plain FFI on our window.
                unsafe { PostMessageW(h, WM_SYSCOMMAND, cmd as WPARAM, 0) };
            }
            0
        }
        WM_NCRBUTTONDOWN | WM_NCRBUTTONUP if button_of(wp) != 0 => 0,
        _ => def(),
    }
}
