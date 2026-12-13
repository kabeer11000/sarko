//! The import hooks that remain with a prebuilt rusty_v8. Everything else goes through V8's
//! own embedder interfaces (pages.rs: v8::PageAllocator + cppgc::InitializeProcess;
//! world.rs: process state). Each hook is here because V8 has no embedder override for it:
//!
//! 1. C heap: malloc, calloc, realloc, free, _msize, _recalloc, _aligned_malloc,
//!    _aligned_realloc, _aligned_free, _strdup (exe IAT, UCRT; _strdup because UCRT
//!    allocates the copy with its internal malloc, which the IAT entry does not reach). V8 and its libc++ allocate with
//!    malloc/operator new; there is no allocator parameter for V8-internal objects (zones,
//!    Malloced, std containers). A call on a thread that is inside `Arena::enter` allocates
//!    in the arena; frees and reallocs are routed by address.
//!    Needed until: V8 is built from source with an embedder malloc shim.
//! 2. GetProcAddress (exe IAT), for three names V8 resolves at runtime in
//!    base/platform/platform-win32.cc:
//!    - VirtualAlloc2: V8's VirtualAddressSpace API (segmented tables such as the
//!      JSDispatchTable, 512 MiB each) reserves through OS::Allocate, bypassing the
//!      v8::PageAllocator. These reservations are carved out of the slot here.
//!    - MapViewOfFile3: hidden, so VirtualAddressSpace::CanAllocateSubspaces() is false and
//!      V8 uses an emulated subspace on an ordinary reservation (placeholders cannot be
//!      carved out of a slot).
//!    - DiscardVirtualMemory: a no-op inside slots (discard on a copy-on-write view of a
//!      snapshot would fail; keeping the bytes is always allowed).
//!    Needed until: V8 gets a VirtualAddressSpace override (or is built from source).
//! 3. VirtualFree (exe IAT): releases and decommits of the ranges carved for (2), including
//!    inside revived copy-on-write views. Other VirtualFree calls pass through.

use crate::arena::{self, slot_of};
use crate::pages;
use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

pub static MALLOC_IN: AtomicUsize = AtomicUsize::new(0);
pub static MALLOC_OUT: AtomicUsize = AtomicUsize::new(0);
pub static VAS_CARVED: AtomicUsize = AtomicUsize::new(0);

const MEM_RELEASE: u32 = 0x8000;
const MEM_RESET: u32 = 0x80000;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

macro_rules! reals {
    ($($name:ident : $ty:ty),* $(,)?) => {
        #[allow(non_upper_case_globals)]
        mod real { $(pub static $name: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);)* }
        $(#[allow(non_snake_case, dead_code)] fn $name() -> $ty { unsafe { std::mem::transmute::<usize, $ty>(real::$name.load(Ordering::Relaxed)) } })*
    };
}

type FarProc = *mut c_void;
reals! {
    GetProcAddress: unsafe extern "system" fn(*mut c_void, *const u8) -> FarProc,
    VirtualFree: unsafe extern "system" fn(*mut c_void, usize, u32) -> i32,
    malloc: unsafe extern "C" fn(usize) -> *mut c_void,
    calloc: unsafe extern "C" fn(usize, usize) -> *mut c_void,
    realloc: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
    _msize: unsafe extern "C" fn(*mut c_void) -> usize,
    _aligned_malloc: unsafe extern "C" fn(usize, usize) -> *mut c_void,
    _aligned_realloc: unsafe extern "C" fn(*mut c_void, usize, usize) -> *mut c_void,
    _aligned_free: unsafe extern "C" fn(*mut c_void),
    _recalloc: unsafe extern "C" fn(*mut c_void, usize, usize) -> *mut c_void,
    _strdup: unsafe extern "C" fn(*const u8) -> *mut u8,
    DiscardVirtualMemory: unsafe extern "system" fn(*mut c_void, usize) -> u32,
}

/// VirtualFree without our hook (for pages.rs).
pub fn real_virtual_free(addr: usize, len: usize, kind: u32) -> bool {
    unsafe { VirtualFree()(addr as _, len, kind) != 0 }
}

// ---------------------------------------------------------------------------------------
// 1. C heap

fn layout(n: usize, align: usize) -> Layout {
    Layout::from_size_align(n.max(1), align.max(16)).unwrap()
}
fn in_arena(p: *mut c_void) -> bool {
    slot_of(p as usize).is_some()
}

unsafe extern "C" fn h_malloc(n: usize) -> *mut c_void {
    if arena::current_slot().is_some() {
        MALLOC_IN.fetch_add(1, Ordering::Relaxed);
        unsafe { arena::Router.alloc(layout(n, 16)) as _ }
    } else {
        MALLOC_OUT.fetch_add(1, Ordering::Relaxed);
        unsafe { malloc()(n) }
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
    if in_arena(p) { unsafe { arena::Router.dealloc(p as _, layout(1, 16)) } } else { unsafe { free()(p) } }
}
unsafe extern "C" fn h_realloc(p: *mut c_void, n: usize) -> *mut c_void {
    if p.is_null() {
        return unsafe { h_malloc(n) };
    }
    if !in_arena(p) {
        return unsafe { realloc()(p, n) };
    }
    if n == 0 {
        unsafe { h_free(p) };
        return std::ptr::null_mut();
    }
    unsafe { arena::Router.realloc(p as _, layout(1, 16), n) as _ }
}
unsafe extern "C" fn h_recalloc(p: *mut c_void, n: usize, size: usize) -> *mut c_void {
    if !p.is_null() && !in_arena(p) {
        return unsafe { _recalloc()(p, n, size) };
    }
    let total = n.saturating_mul(size);
    let old = unsafe { arena::js_usable_size(p) };
    let q = unsafe { h_realloc(p, total) };
    if !q.is_null() && total > old {
        unsafe { std::ptr::write_bytes((q as *mut u8).add(old), 0, total - old) };
    }
    q
}
unsafe extern "C" fn h_msize(p: *mut c_void) -> usize {
    if in_arena(p) { unsafe { arena::js_usable_size(p) } } else { unsafe { _msize()(p) } }
}
unsafe extern "C" fn h_aligned_malloc(n: usize, align: usize) -> *mut c_void {
    if arena::current_slot().is_some() {
        unsafe { arena::Router.alloc(layout(n, align)) as _ }
    } else {
        unsafe { _aligned_malloc()(n, align) }
    }
}
unsafe extern "C" fn h_aligned_realloc(p: *mut c_void, n: usize, align: usize) -> *mut c_void {
    if p.is_null() {
        return unsafe { h_aligned_malloc(n, align) };
    }
    if in_arena(p) {
        unsafe { arena::Router.realloc(p as _, layout(1, align), n) as _ }
    } else {
        unsafe { _aligned_realloc()(p, n, align) }
    }
}
unsafe extern "C" fn h_aligned_free(p: *mut c_void) {
    if in_arena(p) { unsafe { h_free(p) } } else { unsafe { _aligned_free()(p) } }
}

unsafe extern "C" fn h_strdup(s: *const u8) -> *mut u8 {
    if arena::current_slot().is_none() {
        return unsafe { _strdup()(s) };
    }
    let n = unsafe { std::ffi::CStr::from_ptr(s as _) }.to_bytes_with_nul().len();
    let p = unsafe { h_malloc(n) } as *mut u8;
    if !p.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(s, p, n) };
    }
    p
}

// ---------------------------------------------------------------------------------------
// 2 + 3. VirtualAddressSpace reservations

/// Ranges carved for VirtualAlloc2 reservations: an arena-resident table (arena user word
/// 1), so a revived process can tell them apart from the arena's own reservations.
const TABLE_LEN: usize = 1024;
fn table(slot: usize) -> &'static mut [(usize, usize)] {
    let w = arena::user_word(slot, 1);
    if *w == 0 {
        let bytes = TABLE_LEN * 16;
        let p = arena::with_slot(slot, || unsafe { std::alloc::alloc_zeroed(Layout::from_size_align(bytes, 16).unwrap()) });
        *w = p as usize;
    }
    unsafe { std::slice::from_raw_parts_mut(*w as *mut (usize, usize), TABLE_LEN) }
}

unsafe extern "system" fn h_virtual_alloc2(
    process: *mut c_void,
    addr: *mut c_void,
    size: usize,
    flags: u32,
    prot: u32,
    params: *mut c_void,
    nparams: u32,
) -> *mut c_void {
    let _ = (process, params, nparams); // V8 passes the current process and no parameters
    let a = addr as usize;
    if flags & pages::MEM_RESERVE != 0 && slot_of(a).is_none() {
        if let Some(slot) = pages::bound_slot() {
            let p = pages::carve(size, 64 * 1024);
            if p == 0 {
                return std::ptr::null_mut();
            }
            *table(slot).iter_mut().find(|e| e.0 == 0).expect("VAS range table full") = (p, size);
            VAS_CARVED.fetch_add(size, Ordering::Relaxed);
            if flags & pages::MEM_COMMIT != 0 { pages::commit(p, size, prot) } else { pages::decommit(p, size) };
            return p as _;
        }
    }
    if slot_of(a).is_some() {
        if flags & MEM_RESET != 0 {
            return addr;
        }
        if flags & pages::MEM_COMMIT != 0 {
            return if pages::commit(a, size, prot) { addr } else { std::ptr::null_mut() };
        }
    }
    unsafe { pages::VirtualAlloc(addr, size, flags, prot) }
}

unsafe extern "system" fn h_virtual_free(addr: *mut c_void, size: usize, kind: u32) -> i32 {
    let a = addr as usize;
    if let Some(slot) = slot_of(a) {
        if kind == MEM_RELEASE {
            if let Some(e) = table(slot).iter_mut().find(|e| e.0 == a) {
                let len = std::mem::replace(e, (0, 0)).1;
                pages::uncarve(a, len);
                return 1;
            }
        } else if kind == pages::MEM_DECOMMIT {
            return pages::decommit(a, size) as i32;
        }
    }
    unsafe { VirtualFree()(addr, size, kind) }
}

unsafe extern "system" fn h_discard(addr: *mut c_void, size: usize) -> u32 {
    if slot_of(addr as usize).is_some() {
        return 0; // ERROR_SUCCESS
    }
    unsafe { DiscardVirtualMemory()(addr, size) }
}

unsafe extern "system" fn h_get_proc_address(module: *mut c_void, name: *const u8) -> FarProc {
    let real = unsafe { GetProcAddress()(module, name) };
    if (name as usize) < 0x10000 || real.is_null() {
        return real;
    }
    match unsafe { std::ffi::CStr::from_ptr(name as _) }.to_bytes() {
        b"VirtualAlloc2" => h_virtual_alloc2 as *const () as _,
        b"MapViewOfFile3" => std::ptr::null_mut(),
        b"DiscardVirtualMemory" => {
            real::DiscardVirtualMemory.store(real as usize, Ordering::Relaxed);
            h_discard as *const () as _
        }
        _ => real,
    }
}

// ---------------------------------------------------------------------------------------
// IAT patching of our own exe

unsafe fn patch_iat(hooks: &[(&str, usize, &AtomicUsize)]) -> Vec<String> {
    let mut found = Vec::new();
    unsafe {
        let base = GetModuleHandleW(std::ptr::null()) as usize;
        let rd32 = |off: usize| std::ptr::read_unaligned((base + off) as *const u32) as usize;
        let pe = rd32(0x3c);
        let mut d = base + rd32(pe + 0x90); // data directory 1: imports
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
                        pages::VirtualProtect(slot as _, 8, pages::PAGE_READWRITE, &mut old);
                        real.store(*slot, Ordering::Relaxed);
                        *slot = *hook;
                        pages::VirtualProtect(slot as _, 8, old, &mut old);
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

/// Install all hooks. Must run before V8 initialises (it caches VirtualAlloc2 once), and in
/// a reviving process before the adopted V8 world is used.
pub fn install() -> Vec<String> {
    let hooks: &[(&str, usize, &AtomicUsize)] = &[
        ("GetProcAddress", h_get_proc_address as *const () as usize, &real::GetProcAddress),
        ("VirtualFree", h_virtual_free as *const () as usize, &real::VirtualFree),
        ("malloc", h_malloc as *const () as usize, &real::malloc),
        ("calloc", h_calloc as *const () as usize, &real::calloc),
        ("realloc", h_realloc as *const () as usize, &real::realloc),
        ("free", h_free as *const () as usize, &real::free),
        ("_msize", h_msize as *const () as usize, &real::_msize),
        ("_recalloc", h_recalloc as *const () as usize, &real::_recalloc),
        ("_aligned_malloc", h_aligned_malloc as *const () as usize, &real::_aligned_malloc),
        ("_aligned_realloc", h_aligned_realloc as *const () as usize, &real::_aligned_realloc),
        ("_aligned_free", h_aligned_free as *const () as usize, &real::_aligned_free),
        ("_strdup", h_strdup as *const () as usize, &real::_strdup),
    ];
    unsafe { patch_iat(hooks) }
}
