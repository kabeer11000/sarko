//! Rebase a revived arena whose snapshot was written while our exe or a system DLL sat at
//! another base. Windows picks new bases per boot (other OSes per exec; tasks/aslr.md), and
//! arenas hold pointers into both: vtables, function pointers, static data and JIT immediates
//! into the exe, plus CRT and system DLL handles and function pointers. Every value that
//! pointed into a moved image then moves by that image's delta.
//!
//! Snapshots record the exe (`code_addr`) and every loaded module (name, base, size, PE
//! timestamp; the snapshot table). A module moves only if it is loaded now with the same
//! timestamp and size. A different version (Windows Update) cannot be fixed by an offset:
//! pointers into it stay as they were and are counted (`LAST[2]`).
//!
//! The scan is conservative: a stored word inside an old image range is taken for a pointer.
//! High-entropy ASLR bases (0x7FFx_xxxx_xxxx) are subnormals as doubles and 1.4e14 as
//! integers, so real data almost never falls in those windows. Data pages are scanned per
//! aligned word, executable pages (JIT code: the arena is over 2 GB from any image, so code
//! reaches images only through 64-bit immediates) at every byte offset. Free blocks are
//! patched too, harmlessly.
//!
//! ponytail: eager, at revive, over every stored page (react.dev: ~60 MB, tens of ms). Only
//! the first revive after a base moved pays it; the patched pages are dirty, so the next
//! hibernate stores them rebased. Upgrade path (tasks/aslr.md): offsets recorded at
//! hibernate (E), background file rebase after a reboot (G), exported functions of an updated
//! DLL resolved by name.

use super::*;
use std::sync::atomic::AtomicU64;

/// Last rebase in this process: (words patched, microseconds, modules with another version),
/// for selftests and logs.
pub static LAST: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// An image range as it was when the snapshot was written, and how far it moved since.
#[derive(Clone, Copy)]
pub(super) struct Move {
    lo: usize,
    hi: usize,
    delta: isize,
}

/// Read the loaded modules once ahead of the first revive (process start-up, off the revive
/// path; os::modules caches what it read).
pub fn warm() {
    drop(outside(os::modules));
}

/// The moves that apply to a snapshot written with `code_addr` and `modules`, sorted.
pub(super) fn moves(code_addr: u64, modules: &[Module]) -> Vec<Move> {
    let mut out = Vec::new();
    let (lo, hi) = os::image();
    let delta = super::code_addr().wrapping_sub(code_addr) as isize;
    if delta != 0 {
        out.push(Move { lo: lo.wrapping_sub(delta as usize), hi: hi.wrapping_sub(delta as usize), delta });
    }
    let now = outside(os::modules);
    let mut other_version = 0;
    for m in modules {
        match now.iter().find(|n| n.name == m.name) {
            Some(n) if n.base == m.base => {}
            Some(n) if n.size == m.size && n.stamp == m.stamp => out.push(Move { lo: m.base, hi: m.base + m.size, delta: n.base.wrapping_sub(m.base) as isize }),
            Some(_) => other_version += 1,
            None => {} // not loaded here: pointers into it are dead or the tab reloads
        }
    }
    LAST[2].store(other_version, Ordering::Relaxed);
    out.sort_by_key(|m| m.lo);
    out
}

/// Add each move's delta to every value inside its old range.
///
/// Safety: the slot is mapped at `base` from a snapshot with `layout`, and nothing runs in it.
pub(super) unsafe fn rebase(base: usize, layout: &SnapLayout, moves: &[Move]) {
    let t = std::time::Instant::now();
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
                words += unsafe { patch(base + a, b - a, state, moves) };
            }
        }
    }
    LAST[0].store(words as u64, Ordering::Relaxed);
    LAST[1].store(t.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// `rebase` over the live pages of a mapped slot (tests: simulate images that moved).
///
/// Safety: as for `rebase`; `top` bounds the slot's used part.
pub(super) unsafe fn rebase_live(base: usize, top: usize, moves: &[Move]) -> usize {
    // Safety: the query only reads the address-space layout.
    let pages = unsafe { os::query_pages(base, top) };
    // Safety: each run is mapped with the state the OS reports.
    pages.iter().filter(|p| readable(p.2)).map(|p| unsafe { patch(base + p.0, p.1, p.2, moves) }).sum()
}

/// The move whose old range holds `v` (`moves` sorted by `lo`).
fn find(moves: &[Move], v: usize) -> Option<&Move> {
    let i = moves.partition_point(|m| m.lo <= v).checked_sub(1)?;
    (v <= moves[i].hi).then(|| &moves[i])
}

/// Patch one page run with protection `state`; returns the number of values moved.
unsafe fn patch(addr: usize, len: usize, state: u32, moves: &[Move]) -> usize {
    let (Some(first), Some(last)) = (moves.first(), moves.last()) else { return 0 };
    let (min, max) = (first.lo, moves.iter().map(|m| m.hi).max().unwrap_or(last.hi));
    let exec = state & (PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    let writable = state & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    // Find first, write after: pages without a hit stay clean views (no copy-on-write).
    let mut hits = Vec::new();
    let mut i = 0;
    while i + 8 <= len {
        // Safety: in bounds of the readable run.
        let v = unsafe { ((addr + i) as *const usize).read_unaligned() };
        if let Some(m) = (min..=max).contains(&v).then(|| find(moves, v)).flatten() {
            hits.push((addr + i, m.delta));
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
    for &(p, delta) in &hits {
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

/// Test hook `SARKO_TEST_DLL_SHIFT=<hex>`: a hibernation records every module that much
/// higher and moves the arena's pointers into modules by it, as if written in a boot where
/// the DLLs sat there. A revive must move them back (the reboot stand-in of the selftests).
pub(super) fn test_shift() -> usize {
    static SHIFT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *SHIFT.get_or_init(|| outside(|| std::env::var("SARKO_TEST_DLL_SHIFT").ok().and_then(|v| usize::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0)))
}

/// Apply `test_shift` to the live slot before it is written.
///
/// Safety: as for `rebase_live`.
pub(super) unsafe fn apply_test_shift(base: usize, top: usize) {
    let shift = test_shift();
    if shift == 0 {
        return;
    }
    let mut ms: Vec<Move> = outside(os::modules).iter().map(|m| Move { lo: m.base, hi: m.base + m.size, delta: shift as isize }).collect();
    ms.sort_by_key(|m| m.lo);
    // Safety: forwarded.
    unsafe { rebase_live(base, top, &ms) };
}

/// The module list as stored in the snapshot table: u32 count, then per module u64 base,
/// u32 size, u32 timestamp, u32 name length, name bytes.
pub(super) fn encode_modules(out: &mut Vec<u8>) {
    let mods = recorded_modules();
    out.extend((mods.len() as u32).to_le_bytes());
    for m in &mods {
        out.extend((m.base as u64).to_le_bytes());
        out.extend((m.size as u32).to_le_bytes());
        out.extend(m.stamp.to_le_bytes());
        out.extend((m.name.len() as u32).to_le_bytes());
        out.extend(m.name.as_bytes());
    }
}

/// The modules a snapshot written now records (`test_shift` applied).
pub(super) fn recorded_modules() -> Vec<Module> {
    let shift = test_shift();
    outside(|| os::modules().into_iter().map(|m| Module { base: m.base + shift, ..m }).collect())
}

/// Parse `encode_modules` output; an empty slice (older files: zero padding) is no modules.
pub(super) fn decode_modules(b: &[u8]) -> Option<Vec<Module>> {
    let mut at = 0;
    let mut take = |n: usize| -> Option<&[u8]> {
        let s = b.get(at..at + n)?;
        at += n;
        Some(s)
    };
    let u32_ = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap());
    let Some(n) = take(4).map(u32_) else { return Some(Vec::new()) };
    let mut out = Vec::with_capacity((n as usize).min(4096));
    for _ in 0..n {
        let base = u64::from_le_bytes(take(8)?.try_into().unwrap()) as usize;
        let size = u32_(take(4)?) as usize;
        let stamp = u32_(take(4)?);
        let len = u32_(take(4)?) as usize;
        let name = String::from_utf8(take(len)?.to_vec()).ok()?;
        out.push(Module { name, base, size, stamp });
    }
    Some(out)
}
