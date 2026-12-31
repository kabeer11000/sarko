//! Allocation statistics for memory attribution (bench `SARKO_ARENA_STATS`, tasks/caches.md):
//! live allocations per size class, and a call stack for every live large block. Off unless
//! `enable()` ran at start-up; then every arena allocation and free pays a few atomic adds
//! (and a stack capture for large blocks). Nothing here is saved in snapshots: a revived tab
//! starts at zero. Called under the slot's lock, so it never allocates.

use super::{CLASSES, MAX_SLOTS};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

static ON: AtomicBool = AtomicBool::new(false);

/// Live allocations per slot and size class (index CLASSES.len() = large).
static COUNTS: [[AtomicUsize; CLASSES.len() + 1]; MAX_SLOTS] = [const { [const { AtomicUsize::new(0) }; CLASSES.len() + 1] }; MAX_SLOTS];

const FRAMES: usize = 14;
const RECORDS: usize = 4096;

/// A live large block: address (0 = free record), size, return addresses innermost first.
struct Rec {
    ptr: AtomicUsize,
    size: AtomicUsize,
    frames: [AtomicUsize; FRAMES],
}

static RECS: [Rec; RECORDS] = [const { Rec { ptr: AtomicUsize::new(0), size: AtomicUsize::new(0), frames: [const { AtomicUsize::new(0) }; FRAMES] } }; RECORDS];

static FAILED: std::sync::OnceLock<fn(Option<usize>, usize)> = std::sync::OnceLock::new();

/// Call `f(slot, size)` when an allocation fails (slot None: the system heap), no lock held.
#[allow(dead_code)] // used by the engine crates
pub fn set_failed(f: fn(Option<usize>, usize)) {
    let _ = FAILED.set(f);
}

#[cold]
pub(super) fn failed(slot: Option<usize>, size: usize) {
    if let Some(f) = FAILED.get() {
        f(slot, size);
    }
}

/// Bytes of a mapped slot in use, up to its top (crash reports: no lock taken).
#[allow(dead_code)]
pub fn used(slot: usize) -> usize {
    // Safety: the caller's allocation just failed in this slot, so it is mapped.
    unsafe { super::header(slot) }.top
}

/// (bytes in live allocations, free large blocks from the lowest address up) of a mapped slot.
/// Diagnostics: walks the free list under the slot's lock.
#[allow(dead_code)]
pub fn free_blocks(slot: usize) -> (usize, Vec<usize>) {
    super::shared::locked(slot, || {
        // Safety: mapped (caller) and locked; large free blocks are [next, size].
        unsafe {
            let h = super::header(slot);
            let (mut out, mut b) = (Vec::new(), h.large);
            super::outside(|| {
                while b != 0 {
                    out.push(*((b + 8) as *const usize));
                    b = *(b as *const usize);
                }
            });
            (h.live, out)
        }
    })
}

/// Start counting (call before any tab exists).
pub fn enable() {
    ON.store(true, Relaxed);
}

fn class(size: usize, large: bool) -> usize {
    if large { CLASSES.len() } else { CLASSES.partition_point(|&s| s < size) }
}

pub(super) fn on_alloc(slot: usize, ptr: usize, size: usize, large: bool) {
    if !ON.load(Relaxed) {
        return;
    }
    COUNTS[slot][class(size, large)].fetch_add(1, Relaxed);
    if large {
        let mut frames = [0usize; FRAMES];
        capture(&mut frames);
        // ponytail: linear scan of a fixed table; large blocks are hundreds, not thousands.
        if let Some(r) = RECS.iter().find(|r| r.ptr.compare_exchange(0, ptr, Relaxed, Relaxed).is_ok()) {
            r.size.store(size, Relaxed);
            for (d, f) in r.frames.iter().zip(frames) {
                d.store(f, Relaxed);
            }
        }
    }
}

pub(super) fn on_free(slot: usize, ptr: usize, size: usize, large: bool) {
    if !ON.load(Relaxed) {
        return;
    }
    COUNTS[slot][class(size, large)].fetch_sub(1, Relaxed);
    if large {
        if let Some(r) = RECS.iter().find(|r| r.ptr.load(Relaxed) == ptr) {
            r.ptr.store(0, Relaxed);
        }
    }
}

/// (class block size, live count) for `slot`; the last entry (size 0) is large blocks.
pub fn class_counts(slot: usize) -> Vec<(usize, usize)> {
    CLASSES.iter().copied().chain([0]).zip(COUNTS[slot].iter().map(|n| n.load(Relaxed))).collect()
}

/// Live large blocks within [lo, hi) as profiler sample lines (src/prof.rs format: return
/// addresses in hex, innermost first), one line per started 16 KiB so that
/// scripts/perf/prof.py weighs stacks by bytes.
pub fn large_samples(lo: usize, hi: usize) -> String {
    let mut out = String::new();
    for r in &RECS {
        let p = r.ptr.load(Relaxed);
        if p < lo || p >= hi {
            continue;
        }
        let line: Vec<String> = r.frames.iter().map(|f| f.load(Relaxed)).take_while(|&f| f != 0).map(|f| format!("{f:x}")).collect();
        let line = line.join(" ");
        for _ in 0..r.size.load(Relaxed).div_ceil(16 << 10) {
            out += &line;
            out.push('\n');
        }
    }
    out
}

#[cfg(windows)]
fn capture(frames: &mut [usize; FRAMES]) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn RtlCaptureStackBackTrace(skip: u32, n: u32, out: *mut usize, hash: *mut u32) -> u16;
    }
    // Safety: writes at most FRAMES words into `frames`; walks this thread's own stack.
    unsafe { RtlCaptureStackBackTrace(3, FRAMES as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
}

#[cfg(not(windows))]
fn capture(_frames: &mut [usize; FRAMES]) {}
