//! Linux half of hooks.rs. No import table to patch: the link wraps the functions instead
//! (`-Wl,--wrap=<name>`, spikes/blitz-arena/build.rs), so every reference from an object of
//! our link (mozjs, jsglue, Rust std, other C) reaches `__wrap_<name>` and `__real_<name>` is
//! the libc function. Calls made inside shared libraries (libc's own strdup, libstdc++) are not
//! wrapped; operator new/delete are defined here so mozjs's C++ allocations take the hooks.
//! The arena's own page calls are raw system calls (src/arena_os/linux.rs) and bypass the wrap.
//!
//! Pages, per SpiderMonkey's POSIX paths (gc/Memory.cpp, jit/ProcessExecutableMemory.cpp):
//! - reserve = mmap(hint, anonymous, no MAP_FIXED): carved from the slot (the hint is ignored,
//!   as on Windows); GC chunks are mapped read-write (committed) at once, the JIT pool PROT_NONE.
//! - JIT commit/decommit = mmap(MAP_FIXED, anonymous) inside the pool: passed through (the
//!   range is ours, and fresh anonymous pages are what SpiderMonkey asked for).
//! - GC decommit = madvise(MADV_DONTNEED): passed through. On a revived copy-on-write view it
//!   brings back the file bytes instead of zeros; the GC never relies on decommitted contents
//!   (MEM_RESET on Windows and MADV_FREE on macOS keep them too).
//! - release = munmap: the range stays carved, decommitted (fresh PROT_NONE anonymous pages,
//!   which also drops copy-on-write view pages), for reuse by size.

use super::{arena_aligned, carve, h_calloc, h_free, h_malloc, h_msize, h_realloc, pool, release};
use crate::arena::{self, slot_of};
use libc::{c_int, c_void, off_t};

/// MaxCodeBytesPerProcess on 64-bit (no unwind page on Linux).
pub const EXEC_SIZE: usize = 2044 * 1024 * 1024;

unsafe extern "C" {
    fn __real_malloc(n: usize) -> *mut c_void;
    fn __real_calloc(n: usize, size: usize) -> *mut c_void;
    fn __real_realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn __real_free(p: *mut c_void);
    fn __real_malloc_usable_size(p: *mut c_void) -> usize;
    fn __real_memalign(align: usize, n: usize) -> *mut c_void;
    fn __real_posix_memalign(out: *mut *mut c_void, align: usize, n: usize) -> c_int;
    fn __real_aligned_alloc(align: usize, n: usize) -> *mut c_void;
    fn __real_mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: off_t) -> *mut c_void;
    fn __real_munmap(addr: *mut c_void, len: usize) -> c_int;
}

pub(super) unsafe fn real_malloc(n: usize) -> *mut c_void {
    unsafe { __real_malloc(n) }
}
pub(super) unsafe fn real_calloc(n: usize, size: usize) -> *mut c_void {
    unsafe { __real_calloc(n, size) }
}
pub(super) unsafe fn real_free(p: *mut c_void) {
    unsafe { __real_free(p) }
}
pub(super) unsafe fn real_realloc(p: *mut c_void, n: usize) -> *mut c_void {
    unsafe { __real_realloc(p, n) }
}
pub(super) unsafe fn real_msize(p: *mut c_void) -> usize {
    unsafe { __real_malloc_usable_size(p) }
}

/// Nothing to install: the link did it (build.rs). Names the hooked functions, as on Windows.
pub fn install() -> Vec<String> {
    ["malloc", "mmap"].map(String::from).to_vec()
}

// ---------------------------------------------------------------------------------------
// C heap

#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_malloc(n: usize) -> *mut c_void {
    unsafe { h_malloc(n) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_calloc(n: usize, size: usize) -> *mut c_void {
    unsafe { h_calloc(n, size) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_realloc(p: *mut c_void, n: usize) -> *mut c_void {
    unsafe { h_realloc(p, n) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_free(p: *mut c_void) {
    unsafe { h_free(p) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_malloc_usable_size(p: *mut c_void) -> usize {
    unsafe { h_msize(p) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_memalign(align: usize, n: usize) -> *mut c_void {
    unsafe { arena_aligned(n, align).unwrap_or_else(|| __real_memalign(align, n)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_aligned_alloc(align: usize, n: usize) -> *mut c_void {
    unsafe { arena_aligned(n, align).unwrap_or_else(|| __real_aligned_alloc(align, n)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_posix_memalign(out: *mut *mut c_void, align: usize, n: usize) -> c_int {
    // Safety: `out` is the caller's result slot.
    unsafe {
        match arena_aligned(n, align) {
            Some(p) if p.is_null() => libc::ENOMEM,
            Some(p) => {
                *out = p;
                0
            }
            None => __real_posix_memalign(out, align, n),
        }
    }
}
/// libc's own strdup allocates with the unwrapped malloc: copy through the hooks instead.
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_strdup(s: *const libc::c_char) -> *mut libc::c_char {
    unsafe { __wrap_strndup(s, usize::MAX) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_strndup(s: *const libc::c_char, max: usize) -> *mut libc::c_char {
    // Safety: `s` is a C string (strnlen stops at `max`).
    unsafe {
        let n = libc::strnlen(s, max);
        let p = h_malloc(n + 1) as *mut libc::c_char;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(s, p, n);
            *p.add(n) = 0;
        }
        p
    }
}

/// C++ operator new/delete of our link (mozjs is built -fno-exceptions: allocation failure
/// aborts, as mozalloc's infallible new does). Defined here, these win over libstdc++'s.
mod cxx {
    use super::*;
    fn new(n: usize) -> *mut c_void {
        // Safety: plain allocation.
        let p = unsafe { h_malloc(n.max(1)) };
        if p.is_null() {
            std::process::abort();
        }
        p
    }
    #[unsafe(no_mangle)]
    extern "C" fn _Znwm(n: usize) -> *mut c_void {
        new(n)
    }
    #[unsafe(no_mangle)]
    extern "C" fn _Znam(n: usize) -> *mut c_void {
        new(n)
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn _ZnwmRKSt9nothrow_t(n: usize, _: *const c_void) -> *mut c_void {
        unsafe { h_malloc(n.max(1)) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn _ZnamRKSt9nothrow_t(n: usize, _: *const c_void) -> *mut c_void {
        unsafe { h_malloc(n.max(1)) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn _ZdlPv(p: *mut c_void) {
        unsafe { h_free(p) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn _ZdaPv(p: *mut c_void) {
        unsafe { h_free(p) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn _ZdlPvm(p: *mut c_void, _: usize) {
        unsafe { h_free(p) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn _ZdaPvm(p: *mut c_void, _: usize) {
        unsafe { h_free(p) }
    }
}

/// `exit` (Rust's `process::exit` included): end the process without atexit handlers and
/// static destructors. SpiderMonkey's destructors would run on whichever tab's world is live,
/// whose arena may be gone (hibernated). Rust has flushed stdout before calling exit.
/// Returning from `main` calls libc's exit from inside libc, which no wrap sees: binaries end
/// with `process::exit` (browser.rs).
#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_exit(code: c_int) -> ! {
    unsafe { libc::_exit(code) }
}

// ---------------------------------------------------------------------------------------
// Pages

/// Replace [a, a + len) with fresh PROT_NONE anonymous pages: frees the memory (copy-on-write
/// view pages included) and makes it read as zero when committed again.
unsafe fn decommit(a: usize, len: usize) {
    let flags = libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    // Safety: [a, a + len) is a carved range of the caller's slot.
    unsafe { __real_mmap(a as _, len, libc::PROT_NONE, flags, -1, 0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: off_t) -> *mut c_void {
    if flags & libc::MAP_ANONYMOUS != 0 && flags & (libc::MAP_FIXED | libc::MAP_FIXED_NOREPLACE) == 0 {
        if len == EXEC_SIZE && prot == libc::PROT_NONE {
            // The JIT code pool: per tab, inside its slot. A revived tab's pool is already there.
            let p = pool(len);
            if p != 0 {
                return p as _;
            }
        }
        if let Some(slot) = arena::current_slot() {
            let p = carve(slot, len);
            // Carved space is PROT_NONE and zero (fresh, or decommitted at release).
            // Safety: [p, p + len) was just carved for this caller.
            if p == 0 || (prot != libc::PROT_NONE && unsafe { libc::mprotect(p as _, len, prot) } != 0) {
                return libc::MAP_FAILED;
            }
            return p as _;
        }
    }
    unsafe { __real_mmap(addr, len, prot, flags, fd, off) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn __wrap_munmap(addr: *mut c_void, len: usize) -> c_int {
    let a = addr as usize;
    let Some(slot) = slot_of(a) else { return unsafe { __real_munmap(addr, len) } };
    // A carved reservation is decommitted whole; any other range (SpiderMonkey trimming an
    // over-sized mapping to alignment) is decommitted in place and stays carved.
    // ponytail: trimmed edges are not recycled; carve aligns chunks, so trimming is rare.
    if !release(slot, a, |n| unsafe { decommit(a, n) }) {
        unsafe { decommit(a, len) };
    }
    0
}
