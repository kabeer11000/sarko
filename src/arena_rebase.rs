//! Rebase a revived arena whose snapshot was written while our exe image sat at another base
//! (ASLR: Windows picks a new base per boot, other OSes per exec; tasks/aslr.md). Every value
//! that pointed into the image then (vtables, function pointers, static data, JIT immediates)
//! moves by the same delta.
//!
//! The scan is conservative: a stored word inside the old image range is taken for a pointer.
//! A high-entropy ASLR base (0x7FFx_xxxx_xxxx) is a subnormal as a double and 1.4e14 as an
//! integer, so real data almost never falls in that 100 MB window. Data pages are scanned per
//! aligned word, executable pages (JIT code: the arena is over 2 GB from any image, so code
//! reaches the image only through 64-bit immediates) at every byte offset. Free blocks are
//! patched too, harmlessly.
//!
//! ponytail: eager, at revive, over every stored page (react.dev: ~60 MB, tens of ms). Only
//! the first revive after the base moved pays it; the patched pages are dirty, so the next
//! hibernate stores them rebased. Upgrade path (tasks/aslr.md): offsets recorded at
//! hibernate (E) and background file rebase after a reboot (G).

use super::*;
use std::sync::atomic::AtomicU64;

/// (words patched, microseconds) of the last rebase in this process, for selftests and logs.
pub static LAST: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Add `delta` to every value inside the image range as it was before the move.
///
/// Safety: the slot is mapped at `base` from a snapshot with `layout`, and nothing runs in it.
pub(super) unsafe fn rebase(base: usize, layout: &SnapLayout, delta: isize) {
    let t = std::time::Instant::now();
    let (lo, hi) = os::image();
    let old = (lo.wrapping_sub(delta as usize), hi.wrapping_sub(delta as usize));
    let mut words = 0;
    for &(off, len, state) in &layout.pages {
        if !readable(state) {
            continue;
        }
        // Only stored chunks hold data; the rest of a page run is fresh zero memory.
        for &(chunk, n, _) in &layout.runs {
            let (a, b) = (off.max(chunk * GRAN), (off + len).min((chunk + n) * GRAN));
            if a < b {
                // Safety: [a, b) is mapped and readable (caller; `readable(state)`).
                words += unsafe { patch(base + a, b - a, state, old, delta) };
            }
        }
    }
    LAST[0].store(words as u64, Ordering::Relaxed);
    LAST[1].store(t.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// Patch one page run with protection `state`; returns the number of values moved.
unsafe fn patch(addr: usize, len: usize, state: u32, old: (usize, usize), delta: isize) -> usize {
    let exec = state & (PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    let writable = state & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    // Find first, write after: pages without a hit stay clean views (no copy-on-write).
    let mut hits = Vec::new();
    let mut i = 0;
    while i + 8 <= len {
        // Safety: in bounds of the readable run.
        let v = unsafe { ((addr + i) as *const usize).read_unaligned() };
        if (old.0..=old.1).contains(&v) {
            hits.push(addr + i);
            i += 8;
        } else {
            i += if exec { 1 } else { 8 };
        }
    }
    if hits.is_empty() {
        return 0;
    }
    // Read-only and execute-read runs (W^X JIT code) open for writing just for the patch.
    // Safety: the run is ours and mapped; protections are restored below.
    if !writable && !unsafe { os::protect(addr, len, if exec { PAGE_EXECUTE_WRITECOPY } else { PAGE_WRITECOPY }) } {
        return 0;
    }
    for &p in &hits {
        // Safety: writable now; unaligned for JIT immediates.
        unsafe { (p as *mut usize).write_unaligned((p as *const usize).read_unaligned().wrapping_add(delta as usize)) };
    }
    if !writable {
        // Safety: as above; read-only forms are the same for views and private pages.
        unsafe { os::protect(addr, len, state) };
    }
    // ponytail: no instruction-cache flush; x86 keeps it coherent. arm64 ports must add one.
    hits.len()
}
