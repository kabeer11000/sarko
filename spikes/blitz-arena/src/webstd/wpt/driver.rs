//! testdriver.js for WPT pages: tests/wpt/sarko-testdriver-vendor.js queues input steps as
//! numbers (protocol in that file); the worker reads them between event-loop turns and plays
//! them through the engine's own input methods (input.rs `App::pointer_*`, `key_*`, `wheel`),
//! the same path real input takes, never OS input.

use crate::engine::{App, CHROME_H};
use crate::input::Mods;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Driver {
    steps: VecDeque<[f64; 6]>,
    wait_until: Option<Instant>,
    mods: Mods,
    at: (f32, f32),
}

/// Call a global function of tab `i`'s page; 0 when it does not exist (no testdriver loaded).
fn call(app: &App, i: usize, name: &str, a: f64) -> f64 {
    let tab = &app.tabs[i];
    let (Some(arena), Some(root)) = (tab.arena(), tab.root()) else { return 0.0 };
    if !root.js.has_ctx() {
        return 0.0;
    }
    arena.enter(|| crate::js::call(root.js.ctx as *mut crate::js::Context, name, a, None))
}

/// WebDriver key values: the Private Use Area codes for named keys (with the physical
/// key's `code`, as WebDriver's key tables give it), else the character.
fn key(cp: u32) -> (String, String) {
    let (named, code) = match cp {
        0xE003 => ("Backspace", "Backspace"),
        0xE004 => ("Tab", "Tab"),
        0xE006 => ("Enter", "NumpadEnter"),
        0xE007 => ("Enter", "Enter"),
        0xE008 => ("Shift", "ShiftLeft"),
        0xE050 => ("Shift", "ShiftRight"),
        0xE009 => ("Control", "ControlLeft"),
        0xE051 => ("Control", "ControlRight"),
        0xE00A => ("Alt", "AltLeft"),
        0xE052 => ("Alt", "AltRight"),
        0xE03D => ("Meta", "MetaLeft"),
        0xE053 => ("Meta", "MetaRight"),
        0xE00C => ("Escape", "Escape"),
        0xE00D => (" ", "Space"),
        0xE00E => ("PageUp", "PageUp"),
        0xE00F => ("PageDown", "PageDown"),
        0xE010 => ("End", "End"),
        0xE011 => ("Home", "Home"),
        0xE012 => ("ArrowLeft", "ArrowLeft"),
        0xE013 => ("ArrowUp", "ArrowUp"),
        0xE014 => ("ArrowRight", "ArrowRight"),
        0xE015 => ("ArrowDown", "ArrowDown"),
        0xE016 => ("Insert", "Insert"),
        0xE017 => ("Delete", "Delete"),
        _ => {
            let c = char::from_u32(cp).unwrap_or('\0');
            // US layout physical keys for letters, digits and space.
            let code = match c {
                'a'..='z' | 'A'..='Z' => format!("Key{}", c.to_ascii_uppercase()),
                '0'..='9' => format!("Digit{c}"),
                ' ' => "Space".into(),
                _ => String::new(),
            };
            return (if c == '\0' { String::new() } else { c.to_string() }, code);
        }
    };
    (named.to_string(), code.to_string())
}

impl Driver {
    /// Take newly queued steps from tab `i` and play what is due.
    pub fn tick(&mut self, app: &mut App, i: usize) {
        let n = call(app, i, "__sarko_td_len", 0.0) as usize;
        if n > 0 {
            let v: Vec<f64> = (0..n).map(|k| call(app, i, "__sarko_td_at", k as f64)).collect();
            call(app, i, "__sarko_td_clear", 0.0);
            self.steps.extend(v.chunks_exact(6).map(|c| [c[0], c[1], c[2], c[3], c[4], c[5]]));
        }
        while self.wait_until.is_none_or(|t| Instant::now() >= t) {
            self.wait_until = None;
            let Some(s) = self.steps.pop_front() else { break };
            self.play(app, s);
            if s[5] != 0.0 {
                call(app, i, "__sarko_td_done", s[5]);
            }
        }
        app.tick_input();
    }

    fn play(&mut self, app: &mut App, s: [f64; 6]) {
        let (x, y) = (s[1] as f32, s[2] as f32 + CHROME_H as f32);
        match s[0] as u32 {
            1 => {
                self.at = (x, y);
                app.pointer_move(x, y, self.mods);
            }
            2 => app.pointer_down(self.at.0, self.at.1, s[1] as u8, self.mods),
            3 => app.pointer_up(self.at.0, self.at.1, s[1] as u8, self.mods),
            op @ (4 | 5) => {
                let (k, code) = key(s[1] as u32);
                let down = op == 4;
                match k.as_str() {
                    "Shift" => self.mods.shift = down,
                    "Control" => self.mods.ctrl = down,
                    "Alt" => self.mods.alt = down,
                    _ => {}
                }
                if down {
                    app.key_down(&k, &code, self.mods);
                } else {
                    app.key_up(&k, &code, self.mods);
                }
            }
            6 => self.wait_until = Some(Instant::now() + Duration::from_millis(s[1].max(0.0) as u64)),
            // input.rs takes OS wheel deltas (positive = up); WebDriver deltas are scroll offsets.
            7 => app.wheel(x, y, -s[3], -s[4]),
            _ => {}
        }
    }
}
