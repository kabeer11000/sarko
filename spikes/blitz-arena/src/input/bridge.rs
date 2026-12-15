//! DOM events mirrored to page JS: the shim that builds MouseEvent / KeyboardEvent / ...
//! objects (live .value/.checked, activeElement, focus()/blur(), change and keypress), and
//! the `EventHandler` that forwards every event Blitz's driver dispatches.

use super::{KEY_PREVENTED, MOVE_TO_JS, rt};
use crate::engine::Root;
use crate::js;
use blitz_dom::{Document, EventDriver, EventHandler, NodeId};
use blitz_traits::events::{DomEvent, DomEventData as D, EventState, PointerCoords, UiEvent};
use keyboard_types::Modifiers;
use std::fmt::Write as _;

// ---------------------------------------------------------------------------------------
// JS side: event objects with the usual fields, live .value/.checked, activeElement,
// focus()/blur(), change and keypress events. Installed once per context.

pub(super) const SHIM: &str = r#"(function () {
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
  // The node a window listener sees as the target of an event at `id` (retargeted out of
  // shadow trees). Was a dispatch of '__sarko_grab' per input event, which walked the event
  // path and missed `window.on__sarko_grab` (a named-property lookup: a document query).
  const wrapId = globalThis.__sarko_wrap;
  const node = (id) => {
    if (!wrapId) { grabbed = null; globalThis.__sarko_event(id, '__sarko_grab'); return grabbed; }
    let t = wrapId(id);
    while (t && t.getRootNode) { const r = t.getRootNode(); if (!r || !r.host) break; t = r.host; }
    return t;
  };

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
  owner('focus').focus = function () {
    if (typeof this.__sarko_id !== 'number') return;
    req = this.__sarko_id + 16;
    if (globalThis.__sarko_focus_host) globalThis.__sarko_focus_host(this); // src/editing: caret into a host
  };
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

pub(super) fn ctx(r: &Root) -> *mut js::Context {
    r.js.ctx as *mut js::Context
}

pub(super) fn ensure_shim(r: &Root) {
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
pub(super) struct Bridge(pub(super) *mut Root);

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
