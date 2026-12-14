//! Snapshot format v4: hibernate an arena to a file and revive it copy-on-write at its
//! address (tasks/snapshot-format.md, measurements in tasks/snapshot-perf.md).
//!
//!   [64 KiB chunks; file chunk 0 holds address chunk 0 (the Header)]
//!   [table: u32 n_runs, (u32 first_chunk, u32 count, u32 file_chunk) * n_runs,
//!           u32 n_page_runs, (u32 first_page, u32 page_count, u32 state) * n_page_runs]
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
//! the pages written since the revive, in place. Windows marks a copy-on-write page
//! PAGE_READWRITE (PAGE_EXECUTE_READWRITE) once it has been written, so a view page still in a
//! write-copy form holds exactly the bytes at its file offset. Chunks new since the revive are
//! appended; chunks no longer stored become garbage in the file, which is rewritten whole
//! (tmp + rename) once garbage would exceed the live data. The footer is cleared before the
//! first in-place write, so a crash part-way leaves a file that fails to open (the tab reloads
//! from its URL) rather than a mix of two states. A snapshot is never truncated (a mapped
//! file must not shrink: SIGBUS on Linux, ERROR_USER_MAPPED_FILE on Windows); the footer stays
//! at the end, behind zero padding when the new table is shorter.

use super::*;
use std::os::windows::fs::FileExt;
use std::path::PathBuf;

const FOOTER_MAGIC: u64 = u64::from_le_bytes(*b"SARKOv4T");
/// os << 16 | arch (tasks/platform-ports.md section D): 1 = windows, 1 = x86_64.
pub(super) const PLATFORM: u32 = 1 << 16 | 1;
static ZERO: [u8; GRAN] = [0; GRAN];
/// Bytes per write call. Much larger calls are slower: the cache manager throttles a write
/// that would dirty too many pages at once until the lazy writer catches up (measured 5-30x
/// slower for one 58 MB call, tasks/snapshot-perf.md).
const MAX_WRITE: usize = 1 << 20;

/// Protection to use for a page of a copy-on-write file view.
fn cow_form(state: u32) -> u32 {
    let p = match state & 0xff {
        PAGE_READWRITE | PAGE_WRITECOPY => PAGE_WRITECOPY,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => PAGE_EXECUTE_WRITECOPY,
        p => p,
    };
    p | (state & PAGE_GUARD)
}

/// Protection to use for a page of private (VirtualAlloc) memory.
fn private_form(state: u32) -> u32 {
    let p = match state & 0xff {
        PAGE_WRITECOPY => PAGE_READWRITE,
        PAGE_EXECUTE_WRITECOPY => PAGE_EXECUTE_READWRITE,
        p => p,
    };
    p | (state & PAGE_GUARD)
}

/// Stored chunks and page states of a snapshot.
pub(super) struct SnapLayout {
    runs: Vec<(usize, usize, usize)>, // (first chunk, count, first file chunk) of stored chunks
    pages: Vec<(usize, usize, u32)>,  // (offset, len, state), covering [0, len)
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
}

/// Page runs of [0, len) from the OS: (offset, len, state with write-copy forms folded into
/// their private forms, clean), where `clean` marks view pages never written since the revive.
pub(super) unsafe fn query_pages(base: usize, len: usize) -> Vec<(usize, usize, u32, bool)> {
    let mut pages: Vec<(usize, usize, u32, bool)> = Vec::new();
    let mut at = 0;
    while at < len {
        let mut mi = MemInfo::default();
        let ok = unsafe { VirtualQuery((base + at) as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
        let end = if ok == 0 { len } else { (mi.base + mi.region_size - base).min(len) };
        let committed = ok != 0 && mi.state == MEM_COMMIT;
        let state = if committed { private_form(mi.protect) } else { 0 };
        let clean = committed && mi.kind == MEM_MAPPED && matches!(mi.protect & 0xff, PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY);
        match pages.last_mut() {
            Some(last) if last.2 == state && last.3 == clean && last.0 + last.1 == at => last.1 += end - at,
            _ => pages.push((at, end - at, state, clean)),
        }
        at = end;
    }
    pages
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
    let mut p = Plan { layout: SnapLayout { runs: Vec::new(), pages }, chunks: Vec::new(), dirty: Vec::new(), data_chunks: old.map_or(0, |o| o.data_chunks), reused: 0 };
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
        let n = f.seek_write(buf, at)?;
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
        let n = f.seek_read(buf, at)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        at += n as u64;
    }
    Ok(())
}

/// Copy the pages written since the revive to their place in the file through a writable
/// view: a page fault and a 4 KiB copy each, where a positioned write call costs ~20 us.
unsafe fn copy_dirty(f: &File, base: usize, p: &Plan, data_chunks: usize, durable: bool) -> io::Result<()> {
    if p.dirty.is_empty() {
        return Ok(());
    }
    let len = data_chunks * GRAN;
    // Safety: the mapping and view are private to this call; every copy below stays inside the
    // view (file chunks of the old data region) and reads readable arena pages.
    unsafe {
        let m = CreateFileMappingW(f.as_raw_handle() as Handle, std::ptr::null_mut(), PAGE_READWRITE, (len >> 32) as u32, len as u32, std::ptr::null());
        if m.is_null() {
            return Err(io::Error::last_os_error());
        }
        let v = MapViewOfFileEx(m, FILE_MAP_WRITE, 0, 0, len, std::ptr::null_mut()) as usize;
        if v == 0 {
            let e = io::Error::last_os_error();
            CloseHandle(m);
            return Err(e);
        }
        let mut ci = 0;
        for &off in &p.dirty {
            while p.chunks[ci].0 < off / GRAN {
                ci += 1;
            }
            let at = v + p.chunks[ci].1 * GRAN + off % GRAN;
            std::ptr::copy_nonoverlapping((base + off) as *const u8, at as *mut u8, PAGE);
        }
        let flushed = !durable || FlushViewOfFile(v as *const c_void, 0) != 0;
        let e = io::Error::last_os_error();
        UnmapViewOfFile(v as *const c_void);
        CloseHandle(m);
        if !flushed {
            return Err(e);
        }
    }
    Ok(())
}

/// Write the planned new chunks (`whole`; `copy_dirty` handles the others), the table and the
/// footer. The footer ends at `min_len` or later.
unsafe fn write(f: &File, base: usize, p: &Plan, min_len: u64) -> io::Result<u64> {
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
    let mut table = Vec::new();
    table.extend((p.layout.runs.len() as u32).to_le_bytes());
    for &(g0, n, fc) in &p.layout.runs {
        for v in [g0, n, fc] {
            table.extend((v as u32).to_le_bytes());
        }
    }
    table.extend((p.layout.pages.len() as u32).to_le_bytes());
    for &(off, plen, state) in &p.layout.pages {
        table.extend(((off / PAGE) as u32).to_le_bytes());
        table.extend(((plen / PAGE) as u32).to_le_bytes());
        table.extend(state.to_le_bytes());
    }
    let end = (table_off + table.len() as u64 + 16).max(min_len);
    table.resize((end - table_off - 16) as usize, 0);
    table.extend(table_off.to_le_bytes());
    table.extend(FOOTER_MAGIC.to_le_bytes());
    write_at(f, &table, table_off)?;
    Ok(end)
}

impl Arena {
    /// Write the arena to `path` and unmap it. Must be called between tasks. The file is
    /// in the OS cache but not flushed: fine for reviving within this boot. An arena revived
    /// from `path` rewrites only what changed since (module docs).
    pub fn hibernate(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, false)
    }

    /// Like `hibernate`, but flushed to disk (for snapshots that must survive a power cut,
    /// e.g. on exit).
    pub fn hibernate_durable(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, true)
    }

    fn hibernate_inner(self, path: &Path, durable: bool) -> io::Result<Hibernated> {
        let old = match &self.backing {
            Backing::View { snap, .. } if snap.path.as_deref() == Some(path) => Some(snap),
            _ => None,
        };
        let compacting = old.is_some();
        if let Some(old) = old {
            let (h, base, len) = self.prepare();
            let p = unsafe { plan(h, base, len, Some(old)) };
            // Compact once garbage would outweigh the live data.
            if p.reused * 2 >= old.data_chunks {
                let opened;
                let f = match &self.backing {
                    Backing::View { file: Some(f), .. } if old.writable => f,
                    _ => {
                        opened = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
                        &opened
                    }
                };
                // Invalidate first: a crash part-way must not leave a valid mix of two states.
                write_at(&f, &[0; 16], old.file_len - 16)?;
                if durable {
                    f.sync_data()?;
                }
                let end = unsafe {
                    copy_dirty(&f, base, &p, old.data_chunks, durable)?;
                    write(&f, base, &p, old.file_len)?
                };
                if durable {
                    f.sync_data()?;
                }
                let writable = old.writable;
                let info = SnapInfo { slot: self.slot(), len, layout: p.layout, data_chunks: p.data_chunks, file_len: end };
                let mut this = self;
                let kept = match &mut this.backing {
                    Backing::View { file, .. } => file.take().map(|file| Kept { path: path.to_path_buf(), file, writable, info }),
                    _ => None,
                };
                return Ok(Hibernated { claim: this.release_later(), kept });
            }
        }
        let tmp = path.with_extension("tmp");
        let file = open_rwx(&tmp, true)?;
        let (claim, info) = self.write_full(&file, durable)?;
        if compacting {
            wait_released(claim.0, true); // a file with an open mapping cannot be replaced
        }
        std::fs::rename(&tmp, path)?;
        Ok(Hibernated { claim, kept: Some(Kept { path: path.to_path_buf(), file, writable: true, info }) })
    }

    /// Stamp the header for a snapshot; returns it with the slot base and the stored length.
    fn prepare(&self) -> (&'static mut Header, usize, usize) {
        let slot = self.slot();
        // Safety: the slot is mapped while `self` lives.
        let h = unsafe { header(slot) };
        h.platform = PLATFORM;
        h.page_size = PAGE as u32;
        h.build_id = build_id();
        h.code_addr = code_addr();
        let len = round_up(h.top, GRAN);
        (h, slot_base(slot), len)
    }

    /// `hibernate` into an open, empty, writable file: a sandboxed content process gets the
    /// handle from its broker and needs no file system access of its own.
    pub fn hibernate_to(self, f: File, durable: bool) -> io::Result<Hibernated> {
        Ok(Hibernated { claim: self.write_full(&f, durable)?.0, kept: None })
    }

    /// Write the whole snapshot into an empty file and release the arena.
    fn write_full(self, f: &File, durable: bool) -> io::Result<(Claim, SnapInfo)> {
        let (h, base, len) = self.prepare();
        // Safety: the slot is mapped and quiescent (module rules: between tasks).
        let p = unsafe { plan(h, base, len, None) };
        let end = unsafe { write(f, base, &p, 0)? };
        if durable {
            f.sync_all()?;
        }
        let info = SnapInfo { slot: self.slot(), len, layout: p.layout, data_chunks: p.data_chunks, file_len: end };
        Ok((self.release_later(), info))
    }
}

/// Header fields needed to validate a snapshot before mapping it.
pub(super) struct SnapInfo {
    slot: usize,
    len: usize,
    layout: SnapLayout,
    data_chunks: usize,
    file_len: u64,
}

/// Open a snapshot with execute access (revived JIT code pages run from the copy-on-write
/// view) and write access (in-place hibernate), or with `create` create it empty.
fn open_rwx(path: &Path, create: bool) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).access_mode(GENERIC_READ | GENERIC_WRITE | GENERIC_EXECUTE);
    if create {
        o.create(true).truncate(true);
    }
    o.open(path)
}

/// Open a snapshot to revive it: (file, writable). Falls back to read and execute access.
fn open_snapshot(path: &Path) -> io::Result<(File, bool)> {
    use std::os::windows::fs::OpenOptionsExt;
    match open_rwx(path, false) {
        Ok(f) => Ok((f, true)),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            Ok((std::fs::OpenOptions::new().read(true).access_mode(GENERIC_READ | GENERIC_EXECUTE).open(path)?, false))
        }
        Err(e) => Err(e),
    }
}

fn read_info(path: &Path) -> io::Result<(File, SnapInfo)> {
    read_info_from(open_snapshot(path)?.0, &path.display().to_string())
}

/// `read_info` for an open snapshot file (`name` is for error messages).
fn read_info_from(f: File, name: &str) -> io::Result<(File, SnapInfo)> {
    let file_len = f.metadata()?.len();
    let bad = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name}: {why}")));
    if file_len < (GRAN + 16) as u64 {
        return bad("truncated snapshot");
    }
    let mut buf = [0u8; HEADER_SIZE];
    read_at(&f, &mut buf, 0)?;
    // Safety: Header is plain data (integers only); the buffer is HEADER_SIZE bytes.
    let h = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const Header) };
    if h.magic != MAGIC || h.version != VERSION {
        return bad("not a sarko v4 snapshot");
    }
    if h.platform != PLATFORM || h.page_size != PAGE as u32 || h.build_id != build_id() || h.code_addr != code_addr() {
        return bad("snapshot was written by a different build");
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
        Ok(SnapLayout { runs, pages })
    })();
    let Ok(layout) = parsed else { return bad("corrupt table") };
    let data_chunks = table_off as usize / GRAN;
    let ordered = layout.runs.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0);
    let in_bounds = layout.runs.iter().all(|r| r.1 > 0 && (r.0 + r.1) * GRAN <= len && r.2 + r.1 <= data_chunks)
        && layout.pages.iter().all(|p| p.0 + p.1 <= len);
    if !ordered || !in_bounds || layout.runs.first().map(|r| (r.0, r.2)) != Some((0, 0)) {
        return bad("table does not match the data");
    }
    Ok((f, SnapInfo { slot, len, layout, data_chunks, file_len }))
}

impl Hibernated {
    /// Claim the slot recorded in a snapshot file (e.g. at session restore).
    pub fn open(path: &Path) -> io::Result<Hibernated> {
        let (_, info) = read_info(path)?;
        Ok(Hibernated { claim: Claim::exact(info.slot)?, kept: None })
    }

    pub fn slot(&self) -> usize {
        self.claim.0
    }

    /// Map the snapshot copy-on-write at its original address. Stored chunks load lazily from
    /// the file; skipped chunks are fresh zero (or reserved) memory; page protections are
    /// restored. Hibernating back to `path` later writes only what changed.
    pub fn revive(mut self, path: &Path) -> io::Result<Arena> {
        if let Some(k) = self.kept.take().filter(|k| k.path == path) {
            return self.map(k.file, k.info, Some(k.path), k.writable);
        }
        let (f, writable) = open_snapshot(path)?;
        let (file, info) = read_info_from(f, &path.display().to_string())?;
        self.map(file, info, Some(path.to_path_buf()), writable)
    }

    /// Claim the snapshot's slot and revive it from an open file (opened with read and
    /// execute access: revived JIT code runs from the view). For sandboxed content processes
    /// that get the handle from their broker.
    pub fn revive_from(f: File) -> io::Result<Arena> {
        let (file, info) = read_info_from(f, "snapshot")?;
        Hibernated { claim: Claim::exact(info.slot)?, kept: None }.map(file, info, None, false)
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
        wait_released(info.slot, false);
        let base = slot_base(info.slot);
        let mut views: Vec<usize> = Vec::new();
        let mut allocs: Vec<usize> = Vec::new();
        let fail = |views: &[usize], allocs: &[usize], mapping: Handle, e: io::Error| -> io::Error {
            unsafe {
                for &v in views {
                    UnmapViewOfFile(v as *const c_void);
                }
                for &a in allocs {
                    VirtualFree(a as *mut c_void, 0, MEM_RELEASE);
                }
                if !mapping.is_null() {
                    CloseHandle(mapping);
                }
            }
            e
        };
        unsafe {
            let fh = file.as_raw_handle() as Handle;
            let mapping = CreateFileMappingW(fh, std::ptr::null_mut(), PAGE_EXECUTE_WRITECOPY, 0, 0, std::ptr::null());
            if mapping.is_null() {
                return Err(io::Error::last_os_error());
            }
            // Regions covering [0, len): (start, end, is_view).
            let mut regions: Vec<(usize, usize, bool)> = Vec::new();
            let mut at = 0usize;
            let reserve = |lo: usize, hi: usize, allocs: &mut Vec<usize>| -> io::Result<()> {
                if hi > lo {
                    let p = VirtualAlloc((base + lo) as *mut c_void, hi - lo, MEM_RESERVE, PAGE_NOACCESS);
                    if p as usize != base + lo {
                        return Err(io::Error::last_os_error());
                    }
                    allocs.push(base + lo);
                }
                Ok(())
            };
            for &(g0, n, fc) in &info.layout.runs {
                let (lo, hi) = (g0 * GRAN, (g0 + n) * GRAN);
                if let Err(e) = reserve(at, lo, &mut allocs) {
                    return Err(fail(&views, &allocs, mapping, e));
                }
                if lo > at {
                    regions.push((at, lo, false));
                }
                let file_off = fc * GRAN;
                let v = MapViewOfFileEx(
                    mapping,
                    FILE_MAP_COPY | FILE_MAP_EXECUTE,
                    (file_off >> 32) as u32,
                    file_off as u32,
                    hi - lo,
                    (base + lo) as *mut c_void,
                );
                if v as usize != base + lo {
                    let e = io::Error::other(format!("cannot map snapshot chunk at {:#x}: {}", base + lo, io::Error::last_os_error()));
                    if !v.is_null() {
                        UnmapViewOfFile(v);
                    }
                    return Err(fail(&views, &allocs, mapping, e));
                }
                views.push(base + lo);
                regions.push((lo, hi, true));
                at = hi;
            }
            if let Err(e) = reserve(at, info.len, &mut allocs) {
                return Err(fail(&views, &allocs, mapping, e));
            }
            if info.len > at {
                regions.push((at, info.len, false));
            }
            if let Err(e) = reserve(info.len, SLOT_SIZE, &mut allocs) {
                return Err(fail(&views, &allocs, mapping, e));
            }
            // Restore page states.
            for &(off, plen, state) in &info.layout.pages {
                let end = off + plen;
                let first = regions.partition_point(|r| r.1 <= off);
                for &(rlo, rhi, is_view) in &regions[first..] {
                    if rlo >= end {
                        break;
                    }
                    let (lo, hi) = (off.max(rlo), end.min(rhi));
                    let addr = (base + lo) as *mut c_void;
                    let mut old = 0;
                    let ok = if is_view {
                        // Views start as execute-write-copy; narrow to the saved protection.
                        let want = if state == 0 { PAGE_NOACCESS } else { cow_form(state) };
                        want == PAGE_EXECUTE_WRITECOPY || VirtualProtect(addr, hi - lo, want, &mut old) != 0
                    } else if state != 0 {
                        !VirtualAlloc(addr, hi - lo, MEM_COMMIT, private_form(state)).is_null()
                    } else {
                        true
                    };
                    if !ok {
                        let e = io::Error::other(format!("cannot restore page state at {:#x}: {}", base + lo, io::Error::last_os_error()));
                        return Err(fail(&views, &allocs, mapping, e));
                    }
                }
            }
            header(info.slot).committed = info.len;
            let snap = Mapped { path, writable, layout: info.layout, data_chunks: info.data_chunks, file_len: info.file_len };
            Ok(Arena { claim: Some(self.claim), backing: Backing::View { file: Some(file), mapping, views, allocs, snap } })
        }
    }
}
