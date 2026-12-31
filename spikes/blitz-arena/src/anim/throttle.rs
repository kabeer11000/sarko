//! How often frames that are due only to running CSS animations are painted (browser.rs), as a
//! divisor of the display refresh: every n-th vertical blank (tasks/render-experiments.md,
//! throttling policy). Scroll, input, video and DOM changes repaint through `content_dirty` and
//! reset to n = 1; finite animations and transitions are never slowed. Endless ones are when
//! the display is faster than 75 Hz, in energy saver (30 fps), or when the composited element
//! moves so little that the difference cannot be seen. A window nobody can see is not painted
//! at all. SARKO_ANIM_THROTTLE=0 turns all of it off, =saver forces energy saver (A/B).
//!
//! ponytail: the step is measured from the last frames, not sampled over the whole iteration;
//! animations are sampled at the time they are resolved, not at the blank they are shown on.

use std::time::{Duration, Instant};

/// A slower rate is taken only after the faster one was not needed for this long.
const DOWN_AFTER: Duration = Duration::from_secs(1);
/// The window is hidden after this long with nobody seeing it.
const HIDDEN_AFTER: Duration = Duration::from_secs(1);
/// Largest change between two presented frames of a slowed animation (to be tuned by eye).
const MAX_STEP_PX: f64 = 0.5;
const MAX_STEP_ALPHA: f64 = 2.0 / 255.0;

/// The composited element of one frame: its corners in window px and its alpha.
#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub quad: [f64; 8],
    pub alpha: f32,
}

#[derive(Default)]
pub struct Throttle {
    /// The last composited element and when.
    last: Option<(Instant, Motion)>,
    next: Option<Instant>,
    divisor: u32,
    /// The animations are small and slow (anim/damage.rs `calm`).
    pub calm: bool,
    /// Since when a larger divisor has been wanted.
    slower_since: Option<Instant>,
    /// Energy saver and when it was read.
    saver: Option<(Instant, bool)>,
    /// When visibility was last asked, and since when the answer has been "hidden".
    asked: Option<Instant>,
    hidden_since: Option<Instant>,
}

fn mode() -> Option<std::ffi::OsString> {
    static MODE: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();
    MODE.get_or_init(|| std::env::var_os("SARKO_ANIM_THROTTLE")).clone()
}

fn off() -> bool {
    mode().is_some_and(|m| m == "0")
}

/// The largest of 1, 2, 4 refreshes over which the element's change stays unseen, given that it
/// went from `a` to `b` in `refreshes`.
fn slow_divisor(a: &Motion, b: &Motion, refreshes: f64) -> u32 {
    let px = a.quad.chunks_exact(2).zip(b.quad.chunks_exact(2)).map(|(p, q)| (p[0] - q[0]).hypot(p[1] - q[1])).fold(0.0, f64::max) / refreshes;
    let alpha = (a.alpha - b.alpha).abs() as f64 / refreshes;
    [4, 2].into_iter().find(|&n| px * n as f64 <= MAX_STEP_PX && alpha * n as f64 <= MAX_STEP_ALPHA).unwrap_or(1)
}

/// The divisor of an endless animation on a display of `period` ms.
fn endless_divisor(slow: u32, saver: bool, period: f64) -> u32 {
    let hz = 1000.0 / period;
    // The tolerances keep 75.2 Hz at 1 and 59.94 Hz at 2 for 30 fps.
    let at_most = |fps: f64| ((hz / fps - 0.02).ceil() as u32).max(1);
    slow.max(at_most(75.0)).max(if saver { at_most(30.0) } else { 1 })
}

impl Throttle {
    /// Energy saver, asked through `read` every few seconds.
    pub fn saver(&mut self, read: impl FnOnce() -> bool) -> bool {
        if mode().is_some_and(|m| m == "saver") {
            return true;
        }
        match self.saver {
            Some((at, v)) if at.elapsed() < Duration::from_secs(5) => v,
            _ => {
                let v = !off() && read();
                self.saver = Some((Instant::now(), v));
                v
            }
        }
    }

    /// Whether nobody has seen the window for a second (`read`, asked 4 times a second).
    /// Visible again is believed at once.
    pub fn covered(&mut self, read: impl FnOnce() -> bool) -> bool {
        if self.asked.is_none_or(|t| t.elapsed() >= Duration::from_millis(240)) {
            self.asked = Some(Instant::now());
            self.hidden_since = if !off() && read() { self.hidden_since.or(self.asked) } else { None };
        }
        self.hidden_since.is_some_and(|t| t.elapsed() >= HIDDEN_AFTER)
    }

    /// How long an animation frame still has to wait; None: paint it now.
    pub fn wait(&self) -> Option<Duration> {
        self.next?.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())
    }

    /// Something else was painted: full rate again.
    pub fn reset(&mut self) {
        (self.last, self.next, self.divisor, self.slower_since) = (None, None, 1, None);
    }

    /// No frame was needed (the animations are out of view).
    pub fn idle(&mut self) {
        self.last = None;
        self.next = None;
    }

    /// An animation frame that started at `at` was painted. `motion`: what the compositor
    /// moved, if it did. `period` and `since_blank`: the display's refresh and the time since
    /// its last vertical blank (ms).
    pub fn frame(&mut self, at: Instant, motion: Option<Motion>, endless: bool, saver: bool, period: f64, since_blank: f64) {
        let slow = match (&self.last, &motion) {
            (Some((t, a)), Some(b)) => {
                let refreshes = (at.duration_since(*t).as_secs_f64() * 1e3 / period).round().max(1.0);
                if refreshes <= 8.0 { slow_divisor(a, b, refreshes) } else { 1 }
            }
            _ => 1,
        };
        self.last = motion.map(|m| (at, m));
        let slow = if self.calm { slow.max((1000.0 / super::damage::CALM_FPS / period).round() as u32) } else { slow };
        let want = if endless && !off() { endless_divisor(slow, saver, period) } else { 1 };
        // What the display and the user ask for applies at once; the measured part waits.
        let now = if endless && !off() { endless_divisor(1, saver, period) } else { 1 };
        let have = self.divisor.max(now);
        if want <= have {
            (self.divisor, self.slower_since) = (want, None);
        } else {
            let since = *self.slower_since.get_or_insert(at);
            (self.divisor, self.slower_since) = if at.duration_since(since) >= DOWN_AFTER { (want, None) } else { (have, Some(since)) };
        }
        // This frame is shown at the next blank; the one to present `divisor` blanks after it
        // starts just past the blank before. Counted from the blank, so the spacing does not
        // drift with the wait's jitter.
        let wait = period * (self.divisor as f64 + 0.2) - since_blank;
        self.next = (self.divisor > 1).then(|| at + Duration::from_secs_f64(wait.max(0.0) / 1e3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(x: f64, alpha: f32) -> Motion {
        Motion { quad: [x, 0.0, x + 10.0, 0.0, x, 10.0, x + 10.0, 10.0], alpha }
    }

    #[test]
    fn divisors() {
        assert_eq!(slow_divisor(&m(0.0, 0.5), &m(0.1, 0.5), 1.0), 4);
        assert_eq!(slow_divisor(&m(0.0, 0.5), &m(0.2, 0.5), 1.0), 2);
        assert_eq!(slow_divisor(&m(0.0, 0.5), &m(2.0, 0.5), 1.0), 1, "fast motion");
        assert_eq!(slow_divisor(&m(0.0, 0.5), &m(0.0, 0.511), 1.0), 1, "Wikipedia's dot fades too fast");
        for (hz, plain, saver) in [(59.94, 1, 2), (60.0, 1, 2), (75.0, 1, 3), (120.0, 2, 4), (144.0, 2, 5)] {
            assert_eq!((endless_divisor(1, false, 1000.0 / hz), endless_divisor(1, true, 1000.0 / hz)), (plain, saver), "{hz} Hz");
        }
    }

    #[test]
    fn slows_after_a_second_and_speeds_up_at_once() {
        let mut t = Throttle::default();
        let (start, period) = (Instant::now(), 1000.0 / 60.0);
        let at = |i: u64| start + Duration::from_micros(16_667 * i);
        for i in 0..50 {
            t.frame(at(i), Some(m(i as f64 * 0.01, 0.5)), true, false, period, 0.0);
        }
        assert!(t.next.is_none(), "not yet");
        for i in 50..80 {
            t.frame(at(i), Some(m(i as f64 * 0.01, 0.5)), true, false, period, 0.0);
        }
        assert_eq!(t.divisor, 4);
        t.frame(at(84), Some(m(100.0, 0.5)), true, false, period, 0.0);
        assert_eq!((t.divisor, t.next), (1, None));
        for i in 85..200 {
            t.frame(at(i), Some(m(100.0, 0.5)), false, true, period, 0.0);
        }
        assert!(t.next.is_none(), "finite animations are never slowed");
        t.calm = true;
        for i in 200..300 {
            t.frame(at(i), Some(m(100.0, (i % 2) as f32)), true, false, period, 0.0);
        }
        assert_eq!(t.divisor, 3, "a small slow one: 20 fps");
    }
}
