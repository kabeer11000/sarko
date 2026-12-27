//! Frame phase times, the render trace and process memory (diagnostics).

/// Phase times of one frame in ms. `scene` is blitz-paint's walk (building the vello scene, or
/// vello_cpu's command list) without `effects` (software filters, measured separately);
/// `raster` is the backend raster plus present/blit. `resolve` (style + layout) is filled in by
/// the caller (engine::App::render_content).
#[derive(Clone, Copy, Default, Debug)]
pub struct FrameStats {
    pub resolve: f64,
    pub scene: f64,
    pub effects: f64,
    pub raster: f64,
}

impl FrameStats {
    pub fn total(&self) -> f64 {
        self.resolve + self.scene + self.effects + self.raster
    }
}

/// One line of medians over `frames` ((ms since the previous painted frame, phases)), for the
/// browser's `SARKO_FRAME_STATS=1` overlay. Gaps over 100 ms (idle, no repaint) are left out
/// of the interval median.
pub fn stats_line(frames: &[(f64, FrameStats)]) -> String {
    let med = |f: &dyn Fn(&(f64, FrameStats)) -> f64| {
        let mut v: Vec<f64> = frames.iter().map(f).filter(|x| x.is_finite()).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
    };
    let worst = frames.iter().map(|f| f.1.total()).fold(0.0, f64::max);
    let gaps = || frames.iter().map(|f| f.0).filter(|&g| g <= 100.0);
    let interval = med(&|f| if f.0 > 100.0 { f64::NAN } else { f.0 });
    format!(
        "frame {:.1} ms (worst {:.1}): resolve {:.1} scene {:.1} fx {:.1} raster {:.1} | interval {:.1} ms, max {:.1}, {} long",
        med(&|f| f.1.total()),
        worst,
        med(&|f| f.1.resolve),
        med(&|f| f.1.scene),
        med(&|f| f.1.effects),
        med(&|f| f.1.raster),
        interval,
        gaps().fold(0.0, f64::max),
        gaps().filter(|&g| g > interval * 1.5).count(),
    )
}

/// Read once: asked many times a frame.
pub(crate) fn trace_on() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("SARKO_RENDER_TRACE").is_some());
    *ON
}

/// `SARKO_RENDER_TRACE=1`: log elapsed time and process memory after a GPU init stage.
pub fn trace(stage: &str, t0: std::time::Instant) {
    if !trace_on() {
        return;
    }
    let (private, ws) = process_memory();
    log::info!(target: "render", "{stage:<22} {:6.0} ms  private {:6.1} MB  ws {:6.1} MB", t0.elapsed().as_secs_f64() * 1e3, private as f64 / 1048576.0, ws as f64 / 1048576.0);
}

/// (private bytes, working set) of this process.
#[cfg(windows)]
pub fn process_memory() -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: c is a correctly sized PROCESS_MEMORY_COUNTERS_EX; the pseudo handle needs no close.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) };
    (c.PrivateUsage, c.WorkingSetSize)
}

#[cfg(not(windows))]
pub fn process_memory() -> (usize, usize) {
    (0, 0)
}
