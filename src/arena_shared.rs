//! Arena entry points for engines with helper threads (SpiderMonkey: GC sweeping, decommit and
//! off-thread Ion compiles run on a worker inside the tab's arena while the page thread
//! allocates there too), and reserve-only carving of address space (GC chunks, JIT code pool).
//!
//! Every allocator entry point of a slot (Router, `alloc_in`, the SpiderMonkey hooks...) holds that
//! slot's lock. The lock is process-local and never part of a snapshot.

use super::*;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize};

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

// Block caches for helper threads that allocate small blocks at a high rate (Stylo's style
// workers, tasks/parallel.md): the lock is taken once per batch instead of once per block.
// A cached block counts as live until it is flushed, and its owner must `flush_cache` before
// the page's work ends, so no snapshot or audit ever sees one.

struct Magazine {
    on: Cell<bool>,
    slot: Cell<usize>, // NONE while empty
    head: [Cell<usize>; CLASSES.len()], // blocks linked through word 0
    len: [Cell<usize>; CLASSES.len()],
}

thread_local! {
    static MAG: Magazine = const { Magazine {
        on: Cell::new(false),
        slot: Cell::new(NONE),
        head: [const { Cell::new(0) }; CLASSES.len()],
        len: [const { Cell::new(0) }; CLASSES.len()],
    } };
}

/// Magazines holding blocks of each slot.
static HELD: [AtomicUsize; MAX_SLOTS] = [const { AtomicUsize::new(0) }; MAX_SLOTS];

pub(super) fn held(slot: usize) -> usize {
    HELD[slot].load(Ordering::Acquire)
}

fn batch(c: usize) -> usize {
    (4096 / CLASSES[c]).clamp(2, 64)
}

impl Magazine {
    fn push(&self, c: usize, p: usize) {
        // Safety: `p` is a free block of at least 16 bytes owned by this magazine.
        unsafe { *(p as *mut usize) = self.head[c].get() };
        self.head[c].set(p);
        self.len[c].set(self.len[c].get() + 1);
    }

    fn pop(&self, c: usize) -> usize {
        let p = self.head[c].get();
        if p != 0 {
            // Safety: linked by `push`.
            self.head[c].set(unsafe { *(p as *const usize) });
            self.len[c].set(self.len[c].get() - 1);
        }
        p
    }

    fn bind(&self, slot: usize) {
        if self.slot.get() != slot {
            self.flush();
            self.slot.set(slot);
            HELD[slot].fetch_add(1, Ordering::AcqRel);
        }
    }

    fn flush(&self) {
        let slot = self.slot.replace(NONE);
        if slot == NONE {
            return;
        }
        locked(slot, || {
            for c in 0..CLASSES.len() {
                loop {
                    let p = self.pop(c);
                    if p == 0 {
                        break;
                    }
                    // Safety: the block came from this slot and is free.
                    unsafe { arena_free(p as *mut u8) };
                }
            }
        });
        HELD[slot].fetch_sub(1, Ordering::AcqRel);
    }
}

/// Run `f` allocating in `slot` through this thread's block cache.
pub fn with_cached_slot<R>(slot: usize, f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            MAG.with(|m| m.on.set(self.0));
        }
    }
    let _restore = Restore(MAG.with(|m| m.on.replace(true)));
    with_slot(slot, f)
}

/// Give this thread's cached blocks back to their slot.
pub fn flush_cache() {
    MAG.with(Magazine::flush);
}

/// The global allocator's path into `slot` (which must be mapped).
pub(super) unsafe fn router_alloc(slot: usize, layout: Layout) -> *mut u8 {
    let cached = MAG.try_with(|m| {
        if !m.on.get() || layout.align() > 16 {
            return None;
        }
        let c = small_class(layout.size().max(1), 16)?;
        m.bind(slot);
        if m.head[c].get() == 0 {
            let Ok(block) = Layout::from_size_align(CLASSES[c], 16) else { return None };
            locked(slot, || {
                for _ in 0..batch(c) {
                    // Safety: the slot is mapped and locked.
                    let p = unsafe { arena_alloc(slot, block) };
                    if p.is_null() {
                        break;
                    }
                    m.push(c, p as usize);
                }
            });
        }
        Some(m.pop(c) as *mut u8)
    });
    match cached {
        Ok(Some(p)) => p,
        // Safety: the slot is mapped; the lock serialises the allocator.
        _ => locked(slot, || unsafe { arena_alloc(slot, layout) }),
    }
}

/// `ptr` is an allocation of `slot` with `layout`.
pub(super) unsafe fn router_free(slot: usize, ptr: *mut u8, layout: Layout) {
    let cached = MAG.try_with(|m| {
        if !m.on.get() || layout.align() > 16 {
            return false;
        }
        // The block may be of a larger class than its layout says (realloc kept it): it still
        // serves this class, and `arena_free` reads its real one. The page table is not read
        // here because another thread can be moving it.
        let Some(c) = small_class(layout.size().max(1), 16) else { return false };
        m.bind(slot);
        m.push(c, ptr as usize);
        if m.len[c].get() > 2 * batch(c) {
            locked(slot, || {
                for _ in 0..batch(c) {
                    // Safety: popped blocks came from this slot and are free.
                    unsafe { arena_free(m.pop(c) as *mut u8) };
                }
            });
        }
        true
    });
    if !matches!(cached, Ok(true)) {
        // Safety: caller contract.
        locked(slot, || unsafe { arena_free(ptr) })
    }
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
        // Start at or past `committed`, never just past `top`: `committed` begins at the end of
        // a revived snapshot's views and only grows, while `top` can drop when the last free
        // block is trimmed (arena.rs free_large). Everything from `start` on is private,
        // uncommitted and unused. Costs at most the 1 MiB commit step of address space.
        let start = round_up(h.top.max(h.committed), align);
        let end = start + len;
        if end > SLOT_SIZE {
            return 0;
        }
        h.top = end;
        h.committed = h.committed.max(end);
        base + start
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::tests::page_state as state;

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
                assert_eq!(v.iter().sum::<u32>(), (0..round * 50).sum::<u32>());
                assert_eq!(s[99], format!("{round}-99"));
            }
        });
        worker.join().unwrap();
        assert_eq!(unsafe { header(slot).live }, live0, "every block came back");
    }

    /// Two cached threads churning in one slot give every block back on flush.
    #[test]
    fn cached_threads_leave_nothing_behind() {
        let a = Arena::create().unwrap();
        let slot = a.slot();
        let live0 = a.alloc_stats().0;
        let churn = move || {
            with_cached_slot(slot, || {
                let mut kept: Vec<Vec<u8>> = Vec::new();
                for i in 0..20_000usize {
                    let v = vec![(i % 251) as u8; 1 + i * 37 % 3000];
                    assert_eq!(slot_of(v.as_ptr() as usize), Some(slot));
                    kept.push(v);
                    if kept.len() > 200 {
                        let old = kept.swap_remove(i % 200);
                        assert!(old.iter().all(|&x| x == old[0]));
                    }
                }
            });
            assert!(held(slot) >= 1);
            flush_cache();
        };
        std::thread::scope(|s| {
            s.spawn(churn);
            s.spawn(churn);
        });
        assert_eq!(held(slot), 0);
        assert_eq!(a.alloc_stats().0, live0);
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
        assert_eq!(state(r), 0);
        assert_eq!(state(r + (200 << 20)), 0);
        let page = r + (100 << 20);
        unsafe {
            assert!(os::commit(page, PAGE, PAGE_READWRITE));
            *(page as *mut u64) = 0x5EED;
            assert!(os::protect(page, PAGE, PAGE_READONLY));
        }
        let after = a.enter(|| Box::into_raw(Box::new([7u64; 512])) as usize);
        assert!(after >= r + (256 << 20), "allocations continue above the reservation");
        a.set_root(after);
        let h = a.hibernate(&path).unwrap();
        let file = std::fs::metadata(&path).unwrap().len();
        assert!(file < 4 << 20, "snapshot {file} bytes");
        let a = h.revive(&path).unwrap();
        assert_eq!(unsafe { *(page as *const u64) }, 0x5EED);
        assert_eq!(state(page), PAGE_READONLY);
        assert_eq!(state(r), 0);
        assert_eq!(unsafe { (*(a.root() as *const [u64; 512]))[511] }, 7);
        // A second reservation after revive lands past the revived views.
        let r2 = a.reserve(4 << 20, 1 << 20);
        assert!(r2 > after && state(r2) == 0);
        drop(a);
        let _ = std::fs::remove_file(&path);
    }
}
