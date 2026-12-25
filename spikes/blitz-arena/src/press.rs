//! Press feedback while the engine is busy (tasks/todo.md, "UI thread", step C): a left press
//! on a tab or button gets an outline at once, from the window thread and the render thread,
//! and keeps it until the engine shows a frame made after it took the click.
//!
//! - The engine publishes the pressable boxes of each built chrome (`publish`).
//! - The window thread hit tests a press (`down`) and wakes the render thread.
//! - The window thread calls `take` when the engine collects that press; each presented frame
//!   carries `taken()` of that moment, and a frame older than the press keeps the outline.
//!
//! Only numbers on the system heap cross threads: no arena is entered here (invariant 5).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

/// x, y, w, h in window device px.
pub type Rect = (u32, u32, u32, u32);

struct State {
    hits: Vec<Rect>,
    line: u32,
    rgb: u32,
    /// The last press on a box.
    mark: (u64, Rect),
    at: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { hits: Vec::new(), line: 0, rgb: 0, mark: (0, (0, 0, 0, 0)), at: None });
static TAKEN: AtomicU64 = AtomicU64::new(0);
static SEQ: AtomicU64 = AtomicU64::new(0);

/// A number for one input of the window thread; `take` it when the engine has collected it.
pub fn next() -> u64 {
    SEQ.fetch_add(1, Relaxed) + 1
}

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The engine: where a press can land (later boxes are on top), the outline's width (device
/// px) and colour. `hits` must be on the system heap.
pub fn publish(hits: Vec<Rect>, line: u32, rgb: u32) {
    let mut s = state();
    (s.hits, s.line, s.rgb) = (hits, line, rgb);
}

/// The window thread: a left press at device point (x, y). Its number if it hit a box, else 0.
pub fn down(x: f32, y: f32) -> u64 {
    let seq = {
        let mut s = state();
        let hit = s.hits.iter().rev().find(|r| x >= r.0 as f32 && x < (r.0 + r.2) as f32 && y >= r.1 as f32 && y < (r.1 + r.3) as f32).copied();
        let Some(rect) = hit else { return 0 };
        s.mark = (next(), rect);
        s.at = Some(Instant::now());
        s.mark.0
    };
    crate::offthread::wake();
    seq
}

/// Milliseconds since the last press on a box.
pub(crate) fn age_ms() -> f64 {
    state().at.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3)
}

/// The engine collected press `seq`: frames painted from now on include it.
pub fn take(seq: u64) {
    TAKEN.fetch_max(seq, Relaxed);
}

pub fn taken() -> u64 {
    TAKEN.load(Relaxed)
}

/// What to draw over a frame that carries `acked`: the press's number, the outline's four
/// strips and their colour.
pub fn outline(acked: u64) -> Option<(u64, [Rect; 4], u32)> {
    let s = state();
    let (seq, (x, y, w, h)) = s.mark;
    let t = s.line.min(w / 2).min(h / 2);
    (seq > acked && t > 0).then(|| (seq, [(x, y, w, t), (x, y + h - t, w, t), (x, y, t, h), (x + w - t, y, t, h)], s.rgb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_is_outlined_until_a_frame_made_after_the_engine_took_it() {
        publish(vec![(0, 0, 100, 30), (80, 0, 20, 30)], 2, 0x2f6fde);
        assert_eq!(down(200.0, 5.0), 0);
        let a = down(90.0, 5.0); // the box on top
        assert_eq!(outline(taken()).map(|o| (o.0, o.1[0])), Some((a, (80, 0, 20, 2))));
        let b = down(10.0, 5.0);
        take(a); // the engine is one click behind: the later press stays outlined
        assert_eq!(outline(taken()).map(|o| o.0), Some(b));
        take(b);
        assert!(outline(taken()).is_none());
    }
}
