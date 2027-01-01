//! What the user sees, logged for the quality gates (tasks/quality-gates.md): when frames
//! reached the screen (window surface presents, on the render thread), main-thread loop turns
//! over 50 ms (long tasks) and scripts the watchdog killed. Read over CDP with
//! `Sarko.getFrameLog` (src/devtools), which windows them by time.
//!
//! Fixed-size atomic rings, const-initialised: no allocation and no lazy state, so any thread
//! may record, inside or outside an arena (invariant 5). Times are wall-clock microseconds
//! (UNIX epoch): no process-start Instant to initialise, and the driver gets `now` with each
//! read to window by.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

/// A main-thread turn longer than this is a long task (as the Long Tasks API counts them).
pub const LONG_TASK: Duration = Duration::from_millis(50);

/// 8192 presents = 2 minutes at 60 Hz; the gates read every few seconds.
const N: usize = 8192;

struct Ring {
    buf: [AtomicU64; N],
    next: AtomicUsize,
}

impl Ring {
    const fn new() -> Ring {
        Ring { buf: [const { AtomicU64::new(0) }; N], next: AtomicUsize::new(0) }
    }

    fn push(&self, v: u64) {
        let i = self.next.fetch_add(1, Relaxed);
        self.buf[i % N].store(v, Relaxed);
    }

    /// Entries whose `time(v)` >= since, oldest first (at most the last N).
    fn since(&self, since: u64, time: fn(u64) -> u64) -> Vec<u64> {
        let end = self.next.load(Relaxed);
        let mut v: Vec<u64> = (end.saturating_sub(N)..end).map(|i| self.buf[i % N].load(Relaxed)).filter(|&x| x != 0 && time(x) >= since).collect();
        v.sort_by_key(|&x| time(x));
        v
    }
}

static PRESENTS: Ring = Ring::new();
/// Long turns packed as (end ms since epoch << 22) | duration ms (capped at 4M ms).
static LONG: Ring = Ring::new();
static KILLED: AtomicU64 = AtomicU64::new(0);
/// Video frames the render thread took: (ms since epoch << 22) | lag behind the media clock,
/// tenths of a ms (capped).
static VIDEO: Ring = Ring::new();
static VIDEO_SKIPPED: AtomicU64 = AtomicU64::new(0);
static VIDEO_UPLOAD_US: AtomicU64 = AtomicU64::new(0);
static VIDEO_COPIES: AtomicU64 = AtomicU64::new(0);

/// A video frame went into the composite `late_ms` after its time on the media clock;
/// `skipped` frames before it were never drawn (render/video.rs); `copied`: its pixels went
/// through the CPU.
pub fn video(late_ms: f64, skipped: u64, copied: bool, upload: Duration) {
    VIDEO_COPIES.fetch_add(copied as u64, Relaxed);
    VIDEO.push((now_us() / 1000) << 22 | ((late_ms.max(0.0) * 10.0) as u64).min((1 << 22) - 1));
    VIDEO_SKIPPED.fetch_add(skipped, Relaxed);
    VIDEO_UPLOAD_US.fetch_add(upload.as_micros() as u64, Relaxed);
}

/// Video frames since `since_us`: (time us, lag ms).
pub fn videos(since_us: u64) -> Vec<(u64, f64)> {
    VIDEO.since(since_us / 1000, |v| v >> 22).into_iter().map(|v| ((v >> 22) * 1000, (v & ((1 << 22) - 1)) as f64 / 10.0)).collect()
}

/// (frames replaced before they were drawn, total upload time us, frames copied through the
/// CPU), since start.
pub fn video_totals() -> (u64, u64, u64) {
    (VIDEO_SKIPPED.load(Relaxed), VIDEO_UPLOAD_US.load(Relaxed), VIDEO_COPIES.load(Relaxed))
}

pub fn now_us() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

/// A frame was handed to the window surface (render thread, after `queue.present`).
pub fn present() {
    PRESENTS.push(now_us());
}

/// One main-thread loop turn did `work` (input, JS, network, style, layout, paint; not the
/// vsync or idle waits).
pub fn turn(work: Duration) {
    if work >= LONG_TASK {
        LONG.push((now_us() / 1000) << 22 | (work.as_millis() as u64).min((1 << 22) - 1));
    }
}

/// The watchdog ended a script (js_sm/watchdog.rs).
pub fn script_killed() {
    KILLED.fetch_add(1, Relaxed);
}

/// Present times (us) since `since_us`.
pub fn presents(since_us: u64) -> Vec<u64> {
    PRESENTS.since(since_us, |v| v)
}

/// Long turns that ended since `since_us`: (end us, duration ms).
pub fn long_tasks(since_us: u64) -> Vec<(u64, u64)> {
    LONG.since(since_us / 1000, |v| v >> 22).into_iter().map(|v| ((v >> 22) * 1000, v & ((1 << 22) - 1))).collect()
}

pub fn scripts_killed() -> u64 {
    KILLED.load(Relaxed)
}

/// What the slow-frame line's `js=` phase was made of. `Script` is all page JS, wherever it
/// ran; the others are the engine's own time around it.
#[derive(Clone, Copy)]
pub enum Part {
    Net,
    Script,
    Frames,
    Sleep,
    Devtools,
    Checkpoint,
}

static PARTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static SCRIPT_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Page JS ran for `d` (the outermost engine entry, js_sm/watchdog.rs).
pub fn script_ran(d: Duration) {
    PARTS[Part::Script as usize].fetch_add(d.as_micros() as u64, Relaxed);
    SCRIPT_TOTAL.fetch_add(d.as_micros() as u64, Relaxed);
}

/// Counts the time until it is dropped to `part`, less the script time inside it.
pub struct Scope(Part, std::time::Instant, u64);

pub fn scope(part: Part) -> Scope {
    Scope(part, std::time::Instant::now(), SCRIPT_TOTAL.load(Relaxed))
}

impl Drop for Scope {
    fn drop(&mut self) {
        let script = SCRIPT_TOTAL.load(Relaxed) - self.2;
        PARTS[self.0 as usize].fetch_add((self.1.elapsed().as_micros() as u64).saturating_sub(script), Relaxed);
    }
}

/// The parts since the last call, ms, for the log line. Call once per loop turn.
pub fn take_parts() -> [f64; 6] {
    std::array::from_fn(|i| PARTS[i].swap(0, Relaxed) as f64 / 1000.0)
}

/// What a slow turn was doing, finer than `Part`: the steps of input handling and of putting a
/// tab to sleep or waking it. Page script run inside a step counts towards the step.
#[derive(Clone, Copy)]
pub enum Cause {
    Setup,
    Keys,
    Pointer,
    Buttons,
    Wheel,
    InputTick,
    Hover,
    Wake,
    SleepShot,
    SleepFreeze,
    SleepWrite,
    IdleGc,
    /// The part of a sleep's write step spent opening or creating the snapshot file.
    SleepFile,
    /// A process tab's snapshot moved into place once its process has ended.
    SleepCommit,
}

const CAUSES: [&str; 14] = ["setup", "keys", "pointer", "buttons", "wheel", "input_tick", "hover", "wake", "sleep_shot", "sleep_freeze", "sleep_write", "idle_gc", "sleep_file", "sleep_commit"];
static CAUSE_US: [AtomicU64; CAUSES.len()] = [const { AtomicU64::new(0) }; CAUSES.len()];

/// Count the time since `since` to `c`, and start the next step now.
pub fn lap(c: Cause, since: &mut std::time::Instant) {
    let now = std::time::Instant::now();
    CAUSE_US[c as usize].fetch_add(now.duration_since(*since).as_micros() as u64, Relaxed);
    *since = now;
}

/// Move `us` of the time counted to `from` over to `to`: a step timed inside another.
pub fn split(from: Cause, to: Cause, us: u64) {
    let us = us.min(CAUSE_US[from as usize].load(Relaxed));
    CAUSE_US[from as usize].fetch_sub(us, Relaxed);
    CAUSE_US[to as usize].fetch_add(us, Relaxed);
}

/// The steps of putting tabs to sleep in a turn, as (name, ms), for the telemetry of a slow
/// one: nothing unless together they took 100 ms.
pub fn slow_sleep_steps(causes: &[u64; CAUSES.len()]) -> Vec<(&'static str, f64)> {
    use Cause::*;
    let steps = [SleepShot, SleepFreeze, SleepWrite, SleepFile, SleepCommit, IdleGc].map(|c| (CAUSES[c as usize], causes[c as usize]));
    if steps.iter().map(|s| s.1).sum::<u64>() < 100_000 {
        return Vec::new();
    }
    steps.iter().filter(|s| s.1 >= 1000).map(|&(n, us)| (n, us as f64 / 1000.0)).collect()
}

/// The causes since the last call (us). Call once per loop turn.
pub fn take_causes() -> [u64; CAUSES.len()] {
    std::array::from_fn(|i| CAUSE_US[i].swap(0, Relaxed))
}

/// The end of the slow-frame line: every cause of 1 ms or more, or nothing.
pub fn describe(causes: &[u64; CAUSES.len()]) -> String {
    let named: String = CAUSES.iter().zip(causes).filter(|c| *c.1 >= 1000).map(|(n, &us)| format!(" {n}={:.1}", us as f64 / 1000.0)).collect();
    if named.is_empty() { named } else { format!(" | why:{named}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn causes_name_only_what_took_time() {
        let mut c = [0; CAUSES.len()];
        assert_eq!(describe(&c), "");
        (c[Cause::Keys as usize], c[Cause::Hover as usize], c[Cause::SleepWrite as usize]) = (612_000, 999, 240_500);
        assert_eq!(describe(&c), " | why: keys=612.0 sleep_write=240.5");
    }

    #[test]
    fn only_a_slow_sleep_is_split() {
        let mut c = [0; CAUSES.len()];
        (c[Cause::SleepFile as usize], c[Cause::SleepShot as usize], c[Cause::Keys as usize]) = (99_000, 999, 500_000);
        assert!(slow_sleep_steps(&c).is_empty());
        c[Cause::SleepFreeze as usize] = 2_000;
        assert_eq!(slow_sleep_steps(&c), [("sleep_freeze", 2.0), ("sleep_file", 99.0)]);
    }

    #[test]
    fn rings_window_by_time() {
        let t0 = now_us();
        present();
        present();
        turn(Duration::from_millis(10));
        turn(Duration::from_millis(75));
        let p = presents(t0);
        assert!(p.len() >= 2 && p.windows(2).all(|w| w[0] <= w[1]));
        let l = long_tasks(t0);
        assert!(l.iter().any(|&(_, ms)| ms == 75) && l.iter().all(|&(_, ms)| ms >= 50));
        assert!(presents(now_us() + 1_000_000).is_empty());
    }
}
