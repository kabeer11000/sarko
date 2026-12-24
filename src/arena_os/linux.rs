//! Linux layer of the arena (tasks/platform-ports.md 1.1, tasks/linux-port.md): fixed-address
//! reservations with MAP_FIXED_NOREPLACE, commit = mprotect, snapshot runs mapped
//! MAP_PRIVATE|MAP_FIXED over the slot's own reservation, page states from /proc/self/maps and
//! dirty view pages from /proc/self/pagemap. Page states use the Win32 PAGE_* values (the
//! neutral encoding, arena.rs), translated to PROT_* here.
// ponytail: Linux only; the mmap/mprotect half moves to a shared unix.rs when macOS starts.

use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;

/// os << 16 | arch (tasks/platform-ports.md section D): 2 = linux, 1 = x86_64.
pub(super) const PLATFORM: u32 = 2 << 16 | 1;

// Raw system calls, not the libc wrappers: the SpiderMonkey backend will interpose mmap and
// friends with `--wrap` (tasks/platform-ports.md 1.7) to carve engine pages out of the current
// slot; the arena's own page calls must bypass that, like KernelBase on Windows.
unsafe fn mmap(addr: usize, len: usize, prot: i32, flags: i32, fd: i32, off: usize) -> usize {
    unsafe { libc::syscall(libc::SYS_mmap, addr, len, prot, flags, fd, off) as usize }
}
unsafe fn munmap(addr: usize, len: usize) -> bool {
    unsafe { libc::syscall(libc::SYS_munmap, addr, len) == 0 }
}
unsafe fn mprotect(addr: usize, len: usize, prot: i32) -> bool {
    unsafe { libc::syscall(libc::SYS_mprotect, addr, len, prot) == 0 }
}

fn prot(state: u32) -> i32 {
    use libc::{PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE};
    // ponytail: PAGE_GUARD has no Linux form; guard pages come back as plain no-access.
    match state & 0xff {
        PAGE_READONLY => PROT_READ,
        PAGE_READWRITE | PAGE_WRITECOPY => PROT_READ | PROT_WRITE,
        PAGE_EXECUTE_READ => PROT_READ | PROT_EXEC,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => PROT_READ | PROT_WRITE | PROT_EXEC,
        _ => PROT_NONE,
    }
}

/// State of a /proc/self/maps permission field ("rwxp"); 0 for no access.
fn state_of(perms: &[u8]) -> u32 {
    match (perms[0] == b'r', perms[1] == b'w', perms[2] == b'x') {
        (_, true, true) => PAGE_EXECUTE_READWRITE,
        (_, true, false) => PAGE_READWRITE,
        (_, false, true) => PAGE_EXECUTE_READ,
        (true, false, false) => PAGE_READONLY,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------------------
// Pages

/// Reserve `len` bytes at exactly `addr`; false if anything is mapped there. NOREPLACE never
/// clobbers an existing mapping; kernels before 4.17 treat it as a hint, hence the check.
pub(super) unsafe fn reserve(addr: usize, len: usize) -> bool {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED_NOREPLACE;
    let p = unsafe { mmap(addr, len, libc::PROT_NONE, flags, -1, 0) };
    if p != addr && p != usize::MAX {
        unsafe { munmap(p, len) };
    }
    p == addr
}

/// Back reserved pages with zeroed memory with protection `state` (pages materialise on first
/// touch).
pub(super) unsafe fn commit(addr: usize, len: usize, state: u32) -> bool {
    unsafe { mprotect(addr, len, prot(state)) }
}

/// Free a reservation made by `reserve`.
pub(super) unsafe fn release(addr: usize, len: usize) {
    unsafe { munmap(addr, len) };
}

/// Change the protection of committed pages.
#[allow(dead_code)] // tests and engine backends
pub(super) unsafe fn protect(addr: usize, len: usize, state: u32) -> bool {
    unsafe { mprotect(addr, len, prot(state)) }
}

/// Mappings overlapping [lo, hi) from /proc/self/maps: (start, end, perms, inode != 0, path).
pub fn maps(lo: usize, hi: usize) -> Vec<(usize, usize, [u8; 4], bool, String)> {
    let text = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut f = line.split_ascii_whitespace();
        let (Some(range), Some(perms), Some(_off), Some(_dev), Some(inode)) = (f.next(), f.next(), f.next(), f.next(), f.next()) else {
            continue;
        };
        let Some((s, e)) = range.split_once('-') else { continue };
        let (Ok(s), Ok(e)) = (usize::from_str_radix(s, 16), usize::from_str_radix(e, 16)) else { continue };
        if e <= lo || s >= hi || perms.len() < 4 {
            continue;
        }
        let p: [u8; 4] = perms.as_bytes()[..4].try_into().unwrap();
        out.push((s, e, p, inode != "0", f.collect::<Vec<_>>().join(" ")));
    }
    out
}

/// Page runs of [0, len) from the OS: (offset, len, state, clean), where `clean` marks pages of
/// a file view never written since the revive. A written MAP_PRIVATE file page becomes an
/// anonymous copy; pagemap shows that as present without the file bit, or as swapped.
pub(super) unsafe fn query_pages(base: usize, len: usize) -> Vec<(usize, usize, u32, bool)> {
    const PRESENT: u64 = 1 << 63;
    const SWAPPED: u64 = 1 << 62;
    const FILE: u64 = 1 << 61;
    fn push(pages: &mut Vec<(usize, usize, u32, bool)>, at: usize, end: usize, state: u32, clean: bool) {
        match pages.last_mut() {
            Some(last) if last.2 == state && last.3 == clean && last.0 + last.1 == at => last.1 += end - at,
            _ => pages.push((at, end - at, state, clean)),
        }
    }
    let mut pages: Vec<(usize, usize, u32, bool)> = Vec::new();
    let pagemap = std::fs::File::open("/proc/self/pagemap").ok();
    let mut at = 0;
    for (s, e, perms, file, _) in maps(base, base + len) {
        let (lo, hi) = (s.max(base) - base, (e - base).min(len));
        if lo > at {
            push(&mut pages, at, lo, 0, false);
        }
        let state = state_of(&perms);
        match &pagemap {
            Some(pm) if file && state != 0 => {
                let first = lo / PAGE;
                let n = (hi - lo).div_ceil(PAGE);
                let mut buf = vec![0u8; n * 8];
                let ok = pm.read_exact_at(&mut buf, ((base / PAGE + first) * 8) as u64).is_ok();
                for i in 0..n {
                    let w = u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap());
                    let dirty = !ok || (w & PRESENT != 0 && w & FILE == 0) || w & SWAPPED != 0;
                    let p = lo + i * PAGE;
                    push(&mut pages, p, (p + PAGE).min(hi), state, !dirty);
                }
            }
            _ => push(&mut pages, lo, hi, state, false),
        }
        at = hi;
    }
    if at < len {
        push(&mut pages, at, len, 0, false);
    }
    pages
}

// ---------------------------------------------------------------------------------------
// Snapshot files

pub(super) fn pwrite(f: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    f.write_at(buf, at)
}

pub(super) fn pread(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.read_at(buf, at)
}

/// Open a snapshot for reading and writing (in-place hibernate), or with `create` create it
/// empty. Never truncate a snapshot that may be mapped: MAP_PRIVATE pages of a shrunk file
/// raise SIGBUS (hibernate writes a new file and renames it over).
pub(super) fn open_rwx(path: &Path, create: bool) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true);
    if create {
        o.create(true).truncate(true);
    }
    o.open(path)
}

/// Open a snapshot read-only (enough for a copy-on-write revive, executable pages included).
pub(super) fn open_rx(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Write pages (source address, file offset) into the file. Positioned writes are cheap here
/// (no Windows cache-manager cost), so no writable view.
pub(super) unsafe fn copy_pages(f: &File, _len: usize, pages: impl Iterator<Item = (usize, usize)>, _durable: bool) -> io::Result<()> {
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
pub(super) struct View;
pub(super) struct Mapping;

pub(super) unsafe fn unmap(base: usize, _v: View) -> Mapping {
    unsafe { munmap(base, SLOT_SIZE) };
    Mapping
}

/// Start reading address ranges [start, len] of mapped snapshot runs into the page cache
/// (madvise MADV_WILLNEED on a file mapping schedules readahead and returns). The kernel reads
/// at most about one readahead window (read_ahead_kb, 128 KiB by default) per call and drops
/// the rest, so the ranges go in 128 KiB calls: measured on NVMe (ext4, kernel 7.0), one call
/// per range left a cold revive as slow as none (230 ms to touch 58 MB), 128 KiB calls made it
/// as fast as warm (15 ms) for ~21 ms of calls. Failure only loses the hint.
// ponytail: fixed 128 KiB; read the device's read_ahead_kb if a larger default shows up.
pub(super) fn prefetch(ranges: &[[usize; 2]]) {
    const STEP: usize = 128 << 10;
    for &[at, len] in ranges {
        for k in (0..len).step_by(STEP) {
            // Safety: advice only; the range is ours or no longer mapped (then ENOMEM).
            unsafe { libc::syscall(libc::SYS_madvise, at + k, STEP.min(len - k), libc::MADV_WILLNEED) };
        }
    }
}

/// Map a snapshot's stored runs (first chunk, count, file chunk) copy-on-write at `base`,
/// reserve the rest of the slot and restore the page states (offset, len, state) of [0, len).
pub(super) unsafe fn map_snapshot(file: &File, base: usize, _len: usize, runs: &[(usize, usize, usize)], pages: &[(usize, usize, u32)]) -> io::Result<View> {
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
        // A snapshot on a noexec mount (often /tmp): the kernel refuses PROT_EXEC on its file
        // views, so executable runs (JIT code) become anonymous copies.
        if !unsafe { mprotect(at, plen, p) } && !(p & libc::PROT_EXEC != 0 && unsafe { to_anonymous(at, plen) && mprotect(at, plen, p) }) {
            return fail("cannot restore page state", at);
        }
    }
    Ok(View)
}

/// Replace the (readable) mapping at [at, at + len) with an anonymous copy of its bytes.
unsafe fn to_anonymous(at: usize, len: usize) -> bool {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    // Safety: `tmp` is fresh; mremap moves its pages over our own slot's range.
    unsafe {
        let tmp = mmap(0, len, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0);
        if tmp == usize::MAX {
            return false;
        }
        std::ptr::copy_nonoverlapping(at as *const u8, tmp as *mut u8, len);
        let moved = libc::syscall(libc::SYS_mremap, tmp, len, len, libc::MREMAP_MAYMOVE | libc::MREMAP_FIXED, at) as usize == at;
        if !moved {
            munmap(tmp, len);
        }
        moved
    }
}

// ---------------------------------------------------------------------------------------
// Audit

unsafe extern "C" {
    static __executable_start: u8;
    static _end: u8;
}

/// [start, end) of our exe image, .bss included (non-PIE today: the linked addresses).
pub(super) fn image() -> (usize, usize) {
    (&raw const __executable_start as usize, &raw const _end as usize)
}

/// Our image's GNU build-id note (the linker's hash of the output), folded to 64 bits: the same
/// after a copy or a re-download, different for every link. None if the linker wrote none
/// (`build_id` then uses the file's size and mtime).
pub(super) fn image_stamp() -> Option<u64> {
    let (lo, hi) = image();
    // Safety: our own mapped image from its ELF header to `_end` (non-PIE: linked addresses).
    let b = unsafe { std::slice::from_raw_parts(lo as *const u8, hi - lo) };
    gnu_build_id(b, false)
}

/// `image_stamp` of the ELF file at `path`, without running it.
pub(super) fn file_stamp(path: &std::path::Path) -> Option<u64> {
    use std::io::Read;
    let mut b = Vec::new();
    // The notes sit in the first pages, after the program headers.
    std::fs::File::open(path).ok()?.take(64 << 10).read_to_end(&mut b).ok()?;
    gnu_build_id(&b, true)
}

/// The NT_GNU_BUILD_ID note of the ELF64 image in `b`, laid out as in the file (`file`) or as
/// mapped from its first PT_LOAD.
fn gnu_build_id(b: &[u8], file: bool) -> Option<u64> {
    let u16_at = |o: usize| Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?) as usize);
    let u32_at = |o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as usize);
    let u64_at = |o: usize| Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?) as usize);
    if b.get(0..5)? != b"\x7fELF\x02" {
        return None;
    }
    let (phoff, phsize, phnum) = (u64_at(0x20)?, u16_at(0x36)?, u16_at(0x38)?);
    let ph = |i: usize| phoff + i * phsize;
    let load0 = (0..phnum).find(|&i| u32_at(ph(i)) == Some(1)).and_then(|i| u64_at(ph(i) + 16))?;
    for i in 0..phnum.min(64) {
        if u32_at(ph(i))? != 4 {
            continue; // PT_NOTE only
        }
        let at = if file { u64_at(ph(i) + 8)? } else { u64_at(ph(i) + 16)?.checked_sub(load0)? };
        let end = at + u64_at(ph(i) + 32)?;
        let mut o = at;
        while o + 12 <= end {
            let (namesz, descsz, kind) = (u32_at(o)?, u32_at(o + 4)?, u32_at(o + 8)?);
            let name = o + 12;
            let desc = name + (namesz + 3) / 4 * 4;
            if kind == 3 && b.get(name..name + namesz)? == b"GNU\0" {
                // FNV-1a over the id bytes.
                return Some(b.get(desc..desc + descsz)?.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x100_0000_01b3)));
            }
            o = desc + (descsz + 3) / 4 * 4;
        }
    }
    None
}

/// Shared libraries for snapshot rebasing (arena_rebase.rs).
/// ponytail: none recorded; arenas hold no pointers into shared libraries on Linux today (the
/// audit's 20x ASLR stress run). Record `/proc/self/maps` entries when a port needs it.
pub(super) fn modules() -> Vec<Module> {
    Vec::new()
}

/// See windows.rs; no modules are recorded on Linux (`modules`).
pub(super) fn exports(_base: usize) -> Vec<(u32, String)> {
    Vec::new()
}

pub(super) fn export_addr(_base: usize, _name: &str) -> Option<usize> {
    None
}

/// What an outside pointer found by the audit points at.
pub(super) enum Target {
    /// Not a violation: unmapped or our own exe image.
    Skip,
    /// Looks like an integer that happens to hit memory (unused here: glibc has no heap walk,
    /// so heap hits need a differential check: rebuild the page in a child and compare).
    #[allow(dead_code)]
    Noise,
    /// (kind: "heap", "mapped", "dll" or "other"; label naming the target).
    Hit(&'static str, String),
}

/// Classifies audit targets against one read of /proc/self/maps. Shared libraries move on
/// every exec here (not per boot as on Windows), so any "dll" hit breaks the next revive.
pub(super) struct Classifier {
    exe: (usize, usize),
    maps: Vec<(usize, usize, [u8; 4], bool, String)>,
}

impl Classifier {
    pub(super) fn new() -> Classifier {
        // Linker-defined symbols bounding the (non-PIE) exe image, .bss included.
        let exe = (&raw const __executable_start as usize, &raw const _end as usize);
        Classifier { exe, maps: maps(0, usize::MAX) }
    }

    pub(super) fn classify(&mut self, v: usize) -> Target {
        if (self.exe.0..self.exe.1).contains(&v) {
            return Target::Skip;
        }
        let i = self.maps.partition_point(|m| m.1 <= v);
        let Some((s, _, _, file, path)) = self.maps.get(i).filter(|m| m.0 <= v) else { return Target::Skip };
        let name = path.rsplit('/').next().unwrap_or(path);
        let kind = match path.as_str() {
            "[heap]" => "heap",
            "[stack]" => "other",
            p if p.starts_with("[v") => "dll", // [vdso], [vvar]
            p if *file && (p.ends_with(".so") || p.contains(".so.")) => "dll",
            _ if *file => "mapped",
            _ => "heap", // anonymous: glibc arenas and large blocks, thread stacks
        };
        let label = match kind {
            "dll" => format!("dll {name}{}", symbol(v)),
            "mapped" => format!("mapped {name}"),
            _ if path.is_empty() => format!("heap region {s:#x}"),
            _ => format!("{kind} {path}"),
        };
        Target::Hit(kind, label)
    }
}

/// "!symbol+offset" of the nearest dynamic symbol at or below `v`, if any.
fn symbol(v: usize) -> String {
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
