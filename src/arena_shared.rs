//! Arena entry points for engines with helper threads (SpiderMonkey: GC sweeping, decommit and
//! off-thread Ion compiles run on a worker inside the tab's arena while the page thread
//! allocates there too), and reserve-only carving of address space (GC chunks, JIT code pool).
//!
//! Every allocator entry point of a slot (Router, the QuickJS hooks, `alloc_in`...) holds that
//! slot's lock. The lock is process-local and never part of a snapshot.

use super::*;
use std::sync::atomic::AtomicBool;

const MEM_DECOMMIT: u32 = 0x4000;

static LOCKS: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];

/// Run `f` holding `slot`'s allocator lock. Not reentrant: `f` must not allocate in `slot`
/// through another locked entry point.
pub(super) fn locked<R>(slot: usize, f: impl FnOnce() -> R) -> R {
    // ponytail: spin lock; contention is one helper worker against the page thread. A parking
    // lock if more workers ever share a slot.
    let l = &LOCKS[slot];
    let mut spins = 0u32;
    while l.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        spins += 1;
        if spins < 100 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
    struct Unlock(&'static AtomicBool);
    impl Drop for Unlock {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _unlock = Unlock(l);
    f()
}

/// Allocate `size` bytes at `align` in `slot` (which must be mapped), from any thread.
pub unsafe fn alloc_in(slot: usize, size: usize, align: usize) -> *mut u8 {
    let Ok(layout) = Layout::from_size_align(size.max(1), align.max(16)) else { return std::ptr::null_mut() };
    // Safety: the caller guarantees the slot is mapped; the lock serialises the allocator.
    locked(slot, || unsafe { arena_alloc(slot, layout) })
}

/// Free a block returned by any arena allocator entry point, from any thread.
pub unsafe fn free_in(ptr: *mut u8) {
    if let Some(slot) = slot_of(ptr as usize) {
        // Safety: `ptr` came from this slot's allocator (caller contract).
        locked(slot, || unsafe { arena_free(ptr) })
    }
}

/// Resize a block in its own slot, from any thread. Null if `ptr` is outside the arenas.
pub unsafe fn realloc_in(ptr: *mut u8, align: usize, size: usize) -> *mut u8 {
    let Some(slot) = slot_of(ptr as usize) else { return std::ptr::null_mut() };
    // Safety: as for `free_in`.
    locked(slot, || unsafe { arena_realloc(ptr, align.max(16), size.max(1)) })
}

/// Reserve `len` bytes of address space at `align` (rounded up to 64 KiB) inside `slot`
/// without committing them; returns the address, or 0 if the slot is full. The caller
/// commits, protects and decommits pages inside with VirtualAlloc/VirtualFree. Never-committed
/// pages cost nothing in a snapshot and come back reserved on revive.
pub fn reserve_in(slot: usize, len: usize, align: usize) -> usize {
    let len = round_up(len.max(1), PAGE);
    let align = align.max(GRAN).next_power_of_two();
    locked(slot, || {
        // Safety: the slot is mapped (caller contract); its header is at the slot base.
        let h = unsafe { header(slot) };
        let base = slot_base(slot);
        // align >= GRAN, so `start` lies past every view of a revived snapshot (views end at
        // round_up(top at revive, GRAN)): everything from `start` on is private memory.
        let start = round_up(h.top, align);
        let end = start + len;
        if end > SLOT_SIZE {
            return 0;
        }
        if h.committed > start {
            // The bump allocator commits in 1 MiB steps, so the head may be committed already.
            let hi = h.committed.min(end);
            // Safety: [start, hi) is private, committed and unused (above the old top).
            unsafe { VirtualFree((base + start) as *mut c_void, hi - start, MEM_DECOMMIT) };
        }
        h.top = end;
        h.committed = h.committed.max(end);
        base + start
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(addr: usize) -> (u32, u32) {
        let mut mi = MemInfo::default();
        unsafe { VirtualQuery(addr as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
        (mi.state, mi.protect)
    }

    /// A helper thread allocating and freeing in the slot while the page thread does too.
    #[test]
    fn cross_thread_alloc() {
        let a = Arena::create().unwrap();
        let slot = a.slot();
        let live0 = unsafe { header(slot).live };
        let worker = std::thread::spawn(move || {
            let mut kept = Vec::new();
            for i in 0..20_000usize {
                let size = 8 + i * 131 % 40_000;
                let p = unsafe { alloc_in(slot, size, if i % 7 == 0 { 64 } else { 16 }) };
                assert!(!p.is_null() && slot_of(p as usize) == Some(slot));
                unsafe { std::ptr::write_bytes(p, (i % 251) as u8, size) };
                kept.push((p, size, (i % 251) as u8));
                if kept.len() > 64 {
                    let (q, n, b) = kept.swap_remove(i % 64);
                    let q = unsafe { realloc_in(q, 16, n + 100) };
                    assert!(unsafe { std::slice::from_raw_parts(q, n) }.iter().all(|&x| x == b));
                    unsafe { free_in(q) };
                }
            }
            for (p, n, b) in kept {
                assert!(unsafe { std::slice::from_raw_parts(p, n) }.iter().all(|&x| x == b));
                unsafe { free_in(p) };
            }
        });
        a.enter(|| {
            for round in 0..200u32 {
                let v: Vec<u32> = (0..round * 50).collect();
                let s: Vec<String> = (0..100).map(|i| format!("{round}-{i}")).collect();
                assert_eq!(v.iter().sum::<u32>(), (0..round * 50).sum());
                assert_eq!(s[99], format!("{round}-99"));
            }
        });
        worker.join().unwrap();
        assert_eq!(unsafe { header(slot).live }, live0, "every block came back");
    }

    /// Reserved space is not committed, is not stored in a snapshot, keeps the pages that
    /// were committed inside it (with their protection) across a revive, and normal
    /// allocations continue above it.
    #[test]
    fn reserve_is_free_until_committed() {
        let path = std::env::temp_dir().join(format!("sarko-test-reserve-{}.snap", std::process::id()));
        let a = Arena::create().unwrap();
        let used0 = a.used();
        let r = a.reserve(256 << 20, 1 << 20);
        assert!(a.used() < used0 + (2 << 20), "reserve-only space is not counted as used");
        assert!(r % (1 << 20) == 0 && slot_of(r) == Some(a.slot()), "{r:#x}");
        assert_eq!(state(r).0, MEM_RESERVE);
        assert_eq!(state(r + (200 << 20)).0, MEM_RESERVE);
        let page = r + (100 << 20);
        unsafe {
            assert!(!VirtualAlloc(page as *mut c_void, PAGE, MEM_COMMIT, PAGE_READWRITE).is_null());
            *(page as *mut u64) = 0x5EED;
            let mut old = 0;
            assert!(VirtualProtect(page as *mut c_void, PAGE, PAGE_READONLY, &mut old) != 0);
        }
        let after = a.enter(|| Box::into_raw(Box::new([7u64; 512])) as usize);
        assert!(after >= r + (256 << 20), "allocations continue above the reservation");
        a.set_root(after);
        let h = a.hibernate(&path).unwrap();
        let file = std::fs::metadata(&path).unwrap().len();
        assert!(file < 4 << 20, "snapshot {file} bytes");
        let a = h.revive(&path).unwrap();
        assert_eq!(unsafe { *(page as *const u64) }, 0x5EED);
        assert_eq!(state(page).1, PAGE_READONLY);
        assert_eq!(state(r).0, MEM_RESERVE);
        assert_eq!(unsafe { (*(a.root() as *const [u64; 512]))[511] }, 7);
        // A second reservation after revive lands past the revived views.
        let r2 = a.reserve(4 << 20, 1 << 20);
        assert!(r2 > after && state(r2).0 == MEM_RESERVE);
        drop(a);
        let _ = std::fs::remove_file(&path);
    }
}
