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
//! at y = CHROME_H, like `App::click`):
//!   pointer_move(x, y, mods)          pointer_down(x, y, button, mods)
//!   pointer_up(x, y, button, mods)    pointer_leave()
//!   wheel(x, y, dx, dy)               key_down(key, code, mods) -> bool
//!   key_up(key, code, mods)           text_input(text) -> bool
//!   tick_input()                      take_navigation() -> Option<(tab index, url)>
//!   cursor() -> CursorIcon            hover_link() / link_at(x, y) -> Option<url>
//!   focused() / editable_focus()      set_clipboard_owner(hwnd)
//! `button`: 0 main, 1 middle, 2 right. `key`/`code` are DOM KeyboardEvent.key/.code values
//! ("Enter", "ArrowLeft", "a"; "KeyA"). Call `tick_input` and `take_navigation` once a frame.

use crate::arena;
use crate::engine::{App, CHROME_H, Root, outside_copy};
use crate::js;
use blitz_dom::{BaseDocument, Document, EventDriver, EventHandler, NodeId, local_name};
use blitz_traits::events::{
    BlitzKeyEvent, BlitzPointerEvent, BlitzPointerId, BlitzWheelDelta, BlitzWheelEvent, BlitzWheelPhase, BlitzWheelSource, DomEvent,
    DomEventData as D, EventDispatchSource, EventState, KeyState, MouseEventButton, MouseEventButtons, PointerCoords, UiEvent, UiEventData,
};
use blitz_traits::navigation::{NavigationOptions, NavigationProvider};
use blitz_traits::net::Body;
use blitz_traits::shell::{ClipboardError, ShellProvider};
use blitz_traits::time::Timestamp;
pub use cursor_icon::CursorIcon;
use keyboard_types::{Code, Key, Location, Modifiers, NamedKey};
use std::cell::Cell;
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Debug)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    fn kt(self) -> Modifiers {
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
static REDRAW: AtomicBool = AtomicBool::new(false);
static PASTE: AtomicBool = AtomicBool::new(false);
static CLIP_OWNER: AtomicUsize = AtomicUsize::new(0);
static FAKE_CLIP: Mutex<Option<String>> = Mutex::new(None);
static FAKE_CLIP_ON: AtomicBool = AtomicBool::new(false);

thread_local! {
    static BUTTONS: Cell<u8> = const { Cell::new(0) };
    static LAST_MOVE: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Whether the move being dispatched may reach JS (mousemove/pointermove are throttled).
    static MOVE_TO_JS: Cell<bool> = const { Cell::new(true) };
    /// Set when page JS called preventDefault() on the keydown being dispatched.
    static KEY_PREVENTED: Cell<bool> = const { Cell::new(false) };
}

const MOVE_JS_INTERVAL: Duration = Duration::from_millis(16);

fn now() -> Timestamp {
    static T0: OnceLock<Instant> = OnceLock::new();
    Timestamp::from_duration(T0.get_or_init(Instant::now).elapsed())
}

fn rt<'a>(p: *mut Root) -> &'a mut Root {
    unsafe { &mut *p }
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

/// Window that owns clipboard writes (Win32 needs one for SetClipboardData).
pub fn set_clipboard_owner(hwnd: usize) {
    CLIP_OWNER.store(hwnd, Relaxed);
}

/// Tests: keep the clipboard in memory instead of touching the user's.
pub fn use_fake_clipboard() {
    FAKE_CLIP_ON.store(true, Relaxed);
}

// ponytail: off Windows the clipboard is in-process only; X11/Wayland selections come with a
// native window layer (tasks/linux-port.md).
pub fn clip_set(s: &str) {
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

// ---------------------------------------------------------------------------------------
// JS side: event objects with the usual fields, live .value/.checked, activeElement,
// focus()/blur(), change and keypress events. Installed once per context.

const SHIM: &str = r#"(function () {
  if (globalThis.__sarko_iok) return;
  const EP = Object.getPrototypeOf(document);
  const Ev = globalThis.Event;
  const mk = (name, base) => {
    if (typeof globalThis[name] !== 'function') {
      globalThis[name] = class extends base {
        constructor(t, i) { super(t, i); if (i) for (const k in i) if (!(k in this)) this[k] = i[k]; }
      };
    }
    return globalThis[name];
  };
  const UI = mk('UIEvent', Ev), ME = mk('MouseEvent', UI), PE = mk('PointerEvent', ME), WE = mk('WheelEvent', ME);
  const KE = mk('KeyboardEvent', UI), FE = mk('FocusEvent', UI), IE = mk('InputEvent', UI);
  for (const C of [ME, KE]) if (!C.prototype.getModifierState) {
    C.prototype.getModifierState = function (k) { return !!({ Control: this.ctrlKey, Shift: this.shiftKey, Alt: this.altKey, Meta: this.metaKey })[k]; };
  }
  const cls = (t) => t.startsWith('pointer') ? PE
    : t.startsWith('mouse') || t === 'click' || t === 'dblclick' || t === 'contextmenu' ? ME
    : t === 'wheel' ? WE : t.startsWith('key') ? KE
    : t.startsWith('focus') || t === 'blur' ? FE : t === 'input' ? IE : Ev;

  let grabbed = null, active = null, req = 1;
  window.addEventListener('__sarko_grab', (e) => { grabbed = e.target; });
  const node = (id) => { grabbed = null; globalThis.__sarko_event(id, '__sarko_grab'); return grabbed; };

  // Live .value / .checked: own accessors on the element wrapper, falling back to the
  // inherited ones (whatever class page code or platform.js put in the chain).
  const inherited = (o, k) => { for (let p = Object.getPrototypeOf(o); p; p = Object.getPrototypeOf(p)) { const d = Object.getOwnPropertyDescriptor(p, k); if (d) return d; } return null; };
  const live = (t) => {
    if (Object.prototype.hasOwnProperty.call(t, '__v')) return;
    const vd = inherited(t, 'value'), cd = inherited(t, 'checked');
    Object.defineProperty(t, '__v', { writable: true, value: undefined });
    Object.defineProperty(t, '__c', { writable: true, value: undefined });
    if (vd && vd.get) Object.defineProperty(t, 'value', { configurable: true,
      get() { return this.__v !== undefined ? this.__v : vd.get.call(this); },
      set(v) { this.__v = undefined; if (vd.set) vd.set.call(this, v); } });
    if (cd && cd.get) Object.defineProperty(t, 'checked', { configurable: true,
      get() { return this.__c !== undefined ? this.__c : cd.get.call(this); },
      set(v) { this.__c = !!v; if (cd.set) cd.set.call(this, v); } });
  };
  // focus()/blur() live wherever the element class chain defines them.
  const owner = (k) => { for (let p = Object.getPrototypeOf(document.documentElement || document); p; p = Object.getPrototypeOf(p)) if (Object.prototype.hasOwnProperty.call(p, k)) return p; return EP; };
  owner('focus').focus = function () { if (typeof this.__id === 'number') req = this.__id + 16; };
  owner('blur').blur = function () { if (active === this) req = 2; };
  try { Object.defineProperty(document, 'activeElement', { configurable: true, get: () => active || document.body }); } catch (e) {}

  // Event fields go through the constructor's init dictionary (pageX/offsetX are getters
  // derived from clientX); fields the class does not know are set afterwards.
  const make = (C, type, base, p) => {
    const ev = new C(type, Object.assign(base, p));
    for (const k in p) if (!(k in ev)) ev[k] = p[k];
    ev.isTrusted = true;
    return ev;
  };
  const fire = (t, type, props, C) => {
    const ev = make(C || cls(type), type, { bubbles: true, cancelable: type === 'keypress' }, props || {});
    return t.dispatchEvent(ev);
  };
  const checkable = (t) => t.localName === 'input' && (t.type === 'checkbox' || t.type === 'radio');
  globalThis.__sarko_iok = () => 1;
  globalThis.__sarko_ipoll = () => { const r = req; req = 1; return r; };
  // Returns 1 if the default action was prevented.
  globalThis.__sarko_input = (id, json) => {
    const d = JSON.parse(json);
    const t = node(id);
    if (!t) return 0;
    const type = d.type, p = d.p;
    if (type === 'input') {
      if (checkable(t)) {
        if (t.type === 'radio' && t.name) for (const o of document.querySelectorAll('input')) if (o.name === t.name) { live(o); o.__c = false; }
        live(t);
        t.__c = d.value === 'true';
      } else { live(t); t.__v = d.value; }
      p.inputType = 'insertText';
    }
    if (type === 'focus') { active = t; live(t); t.__fv = t.value; }
    if (type === 'blur' && active === t) active = null;
    const ev = make(cls(type), type, { bubbles: d.bubbles, cancelable: d.cancelable, view: window }, p);
    let ok = t.dispatchEvent(ev);
    if (ok && type === 'keydown' && p.key.length === 1 && !p.ctrlKey) ok = fire(t, 'keypress', p);
    if (type === 'input' && checkable(t)) fire(t, 'change', {}, Ev);
    if (type === 'blur' && t.__fv !== undefined && t.value !== t.__fv) fire(t, 'change', {}, Ev);
    if (type === 'blur') t.__fv = undefined;
    return ok ? 0 : 1;
  };
})();"#;

fn ctx(r: &Root) -> *mut js::Context {
    r.js.ctx as *mut js::Context
}

fn ensure_shim(r: &Root) {
    if r.js.has_ctx() && js::call(ctx(r), "__sarko_iok", 0.0, None) == 0.0 {
        js::eval(ctx(r), SHIM, "sarko:input");
    }
}

/// iframes (src/frames.rs): a UI event Blitz forwarded into a frame's document runs through
/// that document's own driver, mirrored to the frame's JS realm.
pub(crate) fn frame_event(p: *mut Root, ev: UiEvent) {
    ensure_shim(rt(p));
    EventDriver::new(&mut rt(p).doc, Bridge(p)).handle_ui_event(ev);
}

/// Mirrors every DOM event the driver dispatches to page JS.
struct Bridge(*mut Root);

impl EventHandler for Bridge {
    fn handle_event(&mut self, _chain: &[NodeId], event: &mut DomEvent, doc: &mut dyn Document, state: &mut EventState) {
        let r = rt(self.0);
        if !r.js.has_ctx() {
            return;
        }
        match &event.data {
            D::Resize(_) | D::Ime(_) | D::AppleStandardKeybinding(_) | D::TouchStart(_) | D::TouchMove(_) | D::TouchEnd(_) | D::TouchCancel(_) => return,
            D::PointerMove(_) | D::MouseMove(_) if !MOVE_TO_JS.get() => return,
            _ => {}
        }
        let target = event.target;
        if std::env::var_os("SARKO_INPUT_DEBUG").is_some() && matches!(event.data, D::Focus(_) | D::Blur(_)) {
            eprintln!("input: {} {:?}", event.name(), target);
        }
        let id = if target == doc.inner().root_node().id { 0.0 } else { target.as_u64() as f64 };
        let json = event_json(event);
        let prevented = js::call(ctx(r), "__sarko_input", id, Some(&json)) != 0.0;
        if prevented {
            state.prevent_default();
            if matches!(event.data, D::KeyDown(_)) {
                KEY_PREVENTED.set(true);
            }
            if matches!(event.data, D::MouseDown(_)) {
                crate::dnd::mousedown_prevented(); // dnd: no drag from a cancelled mousedown
            }
        }
        // A listener removed the target: skip the default action, it would index a dead node.
        if doc.inner().get_node(target).is_none() {
            state.prevent_default();
        }
    }
}

fn jstr(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn mods_json(p: &mut String, m: Modifiers) {
    let _ = write!(p, r#""ctrlKey":{},"shiftKey":{},"altKey":{},"metaKey":{}"#, m.ctrl(), m.shift(), m.alt(), m.meta());
}

fn coords_json(p: &mut String, c: &PointerCoords, element: (f32, f32)) {
    let _ = write!(
        p,
        r#""clientX":{},"clientY":{},"pageX":{},"pageY":{},"screenX":{},"screenY":{},"x":{},"y":{},"offsetX":{},"offsetY":{},"#,
        c.client_x, c.client_y, c.page_x, c.page_y, c.screen_x, c.screen_y, c.client_x, c.client_y, element.0, element.1
    );
}

fn event_json(e: &DomEvent) -> String {
    let mut p = String::new();
    let mut value = String::new();
    match &e.data {
        D::PointerMove(ev)
        | D::PointerDown(ev)
        | D::PointerUp(ev)
        | D::PointerCancel(ev)
        | D::GotPointerCapture(ev)
        | D::LostPointerCapture(ev)
        | D::PointerEnter(ev)
        | D::PointerLeave(ev)
        | D::PointerOver(ev)
        | D::PointerOut(ev)
        | D::MouseMove(ev)
        | D::MouseDown(ev)
        | D::MouseUp(ev)
        | D::MouseEnter(ev)
        | D::MouseLeave(ev)
        | D::MouseOver(ev)
        | D::MouseOut(ev)
        | D::Click(ev)
        | D::ContextMenu(ev)
        | D::DoubleClick(ev) => {
            coords_json(&mut p, &ev.coords, (ev.element.x, ev.element.y));
            let detail = if matches!(e.data, D::DoubleClick(_)) { 2 } else { 1 };
            // DOM pointerId = Blitz id + 1, so the mouse is 1 as in Chromium (platform.js maps back
            // for setPointerCapture).
            let kind = match ev.id.kind() {
                blitz_traits::events::PointerKind::Mouse => "mouse",
                blitz_traits::events::PointerKind::Pen => "pen",
                _ => "touch",
            };
            let _ = write!(
                p,
                r#""button":{},"buttons":{},"pointerId":{},"pointerType":"{kind}","isPrimary":{},"detail":{detail},"#,
                ev.button as i32,
                ev.buttons.bits(),
                ev.id.as_i32() + 1,
                ev.is_primary
            );
            mods_json(&mut p, ev.mods);
        }
        D::Wheel(w) => {
            coords_json(&mut p, &w.coords, (w.element.x, w.element.y));
            let (dx, dy) = w.delta.to_pixels(20.0);
            let _ = write!(p, r#""deltaX":{},"deltaY":{},"deltaZ":0,"deltaMode":0,"buttons":{},"#, -dx, -dy, w.buttons.bits());
            mods_json(&mut p, w.mods);
        }
        D::KeyDown(k) | D::KeyUp(k) | D::KeyPress(k) => {
            p.push_str(r#""key":"#);
            jstr(&mut p, &k.key.to_string());
            p.push_str(r#","code":"#);
            jstr(&mut p, &k.code.to_string());
            let _ = write!(
                p,
                r#","keyCode":{0},"which":{0},"charCode":{1},"repeat":{2},"isComposing":false,"location":0,"#,
                k.key.legacy_keycode(),
                k.key.legacy_charcode(),
                k.is_auto_repeating
            );
            mods_json(&mut p, k.modifiers);
        }
        D::Input(i) => {
            value.push_str(r#","value":"#);
            jstr(&mut value, &i.value);
        }
        _ => {}
    }
    let mut out = String::new();
    let _ = write!(out, r#"{{"type":"{}","bubbles":{},"cancelable":{},"p":{{{p}}}{value}}}"#, e.name(), e.bubbles, e.cancelable);
    out
}

fn pointer(x: f32, y: f32, scroll: f32, button: MouseEventButton, buttons: u8, mods: Mods) -> BlitzPointerEvent {
    let cy = y - CHROME_H as f32;
    BlitzPointerEvent {
        id: BlitzPointerId::MOUSE,
        is_primary: true,
        coords: PointerCoords { page_x: x, page_y: cy + scroll, screen_x: x, screen_y: y, client_x: x, client_y: cy },
        button,
        buttons: MouseEventButtons::from_bits_truncate(buttons),
        mods: mods.kt(),
        details: Default::default(),
        element: Default::default(),
        active_pointers: Default::default(),
    }
}

fn button_of(b: u8) -> (MouseEventButton, u8) {
    match b {
        1 => (MouseEventButton::Auxiliary, 4),
        2 => (MouseEventButton::Secondary, 2),
        _ => (MouseEventButton::Main, 1),
    }
}

fn key_event(key: &str, code: &str, mods: Mods, state: KeyState) -> BlitzKeyEvent {
    let key = Key::from_str(key).unwrap_or(Key::Named(NamedKey::Unidentified));
    let text = match &key {
        Key::Character(s) if !mods.ctrl => Some(s.as_str().into()),
        _ => None,
    };
    BlitzKeyEvent {
        key,
        code: Code::from_str(code).unwrap_or(Code::Unidentified),
        modifiers: mods.kt(),
        location: Location::Standard,
        is_auto_repeating: false,
        is_composing: false,
        state,
        text,
    }
}

/// Focusable elements in tree order (tabindex >= 0, not disabled).
fn focus_order(doc: &BaseDocument) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        if let Some(el) = n.element_data() {
            let tab_ok = el.attr(local_name!("tabindex")).and_then(|v| v.trim().parse::<i32>().ok()).is_none_or(|t| t >= 0);
            if n.is_focussable() && tab_ok && el.attr(local_name!("disabled")).is_none() {
                out.push(id);
            }
        }
        stack.extend(n.children.iter().rev());
    }
    out
}

/// Whether Enter / Space on this focused element act like a click.
fn activates(doc: &BaseDocument, id: NodeId, space: bool) -> bool {
    let Some(el) = doc.get_node(id).and_then(|n| n.element_data()) else { return false };
    let ty = el.attr(local_name!("type")).unwrap_or("").to_ascii_lowercase();
    match el.name.local.as_ref() {
        "a" => !space && el.attr(local_name!("href")).is_some(),
        "button" | "summary" => true,
        "input" => matches!(ty.as_str(), "checkbox" | "radio" | "submit" | "button" | "reset") && (space || !matches!(ty.as_str(), "checkbox" | "radio")),
        _ => false,
    }
}

fn link_of(doc: &BaseDocument, mut n: NodeId) -> Option<String> {
    loop {
        let node = doc.get_node(n)?;
        if node.element_data().is_some_and(|el| el.name.local == local_name!("a")) {
            if let Some(href) = node.attr(local_name!("href")) {
                let href = href.trim();
                if href.starts_with('#') || href.to_ascii_lowercase().starts_with("javascript:") {
                    return None;
                }
                return Some(outside_copy(doc.url().join(href).ok()?.as_str()));
            }
        }
        n = node.parent?;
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
            let out = catch_unwind(AssertUnwindSafe(|| f(p))).ok();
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

    /// Dispatch a UI event built (inside the arena) from the current viewport scroll.
    fn ui(&mut self, make: impl FnOnce(f32) -> UiEventData) {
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

    pub fn pointer_move(&mut self, x: f32, y: f32, mods: Mods) {
        if crate::dnd::moved(self, x, y, mods) {
            return; // an HTML drag runs (src/dnd)
        }
        let (x, y) = self.page_xy(x, y); // zoom/DPI (src/chrome)
        let ok = LAST_MOVE.get().is_none_or(|t| t.elapsed() >= MOVE_JS_INTERVAL);
        if ok {
            LAST_MOVE.set(Some(Instant::now()));
        }
        MOVE_TO_JS.set(ok);
        let b = BUTTONS.get();
        self.ui(|s| UiEventData::PointerMove(pointer(x, y, s, MouseEventButton::Main, b, mods)));
        MOVE_TO_JS.set(true);
    }

    pub fn pointer_down(&mut self, x: f32, y: f32, button: u8, mods: Mods) {
        crate::dnd::press(self, x, y, button); // a press may start an HTML drag (src/dnd)
        let (x, y) = self.page_xy(x, y);
        let (btn, bit) = button_of(button);
        BUTTONS.set(BUTTONS.get() | bit);
        let b = BUTTONS.get();
        self.ui(|s| UiEventData::PointerDown(pointer(x, y, s, btn, b, mods)));
        crate::dnd::pressed(self);
    }

    pub fn pointer_up(&mut self, x: f32, y: f32, button: u8, mods: Mods) {
        let (_, bit) = button_of(button);
        BUTTONS.set(BUTTONS.get() & !bit);
        if crate::dnd::released(self, x, y, button, mods) {
            return; // the drop of an HTML drag (src/dnd)
        }
        let (x, y) = self.page_xy(x, y);
        let (btn, _) = button_of(button);
        let b = BUTTONS.get();
        self.ui(|s| UiEventData::PointerUp(pointer(x, y, s, btn, b, mods)));
    }

    /// An HTML drag took the pointer over (src/dnd): pointercancel; :active and capture end.
    pub(crate) fn pointer_cancel(&mut self, x: f32, y: f32) {
        let (x, y) = self.page_xy(x, y);
        let b = BUTTONS.get();
        self.ui(|s| UiEventData::PointerCancel(pointer(x, y, s, MouseEventButton::Main, b, Mods::default())));
    }

    /// The pointer left the page area (into the chrome or out of the window).
    pub fn pointer_leave(&mut self) {
        crate::dnd::cancel(self);
        BUTTONS.set(0);
        self.ui(|s| UiEventData::PointerLeave(pointer(-1.0, -1.0, s, MouseEventButton::Main, 0, Mods::default())));
    }

    /// Wheel at (x, y) by (dx, dy) pixels; positive dy scrolls down (DOM deltaY). Scrolls the
    /// innermost scrollable box under the pointer, chaining to the viewport.
    pub fn wheel(&mut self, x: f32, y: f32, dx: f64, dy: f64) {
        let (x, y) = self.page_xy(x, y);
        let b = BUTTONS.get();
        self.ui(|s| {
            let ptr = pointer(x, y, s, MouseEventButton::Main, b, Mods::default());
            UiEventData::Wheel(BlitzWheelEvent {
                delta: BlitzWheelDelta::Pixels(-dx, -dy),
                phase: BlitzWheelPhase::Moved,
                source: BlitzWheelSource::Wheel,
                coords: ptr.coords,
                buttons: ptr.buttons,
                mods: ptr.mods,
                element: Default::default(),
            })
        });
    }

    /// Key pressed. Returns true if the page took it (a listener prevented it, an editable
    /// element is focused, or it moved focus / activated the focused element), in which case
    /// the shell should not apply its own binding (e.g. scrolling).
    pub fn key_down(&mut self, key: &str, code: &str, mods: Mods) -> bool {
        if key == "Escape" && crate::dnd::cancel(self) {
            return true;
        }
        KEY_PREVENTED.set(false);
        let is_tab = key == "Tab";
        let first_tab = is_tab && self.focused().is_none();
        let mut activated = false;
        self.with_page(|p| {
            let doc = &mut rt(p).doc;
            if first_tab {
                // Blitz moves focus relative to the focused node: start from the first/last.
                let order = focus_order(doc);
                if let Some(&id) = if mods.shift { order.last() } else { order.first() } {
                    doc.set_focus_to(id);
                }
                EventDriver::new(&mut rt(p).doc, Bridge(p)).flush_pending_events();
                return;
            }
            let ev = UiEvent::new(UiEventData::KeyDown(key_event(key, code, mods, KeyState::Pressed)), now());
            EventDriver::new(&mut rt(p).doc, Bridge(p)).handle_ui_event(ev);
            let doc = &mut rt(p).doc;
            let space = key == " ";
            if !KEY_PREVENTED.get() && (space || key == "Enter") && !mods.ctrl {
                if let Some(id) = doc.get_focussed_node_id().filter(|&id| activates(doc, id, space)) {
                    let data = doc.get_node(id).unwrap().synthetic_click_event_data(mods.kt());
                    let click = DomEvent::new(id, D::Click(data), EventDispatchSource::UserAgent, now());
                    EventDriver::new(&mut rt(p).doc, Bridge(p)).handle_dom_event(click);
                    activated = true;
                }
            }
            if PASTE.swap(false, Relaxed) {
                if let Some(text) = arena::outside(clip_get) {
                    let text = String::from(text.as_str());
                    EventDriver::new(&mut rt(p).doc, Bridge(p)).handle_ui_event(UiEvent::new(UiEventData::Paste(text), now()));
                }
            }
        });
        if is_tab {
            self.scroll_focus_into_view();
        }
        KEY_PREVENTED.get() || is_tab || activated || self.editable_focus()
    }

    pub fn key_up(&mut self, key: &str, code: &str, mods: Mods) {
        self.ui(|_| UiEventData::KeyUp(key_event(key, code, mods, KeyState::Released)));
    }

    /// Typed text (already layout-mapped characters, no control characters): one
    /// keydown/keypress/input/keyup sequence per character. Returns true if the page took it.
    pub fn text_input(&mut self, text: &str) -> bool {
        let mut took = false;
        for c in text.chars().filter(|c| !c.is_control()) {
            let mut b = [0u8; 4];
            let s = c.encode_utf8(&mut b);
            took |= self.key_down(s, "", Mods::default());
            self.key_up(s, "", Mods::default());
        }
        took
    }

    /// Run focus()/blur() requests made by page JS. Call once per frame.
    pub fn tick_input(&mut self) {
        crate::dnd::os_tick(self); // drags from other applications (src/dnd)
        let tab = &self.tabs[self.active];
        let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return };
        if !r.js.has_ctx() {
            return;
        }
        let p = r as *mut Root;
        let req = a.enter(|| {
            let r = rt(p);
            let v = js::call(ctx(r), "__sarko_ipoll", 0.0, None);
            if v == 0.0 {
                js::eval(ctx(r), SHIM, "sarko:input");
            }
            v
        });
        if std::env::var_os("SARKO_INPUT_DEBUG").is_some() && req != 1.0 {
            eprintln!("input: focus request {req}");
        }
        if req == 2.0 || req >= 16.0 {
            self.with_page(|p| {
                let doc = &mut rt(p).doc;
                if req == 2.0 {
                    doc.clear_focus();
                } else {
                    let id = NodeId::from_u64((req - 16.0) as u64);
                    if doc.get_node(id).is_some() {
                        doc.set_focus_to(id);
                    }
                }
                EventDriver::new(&mut rt(p).doc, Bridge(p)).flush_pending_events();
            });
            self.content_dirty = true;
            self.scroll_focus_into_view();
        }
    }

    /// The latest navigation a document asked for (link, form): (tab index, url).
    pub fn take_navigation(&mut self) -> Option<(usize, String)> {
        let navs = std::mem::take(&mut *NAV.lock().unwrap());
        navs.into_iter().rev().find_map(|(tab, url)| Some((self.tabs.iter().position(|t| t.id == tab)?, url)))
    }

    /// The focused element (Blitz reports the root element when nothing is focused).
    pub fn focused(&self) -> Option<NodeId> {
        let doc = &self.tabs[self.active].root()?.doc;
        doc.get_focussed_node_id().filter(|&id| doc.try_root_element().is_none_or(|r| r.id != id))
    }

    /// Whether the focused element takes typing (<input>, <textarea>).
    pub fn editable_focus(&self) -> bool {
        let Some(r) = self.tabs[self.active].root() else { return false };
        r.doc.get_focussed_node_id().and_then(|id| r.doc.get_node(id)).and_then(|n| n.element_data()).is_some_and(|e| e.text_input_data().is_some())
    }

    /// CSS cursor over the hovered element.
    pub fn cursor(&self) -> CursorIcon {
        if let Some(c) = crate::dnd::cursor() {
            return c;
        }
        let tab = &self.tabs[self.active];
        match (tab.arena(), tab.root()) {
            (Some(a), Some(r)) => a.enter(|| r.doc.get_cursor()).unwrap_or(CursorIcon::Default),
            _ => CursorIcon::Default,
        }
    }

    /// URL of the link under the pointer (status bar).
    pub fn hover_link(&self) -> Option<String> {
        let tab = &self.tabs[self.active];
        let (a, r) = (tab.arena()?, tab.root()?);
        a.enter(|| link_of(&r.doc, r.doc.get_hover_node_id()?))
    }

    /// URL of the link at window coordinates (middle-click, ctrl+click).
    pub fn link_at(&self, x: f32, y: f32) -> Option<String> {
        let (x, y) = self.page_xy(x, y);
        let tab = &self.tabs[self.active];
        let (a, r) = (tab.arena()?, tab.root()?);
        a.enter(|| {
            let hit = r.doc.hit(x, y - CHROME_H as f32 + r.scroll as f32)?;
            link_of(&r.doc, hit.node_id)
        })
    }

    fn scroll_focus_into_view(&mut self) {
        let Some(id) = self.focused() else { return };
        self.with_page(|p| {
            let doc = &mut rt(p).doc;
            let (Some(rect), vh) = (doc.get_client_bounding_rect(id), doc.viewport().logical_size().1 as f64) else { return };
            let dy = if rect.y < 0.0 {
                rect.y - 24.0
            } else if rect.y + rect.height > vh {
                (rect.y + rect.height - vh + 24.0).min(rect.y)
            } else {
                return;
            };
            doc.scroll_viewport_by(0.0, -dy);
        });
    }
}

// ---------------------------------------------------------------------------------------
// Headless check: `browser --selftest --interaction`.

pub fn selftest(app: &mut App) -> bool {
    use_fake_clipboard();
    let path = crate::tests_dir().join("interaction.html");
    let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
    app.new_tab(&url);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) && (app.tabs[0].doc_req.is_some() || app.tabs[0].root().is_none_or(|r| !r.js.has_ctx())) {
        app.pump_network();
        app.tick_js();
        std::thread::sleep(Duration::from_millis(10));
    }
    let w = app.w;
    let mut buf = vec![0u32; app.w * app.h];
    let mut render = |app: &mut App| {
        app.content_dirty = false;
        app.render_content(&mut buf);
        buf.clone()
    };
    let px = |b: &[u32], x: f32, y: f32| b[y as usize * w + x as usize] & 0xffffff;
    fn doc_of(app: &App) -> &BaseDocument {
        &app.tabs[0].root().unwrap().doc
    }
    fn id(app: &App, s: &str) -> NodeId {
        doc_of(app).get_element_by_id(s).unwrap()
    }
    // Window coordinates of an element's centre.
    fn at(app: &App, s: &str) -> (f32, f32) {
        let r = doc_of(app).get_client_bounding_rect(id(app, s)).unwrap();
        ((r.x + r.width / 2.0) as f32, (r.y + r.height / 2.0) as f32 + CHROME_H as f32)
    }
    fn log(app: &App) -> String {
        doc_of(app).get_node(id(app, "log")).unwrap().text_content()
    }
    fn value(app: &App, n: NodeId) -> String {
        let t = doc_of(app).get_node(n).and_then(|n| n.element_data()).and_then(|e| e.text_input_data());
        t.map(|t| t.editor.raw_text().to_string()).unwrap_or_default()
    }
    fn clip() -> Option<String> {
        FAKE_CLIP.lock().unwrap().clone()
    }
    fn eval(app: &App, src: &str) -> bool {
        let (a, r) = (app.tabs[0].arena().unwrap(), app.tabs[0].root().unwrap());
        a.enter(|| js::eval(ctx(r), src, "selftest"))
    }
    let mut fails = 0;
    let mut check = |name: &str, ok: bool, detail: String| {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            fails += 1;
        }
    };
    let none = Mods::default();

    let b = render(app);
    let (hx, hy) = at(app, "hov");
    check("initial colour", px(&b, hx, hy) == 0x0000ff, format!("{:06x}", px(&b, hx, hy)));
    app.pointer_move(hx, hy, none);
    let dirty = app.content_dirty;
    let b = render(app);
    check(":hover repaints", dirty && px(&b, hx, hy) == 0xff0000, format!("{:06x}", px(&b, hx, hy)));
    std::thread::sleep(MOVE_JS_INTERVAL);
    app.pointer_move(hx + 5.0, hy, none);
    check("no repaint while hover target unchanged", !app.content_dirty, String::new());
    check("mouseover/mouseenter to JS", log(app).contains("over,enter"), log(app));

    let (ax, ay) = at(app, "act");
    app.pointer_move(ax, ay, none);
    app.pointer_down(ax, ay, 0, none);
    let b = render(app);
    check(":active while pressed", px(&b, ax, ay) == 0xffff00, format!("{:06x}", px(&b, ax, ay)));
    app.pointer_up(ax, ay, 0, none);
    let b = render(app);
    check(":active cleared", px(&b, ax, ay) == 0x008000, format!("{:06x}", px(&b, ax, ay)));
    check("mousedown/pointerup/click (MouseEvent)", log(app).contains("leave,down0,pupmouse,clickM"), log(app));

    let (tx, ty) = at(app, "txt");
    app.pointer_move(tx, ty, none);
    app.pointer_down(tx, ty, 0, none);
    app.pointer_up(tx, ty, 0, none);
    let txt = id(app, "txt");
    check("click focuses input", app.focused() == Some(txt) && app.editable_focus(), format!("{:?}", app.focused()));
    let b = render(app);
    check(":focus style", px(&b, tx + 140.0, ty) == 0xffc8c8, format!("{:06x}", px(&b, tx + 140.0, ty)));
    check("cursor over input is text", app.cursor() == CursorIcon::Text, format!("{:?}", app.cursor()));
    app.text_input("hiz");
    check("typing, input events, JS preventDefault", log(app).contains("focus,input=h,input=hi,blockz"), log(app));
    app.key_down("Backspace", "Backspace", none);
    app.key_down("a", "KeyA", Mods { ctrl: true, ..none });
    app.key_down("c", "KeyC", Mods { ctrl: true, ..none });
    check("ctrl+A ctrl+C copies", clip().as_deref() == Some("h"), format!("{:?}", clip()));
    app.key_down("End", "End", none);
    app.key_down("v", "KeyV", Mods { ctrl: true, ..none });
    app.text_input("é");
    check("ctrl+V pastes, unicode typing", value(app, txt) == "hhé", value(app, txt));
    app.key_down("ArrowLeft", "ArrowLeft", Mods { shift: true, ..none });
    app.key_down("x", "KeyX", Mods { ctrl: true, ..none });
    check("shift+arrow selection, ctrl+X", value(app, txt) == "hh" && clip().as_deref() == Some("é"), value(app, txt));

    app.key_down("Tab", "Tab", none);
    let chk = id(app, "chk");
    check("Tab moves focus", app.focused() == Some(chk), format!("{:?}", app.focused()));
    check("blur + change on leaving edited input", log(app).contains("tab,blur,change"), log(app));
    app.text_input(" ");
    check("Space toggles focused checkbox", log(app).contains("chk=true"), log(app));
    app.key_down("Tab", "Tab", Mods { shift: true, ..none });
    check("Shift+Tab moves back", app.focused() == Some(txt), format!("{:?}", app.focused()));
    app.key_down("Enter", "Enter", none);
    let nav = app.take_navigation();
    check(
        "Enter submits form (GET)",
        nav.as_ref().is_some_and(|(_, u)| u == "https://example.invalid/search?q=hh&c=on"),
        format!("{nav:?}"),
    );

    let (lx, ly) = at(app, "lnk");
    app.pointer_move(lx - 80.0, ly, none);
    check("cursor: pointer on link", app.cursor() == CursorIcon::Pointer, format!("{:?}", app.cursor()));
    check("hover_link", app.hover_link().as_deref() == Some("https://example.invalid/page"), format!("{:?}", app.hover_link()));
    app.pointer_down(lx - 80.0, ly, 0, none);
    app.pointer_up(lx - 80.0, ly, 0, none);
    let nav = app.take_navigation();
    check("link click navigates", nav.as_ref().is_some_and(|(_, u)| u == "https://example.invalid/page"), format!("{nav:?}"));
    app.pointer_down(lx - 80.0, ly, 2, none);
    app.pointer_up(lx - 80.0, ly, 2, none);
    check("right click does not navigate", app.take_navigation().is_none(), String::new());

    let (bx, by) = at(app, "box");
    app.pointer_move(bx, by, none);
    app.wheel(bx, by, 0.0, 60.0);
    let boxy = doc_of(app).get_node(id(app, "box")).unwrap().scroll_offset().y;
    let page = app.tabs[0].root().unwrap().scroll;
    check("wheel scrolls overflow box, not page", boxy == 60.0 && page == 0.0, format!("box {boxy} page {page}"));
    app.pointer_move(hx, hy, none);
    app.wheel(hx, hy, 0.0, 100.0);
    let page = app.tabs[0].root().unwrap().scroll;
    check("wheel scrolls page", page == 100.0, format!("page {page}"));
    let (_, sy) = at(app, "sel");
    app.pointer_move(30.0, sy, none);
    let hovered = doc_of(app).get_hover_node_id();
    check("hit testing uses page coordinates after scroll", hovered == Some(id(app, "sel")), format!("{hovered:?}"));
    let (sx0, sy0) = (8.0, sy);
    app.pointer_move(sx0, sy0, none);
    app.pointer_down(sx0, sy0, 0, none);
    app.pointer_move(sx0 + 60.0, sy0, none);
    app.pointer_move(sx0 + 120.0, sy0, none);
    app.pointer_up(sx0 + 120.0, sy0, 0, none);
    let sel = doc_of(app).get_selected_text().unwrap_or_default();
    check("drag selects page text", !sel.trim().is_empty(), format!("{sel:?}"));
    app.key_down("c", "KeyC", Mods { ctrl: true, ..none });
    check("ctrl+C copies page selection", clip().as_deref() == Some(sel.as_str()), String::new());

    eval(app, "document.getElementById('txt').focus()");
    app.tick_input();
    let tag = |app: &App| app.focused().and_then(|n| doc_of(app).get_node(n)).and_then(|n| n.element_data()).map(|e| e.name.local.to_string());
    check("JS el.focus()", app.focused() == Some(txt), format!("{:?} {:?}", app.focused(), tag(app)));
    let active = eval(app, "if (document.activeElement.id !== 'txt' || document.getElementById('txt').value !== 'hh') throw new Error('active/value')");
    check("document.activeElement and live .value", active, String::new());
    eval(app, "document.activeElement.blur()");
    app.tick_input();
    check("JS el.blur()", app.focused().is_none(), format!("{:?} {:?}", app.focused(), tag(app)));

    // Pointer capture: after setPointerCapture on pointerdown, moves far outside the element
    // still reach it, with gotpointercapture / lostpointercapture (dragging on panes.kabeers).
    eval(app, "window.__cap = []; const ca = document.getElementById('act'); ca.addEventListener('pointerdown', (e) => { ca.setPointerCapture(e.pointerId); __cap.push('down:' + e.pointerId + ':' + ca.hasPointerCapture(e.pointerId)); }); ca.addEventListener('gotpointercapture', () => __cap.push('got')); ca.addEventListener('pointermove', () => __cap.push('move')); ca.addEventListener('lostpointercapture', () => __cap.push('lost'));");
    let (ax, ay) = at(app, "act");
    app.pointer_move(ax, ay, none);
    app.pointer_down(ax, ay, 0, none);
    app.tick_js();
    std::thread::sleep(MOVE_JS_INTERVAL);
    app.pointer_move(ax + 300.0, ay + 150.0, none);
    app.tick_js();
    app.pointer_up(ax + 300.0, ay + 150.0, 0, none);
    app.tick_js();
    app.pointer_move(ax + 310.0, ay + 150.0, none);
    app.tick_js();
    let cap = eval(app, "if (!(__cap.includes('down:1:true') && __cap.includes('got') && __cap.includes('move') && __cap.includes('lost'))) throw new Error(JSON.stringify(__cap))");
    check("pointer capture retargets moves outside the element", cap, String::new());
    println!("interaction: {} failed", fails);
    fails == 0
}
