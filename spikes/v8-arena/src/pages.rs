//! Where V8's pages go: the Rust half of sarko's v8::PageAllocator (C++ half:
//! shim/arena_page_allocator.cc, installed with `install` before `v8::V8::initialize`).
//!
//! Process-per-tab: the process has one arena slot (`bind`). Every V8 page reservation is
//! carved out of that slot, so it is part of the tab snapshot. The one exception is the
//! Oilpan (cppgc) cage, a 32 GiB process-wide reservation that cannot fit a 4 GiB slot: it
//! goes to the pinned world region at a fixed address, and `world` saves its committed
//! pages with the snapshot.
//!
//! The helpers here are also used by `hooks` for the few V8 reservations that bypass the
//! page allocator (V8's VirtualAddressSpace API).

use crate::arena::{self, slot_of};
use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

pub const NONE: usize = usize::MAX;
/// Fixed home of process-wide V8 reservations that cannot live in a slot (cppgc cage).
pub const PINNED_BASE: usize = 0x2000_0000_0000;
pub const PINNED_SIZE: usize = 64 << 30;
/// Reservations at least this large go to the pinned region instead of the slot.
const PIN_THRESHOLD: usize = arena::SLOT_SIZE / 2;
const GRANULE: usize = 64 * 1024;

static SLOT: AtomicUsize = AtomicUsize::new(NONE);
static PINNED_TOP: AtomicUsize = AtomicUsize::new(PINNED_BASE);
/// Report counters.
/// Net bytes carved by this process (negative in a child that frees the parent's pages).
pub static CARVED_BYTES: AtomicIsize = AtomicIsize::new(0);
pub static CARVED_COUNT: AtomicUsize = AtomicUsize::new(0);
pub static PINNED_BYTES: AtomicUsize = AtomicUsize::new(0);

pub const MEM_COMMIT: u32 = 0x1000;
pub const MEM_RESERVE: u32 = 0x2000;
pub const MEM_DECOMMIT: u32 = 0x4000;
pub const MEM_MAPPED: u32 = 0x40000;
pub const PAGE_NOACCESS: u32 = 0x01;
pub const PAGE_READONLY: u32 = 0x02;
pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_EXECUTE_READ: u32 = 0x20;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;

#[repr(C)]
#[derive(Default)]
pub struct MemInfo {
    pub base: usize,
    pub alloc_base: usize,
    pub alloc_protect: u32,
    pub partition: u16,
    pub region_size: usize,
    pub state: u32,
    pub protect: u32,
    pub kind: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    pub fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    pub fn VirtualQuery(addr: *const c_void, info: *mut MemInfo, len: usize) -> usize;
}

unsafe extern "C" {
    fn sarko_install_page_allocator();
}

/// The slot that receives V8's pages in this process (one tab per process).
pub fn bind(slot: usize) {
    SLOT.store(slot, Ordering::SeqCst);
}

pub fn bound_slot() -> Option<usize> {
    match SLOT.load(Ordering::Relaxed) {
        NONE => None,
        s => Some(s),
    }
}

/// Route V8's platform page allocator and cppgc's process allocator through this module.
/// Call after `v8::V8::initialize_platform`, before `v8::V8::initialize`, inside the arena.
pub fn install() {
    unsafe { sarko_install_page_allocator() }
}

pub fn query(addr: usize) -> MemInfo {
    let mut mi = MemInfo::default();
    unsafe { VirtualQuery(addr as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
    mi
}

/// Copy-on-write views take the WRITECOPY forms of writable protections.
fn view_form(p: u32) -> u32 {
    match p {
        PAGE_READWRITE => 0x08,
        PAGE_EXECUTE_READWRITE => 0x80,
        p => p,
    }
}

/// Apply `f(addr, len, is_view)` to each OS region of `[addr, addr + len)`. A revived
/// arena is many reservations (file views for stored chunks, private memory for the rest),
/// and Win32 commit/decommit calls must not cross reservations.
fn per_region(addr: usize, len: usize, mut f: impl FnMut(usize, usize, bool) -> bool) -> bool {
    let end = addr + len;
    let mut at = addr;
    let mut ok = true;
    while at < end {
        let mi = query(at);
        let hi = (mi.base + mi.region_size).min(end);
        ok &= f(at, hi - at, mi.kind == MEM_MAPPED);
        at = hi;
    }
    ok
}

/// Make `[addr, addr + len)` accessible with `prot` (private memory: commit; view: protect).
pub fn commit(addr: usize, len: usize, prot: u32) -> bool {
    per_region(addr, len, |a, n, view| unsafe {
        if view {
            let mut old = 0;
            VirtualProtect(a as _, n, view_form(prot), &mut old) != 0
        } else {
            !VirtualAlloc(a as _, n, MEM_COMMIT, prot).is_null()
        }
    })
}

/// Decommit `[addr, addr + len)`: inaccessible, and zero when committed again. In a file
/// view the pages cannot be decommitted, so they are zeroed (a private copy) and protected.
pub fn decommit(addr: usize, len: usize) -> bool {
    per_region(addr, len, |a, n, view| unsafe {
        if view {
            let mut old = 0;
            VirtualProtect(a as _, n, 0x08, &mut old);
            std::ptr::write_bytes(a as *mut u8, 0, n);
            VirtualProtect(a as _, n, PAGE_NOACCESS, &mut old) != 0
        } else {
            crate::hooks::real_virtual_free(a, n, MEM_DECOMMIT)
        }
    })
}

fn protect_of(permission: i32) -> Option<u32> {
    // v8::PageAllocator::Permission
    match permission {
        1 => Some(PAGE_READONLY),
        2 => Some(PAGE_READWRITE),
        3 => Some(PAGE_EXECUTE_READWRITE),
        4 => Some(PAGE_EXECUTE_READ),
        _ => None, // kNoAccess, kNoAccessWillJitLater: reserved only
    }
}

/// Carve `len` bytes (aligned) out of the bound slot. Returns 0 if there is no slot.
pub fn carve(len: usize, align: usize) -> usize {
    let Some(slot) = bound_slot() else { return 0 };
    let layout = Layout::from_size_align(len, align.max(GRANULE)).unwrap();
    let p = arena::with_slot(slot, || unsafe { arena::Router.alloc(layout) }) as usize;
    if p != 0 {
        CARVED_BYTES.fetch_add(len as isize, Ordering::Relaxed);
        CARVED_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    p
}

/// Give a carved range back to the arena (it must be accessible again for the free lists).
pub fn uncarve(addr: usize, len: usize) {
    commit(addr, len, PAGE_READWRITE);
    unsafe { arena::Router.dealloc(addr as *mut u8, Layout::from_size_align_unchecked(len, GRANULE)) };
    CARVED_BYTES.fetch_sub(len as isize, Ordering::Relaxed);
}

/// Reserve in the pinned world region (same address in every process of this build).
fn pin(len: usize, align: usize) -> usize {
    let at = PINNED_TOP.load(Ordering::SeqCst).next_multiple_of(align.max(GRANULE));
    if at + len > PINNED_BASE + PINNED_SIZE {
        return 0;
    }
    let p = unsafe { VirtualAlloc(at as _, len, MEM_RESERVE, PAGE_NOACCESS) } as usize;
    if p == at {
        PINNED_TOP.store(at + len, Ordering::SeqCst);
        PINNED_BYTES.fetch_add(len, Ordering::Relaxed);
    }
    p
}

// ---------------------------------------------------------------------------------------
// v8::PageAllocator entry points (called from the C++ shim, on any V8 thread)

#[unsafe(no_mangle)]
extern "C" fn sarko_pages_allocate(_hint: *mut c_void, len: usize, align: usize, permission: i32) -> *mut c_void {
    let p = if len >= PIN_THRESHOLD || bound_slot().is_none() { pin(len, align) } else { carve(len, align) };
    if p == 0 {
        return std::ptr::null_mut();
    }
    match protect_of(permission) {
        Some(prot) => {
            commit(p, len, prot);
        }
        None => {
            if slot_of(p).is_some() {
                decommit(p, len);
            }
        }
    }
    p as _
}

#[unsafe(no_mangle)]
extern "C" fn sarko_pages_free(addr: *mut c_void, len: usize) -> bool {
    let a = addr as usize;
    if slot_of(a).is_some() {
        uncarve(a, len);
        true
    } else {
        // ponytail: pinned reservations are never returned (the cage lives for the process).
        false
    }
}

#[unsafe(no_mangle)]
extern "C" fn sarko_pages_release(addr: *mut c_void, len: usize, new_len: usize) -> bool {
    // Shrinking keeps the arena block; the tail is just decommitted.
    decommit(addr as usize + new_len, len - new_len)
}

#[unsafe(no_mangle)]
extern "C" fn sarko_pages_set_permissions(addr: *mut c_void, len: usize, permission: i32) -> bool {
    match protect_of(permission) {
        Some(prot) => commit(addr as usize, len, prot),
        None => decommit(addr as usize, len), // as V8's own Windows allocator does
    }
}

#[unsafe(no_mangle)]
extern "C" fn sarko_pages_decommit(addr: *mut c_void, len: usize) -> bool {
    decommit(addr as usize, len)
}
