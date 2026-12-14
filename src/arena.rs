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
// ponytail: decoded images live in the arena for now; 4 GiB slots until they move out.
pub const SLOT_SIZE: usize = 1 << 32;
pub const MAX_SLOTS: usize = 64;
const GRAN: usize = 64 * 1024; // Windows allocation granularity
const COMMIT_CHUNK: usize = 1 << 20;
const MAGIC: u64 = u64::from_le_bytes(*b"SARKOTAB");
const VERSION: u32 = 3;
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
const FILE_MAP_EXECUTE: u32 = 0x0020;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READONLY: u32 = 0x02;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
const PAGE_GUARD: u32 = 0x100;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_EXECUTE: u32 = 0x2000_0000;
const FOOTER_MAGIC: u64 = u64::from_le_bytes(*b"SARKOv3T");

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
    /// Revived from a v3 snapshot: file views for stored chunks, separate reservations for
    /// skipped chunks and for the rest of the slot.
    View { _file: File, mapping: Handle, views: Vec<usize>, allocs: Vec<usize> },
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

    /// An empty arena in a specific slot (e.g. to rebuild a page at the same addresses).
    pub fn create_in(slot: usize) -> io::Result<Arena> {
        Arena::fresh(Claim::exact(slot)?)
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
        let mut regions: Vec<(usize, usize, u32, usize)> = Vec::new(); // start, end, kind, alloc_base
        let mut report = Audit::default();
        let mut heap_blocks: Option<Vec<usize>> = None;
        let mut fi = 0;
        let mut addr = base + HEADER_SIZE;
        let end = base + h.top;
        let mut readable_until = 0usize;
        while addr + 8 <= end {
            while fi < free.len() && free[fi].1 <= addr {
                fi += 1;
            }
            if fi < free.len() && free[fi].0 <= addr {
                addr = free[fi].1;
                continue;
            }
            // Skip decommitted / no-access ranges (e.g. left by a JS engine inside the slot).
            if addr >= readable_until {
                let mut mi = MemInfo::default();
                let ok = unsafe { VirtualQuery(addr as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
                if ok == 0 {
                    break;
                }
                let region_end = mi.base + mi.region_size;
                if mi.state != MEM_COMMIT || !readable(mi.protect) {
                    addr = region_end;
                    continue;
                }
                readable_until = region_end;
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
                    let r = (mi.base, mi.base + mi.region_size, mi.kind, mi.alloc_base);
                    regions.push(r);
                    r
                }
            };
            let label = describe(region.2, region.3, v);
            let kind = match region.2 {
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
            // Callers confirm heap hits by offset (e2e::real_heap_hits): keep all of them.
            if report.samples.len() < 40 || kind == "heap" {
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
        let tmp = path.with_extension("tmp");
        let h = self.hibernate_to(File::create(&tmp)?, durable)?;
        std::fs::rename(&tmp, path)?;
        Ok(h)
    }

    /// `hibernate` into an open, empty, writable file: a sandboxed content process gets the
    /// handle from its broker and needs no file system access of its own.
    pub fn hibernate_to(self, f: File, durable: bool) -> io::Result<Hibernated> {
        let slot = self.slot();
        let base = slot_base(slot);
        let h = unsafe { header(slot) };
        h.build_id = build_id();
        h.code_addr = code_addr();
        let len = round_up(h.top, GRAN);
        let snap = unsafe { snapshot_layout(h, base, len) };
        let mut w = io::BufWriter::with_capacity(1 << 20, f);
        let mut chunk = vec![0u8; GRAN];
        for &(g0, n) in &snap.runs {
            for g in g0..g0 + n {
                // Unreadable pages (uncommitted, no-access) are written as zeros.
                for (pi, page) in chunk.chunks_exact_mut(PAGE).enumerate() {
                    let off = g * GRAN + pi * PAGE;
                    if readable(snap.state_at(off)) {
                        page.copy_from_slice(unsafe { std::slice::from_raw_parts((base + off) as *const u8, PAGE) });
                    } else {
                        page.fill(0);
                    }
                }
                w.write_all(&chunk)?;
            }
        }
        let table_off = (snap.runs.iter().map(|r| r.1).sum::<usize>() * GRAN) as u64;
        let mut table = Vec::new();
        table.extend((snap.runs.len() as u32).to_le_bytes());
        for &(g0, n) in &snap.runs {
            table.extend((g0 as u32).to_le_bytes());
            table.extend((n as u32).to_le_bytes());
        }
        table.extend((snap.pages.len() as u32).to_le_bytes());
        for &(off, plen, state) in &snap.pages {
            table.extend(((off / PAGE) as u32).to_le_bytes());
            table.extend(((plen / PAGE) as u32).to_le_bytes());
            table.extend(state.to_le_bytes());
        }
        table.extend(table_off.to_le_bytes());
        table.extend(FOOTER_MAGIC.to_le_bytes());
        w.write_all(&table)?;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        if durable {
            f.sync_all()?;
        }
        drop(f);
        let claim = self.release();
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
                Backing::View { mapping, views, allocs, .. } => {
                    let _ = base;
                    for v in views {
                        UnmapViewOfFile(v as *const c_void);
                    }
                    for a in allocs {
                        VirtualFree(a as *mut c_void, 0, MEM_RELEASE);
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
    /// (arena offset, value, kind) of the first few hits, plus every heap hit.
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

// ---------------------------------------------------------------------------------------
// Snapshot format v3
//
//   [stored 64 KiB chunks, in address order; chunk 0 (with the Header) always first]
//   [table: u32 n_runs, (u32 first_chunk, u32 chunk_count) * n_runs,
//           u32 n_page_runs, (u32 first_page, u32 page_count, u32 state) * n_page_runs]
//   [footer: u64 table_offset, u64 FOOTER_MAGIC]
//
// A chunk is stored only if it holds readable, non-zero bytes outside free large blocks.
// Skipped chunks cost nothing on disk and are restored as zero (or reserved) memory, so
// never-committed reservations (e.g. a JS engine's address-space cages) and freed memory are
// free on any filesystem, including exFAT which has no sparse files.
// `state` is 0 for never-committed pages, otherwise the page protection, reapplied on revive.
// ponytail: whole snapshot rewritten on each hibernate; NTFS sparse files / APFS clonefile /
// ZFS-btrfs reflinks / dirty-page incremental writes are listed in tasks/snapshot-format.md.

const PAGE_RW: u32 = PAGE_READWRITE;

fn readable(state: u32) -> bool {
    state != 0
        && state & PAGE_GUARD == 0
        && state & (PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
}

/// Protection to use for a page of a copy-on-write file view.
fn cow_form(state: u32) -> u32 {
    match state & 0xff {
        PAGE_READWRITE | PAGE_WRITECOPY => PAGE_WRITECOPY,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => PAGE_EXECUTE_WRITECOPY,
        p => p | (state & PAGE_GUARD),
    }
}

/// Protection to use for a page of private (VirtualAlloc) memory.
fn private_form(state: u32) -> u32 {
    match state & 0xff {
        PAGE_WRITECOPY => PAGE_READWRITE,
        PAGE_EXECUTE_WRITECOPY => PAGE_EXECUTE_READWRITE,
        p => p | (state & PAGE_GUARD),
    }
}

struct SnapLayout {
    runs: Vec<(usize, usize)>,         // (first chunk, count) of stored chunks
    pages: Vec<(usize, usize, u32)>,   // (offset, len, state), covering [0, len)
}

impl SnapLayout {
    fn state_at(&self, off: usize) -> u32 {
        let i = self.pages.partition_point(|p| p.0 + p.1 <= off);
        self.pages.get(i).map_or(0, |p| p.2)
    }
}

unsafe fn snapshot_layout(h: &Header, base: usize, len: usize) -> SnapLayout {
    // Page states from the OS.
    let mut pages: Vec<(usize, usize, u32)> = Vec::new();
    let mut at = 0;
    while at < len {
        let mut mi = MemInfo::default();
        let ok = unsafe { VirtualQuery((base + at) as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
        let end = if ok == 0 { len } else { (mi.base + mi.region_size - base).min(len) };
        let state = if ok != 0 && mi.state == MEM_COMMIT { mi.protect } else { 0 };
        match pages.last_mut() {
            Some(last) if last.2 == state && last.0 + last.1 == at => last.1 += end - at,
            _ => pages.push((at, end - at, state)),
        }
        at = end;
    }
    // Interiors of free large blocks hold nothing worth saving (the [next, size] node at
    // the block start is kept).
    let mut free: Vec<(usize, usize)> = Vec::new();
    let mut b = h.large;
    while b != 0 {
        let size = unsafe { *((b + 8) as *const usize) };
        let lo = round_up(b - base + 16, PAGE);
        let hi = b - base + size;
        if hi > lo {
            free.push((lo, hi));
        }
        b = unsafe { *(b as *const usize) };
    }
    free.sort_unstable();
    let layout = SnapLayout { runs: Vec::new(), pages };
    let in_free = |off: usize| {
        let i = free.partition_point(|f| f.1 <= off);
        free.get(i).is_some_and(|f| f.0 <= off && off + PAGE <= f.1)
    };
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut g = 0;
    while g < len / GRAN {
        // Skip whole chunks inside one unreadable page run (e.g. a JS engine's reserved-only
        // JIT pool: 2 GiB would otherwise cost half a million page checks).
        if g > 0 {
            let i = layout.pages.partition_point(|p| p.0 + p.1 <= g * GRAN);
            if let Some(&(off, plen, state)) = layout.pages.get(i) {
                let end = (off + plen) / GRAN;
                if !readable(state) && end > g {
                    g = end;
                    continue;
                }
            }
        }
        let keep = g == 0
            || (0..GRAN / PAGE).any(|pi| {
                let off = g * GRAN + pi * PAGE;
                if !readable(layout.state_at(off)) || in_free(off) {
                    return false;
                }
                let words = unsafe { std::slice::from_raw_parts((base + off) as *const u64, PAGE / 8) };
                words.iter().any(|&w| w != 0)
            });
        if keep {
            match runs.last_mut() {
                Some(r) if r.0 + r.1 == g => r.1 += 1,
                _ => runs.push((g, 1)),
            }
        }
        g += 1;
    }
    SnapLayout { runs, ..layout }
}

/// Header fields needed to validate a snapshot before mapping it.
struct SnapInfo {
    slot: usize,
    len: usize,
    layout: SnapLayout,
}

fn read_info(path: &Path) -> io::Result<(File, SnapInfo)> {
    use std::os::windows::fs::OpenOptionsExt;
    // Execute access lets revived JIT code pages run from the copy-on-write view.
    let f = std::fs::OpenOptions::new().read(true).access_mode(GENERIC_READ | GENERIC_EXECUTE).open(path)?;
    read_info_from(f, &path.display().to_string())
}

/// `read_info` for an open snapshot file (`name` is for error messages).
fn read_info_from(mut f: File, name: &str) -> io::Result<(File, SnapInfo)> {
    use std::io::{Seek, SeekFrom};
    let file_len = f.metadata()?.len() as usize;
    let bad = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name}: {why}")));
    if file_len < GRAN + 16 {
        return bad("truncated snapshot");
    }
    let mut buf = [0u8; HEADER_SIZE];
    f.read_exact(&mut buf)?;
    let h = unsafe { &*(buf.as_ptr() as *const Header) };
    if h.magic != MAGIC || h.version != VERSION {
        return bad("not a sarko v3 snapshot");
    }
    if h.build_id != build_id() || h.code_addr != code_addr() {
        return bad("snapshot was written by a different build");
    }
    let slot = h.slot as usize;
    let len = round_up(h.top, GRAN);
    if slot >= MAX_SLOTS || len > SLOT_SIZE || len < GRAN {
        return bad("corrupt header");
    }
    let mut footer = [0u8; 16];
    f.seek(SeekFrom::End(-16))?;
    f.read_exact(&mut footer)?;
    let table_off = u64::from_le_bytes(footer[0..8].try_into().unwrap()) as usize;
    if u64::from_le_bytes(footer[8..16].try_into().unwrap()) != FOOTER_MAGIC || table_off > file_len - 16 {
        return bad("corrupt footer");
    }
    let mut table = vec![0u8; file_len - 16 - table_off];
    f.seek(SeekFrom::Start(table_off as u64))?;
    f.read_exact(&mut table)?;
    f.seek(SeekFrom::Start(0))?;
    let mut rd = table.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap()) as usize);
    let mut next = || rd.next().ok_or(());
    let parsed = (|| -> Result<SnapLayout, ()> {
        let n = next()?;
        let mut runs = Vec::with_capacity(n);
        for _ in 0..n {
            runs.push((next()?, next()?));
        }
        let m = next()?;
        let mut pages = Vec::with_capacity(m);
        for _ in 0..m {
            pages.push((next()? * PAGE, next()? * PAGE, next()? as u32));
        }
        Ok(SnapLayout { runs, pages })
    })();
    let Ok(layout) = parsed else { return bad("corrupt table") };
    let stored: usize = layout.runs.iter().map(|r| r.1).sum();
    let in_bounds = layout.runs.iter().all(|r| (r.0 + r.1) * GRAN <= len) && layout.pages.iter().all(|p| p.0 + p.1 <= len);
    if stored * GRAN != table_off || !in_bounds || layout.runs.first().map(|r| r.0) != Some(0) {
        return bad("table does not match the data");
    }
    Ok((f, SnapInfo { slot, len, layout }))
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

    /// Map the snapshot copy-on-write at its original address. Stored chunks load lazily from
    /// the file; skipped chunks are fresh zero (or reserved) memory; page protections are
    /// restored.
    pub fn revive(self, path: &Path) -> io::Result<Arena> {
        let (file, info) = read_info(path)?;
        self.map(file, info)
    }

    /// Claim the snapshot's slot and revive it from an open file (opened with read and
    /// execute access: revived JIT code runs from the view). For sandboxed content processes
    /// that get the handle from their broker.
    pub fn revive_from(f: File) -> io::Result<Arena> {
        let (file, info) = read_info_from(f, "snapshot")?;
        Hibernated { claim: Claim::exact(info.slot)? }.map(file, info)
    }

    /// `revive` from an open file, for a caller that already holds the slot.
    pub fn revive_file(self, f: File) -> io::Result<Arena> {
        let (file, info) = read_info_from(f, "snapshot")?;
        self.map(file, info)
    }

    fn map(self, file: File, info: SnapInfo) -> io::Result<Arena> {
        if info.slot != self.claim.0 {
            return Err(io::Error::other("snapshot belongs to another slot"));
        }
        let base = slot_base(info.slot);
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
            let mut file_off = 0usize;
            let mut at = 0usize;
            let mut reserve = |lo: usize, hi: usize, allocs: &mut Vec<usize>| -> io::Result<()> {
                if hi > lo {
                    let p = VirtualAlloc((base + lo) as *mut c_void, hi - lo, MEM_RESERVE, PAGE_NOACCESS);
                    if p as usize != base + lo {
                        return Err(io::Error::last_os_error());
                    }
                    allocs.push(base + lo);
                }
                Ok(())
            };
            for &(g0, n) in &info.layout.runs {
                let (lo, hi) = (g0 * GRAN, (g0 + n) * GRAN);
                if let Err(e) = reserve(at, lo, &mut allocs) {
                    return Err(fail(&views, &allocs, mapping, e));
                }
                if lo > at {
                    regions.push((at, lo, false));
                }
                let v = MapViewOfFileEx(
                    mapping,
                    FILE_MAP_COPY | FILE_MAP_EXECUTE,
                    (file_off >> 32) as u32,
                    file_off as u32,
                    hi - lo,
                    (base + lo) as *mut c_void,
                );
                if v as usize != base + lo {
                    let e = io::Error::other(format!("cannot map snapshot chunk at {:#x}: {}", base + lo, io::Error::last_os_error()));
                    if !v.is_null() {
                        UnmapViewOfFile(v);
                    }
                    return Err(fail(&views, &allocs, mapping, e));
                }
                views.push(base + lo);
                regions.push((lo, hi, true));
                file_off += hi - lo;
                at = hi;
            }
            if let Err(e) = reserve(at, info.len, &mut allocs) {
                return Err(fail(&views, &allocs, mapping, e));
            }
            if info.len > at {
                regions.push((at, info.len, false));
            }
            if let Err(e) = reserve(info.len, SLOT_SIZE, &mut allocs) {
                return Err(fail(&views, &allocs, mapping, e));
            }
            // Restore page states.
            for &(off, plen, state) in &info.layout.pages {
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
                        !VirtualAlloc(addr, hi - lo, MEM_COMMIT, private_form(state)).is_null()
                    } else {
                        true
                    };
                    if !ok {
                        let e = io::Error::other(format!("cannot restore page state at {:#x}: {}", base + lo, io::Error::last_os_error()));
                        return Err(fail(&views, &allocs, mapping, e));
                    }
                }
            }
            header(info.slot).committed = info.len;
            let _ = PAGE_RW;
            Ok(Arena { claim: Some(self.claim), backing: Backing::View { _file: file, mapping, views, allocs } })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    trait Speak {
        fn speak(&self) -> String;
    }
    struct Dog(u32);
    impl Speak for Dog {
        fn speak(&self) -> String {
            format!("woof {}", self.0)
        }
    }

    struct Root {
        words: Vec<String>,
        map: HashMap<String, usize>,
        pet: Box<dyn Speak>,
    }

    fn snap_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("sarko-test-{name}-{}.snap", std::process::id()))
    }

    #[test]
    fn alloc_free_reuse() {
        let a = Arena::create().unwrap();
        a.enter(|| {
            let mut v: Vec<Vec<u8>> = (0..1000).map(|i| vec![i as u8; i * 37 % 5000]).collect();
            v.truncate(10);
            let big = vec![7u8; 200_000];
            assert!(big.iter().all(|&b| b == 7));
            assert!(slot_of(big.as_ptr() as usize) == Some(a.slot()));
            let mut grow = Vec::new();
            for i in 0..100_000u32 {
                grow.push(i);
            }
            assert_eq!(grow[99_999], 99_999);
        });
        let s = String::from("outside");
        assert!(slot_of(s.as_ptr() as usize).is_none());
    }

    /// Growing buffers that double (a JS engine's string builders) must reuse freed space:
    /// before free-list merging, every round bumped fresh space until the slot was full.
    #[test]
    fn large_churn_reuses_space() {
        let a = Arena::create().unwrap();
        let top = || unsafe { header(a.slot()).top };
        a.enter(|| {
            let keep = vec![1u8; 40]; // a small live block in front, as in real heaps
            let mut after_first = 0;
            for round in 0..200 {
                let mut parts = Vec::new();
                let mut b: Vec<u8> = Vec::with_capacity(64 << 10);
                while b.capacity() < (8 << 20) {
                    b.reserve(b.capacity() * 2 - b.len());
                    b.resize(b.capacity() / 2, round as u8);
                    parts.push(vec![0u8; 50_000]); // interleaved large blocks that die later
                }
                drop(parts);
                drop(b);
                if round == 0 {
                    after_first = top();
                }
            }
            // 200 rounds of ~16 MB each would need 3+ GB without reuse.
            assert!(top() <= after_first + (1 << 20), "top grew from {after_first} to {}", top());
            assert_eq!(keep[39], 1);
        });
    }

    /// Adjacent free large blocks merge, so a request larger than either fits again, and a
    /// freed block at the top returns to the bump region.
    #[test]
    fn large_free_merges_and_trims() {
        let a = Arena::create().unwrap();
        let top = || unsafe { header(a.slot()).top };
        a.enter(|| {
            let x = vec![0u8; 100_000];
            let y = vec![0u8; 100_000];
            let z = vec![0u8; 100_000];
            let fence = vec![0u8; 100_000];
            let (xp, t0) = (x.as_ptr() as usize, top());
            drop(y);
            drop(x);
            drop(z);
            let big = vec![0u8; 290_000]; // fits only in x+y+z merged
            assert_eq!(big.as_ptr() as usize, xp, "merged block reused");
            assert_eq!(top(), t0, "no new bump space");
            drop(big);
            drop(fence);
            assert!(top() < t0, "free blocks at the top return to the bump region");
        });
    }

    /// A full slot still serves small allocations from free large blocks.
    #[test]
    fn small_refill_from_large_when_full() {
        let a = Arena::create().unwrap();
        a.enter(|| {
            let big = vec![0u8; 1 << 20];
            let fence = vec![0u8; 16];
            let h = unsafe { header(a.slot()) };
            drop(big);
            // Pretend the slot is full: bump() cannot commit past SLOT_SIZE.
            let old_top = h.top;
            h.top = SLOT_SIZE;
            let v: Vec<Box<[u64; 5]>> = (0..2000).map(|i| Box::new([i; 5])).collect();
            assert!(v.iter().enumerate().all(|(i, b)| b[4] == i as u64));
            assert!(v.iter().all(|b| slot_of(&**b as *const _ as usize) == Some(a.slot())));
            drop(v);
            h.top = old_top;
            assert_eq!(fence.len(), 16);
        });
    }

    #[test]
    fn audit_finds_outside_pointers() {
        let a = Arena::create().unwrap();
        let outside_box = Box::new(12345u64); // system heap
        let leak: &'static u64 = Box::leak(outside_box);
        a.enter(|| {
            let inside: Box<(Vec<String>, usize)> = Box::new((vec!["only arena data".into()], 7));
            a.set_root(Box::into_raw(inside) as usize);
        });
        assert!(a.audit().clean(), "{:?}", a.audit());
        a.enter(|| {
            // black_box: an unused, forgotten Box may be optimised away entirely.
            std::hint::black_box(Box::into_raw(Box::new(leak)));
        });
        let report = a.audit();
        assert_eq!(report.counts.get("heap"), Some(&1), "{report:?}");
    }

    /// Hibernate into and revive from open files only (the broker-handle path).
    #[test]
    fn handles_round_trip() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = snap_path("handles");
        let a = Arena::create().unwrap();
        let slot = a.slot();
        a.enter(|| {
            let root = Box::new((vec![String::from("by handle"); 3], (0..50_000u32).collect::<Vec<_>>()));
            a.set_root(Box::into_raw(root) as usize);
        });
        let h = a.hibernate_to(File::create(&path).unwrap(), false).unwrap();
        let f = std::fs::OpenOptions::new().read(true).access_mode(GENERIC_READ | GENERIC_EXECUTE).open(&path).unwrap();
        // revive_from (fresh process, slot free) differs only in claiming the slot itself.
        let a = h.revive_file(f).unwrap();
        assert_eq!(a.slot(), slot);
        let root = unsafe { &*(a.root() as *const (Vec<String>, Vec<u32>)) };
        assert_eq!(root.0[2], "by handle");
        assert_eq!(root.1[49_999], 49_999);
        drop(a);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn v3_skips_zero_and_free_chunks() {
        let path = snap_path("sparse");
        let a = Arena::create().unwrap();
        a.enter(|| {
            let zeros = vec![0u8; 24 << 20]; // committed, never written: zero chunks
            let freed = vec![7u8; 16 << 20]; // written, then freed: free-block interior
            let fence = vec![1u8; 1 << 20]; // keeps the freed block below the top (else trimmed)
            drop(freed);
            let data: Vec<u64> = (0..100_000).collect();
            let root = Box::new((zeros, data, fence));
            a.set_root(Box::into_raw(root) as usize);
        });
        let used = a.used();
        let h = a.hibernate(&path).unwrap();
        let file = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(used > 40 << 20, "arena used {used}");
        assert!(file < 6 << 20, "snapshot {file} bytes for {used} bytes of arena"); // + 1 MB fence
        let a = h.revive(&path).unwrap();
        let root = unsafe { &*(a.root() as *const (Vec<u8>, Vec<u64>, Vec<u8>)) };
        assert!(root.0.iter().all(|&b| b == 0) && root.0.len() == 24 << 20);
        assert_eq!(root.1[99_999], 99_999);
        // The freed region is reusable after revive.
        a.enter(|| {
            let again = vec![9u8; 16 << 20];
            assert!(again.iter().all(|&b| b == 9));
        });
        drop(a);
        let _ = std::fs::remove_file(&path);
    }

    /// Page protections survive, and executable pages still run, in a fresh process.
    #[test]
    fn v3_protections_and_exec_in_child() {
        let path = snap_path("prot");
        let a = Arena::create().unwrap();
        let (code, ro, na) = a.enter(|| {
            // A page-aligned large block holding three pages.
            let layout = std::alloc::Layout::from_size_align(3 * PAGE, PAGE).unwrap();
            let p = unsafe { std::alloc::alloc(layout) } as usize;
            unsafe {
                // mov eax, 42 ; ret
                std::ptr::copy_nonoverlapping([0xB8u8, 42, 0, 0, 0, 0xC3].as_ptr(), p as *mut u8, 6);
                *((p + PAGE) as *mut u64) = 0xC0FFEE;
                let mut old = 0;
                assert!(VirtualProtect(p as *mut c_void, PAGE, PAGE_EXECUTE_READ, &mut old) != 0);
                assert!(VirtualProtect((p + PAGE) as *mut c_void, PAGE, PAGE_READONLY, &mut old) != 0);
                assert!(VirtualProtect((p + 2 * PAGE) as *mut c_void, PAGE, PAGE_NOACCESS, &mut old) != 0);
            }
            (p, p + PAGE, p + 2 * PAGE)
        });
        a.set_root(code);
        drop(a.hibernate(&path).unwrap());
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "arena::tests::v3_child_side", "--ignored", "--nocapture"])
            .env("SARKO_V3_SNAP", &path)
            .env("SARKO_V3_ADDRS", format!("{code},{ro},{na}"))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        let _ = std::fs::remove_file(&path);
        assert!(out.status.success() && text.contains("V3 CHILD OK"), "child failed:\n{text}");
    }

    #[test]
    #[ignore]
    fn v3_child_side() {
        let Ok(path) = std::env::var("SARKO_V3_SNAP") else { return };
        let path = std::path::PathBuf::from(path);
        let addrs: Vec<usize> = std::env::var("SARKO_V3_ADDRS").unwrap().split(',').map(|v| v.parse().unwrap()).collect();
        let a = Hibernated::open(&path).unwrap().revive(&path).unwrap();
        let prot = |addr: usize| {
            let mut mi = MemInfo::default();
            unsafe { VirtualQuery(addr as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
            mi.protect
        };
        assert_eq!(prot(addrs[0]), PAGE_EXECUTE_READ);
        assert_eq!(prot(addrs[1]), PAGE_READONLY);
        assert_eq!(prot(addrs[2]), PAGE_NOACCESS);
        assert_eq!(unsafe { *(addrs[1] as *const u64) }, 0xC0FFEE);
        let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(addrs[0]) };
        assert_eq!(f(), 42);
        drop(a);
        println!("V3 CHILD OK");
    }

    #[test]
    fn hibernate_revive_same_process() {
        let path = snap_path("same");
        let a = Arena::create().unwrap();
        a.enter(|| {
            let root = Box::new(Root {
                words: vec!["alpha".into(), "beta".into()],
                map: HashMap::from([("k".to_string(), 42)]),
                pet: Box::new(Dog(7)),
            });
            a.set_root(Box::into_raw(root) as usize);
        });
        let h = a.hibernate(&path).unwrap();
        let a = h.revive(&path).unwrap();
        let root = unsafe { &mut *(a.root() as *mut Root) };
        assert_eq!(root.words, ["alpha", "beta"]);
        assert_eq!(root.map["k"], 42);
        assert_eq!(root.pet.speak(), "woof 7");
        // Mutate after revive (copy-on-write pages + growth past the file end).
        a.enter(|| {
            root.words.push("gamma".repeat(100_000));
        });
        let h = a.hibernate(&path).unwrap();
        let a = h.revive(&path).unwrap();
        let root = unsafe { &*(a.root() as *const Root) };
        assert_eq!(root.words.len(), 3);
        assert_eq!(root.words[2].len(), 500_000);
        drop(a);
        let _ = std::fs::remove_file(&path);
    }

    /// Writes a snapshot, then revives it in a fresh process (the real use case: vtables
    /// and code pointers must still be valid, which needs the exe at a fixed address).
    #[test]
    fn revive_in_child_process() {
        let path = snap_path("child");
        let a = Arena::create().unwrap();
        let slot = a.slot();
        a.enter(|| {
            let root = Box::new(Root {
                words: vec!["from parent".into()],
                map: HashMap::from([("n".to_string(), slot)]),
                pet: Box::new(Dog(99)),
            });
            a.set_root(Box::into_raw(root) as usize);
        });
        drop(a.hibernate(&path).unwrap());
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "arena::tests::child_side", "--ignored", "--nocapture"])
            .env("SARKO_CHILD_SNAP", &path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && text.contains("CHILD OK"), "child failed:\n{text}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[ignore]
    fn child_side() {
        let Ok(path) = std::env::var("SARKO_CHILD_SNAP") else { return };
        let path = std::path::PathBuf::from(path);
        let a = Hibernated::open(&path).unwrap().revive(&path).unwrap();
        let root = unsafe { &*(a.root() as *const Root) };
        assert_eq!(root.words, ["from parent"]);
        assert_eq!(root.map["n"], a.slot());
        assert_eq!(root.pet.speak(), "woof 99");
        println!("CHILD OK");
    }
}
