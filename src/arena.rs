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
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub const BASE: usize = 0x1000_0000_0000;
/// Address space of a tab. SpiderMonkey reserves 2 GiB of it for compiled code, so 4 GiB left a
/// page 1.7 GiB, which large games and long feeds fill.
pub const SLOT_SIZE: usize = 1 << 33;
pub const MAX_SLOTS: usize = 64;
const GRAN: usize = 64 * 1024; // Windows allocation granularity; snapshot chunk size
const COMMIT_CHUNK: usize = 1 << 20;
const MAGIC: u64 = u64::from_le_bytes(*b"SARKOTAB");
// 5: small blocks have no header (size-class runs + a page table); v4 files are rejected.
const VERSION: u32 = 5;
const HDR: usize = 16; // per-allocation header of large blocks: [block_size, offset_from_block_start]
const NONE: usize = usize::MAX;

const CLASSES: [usize; 40] = [
    16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896,
    1024, 1280, 1536, 1792, 2048, 2560, 3072, 3584, 4096, 5120, 6144, 7168, 8192, 10240, 12288,
    14336, 16384, 20480, 24576, 28672, 32768,
];
const MAX_SMALL: usize = 32768;
/// Page-table and protection granularity: Apple arm64 (and iOS) pages are 16 KiB. Snapshots
/// record it in `Header::page_size`.
const PAGE: usize = if cfg!(target_vendor = "apple") { 16384 } else { 4096 };

/// Bytes of the run that blocks of `size` are carved from: the smallest page multiple that
/// holds whole blocks with at most 1/8 of it left over (one page for most classes <= 1 KiB).
const fn run_bytes(size: usize) -> usize {
    let mut n = PAGE;
    while n < size || (n % size) * 8 > n {
        n += PAGE;
    }
    n
}

const RUN: [usize; CLASSES.len()] = {
    let mut r = [0; CLASSES.len()];
    let mut i = 0;
    while i < CLASSES.len() {
        r[i] = run_bytes(CLASSES[i]);
        i += 1;
    }
    r
};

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
    // 4 SpiderMonkey world (js_sm/world.rs), 5 WebGPU/WebGL (src/gpu), 6 snapshot stamp
    // (engine.rs: which session entry the snapshot belongs to).
    user: [usize; 8],
    // v5: per class, the not yet handed out part [run_next, run_end) of its newest run.
    run_next: [usize; CLASSES.len()],
    run_end: [usize; CLASSES.len()],
    // v5: one byte per page of the slot from its base, class + 1 for pages of small-block runs,
    // else 0 (pages past `table_len` are 0). Starts in the rest of the header's page.
    table: usize,
    table_len: usize,
}

// The first 32 bytes are frozen in every snapshot version (magic, version, slot, platform,
// page_size, build_id): a shell reads which engine wrote any snapshot with `peek_writer`
// without that engine's code (tasks/engine-split.md 1.1). Never move these fields.
const _: () = assert!(std::mem::offset_of!(Header, version) == 8 && std::mem::offset_of!(Header, platform) == 16);
const _: () = assert!(std::mem::offset_of!(Header, build_id) == 24 && std::mem::offset_of!(Header, code_addr) == 32);

/// The `build_id` the binary at `path` will have when it runs (its link stamp), without
/// running it; None where the OS has no stamp for it (ipc/engines.rs).
pub fn file_build_id(path: &std::path::Path) -> Option<u64> {
    os::file_stamp(path)
}

/// Who wrote a snapshot, from its frozen header prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Writer {
    pub version: u32,
    pub platform: u32,
    /// `build_id` of the writing engine.
    pub engine: u64,
}

/// The writer of the snapshot at `path`, whatever its version; None if it is no sarko snapshot.
pub fn peek_writer(path: &std::path::Path) -> std::io::Result<Option<Writer>> {
    use std::io::Read;
    let mut b = [0u8; 32];
    std::fs::File::open(path)?.read_exact(&mut b)?;
    let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    if b[0..8] != MAGIC.to_le_bytes() {
        return Ok(None);
    }
    Ok(Some(Writer { version: u32_at(8), platform: u32_at(16), engine: u64::from_le_bytes(b[24..32].try_into().unwrap()) }))
}

const HEADER_SIZE: usize = (std::mem::size_of::<Header>() + 15) & !15;
const _: () = assert!(HEADER_SIZE + 1024 <= PAGE, "the first page table needs room in the header's page");

// ---------------------------------------------------------------------------------------
// Page states (snapshot page table, OS queries): 0 = not committed, else the Win32 PAGE_*
// value, the neutral encoding on every OS (arena_os/<os>.rs translates).

const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_WRITECOPY: u32 = 0x08;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
const PAGE_GUARD: u32 = 0x100;

/// Whether a committed page with this protection can be read.
fn readable(state: u32) -> bool {
    state != 0
        && state & PAGE_GUARD == 0
        && state & (PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
}

// Page calls, snapshot views and audit classification: one file per OS, same functions.
#[cfg(windows)]
#[path = "arena_os/windows.rs"]
mod os;
#[cfg(windows)]
pub use os::all_private; // the SpiderMonkey page hooks (js_sm/hooks/windows.rs)
#[cfg(target_os = "linux")]
#[path = "arena_os/linux.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "arena_os/macos.rs"]
mod os;
/// /proc/self/maps rows (start, end, perms, file-backed, path); engine audits use it too.
#[cfg(target_os = "linux")]
pub use os::maps as proc_maps;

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
#[allow(unused_imports)] // used by the engine crates, not by every crate including this file
pub use shared::{alloc_in, flush_cache, free_in, realloc_in, reserve_in, with_cached_slot};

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
    if !unsafe { os::commit(slot_base(slot) + h.committed, new - h.committed, PAGE_READWRITE) } {
        return false;
    }
    h.committed = new;
    true
}

/// A slot's bump region growing past `LIMIT` bytes raises `HIT`, for an embedder that stops
/// page code before the slot is full (running out aborts the process).
pub mod pressure {
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    pub static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);
    pub static HIT: AtomicBool = AtomicBool::new(false);
}

unsafe fn bump(h: &mut Header, slot: usize, size: usize, align: usize) -> usize {
    let start = round_up(h.top, align);
    if !unsafe { commit_to(h, slot, start + size) } {
        return 0;
    }
    h.top = start + size;
    if h.top > pressure::LIMIT.load(Ordering::Relaxed) {
        pressure::HIT.store(true, Ordering::Relaxed);
    }
    slot_base(slot) + start
}

// Small blocks (<= MAX_SMALL) have no header: they are carved from runs that hold one size
// class, and the page table (`Header::table`) maps each run page to its class, which is all
// free and `usable` need. Large blocks are page multiples with a 16-byte [size, offset] header.

/// The size class serving `size` bytes at `align`: blocks sit at run start + k * class size
/// with run starts page aligned, so a class that is a multiple of `align` keeps them aligned.
fn small_class(size: usize, align: usize) -> Option<usize> {
    if align <= 16 {
        let c = CLASSES.partition_point(|&s| s < size);
        (c < CLASSES.len()).then_some(c)
    } else if align <= PAGE {
        CLASSES.iter().position(|&s| s >= size && s % align == 0)
    } else {
        None
    }
}

/// Class of the small block at `ptr` in `slot`, None for a large block.
unsafe fn class_of(h: &Header, slot: usize, ptr: usize) -> Option<usize> {
    let i = (ptr - slot_base(slot)) / PAGE;
    if i >= h.table_len {
        return None;
    }
    match unsafe { *((h.table + i) as *const u8) } {
        0 => None,
        c => Some(c as usize - 1),
    }
}

/// Mark the pages of a new run as class `c`, growing the page table first if it is too
/// short. False when the slot has no room for a longer table.
unsafe fn mark_run(h: &mut Header, slot: usize, run: usize, len: usize, c: usize) -> bool {
    let first = (run - slot_base(slot)) / PAGE;
    let end = first + len / PAGE;
    if end > h.table_len {
        let want = round_up(end.max(h.table_len * 2), PAGE);
        let (block, size) = unsafe { alloc_large(h, slot, want + HDR) };
        if block == 0 {
            return false;
        }
        let new = block + HDR;
        unsafe {
            *((new - 16) as *mut usize) = size;
            *((new - 8) as *mut usize) = HDR;
            // Recycled large blocks are not zero: the part past the old table must be.
            std::ptr::copy_nonoverlapping(h.table as *const u8, new as *mut u8, h.table_len);
            std::ptr::write_bytes((new + h.table_len) as *mut u8, 0, want - h.table_len);
        }
        let old = h.table;
        h.table = new;
        h.table_len = want;
        // The first table lives in the header's page, not in a block of its own.
        if old != slot_base(slot) + HEADER_SIZE {
            let (ob, os) = unsafe { block_of(old) };
            unsafe { free_large(h, slot, ob, os) };
        }
    }
    unsafe { std::ptr::write_bytes((h.table + first) as *mut u8, c as u8 + 1, end - first) };
    true
}

/// A block of class `c`: from its free list, else the rest of its newest run, else a new run.
unsafe fn alloc_small(h: &mut Header, slot: usize, c: usize) -> usize {
    let size = CLASSES[c];
    let head = h.free[c];
    if head != 0 {
        h.free[c] = unsafe { *(head as *const usize) };
        return head;
    }
    if h.run_next[c] != 0 && h.run_next[c] + size <= h.run_end[c] {
        let b = h.run_next[c];
        h.run_next[c] += size;
        return b;
    }
    let mut len = RUN[c];
    let mut run = unsafe { bump(h, slot, len, PAGE) };
    if run == 0 {
        // Slot full: a run from a free large block (it stays small-class memory for good).
        (run, len) = unsafe { take_large(h, len) };
        if run == 0 {
            return 0;
        }
    }
    if !unsafe { mark_run(h, slot, run, len, c) } {
        return 0; // ponytail: the run leaks; only when the slot cannot hold the table either
    }
    h.run_next[c] = run + size;
    h.run_end[c] = run + len;
    run
}

/// A large block of at least `need` bytes (rounded to pages): (address, size), 0 when full.
unsafe fn alloc_large(h: &mut Header, slot: usize, need: usize) -> (usize, usize) {
    let need = round_up(need, PAGE);
    match unsafe { take_large(h, need) } {
        (0, _) => (unsafe { bump(h, slot, need, PAGE) }, need),
        found => found,
    }
}

/// First fit from the large free list (address-ordered); splits off the remainder.
unsafe fn take_large(h: &mut Header, need: usize) -> (usize, usize) {
    let mut prev: *mut usize = &mut h.large;
    let mut cur = h.large;
    while cur != 0 {
        let (next, size) = unsafe { (*(cur as *const usize), *((cur + 8) as *const usize)) };
        if size >= need {
            // Its pages past the first may be decommitted (`free_large`), and so may the node
            // page of the remainder split off below.
            if !unsafe { os::recommit(cur + PAGE, (need + PAGE).min(size) - PAGE) } {
                return (0, 0);
            }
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
        let total = *((b + 8) as *const usize);
        // Back to the bump region only with every page committed: bumping never recommits.
        if next == 0 && b + total == base + h.top && os::recommit(b + PAGE, total - PAGE) {
            *blink = 0;
            h.top = b - base;
            return;
        }
        // Give back this piece's whole snapshot chunks (and the node page of a free block
        // merged into it): a tab's freed buffers otherwise stay committed until it hibernates.
        // Whole chunks only: they become skipped chunks, revived as reserved gaps that need no
        // call, where pages decommitted inside a stored chunk would split its page-state runs
        // and cost revive a protect call each (+11-30% revive time, measured). Blocks are
        // page aligned; the first page holds the free-list node.
        let lo = round_up(block.max(b + PAGE), GRAN);
        let hi = (block + size + if s > size { PAGE } else { 0 }).min(b + total) & !(GRAN - 1);
        if hi > lo && DECOMMIT.load(Ordering::Relaxed) {
            os::decommit(lo, hi - lo);
        }
    }
}
static DECOMMIT: AtomicBool = AtomicBool::new(true);

/// Whether freed large blocks give their pages back (default on; off for A/B measurements).
/// Set at start-up: the allocator cannot read the environment under its lock.
pub fn set_decommit(on: bool) {
    DECOMMIT.store(on, Ordering::Relaxed);
}

// Allocation statistics (bench SARKO_ARENA_STATS): arena_stats.rs.
#[path = "arena_stats.rs"]
pub mod stats;

unsafe fn arena_alloc(slot: usize, layout: Layout) -> *mut u8 {
    let h = unsafe { header(slot) };
    let size = layout.size().max(1);
    if let Some(c) = small_class(size, layout.align()) {
        let b = unsafe { alloc_small(h, slot, c) };
        if b == 0 {
            return std::ptr::null_mut();
        }
        h.live += CLASSES[c];
        stats::on_alloc(slot, b, CLASSES[c], false);
        return b as *mut u8;
    }
    let align = layout.align().max(16);
    let (block, bsize) = unsafe { alloc_large(h, slot, size + HDR + (align - 16)) };
    if block == 0 {
        return std::ptr::null_mut();
    }
    let user = round_up(block + HDR, align);
    unsafe {
        *((user - 16) as *mut usize) = bsize;
        *((user - 8) as *mut usize) = user - block;
    }
    h.live += bsize;
    stats::on_alloc(slot, user, bsize, true);
    user as *mut u8
}

/// (block start, block size) of a large block's user pointer.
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
    if let Some(c) = unsafe { class_of(h, slot, p) } {
        h.live -= CLASSES[c];
        stats::on_free(slot, p, CLASSES[c], false);
        unsafe { *(p as *mut usize) = h.free[c] };
        h.free[c] = p;
        return;
    }
    let (block, size) = unsafe { block_of(p) };
    h.live -= size;
    stats::on_free(slot, p, size, true);
    unsafe { free_large(h, slot, block, size) };
}

/// Bytes usable at `ptr` (an arena allocation).
unsafe fn usable(ptr: *const u8) -> usize {
    let p = ptr as usize;
    let Some(slot) = slot_of(p) else { return 0 };
    let h = unsafe { header(slot) };
    match unsafe { class_of(h, slot, p) } {
        Some(c) => CLASSES[c],
        None => {
            let (block, size) = unsafe { block_of(p) };
            size - (p - block)
        }
    }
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

/// A system-heap request, repeated while the system is briefly out of commit (`os::stall`).
fn system_alloc(mut ask: impl FnMut() -> *mut u8) -> *mut u8 {
    let mut p = ask();
    if p.is_null() {
        os::stall(|| {
            p = ask();
            !p.is_null()
        });
    }
    p
}

unsafe impl GlobalAlloc for Router {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let slot = current();
        let p = match slot {
            NONE => unsafe { system_alloc(|| System.alloc(layout)) },
            slot => unsafe { shared::router_alloc(slot, layout) },
        };
        if p.is_null() {
            stats::failed((slot != NONE).then_some(slot), layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(slot) = slot_of(ptr as usize) {
            unsafe { shared::router_free(slot, ptr, layout) }
        } else {
            unsafe { System.dealloc(ptr, layout) }
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Memory stays where it was born: a system Vec grown inside an arena scope stays
        // on the system heap. Page code must build its data inside the scope.
        let slot = slot_of(ptr as usize);
        let p = match slot {
            Some(slot) => shared::locked(slot, || unsafe { arena_realloc(ptr, layout.align(), new_size) }),
            // A failed realloc leaves the old block as it was, so it can be asked again.
            None => unsafe { system_alloc(|| System.realloc(ptr, layout, new_size)) },
        };
        if p.is_null() {
            stats::failed(slot, new_size);
        }
        p
    }
}

/// Waits until no background thread works in the arena of a slot; called before it is
/// snapshotted, reset or unmapped. Engines with worker threads (js_sm: SpiderMonkey's helper
/// tasks) register it once at start. A process static holding a function in the exe image.
static QUIESCE: std::sync::OnceLock<fn(usize)> = std::sync::OnceLock::new();

#[allow(dead_code)] // used by the engine crates, not by every crate including this file
pub fn set_quiesce(f: fn(usize)) {
    let _ = QUIESCE.set(f);
}

fn quiesce(slot: usize) {
    if let Some(f) = QUIESCE.get() {
        f(slot);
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
// C allocator hook (SpiderMonkey's _msize, js_sm/hooks.rs)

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
    View { file: Option<File>, view: os::View, snap: snapshot::Mapped },
}

/// A mapped, live arena. Dropping it discards the contents and frees the slot.
pub struct Arena {
    claim: Option<Claim>,
    backing: Backing,
}

/// A slot whose contents are on disk.
pub struct Hibernated {
    claim: Claim,
    /// The snapshot as the hibernate left it, still open (see `snapshot::Kept`).
    kept: Option<snapshot::Kept>,
    /// (user word, value) the file must hold for the revive (`deferred`: not read yet).
    want: Option<(usize, usize)>,
}

/// Identifies the exact binary: snapshots contain raw code pointers, so they only make
/// sense for the build that wrote them (also keys the on-disk script cache, js_sm/stencil.rs).
/// The image's link stamp where the OS has one, so a copied or re-downloaded identical exe
/// keeps its snapshots (tasks/engine-split.md 1.1); else the file's size and mtime.
pub fn build_id() -> u64 {
    use std::hash::{Hash, Hasher};
    static ID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        if let Some(stamp) = os::image_stamp() {
            return stamp;
        }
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

/// Whether `Arena::create` still has a slot to give out (every live and hibernated tab keeps one).
pub fn slot_free() -> bool {
    CLAIMED.iter().any(|c| !c.load(Ordering::Acquire))
}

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
        let base = slot_base(claim.0);
        // Safety: the claim makes this slot's address range ours; reserve fails if anything
        // else is mapped there.
        if !unsafe { os::reserve(base, SLOT_SIZE) } {
            return Err(io::Error::other(format!("cannot reserve arena slot {} at {base:#x}: {}", claim.0, io::Error::last_os_error())));
        }
        if !unsafe { os::commit(base, COMMIT_CHUNK, PAGE_READWRITE) } {
            let e = io::Error::last_os_error();
            unsafe { os::release(base, SLOT_SIZE) };
            return Err(e);
        }
        let h = unsafe { header(claim.0) };
        // Committed memory is zeroed, so only non-zero fields need setting.
        h.magic = MAGIC;
        h.version = VERSION;
        h.slot = claim.0 as u32;
        // The rest of the header's page holds the first page table (13 MiB of slot coverage).
        h.table = base + HEADER_SIZE;
        h.table_len = PAGE - HEADER_SIZE;
        h.top = PAGE;
        h.committed = COMMIT_CHUNK;
        Ok(Arena { claim: Some(claim), backing: Backing::Fresh })
    }

    pub fn slot(&self) -> usize {
        self.claim.as_ref().unwrap().0
    }

    /// Run `f` with all allocations of this thread going into the arena.
    pub fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
        // The browser's window thread must never wait for, or run in, a tab.
        debug_assert!(std::thread::current().name() != Some("sarko-ui"), "arena entered on the UI thread");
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
        // Safety: the query only reads the address-space layout.
        let uncommitted: usize = outside(|| unsafe { os::query_pages(base, top) }.iter().filter(|r| r.2 == 0).map(|r| r.1).sum());
        top - uncommitted
    }

    /// Allocator bytes: (live, free in small-class lists, free large blocks). `used()` minus
    /// these is page-granular memory an engine took through `reserve`/commit hooks plus headers
    /// (bench SARKO_ARENA_STATS). Walks the free lists: diagnostics only.
    pub fn alloc_stats(&self) -> (usize, usize, usize) {
        shared::locked(self.slot(), || {
            // Safety: the slot is mapped while `self` lives and its lock is held; free lists
            // link blocks inside the slot ([next] for small, [next, size] for large).
            unsafe {
                let h = header(self.slot());
                let mut small = 0;
                for (c, &size) in CLASSES.iter().enumerate() {
                    let mut b = h.free[c];
                    while b != 0 {
                        small += size;
                        b = *(b as *const usize);
                    }
                    small += h.run_end[c] - h.run_next[c];
                }
                let (mut large, mut b) = (0, h.large);
                while b != 0 {
                    large += *((b + 8) as *const usize);
                    b = *(b as *const usize);
                }
                (h.live, small, large)
            }
        })
    }

    /// Live allocations per size class (arena_stats.rs; zero unless enabled).
    pub fn class_counts(&self) -> Vec<(usize, usize)> {
        stats::class_counts(self.slot())
    }

    /// This arena's live large blocks as profiler sample lines (arena_stats.rs).
    pub fn large_samples(&self) -> String {
        let base = slot_base(self.slot());
        stats::large_samples(base, base + SLOT_SIZE)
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

    fn unmap(&mut self) {
        quiesce(self.slot());
        assert_eq!(shared::held(self.slot()), 0, "a thread still caches blocks of this arena");
        drop(unmap_backing(self.slot(), std::mem::replace(&mut self.backing, Backing::Gone)));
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
/// A loaded module as snapshots record it (arena_rebase.rs).
#[derive(Clone, Debug)]
struct Module {
    name: String, // lowercase file name
    base: usize,
    size: usize,
    stamp: u32, // PE TimeDateStamp (version check)
}

/// [start, end) of our exe image as loaded.
pub fn image() -> (usize, usize) {
    os::image()
}

/// (words, microseconds, modules of another version) of the last rebase at revive
/// (arena_rebase.rs).
#[allow(unused_imports)]
pub use snapshot::rebase::LAST as REBASE_STATS;
/// Read the loaded module list ahead of the first revive (arena_rebase.rs).
#[allow(unused_imports)]
pub use snapshot::rebase::warm as warm_modules;
/// Keep export lists of loaded DLL versions for revives after Windows Update (arena_rebase.rs).
#[allow(unused_imports)]
pub use snapshot::rebase::record_exports;
#[allow(unused_imports)] // used by the engine crates, not by every crate including this file
pub use snapshot::verify_all;
// Releasing hibernated memory on a background thread (arena_release.rs).
#[path = "arena_release.rs"]
mod release;
#[allow(unused_imports)] // used by the engine crates, not by every crate including this file
pub use release::FILE_US as SNAPSHOT_FILE_US;
use release::{closed, releasing, unmap_backing, unmapped, wait_released};

#[cfg(test)]
#[path = "arena_tests.rs"]
mod tests;
