//! Linux layer of the arena (tasks/platform-ports.md 1.1, tasks/linux-port.md): the POSIX half
//! (reservations, commit, snapshot views, file I/O) is unix.rs; here the raw page calls, page
//! states from /proc/self/maps and dirty view pages from /proc/self/pagemap, the ELF image and
//! build-id, and audit classification.

use super::*;
use std::os::unix::fs::FileExt;

#[path = "unix.rs"]
mod unix;
pub(super) use unix::*;

/// os << 16 | arch (tasks/platform-ports.md section D): 2 = linux, 1 = x86_64.
pub(super) const PLATFORM: u32 = 2 << 16 | 1;

/// `reserve` never clobbers an existing mapping (unix.rs).
const RESERVE_FLAGS: i32 = libc::MAP_NORESERVE | libc::MAP_FIXED_NOREPLACE;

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
unsafe fn madvise(addr: usize, len: usize, advice: i32) {
    unsafe { libc::syscall(libc::SYS_madvise, addr, len, advice) };
}

/// `decommit` advice (frees at once).
const DISCARD: i32 = libc::MADV_DONTNEED;

/// State of a /proc/self/maps permission field ("rwxp"); 0 for no access.
fn perms_state(perms: &[u8]) -> u32 {
    state_of(perms[0] == b'r', perms[1] == b'w', perms[2] == b'x')
}

// ---------------------------------------------------------------------------------------
// Pages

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
    let mut pages: Vec<(usize, usize, u32, bool)> = Vec::new();
    let pagemap = std::fs::File::open("/proc/self/pagemap").ok();
    let mut at = 0;
    for (s, e, perms, file, _) in maps(base, base + len) {
        let (lo, hi) = (s.max(base) - base, (e - base).min(len));
        if lo > at {
            push(&mut pages, at, lo, 0, false);
        }
        let state = perms_state(&perms);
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
                return Some(fnv1a(b.get(desc..desc + descsz)?));
            }
            o = desc + (descsz + 3) / 4 * 4;
        }
    }
    None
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
