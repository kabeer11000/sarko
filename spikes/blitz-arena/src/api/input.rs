//! Typed input for a view: what `Engine::input` takes. Coordinates and pixel wheel deltas are
//! device pixels of the view; `key`/`code` are DOM KeyboardEvent values ("Enter", "a";
//! "KeyA"); text is layout-mapped characters. Borrowed strings: forwarding an event allocates
//! nothing. The protocol's `InputEvent` (view.rs) converts into this, so window hosts,
//! `send_input` and canvas hosts share one input path.

use super::view::InputEvent;
pub use crate::input::Mods;

/// A wheel line in CSS px (the engine's arrow-key step).
const LINE: f64 = 40.0;

#[derive(Clone, Copy, Debug)]
pub enum Input<'a> {
    PointerMove { x: f32, y: f32, mods: Mods },
    PointerDown { x: f32, y: f32, button: Button, mods: Mods },
    PointerUp { x: f32, y: f32, button: Button, mods: Mods },
    PointerLeave,
    /// Positive `dy` scrolls down (DOM deltaY).
    Wheel { x: f32, y: f32, delta: Wheel },
    KeyDown { key: &'a str, code: &'a str, mods: Mods },
    KeyUp { key: &'a str, code: &'a str, mods: Mods },
    Text(&'a str),
    Ime(Ime<'a>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Button {
    Main = 0,
    Middle = 1,
    Right = 2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wheel {
    /// Device pixels (touchpads, high-resolution wheels).
    Pixels { dx: f64, dy: f64 },
    /// Lines (notched wheels); one line is 40 CSS px.
    Lines { dx: f64, dy: f64 },
}

/// Input method composition. Only `Commit` reaches the page today (as typed text): the engine
/// draws no composition yet, so `Preedit` and `Cancel` are accepted and ignored until it does
/// (tasks/embed.md "Canvas host", open items).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ime<'a> {
    /// The composition so far; `cursor` is a byte range in `text`.
    Preedit { text: &'a str, cursor: Option<(usize, usize)> },
    Commit(&'a str),
    Cancel,
}

impl Input<'_> {
    /// Does this event revive a hibernated view? Presses, wheel, keys and text do; moving or
    /// leaving the pointer and releasing a key do not (a pointer passing over a hibernated
    /// view must not revive it).
    pub fn wakes(&self) -> bool {
        !matches!(self, Input::PointerMove { .. } | Input::PointerLeave | Input::KeyUp { .. } | Input::Ime(Ime::Preedit { .. } | Ime::Cancel))
    }
}

impl Wheel {
    /// (dx, dy) in CSS px of a view at device scale `scale`.
    pub(super) fn css(self, scale: f32) -> (f64, f64) {
        match self {
            Wheel::Pixels { dx, dy } => (dx / scale as f64, dy / scale as f64),
            Wheel::Lines { dx, dy } => (dx * LINE, dy * LINE),
        }
    }
}

impl InputEvent {
    /// The typed event; Err for an unknown `type`.
    pub fn to_input(&self) -> Result<Input<'_>, String> {
        let (x, y, mods) = (self.x, self.y, self.mods());
        let button = match self.button {
            1 => Button::Middle,
            2 => Button::Right,
            _ => Button::Main,
        };
        Ok(match self.kind.as_str() {
            "mouse_move" => Input::PointerMove { x, y, mods },
            "mouse_down" => Input::PointerDown { x, y, button, mods },
            "mouse_up" => Input::PointerUp { x, y, button, mods },
            "mouse_leave" => Input::PointerLeave,
            "wheel" => Input::Wheel { x, y, delta: Wheel::Pixels { dx: self.dx, dy: self.dy } },
            "key_down" => Input::KeyDown { key: &self.key, code: &self.code, mods },
            "key_up" => Input::KeyUp { key: &self.key, code: &self.code, mods },
            "text" => Input::Text(&self.text),
            k => return Err(format!("unknown input type '{k}' (mouse_move, mouse_down, mouse_up, mouse_leave, wheel, key_down, key_up, text)")),
        })
    }
}
