//! POSIX half of the arena layer, shared by linux.rs and macos.rs (each includes it as `unix`
//! and re-exports it): fixed-address reservations, commit = mprotect, snapshot runs mapped
//! MAP_PRIVATE|MAP_FIXED over the slot's own reservation, positioned file I/O. The parent
//! module supplies the page calls (`mmap`, `munmap`, `mprotect`, `madvise`), `RESERVE_FLAGS`
//! and `to_anonymous`. Page states use the Win32 PAGE_* values (the neutral encoding,
//! arena.rs), translated to PROT_* here.

use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;

pub(super) fn prot(state: u32) -> i32 {
    use libc::{PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE};
    // Apple arm64 refuses writable + executable pages outside MAP_JIT (W^X): writable forms of
    // executable states drop the exec bit; the caller puts the read-execute state back after
    // writing (arena_rebase.rs patch).
    // ponytail: no MAP_JIT; JIT pages that must stay RWX need it when SpiderMonkey runs here.
    const WX: i32 = if cfg!(target_vendor = "apple") { PROT_READ | PROT_WRITE } else { PROT_READ | PROT_WRITE | PROT_EXEC };
    // ponytail: PAGE_GUARD has no POSIX form; guard pages come back as plain no-access.
    match state & 0xff {
        PAGE_READONLY => PROT_READ,
        PAGE_READWRITE | PAGE_WRITECOPY => PROT_READ | PROT_WRITE,
        PAGE_EXECUTE_READ => PROT_READ | PROT_EXEC,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => WX,
        _ => PROT_NONE,
    }
}

/// The functions of our exe image (windows.rs `functions`), for the rebase's filter.
/// ponytail: none here, so words are moved unfiltered and an exe spanning a 4 GB line refuses to
/// rebase; read the FDE table (.eh_frame_hdr, __unwind_info) if that shows up.
pub(crate) fn functions() -> &'static [[u32; 3]] {
    &[]
}

/// The exe's data and what refers to it (windows.rs `data_refs`), for the rebase's other filter.
/// ponytail: off here; scan __TEXT / .text the same way if a revive ever breaks on it.
pub(crate) fn data_refs() -> (Vec<(usize, usize)>, Vec<u32>) {
    (Vec::new(), Vec::new())
}

/// Page state of a mapping with these access bits; 0 for no access.
pub(super) fn state_of(r: bool, w: bool, x: bool) -> u32 {
    match (r, w, x) {
        (_, true, true) => PAGE_EXECUTE_READWRITE,
        (_, true, false) => PAGE_READWRITE,
        (_, false, true) => PAGE_EXECUTE_READ,
        (true, false, false) => PAGE_READONLY,
        _ => 0,
    }
}

/// Append the run [at, end) to `pages` (offset, len, state, clean), merging with the last run.
pub(super) fn push(pages: &mut Vec<(usize, usize, u32, bool)>, at: usize, end: usize, state: u32, clean: bool) {
    match pages.last_mut() {
        Some(last) if last.2 == state && last.3 == clean && last.0 + last.1 == at => last.1 += end - at,
        _ => pages.push((at, end - at, state, clean)),
    }
}

/// FNV-1a over `b`: folds a link stamp (GNU build-id, LC_UUID) to 64 bits.
pub(super) fn fnv1a(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x100_0000_01b3))
}

// ---------------------------------------------------------------------------------------
// Pages

/// Reserve `len` bytes at exactly `addr`; false if anything is mapped there. Linux asks for
/// MAP_FIXED_NOREPLACE (kernels before 4.17 treat it as a hint); macOS has none, so `addr` is
/// a hint there. Either way a mapping elsewhere is undone.
pub(in super::super) unsafe fn reserve(addr: usize, len: usize) -> bool {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | RESERVE_FLAGS;
    let p = unsafe { mmap(addr, len, libc::PROT_NONE, flags, -1, 0) };
    if p != addr && p != usize::MAX {
        unsafe { munmap(p, len) };
    }
    p == addr
}

/// Back reserved pages with zeroed memory with protection `state` (pages materialise on first
/// touch).
pub(in super::super) unsafe fn commit(addr: usize, len: usize, state: u32) -> bool {
    unsafe { mprotect(addr, len, prot(state)) }
}

/// Free a reservation made by `reserve`.
pub(in super::super) unsafe fn release(addr: usize, len: usize) {
    unsafe { munmap(addr, len) };
}

/// Give back the memory of pages whose contents no longer matter (free allocator blocks).
/// They stay accessible: anonymous pages read as zero again, file view pages as the file.
pub(in super::super) unsafe fn decommit(addr: usize, len: usize) {
    // Safety: the caller owns [addr, addr + len) and needs none of its contents.
    unsafe { madvise(addr, len, DISCARD) };
}

/// Undo `decommit`: nothing to do, the pages never stopped being accessible.
pub(in super::super) unsafe fn recommit(_addr: usize, _len: usize) -> bool {
    true
}

/// Change the protection of committed pages.
#[allow(dead_code)] // tests and engine backends
pub(in super::super) unsafe fn protect(addr: usize, len: usize, state: u32) -> bool {
    unsafe { mprotect(addr, len, prot(state)) }
}

// ---------------------------------------------------------------------------------------
// Snapshot files

pub(in super::super) fn pwrite(f: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    f.write_at(buf, at)
}

pub(in super::super) fn pread(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.read_at(buf, at)
}

/// Open a snapshot for reading and writing (in-place hibernate), or with `create` create it
/// empty. Never truncate a snapshot that may be mapped: MAP_PRIVATE pages of a shrunk file
/// raise SIGBUS (hibernate writes a new file and renames it over).
pub(in super::super) fn open_rwx(path: &Path, create: bool) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true);
    if create {
        o.create(true).truncate(true);
    }
    o.open(path)
}

/// Open a snapshot read-only (enough for a copy-on-write revive, executable pages included).
pub(in super::super) fn open_rx(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Write pages (source address, file offset) into the file. Positioned writes are cheap here
/// (no Windows cache-manager cost), so no writable view.
pub(in super::super) unsafe fn copy_pages(f: &File, _len: usize, pages: impl Iterator<Item = (usize, usize)>, _durable: bool) -> io::Result<()> {
    let mut run: Option<(usize, usize, usize)> = None; // (source, file offset, len)
    let flush = |r: (usize, usize, usize)| {
        // Safety: callers pass readable arena pages.
        let src = unsafe { std::slice::from_raw_parts(r.0 as *const u8, r.2) };
        f.write_all_at(src, r.1 as u64)
    };
    for (src, at) in pages {
        match &mut run {
            Some(r) if r.0 + r.2 == src && r.1 + r.2 == at => r.2 += PAGE,
            _ => {
                if let Some(r) = run.replace((src, at, PAGE)) {
                    flush(r)?;
                }
            }
        }
    }
    run.map_or(Ok(()), flush)
}

/// A revived arena: the whole slot is one reservation with file runs mapped over it, so one
/// munmap frees everything. The mapped file stays referenced by the kernel, not by us.
pub(in super::super) struct View;
pub(in super::super) struct Mapping;

pub(in super::super) unsafe fn unmap(base: usize, _v: View) -> Mapping {
    unsafe { munmap(base, SLOT_SIZE) };
    Mapping
}

/// Start reading address ranges [start, len] of mapped snapshot runs into the page cache
/// (madvise MADV_WILLNEED on a file mapping schedules readahead and returns). Linux reads at
/// most about one readahead window (read_ahead_kb, 128 KiB by default) per call and drops the
/// rest, so the ranges go in 128 KiB calls: measured on NVMe (ext4, kernel 7.0), one call per
/// range left a cold revive as slow as none (230 ms to touch 58 MB), 128 KiB calls made it as
/// fast as warm (15 ms) for ~21 ms of calls. Failure only loses the hint.
// ponytail: fixed 128 KiB on every OS; not measured on macOS.
pub(in super::super) fn prefetch(ranges: &[[usize; 2]]) {
    const STEP: usize = 128 << 10;
    for &[at, len] in ranges {
        for k in (0..len).step_by(STEP) {
            // Safety: advice only; the range is ours or no longer mapped (then ENOMEM).
            unsafe { madvise(at + k, STEP.min(len - k), libc::MADV_WILLNEED) };
        }
    }
}

/// Map a snapshot's stored runs (first chunk, count, file chunk) copy-on-write at `base`,
/// reserve the rest of the slot and restore the page states (offset, len, state) of [0, len).
pub(in super::super) unsafe fn map_snapshot(file: &File, base: usize, _len: usize, runs: &[(usize, usize, usize)], pages: &[(usize, usize, u32)]) -> io::Result<View> {
    if !unsafe { reserve(base, SLOT_SIZE) } {
        return Err(io::Error::other(format!("cannot reserve arena slot at {base:#x}: {}", io::Error::last_os_error())));
    }
    let fail = |what: &str, at: usize| {
        let e = io::Error::other(format!("{what} at {at:#x}: {}", io::Error::last_os_error()));
        unsafe { munmap(base, SLOT_SIZE) };
        Err(e)
    };
    // MAP_FIXED is safe here: it replaces our own reservation.
    for &(g0, n, fc) in runs {
        let at = base + g0 * GRAN;
        let flags = libc::MAP_PRIVATE | libc::MAP_FIXED;
        if unsafe { mmap(at, n * GRAN, libc::PROT_READ | libc::PROT_WRITE, flags, file.as_raw_fd(), fc * GRAN) } != at {
            return fail("cannot map snapshot chunk", at);
        }
    }
    // Views and gaps alike: protection is all a page needs (gap pages are zero-fill).
    for &(off, plen, state) in pages {
        let (at, p) = (base + off, prot(state));
        // The kernel may refuse PROT_EXEC on a file view (a noexec mount, often /tmp on Linux;
        // unsigned file pages on macOS): executable runs (JIT code) become anonymous copies.
        if !unsafe { mprotect(at, plen, p) } && !(p & libc::PROT_EXEC != 0 && unsafe { to_anonymous(at, plen) && mprotect(at, plen, p) }) {
            return fail("cannot restore page state", at);
        }
    }
    Ok(View)
}

// ---------------------------------------------------------------------------------------
// Audit

/// Shared libraries for snapshot rebasing (arena_rebase.rs).
/// ponytail: none recorded; arenas hold no pointers into shared libraries on Linux today (the
/// audit's 20x ASLR stress run). Record the loaded images when a port needs it.
pub(in super::super) fn modules() -> Vec<Module> {
    Vec::new()
}

/// See windows.rs; no modules are recorded here (`modules`).
pub(in super::super) fn exports(_base: usize) -> Vec<(u32, String)> {
    Vec::new()
}

pub(in super::super) fn export_addr(_base: usize, _name: &str) -> Option<usize> {
    None
}

/// What an outside pointer found by the audit points at.
pub(in super::super) enum Target {
    /// Not a violation: unmapped or our own exe image.
    Skip,
    /// Looks like an integer that happens to hit memory (unused here: libc has no heap walk,
    /// so heap hits need a differential check: rebuild the page in a child and compare).
    #[allow(dead_code)]
    Noise,
    /// (kind: "heap", "mapped", "dll" or "other"; label naming the target).
    Hit(&'static str, String),
}

/// "!symbol+offset" of the nearest dynamic symbol at or below `v`, if any.
pub(super) fn symbol(v: usize) -> String {
    // Safety: dladdr only reads loader state; the returned name is a static C string.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(v as *const c_void, &mut info) == 0 || info.dli_sname.is_null() {
            return String::new();
        }
        let name = std::ffi::CStr::from_ptr(info.dli_sname).to_string_lossy();
        format!("!{name}+{:#x}", v - info.dli_saddr as usize)
    }
}

/// Time since this boot, asleep included.
pub(crate) fn uptime() -> std::time::Duration {
    #[cfg(target_os = "linux")]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    #[cfg(not(target_os = "linux"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // Safety: `t` is a valid out pointer. On failure it stays 0: every file is then checked.
    unsafe { libc::clock_gettime(CLOCK, &mut t) };
    std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// Windows retries refused memory requests; with overcommit a refusal here is final.
pub(in super::super) fn stall(mut attempt: impl FnMut() -> bool) -> bool {
    attempt()
}
