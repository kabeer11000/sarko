//! Snapshot format v4: hibernate an arena to a file and revive it copy-on-write at its
//! address (tasks/snapshot-format.md, measurements in tasks/snapshot-perf.md).
//!
//!   [64 KiB chunks; file chunk 0 holds address chunk 0 (the Header)]
//!   [table: u32 n_runs, (u32 first_chunk, u32 count, u32 file_chunk) * n_runs,
//!           u32 n_page_runs, (u32 first_page, u32 page_count, u32 state) * n_page_runs,
//!           u32 page_sum * (stored chunks * pages per chunk), module list]
//!   (the table is preceded by u32 its length, u32 its checksum)
//!   [zero padding][footer: u64 table_offset, u64 FOOTER_MAGIC]
//!
//! A chunk is stored only if it holds readable, non-zero bytes outside free large blocks.
//! Skipped chunks cost nothing on disk and are restored as zero (or reserved) memory, so
//! never-committed reservations (e.g. a JS engine's address-space cages) and freed memory are
//! free on any filesystem, including exFAT which has no sparse files.
//! `state` is 0 for never-committed pages, otherwise the page protection (write-copy forms
//! stored as their private forms), reapplied on revive.
//!
//! Incremental hibernate: an arena revived from file F and hibernated back to F rewrites only
//! the pages written since the revive, in place. The OS layer reports which view pages are
//! still clean, i.e. hold exactly the bytes at their file offset (`os::query_pages`: write-copy
//! protection on Windows, pagemap on Linux). Chunks new since the revive are
//! appended; chunks no longer stored become garbage in the file, which is rewritten whole
//! (tmp + rename) once garbage would exceed the live data. The footer is cleared before the
//! first in-place write, so a crash part-way leaves a file that fails to open (the tab reloads
//! from its URL) rather than a mix of two states. A snapshot is never truncated (a mapped
//! file must not shrink: SIGBUS on Linux, ERROR_USER_MAPPED_FILE on Windows); the footer stays
//! at the end, behind zero padding when the new table is shorter.
//!
//! Every stored page has a checksum in the table (arena_sums.rs). A snapshot from before this
//! boot (or after an unclean exit) is verified before it runs; a damaged one fails the revive.
//!
//! Revive maps the file lazily and has the `arena-prefetch` thread read every stored chunk
//! into the OS file cache in large I/Os meanwhile: from disk (not the cache), page faults one
//! by one cost 1.2-4x longer to interactive (tasks/snapshot-perf.md, "Cold revive").

use super::*;

#[path = "arena_rebase.rs"]
pub mod rebase;
#[path = "arena_sums.rs"]
mod sums;
pub use sums::verify_all;
pub(super) use os::query_pages;
use os::PLATFORM;
use super::release::{background, file_op, Worker};
use std::path::PathBuf;

const FOOTER_MAGIC: u64 = u64::from_le_bytes(*b"SARKOv6T");
static ZERO: [u8; GRAN] = [0; GRAN];
/// Bytes per write call. Much larger calls are slower: the cache manager throttles a write
/// that would dirty too many pages at once until the lazy writer catches up (measured 5-30x
/// slower for one 58 MB call, tasks/snapshot-perf.md).
const MAX_WRITE: usize = 1 << 20;

/// Stored chunks and page states of a snapshot.
#[derive(Clone)]
pub(super) struct SnapLayout {
    runs: Vec<(usize, usize, usize)>, // (first chunk, count, first file chunk) of stored chunks
    pages: Vec<(usize, usize, u32)>,  // (offset, len, state), covering [0, len)
    sums: sums::Sums,
}

impl SnapLayout {
    fn state_at(&self, off: usize) -> u32 {
        let i = self.pages.partition_point(|p| p.0 + p.1 <= off);
        self.pages.get(i).map_or(0, |p| p.2)
    }

    /// File chunk holding address chunk `g`, if stored.
    fn file_chunk(&self, g: usize) -> Option<usize> {
        let i = self.runs.partition_point(|r| r.0 + r.1 <= g);
        self.runs.get(i).filter(|r| r.0 <= g).map(|r| r.2 + (g - r.0))
    }

    fn stored_chunks(&self) -> usize {
        self.runs.iter().map(|r| r.1).sum()
    }
}

/// What a revived arena remembers about the file it is mapped from.
pub(super) struct Mapped {
    path: Option<PathBuf>,
    writable: bool, // the backing file handle has write access
    layout: SnapLayout,
    data_chunks: usize, // chunks in the file's data region (live and garbage)
    file_len: u64,
}

/// A snapshot just written by this process, kept for the next revive of the same path: the
/// open file (no open: no antivirus scan of a just-written file, no exFAT close of a modified
/// one, several ms each) and its table (no reads: reading a file the lazy writer is flushing
/// stalled 40-650 ms on exFAT).
pub(super) struct Kept {
    path: PathBuf,
    file: File,
    writable: bool,
    info: SnapInfo,
}

/// One planned hibernate: the new layout, and per stored chunk where it goes and what to write.
struct Plan {
    layout: SnapLayout,
    /// (address chunk, file chunk, whole): `whole` chunks are written in full, the others are
    /// stored already and only their dirty pages are written.
    chunks: Vec<(usize, usize, bool)>,
    /// Pages written since the revive (offsets), for chunks stored already.
    dirty: Vec<usize>,
    data_chunks: usize,
    reused: usize, // chunks of the old file that stay stored
    /// Modules listed in the table: read once, so the file's length is known before writing.
    modules: Vec<Module>,
}

/// Interiors of free large blocks hold nothing worth saving (the [next, size] node at the
/// block start is kept). Sorted (lo, hi) offsets.
unsafe fn free_ranges(h: &Header, base: usize) -> Vec<(usize, usize)> {
    let mut free: Vec<(usize, usize)> = Vec::new();
    let mut b = h.large;
    while b != 0 {
        let size = unsafe { *((b + 8) as *const usize) };
        let lo = round_up(b - base + 16, PAGE);
        let hi = b - base + size;
        if hi > lo {
            free.push((lo, hi));
        }
        b = unsafe { *(b as *const usize) };
    }
    free.sort_unstable();
    free
}

/// Decide what to store. With `old` (the file this arena is mapped from), chunks stored there
/// keep their place and only their written pages are rewritten; everything else is appended.
unsafe fn plan(h: &Header, base: usize, len: usize, old: Option<&Mapped>) -> Plan {
    let q = unsafe { query_pages(base, len) };
    let free = unsafe { free_ranges(h, base) };
    let mut pages: Vec<(usize, usize, u32)> = Vec::new();
    for &(off, plen, state, _) in &q {
        match pages.last_mut() {
            Some(last) if last.2 == state => last.1 += plen,
            _ => pages.push((off, plen, state)),
        }
    }
    let mut p = Plan { layout: SnapLayout { runs: Vec::new(), pages, sums: Default::default() }, chunks: Vec::new(), dirty: Vec::new(), data_chunks: old.map_or(0, |o| o.data_chunks), reused: 0, modules: rebase::recorded_modules() };
    // Offsets only grow, so the page runs and free ranges are walked with cursors.
    let (mut qi, mut fi) = (0, 0);
    let mut g = 0;
    while g < len / GRAN {
        while q[qi].0 + q[qi].1 <= g * GRAN {
            qi += 1;
        }
        // Skip whole chunks inside one unreadable page run (e.g. a JS engine's reserved-only
        // JIT pool: 2 GiB would otherwise cost half a million page checks).
        let end = (q[qi].0 + q[qi].1) / GRAN;
        if g > 0 && !readable(q[qi].2) && end > g {
            g = end;
            continue;
        }
        // Per page: (holds live data, clean view page).
        let mut flags = [(false, false); GRAN / PAGE];
        for (pi, fl) in flags.iter_mut().enumerate() {
            let off = g * GRAN + pi * PAGE;
            while q[qi].0 + q[qi].1 <= off {
                qi += 1;
            }
            while fi < free.len() && free[fi].1 <= off {
                fi += 1;
            }
            let freed = free.get(fi).is_some_and(|f| f.0 <= off && off + PAGE <= f.1);
            *fl = (readable(q[qi].2) && !freed, q[qi].3);
        }
        let stored = old.and_then(|o| o.layout.file_chunk(g));
        let target = match stored {
            // Stored already: its clean pages are right on disk, so no zero scan (which would
            // fault the whole view in).
            Some(fc) if g == 0 || flags.iter().any(|f| f.0) => {
                for (pi, &(live, clean)) in flags.iter().enumerate() {
                    if live && !clean {
                        p.dirty.push(g * GRAN + pi * PAGE);
                    }
                }
                p.reused += 1;
                Some((fc, false))
            }
            Some(_) => None,
            None => {
                let keep = g == 0
                    || flags.iter().enumerate().any(|(pi, f)| {
                        // Safety: a live page is readable.
                        let words = unsafe { std::slice::from_raw_parts((base + g * GRAN + pi * PAGE) as *const u64, PAGE / 8) };
                        f.0 && words.iter().any(|&w| w != 0)
                    });
                keep.then(|| {
                    p.data_chunks += 1;
                    (p.data_chunks - 1, true)
                })
            }
        };
        if let Some((fc, whole)) = target {
            p.chunks.push((g, fc, whole));
            match p.layout.runs.last_mut() {
                Some(r) if r.0 + r.1 == g && r.2 + r.1 == fc => r.1 += 1,
                _ => p.layout.runs.push((g, 1, fc)),
            }
        }
        g += 1;
    }
    p
}

/// Address ranges [start, len] to read from the snapshot file into the OS cache in large
/// I/Os, when dropped (on the `arena-prefetch` thread; os::prefetch). Cached pages cost
/// nothing; the first touch of a prefetched page is a soft fault instead of a read. A range
/// unmapped by then (the tab hibernated again) only fails the hint.
struct Prefetch(Vec<[usize; 2]>);
static PREFETCH: Worker<Prefetch> = std::sync::OnceLock::new();

impl Drop for Prefetch {
    fn drop(&mut self) {
        os::prefetch(&self.0);
    }
}

/// Coalesces positioned writes of arena memory (or of zeros, `from` 0) into as few system
/// calls as possible.
struct Out<'a> {
    f: &'a File,
    at: u64,     // file offset of the pending span
    from: usize, // its source address, 0 for zeros
    len: usize,
}

impl Out<'_> {
    fn put(&mut self, at: u64, from: usize, len: usize) -> io::Result<()> {
        let next = if self.from == 0 { 0 } else { self.from + self.len };
        if self.len > 0 && self.len < MAX_WRITE && self.at + self.len as u64 == at && next == from {
            self.len += len;
            return Ok(());
        }
        self.flush()?;
        (self.at, self.from, self.len) = (at, from, len);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.from == 0 {
            for k in (0..self.len).step_by(GRAN) {
                write_at(self.f, &ZERO[..GRAN.min(self.len - k)], self.at + k as u64)?;
            }
        } else if self.len > 0 {
            // Safety: the span lies in readable pages of the mapped slot (callers check the
            // page state), which nothing else touches while the arena hibernates.
            let src = unsafe { std::slice::from_raw_parts(self.from as *const u8, self.len) };
            write_at(self.f, src, self.at)?;
        }
        self.len = 0;
        Ok(())
    }
}

fn write_at(f: &File, mut buf: &[u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = os::pwrite(f, buf, at)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        at += n as u64;
    }
    Ok(())
}

fn read_at(f: &File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = os::pread(f, buf, at)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        at += n as u64;
    }
    Ok(())
}

/// The page checksums of `p`'s file: of the memory for pages about to be written, kept from
/// `old` for pages that stay as they are in the file.
///
/// Safety: as for `plan`, which made `p` from `old`.
unsafe fn page_sums(p: &Plan, base: usize, old: Option<&SnapLayout>) -> Vec<u32> {
    let zero = sums::sum(&ZERO[..PAGE]);
    let kept = old.and_then(|o| o.sums.get().map(|s| (o, s.as_slice())));
    // Where each of `old`'s runs starts in its sums.
    let starts: Vec<usize> = old.map_or_else(Vec::new, |o| o.runs.iter().scan(0, |at, r| Some(std::mem::replace(at, *at + r.1))).collect());
    let mut out = Vec::with_capacity(p.chunks.len() * sums::PER_CHUNK);
    let mut di = 0; // p.dirty is sorted
    for &(g, _, whole) in &p.chunks {
        for pi in 0..sums::PER_CHUNK {
            let off = g * GRAN + pi * PAGE;
            while p.dirty.get(di).is_some_and(|&d| d < off) {
                di += 1;
            }
            let written = if whole { readable(p.layout.state_at(off)) } else { p.dirty.get(di) == Some(&off) };
            out.push(if written {
                // Safety: a readable page of the mapped slot.
                sums::sum(unsafe { std::slice::from_raw_parts((base + off) as *const u8, PAGE) })
            } else if whole {
                zero
            } else {
                let (o, s) = kept.expect("a kept chunk comes from a file with checksums");
                let r = o.runs.partition_point(|r| r.0 + r.1 <= g);
                s[(starts[r] + g - o.runs[r].0) * sums::PER_CHUNK + pi]
            });
        }
    }
    out
}

/// Copy the pages written since the revive to their place in the file's data region.
unsafe fn copy_dirty(f: &File, base: usize, p: &Plan, data_chunks: usize, durable: bool) -> io::Result<()> {
    if p.dirty.is_empty() {
        return Ok(());
    }
    let mut ci = 0;
    let pages = p.dirty.iter().map(|&off| {
        while p.chunks[ci].0 < off / GRAN {
            ci += 1;
        }
        (base + off, p.chunks[ci].1 * GRAN + off % GRAN)
    });
    // Safety: every file offset lies in the old data region; every source is a readable page.
    unsafe { os::copy_pages(f, data_chunks * GRAN, pages, durable) }
}

/// Write the planned new chunks (`whole`; `copy_dirty` handles the others), the table and the
/// footer. The footer ends at `min_len` or later.
unsafe fn write(f: &File, base: usize, p: &Plan, old: Option<&SnapLayout>, min_len: u64) -> io::Result<u64> {
    let mut out = Out { f, at: 0, from: 0, len: 0 };
    for &(g, fc, whole) in &p.chunks {
        let file = (fc * GRAN) as u64;
        if whole {
            // Unreadable pages (uncommitted, no-access) are written as zeros.
            for pi in 0..GRAN / PAGE {
                let off = g * GRAN + pi * PAGE;
                let at = file + (pi * PAGE) as u64;
                out.put(at, if readable(p.layout.state_at(off)) { base + off } else { 0 }, PAGE)?;
            }
        }
    }
    out.flush()?;
    let table_off = (p.data_chunks * GRAN) as u64;
    // Safety: forwarded.
    let sums = unsafe { page_sums(p, base, old) };
    p.layout.sums.set(sums).expect("a plan is written once");
    let mut table = encode_table(&p.layout, &p.modules);
    let end = (table_off + table.len() as u64 + 16).max(min_len);
    table.resize((end - table_off - 16) as usize, 0);
    table.extend(table_off.to_le_bytes());
    table.extend(FOOTER_MAGIC.to_le_bytes());
    write_at(f, &table, table_off)?;
    Ok(end)
}

/// The snapshot table (module docs) for `layout` and the module list `mods`.
fn encode_table(layout: &SnapLayout, mods: &[Module]) -> Vec<u8> {
    let mut table = vec![0; 8]; // length and checksum of the rest
    table.extend((layout.runs.len() as u32).to_le_bytes());
    for &(g0, n, fc) in &layout.runs {
        for v in [g0, n, fc] {
            table.extend((v as u32).to_le_bytes());
        }
    }
    table.extend((layout.pages.len() as u32).to_le_bytes());
    for &(off, plen, state) in &layout.pages {
        table.extend(((off / PAGE) as u32).to_le_bytes());
        table.extend(((plen / PAGE) as u32).to_le_bytes());
        table.extend(state.to_le_bytes());
    }
    // Not summed yet (`write_later` needs the length first): zeros of the same length.
    match layout.sums.get() {
        Some(s) => table.extend(s.iter().flat_map(|v| v.to_le_bytes())),
        None => table.resize(table.len() + layout.stored_chunks() * sums::PER_CHUNK * 4, 0),
    }
    rebase::encode_modules(&mut table, mods);
    table.resize((table.len() - 8).next_multiple_of(32) + 8, 0); // `sum` takes whole 32-byte blocks
    let (len, sum) = (table.len() - 8, sums::sum(&table[8..]));
    table[..4].copy_from_slice(&(len as u32).to_le_bytes());
    table[4..8].copy_from_slice(&sum.to_le_bytes());
    table
}

impl Arena {
    /// Write the arena to `path` and unmap it. Must be called between tasks. The file is
    /// in the OS cache but not flushed: fine for reviving within this boot. An arena revived
    /// from `path` rewrites only what changed since (module docs).
    pub fn hibernate(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, false, false)
    }

    /// `hibernate` that returns before the snapshot is written (`write_behind`), in full or in
    /// place: for the browser's tabs. Callers that hand the file to another process first call
    /// `Hibernated::wait_written`.
    pub fn hibernate_later(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, false, true)
    }

    /// Like `hibernate`, but flushed to disk (for snapshots that must survive a power cut,
    /// e.g. on exit).
    pub fn hibernate_durable(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, true, false)
    }

    fn hibernate_inner(self, path: &Path, durable: bool, later: bool) -> io::Result<Hibernated> {
        let compacting = matches!(&self.backing, Backing::View { snap, .. } if snap.path.as_deref() == Some(path));
        let this = match self.in_place(Some(path), durable, later)? {
            Ok(h) => return Ok(h),
            Err(a) => a,
        };
        let tmp = path.with_extension("tmp");
        let file = file_op(|| os::open_rwx(&tmp, true))?;
        if later && !durable {
            return this.write_later(file, tmp, path);
        }
        let (claim, info) = this.write_full(&file, durable)?;
        if compacting {
            wait_released(claim.0, true); // a file with an open mapping cannot be replaced
        }
        std::fs::rename(&tmp, path)?;
        Ok(Hibernated { claim, kept: Some(Kept { path: path.to_path_buf(), file, writable: true, info }), want: None })
    }

    /// Rewrite only what changed into the snapshot this arena was revived from: `path`, or for
    /// None the writable file of `Hibernated::revive_from_rw`. Err(self) when the arena was not
    /// revived from it, or garbage would outweigh the live data (compaction): the caller then
    /// writes a full snapshot. With `later` (and a `path`, not `durable`) only the plan and the
    /// invalidation happen here; the pages are written by `write_behind`.
    fn in_place(self, path: Option<&Path>, durable: bool, later: bool) -> io::Result<Result<Hibernated, Arena>> {
        let Backing::View { snap: old, file, .. } = &self.backing else { return Ok(Err(self)) };
        if old.path.as_deref() != path || (path.is_none() && !(old.writable && file.is_some())) {
            return Ok(Err(self));
        }
        let (h, base, len) = self.prepare();
        // Safety: the slot is mapped and quiescent (module rules: between tasks).
        let p = unsafe { plan(h, base, len, Some(old)) };
        if p.reused * 2 < old.data_chunks {
            return Ok(Err(self));
        }
        let opened;
        let f = match (file, path) {
            (Some(f), _) if old.writable => f,
            (_, Some(path)) => {
                opened = file_op(|| std::fs::OpenOptions::new().read(true).write(true).open(path))?;
                &opened
            }
            (_, None) => unreachable!("checked above"),
        };
        let job_file = if later && !durable && path.is_some() { Some(f.try_clone()?) } else { None };
        // Invalidate first: a crash part-way must not leave a valid mix of two states.
        file_op(|| write_at(f, &[0; 16], old.file_len - 16))?;
        if durable {
            f.sync_data()?;
        }
        let file_len = if job_file.is_some() {
            // Where `write` will end the footer (the sums do not change the table's length).
            ((p.data_chunks * GRAN + encode_table(&p.layout, &p.modules).len() + 16) as u64).max(old.file_len)
        } else {
            // Safety: as for plan above.
            let end = unsafe { write_dirty(f, base, &p, old, durable)? };
            if durable {
                f.sync_data()?;
            }
            end
        };
        let writable = old.writable;
        let info = SnapInfo { slot: self.slot(), code_addr: code_addr(), modules: p.modules.clone(), len, layout: p.layout.clone(), data_chunks: p.data_chunks, file_len, verify: false, words: h.user };
        let mut this = self;
        let kept = match (&mut this.backing, path) {
            (Backing::View { file, .. }, Some(path)) => file.take().map(|file| Kept { path: path.to_path_buf(), file, writable, info }),
            _ => None,
        };
        let claim = match job_file {
            Some(file) => this.write_behind(base, p, file, None),
            None => {
                WRITE_FAILED[this.slot()].store(false, Ordering::Release); // written above
                this.release_later()
            }
        };
        Ok(Ok(Hibernated { claim, kept, want: None }))
    }

    /// `hibernate_to` for an arena revived with `Hibernated::revive_from_rw`: rewrites only
    /// what changed into the file it was revived from (true), or writes a full snapshot into
    /// `fresh` (false), as `hibernate` does for a path.
    pub fn hibernate_kept(self, fresh: File, durable: bool) -> io::Result<(Hibernated, bool)> {
        match self.in_place(None, durable, false)? {
            Ok(h) => Ok((h, true)),
            Err(a) => Ok((a.hibernate_to(fresh, durable)?, false)),
        }
    }

    /// Stamp the header for a snapshot; returns it with the slot base and the stored length.
    fn prepare(&self) -> (&'static mut Header, usize, usize) {
        quiesce(self.slot());
        let slot = self.slot();
        // Safety: the slot is mapped while `self` lives.
        let h = unsafe { header(slot) };
        h.platform = PLATFORM;
        h.page_size = PAGE as u32;
        h.build_id = build_id();
        h.code_addr = code_addr();
        let len = round_up(h.top, GRAN);
        // Safety: mapped and quiescent (above); a no-op unless the test hook is set.
        unsafe { rebase::apply_test_shift(slot_base(slot), h.top) };
        (h, slot_base(slot), len)
    }

    /// `hibernate` into an open, empty, writable file: a sandboxed content process gets the
    /// handle from its broker and needs no file system access of its own.
    pub fn hibernate_to(self, f: File, durable: bool) -> io::Result<Hibernated> {
        Ok(Hibernated { claim: self.write_full(&f, durable)?.0, kept: None, want: None })
    }

    /// `hibernate` of a full snapshot into `tmp`, renamed to `path`, with the writing on the
    /// `arena-write` thread (`write_behind`); the plan (which pages to store) is made here.
    fn write_later(self, file: File, tmp: PathBuf, path: &Path) -> io::Result<Hibernated> {
        let (h, base, len) = self.prepare();
        let slot = self.slot();
        // Safety: the slot is mapped and quiescent (module rules: between tasks).
        let p = unsafe { plan(h, base, len, None) };
        // As `write` lays it out: the data chunks, the table, the 16-byte footer.
        let file_len = (p.data_chunks * GRAN + encode_table(&p.layout, &p.modules).len() + 16) as u64;
        let info = SnapInfo { slot, code_addr: code_addr(), modules: p.modules.clone(), len, layout: p.layout.clone(), data_chunks: p.data_chunks, file_len, verify: false, words: h.user };
        let job_file = file.try_clone()?;
        let claim = self.write_behind(base, p, job_file, Some((tmp, path.to_path_buf())));
        Ok(Hibernated { claim, kept: Some(Kept { path: path.to_path_buf(), file, writable: true, info }), want: None })
    }

    /// Hand the planned writing to the `arena-write` thread: the arena stays mapped, untouched,
    /// until the job has written it and unmapped it (`rename`: a full snapshot to move into
    /// place; None: in place, into the file the arena was revived from). Writing costs about
    /// 1 ms per MB written (YouTube in full: 170-300 ms), which a hibernate need not wait for
    /// (tasks/revive-quality.md). Mapping the slot again (`wait_released`) and reading the
    /// file (`Hibernated::user_word`) wait for the job; if it failed, they report an error and
    /// the tab reloads from its URL.
    fn write_behind(mut self, base: usize, plan: Plan, file: File, rename: Option<(PathBuf, PathBuf)>) -> Claim {
        let slot = self.slot();
        let job = WriteJob { slot, base, plan, file, rename, backing: std::mem::replace(&mut self.backing, Backing::Gone) };
        WRITE_FAILED[slot].store(false, Ordering::Release);
        releasing(slot);
        static WORKER: Worker<WriteJob> = std::sync::OnceLock::new();
        background(&WORKER, "arena-write", job);
        self.claim.take().unwrap()
    }

    /// Write the whole snapshot into an empty file and release the arena.
    fn write_full(self, f: &File, durable: bool) -> io::Result<(Claim, SnapInfo)> {
        let (h, base, len) = self.prepare();
        // Safety: the slot is mapped and quiescent (module rules: between tasks).
        let p = unsafe { plan(h, base, len, None) };
        let end = unsafe { write(f, base, &p, None, 0)? };
        if durable {
            f.sync_all()?;
        }
        let info = SnapInfo { slot: self.slot(), code_addr: code_addr(), modules: p.modules, len, layout: p.layout, data_chunks: p.data_chunks, file_len: end, verify: false, words: h.user };
        // An earlier failed background write of this slot says nothing about this file.
        WRITE_FAILED[self.slot()].store(false, Ordering::Release);
        Ok((self.release_later(), info))
    }
}

/// Header fields needed to validate a snapshot before mapping it.
#[derive(Clone)]
pub(super) struct SnapInfo {
    slot: usize,
    /// `code_addr` when the snapshot was written: differs from ours when the image moved.
    code_addr: u64,
    /// Modules loaded when it was written (DLL bases change per boot).
    modules: Vec<Module>,
    len: usize,
    layout: SnapLayout,
    data_chunks: usize,
    file_len: u64,
    /// Its pages are checked before the arena runs (`sums::due`).
    verify: bool,
    /// The header's user words as the file stores them: `user_word` must not read the file
    /// (reading one still being flushed stalled 0.6-1.2 s on a hard disk).
    words: [usize; 8],
}

/// Open a snapshot to revive it: (file, writable). Falls back to read and execute access.
fn open_snapshot(path: &Path) -> io::Result<(File, bool)> {
    match os::open_rwx(path, false) {
        Ok(f) => Ok((f, true)),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok((os::open_rx(path)?, false)),
        Err(e) => Err(e),
    }
}

/// Embedder word `i` as the snapshot file stores it.
fn file_word(f: &File, i: usize) -> io::Result<usize> {
    let mut b = [0u8; 8];
    // File chunk 0 is address chunk 0, so the header sits at offset 0.
    read_at(f, &mut b, (std::mem::offset_of!(Header, user) + i * 8) as u64)?;
    Ok(usize::from_le_bytes(b))
}

/// Validate an open snapshot and read its table (`name` is for error messages).
fn read_info_from(f: File, name: &str) -> io::Result<(File, SnapInfo)> {
    let meta = f.metadata()?;
    let file_len = meta.len();
    let bad = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name}: {why}")));
    if file_len < (GRAN + 16) as u64 {
        return bad("truncated snapshot");
    }
    let mut buf = [0u8; HEADER_SIZE];
    read_at(&f, &mut buf, 0)?;
    // Safety: Header is plain data (integers only); the buffer is HEADER_SIZE bytes.
    let h = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const Header) };
    if h.magic != MAGIC || h.version != VERSION {
        return bad(&format!("not a sarko arena v{VERSION} snapshot (version {})", h.version));
    }
    if h.platform != PLATFORM || h.page_size != PAGE as u32 {
        return bad("snapshot was written for another platform");
    }
    if h.build_id != build_id() {
        return bad(&format!("snapshot was written by a different build (engine {:016x}, this is {:016x})", h.build_id, build_id()));
    }
    let slot = h.slot as usize;
    let len = round_up(h.top, GRAN);
    if slot >= MAX_SLOTS || len > SLOT_SIZE || len < GRAN {
        return bad("corrupt header");
    }
    let mut footer = [0u8; 16];
    read_at(&f, &mut footer, file_len - 16)?;
    let table_off = u64::from_le_bytes(footer[0..8].try_into().unwrap());
    if u64::from_le_bytes(footer[8..16].try_into().unwrap()) != FOOTER_MAGIC || table_off > file_len - 16 || table_off % GRAN as u64 != 0 {
        return bad("corrupt footer");
    }
    let mut table = vec![0u8; (file_len - 16 - table_off) as usize];
    read_at(&f, &mut table, table_off)?;
    let body_len = table.get(..4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    let body = table.get(8..8 + body_len).filter(|b| b.len() % 32 == 0);
    let Some(table) = body.filter(|b| sums::sum(b).to_le_bytes() == table[4..8]) else { return bad("damaged table") };
    let mut rd = table.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap()) as usize);
    let mut next = || rd.next().ok_or(());
    let parsed = (|| -> Result<SnapLayout, ()> {
        let n = next()?;
        let mut runs = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            runs.push((next()?, next()?, next()?));
        }
        let m = next()?;
        let mut pages = Vec::with_capacity(m.min(1 << 16));
        for _ in 0..m {
            pages.push((next()? * PAGE, next()? * PAGE, next()? as u32));
        }
        // Bounded by the table's own size, so a wrong run count cannot ask for gigabytes.
        let stored = runs.iter().try_fold(0usize, |a, r| a.checked_add(r.1)).and_then(|n| n.checked_mul(sums::PER_CHUNK)).filter(|&n| n <= table.len() / 4).ok_or(())?;
        let sums = sums::ready((0..stored).map(|_| next().map(|v| v as u32)).collect::<Result<_, _>>()?);
        Ok(SnapLayout { runs, pages, sums })
    })();
    let Ok(layout) = parsed else { return bad("corrupt table") };
    let used = 8 + 12 * (layout.runs.len() + layout.pages.len()) + 4 * layout.stored_chunks() * sums::PER_CHUNK;
    let Some(modules) = rebase::decode_modules(table.get(used..).unwrap_or(&[])) else { return bad("corrupt module list") };
    let data_chunks = table_off as usize / GRAN;
    let ordered = layout.runs.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0);
    let in_bounds = layout.runs.iter().all(|r| r.1 > 0 && (r.0 + r.1) * GRAN <= len && r.2 + r.1 <= data_chunks)
        && layout.pages.iter().all(|p| p.0 + p.1 <= len);
    if !ordered || !in_bounds || layout.runs.first().map(|r| (r.0, r.2)) != Some((0, 0)) {
        return bad("table does not match the data");
    }
    Ok((f, SnapInfo { slot, code_addr: h.code_addr, modules, len, layout, data_chunks, file_len, verify: sums::due(meta.modified()), words: h.user }))
}

/// Per slot: the last background write (`write_later`) failed.
static WRITE_FAILED: [std::sync::atomic::AtomicBool; MAX_SLOTS] = [const { std::sync::atomic::AtomicBool::new(false) }; MAX_SLOTS];

/// The in-place rewrite: the dirty pages, then the new chunks, table and footer.
///
/// Safety: as for `plan`, which made `p` from `old`.
unsafe fn write_dirty(f: &File, base: usize, p: &Plan, old: &Mapped, durable: bool) -> io::Result<u64> {
    // Safety: forwarded.
    unsafe {
        copy_dirty(f, base, p, old.data_chunks, durable)?;
        write(f, base, p, Some(&old.layout), old.file_len)
    }
}

/// A snapshot written on the `arena-write` thread (`Arena::write_behind`); its work is its
/// drop.
struct WriteJob {
    slot: usize,
    base: usize,
    plan: Plan,
    file: File,
    rename: Option<(PathBuf, PathBuf)>, // (tmp, path) of a full snapshot
    backing: Backing,
}

// Safety: the arena's memory and handles belong to this job alone until it unmaps them (the
// tab is asleep: nothing runs in or reads the slot), and files may be written from any thread.
unsafe impl Send for WriteJob {}

impl Drop for WriteJob {
    fn drop(&mut self) {
        // Safety: the slot stays mapped and untouched until the unmap below.
        let written = unsafe {
            match (&self.rename, &self.backing) {
                (Some(_), _) => write(&self.file, self.base, &self.plan, None, 0),
                (None, Backing::View { snap, .. }) => write_dirty(&self.file, self.base, &self.plan, snap, false),
                (None, _) => Err(io::ErrorKind::InvalidInput.into()), // in place is only for views
            }
        };
        let open = unmap_backing(self.slot, std::mem::replace(&mut self.backing, Backing::Gone));
        drop(open); // closes a file the arena was revived from: `path` can be replaced now
        let renamed = written.and_then(|_| self.rename.as_ref().map_or(Ok(()), |(tmp, path)| std::fs::rename(tmp, path)));
        if renamed.is_err() {
            WRITE_FAILED[self.slot].store(true, Ordering::Release);
        }
        unmapped(self.slot);
        closed(self.slot);
    }
}

/// Wait for a background write of `slot` (`write_later`); Err if it failed.
fn written(slot: usize) -> io::Result<()> {
    wait_released(slot, false);
    if WRITE_FAILED[slot].load(Ordering::Acquire) {
        return Err(io::Error::other("writing the snapshot failed"));
    }
    Ok(())
}

impl Hibernated {
    /// Claim the slot recorded in a snapshot file (e.g. at session restore).
    /// The file stays open (with its table) for the revive.
    pub fn open(path: &Path) -> io::Result<Hibernated> {
        let (f, writable) = open_snapshot(path)?;
        let (file, info) = read_info_from(f, &path.display().to_string())?;
        Ok(Hibernated { claim: Claim::exact(info.slot)?, kept: Some(Kept { path: path.to_path_buf(), file, writable, info }), want: None })
    }

    /// `open` without touching the file (session restore: opening costs tens of ms per tab on
    /// a hard disk, more with a virus scanner): claim `slot` now; `revive` reads the file and
    /// refuses it unless its user word `word` is `value`.
    pub fn deferred(slot: usize, word: usize, value: usize) -> io::Result<Hibernated> {
        if slot >= MAX_SLOTS {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "no such slot"));
        }
        Ok(Hibernated { claim: Claim::exact(slot)?, kept: None, want: Some((word, value)) })
    }

    pub fn slot(&self) -> usize {
        self.claim.0
    }

    /// If the exe or system DLLs moved since a `deferred` snapshot at `path` was written (a
    /// reboot), rebase its file on a helper thread now, so that waking it later costs what a
    /// normal revive costs. A revive meanwhile waits for it, or cancels it if it has not
    /// started. Only for a file no other process maps.
    pub fn rebase_later(&self, path: &Path) {
        let Some((word, value)) = self.want.filter(|_| self.kept.is_none()) else { return };
        let (slot, path) = (self.claim.0, outside(|| path.to_path_buf()));
        rebase::start_file_rebase(slot, move || {
            let (f, writable) = open_snapshot(&path).ok()?;
            let (f, info) = read_info_from(f, &path.display().to_string()).ok()?;
            (info.slot == slot && writable && file_word(&f, word).ok() == Some(value)).then_some((f, info))
        });
    }

    /// Close the kept file and read the snapshot again from `path`, keeping this slot's claim:
    /// tests run in parallel, and a drop then `open` lets another test take the slot between.
    #[cfg(test)]
    pub(super) fn reopen(mut self, path: &Path) -> io::Result<Hibernated> {
        self.close_file();
        let (f, writable) = open_snapshot(path)?;
        let (file, info) = read_info_from(f, &path.display().to_string())?;
        self.kept = Some(Kept { path: path.to_path_buf(), file, writable, info });
        Ok(self)
    }

    /// The length this process believes the file has: later rewrites place the footer by it.
    #[cfg(test)]
    pub(super) fn file_len(&self) -> Option<u64> {
        self.kept.as_ref().map(|k| k.info.file_len)
    }

    /// Wait until the snapshot is on file (`Arena::hibernate_later` writes it on a thread).
    pub fn wait_written(&self) -> io::Result<()> {
        written(self.claim.0)
    }

    /// `user_word`, or None while the snapshot is still being written (never waits).
    pub fn user_word_now(&self, i: usize) -> Option<usize> {
        if super::release::releasing_now(self.claim.0) {
            return None;
        }
        self.user_word(i).ok()
    }

    /// Embedder word `i` (`user_word`) as the snapshot stored it, remembered with the kept file
    /// without mapping anything: a caller can check whose snapshot this is before reviving it.
    pub fn user_word(&self, i: usize) -> io::Result<usize> {
        let Some(k) = self.kept.as_ref() else {
            // `deferred`: what the file must hold, without opening it.
            return self.want.filter(|w| w.0 == i).map(|w| w.1).ok_or_else(|| io::Error::other("snapshot file not open"));
        };
        written(self.claim.0)?;
        Ok(k.info.words[i])
    }

    /// Close the snapshot kept open since the hibernate and wait until the slot is unmapped
    /// and its old files are closed: this process then holds nothing of the snapshot (needed
    /// to evict it from the OS file cache, as the cold-revive bench does).
    pub fn close_file(&mut self) {
        self.kept = None;
        wait_released(self.claim.0, true);
    }

    /// Map the snapshot copy-on-write at its original address. Stored chunks load lazily from
    /// the file; skipped chunks are fresh zero (or reserved) memory; page protections are
    /// restored. Hibernating back to `path` later writes only what changed.
    pub fn revive(mut self, path: &Path) -> io::Result<Arena> {
        if let Some(k) = self.kept.take().filter(|k| k.path == path) {
            return self.map(k.file, k.info, Some(k.path), k.writable);
        }
        rebase::settle(self.claim.0); // a background rebase writes the file (rebase_later)
        written(self.claim.0)?;
        let (f, writable) = open_snapshot(path)?;
        let (file, info) = read_info_from(f, &path.display().to_string())?;
        if let Some((word, value)) = self.want {
            if file_word(&file, word)? != value {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{}: not this tab's snapshot", path.display())));
            }
        }
        self.map(file, info, Some(path.to_path_buf()), writable)
    }

    /// Claim the snapshot's slot and revive it from an open file (opened with read and
    /// execute access: revived JIT code runs from the view). For sandboxed content processes
    /// that get the handle from their broker.
    pub fn revive_from(f: File) -> io::Result<Arena> {
        let (file, info) = read_info_from(f, "snapshot")?;
        Hibernated { claim: Claim::exact(info.slot)?, kept: None, want: None }.map(file, info, None, false)
    }

    /// `revive_from` a file opened read-write (and execute on Windows), so that
    /// `Arena::hibernate_kept` can later rewrite only what changed into it.
    pub fn revive_from_rw(f: File) -> io::Result<Arena> {
        let (file, info) = read_info_from(f, "snapshot")?;
        Hibernated { claim: Claim::exact(info.slot)?, kept: None, want: None }.map(file, info, None, true)
    }

    /// `revive` from an open file, for a caller that already holds the slot.
    pub fn revive_file(self, f: File) -> io::Result<Arena> {
        let (file, info) = read_info_from(f, "snapshot")?;
        self.map(file, info, None, false)
    }

    fn map(self, file: File, info: SnapInfo, path: Option<PathBuf>, writable: bool) -> io::Result<Arena> {
        if info.slot != self.claim.0 {
            return Err(io::Error::other("snapshot belongs to another slot"));
        }
        written(info.slot)?;
        let base = slot_base(info.slot);
        // Safety: the claim makes the slot ours and `wait_released` made its address range free.
        let view = unsafe { os::map_snapshot(&file, base, info.len, &info.layout.runs, &info.layout.pages)? };
        // Before anything is written to the view or runs in it.
        let intact = !info.verify || {
            // One large read first: faulting a cold file in page by page is 1.2-4x slower.
            os::prefetch(&outside(|| info.layout.runs.iter().map(|r| [base + r.0 * GRAN, r.1 * GRAN]).collect::<Vec<_>>()));
            let skip = |off| !readable(info.layout.state_at(off));
            // Safety: mapped just now with its page states; nothing runs in the slot.
            outside(|| info.layout.sums.get().is_some_and(|s| unsafe { sums::verify(base, &info.layout.runs, s, skip) }))
        };
        // Safety: the header is mapped now (run 0 is always stored).
        unsafe { header(info.slot).committed = info.len };
        // The exe or system DLLs moved since the snapshot (ASLR, a reboot): move their pointers.
        let moves = rebase::moves(info.code_addr, &info.modules);
        // Safety: mapped just now; nothing runs in the slot before `map` returns.
        let lost = if moves.is_empty() || !intact { 0 } else { unsafe { rebase::rebase(base, &info.layout, &moves) } };
        // Every stored chunk, in address order (file order for a full snapshot): mostly one
        // sequential read, while the caller goes on to paint and faults in what it needs.
        // ponytail: one queue for all slots; a revive waits behind an earlier tab's prefetch.
        let job = outside(|| Prefetch(info.layout.runs.iter().map(|r| [base + r.0 * GRAN, r.1 * GRAN]).collect()));
        background(&PREFETCH, "arena-prefetch", job);
        let snap = Mapped { path, writable, layout: info.layout, data_chunks: info.data_chunks, file_len: info.file_len };
        let arena = Arena { claim: Some(self.claim), backing: Backing::View { file: Some(file), view, snap } };
        if !intact {
            drop(arena);
            return Err(io::Error::new(io::ErrorKind::InvalidData, "snapshot is damaged (page checksums do not match)"));
        }
        if lost > 0 {
            drop(arena); // unmapped, never run: the caller reloads the tab from its URL
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("snapshot holds {lost} pointer(s) that cannot be moved")));
        }
        Ok(arena)
    }
}
