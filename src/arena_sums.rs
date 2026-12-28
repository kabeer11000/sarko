//! Page checksums of a snapshot (arena_snapshot.rs): one u32 per page of every stored chunk, in
//! run order, describing the bytes in the file. They are checked before a snapshot runs if it
//! can have been damaged since it was written (`due`): then a damaged one (power cut, bad
//! disk, a torn in-place rewrite) is refused and the tab reloads instead of faulting. A file
//! written in this boot is served from the OS cache as it was written, so it is not checked:
//! the check costs more than the revive itself.
//!
//! The hash detects damage, not tampering. Own code rather than a dependency: this file is
//! compiled into every engine that includes arena.rs.

use super::*;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

static ALWAYS: AtomicBool = AtomicBool::new(false);

/// Check every snapshot opened from now on (the embedder: the last run did not exit cleanly).
pub fn verify_all() {
    ALWAYS.store(true, Ordering::Relaxed);
}

/// Whether a snapshot file last written at `modified` must be checked: written before this
/// boot (only then can it have lost unflushed pages, or been re-read from a disk that
/// changed it), or `verify_all`.
pub(super) fn due(modified: io::Result<SystemTime>) -> bool {
    // A margin for clocks and coarse file times (exFAT).
    let boot = SystemTime::now().checked_sub(os::uptime()).map(|t| t + Duration::from_secs(5));
    ALWAYS.load(Ordering::Relaxed) || !matches!((modified, boot), (Ok(m), Some(b)) if m > b)
}

/// Shared because the `arena-write` thread fills them after the layout has been handed out.
pub(super) type Sums = Arc<OnceLock<Vec<u32>>>;

pub(super) const PER_CHUNK: usize = GRAN / PAGE;

pub(super) fn ready(v: Vec<u32>) -> Sums {
    Arc::new(OnceLock::from(v))
}

/// Hash of `bytes` (length a multiple of 32). Four independent lanes, so it runs at memory
/// speed; every step is a bijection of its lane, so any one changed word changes the result
/// before the fold.
pub(super) fn sum(bytes: &[u8]) -> u32 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut l = [1u64, 2, 3, 4];
    for block in bytes.chunks_exact(32) {
        for (lane, w) in l.iter_mut().zip(block.chunks_exact(8)) {
            *lane = (*lane ^ u64::from_le_bytes(w.try_into().unwrap())).wrapping_mul(K).rotate_left(29);
        }
    }
    let h = l.iter().fold(bytes.len() as u64, |h, &v| (h ^ v).wrapping_mul(K).rotate_left(29));
    (h ^ (h >> 32)) as u32
}

/// Whether the mapped stored chunks `runs` (first chunk, count, _) hold what `sums` describes.
/// `skip(off)`: the page at slot offset `off` cannot be read (its file bytes are not used).
/// On several threads: it also faults the view in, which the page would do one by one.
///
/// Safety: every stored chunk is mapped at `base`, its pages readable unless `skip`, and
/// nothing writes to them meanwhile.
pub(super) unsafe fn verify(base: usize, runs: &[(usize, usize, usize)], sums: &[u32], skip: impl Fn(usize) -> bool + Sync) -> bool {
    let chunks: Vec<usize> = runs.iter().flat_map(|r| r.0..r.0 + r.1).collect();
    if sums.len() != chunks.len() * PER_CHUNK {
        return false;
    }
    let check = |part: &[usize], sums: &[u32]| {
        part.iter().zip(sums.chunks_exact(PER_CHUNK)).all(|(&g, want)| {
            want.iter().enumerate().all(|(pi, &want)| {
                let off = g * GRAN + pi * PAGE;
                // Safety: a readable page of a mapped chunk (caller).
                skip(off) || sum(unsafe { std::slice::from_raw_parts((base + off) as *const u8, PAGE) }) == want
            })
        })
    };
    // ponytail: threads per revive (about 0.1 ms each to start); a pool if it shows.
    let n = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8).min(chunks.len() / 32).max(1);
    let per = chunks.len().div_ceil(n);
    std::thread::scope(|s| {
        let mut parts = chunks.chunks(per).zip(sums.chunks(per * PER_CHUNK));
        let first = parts.next();
        let rest: Vec<_> = parts.map(|(c, w)| s.spawn(move || check(c, w))).collect();
        let ok = first.is_none_or(|(c, w)| check(c, w));
        rest.into_iter().fold(ok, |ok, t| t.join().unwrap_or(false) && ok)
    })
}
