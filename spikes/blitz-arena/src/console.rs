//! Page log lines (`console.*` and JS errors, fed by jsdom's logger) in a system-heap ring, and
//! this process's memory. Read by the diagnostics panel, DevTools, probes and embedders.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Console lines kept (all tabs).
const CONSOLE_MAX: usize = 400;

pub struct Line {
    /// Arena slot of the page that logged it (maps to a tab while that page is live).
    pub slot: Option<usize>,
    /// 0 log, 1 warn, 2 error.
    pub level: i32,
    pub msg: String,
    pub at: std::time::SystemTime,
}

/// System-heap ring buffer; const-initialised, so no lazy global.
pub(crate) static CONSOLE: Mutex<VecDeque<Line>> = Mutex::new(VecDeque::new());
static CHANGED: AtomicBool = AtomicBool::new(false);

/// Record a page console line. Call outside every arena (jsdom does, from `arena::outside`).
pub fn log(slot: Option<usize>, level: i32, msg: &str) {
    let mut c = CONSOLE.lock().unwrap_or_else(|e| e.into_inner());
    if c.len() == CONSOLE_MAX {
        c.pop_front();
    }
    c.push_back(Line { slot, level, msg: msg.to_string(), at: std::time::SystemTime::now() });
    CHANGED.store(true, Relaxed);
}

pub fn console_changed() -> bool {
    CHANGED.swap(false, Relaxed)
}

pub fn clear_console() {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CHANGED.store(true, Relaxed);
}

/// Number of console lines kept.
pub fn console_len() -> usize {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Every console line as text, oldest first ("Copy all" in the panel).
pub fn console_text() -> String {
    let c = CONSOLE.lock().unwrap_or_else(|e| e.into_inner());
    c.iter().map(|l| format!("[{}] {}", ["log", "warn", "error"][l.level.clamp(0, 2) as usize], l.msg)).collect::<Vec<_>>().join("\n")
}

/// (level, message) of the console lines logged by arena `slot` (DevTools replays them).
pub fn console_lines(slot: usize) -> Vec<(i32, String)> {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|l| l.slot == Some(slot)).map(|l| (l.level, l.msg.clone())).collect()
}

/// Messages of the console lines logged by arena `slot` (tests).
pub fn console_of(slot: usize) -> Vec<String> {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|l| l.slot == Some(slot)).map(|l| l.msg.clone()).collect()
}

/// (private bytes, working set) of this process.
#[cfg(not(windows))]
pub fn process_memory() -> (usize, usize) {
    // statm: size resident shared text lib data dt, in pages; private = resident - shared.
    let s = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let v: Vec<usize> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    match v[..] {
        [_, resident, shared, ..] => ((resident - shared.min(resident)) * 4096, resident * 4096),
        _ => (0, 0),
    }
}

/// (private bytes, working set) of this process.
#[cfg(windows)]
pub fn process_memory() -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: plain FFI call with a correctly sized out struct.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) };
    if ok == 0 { (0, 0) } else { (c.PrivateUsage, c.WorkingSetSize) }
}
