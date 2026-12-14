//! Route SpiderMonkey's memory into the tab's arena without patching it (prebuilt mozjs).
//! - C heap: the prebuilt library is built with --disable-jemalloc, so js_malloc is UCRT
//!   malloc through the exe's import table. Those IAT entries are redirected: a call on a
//!   thread that is inside an arena (`arena::current_slot`) allocates there; frees go by
//!   address. Other C code of the exe (zlib, glue) follows the same rule.
//! - Pages: gc/Memory.cpp (GC chunks) and jit/ProcessExecutableMemory.cpp (the 2 GiB JIT code
//!   pool reserved in JS_Init) call VirtualAlloc/VirtualFree through the IAT. Every
//!   reservation made by a thread inside an arena is carved from that slot with
//!   `arena::reserve_in` (the arena calls KernelBase directly, so its own page calls bypass
//!   these hooks). Inside a revived snapshot, pages are copy-on-write file views: committing
//!   is a protect to the WRITECOPY forms and decommitting is zero + no-access.

use crate::arena::{self, slot_of};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

/// MaxCodeBytesPerProcess (2044 MiB on 64-bit) plus one page for the unwind record.
pub const EXEC_SIZE: usize = 2044 * 1024 * 1024 + 4096;
const CHUNK: usize = 1 << 20; // js::gc::ChunkSize
/// GC chunks are carved from 16 MiB batches so 1 MiB alignment wastes no address space.
const BATCH: usize = 16 << 20;
const TABLE_LEN: usize = 4096;

/// Set while a revived tab's world re-runs JS_Init: the pool already exists in the slot.
pub static REVIVE_POOL: AtomicUsize = AtomicUsize::new(0);
/// The JIT pool reserved by the last JS_Init.
pub static LAST_POOL: AtomicUsize = AtomicUsize::new(0);

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
const MEM_RESET: u32 = 0x80000;
const MEM_MAPPED: u32 = 0x40000;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READWRITE: u32 = 0x04;

/// Page bookkeeping of one slot, stored in the tab's arena (part of `world::SmTab`).
pub struct Pages {
    /// Carved reservations: (addr, len, live). Released entries are reused by size.
    table: [(usize, usize, bool); TABLE_LEN],
    /// Unused part [cur, end) of the current chunk batch.
    batch: (usize, usize),
}

impl Pages {
    pub fn new_boxed() -> Box<Pages> {
        // Safety: all-zero is a valid Pages (empty table, empty batch); avoids a 96 KB stack value.
        unsafe { Box::new_zeroed().assume_init() }
    }
}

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
        // Safety (all): each slot holds the original IAT entry of that exact signature.
        $(#[allow(non_snake_case)] fn $name() -> $ty { unsafe { std::mem::transmute::<usize, $ty>(real::$name.load(Ordering::Relaxed)) } })*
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
    exit: unsafe extern "C" fn(i32) -> !,
}

/// CRT `exit` (also reached when main returns): end the process without atexit handlers and
/// static destructors. SpiderMonkey's destructors would run on whichever tab's world is live,
/// whose arena may be gone (hibernated). Rust has flushed stdout before calling exit.
unsafe extern "C" fn h_exit(code: i32) -> ! {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn TerminateProcess(p: isize, code: u32) -> i32;
    }
    unsafe { TerminateProcess(-1, code as u32) };
    unsafe { exit()(code) }
}

// ---------------------------------------------------------------------------------------
// C heap

unsafe extern "C" fn h_malloc(n: usize) -> *mut c_void {
    match arena::current_slot() {
        // Safety: the current slot of this thread is mapped.
        Some(s) => unsafe { arena::alloc_in(s, n, 16) as _ },
        None => unsafe { malloc()(n) },
    }
}
unsafe extern "C" fn h_calloc(n: usize, size: usize) -> *mut c_void {
    let Some(total) = n.checked_mul(size) else { return std::ptr::null_mut() };
    if arena::current_slot().is_none() {
        return unsafe { calloc()(n, size) };
    }
    let p = unsafe { h_malloc(total) };
    if !p.is_null() {
        unsafe { std::ptr::write_bytes(p as *mut u8, 0, total) };
    }
    p
}
unsafe extern "C" fn h_free(p: *mut c_void) {
    if slot_of(p as usize).is_some() { unsafe { arena::free_in(p as _) } } else { unsafe { free()(p) } }
}
unsafe extern "C" fn h_realloc(p: *mut c_void, n: usize) -> *mut c_void {
    if p.is_null() {
        return unsafe { h_malloc(n) };
    }
    if slot_of(p as usize).is_none() {
        return unsafe { realloc()(p, n) };
    }
    if n == 0 {
        unsafe { arena::free_in(p as _) };
        return std::ptr::null_mut();
    }
    unsafe { arena::realloc_in(p as _, 16, n) as _ }
}
unsafe extern "C" fn h_msize(p: *mut c_void) -> usize {
    if slot_of(p as usize).is_some() { unsafe { arena::js_usable_size(p as _) } } else { unsafe { _msize()(p) } }
}
unsafe extern "C" fn h_aligned_malloc(n: usize, align: usize) -> *mut c_void {
    match arena::current_slot() {
        Some(s) => unsafe { arena::alloc_in(s, n, align) as _ },
        None => unsafe { _aligned_malloc()(n, align) },
    }
}
unsafe extern "C" fn h_aligned_free(p: *mut c_void) {
    if slot_of(p as usize).is_some() { unsafe { arena::free_in(p as _) } } else { unsafe { _aligned_free()(p) } }
}

// ---------------------------------------------------------------------------------------
// Pages

/// Serialises `Pages` updates: the page thread and the helper worker both carve and release.
static PAGES_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn pages(slot: usize) -> Option<&'static mut Pages> {
    super::world::tab(slot).map(|t| &mut *t.pages)
}

/// (region base, region end, is a file view) for each VirtualQuery region in [a, a + len).
fn regions(a: usize, len: usize, mut f: impl FnMut(usize, usize, bool)) {
    let mut at = a;
    while at < a + len {
        let mut mi = [0usize; 6];
        // Safety: VirtualQuery only reads the address-space layout.
        if unsafe { VirtualQuery(at as _, &mut mi, 48) } == 0 {
            return;
        }
        let end = (mi[0] + mi[3]).min(a + len);
        f(at, end, mi[5] as u32 == MEM_MAPPED); // MEMORY_BASIC_INFORMATION.Type
        at = end;
    }
}

/// Copy-on-write views take the WRITECOPY forms of writable protections.
fn cow(p: u32) -> u32 {
    match p {
        0x04 => 0x08,
        0x40 => 0x80,
        p => p,
    }
}

unsafe fn commit(a: usize, len: usize, prot: u32) -> bool {
    let mut ok = true;
    regions(a, len, |lo, hi, view| {
        let mut old = 0;
        // Safety: [lo, hi) is inside a reservation carved for the caller.
        ok &= unsafe {
            if view {
                // Pages decommitted inside a view are no-access (see `decommit`): zero them now,
                // when they are reused, not at decommit time (which would dirty every page).
                let mut mi = [0usize; 6];
                VirtualQuery(lo as _, &mut mi, 48);
                let was_decommitted = (mi[4] >> 32) as u32 == PAGE_NOACCESS;
                let ok = VirtualProtect(lo as _, hi - lo, cow(prot), &mut old) != 0;
                if ok && was_decommitted {
                    if prot & 0xCC == 0 {
                        // Not writable: zero through a temporary writable mapping state.
                        VirtualProtect(lo as _, hi - lo, cow(PAGE_READWRITE), &mut old);
                        std::ptr::write_bytes(lo as *mut u8, 0, hi - lo);
                        VirtualProtect(lo as _, hi - lo, cow(prot), &mut old);
                    } else {
                        std::ptr::write_bytes(lo as *mut u8, 0, hi - lo);
                    }
                }
                ok
            } else {
                !VirtualAlloc()(lo as _, hi - lo, MEM_COMMIT, prot).is_null()
            }
        };
    });
    ok
}

unsafe fn decommit(a: usize, len: usize) {
    regions(a, len, |lo, hi, view| {
        let mut old = 0;
        // Safety: as in `commit`. Decommitted pages must read as zero when recommitted (`commit`).
        unsafe {
            if view {
                // ponytail: the pages stay in the copy-on-write view (no-access, contents kept
                // until reuse zeroes them); only discarding the view would free them.
                VirtualProtect(lo as _, hi - lo, PAGE_NOACCESS, &mut old);
            } else {
                VirtualFree()(lo as _, hi - lo, MEM_DECOMMIT);
            }
        }
    });
}

/// A new reservation of `size` bytes in `slot`: a released one of the same size, else a
/// chunk from the batch, else fresh reserved space.
fn carve(slot: usize, size: usize) -> usize {
    let _g = PAGES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = pages(slot) else { return arena::reserve_in(slot, size, if size >= CHUNK { CHUNK } else { 0 }) };
    if let Some(e) = p.table.iter_mut().find(|e| e.0 != 0 && !e.2 && e.1 == size) {
        e.2 = true;
        return e.0;
    }
    let addr = if size == CHUNK {
        if p.batch.0 == p.batch.1 {
            let b = arena::reserve_in(slot, BATCH, CHUNK);
            p.batch = (b, if b == 0 { 0 } else { b + BATCH });
        }
        let a = p.batch.0;
        if a != 0 {
            p.batch.0 += CHUNK;
        }
        a
    } else {
        arena::reserve_in(slot, size, if size >= CHUNK { CHUNK } else { 0 })
    };
    if addr != 0 {
        // ponytail: linear table; 4096 live reservations (4 GiB of chunks) per tab. A full
        // table only means the range cannot be recycled after release.
        if let Some(e) = p.table.iter_mut().find(|e| e.0 == 0) {
            *e = (addr, size, true);
        }
    }
    addr
}

unsafe extern "system" fn h_virtual_alloc(addr: *mut c_void, size: usize, flags: u32, prot: u32) -> *mut c_void {
    let a = addr as usize;
    if flags & MEM_RESERVE != 0 && size == EXEC_SIZE {
        // The JIT code pool: per tab, inside its slot. A revived tab's pool is already there.
        let pool = match REVIVE_POOL.load(Ordering::Relaxed) {
            0 => arena::current_slot().map_or(0, |s| arena::reserve_in(s, size, 0)),
            p => p,
        };
        if pool != 0 {
            LAST_POOL.store(pool, Ordering::Relaxed);
            return pool as _;
        }
    }
    if flags & MEM_RESERVE != 0 {
        // SpiderMonkey's GC passes random address hints; whatever the hint, a reservation by a
        // thread inside an arena is carved from that arena.
        let Some(slot) = arena::current_slot() else { return unsafe { VirtualAlloc()(addr, size, flags, prot) } };
        let p = carve(slot, size);
        if p == 0 || (flags & MEM_COMMIT != 0 && !unsafe { commit(p, size, prot) }) {
            return std::ptr::null_mut();
        }
        return p as _;
    }
    if slot_of(a).is_some() {
        if flags & MEM_RESET != 0 {
            return addr;
        }
        if flags & MEM_COMMIT != 0 {
            return if unsafe { commit(a, size, prot) } { addr } else { std::ptr::null_mut() };
        }
    }
    unsafe { VirtualAlloc()(addr, size, flags, prot) }
}

unsafe extern "system" fn h_virtual_free(addr: *mut c_void, size: usize, kind: u32) -> i32 {
    let a = addr as usize;
    let Some(slot) = slot_of(a) else { return unsafe { VirtualFree()(addr, size, kind) } };
    match kind {
        MEM_RELEASE => {
            let _g = PAGES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let hit = pages(slot).and_then(|p| p.table.iter_mut().find(|e| e.0 == a && e.2)).map(|e| {
                e.2 = false;
                e.1
            });
            // Released space stays carved (reserved, decommitted) for reuse by size.
            if let Some(len) = hit {
                unsafe { decommit(a, len) };
            }
            1
        }
        MEM_DECOMMIT => {
            unsafe { decommit(a, size) };
            1
        }
        _ => unsafe { VirtualFree()(addr, size, kind) },
    }
}

// ---------------------------------------------------------------------------------------
// IAT patching of our own exe

unsafe fn patch_iat(hooks: &[(&str, usize, &AtomicUsize)]) -> Vec<String> {
    let mut found = Vec::new();
    // Safety: walks the import descriptors of our own image and swaps IAT slots (made
    // writable for the store). Runs before any SpiderMonkey call, on one thread.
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

/// Install all hooks (once per process, before the first JS_Init). Returns the patched names.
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
        ("exit", h_exit as *const () as usize, &real::exit),
    ];
    // Safety: see patch_iat.
    unsafe { patch_iat(hooks) }
}
