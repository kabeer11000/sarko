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
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub const BASE: usize = 0x1000_0000_0000;
// ponytail: decoded images live in the arena for now; 4 GiB slots until they move out.
pub const SLOT_SIZE: usize = 1 << 32;
pub const MAX_SLOTS: usize = 64;
const GRAN: usize = 64 * 1024; // Windows allocation granularity
const COMMIT_CHUNK: usize = 1 << 20;
const MAGIC: u64 = u64::from_le_bytes(*b"SARKOTAB");
const VERSION: u32 = 4;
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
    platform: u32,  // snapshot::PLATFORM
    page_size: u32, // bytes per page of the page-state table
    build_id: u64,
    code_addr: u64,
    top: usize,       // bump offset from slot base
    committed: usize, // bytes of the slot currently backed by memory (process-local)
    root: usize,      // root object pointer, owned by the embedder
    live: usize,      // bytes currently allocated (stats)
    free: [usize; CLASSES.len()],
    large: usize, // singly linked free list of large blocks: [next, size] at block start
    // Embedder-owned words, saved with the arena: 0 atom table, 1 counters, 2 forms, 3 web,
    // 4 SpiderMonkey world (js_sm/world.rs).
    user: [usize; 8],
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
const FILE_MAP_WRITE: u32 = 0x0002;
const FILE_MAP_EXECUTE: u32 = 0x0020;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READONLY: u32 = 0x02;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
const PAGE_GUARD: u32 = 0x100;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_EXECUTE: u32 = 0x2000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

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
    fn VirtualProtect(addr: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32;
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

/// Whether a committed page with this protection can be read.
fn readable(state: u32) -> bool {
    state != 0
        && state & PAGE_GUARD == 0
        && state & (PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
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

// Cross-thread allocation (per-slot lock) and reserve-only carving: arena_shared.rs.
#[path = "arena_shared.rs"]
mod shared;
#[allow(unused_imports)] // used by engine backends, not by every crate including this file
pub use shared::{alloc_in, free_in, realloc_in, reserve_in};

// ---------------------------------------------------------------------------------------
// Allocator inside a slot. Callers hold the slot's lock (`shared::locked`): the page thread
// and an engine's helper threads may allocate in the same slot.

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

/// Returns a block address and its real size (0 when the slot is full).
unsafe fn alloc_block(h: &mut Header, slot: usize, need: usize) -> (usize, usize) {
    if need <= MAX_SMALL {
        let c = CLASSES.partition_point(|&s| s < need);
        let size = CLASSES[c];
        let head = h.free[c];
        if head != 0 {
            h.free[c] = unsafe { *(head as *const usize) };
            return (head, size);
        }
        let b = unsafe { bump(h, slot, size, 16) };
        if b != 0 {
            return (b, size);
        }
        // Slot full: refill this class from a free large block instead of failing (the
        // carved run stays small-class memory for good).
        let (run, len) = unsafe { take_large(h, SMALL_REFILL.max(size)) };
        if run == 0 {
            return (0, 0);
        }
        let n = len / size;
        for k in (1..n).rev() {
            let blk = run + k * size;
            unsafe { *(blk as *mut usize) = h.free[c] };
            h.free[c] = blk;
        }
        return (run, size);
    }
    let need = round_up(need, PAGE);
    match unsafe { take_large(h, need) } {
        (0, _) => (unsafe { bump(h, slot, need, PAGE) }, need),
        found => found,
    }
}

/// Bytes carved from a free large block to refill an empty small class when the slot is full.
const SMALL_REFILL: usize = 64 << 10;

/// First fit from the large free list (address-ordered); splits off the remainder.
unsafe fn take_large(h: &mut Header, need: usize) -> (usize, usize) {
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
    (0, 0)
}

/// Return a large block to the free list: kept in address order and merged with free
/// neighbours, and handed back to the bump region when it ends at the top. Without the
/// merge, growing buffers (2x reallocs of multi-MB strings) left the slot full of fragments
/// too small to reuse: YouTube ran a 4 GiB slot dry with 909 MB live.
unsafe fn free_large(h: &mut Header, slot: usize, block: usize, size: usize) {
    unsafe {
        let mut plink: *mut usize = std::ptr::null_mut(); // link pointing at prev
        let mut link: *mut usize = &mut h.large; // link pointing at cur
        let mut prev = 0;
        let mut cur = h.large;
        while cur != 0 && cur < block {
            plink = link;
            prev = cur;
            link = cur as *mut usize;
            cur = *link;
        }
        let (mut next, mut s) = (cur, size);
        if cur != 0 && block + s == cur {
            s += *((cur + 8) as *const usize);
            next = *(cur as *const usize);
        }
        let (b, blink) = if prev != 0 && prev + *((prev + 8) as *const usize) == block {
            *((prev + 8) as *mut usize) += s;
            *(prev as *mut usize) = next;
            (prev, plink)
        } else {
            *(block as *mut usize) = next;
            *((block + 8) as *mut usize) = s;
            *link = block;
            (block, link)
        };
        let base = slot_base(slot);
        if next == 0 && b + *((b + 8) as *const usize) == base + h.top {
            *blink = 0;
            h.top = b - base;
        }
    }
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
        unsafe { free_large(h, slot, block, size) };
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

/// Embedder-owned word `i` (0..8) of a mapped arena's header. Saved and revived with it.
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
            slot => shared::locked(slot, || unsafe { arena_alloc(slot, layout) }),
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(slot) = slot_of(ptr as usize) {
            shared::locked(slot, || unsafe { arena_free(ptr) })
        } else {
            unsafe { System.dealloc(ptr, layout) }
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Memory stays where it was born: a system Vec grown inside an arena scope stays
        // on the system heap. Page code must build its data inside the scope.
        if let Some(slot) = slot_of(ptr as usize) {
            shared::locked(slot, || unsafe { arena_realloc(ptr, layout.align(), new_size) })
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
// C allocator hooks for QuickJS (opaque = slot number)

pub unsafe extern "C" fn js_malloc(opaque: *mut c_void, size: usize) -> *mut c_void {
    let slot = opaque as usize;
    shared::locked(slot, || unsafe { arena_alloc(slot, Layout::from_size_align_unchecked(size, 16)) as _ })
}
pub unsafe extern "C" fn js_calloc(opaque: *mut c_void, n: usize, size: usize) -> *mut c_void {
    let Some(total) = n.checked_mul(size) else { return std::ptr::null_mut() };
    let p = unsafe { js_malloc(opaque, total) };
    if !p.is_null() {
        unsafe { std::ptr::write_bytes(p as *mut u8, 0, total) };
    }
    p
}
pub unsafe extern "C" fn js_free(_opaque: *mut c_void, ptr: *mut c_void) {
    if let Some(slot) = slot_of(ptr as usize) {
        shared::locked(slot, || unsafe { arena_free(ptr as *mut u8) })
    }
}
pub unsafe extern "C" fn js_realloc(opaque: *mut c_void, ptr: *mut c_void, size: usize) -> *mut c_void {
    if ptr.is_null() {
        return unsafe { js_malloc(opaque, size) };
    }
    if size == 0 {
        unsafe { js_free(opaque, ptr) };
        return std::ptr::null_mut();
    }
    let slot = slot_of(ptr as usize).expect("js_realloc of a pointer outside the arenas");
    shared::locked(slot, || unsafe { arena_realloc(ptr as *mut u8, 16, size) as _ })
}
pub unsafe extern "C" fn js_usable_size(ptr: *const c_void) -> usize {
    if ptr.is_null() { 0 } else { unsafe { usable(ptr as *const u8) } }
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
    /// Revived from a snapshot: file views for stored chunks, separate reservations for
    /// skipped chunks and for the rest of the slot.
    /// `file` is the snapshot, kept open to write it in place and to hand to the Hibernated.
    View { file: Option<File>, mapping: Handle, views: Vec<usize>, allocs: Vec<usize>, snap: snapshot::Mapped },
}

/// A mapped, live arena. Dropping it discards the contents and frees the slot.
pub struct Arena {
    claim: Option<Claim>,
    backing: Backing,
}

/// A slot whose contents are on disk.
pub struct Hibernated {
    claim: Claim,
    /// The snapshot, still open from the hibernate (path, file, opened writable): reviving
    /// from it skips an open, and with it the antivirus scan of a just-written file and the
    /// exFAT close of a modified one (several ms each).
    kept: Option<(std::path::PathBuf, File, bool)>,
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

    /// An empty arena in a specific slot (e.g. to rebuild a page at the same addresses).
    pub fn create_in(slot: usize) -> io::Result<Arena> {
        Arena::fresh(Claim::exact(slot)?)
    }

    fn fresh(claim: Claim) -> io::Result<Arena> {
        wait_released(claim.0, true); // also closed: the new tab may write a file of the same name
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

    /// Reserve `len` bytes of address space at `align` inside the arena without committing
    /// them (see `reserve_in`).
    pub fn reserve(&self, len: usize, align: usize) -> usize {
        reserve_in(self.slot(), len, align)
    }

    /// Bytes in use by the bump region, not counting reserve-only space inside it (address
    /// space carved with `reserve`, e.g. a JS engine's JIT pool, that holds no committed pages).
    pub fn used(&self) -> usize {
        let base = slot_base(self.slot());
        // Safety: the slot is mapped while `self` lives.
        let top = unsafe { header(self.slot()).top };
        let mut uncommitted = 0;
        let mut at = 0;
        while at < top {
            let mut mi = MemInfo::default();
            // Safety: VirtualQuery only reads the address-space layout.
            if unsafe { VirtualQuery((base + at) as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) } == 0 {
                break;
            }
            let end = (mi.base + mi.region_size - base).min(top);
            if mi.state != MEM_COMMIT {
                uncommitted += end - at;
            }
            at = end;
        }
        top - uncommitted
    }

    /// Drop all contents, keep the slot (used on navigation).
    pub fn reset(self) -> io::Result<Arena> {
        let claim = self.release();
        Arena::fresh(claim)
    }

    fn release(mut self) -> Claim {
        self.unmap();
        self.claim.take().unwrap()
    }

    /// `release` with the unmapping on the `arena-release` thread: freeing a large arena,
    /// unmapping its views and closing the snapshot it was mapped from take 1-15 ms (closing a
    /// modified file is slow on exFAT), which a hibernate need not wait for. The slot is mapped
    /// again only once its address space is free (`wait_released`).
    fn release_later(mut self) -> Claim {
        let slot = self.slot();
        let job = Release(slot, std::mem::replace(&mut self.backing, Backing::Gone));
        UNMAPPING[slot].fetch_add(1, Ordering::AcqRel);
        CLOSING[slot].fetch_add(1, Ordering::AcqRel);
        // One long-lived thread: starting a thread per job cost ~5 ms (DLL thread attach). If
        // it cannot start, the job comes back and is dropped (unmapped) right here.
        outside(|| {
            static WORKER: std::sync::OnceLock<Option<std::sync::mpsc::Sender<Release>>> = std::sync::OnceLock::new();
            let tx = WORKER.get_or_init(|| {
                let (tx, rx) = std::sync::mpsc::channel::<Release>();
                let started = std::thread::Builder::new().name("arena-release".into()).spawn(move || rx.into_iter().for_each(drop));
                started.ok().map(|_| tx)
            });
            if let Some(tx) = tx {
                let _ = tx.send(job);
            }
        });
        self.claim.take().unwrap()
    }

    fn unmap(&mut self) {
        drop(unmap_backing(self.slot(), std::mem::replace(&mut self.backing, Backing::Gone)));
    }
}

/// Per slot: release jobs whose unmapping is not done, and jobs whose snapshot file and mapping
/// object are not closed yet. Counters, not states: a job may still be closing the file of one
/// hibernate when the next hibernate of the slot queues its job.
static UNMAPPING: [AtomicU32; MAX_SLOTS] = [const { AtomicU32::new(0) }; MAX_SLOTS];
static CLOSING: [AtomicU32; MAX_SLOTS] = [const { AtomicU32::new(0) }; MAX_SLOTS];

/// Wait until `slot`'s address space is free (before mapping it again), or with `closed`
/// also until the files it was mapped from are closed (before replacing one).
fn wait_released(slot: usize, closed: bool) {
    while UNMAPPING[slot].load(Ordering::Acquire) > 0 || (closed && CLOSING[slot].load(Ordering::Acquire) > 0) {
        std::thread::yield_now();
    }
}

/// A backing being released by another thread; unmaps when dropped.
struct Release(usize, Backing);

// Safety: the backing's handles and addresses are owned by this job alone (the arena gave
// them up), and Win32 handles may be closed from any thread.
unsafe impl Send for Release {}

impl Drop for Release {
    fn drop(&mut self) {
        let open = unmap_backing(self.0, std::mem::replace(&mut self.1, Backing::Gone));
        UNMAPPING[self.0].fetch_sub(1, Ordering::Release);
        drop(open);
        CLOSING[self.0].fetch_sub(1, Ordering::Release);
    }
}

/// The mapping object (and file, unless kept) of a revived arena, closed on drop.
struct Opened(Handle, Option<File>);

impl Drop for Opened {
    fn drop(&mut self) {
        // Safety: the mapping handle is owned by this value; its views are unmapped.
        unsafe { CloseHandle(self.0) };
    } // the file closes here
}

/// Free a backing's address space; returns what is still open.
fn unmap_backing(slot: usize, backing: Backing) -> Option<Opened> {
    let base = slot_base(slot) as *mut c_void;
    // Safety: nothing outside the arena may point into it (module rules).
    unsafe {
        match backing {
            Backing::Gone => None,
            Backing::Fresh => {
                VirtualFree(base, 0, MEM_RELEASE);
                None
            }
            Backing::View { file, mapping, views, allocs, .. } => {
                for v in views {
                    UnmapViewOfFile(v as *const c_void);
                }
                for a in allocs {
                    VirtualFree(a as *mut c_void, 0, MEM_RELEASE);
                }
                Some(Opened(mapping, file))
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

// Audit (arena_audit.rs) and snapshots (arena_snapshot.rs).
#[path = "arena_audit.rs"]
mod audit;
#[allow(unused_imports)] // used by the engine crates, not by every crate including this file
pub use audit::Audit;
#[path = "arena_snapshot.rs"]
mod snapshot;

#[cfg(test)]
#[path = "arena_tests.rs"]
mod tests;
