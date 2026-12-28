//! Windows: the browser window on its own thread. It creates the minifb window, pumps its
//! messages (OLE drop target, frame subclass and cursor live there) and queues input; the engine
//! loop keeps `Window`, a proxy with minifb's method names, and takes the queue at `update()`.
//! The window thread never waits for the engine, so the window answers while a page blocks.
//! A wheel turn that the render thread can scroll alone goes to it at once (src/offthread.rs);
//! the engine gets the same distance on its next turn.
//!
//! The thread runs no page code and enters no arena. Other platforms use minifb directly on the
//! main thread (macOS windows must stay there).
//!
//! `SARKO_UI_SCROLL_TEST=<s>[,<notch>[,keys|bar]]` (measurements): 3 s after start, post wheel
//! messages (Down/Up arrow presses; a drag of the scroll thumb) to our own window for `s`
//! seconds, then log the present intervals. No desktop input.

use blitz_arena::chrome::win::{wake_keys, wake_window};
use blitz_arena::blocked::{self, Input};
use blitz_arena::dnd::Out;
use blitz_arena::offthread;
use minifb::{CursorStyle, InputCallback, Key, MouseButton, MouseMode, WindowOptions};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use wgpu::rwh::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowHandle, WindowsDisplayHandle};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const BUTTONS: [MouseButton; 5] = [MouseButton::Left, MouseButton::Middle, MouseButton::Right, MouseButton::Back, MouseButton::Forward];

type Task = Box<dyn FnOnce(&mut minifb::Window) + Send>;

/// With the input's number (src/press.rs).
enum Ev {
    Char(u32, u64),
    Key(Key, bool, u64),
}

impl Ev {
    fn number(&self) -> u64 {
        match *self {
            Ev::Char(_, n) | Ev::Key(_, _, n) => n,
        }
    }
}

#[derive(Default)]
struct State {
    open: bool,
    active: bool,
    size: (usize, usize),
    buttons: [bool; 5],
    /// Button changes not yet seen by the engine, with the pointer where each happened (client
    /// device px): a click made while the engine was busy is not lost. With the press number
    /// of src/press.rs (0: none).
    clicks: VecDeque<((f32, f32), [bool; 5], u64)>,
    wheel: f32,
    keys: Vec<Ev>,
    /// The turns in `wheel`: since when they wait, and where the last was (client device px).
    wheel_since: Option<Instant>,
    wheel_at: (f32, f32),
    /// The engine let a turn wait too long and has not run since: no more waiting.
    stuck: bool,
    /// Scrolling keys waiting for the engine: since when, and how far each goes.
    steps: Vec<(Instant, u32, offthread::Step)>,
    /// The pressed left button is on the scrollbar, and the engine does not hear of it.
    bar: bool,
}

struct Shared {
    state: Mutex<State>,
    tasks: Mutex<Vec<Task>>,
    quit: AtomicBool,
    thread: u32,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run(&self, task: impl FnOnce(&mut minifb::Window) + Send + 'static) {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(task));
        self.wake();
    }

    fn wake(&self) {
        // SAFETY: posting a message to a thread id; a dead thread fails harmlessly.
        unsafe { PostThreadMessageW(self.thread, WM_APP, 0, 0) };
    }
}

/// For drags out of the window (DoDragDrop must run on the thread that has the mouse).
static DRAG: OnceLock<Arc<Shared>> = OnceLock::new();

fn drag_out(out: &Out) -> u8 {
    let Some(shared) = DRAG.get() else { return 0 };
    let (tx, rx) = std::sync::mpsc::channel();
    let out = out.clone();
    shared.run(move |_| {
        let _ = tx.send(blitz_arena::dnd::os::drag_out(&out));
    });
    rx.recv().unwrap_or(0)
}

/// With whether Ctrl, Shift and Alt are down.
struct Sink(Arc<Shared>, bool, bool, bool);

impl InputCallback for Sink {
    fn add_char(&mut self, c: u32) {
        let n = blitz_arena::press::next();
        self.0.state().keys.push(Ev::Char(c, n));
        if let Some(c) = char::from_u32(c).filter(|c| !c.is_control() && !self.1) {
            blocked::input(n, Input::Char(c));
        }
        wake_keys();
    }
    fn set_key_state(&mut self, key: Key, down: bool) {
        let n = blitz_arena::press::next();
        let mut s = self.0.state();
        s.keys.push(Ev::Key(key, down, n));
        match key {
            Key::LeftShift | Key::RightShift => self.2 = down,
            Key::LeftAlt | Key::RightAlt => self.3 = down,
            _ => {}
        }
        if down && !self.1 && !self.3 && s.steps.len() < 64 {
            use offthread::Step;
            let step = match key {
                Key::Up => Some(Step::Line(-1.0)),
                Key::Down => Some(Step::Line(1.0)),
                Key::PageUp => Some(Step::Page(-1.0)),
                Key::PageDown => Some(Step::Page(1.0)),
                Key::Space => Some(Step::Page(if self.2 { -1.0 } else { 1.0 })),
                Key::Home => Some(Step::End(-1.0)),
                Key::End => Some(Step::End(1.0)),
                _ => None,
            };
            if let Some(step) = step {
                s.steps.push((Instant::now(), key as u32, step));
            }
        }
        drop(s);
        match key {
            Key::LeftCtrl | Key::RightCtrl => self.1 = down,
            Key::Backspace if down => blocked::input(n, Input::Backspace),
            Key::L if down && self.1 => blocked::input(n, Input::Focus),
            _ => {}
        }
        wake_keys();
    }
}

/// The engine thread's side.
pub struct Window {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    hwnd: usize,
    hinstance: isize,
    callback: Option<Box<dyn InputCallback>>,
    down: HashSet<Key>,
    mouse: (f32, f32),
    buttons: [bool; 5],
    wheel: f32,
    fps: usize,
    updated: Instant,
}

impl Window {
    /// Start the window thread: it creates the window, runs `setup` on it, then pumps.
    pub fn open(title: &str, w: usize, h: usize, opts: WindowOptions, setup: impl FnOnce(&mut minifb::Window) + Send + 'static) -> Option<Window> {
        let (title, (tx, rx)) = (title.to_string(), std::sync::mpsc::channel());
        let thread = std::thread::Builder::new()
            .name("sarko-ui".into())
            .spawn(move || {
                let Ok(mut window) = minifb::Window::new(&title, w, h, opts) else { return };
                let hwnd = window.get_window_handle() as usize;
                let hinstance = match window.window_handle().map(|h| h.as_raw()) {
                    Ok(RawWindowHandle::Win32(h)) => h.hinstance.map_or(0, |i| i.get()),
                    _ => 0,
                };
                // SAFETY: returns this thread's id.
                let shared = Arc::new(Shared { state: Mutex::default(), tasks: Mutex::default(), quit: AtomicBool::new(false), thread: unsafe { GetCurrentThreadId() } });
                setup(&mut window);
                window.set_input_callback(Box::new(Sink(shared.clone(), false, false, false)));
                let _ = DRAG.set(shared.clone());
                let _ = blitz_arena::dnd::os::VIA_WINDOW_THREAD.set(drag_out);
                publish(&window, &shared, None);
                if tx.send((shared.clone(), hwnd, hinstance)).is_ok() {
                    pump(window, &shared);
                }
                shared.state().open = false;
                wake_window();
            })
            .ok()?;
        let (shared, hwnd, hinstance) = rx.recv().ok()?;
        Some(Window { shared, thread: Some(thread), hwnd, hinstance, callback: None, down: HashSet::new(), mouse: (-1.0, -1.0), buttons: [false; 5], wheel: 0.0, fps: 0, updated: Instant::now() })
    }

    pub fn is_open(&self) -> bool {
        self.shared.state().open
    }

    pub fn is_active(&self) -> bool {
        self.shared.state().active
    }

    pub fn get_size(&self) -> (usize, usize) {
        self.shared.state().size
    }

    pub fn get_window_handle(&self) -> *mut std::ffi::c_void {
        self.hwnd as *mut _
    }

    pub fn get_mouse_pos(&self, mode: MouseMode) -> Option<(f32, f32)> {
        let ((x, y), (w, h)) = (self.mouse, self.get_size());
        let (w, h) = (w as f32, h as f32);
        match mode {
            MouseMode::Pass => Some((x, y)),
            MouseMode::Clamp => Some((x.clamp(0.0, w - 1.0), y.clamp(0.0, h - 1.0))),
            MouseMode::Discard => (x >= 0.0 && y >= 0.0 && x < w && y < h).then_some((x, y)),
        }
    }

    pub fn get_mouse_down(&self, button: MouseButton) -> bool {
        BUTTONS.iter().position(|b| *b == button).is_some_and(|i| self.buttons[i])
    }

    pub fn get_scroll_wheel(&self) -> Option<(f32, f32)> {
        (self.wheel != 0.0).then_some((0.0, self.wheel))
    }

    pub fn is_key_down(&self, key: Key) -> bool {
        self.down.contains(&key)
    }

    pub fn set_input_callback(&mut self, callback: Box<dyn InputCallback>) {
        self.callback = Some(callback);
    }

    pub fn set_cursor_style(&mut self, cursor: CursorStyle) {
        self.shared.run(move |w| w.set_cursor_style(cursor));
    }

    pub fn set_title(&mut self, title: &str) {
        let title = title.to_string();
        self.shared.run(move |w| w.set_title(&title));
    }

    pub fn set_target_fps(&mut self, fps: usize) {
        self.fps = fps;
    }

    pub fn sarko_forget_buffer(&mut self) {
        self.shared.run(|w| {
            w.sarko_set_buffer(&[], 0, 0);
            FRAME.with(|f| f.borrow_mut().clear());
        });
    }

    /// Take the input queued since the last call.
    pub fn update(&mut self) {
        // minifb's limiter: this thread's frame pacing while `fps` is set.
        if self.fps > 0 {
            std::thread::sleep(Duration::from_secs_f64(1.0 / self.fps as f64).saturating_sub(self.updated.elapsed()));
        }
        self.updated = Instant::now();
        // This thread still owns hidden windows (COM) whose messages must be dispatched.
        // SAFETY: plain message loop over this thread's queue.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let (keys, click, buttons, more) = {
            let mut s = self.shared.state();
            self.wheel = std::mem::take(&mut s.wheel);
            (s.wheel_since, s.stuck) = (None, false);
            s.steps.clear();
            let click = s.clicks.pop_front();
            // Keys typed after a press that is not executed yet wait a turn: the engine reads
            // keys before buttons, and the press decides where they go.
            let press = click.map(|c| c.2).filter(|&n| n != 0).or_else(|| s.clicks.iter().map(|c| c.2).find(|&n| n != 0));
            let due = s.keys.partition_point(|e| press.is_none_or(|p| e.number() < p));
            let keys: Vec<Ev> = s.keys.drain(..due).collect();
            let more = !s.clicks.is_empty() || !s.keys.is_empty();
            (keys, click, s.buttons, more)
        };
        for ev in keys {
            match ev {
                Ev::Char(c, n) => {
                    blitz_arena::press::take(n);
                    if let Some(cb) = &mut self.callback {
                        cb.add_char(c);
                    }
                }
                Ev::Key(k, down, n) => {
                    blitz_arena::press::take(n);
                    if down {
                        self.down.insert(k);
                    } else {
                        self.down.remove(&k);
                    }
                    if let Some(cb) = &mut self.callback {
                        cb.set_key_state(k, down);
                    }
                }
            }
        }
        match click {
            // One button change a turn, so the loop sees every press and release.
            Some((at, b, press)) => {
                (self.mouse, self.buttons) = (at, b);
                blitz_arena::press::take(press);
            }
            None => (self.mouse, self.buttons) = (cursor(self.hwnd), buttons),
        }
        if more {
            wake_window();
        }
    }

    /// Show a CPU frame (the window thread keeps a copy for WM_PAINT).
    pub fn update_with_buffer(&mut self, px: &[u32], w: usize, h: usize) -> Result<(), ()> {
        let mut copy = std::mem::take(&mut *SPARE.lock().unwrap_or_else(|e| e.into_inner()));
        copy.clear();
        copy.extend_from_slice(&px[..(w * h).min(px.len())]);
        let hwnd = self.hwnd;
        let acked = blitz_arena::press::taken();
        self.shared.run(move |window| {
            FRAME.with(|f| {
                let mut f = f.borrow_mut();
                if copy.len() == w * h {
                    outline(&mut copy, w, h, acked); // a press the engine has not seen yet
                }
                *SPARE.lock().unwrap_or_else(|e| e.into_inner()) = std::mem::replace(&mut *f, copy);
                if f.len() != w * h {
                    // The window must not keep pointing at the buffer just handed back.
                    window.sarko_set_buffer(&[], 0, 0);
                } else {
                    window.sarko_set_buffer(&f, w, h);
                    // SAFETY: our window.
                    unsafe { InvalidateRect(hwnd as HWND, std::ptr::null(), 0) };
                }
            })
        });
        self.update();
        self.is_open().then_some(()).ok_or(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.shared.quit.store(true, Relaxed);
        self.shared.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let mut h = Win32WindowHandle::new(std::num::NonZeroIsize::new(self.hwnd as isize).ok_or(HandleError::Unavailable)?);
        h.hinstance = std::num::NonZeroIsize::new(self.hinstance);
        // SAFETY: the window lives as long as `self` (the window thread is joined in drop).
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(h)) })
    }
}

impl HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: the Windows display handle carries nothing.
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new())) })
    }
}

thread_local! {
    /// Window thread: the CPU frame WM_PAINT blits.
    static FRAME: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The pointer in client device px.
fn cursor(hwnd: usize) -> (f32, f32) {
    // The scroll test's pointer: the real one is not over an off-screen window.
    // Read once: this runs every loop turn (the lookup was 4% of a playing video's main thread).
    static SCROLL_TEST: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("SARKO_UI_SCROLL_TEST").is_some());
    if *SCROLL_TEST {
        return (300.0, 400.0);
    }
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: plain queries with a valid out pointer.
    unsafe {
        if GetCursorPos(&mut p) == 0 {
            return (-1.0, -1.0);
        }
        ScreenToClient(hwnd as HWND, &mut p);
    }
    (p.x as f32, p.y as f32)
}

/// Draw the outline of a press newer than `acked` into a CPU frame.
fn outline(px: &mut [u32], w: usize, h: usize, acked: u64) {
    let Some((_, strips, rgb)) = blitz_arena::press::outline(acked) else { return };
    for (x, y, sw, sh) in strips {
        for row in (y as usize).min(h)..((y + sh) as usize).min(h) {
            px[row * w + (x as usize).min(w)..row * w + ((x + sw) as usize).min(w)].fill(rgb);
        }
    }
}

/// The CPU frame shown before the current one, reused for the next copy: a fresh frame-sized
/// allocation faults in every page (1.1 ms against 0.3 ms at 1080p).
static SPARE: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// CPU renderer (no render thread): the press is drawn into the frame WM_PAINT blits (in
/// place: the window keeps the same buffer).
fn cpu_outline(window: &minifb::Window) {
    FRAME.with(|f| {
        let mut f = f.borrow_mut();
        let (w, h) = window.get_size();
        // Empty while the GPU renderer presents. A frame of another size is being replaced.
        if f.len() != w * h || f.is_empty() {
            return;
        }
        outline(&mut f, w, h, blitz_arena::press::taken());
        // SAFETY: our window.
        unsafe { InvalidateRect(window.get_window_handle() as HWND, std::ptr::null(), 0) };
        log::info!(target: "ui", "press outlined in the CPU frame");
    })
}

/// Copy the window's state for the engine, waking it if something changed.
fn publish(window: &minifb::Window, shared: &Shared, at: Option<(f32, f32)>) {
    let (open, active, size) = (window.is_open(), window.is_active(), window.get_size());
    let buttons = BUTTONS.map(|b| window.get_mouse_down(b));
    let mut s = shared.state();
    let mut changed = (s.open, s.active, s.size) != (open, active, size);
    (s.open, s.active, s.size) = (open, active, size);
    let mut buttons = buttons;
    if buttons[0] && !s.buttons[0] && !s.bar {
        let at = at.unwrap_or_else(|| cursor(window.get_window_handle() as usize));
        s.bar = offthread::bar_down(at.0, at.1);
        changed |= s.bar; // the thumb is drawn as held
    }
    if s.bar {
        if buttons[0] {
            buttons[0] = false;
        } else {
            (s.bar, changed) = (false, true);
            offthread::bar_up();
        }
    }
    if s.buttons != buttons {
        s.buttons = buttons;
        // Where the button message says, else where the pointer is now.
        let at = at.unwrap_or_else(|| cursor(window.get_window_handle() as usize));
        if s.clicks.len() < 64 {
            let (mut press, mut hit) = (0, false);
            if buttons[0] && !s.clicks.back().is_some_and(|c| c.1[0]) {
                press = blitz_arena::press::down(at.0, at.1);
                hit = press != 0;
                if press == 0 {
                    press = blitz_arena::press::next();
                }
                blocked::input(press, Input::Press(at.0, at.1));
            }
            s.clicks.push_back((at, buttons, press));
            if hit {
                cpu_outline(window);
            }
        }
        changed = true;
    }
    drop(s);
    if changed {
        wake_window();
    }
}

fn pump(mut window: minifb::Window, shared: &Shared) {
    let mut test = ScrollTest::from_env(window.get_window_handle() as usize);
    let mut click = ClickTest::from_env();
    while !shared.quit.load(Relaxed) {
        let tasks = std::mem::take(&mut *shared.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        for task in tasks {
            task(&mut window);
        }
        let hwnd = window.get_window_handle() as usize;
        let wait = test.as_mut().map_or(u32::MAX, ScrollTest::tick).min(click.as_mut().map_or(u32::MAX, |c| c.tick(hwnd))).min(overdue(shared)).min(overdue_keys(shared));
        // SAFETY: a standard message loop on the thread that owns the window.
        unsafe {
            // QS_ALLINPUT includes sent messages (resize, close), delivered during the wait.
            MsgWaitForMultipleObjectsEx(0, std::ptr::null(), wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                if msg.message == WM_MOUSEWHEEL {
                    wheel(&mut window, shared, &msg);
                }
                // Client mouse messages carry the pointer in client device px.
                let at = (WM_MOUSEFIRST..=WM_XBUTTONDBLCLK).contains(&msg.message) && msg.message != WM_MOUSEWHEEL;
                let at = at.then(|| ((msg.lParam & 0xffff) as i16 as f32, ((msg.lParam >> 16) & 0xffff) as i16 as f32));
                if let Some((x, y)) = at {
                    offthread::bar_move(y);
                    blocked::pointer(x, y);
                }
                publish(&window, shared, at);
                // Scripts give way to a press or key at once, GC to any input.
                if matches!(msg.message, WM_MOUSEFIRST..=WM_XBUTTONDBLCLK | WM_KEYFIRST..=WM_KEYLAST) {
                    blitz_arena::loading::input(!matches!(msg.message, WM_MOUSEMOVE | WM_KEYUP | WM_SYSKEYUP));
                }
                // Any input ends the engine's idle wait (hover, window buttons).
                if !matches!(msg.message, WM_NULL | WM_APP | WM_PAINT) {
                    wake_window();
                }
            }
        }
        publish(&window, shared, None);
    }
}

/// One wheel message: scrolled by the render thread where it can be, else the engine's.
fn wheel(window: &mut minifb::Window, shared: &Shared, msg: &MSG) {
    let units = window.sarko_take_scroll();
    if units == 0.0 {
        return;
    }
    let mut p = POINT { x: (msg.lParam & 0xffff) as i16 as i32, y: ((msg.lParam >> 16) & 0xffff) as i16 as i32 };
    // SAFETY: plain query on our window.
    unsafe { ScreenToClient(msg.hwnd, &mut p) };
    // MK_CONTROL: zoom. The engine loop's distance is 6 px a unit (browser.rs).
    let at = (p.x as f32, p.y as f32);
    let zoom = msg.wParam & 8 != 0;
    let mut s = shared.state();
    if zoom {
        s.wheel_since = None;
    }
    if zoom || !offthread::wheel(at.0, at.1, -units as f64 * 6.0, s.stuck) {
        s.wheel += units;
        if !zoom {
            s.wheel_at = at;
            s.wheel_since.get_or_insert_with(Instant::now);
        }
    }
}

/// Turns the engine has not taken within `offthread::WAIT` (a page that may cancel them, or one
/// the render thread cannot scroll): scroll what can be. Returns how long until the next look
/// (ms).
fn overdue(shared: &Shared) -> u32 {
    let mut s = shared.state();
    let Some(since) = s.wheel_since else { return u32::MAX };
    let left = offthread::WAIT.saturating_sub(since.elapsed());
    if !left.is_zero() {
        return left.as_millis() as u32 + 1;
    }
    s.wheel_since = None;
    offthread::stalled();
    if offthread::wheel(s.wheel_at.0, s.wheel_at.1, -s.wheel as f64 * 6.0, true) {
        (s.wheel, s.stuck) = (0.0, true);
    } else {
        offthread::refused(offthread::refusal(s.wheel_at.0, s.wheel_at.1));
    }
    u32::MAX
}

/// Scrolling keys the engine has not taken within `offthread::WAIT`.
fn overdue_keys(shared: &Shared) -> u32 {
    let mut s = shared.state();
    let Some(&(since, ..)) = s.steps.first() else { return u32::MAX };
    let left = offthread::WAIT.saturating_sub(since.elapsed());
    if !s.stuck && !left.is_zero() {
        return left.as_millis() as u32 + 1;
    }
    offthread::stalled();
    for (_, code, step) in std::mem::take(&mut s.steps) {
        if offthread::key(code, step) {
            s.stuck = true;
        }
    }
    u32::MAX
}

/// SARKO_UI_SCROLL_TEST (module doc).
struct ScrollTest {
    hwnd: usize,
    start: Instant,
    next: Instant,
    end: Instant,
    notch: i16,
    since_us: u64,
    what: What,
}

#[derive(Clone, Copy)]
enum What {
    Wheel,
    Keys,
    /// The held thumb's pointer (client device px).
    Bar(Option<(f32, f32)>),
}

impl ScrollTest {
    fn from_env(hwnd: usize) -> Option<ScrollTest> {
        let v = std::env::var("SARKO_UI_SCROLL_TEST").ok()?;
        let what = match v.rsplit(',').next() {
            Some("keys") => What::Keys,
            Some("bar") => What::Bar(None),
            _ => What::Wheel,
        };
        let mut parts = v.split(',').filter_map(|p| p.parse::<i64>().ok());
        let (secs, notch) = (parts.next()? as u64, parts.next().unwrap_or(40) as i16);
        let start = Instant::now() + Duration::from_secs(3);
        Some(ScrollTest { hwnd, start, next: start, end: start + Duration::from_secs(secs), notch, since_us: 0, what })
    }

    /// Post the wheel messages that are due; how long to wait for the next (ms).
    fn tick(&mut self) -> u32 {
        let now = Instant::now();
        if now >= self.end {
            if self.since_us != 0 {
                if let What::Bar(Some((x, y))) = self.what {
                    // SAFETY: our window.
                    unsafe { PostMessageW(self.hwnd as HWND, WM_LBUTTONUP, 0, point(x, y)) };
                }
                report(std::mem::take(&mut self.since_us));
            }
            return u32::MAX;
        }
        if now >= self.next {
            if self.since_us == 0 {
                self.since_us = blitz_arena::framelog::now_us();
            }
            // A key or a drag step goes about ten times as far as a wheel message; at about the
            // wheel's speed, so a stall stays inside the painted band.
            self.next += Duration::from_millis(match self.what {
                What::Wheel => 16,
                What::Bar(_) => 64,
                What::Keys => 128,
            });
            // Down for 1.5 s, up for 1.5 s.
            let dir = if now.duration_since(self.start).as_millis() / 1500 % 2 == 0 { -1 } else { 1 };
            let hwnd = self.hwnd as HWND;
            match &mut self.what {
                What::Wheel => {
                    let mut p = POINT { x: 300, y: 400 };
                    // SAFETY: our window; lParam of a wheel message is in screen coordinates.
                    unsafe {
                        windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut p);
                        let w = ((dir * self.notch) as u16 as usize) << 16;
                        let l = ((p.y as u16 as u32) << 16 | p.x as u16 as u32) as isize;
                        PostMessageW(hwnd, WM_MOUSEWHEEL, w, l);
                    }
                }
                What::Keys => {
                    // Scan codes (extended) of the Down and Up arrows.
                    let l = (if dir < 0 { 0x150 } else { 0x148 }) << 16;
                    // SAFETY: our window.
                    unsafe {
                        PostMessageW(hwnd, WM_KEYDOWN, 0, l);
                        PostMessageW(hwnd, WM_KEYUP, 0, l);
                    }
                }
                What::Bar(held) => match held {
                    // SAFETY (both): our window.
                    None => {
                        if let Some((x, y)) = offthread::thumb() {
                            *held = Some((x, y));
                            unsafe { PostMessageW(hwnd, WM_LBUTTONDOWN, 1, point(x, y)) };
                        }
                    }
                    Some((x, y)) => {
                        *y -= dir as f32;
                        unsafe { PostMessageW(hwnd, WM_MOUSEMOVE, 1, point(*x, *y)) };
                    }
                },
            }
        }
        self.next.saturating_duration_since(Instant::now()).as_millis() as u32
    }
}

/// `SARKO_UI_CLICK_TEST=<s>,<x>,<y>[;<s>,move,<x>,<y>][;<s>,type,<text>]...`: <s> seconds after
/// start, post a left click or a pointer move at client device point (x, y), or the characters of
/// <text>, to our own window
/// (src/press.rs, src/blocked.rs). No desktop input.
struct ClickTest {
    start: Instant,
    /// Due time (s), then a point (true: click) or text.
    steps: VecDeque<(u64, Result<(bool, isize), String>)>,
}

impl ClickTest {
    fn from_env() -> Option<ClickTest> {
        let v = std::env::var("SARKO_UI_CLICK_TEST").ok()?;
        let steps = v.split(';').filter_map(|step| {
            let (secs, rest) = step.split_once(',')?;
            let what = match rest.strip_prefix("type,") {
                Some(text) => Err(text.to_string()),
                None => {
                    let (click, rest) = rest.strip_prefix("move,").map_or((true, rest), |r| (false, r));
                    let (x, y) = rest.split_once(',')?;
                    Ok((click, ((y.parse::<u16>().ok()? as u32) << 16 | x.parse::<u16>().ok()? as u32) as isize))
                }
            };
            Some((secs.parse().ok()?, what))
        });
        Some(ClickTest { start: Instant::now(), steps: steps.collect() })
    }

    /// Post what is due; how long to wait for the next (ms).
    fn tick(&mut self, hwnd: usize) -> u32 {
        while let Some((secs, _)) = self.steps.front() {
            let due = self.start + Duration::from_secs(*secs);
            let now = Instant::now();
            if now < due {
                return (due - now).as_millis() as u32 + 1;
            }
            let Some((_, what)) = self.steps.pop_front() else { break };
            log::warn!(target: "ui", "click test: posting {what:?}");
            // SAFETY: our window.
            unsafe {
                match what {
                    Ok((false, point)) => {
                        PostMessageW(hwnd as HWND, WM_MOUSEMOVE, 0, point);
                    }
                    Ok((true, point)) => {
                        PostMessageW(hwnd as HWND, WM_LBUTTONDOWN, 1, point);
                        PostMessageW(hwnd as HWND, WM_LBUTTONUP, 0, point);
                    }
                    Err(text) => {
                        for c in text.encode_utf16() {
                            PostMessageW(hwnd as HWND, WM_CHAR, c as usize, 0);
                        }
                    }
                }
            }
        }
        u32::MAX
    }
}

/// lParam of a client mouse message.
fn point(x: f32, y: f32) -> isize {
    ((y as u16 as u32) << 16 | x as u16 as u32) as isize
}

fn report(since_us: u64) {
    let p = blitz_arena::framelog::presents(since_us);
    let mut gaps: Vec<f64> = p.windows(2).map(|w| (w[1] - w[0]) as f64 / 1000.0).collect();
    gaps.sort_by(f64::total_cmp);
    let at = |q: f64| gaps.get(((gaps.len().max(1) - 1) as f64 * q) as usize).copied().unwrap_or(0.0);
    let (alone, frames) = offthread::counts();
    log::warn!(target: "ui", "scroll test: {} presents, interval p50 {:.1} p95 {:.1} p99 {:.1} max {:.1} ms; {alone} wheel turns off the engine thread, {frames} scroll redraws {}", p.len(), at(0.5), at(0.95), at(0.99), at(1.0), offthread::why());
}
