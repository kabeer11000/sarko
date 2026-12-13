//! Route SpiderMonkey's memory into the arena without patching it (prebuilt mozjs):
//! - C heap: SpiderMonkey is built with --disable-jemalloc, so js_malloc is UCRT malloc.
//!   The exe's IAT entries for malloc/free/... are redirected; a call on a thread that is
//!   inside `Arena::enter` allocates in the arena, frees go by address.
//! - Pages: gc/Memory.cpp and jit/ProcessExecutableMemory.cpp call VirtualAlloc /
//!   VirtualFree directly (IAT). While a thread allocates in a slot (or `CAPTURE` names
//!   one), every GC page reservation is carved out of that slot at 1 MiB alignment
//!   (ChunkSize). The process-wide 2 GiB JIT code reservation made in JS_Init is pinned at
//!   `EXEC_PIN` instead: it cannot be per tab (one pool per process).

use crate::arena::{self, slot_of};
use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// ---------------------------------------------------------------------------------------
// Cross-thread arena access. src/arena.rs is single-threaded by design (page thread only);
// SpiderMonkey's helper tasks (GC sweeping, Ion compiles) run on our worker thread inside
// the same arena, so every arena allocation here takes one global lock. These wrappers are
// what src/arena.rs would need to offer for engines with helper threads.

static LOCK: AtomicBool = AtomicBool::new(false);

pub fn locked<R>(f: impl FnOnce() -> R) -> R {
    // ponytail: global spin lock; contention is only the one helper worker. A per-slot lock
    // inside src/arena.rs is the upgrade path.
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

/// The global allocator: `arena::Router` under the lock.
pub struct LockedRouter;

unsafe impl GlobalAlloc for LockedRouter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if arena::current_slot().is_none() { unsafe { arena::Router.alloc(l) } } else { locked(|| unsafe { arena::Router.alloc(l) }) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if slot_of(p as usize).is_none() { unsafe { arena::Router.dealloc(p, l) } } else { locked(|| unsafe { arena::Router.dealloc(p, l) }) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if slot_of(p as usize).is_none() { unsafe { arena::Router.realloc(p, l, n) } } else { locked(|| unsafe { arena::Router.realloc(p, l, n) }) }
    }
}

// Safety (all four): `slot` is mapped and `p` was returned by these functions.
unsafe fn alloc_in(slot: usize, size: usize, align: usize) -> *mut u8 {
    let l = unsafe { Layout::from_size_align_unchecked(size.max(1), align.max(16)) };
    locked(|| arena::with_slot(slot, || unsafe { arena::Router.alloc(l) }))
}
unsafe fn free_in(p: *mut u8) {
    // The arena ignores the layout on free.
    locked(|| unsafe { arena::Router.dealloc(p, Layout::new::<u8>()) })
}
unsafe fn realloc_in(p: *mut u8, align: usize, size: usize) -> *mut u8 {
    let l = unsafe { Layout::from_size_align_unchecked(1, align.max(16)) };
    locked(|| unsafe { arena::Router.realloc(p, l, size.max(1)) })
}
unsafe fn usable_size(p: *const u8) -> usize {
    unsafe { arena::js_usable_size(p as _) }
}

pub const NONE: usize = usize::MAX;
/// Fixed home of SpiderMonkey's process-wide executable memory pool.
pub const EXEC_PIN: usize = 0x2000_0000_0000;
/// MaxCodeBytesPerProcess (2044 MiB on 64-bit) plus one page for the unwind record.
pub const EXEC_SIZE: usize = 2044 * 1024 * 1024 + 4096;
/// Slot that receives page reservations from threads not inside an arena, or NONE.
pub static CAPTURE: AtomicUsize = AtomicUsize::new(NONE);
pub static PAGES_CARVED: AtomicUsize = AtomicUsize::new(0);
pub static CARVED_N: AtomicUsize = AtomicUsize::new(0);
pub static PAGES_OUTSIDE: AtomicUsize = AtomicUsize::new(0);
pub static BYTES_OUTSIDE: AtomicUsize = AtomicUsize::new(0);
pub static EXEC_PINNED: AtomicUsize = AtomicUsize::new(0);
pub static MALLOC_IN: AtomicUsize = AtomicUsize::new(0);
pub static MALLOC_OUT: AtomicUsize = AtomicUsize::new(0);

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
const MEM_RESET: u32 = 0x80000;
const MEM_MAPPED: u32 = 0x40000;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READWRITE: u32 = 0x04;
const CHUNK: usize = 1 << 20; // js::gc::ChunkSize

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn VirtualQuery(addr: *const c_void, info: *mut [usize; 6], len: usize) -> usize;
}

macro_rules! reals {
    ($($name:ident : $ty:ty),* $(,)?) => {
        #[allow(non_upper_case_globals)]
        mod real { $(pub static $name: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);)* }
        $(#[allow(non_snake_case, dead_code)] fn $name() -> $ty { unsafe { std::mem::transmute::<usize, $ty>(real::$name.load(Ordering::Relaxed)) } })*
    };
}

reals! {
    VirtualAlloc: unsafe extern "system" fn(*mut c_void, usize, u32, u32) -> *mut c_void,
    VirtualFree: unsafe extern "system" fn(*mut c_void, usize, u32) -> i32,
    malloc: unsafe extern "C" fn(usize) -> *mut c_void,
    calloc: unsafe extern "C" fn(usize, usize) -> *mut c_void,
    realloc: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
    _msize: unsafe extern "C" fn(*mut c_void) -> usize,
    _aligned_malloc: unsafe extern "C" fn(usize, usize) -> *mut c_void,
    _aligned_free: unsafe extern "C" fn(*mut c_void),
}

/// Slot for an allocation made by the calling thread: its arena, else the capture slot.
fn target_slot() -> Option<usize> {
    arena::current_slot().or_else(|| match CAPTURE.load(Ordering::Relaxed) {
        NONE => None,
        s => Some(s),
    })
}

// ---------------------------------------------------------------------------------------
// C heap

unsafe extern "C" fn h_malloc(n: usize) -> *mut c_void {
    match arena::current_slot() {
        Some(s) => {
            MALLOC_IN.fetch_add(1, Ordering::Relaxed);
            unsafe { alloc_in(s, n, 16) as _ }
        }
        None => {
            MALLOC_OUT.fetch_add(1, Ordering::Relaxed);
            unsafe { malloc()(n) }
        }
    }
}
unsafe extern "C" fn h_calloc(n: usize, size: usize) -> *mut c_void {
    let Some(total) = n.checked_mul(size) else { return std::ptr::null_mut() };
    if arena::current_slot().is_none() {
        MALLOC_OUT.fetch_add(1, Ordering::Relaxed);
        return unsafe { calloc()(n, size) };
    }
    let p = unsafe { h_malloc(total) };
    if !p.is_null() {
        unsafe { std::ptr::write_bytes(p as *mut u8, 0, total) };
    }
    p
}
unsafe extern "C" fn h_free(p: *mut c_void) {
    if slot_of(p as usize).is_some() { unsafe { free_in(p as _) } } else { unsafe { free()(p) } }
}
unsafe extern "C" fn h_realloc(p: *mut c_void, n: usize) -> *mut c_void {
    if p.is_null() {
        return unsafe { h_malloc(n) };
    }
    if slot_of(p as usize).is_none() {
        return unsafe { realloc()(p, n) };
    }
    if n == 0 {
        unsafe { free_in(p as _) };
        return std::ptr::null_mut();
    }
    unsafe { realloc_in(p as _, 16, n) as _ }
}
unsafe extern "C" fn h_msize(p: *mut c_void) -> usize {
    if slot_of(p as usize).is_some() { unsafe { usable_size(p as _) } } else { unsafe { _msize()(p) } }
}
unsafe extern "C" fn h_aligned_malloc(n: usize, align: usize) -> *mut c_void {
    match arena::current_slot() {
        Some(s) => unsafe { alloc_in(s, n, align) as _ },
        None => unsafe { _aligned_malloc()(n, align) },
    }
}
unsafe extern "C" fn h_aligned_free(p: *mut c_void) {
    if slot_of(p as usize).is_some() { unsafe { free_in(p as _) } } else { unsafe { _aligned_free()(p) } }
}

// ---------------------------------------------------------------------------------------
// Pages

/// Carved ranges of a slot: an arena-resident table so a revived child can free them.
const TABLE_LEN: usize = 8192;
fn table_init(slot: usize) {
    let w = arena::user_word(slot, 1);
    if *w == 0 {
        let bytes = TABLE_LEN * 16;
        let p = unsafe { alloc_in(slot, bytes, 16) };
        unsafe { std::ptr::write_bytes(p, 0, bytes) };
        *w = p as usize;
    }
}
fn table(slot: usize) -> &'static mut [(usize, usize)] {
    let w = *arena::user_word(slot, 1);
    if w == 0 {
        return &mut [];
    }
    unsafe { std::slice::from_raw_parts_mut(w as *mut (usize, usize), TABLE_LEN) }
}

fn is_mapped(addr: usize) -> bool {
    let mut mi = [0usize; 6];
    unsafe { VirtualQuery(addr as _, &mut mi, 48) };
    (mi[5] >> 32) as u32 == MEM_MAPPED
}

/// Copy-on-write views take the WRITECOPY forms of writable protections.
fn cow(p: u32) -> u32 {
    match p {
        0x04 => 0x08,
        0x40 => 0x80,
        p => p,
    }
}

unsafe fn protect(addr: usize, size: usize, prot: u32) -> bool {
    let mut old = 0;
    let prot = if is_mapped(addr) { cow(prot) } else { prot };
    unsafe { VirtualProtect(addr as _, size, prot, &mut old) != 0 }
}

unsafe extern "system" fn h_virtual_alloc(addr: *mut c_void, size: usize, flags: u32, prot: u32) -> *mut c_void {
    let a = addr as usize;
    // A new reservation. SpiderMonkey's GC passes random address hints that can fall inside
    // the slot range (0x1000_0000_0000 + 256 GiB); those must be carved too, not reserved
    // in some other slot. Reservations with no target slot inside the slot range are the
    // arena's own (slot reserve, revive gaps) and pass through.
    // ponytail: an outside-arena thread whose random hint lands in a free slot reserves
    // there; drop such hints if slots are ever revived while other runtimes run.
    if flags & MEM_RESERVE != 0 && (slot_of(a).is_none() || target_slot().is_some()) {
        if size == EXEC_SIZE {
            EXEC_PINNED.fetch_add(1, Ordering::Relaxed);
            return unsafe { VirtualAlloc()(EXEC_PIN as _, size, flags, prot) };
        }
        let Some(slot) = target_slot() else {
            PAGES_OUTSIDE.fetch_add(1, Ordering::Relaxed);
            BYTES_OUTSIDE.fetch_add(size, Ordering::Relaxed);
            return unsafe { VirtualAlloc()(addr, size, flags, prot) };
        };
        table_init(slot);
        let align = if size >= CHUNK { CHUNK } else { 64 * 1024 };
        let p = unsafe { alloc_in(slot, size, align) } as usize;
        if p == 0 {
            return std::ptr::null_mut();
        }
        locked(|| {
            let e = table(slot).iter_mut().find(|e| e.0 == 0).expect("carve table full");
            *e = (p, size);
        });
        PAGES_CARVED.fetch_add(size, Ordering::Relaxed);
        CARVED_N.fetch_add(1, Ordering::Relaxed);
        if flags & MEM_COMMIT == 0 {
            unsafe { h_virtual_free(p as _, size, MEM_DECOMMIT) }; // reserved-only stays inaccessible
        } else if prot != PAGE_READWRITE {
            unsafe { protect(p, size, prot) };
        } else {
            unsafe { std::ptr::write_bytes(p as *mut u8, 0, size) }; // recycled arena memory
        }
        return p as _;
    }
    if slot_of(a).is_some() {
        if flags & MEM_RESET != 0 {
            return addr;
        }
        if flags & MEM_COMMIT != 0 && is_mapped(a) {
            // Pages decommitted inside a view were zeroed; committing is a protect.
            return if unsafe { protect(a, size, prot) } { addr } else { std::ptr::null_mut() };
        }
    }
    unsafe { VirtualAlloc()(addr, size, flags, prot) }
}

unsafe extern "system" fn h_virtual_free(addr: *mut c_void, size: usize, kind: u32) -> i32 {
    let a = addr as usize;
    if let Some(slot) = slot_of(a) {
        if kind == MEM_RELEASE {
            let hit = locked(|| table(slot).iter_mut().find(|e| e.0 == a).map(|e| std::mem::replace(e, (0, 0)).1));
            if let Some(len) = hit {
                unsafe {
                    if is_mapped(a) {
                        protect(a, len, PAGE_READWRITE);
                    } else {
                        VirtualAlloc()(addr, len, MEM_COMMIT, PAGE_READWRITE);
                    }
                    free_in(addr as _);
                }
                return 1;
            }
        } else if kind == MEM_DECOMMIT && is_mapped(a) {
            unsafe {
                protect(a, size, PAGE_READWRITE);
                std::ptr::write_bytes(addr as *mut u8, 0, size);
                protect(a, size, PAGE_NOACCESS);
            }
            return 1;
        }
    }
    unsafe { VirtualFree()(addr, size, kind) }
}

// ---------------------------------------------------------------------------------------
// IAT patching of our own exe

unsafe fn patch_iat(hooks: &[(&str, usize, &AtomicUsize)]) -> Vec<String> {
    let mut found = Vec::new();
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        let rd32 = |off: usize| std::ptr::read_unaligned((base + off) as *const u32) as usize;
        let pe = rd32(0x3c);
        let imp = rd32(pe + 0x90);
        let mut d = base + imp;
        loop {
            let (ilt, name_rva, iat) = (rd32(d - base), rd32(d - base + 12), rd32(d - base + 16));
            if name_rva == 0 {
                break;
            }
            let lookup = if ilt != 0 { ilt } else { iat };
            let mut i = 0;
            loop {
                let entry = *((base + lookup + i * 8) as *const u64);
                if entry == 0 {
                    break;
                }
                if entry >> 63 == 0 {
                    let fname = std::ffi::CStr::from_ptr((base + entry as usize + 2) as _).to_string_lossy();
                    if let Some((_, hook, real)) = hooks.iter().find(|h| h.0 == fname) {
                        let slot = (base + iat + i * 8) as *mut usize;
                        let mut old = 0;
                        VirtualProtect(slot as _, 8, PAGE_READWRITE, &mut old);
                        real.store(*slot, Ordering::Relaxed);
                        *slot = *hook;
                        VirtualProtect(slot as _, 8, old, &mut old);
                        found.push(fname.into_owned());
                    }
                }
                i += 1;
            }
            d += 20;
        }
    }
    found
}

/// Install all hooks. Must run before JS_Init.
pub fn install() -> Vec<String> {
    let hooks: &[(&str, usize, &AtomicUsize)] = &[
        ("VirtualAlloc", h_virtual_alloc as *const () as usize, &real::VirtualAlloc),
        ("VirtualFree", h_virtual_free as *const () as usize, &real::VirtualFree),
        ("malloc", h_malloc as *const () as usize, &real::malloc),
        ("calloc", h_calloc as *const () as usize, &real::calloc),
        ("realloc", h_realloc as *const () as usize, &real::realloc),
        ("free", h_free as *const () as usize, &real::free),
        ("_msize", h_msize as *const () as usize, &real::_msize),
        ("_aligned_malloc", h_aligned_malloc as *const () as usize, &real::_aligned_malloc),
        ("_aligned_free", h_aligned_free as *const () as usize, &real::_aligned_free),
    ];
    unsafe { patch_iat(hooks) }
}
