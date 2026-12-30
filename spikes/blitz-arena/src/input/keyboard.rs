//! Keyboard input: keydown/keyup through Blitz's driver (which edits <input>/<textarea> and
//! handles clipboard shortcuts), Enter/Space activation of the focused element, typed text.

use super::focus::focus_order;
use super::bridge::{ctx, ensure_shim};
use super::{Bridge, KEY_PREVENTED, Mods, PASTE, clip_get, now, rt};
use crate::arena;
use crate::engine::{App, Root};
use crate::ipc::{mods_to_bits, Msg};
use crate::js;
use blitz_dom::{BaseDocument, EventDriver, NodeId, local_name};
use blitz_traits::events::{BlitzKeyEvent, DomEvent, DomEventData as D, EventDispatchSource, KeyState, UiEvent, UiEventData};
use keyboard_types::{Code, Key, Location, NamedKey};
use std::str::FromStr;
use std::sync::atomic::Ordering::Relaxed;

fn key_event(key: &str, code: &str, mods: Mods, state: KeyState) -> BlitzKeyEvent {
    let key = Key::from_str(key).unwrap_or(Key::Named(NamedKey::Unidentified));
    let text = match &key {
        Key::Character(s) if !mods.ctrl => Some(s.as_str().into()),
        _ => None,
    };
    // UI Events KeyboardEvent.location, from the physical key.
    let location = if code.ends_with("Left") && code != "ArrowLeft" {
        Location::Left
    } else if code.ends_with("Right") && code != "ArrowRight" {
        Location::Right
    } else if code.starts_with("Numpad") {
        Location::Numpad
    } else {
        Location::Standard
    };
    BlitzKeyEvent {
        key,
        code: Code::from_str(code).unwrap_or(Code::Unidentified),
        modifiers: mods.kt(),
        location,
        is_auto_repeating: false,
        is_composing: false,
        state,
        text,
    }
}

/// The physical key (UI Events KeyboardEvent.code) and Shift state that type `c` on a US
/// layout. Typed text arrives as characters (WM_CHAR, CDP insertText), without the key that
/// made them; pages read code/shiftKey/keyCode from the keydown (shortcut matchers, games).
/// ponytail: US layout only; other layouts get the US key for ASCII and "" otherwise. Carry the
/// scan code from WM_KEYDOWN with the character if a non-US layout ever matters.
pub(super) fn us_code(c: char) -> (&'static str, bool) {
    const LETTERS: [&str; 26] = ["KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ"];
    const DIGITS: [&str; 10] = ["Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9"];
    match c {
        'a'..='z' => (LETTERS[(c as u8 - b'a') as usize], false),
        'A'..='Z' => (LETTERS[(c as u8 - b'A') as usize], true),
        '0'..='9' => (DIGITS[(c as u8 - b'0') as usize], false),
        ')' => ("Digit0", true),
        '!' => ("Digit1", true),
        '@' => ("Digit2", true),
        '#' => ("Digit3", true),
        '$' => ("Digit4", true),
        '%' => ("Digit5", true),
        '^' => ("Digit6", true),
        '&' => ("Digit7", true),
        '*' => ("Digit8", true),
        '(' => ("Digit9", true),
        ' ' => ("Space", false),
        '-' => ("Minus", false),
        '_' => ("Minus", true),
        '=' => ("Equal", false),
        '+' => ("Equal", true),
        '[' => ("BracketLeft", false),
        '{' => ("BracketLeft", true),
        ']' => ("BracketRight", false),
        '}' => ("BracketRight", true),
        '\\' => ("Backslash", false),
        '|' => ("Backslash", true),
        ';' => ("Semicolon", false),
        ':' => ("Semicolon", true),
        '\'' => ("Quote", false),
        '"' => ("Quote", true),
        ',' => ("Comma", false),
        '<' => ("Comma", true),
        '.' => ("Period", false),
        '>' => ("Period", true),
        '/' => ("Slash", false),
        '?' => ("Slash", true),
        '`' => ("Backquote", false),
        '~' => ("Backquote", true),
        _ => ("", false),
    }
}

/// A key in the focused editing host (contenteditable): its editing command with
/// beforeinput/input, caret movement, clipboard (src/editing, webstd/selection.js).
fn edit_key(p: *mut Root, key: &str, mods: Mods) -> bool {
    let r = rt(p);
    if !r.js.has_ctx() || !crate::editing::caret::editable(r) {
        return false;
    }
    let bits = mods.ctrl as u8 | (mods.shift as u8) << 1 | (mods.alt as u8) << 2;
    js::call(ctx(r), "__sarko_edit_key", bits as f64, Some(key)) != 0.0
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

impl App {

    /// Key pressed. Returns true if the page took it (a listener prevented it, an editable
    /// element is focused, or it moved focus / activated the focused element), in which case
    /// the shell should not apply its own binding (e.g. scrolling).
    pub fn key_down(&mut self, key: &str, code: &str, mods: Mods) -> bool {
        crate::caret::reset(); // solid caret while typing
        if key == "Escape" && crate::dnd::cancel(self) {
            return true;
        }
        if self.remote_input(|| Msg::KeyDown { key: key.into(), code: code.into(), mods: mods_to_bits(mods) }) {
            return true; // the process scrolls for keys its page does not take
        }
        KEY_PREVENTED.set(false);
        let is_tab = key == "Tab";
        let first_tab = is_tab && self.focused().is_none();
        let mut activated = false;
        let mut edited = false;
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
            // The event reached a focused frame's document (frame_event); so do the default
            // actions: paste, Enter/Space activation and contenteditable editing.
            let focused = crate::frames::focused_document(p);
            if focused != p {
                crate::jsdom::ensure_ctx(focused);
                ensure_shim(rt(focused));
            }
            let p = focused;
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
                    // paste / beforeinput first (input/bridge.rs); a cancel skips the paste.
                    let r = rt(p);
                    let prevented = r.js.has_ctx() && js::call(ctx(r), "__sarko_text_paste", 0.0, Some(&text)) != 0.0;
                    if !prevented {
                        EventDriver::new(&mut rt(p).doc, Bridge(p)).handle_ui_event(UiEvent::new(UiEventData::Paste(text), now()));
                    }
                }
            }
            if !KEY_PREVENTED.get() && !activated {
                edited = edit_key(p, key, mods);
            }
        });
        if is_tab {
            self.scroll_focus_into_view();
        }
        if edited {
            self.content_dirty = true;
        }
        KEY_PREVENTED.get() || is_tab || activated || edited || self.editable_focus()
    }

    pub fn key_up(&mut self, key: &str, code: &str, mods: Mods) {
        if self.remote_input(|| Msg::KeyUp { key: key.into(), code: code.into(), mods: mods_to_bits(mods) }) {
            return;
        }
        self.ui(|_| UiEventData::KeyUp(key_event(key, code, mods, KeyState::Released)));
    }

    /// Typed text (already layout-mapped characters, no control characters): one
    /// keydown/keypress/input/keyup sequence per character. Returns true if the page took it.
    pub fn text_input(&mut self, text: &str) -> bool {
        crate::caret::reset();
        if self.remote_input(|| Msg::Text { text: text.into(), mods: 0 }) {
            return true;
        }
        let mut took = false;
        for c in text.chars().filter(|c| !c.is_control()) {
            let mut b = [0u8; 4];
            let s = c.encode_utf8(&mut b);
            let (code, shift) = us_code(c);
            let mods = Mods { shift, ..Mods::default() };
            took |= self.key_down(s, code, mods);
            self.key_up(s, code, mods);
        }
        took
    }

}
