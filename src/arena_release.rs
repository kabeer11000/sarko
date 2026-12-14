//! Releasing a hibernated arena's memory on the `arena-release` thread: freeing the slot,
//! unmapping its views and closing the snapshot it was mapped from take 1-15 ms, which a
//! hibernate need not wait for (tasks/snapshot-perf.md).

use super::*;
use std::sync::atomic::AtomicU32;

impl Arena {
    /// `release` with the unmapping on the `arena-release` thread: freeing a large arena,
    /// unmapping its views and closing the snapshot it was mapped from take 1-15 ms (closing a
    /// modified file is slow on exFAT), which a hibernate need not wait for. The slot is mapped
    /// again only once its address space is free (`wait_released`).
    pub(super) fn release_later(mut self) -> Claim {
        let slot = self.slot();
        let job = Release(slot, std::mem::replace(&mut self.backing, Backing::Gone));
        UNMAPPING[slot].fetch_add(1, Ordering::AcqRel);
        CLOSING[slot].fetch_add(1, Ordering::AcqRel);
        // One long-lived thread: starting a thread per job cost ~5 ms (DLL thread attach). If
        // it cannot start, the job comes back and is dropped (unmapped) right here.
        outside(|| {
            static WORKER: std::sync::OnceLock<Option<std::sync::mpsc::Sender<Release>>> = std::sync::OnceLock::new();
            let tx = WORKER.get_or_init(|| {
                let (tx, rx) = std::sync::mpsc::channel::<Release>();
                let started = std::thread::Builder::new().name("arena-release".into()).spawn(move || rx.into_iter().for_each(drop));
                started.ok().map(|_| tx)
            });
            if let Some(tx) = tx {
                let _ = tx.send(job);
            }
        });
        self.claim.take().unwrap()
    }
}

/// Per slot: release jobs whose unmapping is not done, and jobs whose snapshot file and mapping
/// object are not closed yet. Counters, not states: a job may still be closing the file of one
/// hibernate when the next hibernate of the slot queues its job.
static UNMAPPING: [AtomicU32; MAX_SLOTS] = [const { AtomicU32::new(0) }; MAX_SLOTS];
static CLOSING: [AtomicU32; MAX_SLOTS] = [const { AtomicU32::new(0) }; MAX_SLOTS];

/// Wait until `slot`'s address space is free (before mapping it again), or with `closed`
/// also until the files it was mapped from are closed (before replacing one).
pub(super) fn wait_released(slot: usize, closed: bool) {
    while UNMAPPING[slot].load(Ordering::Acquire) > 0 || (closed && CLOSING[slot].load(Ordering::Acquire) > 0) {
        std::thread::yield_now();
    }
}

/// A backing being released by another thread; unmaps when dropped.
struct Release(usize, Backing);

// Safety: the backing's handles and addresses are owned by this job alone (the arena gave
// them up), and Win32 handles may be closed from any thread.
unsafe impl Send for Release {}

impl Drop for Release {
    fn drop(&mut self) {
        let open = unmap_backing(self.0, std::mem::replace(&mut self.1, Backing::Gone));
        UNMAPPING[self.0].fetch_sub(1, Ordering::Release);
        drop(open);
        CLOSING[self.0].fetch_sub(1, Ordering::Release);
    }
}

/// The mapping object (and file, unless kept) of a revived arena, closed on drop.
pub(super) struct Opened(Handle, Option<File>);

impl Drop for Opened {
    fn drop(&mut self) {
        // Safety: the mapping handle is owned by this value; its views are unmapped.
        unsafe { CloseHandle(self.0) };
    } // the file closes here
}

/// Free a backing's address space; returns what is still open.
pub(super) fn unmap_backing(slot: usize, backing: Backing) -> Option<Opened> {
    let base = slot_base(slot) as *mut c_void;
    // Safety: nothing outside the arena may point into it (module rules).
    unsafe {
        match backing {
            Backing::Gone => None,
            Backing::Fresh => {
                VirtualFree(base, 0, MEM_RELEASE);
                None
            }
            Backing::View { file, mapping, views, allocs, .. } => {
                for v in views {
                    UnmapViewOfFile(v as *const c_void);
                }
                for a in allocs {
                    VirtualFree(a as *mut c_void, 0, MEM_RELEASE);
                }
                Some(Opened(mapping, file))
            }
        }
    }
}
