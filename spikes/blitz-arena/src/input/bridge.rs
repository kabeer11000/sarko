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

  let grabbed = null, active = null;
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
  // focus()/blur() are prelude's (ops 1170/1171, input/focus.rs): synchronous, the events
  // below update `active`.
  try { Object.defineProperty(document, 'activeElement', { configurable: true, get: () => active || document.body }); } catch (e) {}

  // Event fields go through the constructor's init dictionary (pageX/offsetX are getters
  // derived from clientX); fields the class does not know are set afterwards.
  const make = (C, type, base, p) => {
    const ev = new C(type, Object.assign(base, p));
    for (const k in p) if (!(k in ev)) ev[k] = p[k];
    ev.isTrusted = true;
    return ev;
  };
  const fire = (t, type, props, C, cancelable) => {
    const ev = make(C || cls(type), type, { bubbles: true, cancelable: cancelable || type === 'keypress', composed: true }, props || {});
    return t.dispatchEvent(ev);
  };
  const downAt = [];
  let auxCount = 0, auxLast = null;
  let pendingInput = null; // [text control, inputType, data] announced by beforeinput
  const TEXTLIKE = /^(text|search|url|tel|email|password|number|)$/;
  const textControl = (t) => !t.disabled && !t.readOnly && (t.localName === 'textarea' || (t.localName === 'input' && TEXTLIKE.test(String(t.getAttribute('type') || '').toLowerCase())));
  const checkable = (t) => t.localName === 'input' && (t.type === 'checkbox' || t.type === 'radio');
  // Blitz pastes into a text control (input/keyboard.rs, the clipboard text read): paste, then
  // beforeinput insertFromPaste; 1 = cancelled.
  globalThis.__sarko_text_paste = (_, text) => {
    const t = active;
    if (!t || !textControl(t)) return 0;
    const dt = new globalThis.DataTransfer();
    dt.setData('text/plain', text);
    if (!fire(t, 'paste', { clipboardData: dt }, globalThis.ClipboardEvent, true)) return 1;
    if (!fire(t, 'beforeinput', { inputType: 'insertFromPaste', data: text, dataTransfer: null, isComposing: false }, IE, true)) return 1;
    pendingInput = [t, 'insertFromPaste', text];
    return 0;
  };
  globalThis.__sarko_iok = () => 1;
  globalThis.__sarko_ipoll = () => 1;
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
      // The edit the keydown's beforeinput announced (Input Events), else typed text.
      const b = pendingInput && pendingInput[0] === t ? pendingInput : null;
      pendingInput = null;
      p.inputType = b ? b[1] : 'insertText';
      if (b) p.data = b[2];
    }
    if (type === 'focus') { active = t; live(t); t.__fv = t.value; }
    if (type === 'blur' && active === t) active = null;
    // UA-dispatched UI events are composed, except the enter/leave and capture events.
    const composed = !/enter$|leave$|pointercapture$/.test(type);
    const ev = make(cls(type), type, { bubbles: d.bubbles, cancelable: d.cancelable, composed, view: window }, p);
    let ok = t.dispatchEvent(ev);
    if (ok && type === 'keydown' && p.key.length === 1 && !p.ctrlKey) ok = fire(t, 'keypress', p);
    // https://w3c.github.io/input-events/#event-type-beforeinput: before a text control's
    // edit (Blitz edits in the keydown's default action, which a cancel prevents).
    // Cut in a text control: the cut event, then beforeinput deleteByCut, before Blitz's cut
    // (https://w3c.github.io/clipboard-apis/#clipboard-actions). Paste: __sarko_text_paste.
    if (ok && type === 'keydown' && p.ctrlKey && !p.altKey && String(p.key).toLowerCase() === 'x' && textControl(t) && d.textSel) {
      const dt = new globalThis.DataTransfer();
      ok = fire(t, 'cut', { clipboardData: dt }, globalThis.ClipboardEvent, true)
        && fire(t, 'beforeinput', { inputType: 'deleteByCut', data: null, dataTransfer: null, isComposing: false }, IE, true);
      pendingInput = ok ? [t, 'deleteByCut', null] : null;
    }
    if (ok && type === 'keydown' && !p.ctrlKey && !p.altKey && textControl(t)) {
      const k = p.key;
      const it = [...k].length === 1 ? 'insertText' : k === 'Backspace' ? 'deleteContentBackward' : k === 'Delete' ? 'deleteContentForward' : k === 'Enter' && t.localName === 'textarea' ? 'insertLineBreak' : null;
      if (it) {
        const data = it === 'insertText' ? k : null;
        pendingInput = [t, it, data];
        ok = fire(t, 'beforeinput', { inputType: it, data, dataTransfer: null, isComposing: false }, IE, true);
        if (!ok) pendingInput = null;
      }
    }
    // https://w3c.github.io/uievents/#event-type-auxclick: a non-primary button press and
    // release (Blitz synthesizes click for the main button only), at the nearest common
    // ancestor of the press and release targets; detail counts quick repeats.
    if (type === 'mousedown') downAt[p.button] = t;
    if (type === 'mouseup' && p.button !== 0 && downAt[p.button]) {
      let c = downAt[p.button];
      downAt[p.button] = null;
      while (c && !c.contains(t)) c = c.parentNode;
      if (c && c.nodeType === 1) {
        const now = performance.now();
        auxCount = auxLast && auxLast[0] === p.button && now - auxLast[1] < 500 ? auxCount + 1 : 1;
        auxLast = [p.button, now];
        fire(c, 'auxclick', Object.assign({}, p, { detail: auxCount }), ME, true);
      }
    }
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
        let mut json = event_json(event);
        // Key events on a text control say whether its editor has a selection (the shim's cut
        // check; selectionStart/End are not wired to the editor yet).
        if matches!(event.data, D::KeyDown(_)) {
            let inner = doc.inner();
            let ti = inner.get_node(target).and_then(|n| n.element_data()).and_then(|e| e.text_input_data());
            let sel = ti.and_then(|t| t.editor.selected_text()).is_some_and(|s| !s.is_empty());
            drop(inner);
            if sel {
                json.insert_str(json.len() - 1, r#","textSel":true"#);
            }
        }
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
            let code = if k.code == keyboard_types::Code::Unidentified { String::new() } else { k.code.to_string() };
            jstr(&mut p, &code);
            let location = match k.location {
                keyboard_types::Location::Left => 1,
                keyboard_types::Location::Right => 2,
                keyboard_types::Location::Numpad => 3,
                _ => 0,
            };
            let _ = write!(
                p,
                r#","keyCode":{0},"which":{0},"charCode":{1},"repeat":{2},"isComposing":false,"location":{3},"#,
                k.key.legacy_keycode(),
                k.key.legacy_charcode(),
                k.is_auto_repeating,
                location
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
