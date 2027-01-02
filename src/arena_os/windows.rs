//! Win32 layer of the arena: page calls, snapshot file views, region queries for hibernate and
//! the audit. One file per OS with the same free functions (tasks/platform-ports.md section B);
//! page states use the Win32 PAGE_* values, which are the neutral encoding (arena.rs).

use super::*;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;

/// os << 16 | arch (tasks/platform-ports.md section D): 1 = windows, 1 = x86_64.
pub(super) const PLATFORM: u32 = 1 << 16 | 1;

type Handle = *mut c_void;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const MEM_DECOMMIT: u32 = 0x4000;
const FILE_MAP_COPY: u32 = 0x0001;
const FILE_MAP_WRITE: u32 = 0x0002;
const FILE_MAP_EXECUTE: u32 = 0x0020;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_EXECUTE: u32 = 0x2000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const MEM_PRIVATE: u32 = 0x20000;
const MEM_MAPPED: u32 = 0x40000;
const MEM_IMAGE: u32 = 0x100_0000;

// The SpiderMonkey backend (spikes/blitz-arena/src/js_sm/hooks.rs) patches the exe's kernel32
// VirtualAlloc/VirtualFree imports to carve engine pages out of the current slot. The
// arena's own page calls must bypass those hooks, so they go to KernelBase's exports directly.
static REAL_VA: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static REAL_VF: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn kernelbase(cache: &std::sync::atomic::AtomicUsize, name: &std::ffi::CStr) -> usize {
    let f = cache.load(Ordering::Relaxed);
    if f != 0 {
        return f;
    }
    // No allocation here: this runs inside the slot lock (an allocation would re-enter it).
    const DLL: [u16; 15] = {
        let b = b"kernelbase.dll\0";
        let mut w = [0u16; 15];
        let mut i = 0;
        while i < 15 {
            w[i] = b[i] as u16;
            i += 1;
        }
        w
    };
    let dll = DLL;
    // Safety: plain lookups; KernelBase is loaded in every Win32 process and exports both.
    let f = unsafe { GetProcAddress(GetModuleHandleW(dll.as_ptr()), name.as_ptr()) };
    assert!(f != 0, "KernelBase!{name:?} not found");
    cache.store(f, Ordering::Relaxed);
    f
}

#[allow(non_snake_case)]
unsafe fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void {
    let f: unsafe extern "system" fn(*mut c_void, usize, u32, u32) -> *mut c_void =
        unsafe { std::mem::transmute(kernelbase(&REAL_VA, c"VirtualAlloc")) };
    unsafe { f(addr, size, kind, protect) }
}

#[allow(non_snake_case)]
unsafe fn VirtualFree(addr: *mut c_void, size: usize, kind: u32) -> i32 {
    let f: unsafe extern "system" fn(*mut c_void, usize, u32) -> i32 = unsafe { std::mem::transmute(kernelbase(&REAL_VF, c"VirtualFree")) };
    unsafe { f(addr, size, kind) }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcAddress(module: Handle, name: *const std::ffi::c_char) -> usize;
    fn CreateFileMappingW(
        file: Handle,
        attrs: *mut c_void,
        protect: u32,
        max_hi: u32,
        max_lo: u32,
        name: *const u16,
    ) -> Handle;
    fn MapViewOfFileEx(
        map: Handle,
        access: u32,
        off_hi: u32,
        off_lo: u32,
        bytes: usize,
        base: *mut c_void,
    ) -> *mut c_void;
    fn UnmapViewOfFile(base: *const c_void) -> i32;
    fn FlushViewOfFile(base: *const c_void, bytes: usize) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn VirtualQuery(addr: *const c_void, info: *mut MemInfo, len: usize) -> usize;
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn GetModuleFileNameW(module: Handle, buf: *mut u16, len: u32) -> u32;
    fn K32GetMappedFileNameW(process: Handle, addr: *const c_void, buf: *mut u16, len: u32) -> u32;
    fn GetCurrentProcess() -> Handle;
    fn GetModuleHandleExW(flags: u32, address: *const u16, module: *mut Handle) -> i32;
    fn FreeLibrary(module: Handle) -> i32;
    fn K32EnumProcessModules(process: Handle, modules: *mut Handle, bytes: u32, needed: *mut u32) -> i32;
    fn VirtualProtect(addr: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32;
    fn GetProcessHeaps(n: u32, heaps: *mut Handle) -> u32;
    fn HeapLock(heap: Handle) -> i32;
    fn HeapUnlock(heap: Handle) -> i32;
    fn HeapWalk(heap: Handle, entry: *mut HeapEntry) -> i32;
    fn PrefetchVirtualMemory(process: Handle, n: usize, ranges: *const [usize; 2], flags: u32) -> i32;
}

/// PROCESS_HEAP_ENTRY (64-bit).
#[repr(C)]
struct HeapEntry {
    data: usize,
    size: u32,
    overhead: u8,
    region: u8,
    flags: u16,
    rest: [u8; 24],
}

/// MEMORY_BASIC_INFORMATION (64-bit).
#[repr(C)]
#[derive(Default)]
struct MemInfo {
    base: usize,
    alloc_base: usize,
    alloc_protect: u32,
    partition: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

fn query(addr: usize) -> Option<MemInfo> {
    let mut mi = MemInfo::default();
    // Safety: VirtualQuery only reads the address-space layout.
    let ok = unsafe { VirtualQuery(addr as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
    (ok != 0).then_some(mi)
}

// ---------------------------------------------------------------------------------------
// Pages

/// Reserve `len` bytes at exactly `addr`; false if anything is mapped there.
pub(super) unsafe fn reserve(addr: usize, len: usize) -> bool {
    unsafe { VirtualAlloc(addr as *mut c_void, len, MEM_RESERVE, PAGE_READWRITE) as usize == addr }
}

/// Try a memory request again for about a second before giving up: Windows refuses a commit
/// ("the paging file is too small", 1455) while it is still growing the paging file, and every
/// caller treats a refusal as fatal. Sleeping allocates nothing and keeps the last error.
pub(super) fn stall(mut attempt: impl FnMut() -> bool) -> bool {
    for _ in 0..20 {
        if attempt() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    attempt()
}

/// Back reserved pages with zeroed memory with protection `state`.
pub(super) unsafe fn commit(addr: usize, len: usize, state: u32) -> bool {
    stall(|| unsafe { !VirtualAlloc(addr as *mut c_void, len, MEM_COMMIT, state).is_null() })
}

/// Free a reservation made by `reserve` (Win32 frees the whole allocation; `len` is for POSIX).
pub(super) unsafe fn release(addr: usize, _len: usize) {
    unsafe { VirtualFree(addr as *mut c_void, 0, MEM_RELEASE) };
}

/// The end of each slot's highest snapshot view, 0 without one. A page call needs to ask the
/// system what it is about to change only below it: that question (`VirtualQuery`, one or two per
/// large block and JIT code write) was 3.4% of all script time in Speedometer.
static VIEW_END: [std::sync::atomic::AtomicUsize; MAX_SLOTS] = [const { std::sync::atomic::AtomicUsize::new(0) }; MAX_SLOTS];

/// Whether everything from `addr` to the end of its slot is private memory, no snapshot view.
/// A call over it can still fail: a revived slot has several reservations, and none spans two.
pub fn all_private(addr: usize) -> bool {
    slot_of(addr).is_some_and(|s| addr >= VIEW_END[s].load(std::sync::atomic::Ordering::Relaxed))
}

/// Give back the memory of pages whose contents no longer matter (free allocator blocks):
/// private pages are decommitted; pages of a revived copy-on-write view, which cannot be
/// decommitted in place, go no-access (a written copy stays until the view goes).
/// `recommit` makes them read-write again, contents unspecified.
pub(super) unsafe fn decommit(addr: usize, len: usize) {
    // Safety: as in the loop below.
    if all_private(addr) && len > 0 && unsafe { VirtualFree(addr as *mut c_void, len, MEM_DECOMMIT) } != 0 {
        return;
    }
    let mut at = addr;
    while let Some(mi) = (at < addr + len).then(|| query(at)).flatten() {
        let end = (mi.base + mi.region_size).min(addr + len);
        let mut old = 0;
        // Safety: the caller owns [addr, addr + len) and nothing reads it until `recommit`.
        unsafe {
            if mi.kind == MEM_MAPPED {
                VirtualProtect(at as *mut c_void, end - at, PAGE_NOACCESS, &mut old);
            } else if mi.state == MEM_COMMIT {
                VirtualFree(at as *mut c_void, end - at, MEM_DECOMMIT);
            }
        }
        at = end;
    }
}

/// Undo `decommit`: only pages that are not read-write cost a call. False when the system
/// cannot commit more memory.
pub(super) unsafe fn recommit(addr: usize, len: usize) -> bool {
    // Safety: as in `decommit`. Committed pages keep their contents and become read-write.
    if all_private(addr) && len > 0 && !unsafe { VirtualAlloc(addr as *mut c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        return true;
    }
    let mut at = addr;
    while let Some(mi) = (at < addr + len).then(|| query(at)).flatten() {
        let end = (mi.base + mi.region_size).min(addr + len);
        let mut old = 0;
        // Safety: as in `decommit`.
        let failed = unsafe {
            if mi.kind == MEM_MAPPED {
                mi.protect == PAGE_NOACCESS && VirtualProtect(at as *mut c_void, end - at, PAGE_WRITECOPY, &mut old) == 0
            } else if mi.state != MEM_COMMIT {
                !commit(at, end - at, PAGE_READWRITE)
            } else {
                // A revive can restore a decommitted page as committed no-access memory.
                mi.protect == PAGE_NOACCESS && VirtualProtect(at as *mut c_void, end - at, PAGE_READWRITE, &mut old) == 0
            }
        };
        if failed {
            return false;
        }
        at = end;
    }
    true
}

/// Change the protection of committed pages.
#[allow(dead_code)] // tests and engine backends
pub(super) unsafe fn protect(addr: usize, len: usize, state: u32) -> bool {
    let mut old = 0;
    unsafe { VirtualProtect(addr as *mut c_void, len, state, &mut old) != 0 }
}

/// Protection to use for a page of a copy-on-write file view.
fn cow_form(state: u32) -> u32 {
    let p = match state & 0xff {
        PAGE_READWRITE | PAGE_WRITECOPY => PAGE_WRITECOPY,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => PAGE_EXECUTE_WRITECOPY,
        p => p,
    };
    p | (state & PAGE_GUARD)
}

/// Protection to use for a page of private (VirtualAlloc) memory.
fn private_form(state: u32) -> u32 {
    let p = match state & 0xff {
        PAGE_WRITECOPY => PAGE_READWRITE,
        PAGE_EXECUTE_WRITECOPY => PAGE_EXECUTE_READWRITE,
        p => p,
    };
    p | (state & PAGE_GUARD)
}

/// Page runs of [0, len) from the OS: (offset, len, state with write-copy forms folded into
/// their private forms, clean), where `clean` marks view pages never written since the revive.
/// Windows marks a copy-on-write page PAGE_READWRITE (PAGE_EXECUTE_READWRITE) once it has been
/// written, so a view page still in a write-copy form holds exactly the bytes at its file offset.
pub(super) unsafe fn query_pages(base: usize, len: usize) -> Vec<(usize, usize, u32, bool)> {
    let mut pages: Vec<(usize, usize, u32, bool)> = Vec::new();
    let mut at = 0;
    while at < len {
        let mi = query(base + at);
        let end = mi.as_ref().map_or(len, |mi| (mi.base + mi.region_size - base).min(len));
        let committed = mi.as_ref().is_some_and(|mi| mi.state == MEM_COMMIT);
        let state = match &mi {
            Some(mi) if committed => private_form(mi.protect),
            _ => 0,
        };
        let clean = mi.is_some_and(|mi| committed && mi.kind == MEM_MAPPED && matches!(mi.protect & 0xff, PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY));
        match pages.last_mut() {
            Some(last) if last.2 == state && last.3 == clean && last.0 + last.1 == at => last.1 += end - at,
            _ => pages.push((at, end - at, state, clean)),
        }
        at = end;
    }
    pages
}

#[path = "windows_refs.rs"]
mod refs;
pub(super) use refs::data_refs;

/// [start, end) of our exe image as loaded (ASLR: the base can differ per boot).
pub(super) fn image() -> (usize, usize) {
    // Safety: reads the PE headers of our own mapped image.
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        let pe = std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
        let size = std::ptr::read_unaligned((base + pe + 24 + 56) as *const u32) as usize;
        (base, base + size)
    }
}

/// The functions of our exe image in address order: [start RVA, end RVA, unwind info] each (the
/// PE exception directory, which x64 Windows requires for every function that is not a leaf).
pub(super) fn functions() -> &'static [[u32; 3]] {
    let base = image().0;
    // Safety: reads the PE headers of our own mapped image; the directory they name is read-only
    // data of the image, u32-aligned, and stays mapped for the life of the process.
    unsafe {
        let pe = std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
        let dir = std::ptr::read_unaligned((base + pe + 24 + 112 + 3 * 8) as *const [u32; 2]);
        std::slice::from_raw_parts((base + dir[0] as usize) as *const [u32; 3], dir[1] as usize / 12)
    }
}

/// Our image's link identity: PE TimeDateStamp and SizeOfImage. The same after a copy or a
/// re-download (unlike the file's mtime), different for every link.
pub(super) fn image_stamp() -> Option<u64> {
    let base = image().0;
    // Safety: reads the PE headers of our own mapped image.
    unsafe {
        let pe = std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
        let stamp = std::ptr::read_unaligned((base + pe + 8) as *const u32) as u64;
        let size = std::ptr::read_unaligned((base + pe + 24 + 56) as *const u32) as u64;
        Some(stamp << 32 | size)
    }
}

/// `image_stamp` of the PE file at `path`, without loading it.
pub(super) fn file_stamp(path: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos).ok()?;
    let pe = u32::from_le_bytes(dos[0x3c..0x40].try_into().ok()?) as u64;
    let mut h = [0u8; 24 + 60];
    f.seek(SeekFrom::Start(pe)).ok()?;
    f.read_exact(&mut h).ok()?;
    if &h[0..4] != b"PE\0\0" {
        return None;
    }
    let stamp = u32::from_le_bytes(h[8..12].try_into().ok()?) as u64;
    let size = u32::from_le_bytes(h[24 + 56..24 + 60].try_into().ok()?) as u64;
    Some(stamp << 32 | size)
}

/// A reference on the module at `base`, so it cannot unload while its headers are read. GPU
/// drivers load and unload DLLs from their own threads: without this a revive could fault on a
/// module that was in the list a moment earlier.
struct Pinned(Handle);

impl Pinned {
    fn at(base: usize) -> Option<Pinned> {
        const FROM_ADDRESS: u32 = 4;
        let mut h: Handle = std::ptr::null_mut();
        // Safety: with FROM_ADDRESS the pointer is only looked up, never read.
        let ok = unsafe { GetModuleHandleExW(FROM_ADDRESS, base as *const u16, &mut h) } != 0;
        let pinned = ok.then(|| Pinned(h))?;
        (h as usize == base).then_some(pinned)
    }
}

impl Drop for Pinned {
    fn drop(&mut self) {
        // Safety: releases the reference `at` took.
        unsafe { FreeLibrary(self.0) };
    }
}

/// Loaded modules other than our exe: (lowercase file name, base, size, PE TimeDateStamp).
/// System DLLs load at a new base every boot; a snapshot records where they were so a revive
/// can move arena pointers into them (arena_rebase.rs). Allocates: call outside arenas.
/// Time since this boot.
pub(super) fn uptime() -> std::time::Duration {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount64() -> u64;
    }
    // Safety: no arguments.
    std::time::Duration::from_millis(unsafe { GetTickCount64() })
}

pub(super) fn modules() -> Vec<Module> {
    let mut hs: Vec<Handle> = vec![std::ptr::null_mut(); 1024];
    let mut needed = 0u32;
    // Safety: the buffer holds `hs.len()` handles; the call writes at most that many.
    if unsafe { K32EnumProcessModules(GetCurrentProcess(), hs.as_mut_ptr(), (hs.len() * 8) as u32, &mut needed) } == 0 {
        return Vec::new();
    }
    hs.truncate((needed as usize / 8).min(hs.len()));
    // Names and headers are read once per module and process (a revive or hibernate calls this;
    // ~100 modules x GetModuleFileNameW is a large share of a sub-ms revive).
    static SEEN: std::sync::Mutex<Vec<Module>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let exe = image().0;
    let mut out = Vec::new();
    for h in hs {
        let base = h as usize;
        if base == exe || base == 0 {
            continue;
        }
        if let Some(m) = seen.iter().find(|m| m.base == base) {
            out.push(m.clone());
            continue;
        }
        let Some(_pin) = Pinned::at(base) else { continue };
        let mut buf = [0u16; 520];
        // Safety: the buffer length is passed; a module handle from the enumeration.
        let n = unsafe { GetModuleFileNameW(h, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        let name = path.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
        // Safety: reads the PE headers of a pinned module.
        let (size, stamp) = unsafe {
            let pe = std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
            (std::ptr::read_unaligned((base + pe + 24 + 56) as *const u32) as usize, std::ptr::read_unaligned((base + pe + 8) as *const u32))
        };
        seen.push(Module { name: name.clone(), base, size, stamp });
        out.push(Module { name, base, size, stamp });
    }
    out
}

/// Named exports of the module loaded at `base`: (function RVA, name), forwarders skipped. A
/// DLL update moves its functions; names find them again (arena_rebase.rs).
pub(super) fn exports(base: usize) -> Vec<(u32, String)> {
    let Some(_pin) = Pinned::at(base) else { return Vec::new() };
    // Safety: reads the PE headers and export directory of a loaded module, bounds-checked
    // against SizeOfImage.
    unsafe {
        let rd32 = |off: usize| std::ptr::read_unaligned((base + off) as *const u32) as usize;
        let rd16 = |off: usize| std::ptr::read_unaligned((base + off) as *const u16) as usize;
        let pe = rd32(0x3c);
        let size = rd32(pe + 24 + 56);
        let (dir, dir_len) = (rd32(pe + 24 + 112), rd32(pe + 24 + 116));
        if dir == 0 || dir + 40 > size {
            return Vec::new();
        }
        let (n, funcs, names, ords) = (rd32(dir + 24), rd32(dir + 28), rd32(dir + 32), rd32(dir + 36));
        let mut out = Vec::with_capacity(n.min(1 << 16));
        for i in 0..n.min(1 << 16) {
            let name_rva = rd32(names + i * 4);
            let rva = rd32(funcs + rd16(ords + i * 2) * 4);
            if name_rva >= size || rva >= size || (dir..dir + dir_len).contains(&rva) {
                continue; // corrupt, or a forwarder string inside the export directory
            }
            let name = std::ffi::CStr::from_ptr((base + name_rva) as *const std::ffi::c_char);
            out.push((rva as u32, name.to_string_lossy().into_owned()));
        }
        // Writable sections, as "!rw:<len hex>": the only place an unresolved pointer into an
        // updated DLL fails a revive (arena_rebase.rs).
        let (nsec, opt) = (rd16(pe + 6), rd16(pe + 20));
        for s in 0..nsec.min(96) {
            let sh = pe + 24 + opt + s * 40;
            if rd32(sh + 36) & 0x8000_0000 != 0 {
                out.push((rd32(sh + 12) as u32, format!("!rw:{:x}", rd32(sh + 8))));
            }
        }
        // ucrtbase's stdin/stdout/stderr are not exported but C code keeps them (SpiderMonkey's
        // GC statistics hold stderr): name them by what `__acrt_iob_func` returns.
        if let Some(iob) = iob_func(base) {
            for i in 0..3 {
                out.push(((iob(i) as usize - base) as u32, format!("!iob{i}")));
            }
        }
        out
    }
}

fn iob_func(base: usize) -> Option<extern "C" fn(u32) -> *mut u8> {
    let a = export_addr(base, "__acrt_iob_func")?;
    // Safety: ucrtbase's `FILE* __acrt_iob_func(unsigned)`, a loaded module's export.
    Some(unsafe { std::mem::transmute::<usize, extern "C" fn(u32) -> *mut u8>(a) })
}

/// Address of export `name` in the module loaded at `base`, if any (or of a "!iob" name).
pub(super) fn export_addr(base: usize, name: &str) -> Option<usize> {
    if let Some(i) = name.strip_prefix("!iob").and_then(|i| i.parse().ok()) {
        return iob_func(base).map(|f| f(i) as usize);
    }
    let c = std::ffi::CString::new(name).ok()?;
    // Safety: a loaded module handle and a NUL-terminated name.
    let a = unsafe { GetProcAddress(base as Handle, c.as_ptr()) };
    (a != 0).then_some(a)
}

// ---------------------------------------------------------------------------------------
// Snapshot files

pub(super) fn pwrite(f: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    f.seek_write(buf, at)
}

pub(super) fn pread(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.seek_read(buf, at)
}

/// Open a snapshot with execute access (revived JIT code pages run from the copy-on-write
/// view) and write access (in-place hibernate), or with `create` create it empty.
pub(super) fn open_rwx(path: &Path, create: bool) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).access_mode(GENERIC_READ | GENERIC_WRITE | GENERIC_EXECUTE);
    if create {
        o.create(true).truncate(true);
    }
    o.open(path)
}

/// Open a snapshot read-only with the access a revive needs (read and execute).
pub(super) fn open_rx(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().read(true).access_mode(GENERIC_READ | GENERIC_EXECUTE).open(path)
}

/// Copy pages (source address, file offset) into the first `len` bytes of the file through a
/// writable view: a page fault and a 4 KiB copy each, where a positioned write call costs ~20 us.
pub(super) unsafe fn copy_pages(f: &File, len: usize, pages: impl Iterator<Item = (usize, usize)>, durable: bool) -> io::Result<()> {
    // Safety: the mapping and view are private to this call; callers keep every copy inside
    // the first `len` bytes and read readable arena pages.
    unsafe {
        let m = CreateFileMappingW(f.as_raw_handle() as Handle, std::ptr::null_mut(), PAGE_READWRITE, (len >> 32) as u32, len as u32, std::ptr::null());
        if m.is_null() {
            return Err(io::Error::last_os_error());
        }
        let v = MapViewOfFileEx(m, FILE_MAP_WRITE, 0, 0, len, std::ptr::null_mut()) as usize;
        if v == 0 {
            let e = io::Error::last_os_error();
            CloseHandle(m);
            return Err(e);
        }
        for (src, at) in pages {
            std::ptr::copy_nonoverlapping(src as *const u8, (v + at) as *mut u8, PAGE);
        }
        let flushed = !durable || FlushViewOfFile(v as *const c_void, 0) != 0;
        let e = io::Error::last_os_error();
        UnmapViewOfFile(v as *const c_void);
        CloseHandle(m);
        if !flushed {
            return Err(e);
        }
    }
    Ok(())
}

/// A revived arena's file views and the reservations between them.
pub(super) struct View {
    mapping: Handle,
    views: Vec<usize>,
    allocs: Vec<usize>,
}

/// The file mapping object of an unmapped view, closed on drop (slow on exFAT: done on the
/// release thread, arena_release.rs).
pub(super) struct Mapping(Handle);

impl Drop for Mapping {
    fn drop(&mut self) {
        // Safety: the mapping handle is owned by this value; its views are unmapped.
        unsafe { CloseHandle(self.0) };
    }
}

/// Unmap a revived arena's views and reservations.
pub(super) unsafe fn unmap(base: usize, v: View) -> Mapping {
    if let Some(s) = slot_of(base) {
        VIEW_END[s].store(0, std::sync::atomic::Ordering::Relaxed);
    }
    unsafe {
        for a in v.views {
            UnmapViewOfFile(a as *const c_void);
        }
        for a in v.allocs {
            VirtualFree(a as *mut c_void, 0, MEM_RELEASE);
        }
    }
    Mapping(v.mapping)
}

/// Read address ranges [start, len] (a WIN32_MEMORY_RANGE_ENTRY each) of mapped snapshot
/// views into the OS file cache in large I/Os. Measured to block until read: call it off the
/// revive path. Pages are not added to the working set. Failure only loses the hint.
pub(super) fn prefetch(ranges: &[[usize; 2]]) {
    // Safety: a hint about this process's address space; it neither reads nor writes memory on
    // our behalf.
    unsafe { PrefetchVirtualMemory(GetCurrentProcess(), ranges.len(), ranges.as_ptr(), 0) };
}

/// Map a snapshot's stored runs (first chunk, count, file chunk) copy-on-write at `base`,
/// reserve the rest of the slot and restore the page states (offset, len, state) of [0, len).
pub(super) unsafe fn map_snapshot(file: &File, base: usize, len: usize, runs: &[(usize, usize, usize)], pages: &[(usize, usize, u32)]) -> io::Result<View> {
    let mut views: Vec<usize> = Vec::new();
    let mut allocs: Vec<usize> = Vec::new();
    let fail = |views: &[usize], allocs: &[usize], mapping: Handle, e: io::Error| -> io::Error {
        unsafe {
            for &v in views {
                UnmapViewOfFile(v as *const c_void);
            }
            for &a in allocs {
                VirtualFree(a as *mut c_void, 0, MEM_RELEASE);
            }
            if !mapping.is_null() {
                CloseHandle(mapping);
            }
        }
        e
    };
    unsafe {
        let fh = file.as_raw_handle() as Handle;
        let mapping = CreateFileMappingW(fh, std::ptr::null_mut(), PAGE_EXECUTE_WRITECOPY, 0, 0, std::ptr::null());
        if mapping.is_null() {
            return Err(io::Error::last_os_error());
        }
        // Regions covering [0, len): (start, end, is_view).
        let mut regions: Vec<(usize, usize, bool)> = Vec::new();
        let mut at = 0usize;
        let reserve = |lo: usize, hi: usize, allocs: &mut Vec<usize>| -> io::Result<()> {
            if hi > lo {
                let p = VirtualAlloc((base + lo) as *mut c_void, hi - lo, MEM_RESERVE, PAGE_NOACCESS);
                if p as usize != base + lo {
                    return Err(io::Error::last_os_error());
                }
                allocs.push(base + lo);
            }
            Ok(())
        };
        for &(g0, n, fc) in runs {
            let (lo, hi) = (g0 * GRAN, (g0 + n) * GRAN);
            if let Err(e) = reserve(at, lo, &mut allocs) {
                return Err(fail(&views, &allocs, mapping, e));
            }
            if lo > at {
                regions.push((at, lo, false));
            }
            let file_off = fc * GRAN;
            // A copy-on-write view is charged in full against the commit limit.
            let mut v = std::ptr::null_mut();
            stall(|| {
                v = MapViewOfFileEx(
                    mapping,
                    FILE_MAP_COPY | FILE_MAP_EXECUTE,
                    (file_off >> 32) as u32,
                    file_off as u32,
                    hi - lo,
                    (base + lo) as *mut c_void,
                );
                !v.is_null()
            });
            if v as usize != base + lo {
                let e = io::Error::other(format!("cannot map snapshot chunk at {:#x}: {}", base + lo, io::Error::last_os_error()));
                if !v.is_null() {
                    UnmapViewOfFile(v);
                }
                return Err(fail(&views, &allocs, mapping, e));
            }
            views.push(base + lo);
            regions.push((lo, hi, true));
            at = hi;
        }
        if let Err(e) = reserve(at, len, &mut allocs) {
            return Err(fail(&views, &allocs, mapping, e));
        }
        if len > at {
            regions.push((at, len, false));
        }
        if let Err(e) = reserve(len, SLOT_SIZE, &mut allocs) {
            return Err(fail(&views, &allocs, mapping, e));
        }
        // Restore page states.
        for &(off, plen, state) in pages {
            let end = off + plen;
            let first = regions.partition_point(|r| r.1 <= off);
            for &(rlo, rhi, is_view) in &regions[first..] {
                if rlo >= end {
                    break;
                }
                let (lo, hi) = (off.max(rlo), end.min(rhi));
                let addr = (base + lo) as *mut c_void;
                let mut old = 0;
                let ok = if is_view {
                    // Views start as execute-write-copy; narrow to the saved protection.
                    let want = if state == 0 { PAGE_NOACCESS } else { cow_form(state) };
                    want == PAGE_EXECUTE_WRITECOPY || VirtualProtect(addr, hi - lo, want, &mut old) != 0
                } else if state != 0 {
                    commit(addr as usize, hi - lo, private_form(state))
                } else {
                    true
                };
                if !ok {
                    let e = io::Error::other(format!("cannot restore page state at {:#x}: {}", base + lo, io::Error::last_os_error()));
                    return Err(fail(&views, &allocs, mapping, e));
                }
            }
        }
        if let Some(s) = slot_of(base) {
            let end = runs.iter().map(|&(g0, n, _)| (g0 + n) * GRAN).max().map_or(0, |end| base + end);
            VIEW_END[s].store(end, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(View { mapping, views, allocs })
    }
}

// ---------------------------------------------------------------------------------------
// Audit

/// Start addresses of every allocated block in every process heap, sorted.
fn heap_block_starts() -> Vec<usize> {
    const BUSY: u16 = 0x0004;
    let mut heaps = vec![std::ptr::null_mut(); 256];
    let n = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) } as usize;
    let mut out = Vec::new();
    for &h in &heaps[..n.min(heaps.len())] {
        unsafe {
            HeapLock(h);
            let mut e: HeapEntry = std::mem::zeroed();
            while HeapWalk(h, &mut e) != 0 {
                if e.flags & BUSY != 0 {
                    out.push(e.data);
                }
            }
            HeapUnlock(h);
        }
    }
    out.sort_unstable();
    out
}

/// What an outside pointer found by the audit points at.
pub(super) enum Target {
    /// Not a violation: unmapped, uncommitted or our own exe image.
    Skip,
    /// Looks like an integer that happens to hit memory.
    Noise,
    /// (kind: "heap", "mapped", "dll" or "other"; label naming the target).
    Hit(&'static str, String),
}

/// Classifies audit targets; caches regions and the heap walk for one audit.
pub(super) struct Classifier {
    exe: usize,
    regions: Vec<(usize, usize, u32, usize)>, // start, end, kind, alloc_base
    heap_blocks: Option<Vec<usize>>,
}

impl Classifier {
    pub(super) fn new() -> Classifier {
        // Safety: a plain lookup of our own module.
        Classifier { exe: unsafe { GetModuleHandleW(std::ptr::null()) } as usize, regions: Vec::new(), heap_blocks: None }
    }

    pub(super) fn classify(&mut self, v: usize) -> Target {
        let region = match self.regions.iter().find(|r| v >= r.0 && v < r.1) {
            Some(r) => *r,
            None => {
                let Some(mi) = query(v).filter(|mi| mi.state == MEM_COMMIT) else { return Target::Skip };
                let r = (mi.base, mi.base + mi.region_size, mi.kind, mi.alloc_base);
                self.regions.push(r);
                r
            }
        };
        if region.2 == MEM_IMAGE && region.3 == self.exe {
            return Target::Skip;
        }
        let label = describe(region.2, region.3, v);
        let kind = match region.2 {
            MEM_IMAGE => "dll",
            // Anonymous sections and the system locale tables sit at low addresses
            // where small integers land; too ambiguous to call a violation.
            MEM_MAPPED if label.ends_with("(anonymous)") || label.to_ascii_lowercase().ends_with(".nls") => return Target::Noise,
            MEM_MAPPED => "mapped",
            MEM_PRIVATE => {
                let blocks = self.heap_blocks.get_or_insert_with(heap_block_starts);
                // A real pointer to a heap object is (near) the start of a live block.
                let i = blocks.partition_point(|&b| b <= v);
                if i == 0 || v - blocks[i - 1] > 64 {
                    return Target::Noise;
                }
                "heap"
            }
            _ => "other",
        };
        Target::Hit(kind, label)
    }
}

fn wide_to_string(buf: &[u16], n: u32) -> String {
    let s = String::from_utf16_lossy(&buf[..n as usize]);
    s.rsplit(['\\', '/']).next().unwrap_or(&s).to_string()
}

fn describe(kind: u32, alloc_base: usize, v: usize) -> String {
    let mut buf = [0u16; 512];
    match kind {
        MEM_IMAGE => {
            let n = unsafe { GetModuleFileNameW(alloc_base as Handle, buf.as_mut_ptr(), buf.len() as u32) };
            let sym = unsafe { nearest_export(alloc_base, v) }.map_or(String::new(), |(name, off)| format!("!{name}+{off:#x}"));
            format!("dll {}{sym}", wide_to_string(&buf, n))
        }
        MEM_MAPPED => {
            let n = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), v as *const c_void, buf.as_mut_ptr(), buf.len() as u32) };
            format!("mapped {}", if n > 0 { wide_to_string(&buf, n) } else { "(anonymous)".into() })
        }
        _ => format!("heap region {alloc_base:#x}"),
    }
}

/// Nearest exported symbol at or below `v` in the PE image loaded at `base`.
unsafe fn nearest_export(base: usize, v: usize) -> Option<(String, usize)> {
    unsafe {
        let rd32 = |off: usize| std::ptr::read_unaligned((base + off) as *const u32) as usize;
        let rd16 = |off: usize| std::ptr::read_unaligned((base + off) as *const u16) as usize;
        if rd16(0) != 0x5a4d {
            return None; // "MZ"
        }
        let pe = rd32(0x3c);
        let export_rva = rd32(pe + 0x88); // optional header (PE32+) data directory 0
        if export_rva == 0 {
            return None;
        }
        let n_names = rd32(export_rva + 0x18);
        let funcs = rd32(export_rva + 0x1c);
        let names = rd32(export_rva + 0x20);
        let ords = rd32(export_rva + 0x24);
        let mut best: Option<(usize, usize)> = None; // (address, name index)
        for i in 0..n_names {
            let ord = rd16(ords + i * 2);
            let addr = base + rd32(funcs + ord * 4);
            if addr <= v && best.is_none_or(|(b, _)| addr > b) {
                best = Some((addr, i));
            }
        }
        let (addr, i) = best?;
        let name_ptr = (base + rd32(names + i * 4)) as *const std::ffi::c_char;
        let name = std::ffi::CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
        Some((name, v - addr))
    }
}

#[cfg(test)]
mod module_tests {
    #[test]
    fn a_refused_request_is_retried_then_given_up() {
        let mut left = 3;
        assert!(super::stall(|| {
            left -= 1;
            left == 0
        }));
        let mut asked = 0;
        assert!(!super::stall(|| {
            asked += 1;
            false
        }));
        assert_eq!(asked, 21);
    }

    #[test]
    fn a_module_that_is_gone_is_not_read() {
        // Committed or not, this address starts no module: reading headers there would fault.
        assert!(super::exports(0x1000).is_empty());
        let loaded = super::modules();
        assert!(loaded.iter().any(|m| m.name == "kernel32.dll"));
        assert!(!super::exports(loaded.iter().find(|m| m.name == "kernel32.dll").unwrap().base).is_empty());
    }
}
