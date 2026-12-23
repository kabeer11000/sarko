//! Caret blink for text inputs and editing hosts. The phase lives in a plain flag that
//! blitz-paint reads (SARKO_CARET_HIDDEN); nothing goes into tab arenas. The caret is solid
//! right after typing or clicking and then blinks at the system rate (GetCaretBlinkTime;
//! "no blink" in Windows settings keeps it solid). Repaints happen only while the active tab
//! has a focused text control or caret, so an idle page still costs nothing. Test modes never
//! blink (pixel comparisons across processes must not catch different phases).

use crate::engine::App;
use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

thread_local! {
    /// Start of the current phase.
    static SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn hidden() -> bool {
    blitz_paint::SARKO_CARET_HIDDEN.load(Relaxed)
}

fn set_hidden(h: bool) {
    blitz_paint::SARKO_CARET_HIDDEN.store(h, Relaxed);
}

thread_local! {
    /// `period`, computed once on the UI thread (outside arenas: called from the browser loop).
    static PERIOD: Cell<Option<Option<Duration>>> = const { Cell::new(None) };
}

/// The system blink half-period; None when blinking is off (system setting or test mode).
fn period() -> Option<Duration> {
    if let Some(p) = PERIOD.get() {
        return p;
    }
    let p = system_period();
    PERIOD.set(Some(p));
    p
}

fn system_period() -> Option<Duration> {
    if std::env::args().any(|a| a.starts_with("--selftest") || a == "--probe" || a == "--headless") {
        return None;
    }
    #[cfg(windows)]
    {
        // SAFETY: plain Win32 query without arguments.
        let ms = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() };
        if ms == 0 || ms == u32::MAX {
            return None; // INFINITE: the user turned blinking off
        }
        Some(Duration::from_millis(ms as u64))
    }
    // ponytail: other platforms use the common 530 ms; read gtk-cursor-blink-time (Linux) and
    // NSTextInsertionPointBlinkPeriodOn/Off (macOS) when those ports land.
    #[cfg(not(windows))]
    Some(Duration::from_millis(530))
}

/// Typing, clicking or moving the caret: show it solid and restart the phase.
pub fn reset() {
    set_hidden(false);
    SINCE.set(Some(Instant::now()));
}

/// Whether the active tab has something that shows a caret: a focused text input/textarea
/// or a contenteditable caret.
fn editing(app: &App) -> bool {
    let Some(r) = app.tabs.get(app.active).and_then(|t| t.root()) else { return false };
    let doc = &r.doc;
    doc.caret.is_some() || doc.get_focussed_node_id().and_then(|id| doc.get_node(id)).and_then(|n| n.element_data()).is_some_and(|e| e.text_input_data().is_some())
}

/// One loop turn: flip the phase when due. True when the page must repaint. `window_active`
/// false (another window has focus) keeps the caret solid and stops the timer.
pub fn tick(app: &App, window_active: bool) -> bool {
    let Some(p) = period().filter(|_| window_active && editing(app)) else {
        let was = hidden();
        set_hidden(false);
        SINCE.set(None);
        return was;
    };
    let now = Instant::now();
    match SINCE.get() {
        None => {
            SINCE.set(Some(now));
            false
        }
        Some(t) if now.duration_since(t) >= p => {
            set_hidden(!hidden());
            SINCE.set(Some(now));
            true
        }
        Some(_) => false,
    }
}

/// When the next flip is due, in jsdom::now_ms milliseconds (the loop's idle wait), None
/// when no caret is blinking.
pub fn next_due_ms() -> Option<f64> {
    let (t, p) = (SINCE.get()?, period()?);
    let left = p.saturating_sub(t.elapsed()).as_secs_f64() * 1000.0;
    Some(crate::jsdom::now_ms() + left)
}

/// `a` or `b`, whichever is earlier.
pub fn earliest(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}
