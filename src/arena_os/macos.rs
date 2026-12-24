//! macOS layer of the arena (tasks/platform-ports.md, section "macOS arena layer"): the POSIX
//! half is unix.rs; here the libc page calls, page states from mach_vm_region, the Mach-O image
//! range and LC_UUID stamp, and audit classification. Executables are always PIE: every revive
//! in another process rebases the exe's pointers (arena_rebase.rs, code_addr delta).

use super::*;

#[path = "unix.rs"]
mod unix;
pub(super) use unix::*;

/// os << 16 | arch (tasks/platform-ports.md section D): 3 = macos; 2 = aarch64, 1 = x86_64.
pub(super) const PLATFORM: u32 = 3 << 16 | if cfg!(target_arch = "aarch64") { 2 } else { 1 };

/// No MAP_FIXED_NOREPLACE on macOS: `reserve` passes the address as a hint and checks the
/// result (unix.rs).
const RESERVE_FLAGS: i32 = 0;

// libc wrappers: Darwin has no stable raw system call interface.
// ponytail: an engine that interposes mmap here (hooks/macos.rs) must leave these reachable,
// e.g. through mach_vm_allocate or by resolving the libsystem_kernel symbols.
unsafe fn mmap(addr: usize, len: usize, prot: i32, flags: i32, fd: i32, off: usize) -> usize {
    unsafe { libc::mmap(addr as *mut c_void, len, prot, flags, fd, off as libc::off_t) as usize }
}
unsafe fn munmap(addr: usize, len: usize) -> bool {
    unsafe { libc::munmap(addr as *mut c_void, len) == 0 }
}
unsafe fn mprotect(addr: usize, len: usize, prot: i32) -> bool {
    unsafe { libc::mprotect(addr as *mut c_void, len, prot) == 0 }
}
unsafe fn madvise(addr: usize, len: usize, advice: i32) {
    unsafe { libc::madvise(addr as *mut c_void, len, advice) };
}

/// `decommit` advice (reclaimed under memory pressure; MADV_DONTNEED does not free on macOS).
const DISCARD: i32 = libc::MADV_FREE;

// In libSystem (always linked); the libc crate does not bind them.
unsafe extern "C" {
    fn mach_vm_region(
        task: libc::vm_map_t,
        address: *mut libc::mach_vm_address_t,
        size: *mut libc::mach_vm_size_t,
        flavor: i32,
        info: *mut i32,
        count: *mut libc::mach_msg_type_number_t,
        object_name: *mut libc::mach_port_t,
    ) -> libc::kern_return_t;
    fn sys_icache_invalidate(start: *mut c_void, len: usize);
}

/// Make instruction fetches see bytes just written to [addr, addr + len) (arm64 caches are not
/// coherent for code).
pub(super) unsafe fn flush_icache(addr: usize, len: usize) {
    unsafe { sys_icache_invalidate(addr as *mut c_void, len) };
}

/// Mapped regions overlapping [lo, hi): (start, end, VM_PROT_* bits).
fn regions(lo: usize, hi: usize) -> Vec<(usize, usize, i32)> {
    const VM_REGION_BASIC_INFO_64: i32 = 9;
    // vm_region_basic_info_64 is 9 ints (pack(4)); protection is the first.
    let mut out = Vec::new();
    let mut addr = lo as u64;
    loop {
        let (mut size, mut info, mut count, mut object) = (0u64, [0i32; 9], 9u32, 0u32);
        // Safety: the buffers match the flavor's size; the call only reads our address space.
        // libc deprecates its mach bindings in favour of the mach2 crate; one call is no reason
        // for a new dependency.
        #[allow(deprecated)]
        let kr = unsafe { mach_vm_region(libc::mach_task_self(), &mut addr, &mut size, VM_REGION_BASIC_INFO_64, info.as_mut_ptr(), &mut count, &mut object) };
        if kr != 0 || addr as usize >= hi {
            break; // KERN_INVALID_ADDRESS: nothing mapped at or above `addr`
        }
        out.push((addr as usize, (addr + size) as usize, info[0]));
        addr += size;
    }
    out
}

/// Page runs of [0, len) from the OS: (offset, len, state, clean).
// ponytail: `clean` is always false, so an in-place hibernate rewrites every live page of the
// chunks it keeps (correct, not incremental). Upgrade: mincore() MINCORE_MODIFIED /
// MINCORE_COPIED per file-view page, once checked against copy-on-write views on hardware.
pub(super) unsafe fn query_pages(base: usize, len: usize) -> Vec<(usize, usize, u32, bool)> {
    let mut pages = Vec::new();
    let mut at = 0;
    for (s, e, p) in regions(base, base + len) {
        let (lo, hi) = (s.max(base) - base, (e - base).min(len));
        if lo > at {
            push(&mut pages, at, lo, 0, false);
        }
        let state = state_of(p & libc::VM_PROT_READ != 0, p & libc::VM_PROT_WRITE != 0, p & libc::VM_PROT_EXECUTE != 0);
        push(&mut pages, lo, hi, state, false);
        at = hi;
    }
    if at < len {
        push(&mut pages, at, len, 0, false);
    }
    pages
}

/// Replace the (readable) mapping at [at, at + len) with an anonymous copy of its bytes. No
/// mremap here: copy out, map fresh anonymous pages over the range, copy back.
unsafe fn to_anonymous(at: usize, len: usize) -> bool {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    let rw = libc::PROT_READ | libc::PROT_WRITE;
    // Safety: `tmp` is fresh; MAP_FIXED replaces a range of our own slot.
    unsafe {
        let tmp = mmap(0, len, rw, flags, -1, 0);
        if tmp == usize::MAX {
            return false;
        }
        std::ptr::copy_nonoverlapping(at as *const u8, tmp as *mut u8, len);
        let ok = mmap(at, len, rw, flags | libc::MAP_FIXED, -1, 0) == at;
        if ok {
            std::ptr::copy_nonoverlapping(tmp as *const u8, at as *mut u8, len);
            flush_icache(at, len); // executable runs are what come here
        }
        munmap(tmp, len);
        ok
    }
}

// ---------------------------------------------------------------------------------------
// Image

unsafe extern "C" {
    /// The Mach-O header of the main executable (ld64 defines it), at the start of __TEXT.
    static _mh_execute_header: u8;
}

/// Load commands of the Mach-O image whose header is at `b[0]`, laid out as in the file
/// (header and commands sit at the same offsets in memory): (cmd, offset) pairs.
fn load_commands(b: &[u8]) -> Option<Vec<(u32, usize)>> {
    let u32_at = |o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
    if u32_at(0)? != 0xfeed_facf {
        return None; // MH_MAGIC_64 only (thin 64-bit images; a fat file is not read)
    }
    let (ncmds, mut o) = (u32_at(16)? as usize, 32);
    let mut out = Vec::with_capacity(ncmds.min(256));
    for _ in 0..ncmds.min(256) {
        let (cmd, size) = (u32_at(o)?, u32_at(o + 4)? as usize);
        out.push((cmd, o));
        if size < 8 {
            return None;
        }
        o += size;
    }
    Some(out)
}

/// Our exe's header and load commands as mapped.
fn header_bytes() -> &'static [u8] {
    let h = &raw const _mh_execute_header as usize;
    // Safety: the mapped header; sizeofcmds (offset 20) bounds the commands after its 32 bytes.
    unsafe {
        let sizeofcmds = *((h + 20) as *const u32) as usize;
        std::slice::from_raw_parts(h as *const u8, 32 + sizeofcmds)
    }
}

/// [start, end) of our exe image as loaded: the header (start of __TEXT) to the end of the
/// highest segment, __PAGEZERO left out.
pub(super) fn image() -> (usize, usize) {
    const LC_SEGMENT_64: u32 = 0x19;
    let b = header_bytes();
    let lo = b.as_ptr() as usize;
    let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) as usize;
    let (mut text, mut end) = (None, 0);
    for (cmd, o) in load_commands(b).unwrap_or_default() {
        // segment_command_64: segname[16] at 8, vmaddr at 24, vmsize at 32.
        if cmd != LC_SEGMENT_64 || &b[o + 8..o + 19] == b"__PAGEZERO\0" {
            continue;
        }
        if &b[o + 8..o + 15] == b"__TEXT\0" {
            text = Some(u64_at(o + 24));
        }
        end = end.max(u64_at(o + 24) + u64_at(o + 32));
    }
    match text {
        // The slide is where __TEXT sits now minus where it was linked.
        Some(t) => (lo, end - t + lo),
        None => (lo, lo + b.len()),
    }
}

/// LC_UUID of the image in `b` (header at offset 0), folded to 64 bits: the same for the
/// running exe and its file, different for every link.
fn uuid_stamp(b: &[u8]) -> Option<u64> {
    const LC_UUID: u32 = 0x1b;
    let (_, o) = load_commands(b)?.into_iter().find(|c| c.0 == LC_UUID)?;
    Some(fnv1a(b.get(o + 8..o + 24)?))
}

/// Our image's LC_UUID (ld64 writes one per link), folded to 64 bits.
pub(super) fn image_stamp() -> Option<u64> {
    uuid_stamp(header_bytes())
}

/// `image_stamp` of the Mach-O file at `path`, without running it.
pub(super) fn file_stamp(path: &std::path::Path) -> Option<u64> {
    use std::io::Read;
    let mut b = Vec::new();
    // The load commands follow the header in the first pages.
    std::fs::File::open(path).ok()?.take(64 << 10).read_to_end(&mut b).ok()?;
    uuid_stamp(&b)
}

// ---------------------------------------------------------------------------------------
// Audit

/// Classifies audit targets against one walk of the address space. System libraries live in
/// the dyld shared cache, whose slide changes per boot: any "dll" hit breaks a revive after a
/// reboot.
pub(super) struct Classifier {
    exe: (usize, usize),
    regions: Vec<(usize, usize, i32)>,
}

impl Classifier {
    pub(super) fn new() -> Classifier {
        Classifier { exe: image(), regions: regions(0, usize::MAX) }
    }

    pub(super) fn classify(&mut self, v: usize) -> Target {
        if (self.exe.0..self.exe.1).contains(&v) {
            return Target::Skip;
        }
        let i = self.regions.partition_point(|r| r.1 <= v);
        let Some(&(s, ..)) = self.regions.get(i).filter(|r| r.0 <= v) else { return Target::Skip };
        // Safety: dladdr only reads loader state; the returned name is a static C string.
        let image = unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            (libc::dladdr(v as *const c_void, &mut info) != 0 && !info.dli_fname.is_null()).then(|| std::ffi::CStr::from_ptr(info.dli_fname).to_string_lossy().into_owned())
        };
        if let Some(path) = image {
            let name = path.rsplit('/').next().unwrap_or(&path);
            return Target::Hit("dll", format!("dll {name}{}", symbol(v)));
        }
        let mut buf = [0u8; 1024];
        // Safety: writes at most `buf.len()` bytes; returns the path length, 0 if anonymous.
        let n = unsafe { libc::proc_regionfilename(libc::getpid(), v as u64, buf.as_mut_ptr() as *mut c_void, buf.len() as u32) };
        if n > 0 {
            let path = String::from_utf8_lossy(&buf[..n as usize]);
            return Target::Hit("mapped", format!("mapped {}", path.rsplit('/').next().unwrap_or(&path)));
        }
        Target::Hit("heap", format!("heap region {s:#x}"))
    }
}
