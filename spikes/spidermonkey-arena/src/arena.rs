//! Spike copy of ../../src/arena.rs with: a lock for cross-thread C frees, audit of exe
//! writable sections ("exe-data"), and snapshots that keep page protections + exec views.
//!
//! Fixed-address arenas: every tab's state lives in one slot of virtual memory so the
//! whole tab can be written to disk and later mapped back at the same address.
//!
//! Layout: slot `i` spans `BASE + i * SLOT_SIZE .. + SLOT_SIZE`. The `Header` sits at the
//! slot base and holds all allocator state plus the root object pointer, so a raw copy of
//! the used prefix of the slot is a complete snapshot.
//!
//! Rules that make this sound (see tasks/todo.md):
//! - objects inside an arena point only into the same arena or into the exe image
//!   (exe is linked without ASLR, so code/rodata addresses are stable across runs);
//! - snapshots are taken between event-loop tasks, never with page code on the stack;
//! - OS resources live outside arenas.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub const BASE: usize = 0x1000_0000_0000;
pub const SLOT_SIZE: usize = 4 << 30; // spike: V8 reserves ~1 GiB of address space per isolate (JIT)
pub const MAX_SLOTS: usize = 64;
const GRAN: usize = 64 * 1024; // Windows allocation granularity
const COMMIT_CHUNK: usize = 1 << 20;
const MAGIC: u64 = u64::from_le_bytes(*b"SARKOTAB");
const VERSION: u32 = 2;
const HDR: usize = 16; // per-allocation header: [block_size, offset_from_block_start]
const NONE: usize = usize::MAX;

const CLASSES: [usize; 40] = [
    16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896,
    1024, 1280, 1536, 1792, 2048, 2560, 3072, 3584, 4096, 5120, 6144, 7168, 8192, 10240, 12288,
    14336, 16384, 20480, 24576, 28672, 32768,
];
const MAX_SMALL: usize = 32768;
const PAGE: usize = 4096;

#[repr(C)]
struct Header {
    magic: u64,
    version: u32,
    slot: u32,
    build_id: u64,
    code_addr: u64,
    top: usize,       // bump offset from slot base
    committed: usize, // bytes of the slot currently backed by memory (process-local)
    root: usize,      // root object pointer, owned by the embedder
    live: usize,      // bytes currently allocated (stats)
    free: [usize; CLASSES.len()],
    large: usize, // singly linked free list of large blocks: [next, size] at block start
    user: [usize; 4], // embedder-owned words (e.g. the arena's atom table), saved with it
}

const HEADER_SIZE: usize = (std::mem::size_of::<Header>() + 15) & !15;

// ---------------------------------------------------------------------------------------
// Win32

type Handle = *mut c_void;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_WRITECOPY: u32 = 0x08;
const FILE_MAP_COPY: u32 = 0x0001;
const FILE_MAP_EXECUTE: u32 = 0x0020;
const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(addr: *mut c_void, size: usize, kind: u32) -> i32;
    fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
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
    fn CloseHandle(h: Handle) -> i32;
    fn VirtualQuery(addr: *const c_void, info: *mut MemInfo, len: usize) -> usize;
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn GetModuleFileNameW(module: Handle, buf: *mut u16, len: u32) -> u32;
    fn K32GetMappedFileNameW(process: Handle, addr: *const c_void, buf: *mut u16, len: u32) -> u32;
    fn GetCurrentProcess() -> Handle;
    fn GetProcessHeaps(n: u32, heaps: *mut Handle) -> u32;
    fn HeapLock(heap: Handle) -> i32;
    fn HeapUnlock(heap: Handle) -> i32;
    fn HeapWalk(heap: Handle, entry: *mut HeapEntry) -> i32;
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

const MEM_PRIVATE: u32 = 0x20000;
const MEM_MAPPED: u32 = 0x40000;
const MEM_IMAGE: u32 = 0x100_0000;

fn slot_base(slot: usize) -> usize {
    BASE + slot * SLOT_SIZE
}

fn round_up(n: usize, to: usize) -> usize {
    (n + to - 1) & !(to - 1)
}

unsafe fn header(slot: usize) -> &'static mut Header {
    unsafe { &mut *(slot_base(slot) as *mut Header) }
}

/// Which slot an address belongs to, if any.
pub fn slot_of(addr: usize) -> Option<usize> {
    if (BASE..BASE + MAX_SLOTS * SLOT_SIZE).contains(&addr) {
        Some((addr - BASE) / SLOT_SIZE)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------------------
// Allocator inside a slot. Not thread safe: arenas are only touched from the page thread.

unsafe fn commit_to(h: &mut Header, slot: usize, end: usize) -> bool {
    if end <= h.committed {
        return true;
    }
    if end > SLOT_SIZE {
        return false;
    }
    let new = round_up(end, COMMIT_CHUNK).min(SLOT_SIZE);
    let at = (slot_base(slot) + h.committed) as *mut c_void;
    let p = unsafe { VirtualAlloc(at, new - h.committed, MEM_COMMIT, PAGE_READWRITE) };
    if p.is_null() {
        return false;
    }
    h.committed = new;
    true
}

unsafe fn bump(h: &mut Header, slot: usize, size: usize, align: usize) -> usize {
    let start = round_up(h.top, align);
    if !unsafe { commit_to(h, slot, start + size) } {
        return 0;
    }
    h.top = start + size;
    slot_base(slot) + start
}

/// Returns a block address and its real size.
unsafe fn alloc_block(h: &mut Header, slot: usize, need: usize) -> (usize, usize) {
    if need <= MAX_SMALL {
        let c = CLASSES.partition_point(|&s| s < need);
        let size = CLASSES[c];
        let head = h.free[c];
        if head != 0 {
            h.free[c] = unsafe { *(head as *const usize) };
            return (head, size);
        }
        return (unsafe { bump(h, slot, size, 16) }, size);
    }
    let need = round_up(need, PAGE);
    // ponytail: first-fit list without coalescing; fragments under heavy large churn,
    // switch to a size-ordered tree with coalescing if arenas bloat.
    let mut prev: *mut usize = &mut h.large;
    let mut cur = h.large;
    while cur != 0 {
        let (next, size) = unsafe { (*(cur as *const usize), *((cur + 8) as *const usize)) };
        if size >= need {
            if size - need >= PAGE {
                let rest = cur + need;
                unsafe {
                    *(rest as *mut usize) = next;
                    *((rest + 8) as *mut usize) = size - need;
                    *prev = rest;
                }
                return (cur, need);
            }
            unsafe { *prev = next };
            return (cur, size);
        }
        prev = cur as *mut usize;
        cur = next;
    }
    (unsafe { bump(h, slot, need, PAGE) }, need)
}

unsafe fn arena_alloc(slot: usize, layout: Layout) -> *mut u8 {
    let h = unsafe { header(slot) };
    let align = layout.align().max(16);
    let need = layout.size().max(1) + HDR + (align - 16);
    let (block, size) = unsafe { alloc_block(h, slot, need) };
    if block == 0 {
        return std::ptr::null_mut();
    }
    let user = round_up(block + HDR, align);
    unsafe {
        *((user - 16) as *mut usize) = size;
        *((user - 8) as *mut usize) = user - block;
    }
    h.live += size;
    user as *mut u8
}

unsafe fn block_of(ptr: usize) -> (usize, usize) {
    unsafe {
        let size = *((ptr - 16) as *const usize);
        let off = *((ptr - 8) as *const usize);
        (ptr - off, size)
    }
}

unsafe fn arena_free(ptr: *mut u8) {
    let p = ptr as usize;
    let Some(slot) = slot_of(p) else { return };
    let h = unsafe { header(slot) };
    let (block, size) = unsafe { block_of(p) };
    h.live -= size;
    if size <= MAX_SMALL {
        let c = CLASSES.partition_point(|&s| s < size);
        unsafe { *(block as *mut usize) = h.free[c] };
        h.free[c] = block;
    } else {
        unsafe {
            *(block as *mut usize) = h.large;
            *((block + 8) as *mut usize) = size;
        }
        h.large = block;
    }
}

unsafe fn usable(ptr: *const u8) -> usize {
    let (block, size) = unsafe { block_of(ptr as usize) };
    size - (ptr as usize - block)
}

unsafe fn arena_realloc(ptr: *mut u8, align: usize, new_size: usize) -> *mut u8 {
    let have = unsafe { usable(ptr) };
    if new_size <= have && new_size >= have / 4 {
        return ptr;
    }
    let slot = slot_of(ptr as usize).unwrap();
    let Ok(layout) = Layout::from_size_align(new_size, align) else {
        return std::ptr::null_mut();
    };
    let new = unsafe { arena_alloc(slot, layout) };
    if !new.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(ptr, new, have.min(new_size));
            arena_free(ptr);
        }
    }
    new
}

// ---------------------------------------------------------------------------------------
// Global allocator routing

thread_local! {
    static CURRENT: Cell<usize> = const { Cell::new(NONE) };
}

fn current() -> usize {
    CURRENT.try_with(|c| c.get()).unwrap_or(NONE)
}

/// The arena slot this thread is allocating in, if any.
pub fn current_slot() -> Option<usize> {
    match current() {
        NONE => None,
        s => Some(s),
    }
}

/// Run `f` allocating in `slot` (which must be mapped).
pub fn with_slot<R>(slot: usize, f: impl FnOnce() -> R) -> R {
    with_current(slot, f)
}

/// Embedder-owned word `i` (0..4) of a mapped arena's header. Saved and revived with it.
pub fn user_word(slot: usize, i: usize) -> &'static mut usize {
    unsafe { &mut header(slot).user[i] }
}

/// Global allocator: allocations go to the active arena of this thread (see
/// `Arena::enter`), otherwise to the system heap. Frees and reallocs are routed by
/// address, so memory always returns to whoever owns it.
pub struct Router;

unsafe impl GlobalAlloc for Router {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match current() {
            NONE => unsafe { System.alloc(layout) },
            slot => locked(|| unsafe { arena_alloc(slot, layout) }),
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if slot_of(ptr as usize).is_some() {
            locked(|| unsafe { arena_free(ptr) })
        } else {
            unsafe { System.dealloc(ptr, layout) }
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Memory stays where it was born: a system Vec grown inside an arena scope stays
        // on the system heap. Page code must build its data inside the scope.
        if slot_of(ptr as usize).is_some() {
            locked(|| unsafe { arena_realloc(ptr, layout.align(), new_size) })
        } else {
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }
}

/// Run `f` with allocations going to the system heap, e.g. to push into a structure that
/// lives outside the arena while page code is running.
pub fn outside<R>(f: impl FnOnce() -> R) -> R {
    with_current(NONE, f)
}

fn with_current<R>(slot: usize, f: impl FnOnce() -> R) -> R {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = CURRENT.try_with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(CURRENT.with(|c| c.replace(slot)));
    f()
}

// ---------------------------------------------------------------------------------------
// C heap entry points for the malloc/VirtualAlloc hooks (src/hooks.rs). V8 worker threads
// may free arena blocks while the page thread allocates, so these and the Router take LOCK.

/// Readable (committed) bytes written by the last hibernate, excluding reservation holes.
pub static DATA_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

static LOCK: AtomicBool = AtomicBool::new(false);

pub fn locked<R>(f: impl FnOnce() -> R) -> R {
    // ponytail: global spin lock; contention is only V8 helper threads freeing arena blocks.
    while LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        std::hint::spin_loop();
    }
    struct Unlock;
    impl Drop for Unlock {
        fn drop(&mut self) {
            LOCK.store(false, Ordering::Release);
        }
    }
    let _u = Unlock;
    f()
}

pub unsafe fn alloc_in(slot: usize, size: usize, align: usize) -> *mut u8 {
    locked(|| unsafe { arena_alloc(slot, Layout::from_size_align_unchecked(size.max(1), align.max(16))) })
}
pub unsafe fn free_in(ptr: *mut u8) {
    locked(|| unsafe { arena_free(ptr) })
}
pub unsafe fn realloc_in(ptr: *mut u8, align: usize, size: usize) -> *mut u8 {
    locked(|| unsafe { arena_realloc(ptr, align.max(16), size.max(1)) })
}
pub unsafe fn usable_size(ptr: *const u8) -> usize {
    unsafe { usable(ptr) }
}

// ---------------------------------------------------------------------------------------
// Slots and snapshots

static CLAIMED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];

/// Exclusive ownership of a slot number, held by live and hibernated tabs alike so a
/// hibernated tab can always come back to its address.
struct Claim(usize);

impl Claim {
    fn any() -> io::Result<Claim> {
        (0..MAX_SLOTS)
            .find_map(|s| Claim::exact(s).ok())
            .ok_or_else(|| io::Error::other("all arena slots in use"))
    }
    fn exact(slot: usize) -> io::Result<Claim> {
        match CLAIMED[slot].compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Ok(Claim(slot)),
            Err(_) => Err(io::Error::other(format!("arena slot {slot} is busy"))),
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        CLAIMED[self.0].store(false, Ordering::Release);
    }
}

enum Backing {
    Gone,
    Fresh,
    View { _file: File, mapping: Handle, view_len: usize },
}

/// A mapped, live arena. Dropping it discards the contents and frees the slot.
pub struct Arena {
    claim: Option<Claim>,
    backing: Backing,
}

/// A slot whose contents are on disk.
pub struct Hibernated {
    claim: Claim,
}

/// Identifies the exact binary: snapshots contain raw code pointers, so they only make
/// sense for the build that wrote them.
fn build_id() -> u64 {
    use std::hash::{Hash, Hasher};
    static ID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        outside(|| {
            let exe = std::env::current_exe().ok();
            let meta = exe.as_ref().and_then(|p| std::fs::metadata(p).ok());
            let mut s = std::collections::hash_map::DefaultHasher::new();
            if let Some(m) = meta {
                m.len().hash(&mut s);
                m.modified().ok().hash(&mut s);
            }
            s.finish()
        })
    })
}

fn code_addr() -> u64 {
    code_anchor as *const () as usize as u64
}

#[inline(never)]
fn code_anchor() {}

impl Arena {
    pub fn create() -> io::Result<Arena> {
        Arena::fresh(Claim::any()?)
    }

    fn fresh(claim: Claim) -> io::Result<Arena> {
        let base = slot_base(claim.0) as *mut c_void;
        let p = unsafe { VirtualAlloc(base, SLOT_SIZE, MEM_RESERVE, PAGE_READWRITE) };
        if p != base {
            return Err(io::Error::other(format!(
                "cannot reserve arena slot {} at {:#x}: {}",
                claim.0,
                base as usize,
                io::Error::last_os_error()
            )));
        }
        let ok = unsafe { VirtualAlloc(base, COMMIT_CHUNK, MEM_COMMIT, PAGE_READWRITE) };
        if ok.is_null() {
            unsafe { VirtualFree(base, 0, MEM_RELEASE) };
            return Err(io::Error::last_os_error());
        }
        let h = unsafe { header(claim.0) };
        // Committed memory is zeroed, so only non-zero fields need setting.
        h.magic = MAGIC;
        h.version = VERSION;
        h.slot = claim.0 as u32;
        h.top = HEADER_SIZE;
        h.committed = COMMIT_CHUNK;
        Ok(Arena { claim: Some(claim), backing: Backing::Fresh })
    }

    pub fn slot(&self) -> usize {
        self.claim.as_ref().unwrap().0
    }

    /// Run `f` with all allocations of this thread going into the arena.
    pub fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
        with_current(self.slot(), f)
    }

    pub fn root(&self) -> usize {
        unsafe { header(self.slot()).root }
    }

    pub fn set_root(&self, root: usize) {
        unsafe { header(self.slot()).root = root }
    }

    /// Bytes in use by the bump region (approximate snapshot size).
    pub fn used(&self) -> usize {
        unsafe { header(self.slot()).top }
    }

    /// Conservatively scan the live allocations of this arena for words that point outside
    /// it, other than into our own executable image. Those are invariant violations: they
    /// dangle after a revive in another process (heap, mapped files) or after a reboot
    /// (system DLL images, whose base is randomised per boot).
    pub fn audit(&self) -> Audit {
        let slot = self.slot();
        let base = slot_base(slot);
        let h = unsafe { header(slot) };
        // Free blocks hold stale data; skip them.
        let mut free: Vec<(usize, usize)> = Vec::new();
        for (c, &head) in h.free.iter().enumerate() {
            let mut b = head;
            while b != 0 {
                free.push((b, b + CLASSES[c]));
                b = unsafe { *(b as *const usize) };
            }
        }
        let mut b = h.large;
        while b != 0 {
            let size = unsafe { *((b + 8) as *const usize) };
            free.push((b, b + size));
            b = unsafe { *(b as *const usize) };
        }
        free.sort_unstable();
        let exe = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let mut regions: Vec<(usize, usize, u32, usize, u32)> = Vec::new(); // start, end, kind, alloc_base, protect
        let mut report = Audit::default();
        let mut heap_blocks: Option<Vec<usize>> = None;
        let mut fi = 0;
        let mut addr = base + HEADER_SIZE;
        let mut readable_end = 0usize;
        let end = base + h.top;
        while addr + 8 <= end {
            while fi < free.len() && free[fi].1 <= addr {
                fi += 1;
            }
            if fi < free.len() && free[fi].0 <= addr {
                addr = free[fi].1;
                continue;
            }
            // V8 decommits / protects parts of its pages: skip unreadable regions.
            if addr >= readable_end {
                let mut mi = MemInfo::default();
                unsafe { VirtualQuery(addr as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
                let end_r = mi.base + mi.region_size;
                if mi.state != MEM_COMMIT || mi.protect & 0x101 != 0 {
                    addr = end_r;
                    continue;
                }
                readable_end = end_r;
            }
            let v = unsafe { *(addr as *const usize) };
            addr += 8;
            // Real object pointers are 8-aligned; this filters most small integers that
            // happen to fall in low mapped regions.
            if v % 8 != 0 || !(0x10000..0x8000_0000_0000).contains(&v) || slot_of(v).is_some() {
                continue;
            }
            let region = match regions.iter().find(|r| v >= r.0 && v < r.1) {
                Some(r) => *r,
                None => {
                    let mut mi = MemInfo::default();
                    let ok = unsafe { VirtualQuery(v as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
                    if ok == 0 || mi.state != MEM_COMMIT {
                        continue;
                    }
                    let r = (mi.base, mi.base + mi.region_size, mi.kind, mi.alloc_base, mi.protect);
                    regions.push(r);
                    r
                }
            };
            let label = describe(region.2, region.3, v);
            let kind = match region.2 {
                // Code and rodata are stable; writable exe sections are process-global
                // mutable state (C++ statics) that a new process re-initialises.
                MEM_IMAGE if region.3 == exe && region.4 & 0xCC != 0 => "exe-data",
                MEM_IMAGE if region.3 == exe => continue,
                MEM_IMAGE => "dll",
                // Anonymous sections and the system locale tables sit at low addresses
                // where small integers land; too ambiguous to call a violation.
                MEM_MAPPED if label.ends_with("(anonymous)") || label.to_ascii_lowercase().ends_with(".nls") => {
                    report.noise += 1;
                    continue;
                }
                MEM_MAPPED => "mapped",
                MEM_PRIVATE => {
                    let blocks = heap_blocks.get_or_insert_with(heap_block_starts);
                    // A real pointer to a heap object is (near) the start of a live block.
                    let i = blocks.partition_point(|&b| b <= v);
                    if i == 0 || v - blocks[i - 1] > 64 {
                        report.noise += 1;
                        continue;
                    }
                    "heap"
                }
                _ => "other",
            };
            *report.counts.entry(kind).or_default() += 1;
            *report.targets.entry(label).or_default() += 1;
            if report.samples.len() < 40 {
                report.samples.push((addr - 8 - base, v, kind));
            }
        }
        report
    }

    /// Drop all contents, keep the slot (used on navigation).
    pub fn reset(self) -> io::Result<Arena> {
        let claim = self.release();
        Arena::fresh(claim)
    }

    /// Write the arena to `path` and unmap it. Must be called between tasks. The file is
    /// in the OS cache but not flushed: fine for reviving within this boot.
    pub fn hibernate(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, false)
    }

    /// Like `hibernate`, but flushed to disk (for snapshots that must survive a power cut,
    /// e.g. on exit).
    pub fn hibernate_durable(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, true)
    }

    fn hibernate_inner(self, path: &Path, durable: bool) -> io::Result<Hibernated> {
        let slot = self.slot();
        let h = unsafe { header(slot) };
        h.build_id = build_id();
        h.code_addr = code_addr();
        let len = round_up(h.top, GRAN);
        // Bytes between top and the rounded length are committed (zero) for fresh arenas
        // and file-backed (zero) for revived ones, so the whole range is readable.
        let ok = unsafe { commit_to(h, slot, len) };
        if !ok {
            return Err(io::Error::other("cannot commit arena tail"));
        }
        // V8 decommits and re-protects pages inside the slot, so walk the regions: write
        // readable ones, leave holes for the rest, and record non-RW protections.
        let tmp = path.with_extension("tmp");
        let mut f = File::create(&tmp)?;
        let mut prot: Vec<u64> = Vec::new(); // (offset, len, protect) triples
        let base = slot_base(slot);
        let mut at = base;
        while at < base + len {
            let mut mi = MemInfo::default();
            unsafe { VirtualQuery(at as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
            let end = (mi.base + mi.region_size).min(base + len);
            let readable = mi.state == MEM_COMMIT && mi.protect & 0x101 == 0;
            if readable {
                DATA_BYTES.fetch_add(end - at, Ordering::Relaxed);
                f.write_all(unsafe { std::slice::from_raw_parts(at as *const u8, end - at) })?;
            } else {
                use std::io::Seek;
                f.seek(io::SeekFrom::Current((end - at) as i64))?;
            }
            let p = if readable { mi.protect } else { 0x01 };
            if p != PAGE_READWRITE {
                prot.extend([(at - base) as u64, (end - at) as u64, p as u64]);
            }
            at = end;
        }
        f.set_len(len as u64)?;
        let bytes: Vec<u8> = prot.iter().flat_map(|w| w.to_le_bytes()).collect();
        std::fs::write(path.with_extension("prot"), bytes)?;
        if durable {
            f.sync_all()?;
        }
        drop(f);
        let claim = self.release();
        std::fs::rename(&tmp, path)?;
        Ok(Hibernated { claim })
    }

    fn release(mut self) -> Claim {
        self.unmap();
        self.claim.take().unwrap()
    }

    fn unmap(&mut self) {
        let base = slot_base(self.slot()) as *mut c_void;
        // Safety: nothing outside the arena may point into it (module rules).
        unsafe {
            match std::mem::replace(&mut self.backing, Backing::Gone) {
                Backing::Gone => {}
                Backing::Fresh => {
                    VirtualFree(base, 0, MEM_RELEASE);
                }
                Backing::View { mapping, view_len, .. } => {
                    UnmapViewOfFile(base);
                    if view_len < SLOT_SIZE {
                        VirtualFree((base as usize + view_len) as *mut c_void, 0, MEM_RELEASE);
                    }
                    CloseHandle(mapping);
                } // the file closes here
            }
        }
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        if self.claim.is_some() {
            self.unmap();
        }
    }
}

/// Result of `Arena::audit`.
#[derive(Default, Debug)]
pub struct Audit {
    /// Outside pointers by region kind: "heap", "mapped", "dll", "other".
    pub counts: std::collections::BTreeMap<&'static str, usize>,
    /// Outside pointers by target (module or mapped file name, or heap region).
    pub targets: std::collections::BTreeMap<String, usize>,
    /// (arena offset, value, kind) of the first few hits.
    pub samples: Vec<(usize, usize, &'static str)>,
    /// Words that looked like outside pointers but were judged to be integers.
    pub noise: usize,
}

impl Audit {
    pub fn clean(&self) -> bool {
        self.counts.is_empty()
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

/// Header fields needed to validate a snapshot before mapping it.
struct SnapInfo {
    slot: usize,
    len: usize,
}

fn read_info(path: &Path) -> io::Result<(File, SnapInfo)> {
    use std::os::windows::fs::OpenOptionsExt;
    // GENERIC_READ | GENERIC_EXECUTE: needed for an executable copy-on-write view (JIT code).
    let mut f = std::fs::OpenOptions::new().read(true).access_mode(0x8000_0000 | 0x2000_0000).open(path)?;
    let len = f.metadata()?.len() as usize;
    let mut buf = [0u8; HEADER_SIZE];
    f.read_exact(&mut buf)?;
    let h = unsafe { &*(buf.as_ptr() as *const Header) };
    let bad = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidData, format!("{}: {why}", path.display())));
    if h.magic != MAGIC || h.version != VERSION {
        return bad("not a sarko snapshot");
    }
    if h.build_id != build_id() || h.code_addr != code_addr() {
        return bad("snapshot was written by a different build");
    }
    let slot = h.slot as usize;
    if slot >= MAX_SLOTS || len % GRAN != 0 || len < round_up(h.top, GRAN) || len > SLOT_SIZE {
        return bad("corrupt header");
    }
    Ok((f, SnapInfo { slot, len }))
}

impl Hibernated {
    /// Claim the slot recorded in a snapshot file (e.g. at session restore).
    pub fn open(path: &Path) -> io::Result<Hibernated> {
        let (_, info) = read_info(path)?;
        Ok(Hibernated { claim: Claim::exact(info.slot)? })
    }

    pub fn slot(&self) -> usize {
        self.claim.0
    }

    /// Map the snapshot copy-on-write at its original address. O(1): pages load lazily.
    pub fn revive(self, path: &Path) -> io::Result<Arena> {
        let (file, info) = read_info(path)?;
        if info.slot != self.claim.0 {
            return Err(io::Error::other("snapshot belongs to another slot"));
        }
        let base = slot_base(info.slot) as *mut c_void;
        unsafe {
            let fh = file.as_raw_handle() as Handle;
            let mapping = CreateFileMappingW(fh, std::ptr::null_mut(), PAGE_EXECUTE_WRITECOPY, 0, 0, std::ptr::null());
            if mapping.is_null() {
                return Err(io::Error::last_os_error());
            }
            let view = MapViewOfFileEx(mapping, FILE_MAP_COPY | FILE_MAP_EXECUTE, 0, 0, info.len, base);
            if view != base {
                let e = io::Error::last_os_error();
                if !view.is_null() {
                    UnmapViewOfFile(view);
                }
                CloseHandle(mapping);
                return Err(io::Error::other(format!("cannot map snapshot at {:#x}: {e}", base as usize)));
            }
            if info.len < SLOT_SIZE {
                let rest = (base as usize + info.len) as *mut c_void;
                if VirtualAlloc(rest, SLOT_SIZE - info.len, MEM_RESERVE, PAGE_READWRITE) != rest {
                    let e = io::Error::last_os_error();
                    UnmapViewOfFile(base);
                    CloseHandle(mapping);
                    return Err(e);
                }
            }
            header(info.slot).committed = info.len;
            // Restore V8's page protections. A copy-on-write view uses the WRITECOPY forms.
            let prot = std::fs::read(path.with_extension("prot")).unwrap_or_default();
            for t in prot.chunks_exact(24) {
                let w = |i: usize| u64::from_le_bytes(t[i * 8..i * 8 + 8].try_into().unwrap()) as usize;
                let p = match w(2) as u32 { 0x04 => 0x08, 0x40 => 0x80, p => p };
                let mut old = 0u32;
                VirtualProtect((base as usize + w(0)) as *mut c_void, w(1), p, &mut old);
            }
            Ok(Arena {
                claim: Some(self.claim),
                backing: Backing::View { _file: file, mapping, view_len: info.len },
            })
        }
    }
}

