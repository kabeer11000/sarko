//! Interaction for the active tab: pointer, wheel, keyboard, focus and text input.
//!
//! Everything goes through Blitz's own `EventDriver`, which keeps :hover / :active /
//! :focus / :focus-visible state, edits <input>/<textarea> text, toggles checkboxes and
//! radios, follows links, submits forms, selects page text, scrolls overflow boxes and the
//! viewport. Every DOM event it dispatches is mirrored to page JS (MouseEvent / KeyboardEvent
//! / ... objects) through a small shim installed next to src/prelude.js, so listeners can
//! read clientX, key, value and call preventDefault().
//!
//! Embedder API (all on `App`, coordinates are window pixels with the content area starting
//! at y = the top inset, like `App::click`):
//!   pointer_move(x, y, mods)          pointer_down(x, y, button, mods)
//!   pointer_up(x, y, button, mods)    pointer_leave()
//!   wheel(x, y, dx, dy)               key_down(key, code, mods) -> bool
//!   key_up(key, code, mods)           text_input(text) -> bool
//!   tick_input()                      take_navigation() -> Option<(tab index, url)>
//!   cursor() -> CursorIcon            hover_link() / link_at(x, y) -> Option<url>
//!   focused() / editable_focus()      set_clipboard_owner(hwnd)
//! `button`: 0 main, 1 middle, 2 right. `key`/`code` are DOM KeyboardEvent.key/.code values
//! ("Enter", "ArrowLeft", "a"; "KeyA"). Call `tick_input` and `take_navigation` once a frame.
//!
//! Split by concern: `pointer` (mouse, wheel, cursor, links), `keyboard` (keys, typing,
//! activation), `focus` (tab order, JS focus()/blur(), scrolling the focus into view),
//! `bridge` (DOM events mirrored to page JS), `clipboard` (system clipboard), `selftest`.

mod bridge;
mod clipboard;
mod focus;
mod keyboard;
mod pointer;
mod selftest;

pub(crate) use bridge::frame_event;
pub(crate) use focus::{autofocus, native as focus_native};
use bridge::{Bridge, ensure_shim};
pub use clipboard::{clip_get, clip_set, set_clipboard_owner, set_clipboard_remote, use_fake_clipboard};
pub use selftest::selftest;

use crate::arena;
use crate::engine::{App, Root};
use blitz_dom::EventDriver;
use blitz_traits::events::{UiEvent, UiEventData};
use blitz_traits::navigation::{NavigationOptions, NavigationProvider};
use blitz_traits::net::Body;
use blitz_traits::shell::{ClipboardError, ShellProvider};
use blitz_traits::time::Timestamp;
pub use cursor_icon::CursorIcon;
use keyboard_types::Modifiers;
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Debug)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    pub(super) fn kt(self) -> Modifiers {
        let mut m = Modifiers::empty();
        m.set(Modifiers::CONTROL, self.ctrl);
        m.set(Modifiers::SHIFT, self.shift);
        m.set(Modifiers::ALT, self.alt);
        m
    }
}

// ---------------------------------------------------------------------------------------
// Process-wide state. Lives on the system heap: anything pushed here from inside a tab
// arena is built under `arena::outside`.

/// Navigations requested by documents (link clicks, form submissions): (tab id, url).
static NAV: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());

/// Queue a document-requested navigation for `take_navigation` (forms stream: GET form
/// submissions go the same way as Blitz's, so the shell's Ctrl+click handling applies).
pub fn queue_navigation(tab: u64, url: String) {
    NAV.lock().unwrap().push((tab, url));
}
pub(super) static REDRAW: AtomicBool = AtomicBool::new(false);
pub(super) static PASTE: AtomicBool = AtomicBool::new(false);

thread_local! {
    pub(super) static BUTTONS: Cell<u8> = const { Cell::new(0) };
    pub(super) static LAST_MOVE: Cell<Option<Instant>> = const { Cell::new(None) };
    /// The pointer's last position in the page area (page_xy window coordinates) and its
    /// modifiers; None after it left. Boundary events for hover changes under a still
    /// pointer are dispatched at it (`flush_hover`).
    pub(super) static LAST_PTR: Cell<Option<(f32, f32, Mods)>> = const { Cell::new(None) };
    /// The document change count at the last `tick_input` hover check.
    pub(super) static HOVER_GEN: Cell<u64> = const { Cell::new(u64::MAX) };
    /// Whether the move being dispatched may reach JS (mousemove/pointermove are throttled).
    pub(super) static MOVE_TO_JS: Cell<bool> = const { Cell::new(true) };
    /// Set when page JS called preventDefault() on the keydown being dispatched.
    pub(super) static KEY_PREVENTED: Cell<bool> = const { Cell::new(false) };
    /// A Tab keydown no listener cancelled: (the `Root` it reached, Shift). `key_down` moves focus.
    pub(super) static TAB: Cell<Option<(usize, bool)>> = const { Cell::new(None) };
    /// A contextmenu event was dispatched and no listener cancelled it (`take_context_menu`).
    pub(super) static CONTEXT_MENU: Cell<bool> = const { Cell::new(false) };
}

pub(super) const MOVE_JS_INTERVAL: Duration = Duration::from_millis(16);

/// The host toolbar's height, for `screenY` (`App::set_insets`).
static SCREEN_TOP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn set_screen_top(top: usize) {
    SCREEN_TOP.store(top, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn now() -> Timestamp {
    static T0: OnceLock<Instant> = OnceLock::new();
    Timestamp::from_duration(T0.get_or_init(Instant::now).elapsed())
}

pub(super) fn rt<'a>(p: *mut Root) -> &'a mut Root {
    unsafe { &mut *p }
}

/// UI Events: when the element under a still pointer changes (layout, DOM change), the
/// boundary events (mouseout/leave, mouseover/enter and their pointer events) fire as for
/// a move, without mousemove. Blitz re-resolves hover after each layout (refresh_hover).
fn flush_hover(p: *mut Root) {
    let Some((x, y, mods)) = LAST_PTR.get() else { return };
    let r = rt(p);
    let ev = pointer::pointer(x, y, r.scroll as f32, blitz_traits::events::MouseEventButton::Main, BUTTONS.get(), mods);
    EventDriver::new(&mut r.doc, Bridge(p)).sarko_flush_hover_change(&ev, now());
}

/// The scroll part of HTML "update the rendering" (jsdom::run_frame): advance the smooth
/// scrolls in flight, dispatch the queued `scroll` / `scrollend` events and settle the promises
/// of the scrolls which ended. A page with none of these returns at once.
pub(crate) fn scroll_steps(p: *mut Root, now: f64) {
    let r = rt(p);
    if !r.doc.sarko_scrolling() {
        return;
    }
    let x = r.doc.viewport_scroll().x;
    r.doc.set_viewport_scroll(blitz_dom::Point { x, y: r.scroll });
    let moved = r.doc.sarko_step_scrolls(now, crate::vsync::period_ms());
    r.scroll = r.doc.viewport_scroll().y;
    r.js.dirty |= moved;
    if r.doc.sarko_has_scroll_events() {
        ensure_shim(r); // the Bridge needs it, and only user input has installed it so far
        crate::jsdom::repaint_if_changed(p, || EventDriver::new(&mut rt(p).doc, Bridge(p)).sarko_flush_scrolls());
    }
    for (id, interrupted) in rt(p).doc.sarko_take_scroll_done() {
        let r = rt(p);
        if r.js.has_ctx() {
            crate::js::call(r.js.ctx(), "__sarko_scroll_done", id as f64, Some(if interrupted { "1" } else { "" }));
        }
    }
}

struct Nav(u64);

impl NavigationProvider for Nav {
    fn navigate_to(&self, o: NavigationOptions) {
        let tab = self.0;
        arena::outside(|| {
            // Forms stream (src/forms): POST submissions become real POST navigations.
            if crate::forms::blitz_navigation(tab, &o) {
                return;
            }
            let mut url = o.url.clone();
            if o.method.as_str() == "POST" {
                // ponytail: no POST document loads in the engine yet; a POSTed form becomes a
                // GET with the fields in the query (works for search forms). Forms carrying a
                // password field are dropped rather than leaking it into a URL.
                if let Body::Form(f) = &o.document_resource {
                    if f.0.iter().any(|e| e.name.to_ascii_lowercase().contains("pass")) {
                        return;
                    }
                    let q = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(f.0.iter().map(|e| (e.name.as_str(), e.value.as_ref()))).finish();
                    url.set_query(Some(&q));
                }
            }
            NAV.lock().unwrap().push((tab, url.to_string()));
        });
    }
}

struct Shell;

impl ShellProvider for Shell {
    fn request_redraw(&self) {
        REDRAW.store(true, Relaxed);
    }
    fn set_clipboard_text(&self, text: String) -> Result<(), ClipboardError> {
        arena::outside(|| clip_set(&text));
        Ok(())
    }
    fn request_clipboard_text(&self) -> Result<(), ClipboardError> {
        PASTE.store(true, Relaxed);
        Ok(())
    }
}

impl App {

    /// Run `f` inside the active tab's arena with Blitz's providers installed, the JS shim
    /// present, viewport scroll and layout current. Syncs the tab's scroll back afterwards
    /// and marks the content dirty when anything visible changed.
    pub(crate) fn with_page<R>(&mut self, f: impl FnOnce(*mut Root) -> R) -> Option<R> {
        let tab = &self.tabs[self.active];
        let (a, r) = (tab.arena()?, tab.root()?);
        let (p, id) = (r as *mut Root, tab.id);
        let before = r.scroll;
        let out = a.enter(|| {
            let r = rt(p);
            r.doc.set_navigation_provider(Arc::new(Nav(id)));
            r.doc.set_shell_provider(Arc::new(Shell));
            ensure_shim(r);
            if r.doc.viewport_scroll().y != r.scroll {
                r.doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: r.scroll });
            }
            crate::anim::resolve(id, &mut r.doc); // advances the animation clock (anim.rs)
            // A panic inside Blitz or a handler must not take the whole browser down.
            let out = catch_unwind(AssertUnwindSafe(|| {
                flush_hover(p);
                f(p)
            }))
            .ok();
            let r = rt(p);
            r.scroll = r.doc.viewport_scroll().y;
            out
        });
        let after = self.tabs[self.active].root().map_or(before, |r| r.scroll);
        if REDRAW.swap(false, Relaxed) || after != before {
            self.content_dirty = true;
        }
        out
    }

    /// After a DOM or layout change under a still pointer: re-resolve hover (Blitz does it
    /// at the end of each resolve) and dispatch the boundary events. Call once a frame.
    pub(super) fn hover_after_changes(&mut self) {
        if LAST_PTR.get().is_none() {
            return;
        }
        let Some(g) = self.tabs[self.active].root().map(|r| r.doc.change_gen()) else { return };
        if HOVER_GEN.replace(g) != g {
            self.with_page(|_| ());
            if let Some(g) = self.tabs[self.active].root().map(|r| r.doc.change_gen()) {
                HOVER_GEN.set(g);
            }
        }
    }

    /// Dispatch a UI event built (inside the arena) from the current viewport scroll.
    pub(super) fn ui(&mut self, make: impl FnOnce(f32) -> UiEventData) {
        self.with_page(|p| {
            let ev = UiEvent::new(make(rt(p).scroll as f32), now());
            EventDriver::new(&mut rt(p).doc, Bridge(p)).handle_ui_event(ev);
            if PASTE.swap(false, Relaxed) {
                if let Some(text) = arena::outside(clip_get) {
                    let text = String::from(text.as_str()); // into the arena
                    EventDriver::new(&mut rt(p).doc, Bridge(p)).handle_ui_event(UiEvent::new(UiEventData::Paste(text), now()));
                }
            }
        });
    }

    /// The latest navigation a document asked for (link, form): (tab index, url).
    pub fn take_navigation(&mut self) -> Option<(usize, String)> {
        let navs = std::mem::take(&mut *NAV.lock().unwrap());
        navs.into_iter().rev().find_map(|(tab, url)| Some((self.tabs.iter().position(|t| t.id == tab)?, url)))
    }
}
