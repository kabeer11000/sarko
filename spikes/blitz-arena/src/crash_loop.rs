//! Crash-loop guard. `<profile>/crash-loop` counts consecutive window starts that died before
//! they were healthy (`HEALTHY` after the start, or a clean exit). The count belongs to one
//! build, so an update starts from zero. What the next start does with it:
//!
//! - `UPDATE_AT`: check for an update and apply it before anything that can crash.
//! - `HOLD_ACTIVE_AT`: the session's active tab is not revived or loaded; it stays in the tab
//!   strip (URL and page state kept) and a new tab is shown.
//! - `FLIP_AT`: no snapshot is opened at all, and the other renderer than the failing one is
//!   used (CPU <-> GPU).
//!
//! A tab killed by the user or a shutdown within `HEALTHY` counts too; one of those changes
//! nothing the user sees.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const UPDATE_AT: u32 = 2;
pub const HOLD_ACTIVE_AT: u32 = 2;
pub const FLIP_AT: u32 = 3;
/// Longer than the slowest cold start (GPU open, restore, first paint).
const HEALTHY: Duration = Duration::from_secs(30);

pub struct CrashLoop {
    file: PathBuf,
    build: u64,
    started: Instant,
    armed: bool,
    /// Consecutive starts before this one that died early.
    pub strikes: u32,
    /// The renderer of the last of them was the CPU one.
    pub was_cpu: bool,
}

impl CrashLoop {
    /// `build`: identifies the exe (`build_of`).
    pub fn start(dir: &Path, build: u64) -> CrashLoop {
        let file = dir.join("crash-loop");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut p = text.split_whitespace();
        let same = p.next().and_then(|v| v.parse().ok()) == Some(build);
        let strikes = if same { p.next().and_then(|v| v.parse().ok()).unwrap_or(0) } else { 0 };
        let was_cpu = same && p.next() == Some("cpu");
        CrashLoop { file, build, started: Instant::now(), armed: false, strikes, was_cpu }
    }

    /// This start is under way with that renderer: it counts as failed until `healthy`.
    pub fn arm(&mut self, cpu: bool) {
        self.armed = true;
        let line = format!("{} {} {}", self.build, self.strikes.saturating_add(1), if cpu { "cpu" } else { "gpu" });
        if let Err(e) = std::fs::write(&self.file, line) {
            log::warn!(target: "crash", "cannot write {}: {e}", self.file.display());
        }
    }

    /// Every turn of the window loop.
    pub fn tick(&mut self) {
        if self.armed && self.started.elapsed() >= HEALTHY {
            self.healthy();
        }
    }

    /// Ran long enough, or exited cleanly.
    pub fn healthy(&mut self) {
        if std::mem::take(&mut self.armed) {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// The exe's modification time: a new build (an update) is a new one.
pub fn build_of(exe: &Path) -> u64 {
    std::fs::metadata(exe).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_early_deaths_per_build() {
        let dir = std::env::temp_dir().join(format!("sarko-crash-loop-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in 0..3 {
            let mut c = CrashLoop::start(&dir, 7);
            assert_eq!((c.strikes, c.was_cpu), (n, n > 0));
            c.arm(true); // and dies
        }
        assert_eq!(CrashLoop::start(&dir, 8).strikes, 0, "an update starts over");
        let mut c = CrashLoop::start(&dir, 7);
        c.arm(false);
        c.healthy();
        assert_eq!(CrashLoop::start(&dir, 7).strikes, 0);
        std::fs::write(dir.join("crash-loop"), "junk").unwrap();
        assert_eq!(CrashLoop::start(&dir, 7).strikes, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
