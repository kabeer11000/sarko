//! The record of a fatal fault: one line in crash.log ("<unix time> exception 0xc0000005 at
//! browser.exe+0x1242130"; telemetry reports it on the next start) and one in the log that says
//! what the fault address is. Every handler ends here: the page thread's vectored one
//! (common.rs), SpiderMonkey's filter (js_sm/world.rs) and the browser's own (bin/browser.rs),
//! which SpiderMonkey's replaces and then calls.

use crate::arena;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// crash.log of the profile; unset in processes that keep none (tests, content processes).
pub static CRASH_LOG: OnceLock<PathBuf> = OnceLock::new();

/// Add a line to a crash.log: "<unix time> <what>", e.g. "1798025273 panic src/x.rs:12".
pub fn summary(log: &Path, what: &str) {
    let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        use std::io::Write;
        let _ = writeln!(f, "{when} {what}");
    }
}

/// What a fault did with its address.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Access {
    Read,
    Write,
    Execute,
    /// Not a memory fault (illegal instruction, breakpoint)
    None,
}

impl Access {
    /// From an EXCEPTION_RECORD's code and first parameter.
    pub fn of(code: u32, info: usize) -> Self {
        match (code, info) {
            (0xc000_0005 | 0xc000_0006, 0) => Self::Read,
            (0xc000_0005 | 0xc000_0006, 1) => Self::Write,
            (0xc000_0005 | 0xc000_0006, 8) => Self::Execute,
            _ => Self::None,
        }
    }
}

/// Record a fault: `what` ("0xc0000005", "signal-11") in the code at `at`, touching `target`.
/// A second handler seeing the same fault adds no second line.
pub fn record(what: &str, at: usize, access: Access, target: usize) {
    static LAST: AtomicUsize = AtomicUsize::new(0);
    if LAST.swap(at ^ target | 1, Relaxed) == at ^ target | 1 {
        return;
    }
    arena::outside(|| {
        let at = place(at);
        let detail = match access {
            Access::None => String::new(),
            _ => format!(": {access:?} of {target:#x} ({}), {}", place(target), memory(target)),
        };
        // First: the detail line needs the logger.
        if let Some(log) = CRASH_LOG.get() {
            summary(log, &format!("exception {what} at {at}"));
        }
        super::crash_line(&format!("CRASH exception {what} at {at}{detail}"));
    });
}

/// An allocation failed, which ends the process without a fault or a panic (`handle_alloc_error`):
/// `arena::stats::set_failed` hook, once.
pub fn out_of_memory(slot: Option<usize>, size: usize) {
    let why = std::io::Error::last_os_error();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if DONE.swap(true, Relaxed) {
        return; // also a failure in here
    }
    arena::outside(|| {
        let (at, used) = match slot {
            Some(slot) => ("arena", format!(", {} MB of its slot used", arena::stats::used(slot) >> 20)),
            None => ("system", String::new()),
        };
        if let Some(log) = CRASH_LOG.get() {
            summary(log, &format!("exception out-of-memory at {at}"));
        }
        super::crash_line(&format!("CRASH out of memory at {at}: {size} bytes{used}, last system error: {why}"));
        slot.into_iter().for_each(what_fills);
    });
}

/// SARKO_ARENA_STATS: what fills a tab that ran out of memory, on stderr (a tab process may
/// not write files): `blocks <16 KiB units> <stack>`, for scripts/perf/prof.py.
pub fn what_fills(slot: usize) {
    if std::env::var_os("SARKO_ARENA_STATS").is_none() {
        return;
    }
    arena::outside(|| {
        let lo = arena::BASE + slot * arena::SLOT_SIZE;
        let samples = arena::stats::large_samples(lo, lo + arena::SLOT_SIZE);
        let mut by = std::collections::HashMap::new();
        samples.lines().for_each(|l| *by.entry(l).or_insert(0u32) += 1);
        by.iter().for_each(|(stack, n)| eprintln!("blocks {n} {stack}"));
        let (live, mut free) = arena::stats::free_blocks(slot);
        let holes: usize = free.iter().sum();
        free.sort_unstable_by(|a, b| b.cmp(a));
        eprintln!("base {:x}", arena::image().0);
        eprintln!("used {} MB, live {} MB, free {} MB in {} blocks, the largest (MB): {:?}", arena::stats::used(slot) >> 20, live >> 20, holes >> 20, free.len(), free.iter().take(12).map(|b| b >> 20).collect::<Vec<_>>());
        eprintln!("(size class, live): {:?}", arena::stats::class_counts(slot));
    });
}

/// `addr` as an offset that means the same in every run: in a module, a tab's JIT code or a tab.
fn place(addr: usize) -> String {
    let image = arena::image();
    if (image.0..image.1).contains(&addr) {
        let exe = std::env::current_exe().ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()));
        return format!("{}+{:#x}", exe.unwrap_or_else(|| "exe".into()), addr - image.0);
    }
    if let Some(slot) = arena::slot_of(addr) {
        return match crate::js_sm::world::jit_offset(addr) {
            Some(offset) => format!("jit+{offset:#x}"),
            None => format!("arena+{:#x}", addr - arena::BASE - slot * arena::SLOT_SIZE),
        };
    }
    module(addr).unwrap_or_else(|| format!("{addr:#x}"))
}

#[cfg(windows)]
fn module(addr: usize) -> Option<String> {
    use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
    let mut module = std::ptr::null_mut();
    let mut name = [0u16; 260];
    // SAFETY: the flags make the address a lookup key only; the buffer's length is passed.
    let len = unsafe {
        if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, addr as _, &mut module) == 0 {
            return None;
        }
        GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32)
    };
    let path = String::from_utf16_lossy(&name[..len as usize]);
    // The file name only: a path can hold the user's name.
    Some(format!("{}+{:#x}", path.rsplit('\\').next().unwrap_or("?").replace(' ', "_"), addr - module as usize))
}

#[cfg(not(windows))]
fn module(_addr: usize) -> Option<String> {
    None
}

/// The state of the page at `addr`.
#[cfg(windows)]
fn memory(addr: usize) -> String {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: an all-zero MEMORY_BASIC_INFORMATION is valid; VirtualQuery only reads the layout.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { VirtualQuery(addr as _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return "not an address".into();
    }
    let state = match info.State {
        MEM_COMMIT => "committed",
        MEM_RESERVE => "reserved",
        _ => "free",
    };
    let kind = match info.Type {
        MEM_IMAGE => "image",
        MEM_MAPPED => "file view",
        MEM_PRIVATE => "private",
        _ => "-",
    };
    format!("{state} {kind} protect {:#x} (allocated {:#x}), region {:#x}+{:#x}", info.Protect, info.AllocationProtect, info.BaseAddress as usize, info.RegionSize)
}

#[cfg(not(windows))]
fn memory(addr: usize) -> String {
    match arena::proc_maps(addr, addr + 1).first() {
        Some(m) => format!("mapped {}", String::from_utf8_lossy(&m.2)),
        None => "not mapped".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_and_access() {
        let exe = place(places_and_access as *const () as usize);
        assert!(exe.contains("+0x") && !exe.contains(['\\', '/']), "{exe}");
        assert_eq!(place(0x10), "0x10");
        assert!(place(arena::BASE + arena::SLOT_SIZE * 60 + 0x20).ends_with("+0x20"));
        assert_eq!(Access::of(0xc000_0005, 8), Access::Execute);
        assert_eq!(Access::of(0x8000_0003, 0), Access::None);
        #[cfg(windows)]
        assert!(memory(places_and_access as *const () as usize).starts_with("committed image"));
    }
}
