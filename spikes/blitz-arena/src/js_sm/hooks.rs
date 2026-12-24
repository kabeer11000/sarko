//! Route SpiderMonkey's memory into the tab's arena without patching it (prebuilt mozjs).
//! - C heap: the prebuilt library is built with --disable-jemalloc, so js_malloc is the C
//!   runtime's malloc. Calls from our exe are redirected: a call on a thread that is inside an
//!   arena (`arena::current_slot`) allocates there; frees go by address. Other C code of the
//!   exe (zlib, glue) follows the same rule.
//! - Pages: gc/Memory.cpp (GC chunks) and jit/ProcessExecutableMemory.cpp (the 2 GiB JIT code
//!   pool reserved in JS_Init) reserve address space from the OS. Every reservation made by a
//!   thread inside an arena is carved from that slot with `arena::reserve_in` (the arena's own
//!   page calls bypass these hooks).
//!
//! The redirection is per OS: windows.rs patches the exe's import table (malloc,
//! VirtualAlloc, ...), linux.rs is the target of the linker's `--wrap` for the same functions
//! (malloc, mmap, ...; spikes/blitz-arena/build.rs).

use crate::arena::{self, slot_of};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(windows)]
#[path = "hooks/windows.rs"]
mod os;
#[cfg(target_os = "linux")]
#[path = "hooks/linux.rs"]
mod os;

pub use os::{install, EXEC_SIZE};

const CHUNK: usize = 1 << 20; // js::gc::ChunkSize
/// GC chunks are carved from 16 MiB batches so 1 MiB alignment wastes no address space.
const BATCH: usize = 16 << 20;
const TABLE_LEN: usize = 4096;

/// Set while a revived tab's world re-runs JS_Init: the pool already exists in the slot.
pub static REVIVE_POOL: AtomicUsize = AtomicUsize::new(0);
/// The JIT pool reserved by the last JS_Init.
pub static LAST_POOL: AtomicUsize = AtomicUsize::new(0);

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

// ---------------------------------------------------------------------------------------
// C heap (the OS layer supplies the real allocator as `os::real_*`)

unsafe fn h_malloc(n: usize) -> *mut c_void {
    match arena::current_slot() {
        // Safety: the current slot of this thread is mapped.
        Some(s) => unsafe { arena::alloc_in(s, n, 16) as _ },
        None => unsafe { os::real_malloc(n) },
    }
}
unsafe fn h_calloc(n: usize, size: usize) -> *mut c_void {
    let Some(total) = n.checked_mul(size) else { return std::ptr::null_mut() };
    if arena::current_slot().is_none() {
        return unsafe { os::real_calloc(n, size) };
    }
    let p = unsafe { h_malloc(total) };
    if !p.is_null() {
        unsafe { std::ptr::write_bytes(p as *mut u8, 0, total) };
    }
    p
}
unsafe fn h_free(p: *mut c_void) {
    if slot_of(p as usize).is_some() { unsafe { arena::free_in(p as _) } } else { unsafe { os::real_free(p) } }
}
unsafe fn h_realloc(p: *mut c_void, n: usize) -> *mut c_void {
    if p.is_null() {
        return unsafe { h_malloc(n) };
    }
    if slot_of(p as usize).is_none() {
        return unsafe { os::real_realloc(p, n) };
    }
    if n == 0 {
        unsafe { arena::free_in(p as _) };
        return std::ptr::null_mut();
    }
    unsafe { arena::realloc_in(p as _, 16, n) as _ }
}
unsafe fn h_msize(p: *mut c_void) -> usize {
    if slot_of(p as usize).is_some() { unsafe { arena::js_usable_size(p as _) } } else { unsafe { os::real_msize(p) } }
}
/// An aligned block in the current slot, or None when this thread is outside arenas.
unsafe fn arena_aligned(n: usize, align: usize) -> Option<*mut c_void> {
    // Safety: the current slot of this thread is mapped.
    arena::current_slot().map(|s| unsafe { arena::alloc_in(s, n, align) as *mut c_void })
}

// ---------------------------------------------------------------------------------------
// Pages

/// Serialises `Pages` updates: the page thread and the helper worker both carve and release.
static PAGES_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn pages(slot: usize) -> Option<&'static mut Pages> {
    super::world::tab(slot).map(|t| &mut *t.pages)
}

/// The JIT code pool for this JS_Init: a revived tab's existing pool, else a new one in the
/// current slot; 0 when neither applies (the call goes to the OS).
fn pool(size: usize) -> usize {
    let pool = match REVIVE_POOL.load(Ordering::Relaxed) {
        0 => arena::current_slot().map_or(0, |s| arena::reserve_in(s, size, 0)),
        p => p,
    };
    if pool != 0 {
        LAST_POOL.store(pool, Ordering::Relaxed);
    }
    pool
}

/// The live page reservations of `slot` as (address, size): memory diagnostics (bench).
pub fn spans(slot: usize) -> Vec<(usize, usize)> {
    let _g = PAGES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    pages(slot).map_or_else(Vec::new, |p| p.table.iter().filter(|e| e.0 != 0 && e.2).map(|e| (e.0, e.1)).collect())
}

/// A new reservation of `size` bytes in `slot`: a released one of the same size, else a
/// chunk from the batch, else fresh reserved space. Its pages are reserved, not committed.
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

/// Mark the reservation at `a` in `slot` released and `decommit(len)` it, under the lock (so
/// no other thread re-carves it first). False if `a` is not a live carved reservation.
/// Released space stays carved (reserved, decommitted) for reuse by size.
fn release(slot: usize, a: usize, decommit: impl FnOnce(usize)) -> bool {
    let _g = PAGES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hit = pages(slot).and_then(|p| p.table.iter_mut().find(|e| e.0 == a && e.2)).map(|e| {
        e.2 = false;
        e.1
    });
    hit.map(decommit).is_some()
}
