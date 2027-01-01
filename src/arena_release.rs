//! Releasing a hibernated arena's memory on the `arena-release` thread: freeing the slot,
//! unmapping its views and closing the snapshot it was mapped from take 1-15 ms, which a
//! hibernate need not wait for (tasks/snapshot-perf.md). Also the long-lived worker threads
//! (`background`) that run such jobs; the revive prefetch uses one too.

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
        releasing(slot);
        static WORKER: Worker<Release> = std::sync::OnceLock::new();
        background(&WORKER, "arena-release", job);
        self.claim.take().unwrap()
    }
}

/// A long-lived thread that drops the jobs sent to it (a job's work is its `Drop`).
pub(super) type Worker<T> = std::sync::OnceLock<Option<std::sync::mpsc::Sender<T>>>;

/// Drop `job` on `worker`'s thread, started on first use: starting a thread per job cost ~5 ms
/// (DLL thread attach). If it cannot start, the job is dropped right here. Process globals
/// created outside every arena; the threads run outside arenas and allocate nothing in one.
pub(super) fn background<T: Send + 'static>(worker: &'static Worker<T>, name: &str, job: T) {
    outside(|| {
        let tx = worker.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<T>();
            let started = std::thread::Builder::new().name(name.into()).spawn(move || rx.into_iter().for_each(drop));
            started.ok().map(|_| tx)
        });
        if let Some(tx) = tx {
            let _ = tx.send(job);
        }
    });
}

/// Per slot: release jobs whose unmapping is not done, and jobs whose snapshot file and mapping
/// object are not closed yet. Counters, not states: a job may still be closing the file of one
/// hibernate when the next hibernate of the slot queues its job.
static UNMAPPING: [AtomicU32; MAX_SLOTS] = [const { AtomicU32::new(0) }; MAX_SLOTS];
static CLOSING: [AtomicU32; MAX_SLOTS] = [const { AtomicU32::new(0) }; MAX_SLOTS];

/// Count a release of `slot` another thread finishes: `unmapped`, then `closed`.
pub(super) fn releasing(slot: usize) {
    UNMAPPING[slot].fetch_add(1, Ordering::AcqRel);
    CLOSING[slot].fetch_add(1, Ordering::AcqRel);
}

pub(super) fn unmapped(slot: usize) {
    UNMAPPING[slot].fetch_sub(1, Ordering::Release);
}

pub(super) fn closed(slot: usize) {
    CLOSING[slot].fetch_sub(1, Ordering::Release);
}

/// A release (or background write) of `slot` is still running.
pub(super) fn releasing_now(slot: usize) -> bool {
    UNMAPPING[slot].load(Ordering::Acquire) > 0
}

/// Wait until `slot`'s address space is free (before mapping it again), or with `closed`
/// also until the files it was mapped from are closed (before replacing one).
pub(super) fn wait_released(slot: usize, closed: bool) {
    while UNMAPPING[slot].load(Ordering::Acquire) > 0 || (closed && CLOSING[slot].load(Ordering::Acquire) > 0) {
        std::thread::yield_now();
    }
}

/// Microseconds hibernates spent opening and marking snapshot files on their own thread since
/// the embedder last reset it: the step a busy disk stalls (slow-sleep telemetry). Only a
/// number for reporting: nothing in an arena depends on it.
pub static FILE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Run a hibernate's file operation, counting its time into `FILE_US`.
pub(super) fn file_op<R>(f: impl FnOnce() -> R) -> R {
    let t = std::time::Instant::now();
    let r = f();
    FILE_US.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
    r
}

/// A backing being released by another thread; unmaps when dropped.
struct Release(usize, Backing);

// Safety: the backing's handles and addresses are owned by this job alone (the arena gave
// them up), and OS handles may be closed from any thread.
unsafe impl Send for Release {}

impl Drop for Release {
    fn drop(&mut self) {
        let open = unmap_backing(self.0, std::mem::replace(&mut self.1, Backing::Gone));
        unmapped(self.0);
        drop(open);
        closed(self.0);
    }
}

/// The mapping object (and file, unless kept) of a revived arena, closed on drop in this
/// order.
#[allow(dead_code)] // held for its drop
pub(super) struct Opened(os::Mapping, Option<File>);

/// Free a backing's address space; returns what is still open.
pub(super) fn unmap_backing(slot: usize, backing: Backing) -> Option<Opened> {
    let base = slot_base(slot);
    // Safety: nothing outside the arena may point into it (module rules).
    unsafe {
        match backing {
            Backing::Gone => None,
            Backing::Fresh => {
                os::release(base, SLOT_SIZE);
                None
            }
            Backing::View { file, view, .. } => Some(Opened(os::unmap(base, view), file)),
        }
    }
}
