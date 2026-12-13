//! Win32 presentation for embedded views: one WS_CHILD window per view, parented to an HWND
//! the embedder owns (cross-process parenting). The window gets mouse/keyboard input from
//! the OS directly; the window procedure only queues it for the host loop. All calls must be
//! made on the thread that runs `pump` (the host's main thread), outside any arena.

use super::protocol::Rect;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub type Hwnd = isize;

#[derive(Debug)]
pub enum Input {
    Move { hwnd: Hwnd, x: i32, y: i32 },
    Leave { hwnd: Hwnd },
    /// button: 0 left, 1 middle.
    Down { hwnd: Hwnd, x: i32, y: i32, button: u8, ctrl: bool, shift: bool },
    Wheel { hwnd: Hwnd, delta: i32 },
    Key { hwnd: Hwnd, vk: u32, ctrl: bool, shift: bool, alt: bool },
    Destroyed { hwnd: Hwnd },
}

struct Frame {
    w: u32,
    h: u32,
    px: Vec<u32>,
}

thread_local! {
    static FRAMES: RefCell<HashMap<Hwnd, Frame>> = RefCell::new(HashMap::new());
    static INPUT: RefCell<Vec<Input>> = const { RefCell::new(Vec::new()) };
    static HAND: RefCell<HashSet<Hwnd>> = RefCell::new(HashSet::new());
}

const WM_MOUSELEAVE: u32 = 0x02A3; // in windows-sys' Controls module
const VIEW_CLASS: &str = "SarkoView";
const PARENT_CLASS: &str = "SarkoTestParent";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn push(i: Input) {
    INPUT.with(|q| q.borrow_mut().push(i));
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

unsafe extern "system" fn view_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let h = hwnd as Hwnd;
    let (x, y) = ((lp & 0xffff) as i16 as i32, ((lp >> 16) & 0xffff) as i16 as i32);
    match msg {
        WM_PAINT => {
            paint(hwnd);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            unsafe { TrackMouseEvent(&mut t) };
            push(Input::Move { hwnd: h, x, y });
            return 0;
        }
        WM_MOUSELEAVE => push(Input::Leave { hwnd: h }),
        WM_LBUTTONDOWN | WM_MBUTTONDOWN => {
            unsafe { SetFocus(hwnd) };
            let button = if msg == WM_LBUTTONDOWN { 0 } else { 1 };
            push(Input::Down { hwnd: h, x, y, button, ctrl: down(VK_CONTROL), shift: down(VK_SHIFT) });
            return 0;
        }
        WM_MOUSEWHEEL => {
            push(Input::Wheel { hwnd: h, delta: ((wp >> 16) & 0xffff) as i16 as i32 });
            return 0;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let alt = msg == WM_SYSKEYDOWN || down(VK_MENU);
            push(Input::Key { hwnd: h, vk: wp as u32, ctrl: down(VK_CONTROL), shift: down(VK_SHIFT), alt });
            if msg == WM_KEYDOWN {
                return 0;
            }
        }
        WM_SETCURSOR if (lp & 0xffff) as u32 == HTCLIENT => {
            let hand = HAND.with(|s| s.borrow().contains(&h));
            unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), if hand { IDC_HAND } else { IDC_ARROW })) };
            return 1;
        }
        WM_DESTROY => {
            FRAMES.with(|f| f.borrow_mut().remove(&h));
            HAND.with(|s| s.borrow_mut().remove(&h));
            push(Input::Destroyed { hwnd: h });
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut client);
        FRAMES.with(|f| {
            let f = f.borrow();
            let frame = f.get(&(hwnd as Hwnd));
            let covers = frame.is_some_and(|fr| fr.w as i32 >= client.right && fr.h as i32 >= client.bottom);
            if !covers {
                FillRect(hdc, &ps.rcPaint, GetStockObject(WHITE_BRUSH) as HBRUSH);
            }
            if let Some(fr) = frame {
                let mut bmi: BITMAPINFO = std::mem::zeroed();
                bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = fr.w as i32;
                bmi.bmiHeader.biHeight = -(fr.h as i32); // top-down rows
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB;
                SetDIBitsToDevice(hdc, 0, 0, fr.w, fr.h, 0, 0, 0, fr.h, fr.px.as_ptr().cast(), &bmi, DIB_RGB_COLORS);
            }
        });
        EndPaint(hwnd, &ps);
    }
}

fn register_classes() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let arrow = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
        let view = wide(VIEW_CLASS);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(view_proc);
        wc.hInstance = hinst;
        wc.hCursor = arrow;
        wc.lpszClassName = view.as_ptr();
        RegisterClassW(&wc);
        let parent = wide(PARENT_CLASS);
        wc.lpfnWndProc = Some(DefWindowProcW);
        wc.hbrBackground = GetStockObject(GRAY_BRUSH) as HBRUSH;
        wc.lpszClassName = parent.as_ptr();
        RegisterClassW(&wc);
    });
}

/// Physical-pixel coordinates everywhere (Electron is per-monitor DPI aware too).
pub fn dpi_aware() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Device pixels per CSS pixel for a window (its monitor's DPI / 96; hwnd 0: the primary
/// monitor). `SARKO_SCALE` overrides (tests, screenshots). Call after `dpi_aware`.
pub fn dpi_scale(hwnd: Hwnd) -> f64 {
    if let Some(s) = std::env::var("SARKO_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|s| *s > 0.0) {
        return s;
    }
    let dpi = if hwnd == 0 { unsafe { GetDpiForSystem() } } else { unsafe { GetDpiForWindow(hwnd as HWND) } };
    if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 }
}

pub fn is_window(hwnd: Hwnd) -> bool {
    hwnd != 0 && unsafe { IsWindow(hwnd as HWND) } != 0
}

pub fn create_child(parent: Hwnd, r: Rect, visible: bool) -> Result<Hwnd, String> {
    if !is_window(parent) {
        return Err(format!("parent_hwnd {parent:#x} is not a window"));
    }
    register_classes();
    let class = wide(VIEW_CLASS);
    let style = WS_CHILD | WS_CLIPSIBLINGS | if visible { WS_VISIBLE } else { 0 };
    let hwnd = unsafe {
        CreateWindowExW(0, class.as_ptr(), std::ptr::null(), style, r.x, r.y, r.width.max(1), r.height.max(1), parent as HWND, std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null())
    };
    if hwnd.is_null() {
        return Err(format!("CreateWindowExW failed: {}", std::io::Error::last_os_error()));
    }
    set_rect(hwnd as Hwnd, r);
    Ok(hwnd as Hwnd)
}

/// Move/resize and raise above the embedder's own child windows.
pub fn set_rect(hwnd: Hwnd, r: Rect) {
    unsafe { SetWindowPos(hwnd as HWND, HWND_TOP, r.x, r.y, r.width.max(1), r.height.max(1), SWP_NOACTIVATE) };
}

pub fn set_visible(hwnd: Hwnd, visible: bool) {
    unsafe { ShowWindow(hwnd as HWND, if visible { SW_SHOWNA } else { SW_HIDE }) };
}

pub fn focus(hwnd: Hwnd) {
    unsafe { SetFocus(hwnd as HWND) };
}

pub fn destroy(hwnd: Hwnd) {
    if is_window(hwnd) {
        unsafe { DestroyWindow(hwnd as HWND) };
    }
    FRAMES.with(|f| f.borrow_mut().remove(&hwnd));
}

/// The one place pixels reach the screen: hand the window a 0x00RRGGBB frame (w*h, rows
/// top-down). A GPU presenter (render.rs, swapchain on the child HWND) replaces this body.
pub fn present(hwnd: Hwnd, w: u32, h: u32, px: Vec<u32>) {
    FRAMES.with(|f| f.borrow_mut().insert(hwnd, Frame { w, h, px }));
    unsafe { InvalidateRect(hwnd as HWND, std::ptr::null(), 0) };
}

/// Drop the stored frame (hidden views keep no pixels).
pub fn forget_frame(hwnd: Hwnd) {
    FRAMES.with(|f| f.borrow_mut().remove(&hwnd));
    if hwnd != 0 {
        unsafe { InvalidateRect(hwnd as HWND, std::ptr::null(), 0) };
    }
}

pub fn set_hand_cursor(hwnd: Hwnd, hand: bool) {
    HAND.with(|s| {
        let mut s = s.borrow_mut();
        if hand { s.insert(hwnd) } else { s.remove(&hwnd) }
    });
}

pub fn take_input() -> Vec<Input> {
    INPUT.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

/// Dispatch every queued window message. Returns false after WM_QUIT.
pub fn pump() -> bool {
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT {
                return false;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    true
}

/// Sleep until a window/thread message arrives or `ms` pass.
pub fn wait(ms: u32) {
    unsafe { MsgWaitForMultipleObjects(0, std::ptr::null(), 0, ms, QS_ALLINPUT) };
}

pub fn thread_id() -> u32 {
    unsafe { GetCurrentThreadId() }
}

/// Wake a thread blocked in `wait` (called from the stdin reader thread).
pub fn wake(thread: u32) {
    unsafe { PostThreadMessageW(thread, WM_APP, 0, 0) };
}

/// A plain top-level window standing in for an embedder's window (tests). Shown without
/// activation so it never takes focus from the user.
pub fn create_test_parent(w: i32, h: i32, show: bool) -> Hwnd {
    register_classes();
    let class = wide(PARENT_CLASS);
    let title = wide("sarko test embedder");
    unsafe {
        let hwnd = CreateWindowExW(WS_EX_NOACTIVATE, class.as_ptr(), title.as_ptr(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, 40, 40, w, h, std::ptr::null_mut(), std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null());
        if show {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        hwnd as Hwnd
    }
}
