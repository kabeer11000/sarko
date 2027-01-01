//! sarko-blitz: a tabbed browser on the Blitz engine (Stylo + Taffy + Parley + Vello CPU)
//! where every tab lives in its own hibernatable arena. No JavaScript yet.
//!
//!   cargo run -p blitz-arena --bin browser --release [-- url ...]
//!
//! Arena slots: 0 = statics (lazy globals of Stylo/Parley/Vello, initialised once by a
//! throwaway document, never freed or hibernated), 1 = browser chrome (an HTML document,
//! rebuilt on change), 2.. = tabs.

// No console window in release builds (common::attach_console reattaches a terminal's).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]


use blitz_arena::framelog::Cause;
use blitz_arena::chrome::Browser;
use blitz_arena::api::{self, Button, Input, Wheel};
use blitz_arena::arena::{self, Arena};
use blitz_arena::common;
use blitz_arena::chrome::chrome_h;
use blitz_arena::engine::*;
use blitz_arena::input::{CursorIcon, Mods};
use blitz_arena::logging::fault;
use blitz_arena::net;
use minifb::{CursorStyle, Key, MouseButton, MouseMode, WindowOptions};
// Windows: the window has its own thread and this is its proxy (same methods). Elsewhere the
// window stays on the main thread (macOS requires it).
#[cfg(not(windows))]
use minifb::Window;
#[cfg(windows)]
use ui_window::Window;
#[cfg(windows)]
#[path = "browser_parts/ui_window.rs"]
mod ui_window;
use std::time::{Duration, Instant};

// Process per tab checks (--selftest --process; the mode itself: src/remote.rs).
// Headless checks (--selftest, --probe).
#[path = "browser_parts/selftest.rs"]
mod selftest;
#[path = "browser_parts/proc_selftest.rs"]
mod proc_selftest;
#[path = "browser_parts/proc_parity.rs"]
mod proc_parity;
#[path = "browser_parts/proc_gl.rs"]
mod proc_gl;
#[path = "browser_parts/proc_media.rs"]
mod proc_media;
#[path = "browser_parts/proc_compare.rs"]
mod proc_compare;

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

/// Window integration: Win32 (DPI, placement, themed title bar, drops from other apps).
/// Elsewhere minifb's defaults until a native layer exists (tasks/linux-port.md).
#[cfg(windows)]
mod os_win {
    pub use blitz_arena::chrome::win::{dark_theme, hide, restore_placement, save_placement, title_bar, wait_input, wait_keys};
    pub use blitz_arena::dnd::os::register as register_drops;
    pub use blitz_arena::embed::win::{dpi_aware, dpi_scale};
}
#[cfg(not(windows))]
mod os_win {
    use std::path::Path;
    pub fn dark_theme(_: &Path) -> bool {
        false
    }
    pub fn restore_placement(_: &Path, _: usize) {}
    pub fn save_placement(_: &Path, _: usize) {}
    pub fn hide(_: usize) {}
    pub fn title_bar(_: usize, _: bool) {}
    pub fn register_drops(_: usize) {}
    pub fn dpi_aware() {}
    pub fn wait_input(ms: u32) {
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    }
    pub fn wait_keys(ms: u32) {
        wait_input(ms);
    }
    pub fn dpi_scale(_: isize) -> f64 {
        1.0
    }
}

/// A loop turn that painted nothing: wait for input or the rest of a 16 ms frame, then pump
/// the window's messages. minifb's own limiter slept the whole remainder, so input that
/// arrived meanwhile waited 8 ms on average before the page saw it.
/// A loop turn that painted nothing: wait for input for the rest of the 16 ms turn, but no
/// longer than until page JS is due (`App::next_js_due`, wall-clock ms): an animation frame
/// callback runs one frame after the last, not a whole idle turn after the painted one (a
/// requestAnimationFrame loop ran at 30 fps on a 60 Hz display).
/// With nothing to poll (`poll` false: App::polling, no smooth scroll or autoscroll), the wait
/// lasts until input or the next JS due time, at most IDLE_CAP: an idle static page costs a
/// couple of loop turns per second instead of 60.
fn idle_update(window: &mut Window, t_frame: Instant, js_due: Option<f64>, poll: bool) {
    // ponytail: the cap bounds the delay of anything still polled without a wake-up signal
    // (profile flushes, favicon fetch results); lower it if one shows up late.
    const IDLE_CAP_MS: f64 = 500.0;
    let cap = if poll { 16.0 } else { IDLE_CAP_MS };
    let mut left = Duration::from_secs_f64(cap / 1000.0).saturating_sub(t_frame.elapsed());
    if let Some(at) = js_due {
        left = left.min(Duration::from_secs_f64((at - blitz_arena::jsdom::now_ms()).clamp(0.0, cap) / 1000.0));
    }
    if !left.is_zero() {
        blitz_arena::blocked::idle();
        os_win::wait_input(left.as_millis() as u32);
        blitz_arena::blocked::busy();
    }
    window.set_target_fps(0);
    window.update();
    window.set_target_fps(60); // paces painted frames without a vsync wait (CPU renderer)
}

/// A turn over 100 ms is reported, at most one per 5 s.
fn slow_turn(ms: f64, last: &mut Option<Instant>) -> bool {
    let slow = ms > 100.0 && last.is_none_or(|t| t.elapsed() > Duration::from_secs(5));
    if slow {
        *last = Some(Instant::now());
    }
    slow
}

/// Telemetry for a slow turn, as its slowest phase and its work time: `phases`, and the engine's
/// part of the turn (`engine` ms) split by `parts` (framelog::take_parts). A slow sleep in it
/// is also sent step by step (framelog::slow_sleep_steps).
fn report_slow(total: f64, parts: [f64; 6], engine: f64, phases: &[(&str, f64)], sleep: Vec<(&str, f64)>) {
    for (step, ms) in sleep {
        blitz_arena::telemetry::event("session", Some(ms), None, Some(&format!("stage {step}")));
    }
    let [net, script, frames, sleep, devtools, checkpoint] = parts;
    // The rest of the engine turn (timers, rAF, chrome tick).
    let tick = engine - parts.iter().sum::<f64>();
    let engine = [("net", net), ("script", script), ("frames", frames), ("sleep", sleep), ("devtools", devtools), ("checkpoint", checkpoint), ("tick", tick)];
    let worst = phases.iter().chain(&engine).max_by(|a, b| a.1.total_cmp(&b.1)).map_or("", |p| p.0);
    blitz_arena::telemetry::event("session", Some(total), None, Some(&format!("slow {worst}")));
}

/// Show a CPU-rendered frame and pace painted frames to 60 Hz from the turn's start `t_frame`,
/// waiting for the rest of the frame unless a key arrives. minifb's limiter slept out that rest
/// after pumping messages, so a key pressed meanwhile reached the page up to a frame later.
fn present_cpu(window: &mut Window, px: &[u32], w: usize, h: usize, t_frame: Instant) -> bool {
    window.set_target_fps(0);
    let ok = window.update_with_buffer(px, w, h).is_ok();
    if ok {
        blitz_arena::framelog::present(); // quality gates: frames that reached the window
    }
    window.set_target_fps(60);
    let left = Duration::from_micros(16_667).saturating_sub(t_frame.elapsed());
    if !left.is_zero() {
        os_win::wait_keys(left.as_millis() as u32);
    }
    ok
}

/// DOM KeyboardEvent (key, code) of a non-character key.
/// Keyboard input in the order the window received it: characters (WM_CHAR) and key presses
/// and releases, one press per WM_KEYDOWN, the OS autorepeat included. minifb's
/// get_keys_pressed(KeyRepeat::Yes) instead reported keys down at update() time with its own
/// repeat clock (250 ms delay, a press per 25 ms half-period crossed between two updates): held
/// keys repeated unevenly and not at the user's OS rate, and a tap shorter than a loop turn
/// was lost.
#[derive(Clone, Copy)]
enum KeyEv {
    Char(u32),
    Down(Key),
    Up(Key),
}
type KeyInput = std::rc::Rc<std::cell::RefCell<Vec<KeyEv>>>;

struct Sink(KeyInput);

impl minifb::InputCallback for Sink {
    fn add_char(&mut self, c: u32) {
        self.0.borrow_mut().push(KeyEv::Char(c));
    }
    fn set_key_state(&mut self, key: Key, down: bool) {
        self.0.borrow_mut().push(if down { KeyEv::Down(key) } else { KeyEv::Up(key) });
    }
}

/// A loop turn's keyboard input, in order: typed text (runs of characters, control characters
/// dropped), key presses, key releases.
enum Seg {
    Text(String),
    Down(Key),
    Up(Key),
}

/// Take the input received since the last turn as ordered segments. Order matters when a page
/// is slow and a turn collects several keys ("abc", Enter, "def" must not become "abcd", Enter,
/// "ef"). The space a Space press types goes before the press, so the page has taken (or not)
/// the text when the shell decides whether Space scrolls.
///
/// Each segment comes with the modifiers held when it was typed. `held` is the state after the
/// whole batch: a busy turn collects Ctrl down, W, Ctrl up together, and reading `held` alone
/// made that Ctrl+W (close a loading tab) a plain "w".
fn take_input(input: &KeyInput, held: impl Fn(Key) -> bool) -> Vec<(Mods, Seg)> {
    const KEYS: [Key; 6] = [Key::LeftCtrl, Key::RightCtrl, Key::LeftShift, Key::RightShift, Key::LeftAlt, Key::RightAlt];
    let events = std::mem::take(&mut *input.borrow_mut());
    // Before the batch: a key whose first event here releases it was down.
    let mut down = KEYS.map(|k| {
        let first = events.iter().find_map(|e| match *e {
            KeyEv::Down(x) if x == k => Some(false),
            KeyEv::Up(x) if x == k => Some(true),
            _ => None,
        });
        first.unwrap_or_else(|| held(k))
    });
    let mut out: Vec<(Mods, Seg)> = Vec::new();
    for ev in events {
        if let KeyEv::Down(k) | KeyEv::Up(k) = ev
            && let Some(i) = KEYS.iter().position(|&m| m == k)
        {
            down[i] = matches!(ev, KeyEv::Down(_));
        }
        let mods = Mods { ctrl: down[0] || down[1], shift: down[2] || down[3], alt: down[4] || down[5] };
        match ev {
            KeyEv::Char(c) => {
                let Some(c) = char::from_u32(c).filter(|c| !c.is_control()) else { continue };
                let space_key = c == ' ' && matches!(out.last(), Some((_, Seg::Down(Key::Space))));
                let key = if space_key { out.pop() } else { None };
                match out.last_mut() {
                    Some((_, Seg::Text(t))) => t.push(c),
                    _ => out.push((mods, Seg::Text(c.to_string()))),
                }
                out.extend(key);
            }
            KeyEv::Down(k) => out.push((mods, Seg::Down(k))),
            KeyEv::Up(k) => out.push((mods, Seg::Up(k))),
        }
    }
    out
}

/// How far a key scrolls a page that does not take it (Space: see its users).
fn scroll_step(key: Key) -> Option<blitz_arena::offthread::Step> {
    use blitz_arena::offthread::Step;
    Some(match key {
        Key::Up => Step::Line(-1.0),
        Key::Down => Step::Line(1.0),
        Key::PageUp => Step::Page(-1.0),
        Key::PageDown => Step::Page(1.0),
        Key::Home => Step::End(-1.0),
        Key::End => Step::End(1.0),
        _ => return None,
    })
}

fn dom_key(k: Key) -> Option<(&'static str, &'static str)> {
    Some(match k {
        Key::Enter => ("Enter", "Enter"),
        Key::NumPadEnter => ("Enter", "NumpadEnter"),
        Key::Backspace => ("Backspace", "Backspace"),
        Key::Delete => ("Delete", "Delete"),
        Key::Tab => ("Tab", "Tab"),
        Key::Escape => ("Escape", "Escape"),
        Key::Left => ("ArrowLeft", "ArrowLeft"),
        Key::Right => ("ArrowRight", "ArrowRight"),
        Key::Up => ("ArrowUp", "ArrowUp"),
        Key::Down => ("ArrowDown", "ArrowDown"),
        Key::Home => ("Home", "Home"),
        Key::End => ("End", "End"),
        Key::PageUp => ("PageUp", "PageUp"),
        Key::PageDown => ("PageDown", "PageDown"),
        _ => return None,
    })
}

/// (key, code) of a letter key, for Ctrl shortcuts handled by the page (Ctrl+A/C/V/X/Z).
fn letter(k: Key) -> Option<(String, String)> {
    let name = format!("{k:?}");
    (name.len() == 1 && name.as_bytes()[0].is_ascii_uppercase()).then(|| (name.to_ascii_lowercase(), format!("Key{name}")))
}

fn cursor_style(c: CursorIcon) -> CursorStyle {
    match c {
        CursorIcon::Text | CursorIcon::VerticalText => CursorStyle::Ibeam,
        // minifb's ClosedHand is IDC_HAND (the link hand) on Windows.
        CursorIcon::Pointer | CursorIcon::Grab | CursorIcon::Grabbing => CursorStyle::ClosedHand,
        CursorIcon::Crosshair | CursorIcon::Cell => CursorStyle::Crosshair,
        CursorIcon::EwResize | CursorIcon::ColResize | CursorIcon::EResize | CursorIcon::WResize => CursorStyle::ResizeLeftRight,
        CursorIcon::NsResize | CursorIcon::RowResize | CursorIcon::NResize | CursorIcon::SResize => CursorStyle::ResizeUpDown,
        CursorIcon::Move | CursorIcon::AllScroll => CursorStyle::ResizeAll,
        _ => CursorStyle::Arrow,
    }
}

/// minifb's left, middle and right buttons as the API names them (index into `was_down`).
const BUTTONS: [Button; 3] = [Button::Main, Button::Middle, Button::Right];

/// The App every mode starts from (window size in pixels, idle time before auto-hibernate).
fn new_app(files: blitz_arena::engine::Files, statics_fp: usize, chrome: Arena, dir: std::path::PathBuf, (w, h): (usize, usize), idle_after: Duration) -> Browser {
    // Browsing data and the favicon cache of the profile (src/chrome/profile.rs, favicon.rs).
    let mut shell = blitz_arena::chrome::Shell::default();
    shell.profile = blitz_arena::chrome::profile::Profile::load(&dir);
    shell.icons.set_dir(&dir);
    blitz_arena::downloads::load(&dir);
    let mut app = App::new(files, statics_fp, dir, w, h);
    app.set_idle_after(idle_after);
    app.invalidate();
    let mut app = Browser::new(app, Some(chrome));
    app.shell = shell;
    app.sync_insets(); // the bookmarks bar (apply_env)
    app.sync_zoom();
    app.app.listen();
    blitz_arena::chrome::pages::install_error_page();
    app
}

/// The tab strip and toolbar over a blank page, on the CPU renderer: what the window shows while
/// the active tab is woken from disk and painted (0.6-1 s on a slow laptop).
fn show_window(app: &mut Browser, window: &mut Window) {
    if app.app.renderer.is_none() {
        return; // SARKO_RENDER=legacy
    }
    let mut buf = vec![0; app.app.w * app.app.h];
    app.render_chrome();
    app.app.render_content(&mut buf);
    app.paint_chrome();
    let (w, h) = window.get_size();
    if let Some(px) = app.app.renderer.as_mut().and_then(|r| r.present()) {
        if window.update_with_buffer(px, w, h).is_ok() {
            let ms = common::since_process_start_ms();
            log::debug!(target: "startup", "window frame {ms:.0} ms");
            blitz_arena::telemetry::stage("window frame", Duration::from_secs_f64(ms / 1e3));
        }
    }
    app.app.invalidate();
}

/// A GPU driver crash (Intel's Vulkan driver igvk64.dll on UHD Graphics, 2026-12-14) kills the
/// process where no handler can catch it. Like Chrome's GPU-process fallback: a marker written
/// before GPU start-up and removed after 3 s of presented frames; if a run dies in between, the
/// next one records it in crash.log. One death may be anything (a killed process, a crash of
/// ours), so the next run tries the GPU again; two in a row use the CPU renderer until the exe
/// changes.
struct GpuGuard {
    marker: Option<(std::path::PathBuf, Instant)>,
    disabled: bool,
}

impl GpuGuard {
    fn start(dir: &std::path::Path) -> GpuGuard {
        let marker = dir.join("gpu-starting");
        let off = dir.join("gpu-disabled");
        let build = std::env::current_exe().ok().and_then(|e| std::fs::metadata(e).ok()).and_then(|m| m.modified().ok()).map_or(0, |t| t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
        if marker.exists() {
            let _ = std::fs::remove_file(&marker);
            let strikes = if std::fs::read_to_string(&off).is_ok_and(|s| s.trim().starts_with(&format!("{build} "))) { 2 } else { 1 };
            let _ = std::fs::write(&off, format!("{build} {strikes}"));
            log::error!(target: "gpu", "the previous run ended during GPU start-up (driver crash?), {strikes} in a row; at 2 this build uses the CPU renderer (delete gpu-disabled to retry)");
            fault::summary(&dir.join("crash.log"), "gpu startup");
        }
        let disabled = std::fs::read_to_string(&off).is_ok_and(|s| s.trim() == format!("{build} 2"));
        if !disabled && std::env::var("SARKO_RENDER").as_deref() != Ok("cpu") {
            let _ = std::fs::write(&marker, b"");
            return GpuGuard { marker: Some((marker, Instant::now())), disabled };
        }
        if disabled {
            log::warn!(target: "gpu", "GPU disabled after a crash in an earlier run ({}); using the CPU renderer", off.display());
        }
        GpuGuard { marker: None, disabled }
    }

    /// Called every loop turn once the GPU renderer has presented: 3 s after start-up the GPU
    /// path counts as working. (Per presented frame, as before, an idle window that stopped
    /// presenting never cleared the marker, and the next start fell back to the CPU.)
    fn frame_ok(&mut self) {
        if self.marker.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(3)) {
            self.done();
        }
    }

    /// The GPU start-up is over without a crash (clean exit, or no GPU at all).
    fn done(&mut self) {
        if let Some((m, _)) = self.marker.take() {
            if !self.disabled {
                let _ = std::fs::remove_file(m.with_file_name("gpu-disabled"));
            }
            let _ = std::fs::remove_file(m);
        }
    }
}

/// Startup timing tag: the first start of this exe on this profile is "cold" (new build: DXC
/// extraction, self-hosted JS cache and shader compiles, exe not in the file cache).
fn first_run_of_build(dir: &std::path::Path) -> bool {
    let exe = std::env::current_exe().ok().and_then(|e| std::fs::metadata(e).ok());
    let id = exe.map_or(String::new(), |m| format!("{} {:?}", m.len(), m.modified().ok()));
    let path = dir.join("last-build");
    let cold = std::fs::read_to_string(&path).map_or(true, |s| s != id);
    if cold {
        let _ = std::fs::write(&path, id);
    }
    cold
}

/// A GUI process has no visible stderr: a panic on any thread (main, render thread) goes to the
/// log (src/logging: location, message, symbol-only backtrace), crash.log gets a one-line
/// summary (telemetry reports new lines on the next start), and the window user is told.
#[cfg_attr(not(windows), allow(unused_variables))] // gui, shown: the Win32 message box
fn install_crash_report(dir: &std::path::Path) {
    let log = dir.join("crash.log");
    let _ = fault::CRASH_LOG.set(log.clone());
    blitz_arena::arena::stats::set_failed(fault::out_of_memory);
    let gui = !std::env::args().any(|a| a.starts_with("--selftest") || a == "--headless");
    let shown = std::sync::atomic::AtomicBool::new(false);
    if gui && blitz_arena::logging::watch_exit(dir) {
        fault::summary(&log, "unclean exit");
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        blitz_arena::arena::outside(|| {
            let thread = std::thread::current().name().unwrap_or("?").to_string();
            let at = info.location().map_or("?".to_string(), |l| format!("{}:{}", l.file(), l.line()));
            let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
            blitz_arena::logging::crash_line(&format!("panic at {at} (thread {thread}): {msg}"));
            blitz_arena::logging::crash_line(&blitz_arena::logging::short_backtrace());
            fault::summary(&log, &format!("panic {at}"));
            #[cfg(windows)]
            if gui && !shown.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let logs = blitz_arena::logging::log_dir().unwrap_or_else(|| log.clone());
                let msg: Vec<u16> = format!("sarko crashed:
{info}

Details were saved to:
{}", logs.display()).encode_utf16().chain([0]).collect();
                let title: Vec<u16> = "sarko".encode_utf16().chain([0]).collect();
                // SAFETY: both strings are NUL-terminated UTF-16 and outlive the call.
                unsafe { windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(std::ptr::null_mut(), msg.as_ptr(), title.as_ptr(), windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR) };
            }
        });
        prev(info);
    }));
    #[cfg(windows)]
    {
        // Hard faults (access violations, C++ aborts in SpiderMonkey or a driver) skip the panic
        // hook: the unhandled-exception filter records their code and address.
        CRASH_BOX.store(gui, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: installs a process-wide filter; the callback only reads statics.
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(Some(on_fatal)) };
    }
}

/// Whether a fatal fault shows a message box (a run with a window).
#[cfg(windows)]
static CRASH_BOX: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One browser per profile: session.txt and slot-N.snap are keyed by slot, so a second process
/// on the same folder would overwrite the first one's tabs. The lock is held until exit.
/// `wait`: how long to wait for it (a restart starts us while the old process still exits).
/// A closed window hides before its tabs are saved and leaves `closing` in the profile: a start
/// then waits too, instead of reporting a browser the user cannot see.
fn lock_profile(dir: &std::path::Path, wait: Duration) -> std::fs::File {
    let t0 = Instant::now();
    let locked = loop {
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock")).ok().filter(|f| f.try_lock().is_ok());
        let limit = if dir.join("closing").exists() { wait.max(Duration::from_secs(30)) } else { wait };
        if f.is_some() || t0.elapsed() >= limit {
            break f;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // Named apart: a restart (update) waits for the old process from its first instruction.
    blitz_arena::telemetry::stage(if wait.is_zero() { "lock wait" } else { "lock wait restart" }, t0.elapsed());
    match locked {
        Some(f) => {
            let _ = std::fs::remove_file(dir.join("closing"));
            f
        }
        None => {
            let text = format!("sarko is already running with this profile:\n{}\n\nClose the other window first, or start sarko with SARKO_DATA set to another folder.", dir.display());
            log::error!(target: "startup", "{text}");
            #[cfg(windows)]
            {
                let msg: Vec<u16> = text.encode_utf16().chain([0]).collect();
                let title: Vec<u16> = "sarko".encode_utf16().chain([0]).collect();
                // SAFETY: plain Win32 call with NUL-terminated UTF-16 strings that outlive it.
                unsafe { windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(std::ptr::null_mut(), msg.as_ptr(), title.as_ptr(), windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION) };
            }
            // ponytail: stderr only off Windows; a native dialog comes with the platform shell.
            #[cfg(not(windows))]
            eprintln!("{text}");
            std::process::exit(1);
        }
    }
}

/// Taskbar and Alt+Tab icon: resource 1 of the exe (build.rs embeds assets/logo.ico), loaded at
/// the system's big and small icon sizes. No-op in builds without the resource.
#[cfg(windows)]
fn set_window_icon(hwnd: usize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    // SAFETY: plain Win32 calls on our own window; a null icon is ignored by WM_SETICON.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        for (kind, cx, cy) in [(ICON_BIG, SM_CXICON, SM_CYICON), (ICON_SMALL, SM_CXSMICON, SM_CYSMICON)] {
            let icon = LoadImageW(module, 1 as _, IMAGE_ICON, GetSystemMetrics(cx), GetSystemMetrics(cy), LR_DEFAULTCOLOR);
            if !icon.is_null() {
                SendMessageW(hwnd as _, WM_SETICON, kind as _, icon as _);
            }
        }
    }
}

/// Elsewhere the window manager takes the icon from the desktop entry / app bundle.
#[cfg(not(windows))]
fn set_window_icon(_hwnd: usize) {}

#[cfg(windows)]
unsafe extern "system" fn on_fatal(ep: *const windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the OS passes valid exception pointers to the filter.
    let (code, addr, info) = unsafe { ep.as_ref().and_then(|e| e.ExceptionRecord.as_ref()).map_or((0, 0, [0; 15]), |r| (r.ExceptionCode as u32, r.ExceptionAddress as usize, r.ExceptionInformation)) };
    blitz_arena::arena::outside(|| {
        fault::record(&format!("{code:#010x}"), addr, fault::Access::of(code, info[0]), info[1]);
        blitz_arena::logging::crash_line(&blitz_arena::logging::short_backtrace());
        if CRASH_BOX.load(std::sync::atomic::Ordering::Relaxed) {
            let logs = blitz_arena::logging::log_dir().map_or_else(|| "logs".to_string(), |d| d.display().to_string());
            let msg: Vec<u16> = format!("sarko crashed (exception {code:#010x} at {addr:#x}).

Details were saved to:
{logs}").encode_utf16().chain([0]).collect();
            let title: Vec<u16> = "sarko".encode_utf16().chain([0]).collect();
            // SAFETY: both strings are NUL-terminated UTF-16 and outlive the call.
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(std::ptr::null_mut(), msg.as_ptr(), title.as_ptr(), windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR) };
        }
    });
    0 // EXCEPTION_CONTINUE_SEARCH: let Windows end the process as before
}

/// `--headless`: no window, driven over CDP (src/devtools `headless`).
fn headless(files: blitz_arena::engine::Files, statics_fp: usize, chrome: Arena, dir: std::path::PathBuf, idle: Duration, statics: Arena) {
    let mut app = new_app(files, statics_fp, chrome, dir, (1280, 720 + chrome_h()), idle);
    blitz_arena::devtools::headless(&mut app.app);
    drop(app);
    drop(statics);
}

fn main() {
    common::attach_console();
    // Never return from main: libc would then run SpiderMonkey's static destructors on whichever
    // world is live (src/js_sm/hooks); process::exit takes the hooked exit.
    std::process::exit(if common::on_page_thread(run) { 0 } else { 101 })
}

fn run() {
    // A content process of process-per-tab mode (src/remote.rs): this exe, nothing of the shell.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--content") {
        blitz_arena::logging::init(None, false); // no profile access
        blitz_arena::vsync::disable_display_timing(); // no DWM under win32k lockdown
        return blitz_arena::ipc::content::main(&args[2..], blitz_arena::chrome::CHROME_H);
    }
    // The engine's timings and counts go to the browser's telemetry (off until telemetry::init).
    blitz_arena::stats::install(blitz_arena::stats::Sink { stage: blitz_arena::telemetry::stage, event: blitz_arena::telemetry::event });
    string_cache::set_dynamic_set_locator(atom_locator);
    // Test and probe runs never touch the user's profile: without SARKO_DATA they get a fresh
    // folder (children inherit it through the environment). A test run once rewrote the
    // owner's slot-N.snap files, and their restored tabs woke up as other pages.
    // Exits go through process::exit everywhere, so instead of cleaning up at exit each new test
    // run deletes the test profiles older than an hour (no test runs that long).
    let test_mode = std::env::args().any(|a| a.starts_with("--selftest") || a == "--probe" || a == "--headless");
    if test_mode && std::env::var_os("SARKO_DATA").is_none() {
        let tmp = std::env::temp_dir();
        for e in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(3600));
            if old && e.file_name().to_string_lossy().starts_with("sarko-test-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let d = tmp.join(format!("sarko-test-{}", std::process::id()));
        // SAFETY: set before any other thread exists (start of the page thread's run).
        unsafe { std::env::set_var("SARKO_DATA", &d) };
    }
    if test_mode && std::env::var_os("SARKO_SYNC_DECODE").is_none() {
        // Pixel comparisons need every image in the frame that shows it (imagecodec workers).
        // SAFETY: as above, no other thread yet.
        unsafe { std::env::set_var("SARKO_SYNC_DECODE", "1") };
    }
    let dir = data_dir();
    // "Restart to update" (src/update.rs): the session comes back whatever the startup setting.
    let restarted = std::env::args().any(|a| a == blitz_arena::update::RESTARTED);
    blitz_arena::logging::init((!test_mode).then_some(dir.as_path()), test_mode);
    // Held until the session is saved (end of this function).
    let mut _lock = None;
    if let Some(i) = std::env::args().position(|a| a == "--log-summary") {
        // Errors and warnings of the last days, grouped (src/logging/summary.rs); works while
        // another sarko holds the profile.
        let days = std::env::args().nth(i + 1).and_then(|d| d.parse().ok()).unwrap_or(1);
        print!("{}", blitz_arena::logging::summary::summary(&dir.join("logs"), days));
        std::process::exit(0);
    }
    if !test_mode {
        // A release exe outside its install folder installs itself and starts that copy.
        if blitz_arena::install::run(&dir) {
            std::process::exit(0);
        }
        _lock = Some(lock_profile(&dir, Duration::from_secs(if restarted { 30 } else { 0 })));
        blitz_arena::update::cleanup();
    }
    install_crash_report(&dir);
    log::debug!(target: "startup", "profile at {:.0} ms", common::since_process_start_ms());
    assert!(foldhash::set_global_seed(profile_seed(&dir)), "hash seed already set");
    // Repeated early crashes (src/crash_loop.rs). Window runs only.
    let mut crashes = (!test_mode).then(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        blitz_arena::crash_loop::CrashLoop::start(&dir, blitz_arena::crash_loop::build_of(&exe))
    });
    let strikes = crashes.as_ref().map_or(0, |c| c.strikes);
    if strikes >= blitz_arena::crash_loop::UPDATE_AT && blitz_arena::chrome::settings::load(&dir).updates && blitz_arena::update::apply_now() {
        // The new exe starts its own count; this one must not count the hand-over.
        blitz_arena::logging::clean_exit();
        blitz_arena::update::relaunch();
        std::process::exit(0);
    }
    let files = common::pack::map();
    log::debug!(target: "startup", "font pack at {:.0} ms", common::since_process_start_ms());
    let statics = prewarm(&files);
    log::debug!(target: "startup", "prewarm at {:.0} ms", common::since_process_start_ms());
    let statics_fp = blitz_arena::common::statics_fp(&statics);
    let chrome = Arena::create().expect("chrome arena");

    blitz_arena::anim::init_reduced_motion();
    // --probe runs inside the headless selftest app; alone it used to open a normal window.
    let selftest = std::env::args().find(|a| a.starts_with("--selftest")).or_else(|| std::env::args().any(|a| a == "--probe").then(|| "--selftest".to_string()));
    if selftest.as_deref() == Some("--selftest") && std::env::args().any(|a| a == "--process") {
        let exe = std::env::current_exe().expect("own path");
        let mut app = new_app(files.clone(), statics_fp, chrome, dir.clone(), (1100, 800), Duration::from_secs(3600));
        if std::env::args().any(|a| a == "--compare") {
            std::process::exit(if proc_compare::compare(exe, &mut app) { 0 } else { 1 });
        }
        let ok = proc_selftest::selftest(exe.clone(), &dir, &files) & proc_selftest::shell(exe, &mut app);
        std::process::exit(if ok { 0 } else { 1 });
    }
    if let Some(mode) = selftest {
        let mut app = new_app(files, statics_fp, chrome, dir, (1100, 800), Duration::from_secs(3600));
        selftest::selftest_run(&mut app, mode == "--selftest-child");
        drop(statics);
        return;
    }

    // Settings (src/chrome/settings.rs) fill in the env knobs they map to before anything
    // reads them (GpuGuard, renderer, content processes); env vars set by hand still win.
    let settings = blitz_arena::chrome::settings::load(&dir);
    blitz_arena::chrome::settings::apply_env(&settings);
    if let Some(c) = crashes.as_mut() {
        let mut cpu = std::env::var("SARKO_RENDER").is_ok_and(|v| v == "cpu") || std::fs::read_to_string(dir.join("gpu-disabled")).is_ok_and(|s| s.trim().ends_with(" 2"));
        if c.strikes >= blitz_arena::crash_loop::FLIP_AT {
            cpu = !c.was_cpu;
            log::warn!(target: "crash", "{} early crashes in a row: using the {} renderer", c.strikes, if cpu { "CPU" } else { "GPU" });
            // SAFETY: as in apply_env, before the renderer and content processes exist.
            unsafe {
                if cpu {
                    std::env::set_var("SARKO_RENDER", "cpu");
                } else {
                    std::env::remove_var("SARKO_RENDER");
                    let _ = std::fs::remove_file(dir.join("gpu-disabled"));
                    let _ = std::fs::remove_file(dir.join("gpu-starting"));
                }
            }
        }
        c.arm(cpu);
    }
    // Release builds only; both no-ops in development builds (src/update.rs, src/telemetry.rs).
    if !test_mode {
        blitz_arena::telemetry::init(&dir, settings.telemetry);
        blitz_arena::update::start(settings.updates);
    }
    // --proxy-server=[scheme://]host:port, as Chromium: every request through that proxy (the
    // quality gates' record/replay proxy, scripts/gate/replay.mjs).
    if let Some(p) = std::env::args().find_map(|a| a.strip_prefix("--proxy-server=").map(String::from)) {
        let p = if p.contains("://") { p } else { format!("http://{p}") };
        if let Err(e) = net::set_proxy(Some(&p)) {
            log::error!(target: "net", "{e}");
            std::process::exit(2);
        }
    }
    // Per-monitor DPI aware: the frame is rendered at device resolution instead of being
    // bitmap-stretched (blurry text) by Windows on 125%/150% displays. Sizes stay CSS pixels.
    os_win::dpi_aware();
    common::report_screen(); // after DPI awareness: physical pixels
    let mut scale = os_win::dpi_scale(0);
    blitz_arena::media::warm();
    // On Windows this runs on the window's thread, as frame subclassing, OLE drop registration
    // and cursor changes must.
    let setup = {
        let dir = dir.clone();
        move |window: &mut minifb::Window| {
            log::debug!(target: "startup", "window at {:.0} ms", common::since_process_start_ms());
            let hwnd = window.get_window_handle() as usize;
            set_window_icon(hwnd);
            blitz_arena::chrome::frame::install(hwnd); // frameless: tabs in the title bar row
            // Window chrome (src/chrome/win.rs): last placement, title bar matching the theme.
            // Not with SARKO_WINDOW_POS (vendor/minifb: the gates' off-screen window), which
            // Windows would move back onto a monitor.
            if std::env::var_os("SARKO_WINDOW_POS").is_none() {
                os_win::restore_placement(&dir, hwnd);
            }
            os_win::title_bar(hwnd, os_win::dark_theme(&dir));
            os_win::register_drops(hwnd); // drops from other applications (src/dnd)
        }
    };
    let (ww, wh) = ((1200.0 * scale) as usize, (820.0 * scale) as usize);
    let options = WindowOptions { resize: true, ..Default::default() };
    #[cfg(windows)]
    let mut window = Window::open("sarko", ww, wh, options, setup).expect("window");
    #[cfg(not(windows))]
    let mut window = {
        let mut window = Window::new("sarko", ww, wh, options).expect("window");
        setup(&mut window);
        window
    };
    let hwnd = window.get_window_handle() as usize;
    let dark = os_win::dark_theme(&dir);
    window.set_target_fps(60);
    let input = KeyInput::default();
    window.set_input_callback(Box::new(Sink(input.clone())));
    blitz_arena::input::set_clipboard_owner(hwnd);

    let idle = blitz_arena::chrome::settings::idle_after(&settings);
    if std::env::args().any(|a| a == "--headless") {
        // No window: the browser is driven over CDP (--remote-debugging-port, src/devtools).
        return headless(files, statics_fp, chrome, dir, idle, statics);
    }
    let (w0, h0) = window.get_size();
    let css = |v: usize| (v as f64 / scale).ceil() as usize;
    let mut app = new_app(files, statics_fp, chrome, dir.clone(), (css(w0).max(1), css(h0).max(chrome_h() + 1)), idle);
    app.app.split_animation_frames(); // frames due only to CSS animations: none while out of view
    app.shell.dark = dark;
    let home = blitz_arena::chrome::settings::home_url(&settings);
    let restore = settings.restore;
    app.shell.settings = settings;
    app.sync_zoom(); // before the restored tabs lay out
    // Downloads (Content-Disposition, <a download>) go to the Downloads folder (forms stream).
    app.app.fetcher.set_interceptor(Some(blitz_arena::forms::download_interceptor(None)));
    // A finished request ends the loop's wait at once, not at the next 16 ms turn.
    app.app.fetcher.set_waker(Some(std::sync::Arc::new(blitz_arena::chrome::win::wake_window)));
    // The same for the engine's own threads (frames, content processes, popups, drags).
    blitz_arena::wake::set(Some(std::sync::Arc::new(blitz_arena::chrome::win::wake_window)));
    // HTTP auth prompt in the address bar: (tab, challenge, typed "user:password").
    let mut auth: Option<(u64, net::Challenge, String)> = None;
    // Process per tab: web pages run in content processes, the rest of this loop is the same.
    if let Some(exe) = blitz_arena::remote::content_exe() {
        // Reports from this run are about process mode (tasks/process2.md).
        blitz_arena::telemetry::event("session", None, None, Some("process per tab"));
        blitz_arena::remote::install(&mut app.app, exe, None);
    }
    let mut gpu_guard = GpuGuard::start(&app.app.dir);
    log::debug!(target: "startup", "app at {:.0} ms", common::since_process_start_ms());
    // Renderer outside every arena; GPU when available (SARKO_RENDER=cpu forces CPU,
    // SARKO_RENDER=legacy keeps the old in-arena raster).
    // The first frames paint on the CPU at once; the GPU renderer opens on a helper thread
    // (0.2-1.5 s: DXC, device, shader compiles) and replaces it in the loop, so the window
    // never stops answering at startup (render/device.rs PendingGpu).
    let mut pending_gpu = None;
    if std::env::var("SARKO_RENDER").as_deref() != Ok("legacy") {
        let (pw, ph) = window.get_size();
        let mut r = blitz_arena::render::Renderer::offscreen(blitz_arena::render::Want::Cpu, pw as u32, ph as u32);
        if !gpu_guard.disabled && std::env::var("SARKO_RENDER").as_deref() != Ok("cpu") {
            blitz_arena::telemetry::stage("before gpu", Duration::from_secs_f64(common::since_process_start_ms() / 1e3));
            pending_gpu = blitz_arena::render::Renderer::open_window_async(&window, pw as u32, ph as u32);
        }
        scale = os_win::dpi_scale(hwnd as isize);
        r.set_scale(scale);
        app.app.set_renderer(Some(r));
    }
    log::debug!(target: "startup", "renderer at {:.0} ms", common::since_process_start_ms());
    let hold = strikes >= blitz_arena::crash_loop::HOLD_ACTIVE_AT;
    let restored_tabs = !std::env::args().any(|a| a == "--fresh") && (restore || restarted) && app.restore_browser_session(strikes, |app| show_window(app, &mut window));
    if !restored_tabs || hold {
        // After repeated crashes the home page may be what crashes.
        app.open_tab_url(if hold { "about:blank" } else { &home });
    }
    if hold {
        app.app.set_status(format!("sarko closed unexpectedly {strikes} times in a row. Your tabs are kept; the last one was not reopened (click it to try)."));
    }
    for arg in std::env::args().skip(1).filter(|a| !a.starts_with("--")) {
        app.open_tab_url(&normalize_url(&arg));
    }
    log::debug!(target: "startup", "session at {:.0} ms", common::since_process_start_ms());

    // Chrome DevTools Protocol server (--remote-debugging-port / SARKO_CDP_PORT, src/devtools).
    blitz_arena::devtools::prof_main();
    let mut devtools = blitz_arena::devtools::port_arg().and_then(|port| blitz_arena::devtools::Devtools::start(&mut app.app, port, true, true, blitz_arena::chrome::win::wake_window).map_err(|e| log::error!(target: "devtools", "{e}")).ok());
    let mut buf: Vec<u32> = Vec::new();
    // Mouse buttons (left, middle, right): down last frame, and whether the press began on
    // the page (its release then goes to the page too, wherever the pointer is).
    let mut was_down = [false; 5];
    let mut page_press = [false; 3];
    let mut last_mouse = (-1.0f32, -1.0f32);
    let mut was_in_page = false;
    let mut last_scroll = 0.0f64;
    let mut cursor = CursorIcon::Default;
    // Wheel distance still to scroll (pixels, DOM sign); spread over a few frames.
    let mut wheel_left = 0.0f64;
    // Scroll the render thread showed already (src/offthread.rs), as far as the page has it.
    let mut scrolled_alone = 0.0f64;
    let mut viewed_alone = 0.0f64; // of that, by keys and the scrollbar
    // Minimize trim (see the loop); SARKO_RESTORE_TRACE=1 prints restore-to-frame times.
    let (mut minimized_at, mut trimmed, mut restored): (Option<Instant>, bool, Option<Instant>) = (None, false, None);
    let restore_trace = std::env::var_os("SARKO_RESTORE_TRACE").is_some();
    // SARKO_FRAME_STATS=1: phase medians of the last 30 painted frames in the title and on stderr
    // (tasks/render-perf.md).
    let frame_stats = std::env::var_os("SARKO_FRAME_STATS").is_some();
    let (mut stats_log, mut stats_text, mut last_present) = (Vec::new(), String::new(), Instant::now());
    let fps_limit = std::env::var_os("SARKO_FPS_LIMIT").is_some();
    // SARKO_FRAME_TRACE=<ms>: one stderr line per painted frame whose interval exceeds <ms>,
    // with main-thread and render-side phases (tasks/compositor.md).
    let frame_trace: Option<f64> = std::env::var("SARKO_FRAME_TRACE").ok().and_then(|v| v.parse().ok());
    let mut trace_last = Instant::now();
    // Without it, a frame over 100 ms still reaches the log (at most one per 5 s): slow
    // machines we do not have report their phases in the log the owner can send.
    let mut slow_logged: Option<Instant> = None;
    // SARKO_AUTOSCROLL=<px per frame>: the page scrolls itself up and down (frame-time
    // measurements in a real window without synthetic input).
    let mut autoscroll: f64 = std::env::var("SARKO_AUTOSCROLL").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    // Window client size in device pixels; app.w / app.h are CSS pixels (device / scale).
    let mut device = (0usize, 0usize);
    let mut had_overlays = false; // chrome popups shown last painted frame
    let mut painted_tab = u64::MAX;
    let mut throttle = blitz_arena::anim::throttle::Throttle::default();
    let mut covered = false;
    let mut first_frame = false; // startup timing logged
    let mut first_page = false; // the same, once the page is in it
    let cold = first_run_of_build(&dir);
    while window.is_open() {
        let t_frame = Instant::now();
        blitz_arena::blocked::busy();
        if let Some(res) = pending_gpu.as_ref().and_then(|p| p.poll(window.get_size().0 as u32, window.get_size().1 as u32)) {
            pending_gpu = None;
            match res {
                Ok(r) => {
                    window.sarko_forget_buffer(); // the CPU frame it points into is freed next
                    app.app.set_renderer(Some(r));
                    device = (0, 0); // scale and size applied below; everything repaints
                    log::info!(target: "startup", "GPU renderer ready at {:.0} ms ({})", common::since_process_start_ms(), app.app.renderer.as_ref().map_or("", |r| r.backend()));
                    // Which GPU, how many threads, what screen: what a slow report needs.
                    let gpu = app.app.renderer.as_ref().map_or("", |r| r.backend());
                    let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
                    let ready = common::since_process_start_ms();
                    blitz_arena::telemetry::stages_done();
                    blitz_arena::telemetry::event("session", Some(ready), None, Some(&format!("{gpu} {threads}t")));
                    blitz_arena::telemetry::event("session", Some(ready), None, Some(&format!("window {}x{} s{:.2}", window.get_size().0, window.get_size().1, app.app.scale())));
                }
                Err(e) => {
                    // ponytail: no offscreen-GPU-with-readback fallback here (Renderer::new has
                    // one); the CPU renderer stays. Add it if a machine shows this line.
                    log::warn!(target: "render", "no GPU window renderer ({e}); staying on the CPU renderer");
                    gpu_guard.done();
                }
            }
        }
        if pending_gpu.is_none() && first_frame {
            gpu_guard.frame_ok();
        }
        if let Some(c) = crashes.as_mut() {
            c.tick();
        }
        // WM_DPICHANGED (moved to a monitor with another scale): GetDpiForWindow follows it.
        // ponytail: the window keeps its device size (Windows' suggested rect is not applied),
        // so the CSS size changes instead; apply the suggested rect if that bothers anyone.
        let s = if app.app.renderer.is_some() { os_win::dpi_scale(hwnd as isize) } else { 1.0 };
        let (pw, ph) = window.get_size();
        if (pw, ph) != device || s != scale || buf.is_empty() {
            (device, scale) = ((pw.max(1), ph.max(1)), s);
            app.app.set_window_size((device.0 as f64 / scale).ceil() as usize, ((device.1 as f64 / scale).ceil() as usize).max(chrome_h() + 1));
            buf = vec![0; app.app.w * app.app.h];
            if let Some(r) = app.app.renderer.as_mut() {
                r.set_scale(scale);
                r.resize(device.0 as u32, device.1 as u32);
            }
            app.app.invalidate_chrome();
            app.app.invalidate_content();
        }
        // Caret blink (src/caret.rs): repaint only on a phase flip while a text control has focus.
        if blitz_arena::caret::tick(&app.app, window.is_active()) {
            app.app.invalidate_content();
        }
        // False while a frame still waits for the render thread: nothing is painted this turn
        // (dirty state stays), and input, JS and network carry on.
        let ready = app.app.renderer.as_ref().is_none_or(|r| r.frame_ready());
        let ctrl = window.is_key_down(Key::LeftCtrl) || window.is_key_down(Key::RightCtrl);
        let shift = window.is_key_down(Key::LeftShift) || window.is_key_down(Key::RightShift);
        let alt = window.is_key_down(Key::LeftAlt) || window.is_key_down(Key::RightAlt);
        let mods = Mods { ctrl, shift, alt };
        // Typed text goes to the address bar or find field while editing them, else to the
        // page; keys and text in the order they were typed (take_input).
        let mut page_took_text = false;
        if auth.is_none() {
            if let Some((tab, ch)) = blitz_arena::forms::take_auth_prompt() {
                app.app.set_status(format!("{} sign-in for \"{}\": type user:password and press Enter (Esc cancels)", ch.scheme, ch.realm));
                app.edit = Some(String::new());
                auth = Some((tab, ch, String::new()));
            }
        }
        blitz_arena::loading::input_taken();
        let mut step = t_frame;
        blitz_arena::framelog::lap(Cause::Setup, &mut step);
        for (mods, seg) in take_input(&input, |k| window.is_key_down(k)) {
            let Mods { ctrl, shift, alt } = mods;
            let key = match seg {
                Seg::Text(typed) => {
                    page_took_text = false;
                    if let Some((_, _, typed_secret)) = &mut auth {
                        if !ctrl {
                            typed_secret.push_str(&typed);
                        }
                        // Show the user name, mask the password.
                        let shown = match typed_secret.split_once(':') {
                            Some((u, p)) => format!("{u}:{}", "*".repeat(p.chars().count())),
                            None => typed_secret.clone(),
                        };
                        app.shell.caret = shown.chars().count();
                        app.shell.select_all = false;
                        app.shell.anchor = None;
                        app.edit = Some(shown);
                        app.app.invalidate_chrome();
                    } else if ctrl == alt && !app.shell_text(&typed) {
                        // Ctrl+Alt is AltGr on Windows: its characters (@, {, euro on many
                        // layouts) are text.
                        page_took_text = api::send(&mut app.app, scale as f32, &Input::Text(&typed));
                    }
                    continue;
                }
                Seg::Up(key) => {
                    if app.edit.is_none() && !app.shell.find.as_ref().is_some_and(|f| f.focused) {
                        if let Some((k, code)) = dom_key(key) {
                            api::send(&mut app.app, scale as f32, &Input::KeyUp { key: k, code, mods });
                        }
                    }
                    continue;
                }
                Seg::Down(key) => key,
            };
            // Scrolled by the window thread already, the page being busy (src/offthread.rs).
            let scrolled = blitz_arena::offthread::claim(key as u32);
            // Whether the text typed just before this press (a Space's space) went to the page.
            let page_took_text = std::mem::take(&mut page_took_text);
            if let Some((tab, ch, secret)) = &mut auth {
                match key {
                    Key::Enter | Key::NumPadEnter => {
                        let (user, pass) = secret.split_once(':').unwrap_or((secret.as_str(), ""));
                        let (user, pass) = (user.to_string(), pass.to_string());
                        let (tab, ch) = (*tab, ch.clone());
                        blitz_arena::forms::answer_auth(&mut app.app, tab, &ch, &user, &pass);
                    }
                    Key::Escape => {}
                    Key::Backspace => {
                        secret.pop();
                        continue;
                    }
                    _ => continue,
                }
                auth = None;
                app.edit = None;
                app.app.clear_status();
                app.app.invalidate_chrome();
                continue;
            }
            if !app.app.status.is_empty() {
                app.app.clear_status();
                app.app.invalidate_chrome();
            }
            // Browser shortcuts, the address bar and the find field (src/chrome/commands.rs).
            if app.shell_key(&format!("{key:?}"), mods) {
                continue;
            }
            // The page first (focused input, JS listeners, Tab focus), then the shell's
            // scrolling keys if the page did not take the key.
            // ponytail: Space waits for a busy page process (its text was sent already).
            let ahead = (!ctrl && !alt).then(|| scroll_step(key)).flatten();
            if let (Some(step), Some((key, code))) = (ahead, dom_key(key)) {
                if app.app.remote_busy_keys() && blitz_arena::offthread::press(step) {
                    app.app.remote_key_shown(key, code, mods);
                    continue;
                }
            }
            let took = match dom_key(key) {
                Some((key, code)) => api::send(&mut app.app, scale as f32, &Input::KeyDown { key, code, mods }),
                None => match letter(key) {
                    Some((k, code)) if ctrl => api::send(&mut app.app, scale as f32, &Input::KeyDown { key: &k, code: &code, mods }),
                    _ => false,
                },
            };
            if !took && !scrolled {
                let page = app.app.view().1 as f64 / app.app.zoom() as f64 * 0.9;
                match key {
                    Key::Down => app.app.scroll_by(40.0),
                    Key::Up => app.app.scroll_by(-40.0),
                    Key::PageDown => app.app.scroll_by(page),
                    Key::Space if !page_took_text => app.app.scroll_by(if shift { -page } else { page }),
                    Key::PageUp => app.app.scroll_by(-page),
                    Key::Home => app.app.scroll_by(-1e9),
                    Key::End => app.app.scroll_by(1e9),
                    _ => {}
                }
            }
        }

        blitz_arena::framelog::lap(Cause::Keys, &mut step);
        let mouse = window.get_mouse_pos(MouseMode::Discard).map_or((-1.0, -1.0), |(x, y)| ((x as f64 / scale) as f32, (y as f64 / scale) as f32));
        let in_page = mouse.0 >= 0.0 && !app.over_chrome(mouse.0, mouse.1);
        // The page's view, for api::send: device px from the page area's top-left.
        let dpr = scale as f32;
        let at = (mouse.0 * dpr, (mouse.1 - chrome_h() as f32) * dpr);
        let wheel = |dy: f64| Wheel::Pixels { dx: 0.0, dy: dy * scale };
        if mouse != last_mouse {
            app.chrome_move(mouse.0, mouse.1, was_down[0]);
            if in_page && app.shell.sb_drag.is_none() {
                api::send(&mut app.app, dpr, &Input::PointerMove { x: at.0, y: at.1, mods });
            } else if was_in_page {
                api::send(&mut app.app, dpr, &Input::PointerLeave);
            }
            was_in_page = in_page;
            last_mouse = mouse;
        }
        blitz_arena::framelog::lap(Cause::Pointer, &mut step);
        for (b, button) in [MouseButton::Left, MouseButton::Middle, MouseButton::Right, MouseButton::Back, MouseButton::Forward].into_iter().enumerate() {
            let down = window.get_mouse_down(button);
            if down == was_down[b] {
                continue;
            }
            was_down[b] = down;
            if b >= 3 {
                // The mouse's thumb buttons: history, wherever the pointer is.
                if down {
                    app.app.go(app.app.active, if b == 3 { -1 } else { 1 });
                }
                continue;
            }
            if !down {
                app.chrome_up();
                if std::mem::take(&mut page_press[b]) {
                    api::send(&mut app.app, dpr, &Input::PointerUp { x: at.0, y: at.1, button: BUTTONS[b], mods });
                    if b == 2 && app.app.take_context_menu() {
                        app.page_menu(mouse.0, mouse.1);
                    }
                }
                continue;
            }
            if !app.app.status.is_empty() {
                app.app.clear_status();
                app.app.invalidate_chrome();
            }
            if !in_page {
                app.chrome_down(mouse.0, mouse.1, b as u8);
                continue;
            }
            if b == 0 && app.scrollbar_down(mouse.0, mouse.1) {
                continue;
            }
            app.page_pressed();
            page_press[b] = true;
            api::send(&mut app.app, dpr, &Input::PointerDown { x: at.0, y: at.1, button: BUTTONS[b], mods });
            if b == 1 {
                // Middle click on a link: open it in a background tab.
                if let Some(url) = app.app.link_at(mouse.0, mouse.1 - chrome_h() as f32) {
                    let i = app.app.active;
                    app.open_from_page(&url);
                    app.switch_tab(i);
                }
            }
        }
        // Links and form submissions; Ctrl+click opens a background tab.
        if let Some((i, url)) = app.app.take_navigation() {
            if ctrl {
                let cur = app.app.active;
                app.open_from_page(&url);
                app.switch_tab(cur);
            } else {
                app.app.load(i, url, true);
            }
        }
        blitz_arena::framelog::lap(Cause::Buttons, &mut step);
        if let Some((_, dy)) = window.get_scroll_wheel() {
            if ctrl && in_page {
                app.zoom_step(if dy > 0.0 { 1 } else { -1 });
            } else if !in_page && mouse.0 >= 0.0 {
                app.chrome_wheel(mouse.0, mouse.1, dy);
            } else {
                wheel_left -= dy as f64 * 6.0;
            }
        }
        if wheel_left != 0.0 && in_page && ready {
            // (One step per painted frame.)
            // Smooth-ish scrolling: a third of the remaining distance per frame.
            let step = if wheel_left.abs() < 4.0 { wheel_left } else { (wheel_left / 3.0).round() };
            wheel_left -= step;
            // A page process that does not answer: shown scrolled without it.
            if !(app.app.remote_busy() && blitz_arena::offthread::wheel(mouse.0 * dpr, mouse.1 * dpr, step, true)) {
                api::send(&mut app.app, dpr, &Input::Wheel { x: at.0, y: at.1, delta: wheel(step) });
            }
        } else if !in_page {
            wheel_left = 0.0;
        }
        // Wheel turns the render thread is already showing (src/offthread.rs): all of it now.
        let (alone, view) = blitz_arena::offthread::totals();
        if alone != scrolled_alone {
            let (dview, dwheel) = (view - viewed_alone, (alone - scrolled_alone) - (view - viewed_alone));
            let (x, y) = blitz_arena::offthread::point();
            let y = y as f32 - chrome_h() as f32 * dpr;
            let remote = app.app.remote_tab(app.app.active).is_some();
            if remote {
                let forced = dwheel != 0.0 && blitz_arena::offthread::take_forced();
                app.app.remote_alone((x as f32, y), dpr, dwheel, dview, forced);
            }
            if dview != 0.0 && !remote {
                app.app.scroll_by(dview);
            }
            if dwheel != 0.0 && !remote {
                let before = app.app.scroll_pos(app.app.active);
                api::send(&mut app.app, dpr, &Input::Wheel { x: x as f32, y, delta: wheel(dwheel) });
                // Shown before the page could cancel it (it was busy): it scrolls all the same.
                if blitz_arena::offthread::take_forced() && app.app.scroll_pos(app.app.active) == before {
                    app.app.scroll_by(dwheel);
                }
            }
            (scrolled_alone, viewed_alone) = (alone, view);
            app.app.invalidate_content(); // a frame must say it is applied, whether or not it moved
        }
        blitz_arena::framelog::lap(Cause::Wheel, &mut step);
        app.app.tick_input();
        blitz_arena::framelog::lap(Cause::InputTick, &mut step);
        // Scrolling keys may bypass a busy page only while nothing else wants them.
        let field = app.edit.is_some() || auth.is_some() || app.shell.find.as_ref().is_some_and(|f| f.focused);
        // A page in another process: this loop does not wait for it, and scrolls for its keys
        // above (`remote_busy_keys`).
        let focus = app.app.page_has_focus() || app.app.remote_tab(app.app.active).is_some();
        blitz_arena::offthread::set_keys(!field && !focus);
        // Keep hover and the status-bar link current when the page scrolled under the pointer.
        let scroll = app.app.scroll_pos(app.app.active);
        if scroll != last_scroll {
            last_scroll = scroll;
            if in_page {
                api::send(&mut app.app, dpr, &Input::PointerMove { x: at.0, y: at.1, mods });
            }
        }
        let link = if in_page { app.app.hover_link() } else { None };
        if link != app.hover {
            app.hover = link;
            app.app.invalidate_chrome();
        }
        let c = if in_page {
            app.app.cursor()
        } else if matches!(app.shell.hover.as_deref(), Some("url" | "find-q")) {
            CursorIcon::Text
        } else {
            CursorIcon::Default
        };
        if c != cursor {
            cursor = c;
            window.set_cursor_style(cursor_style(c));
        }

        if autoscroll != 0.0 && ready {
            let before = app.app.scroll_pos(app.app.active);
            let (vw, vh) = app.app.view();
            api::send(&mut app.app, dpr, &Input::Wheel { x: vw as f32 / 2.0 * dpr, y: (vh / 2) as f32 * dpr, delta: wheel(autoscroll) });
            // A content process's scroll is not known here: its page goes one way only.
            if app.app.tab_info(app.app.active).is_some_and(|t| t.life == blitz_arena::api::Life::Live) && app.app.scroll_pos(app.app.active) == before {
                autoscroll = -autoscroll; // bounce at the ends
            }
        }
        blitz_arena::framelog::lap(Cause::Hover, &mut step);
        let t_input = Instant::now();
        // F12 / Inspect: the server starts on first use, for the embedded front end only.
        if let Some(req) = app.shell.inspect.take() {
            if devtools.is_none() {
                devtools = blitz_arena::devtools::Devtools::start(&mut app.app, 0, true, false, blitz_arena::chrome::win::wake_window).map_err(|e| app.app.set_status(e)).ok();
            }
            if let Some(d) = devtools.as_mut() {
                d.open_ui(&mut app.app, req);
            }
        }
        if let Some(d) = devtools.as_mut() {
            d.pump(&mut app.app);
            if d.quit {
                break;
            }
        }
        // Minimized: tabs are hidden (Page Visibility, throttling), nothing is painted, and after
        // HIDDEN_AFTER the renderer drops what is cheap to rebuild; restoring repaints.
        let minimized = blitz_arena::chrome::win::minimized(hwnd);
        // Covered, cloaked, display off or locked for a second: hidden like a minimized window,
        // keeping the renderer. Not while driven by DevTools (gates, screenshots, WPT).
        let was_covered = covered;
        covered = !minimized && devtools.is_none() && throttle.covered(|| blitz_arena::anim::presence::hidden(hwnd as usize));
        if was_covered && !covered {
            app.app.invalidate();
        }
        app.app.set_visible(!minimized && !covered);
        let saver = throttle.saver(blitz_arena::anim::presence::energy_saver);
        blitz_arena::vsync::ENERGY_SAVER.store(saver, std::sync::atomic::Ordering::Relaxed);
        match (minimized, minimized_at) {
            (true, None) => minimized_at = Some(Instant::now()),
            (true, Some(t)) if !trimmed && t.elapsed() >= blitz_arena::engine::HIDDEN_AFTER => {
                if let Some(r) = app.app.renderer.as_mut() {
                    r.trim();
                }
                trimmed = true;
            }
            (false, Some(_)) => {
                restored = Some(Instant::now());
                (minimized_at, trimmed) = (None, false);
                app.app.invalidate();
            }
            _ => {}
        }
        app.app.pump_network();
        app.app.tick_js();
        app.app.auto_sleep();
        {
            let _part = blitz_arena::framelog::scope(blitz_arena::framelog::Part::Sleep);
            app.enforce_live_limit(); // settings: live tabs at most
        }
        {
            let _part = blitz_arena::framelog::scope(blitz_arena::framelog::Part::Checkpoint);
            app.app.checkpoint_session(); // crash safety: session.txt every 30 s when it changed
        }
        app.chrome_tick();
        if app.shell.restart {
            break;
        }
        let t_tick = Instant::now();
        let parts = blitz_arena::framelog::take_parts();
        let causes = blitz_arena::framelog::take_causes();

        // A GPU frame held back for overflowing vello's buffers (render_guard.rs): paint again.
        if app.app.renderer.as_mut().is_some_and(|r| r.take_repaint()) {
            app.app.invalidate();
        }
        // Whatever made another tab active: the window must not keep the last one's page (a
        // renderer that retains regions repaints only what is dirty).
        let tab = app.app.active_tab().id;
        if std::mem::replace(&mut painted_tab, tab) != tab {
            app.app.invalidate();
        }
        // A frame due only to running CSS animations: nothing to paint while they are out of
        // view (they still run and fire events; blitz_arena::anim::damage).
        // They wait while a lower rate would look the same (anim/throttle.rs).
        let mut anim_only = false;
        if ready && app.app.anim_frames.due && !app.app.content_dirty && throttle.wait().is_none() {
            anim_only = true;
            app.app.take_animation_frame();
        }
        if ready && !minimized && !covered {
            app.app.take_remote_animation();
        }
        if anim_only && !app.app.content_dirty {
            throttle.idle(); // outside the viewport: no frame, events at the usual rate
        }
        // Until then the loop sleeps (idle_update), as for a timer.
        let wait = if covered { Some(Duration::from_millis(250)) } else { app.app.anim_frames.due.then(|| throttle.wait()).flatten() };
        let anim_due = wait.map(|d| blitz_arena::jsdom::now_ms() + d.as_secs_f64() * 1e3);
        // Loading: the frame waits while the page has work queued (dirty flags stay set).
        let hold = app.app.content_dirty && app.app.hold_paint();
        let painted = (app.app.content_dirty || app.app.chrome_dirty || app.shell.load_moved) && !minimized && !covered && ready && !hold;
        if painted {
            // SARKO_FRAME_STATS=1 appends the frame-phase medians (tasks/render-perf.md).
            let title = format!("{} - sarko{}{stats_text}", app.app.active_tab().title, if stats_text.is_empty() { "" } else { " " });
            if title != app.shell.title {
                window.set_title(&title);
                app.shell.title = title;
            }
        }
        if app.app.renderer.is_some() {
            // GPU: every region is repainted on each presented frame, but for partial ones
            // (load line, animations). CPU: regions keep their pixels, so only the dirty ones
            // are repainted.
            if painted {
                // Chrome popups (menu, find bar, tooltip, panel) draw over the content region:
                // while one shows or just closed, retained content pixels are stale.
                let overlays = app.shell.has_overlay();
                // Only the load line and spinners moved (25 times a second while anything
                // loads): the toolbar's rows alone, the page is not painted for them.
                let loads_only = app.shell.load_moved
                    && !app.app.content_dirty
                    && !app.app.chrome_dirty
                    && !overlays
                    && !had_overlays
                    && app.app.renderer.as_mut().is_some_and(|r| r.only_region((0, 0, app.app.w as u32, chrome_h() as u32)));
                let all = !loads_only && (!app.app.renderer.as_ref().unwrap().retains_regions() || (app.app.chrome_dirty && (overlays || had_overlays)));
                had_overlays = overlays;
                let chrome_changed = app.app.chrome_dirty;
                if chrome_changed {
                    app.render_chrome(); // rebuilds the chrome documents only
                }
                if app.app.content_dirty || all {
                    app.app.content_painted();
                    app.app.render_content(&mut buf);
                    app.paint_scrollbar(); // drawn over the content region
                    // Windows: the window thread takes wheel turns for the render thread.
                    if cfg!(windows) && app.app.renderer.as_ref().is_some_and(|r| r.scrolls_alone()) {
                        let page = blitz_arena::offthread::page(&app.app, app.scrollbar(), scrolled_alone);
                        if let Some(r) = app.app.renderer.as_mut() {
                            r.set_scroll_page(page);
                        }
                    }
                    let motion = app.app.renderer.as_mut().and_then(|r| r.motion.take());
                    if anim_only {
                        let now = blitz_arena::jsdom::now_ms();
                        let (period, blank) = blitz_arena::vsync::timing(now);
                        let since_blank = blank.map_or(0.0, |v| now - v) - t_frame.elapsed().as_secs_f64() * 1e3;
                        throttle.calm = app.app.anim_frames.calm;
                        throttle.frame(t_frame, motion, app.app.anim_frames.endless, saver, period, since_blank.rem_euclid(period));
                    } else {
                        throttle.reset(); // input, scroll, a DOM change: full rate
                    }
                }
                let t_content = Instant::now();
                if chrome_changed || all || overlays || app.shell.load_moved {
                    app.paint_chrome(); // popups lie over the content just repainted
                }
                let (w, h) = device;
                let r = app.app.renderer.as_mut().unwrap();
                blitz_arena::framelog::turn(t_frame.elapsed());
                let t_present = Instant::now();
                let ok = match r.present() {
                    Some(px) => present_cpu(&mut window, px, w, h, t_frame),
                    None => {
                        // Window surface: present() waits for vsync, which paces painted frames.
                        // minifb's sleep limiter on top beats against it (uneven frame times
                        // while scrolling), so it only paces idle frames.
                        // SARKO_FPS_LIMIT=1 keeps the limiter (A/B, tasks/render-perf.md).
                        window.set_target_fps(if fps_limit { 60 } else { 0 });
                        window.update();
                        window.set_target_fps(60);
                        true
                    }
                };
                app.shell.stats.present_ms = t_present.elapsed().as_secs_f64() * 1000.0;
                if !first_page && !app.app.remote_waiting() {
                    first_page = true;
                    let ms = common::since_process_start_ms();
                    let kind = if cold { "cold" } else { "warm" };
                    log::info!(target: "startup", "first frame {ms:.0} ms ({kind})");
                    blitz_arena::telemetry::event("start", Some(ms), Some(app.app.tab_count() as u64), Some(kind));
                }
                first_frame = true;
                if let Some(t) = restored.take().filter(|_| restore_trace) {
                    log::info!(target: "session", "restore: first frame {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
                }
                app.shell.stats.frame(t_frame.elapsed().as_secs_f64() * 1000.0);
                {
                    let ms = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64() * 1e3;
                    let now = Instant::now();
                    let interval = ms(trace_last, now);
                    trace_last = now;
                    let slow = slow_turn(ms(t_frame, now), &mut slow_logged);
                    if slow || frame_trace.is_some_and(|min| interval > min) {
                        let level = if slow { log::Level::Warn } else { log::Level::Info };
                        let r = app.app.renderer.as_ref().unwrap();
                        let (l, rt) = (r.last, r.render_last);
                        if slow {
                            // Sent as the slowest phase and the frame's work time.
                            let phases = [
                                ("input", ms(t_frame, t_input)),
                                ("resolve", l.resolve),
                                ("paint", ms(t_tick, t_content) - l.resolve),
                                ("chrome", ms(t_content, t_present)),
                                ("handoff", ms(t_present, now)),
                                ("fx", rt.fx),
                                ("compose", rt.compose),
                                ("vello", rt.vello),
                                ("acquire", rt.acquire),
                                ("present", rt.present),
                            ];
                            report_slow(ms(t_frame, now), parts, ms(t_input, t_tick), &phases, blitz_arena::framelog::slow_sleep_steps(&causes));
                        }
                        log::log!(target: "render", level,
                            "frame {interval:.1} ms: input={:.1} js={:.1} [net={:.1} script={:.1} frames={:.1} sleep={:.1} devtools={:.1} checkpoint={:.1}] build={:.1} (resolve={:.1} paint={:.1} sfx={:.1}) chrome={:.1} handoff={:.1} | r_fx={:.1} r_compose={:.1} r_vello={:.1} r_acquire={:.1} r_present={:.1} | gpu={:.1} g_items={:.1} g_compute={:.1} g_frame={:.1} g_filters={:.1}{}",
                            ms(t_frame, t_input),
                            ms(t_input, t_tick),
                            parts[0],
                            parts[1],
                            parts[2],
                            parts[3],
                            parts[4],
                            parts[5],
                            ms(t_tick, t_content),
                            l.resolve,
                            l.scene,
                            l.effects,
                            ms(t_content, t_present),
                            ms(t_present, now),
                            rt.fx,
                            rt.compose,
                            rt.vello,
                            rt.acquire,
                            rt.present,
                            r.gpu_ms(),
                            r.gpu_parts()[0],
                            r.gpu_parts()[1],
                            r.gpu_parts()[2],
                            r.gpu_parts()[3],
                            blitz_arena::framelog::describe(&causes)
                        );
                    }
                }
                if frame_stats {
                    stats_log.push((last_present.elapsed().as_secs_f64() * 1e3, app.app.renderer.as_ref().unwrap().last));
                    last_present = Instant::now();
                    if stats_log.len() == 30 {
                        stats_text = blitz_arena::render::stats_line(&stats_log);
                        log::info!(target: "render", "frame stats: {stats_text}");
                        stats_log.clear();
                    }
                }
                if !ok {
                    break;
                }
            } else {
                blitz_arena::framelog::turn(t_frame.elapsed());
                // A long turn that painted nothing (a tab put to sleep, the render thread behind,
                // a covered window) freezes input all the same: log it too.
                let took = t_frame.elapsed().as_secs_f64() * 1e3;
                if slow_turn(took, &mut slow_logged) {
                    let ms = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64() * 1e3;
                    if !ready {
                        report_slow(took, parts, ms(t_input, t_tick), &[("input", ms(t_frame, t_input))], blitz_arena::framelog::slow_sleep_steps(&causes));
                    }
                    let [net, script, frames, sleep, dt, checkpoint] = parts;
                    log::warn!(target: "render", "turn {took:.1} ms, nothing painted: input={:.1} js={:.1} [net={net:.1} script={script:.1} frames={frames:.1} sleep={sleep:.1} devtools={dt:.1} checkpoint={checkpoint:.1}]{}", ms(t_frame, t_input), ms(t_input, t_tick), blitz_arena::framelog::describe(&causes));
                }
                idle_update(&mut window, t_frame, blitz_arena::caret::earliest(anim_due, blitz_arena::caret::earliest(app.app.next_js_due(), blitz_arena::caret::next_due_ms())), wheel_left != 0.0 || autoscroll != 0.0 || devtools.as_ref().is_some_and(|d| d.polling()) || app.polling() || pending_gpu.is_some() || !ready);
            }
            continue;
        }
        if app.app.content_dirty && !hold {
            app.app.content_painted();
            app.app.render_content(&mut buf);
        }
        if app.app.chrome_dirty {
            app.render_chrome();
            let n = app.app.w * chrome_h();
            buf[..n].copy_from_slice(&app.chrome_buf[..n]);
        }
        if painted {
            if !present_cpu(&mut window, &buf, app.app.w, app.app.h, t_frame) {
                break;
            }
            app.shell.stats.frame(t_frame.elapsed().as_secs_f64() * 1000.0);
        } else {
            idle_update(&mut window, t_frame, blitz_arena::caret::earliest(anim_due, blitz_arena::caret::earliest(app.app.next_js_due(), blitz_arena::caret::next_due_ms())), wheel_left != 0.0 || autoscroll != 0.0 || devtools.as_ref().is_some_and(|d| d.polling()) || app.polling() || pending_gpu.is_some());
        }
    }
    os_win::save_placement(&dir, hwnd);
    let _ = std::fs::write(dir.join("closing"), b""); // see lock_profile
    os_win::hide(hwnd);
    gpu_guard.done(); // a clean exit is no GPU crash, however short the run
    app.app.save_session();
    app.shell.profile.flush(); // history (chrome/profile.rs)
    if let Some(c) = crashes.as_mut() {
        c.healthy(); // after the save: a crash while saving counts
    }
    blitz_arena::logging::clean_exit();
    // No network while the profile is locked: a start right after the close waits for it.
    blitz_arena::telemetry::save();
    // Nothing below writes to the profile: the next start need not wait for this process to be
    // torn down (GPU device, SpiderMonkey, arenas).
    drop(_lock);
    log::debug!(target: "startup", "profile released");
    if app.shell.restart {
        blitz_arena::update::relaunch();
    }
    drop(statics);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_input_keeps_order_and_puts_space_text_first() {
        let input = KeyInput::default();
        let evs = [KeyEv::Char('a' as u32), KeyEv::Char('b' as u32), KeyEv::Down(Key::Enter), KeyEv::Char('\r' as u32), KeyEv::Up(Key::Enter), KeyEv::Char('c' as u32), KeyEv::Down(Key::Space), KeyEv::Char(' ' as u32), KeyEv::Char('d' as u32)];
        input.borrow_mut().extend(evs);
        let got: Vec<String> = take_input(&input, |_| false)
            .into_iter()
            .map(|(_, s)| match s {
                Seg::Text(t) => format!("T{t}"),
                Seg::Down(k) => format!("D{k:?}"),
                Seg::Up(k) => format!("U{k:?}"),
            })
            .collect();
        assert_eq!(got, ["Tab", "DEnter", "UEnter", "Tc ", "DSpace", "Td"]);
        assert!(input.borrow().is_empty());
    }

    #[test]
    fn modifiers_are_the_ones_held_when_the_key_was_typed() {
        let input = KeyInput::default();
        let take = |evs: &[KeyEv], held: Key| {
            input.borrow_mut().extend_from_slice(evs);
            take_input(&input, |k| k == held).into_iter().filter(|(_, s)| matches!(s, Seg::Down(Key::W))).map(|(m, _)| m.ctrl).collect::<Vec<_>>()
        };
        // Ctrl+W pressed and released within one busy turn.
        let tap = [KeyEv::Down(Key::LeftCtrl), KeyEv::Down(Key::W), KeyEv::Up(Key::W), KeyEv::Up(Key::LeftCtrl)];
        assert_eq!(take(&tap, Key::Unknown), [true]);
        // Ctrl down since an earlier turn and released in this one.
        assert_eq!(take(&tap[1..], Key::Unknown), [true]);
        // Ctrl pressed after the W.
        assert_eq!(take(&[KeyEv::Down(Key::W), KeyEv::Down(Key::LeftCtrl)], Key::LeftCtrl), [false]);
    }
}
