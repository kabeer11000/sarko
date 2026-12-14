//! Snapshot format v3: hibernate an arena to a file and revive it copy-on-write at its
//! address (tasks/snapshot-format.md).

use super::*;

// Snapshot format v3
//
//   [stored 64 KiB chunks, in address order; chunk 0 (with the Header) always first]
//   [table: u32 n_runs, (u32 first_chunk, u32 chunk_count) * n_runs,
//           u32 n_page_runs, (u32 first_page, u32 page_count, u32 state) * n_page_runs]
//   [footer: u64 table_offset, u64 FOOTER_MAGIC]
//
// A chunk is stored only if it holds readable, non-zero bytes outside free large blocks.
// Skipped chunks cost nothing on disk and are restored as zero (or reserved) memory, so
// never-committed reservations (e.g. a JS engine's address-space cages) and freed memory are
// free on any filesystem, including exFAT which has no sparse files.
// `state` is 0 for never-committed pages, otherwise the page protection, reapplied on revive.
// ponytail: whole snapshot rewritten on each hibernate; NTFS sparse files / APFS clonefile /
// ZFS-btrfs reflinks / dirty-page incremental writes are listed in tasks/snapshot-format.md.

const PAGE_RW: u32 = PAGE_READWRITE;

/// Protection to use for a page of a copy-on-write file view.
fn cow_form(state: u32) -> u32 {
    match state & 0xff {
        PAGE_READWRITE | PAGE_WRITECOPY => PAGE_WRITECOPY,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => PAGE_EXECUTE_WRITECOPY,
        p => p | (state & PAGE_GUARD),
    }
}

/// Protection to use for a page of private (VirtualAlloc) memory.
fn private_form(state: u32) -> u32 {
    match state & 0xff {
        PAGE_WRITECOPY => PAGE_READWRITE,
        PAGE_EXECUTE_WRITECOPY => PAGE_EXECUTE_READWRITE,
        p => p | (state & PAGE_GUARD),
    }
}

struct SnapLayout {
    runs: Vec<(usize, usize)>,         // (first chunk, count) of stored chunks
    pages: Vec<(usize, usize, u32)>,   // (offset, len, state), covering [0, len)
}

impl SnapLayout {
    fn state_at(&self, off: usize) -> u32 {
        let i = self.pages.partition_point(|p| p.0 + p.1 <= off);
        self.pages.get(i).map_or(0, |p| p.2)
    }
}

unsafe fn snapshot_layout(h: &Header, base: usize, len: usize) -> SnapLayout {
    // Page states from the OS.
    let mut pages: Vec<(usize, usize, u32)> = Vec::new();
    let mut at = 0;
    while at < len {
        let mut mi = MemInfo::default();
        let ok = unsafe { VirtualQuery((base + at) as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
        let end = if ok == 0 { len } else { (mi.base + mi.region_size - base).min(len) };
        let state = if ok != 0 && mi.state == MEM_COMMIT { mi.protect } else { 0 };
        match pages.last_mut() {
            Some(last) if last.2 == state && last.0 + last.1 == at => last.1 += end - at,
            _ => pages.push((at, end - at, state)),
        }
        at = end;
    }
    // Interiors of free large blocks hold nothing worth saving (the [next, size] node at
    // the block start is kept).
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
    let layout = SnapLayout { runs: Vec::new(), pages };
    let in_free = |off: usize| {
        let i = free.partition_point(|f| f.1 <= off);
        free.get(i).is_some_and(|f| f.0 <= off && off + PAGE <= f.1)
    };
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut g = 0;
    while g < len / GRAN {
        // Skip whole chunks inside one unreadable page run (e.g. a JS engine's reserved-only
        // JIT pool: 2 GiB would otherwise cost half a million page checks).
        if g > 0 {
            let i = layout.pages.partition_point(|p| p.0 + p.1 <= g * GRAN);
            if let Some(&(off, plen, state)) = layout.pages.get(i) {
                let end = (off + plen) / GRAN;
                if !readable(state) && end > g {
                    g = end;
                    continue;
                }
            }
        }
        let keep = g == 0
            || (0..GRAN / PAGE).any(|pi| {
                let off = g * GRAN + pi * PAGE;
                if !readable(layout.state_at(off)) || in_free(off) {
                    return false;
                }
                let words = unsafe { std::slice::from_raw_parts((base + off) as *const u64, PAGE / 8) };
                words.iter().any(|&w| w != 0)
            });
        if keep {
            match runs.last_mut() {
                Some(r) if r.0 + r.1 == g => r.1 += 1,
                _ => runs.push((g, 1)),
            }
        }
        g += 1;
    }
    SnapLayout { runs, ..layout }
}

/// Header fields needed to validate a snapshot before mapping it.
struct SnapInfo {
    slot: usize,
    len: usize,
    layout: SnapLayout,
}

fn read_info(path: &Path) -> io::Result<(File, SnapInfo)> {
    use std::os::windows::fs::OpenOptionsExt;
    // Execute access lets revived JIT code pages run from the copy-on-write view.
    let f = std::fs::OpenOptions::new().read(true).access_mode(GENERIC_READ | GENERIC_EXECUTE).open(path)?;
    read_info_from(f, &path.display().to_string())
}

/// `read_info` for an open snapshot file (`name` is for error messages).
fn read_info_from(mut f: File, name: &str) -> io::Result<(File, SnapInfo)> {
    use std::io::{Seek, SeekFrom};
    let file_len = f.metadata()?.len() as usize;
    let bad = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name}: {why}")));
    if file_len < GRAN + 16 {
        return bad("truncated snapshot");
    }
    let mut buf = [0u8; HEADER_SIZE];
    f.read_exact(&mut buf)?;
    let h = unsafe { &*(buf.as_ptr() as *const Header) };
    if h.magic != MAGIC || h.version != VERSION {
        return bad("not a sarko v3 snapshot");
    }
    if h.build_id != build_id() || h.code_addr != code_addr() {
        return bad("snapshot was written by a different build");
    }
    let slot = h.slot as usize;
    let len = round_up(h.top, GRAN);
    if slot >= MAX_SLOTS || len > SLOT_SIZE || len < GRAN {
        return bad("corrupt header");
    }
    let mut footer = [0u8; 16];
    f.seek(SeekFrom::End(-16))?;
    f.read_exact(&mut footer)?;
    let table_off = u64::from_le_bytes(footer[0..8].try_into().unwrap()) as usize;
    if u64::from_le_bytes(footer[8..16].try_into().unwrap()) != FOOTER_MAGIC || table_off > file_len - 16 {
        return bad("corrupt footer");
    }
    let mut table = vec![0u8; file_len - 16 - table_off];
    f.seek(SeekFrom::Start(table_off as u64))?;
    f.read_exact(&mut table)?;
    f.seek(SeekFrom::Start(0))?;
    let mut rd = table.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap()) as usize);
    let mut next = || rd.next().ok_or(());
    let parsed = (|| -> Result<SnapLayout, ()> {
        let n = next()?;
        let mut runs = Vec::with_capacity(n);
        for _ in 0..n {
            runs.push((next()?, next()?));
        }
        let m = next()?;
        let mut pages = Vec::with_capacity(m);
        for _ in 0..m {
            pages.push((next()? * PAGE, next()? * PAGE, next()? as u32));
        }
        Ok(SnapLayout { runs, pages })
    })();
    let Ok(layout) = parsed else { return bad("corrupt table") };
    let stored: usize = layout.runs.iter().map(|r| r.1).sum();
    let in_bounds = layout.runs.iter().all(|r| (r.0 + r.1) * GRAN <= len) && layout.pages.iter().all(|p| p.0 + p.1 <= len);
    if stored * GRAN != table_off || !in_bounds || layout.runs.first().map(|r| r.0) != Some(0) {
        return bad("table does not match the data");
    }
    Ok((f, SnapInfo { slot, len, layout }))
}

impl Hibernated {
    /// Claim the slot recorded in a snapshot file (e.g. at session restore).
    pub fn open(path: &Path) -> io::Result<Hibernated> {
        let (_, info) = read_info(path)?;
        Ok(Hibernated { claim: Claim::exact(info.slot)? })
    }

    pub fn slot(&self) -> usize {
        self.claim.0
    }

    /// Map the snapshot copy-on-write at its original address. Stored chunks load lazily from
    /// the file; skipped chunks are fresh zero (or reserved) memory; page protections are
    /// restored.
    pub fn revive(self, path: &Path) -> io::Result<Arena> {
        let (file, info) = read_info(path)?;
        self.map(file, info)
    }

    /// Claim the snapshot's slot and revive it from an open file (opened with read and
    /// execute access: revived JIT code runs from the view). For sandboxed content processes
    /// that get the handle from their broker.
    pub fn revive_from(f: File) -> io::Result<Arena> {
        let (file, info) = read_info_from(f, "snapshot")?;
        Hibernated { claim: Claim::exact(info.slot)? }.map(file, info)
    }

    /// `revive` from an open file, for a caller that already holds the slot.
    pub fn revive_file(self, f: File) -> io::Result<Arena> {
        let (file, info) = read_info_from(f, "snapshot")?;
        self.map(file, info)
    }

    fn map(self, file: File, info: SnapInfo) -> io::Result<Arena> {
        if info.slot != self.claim.0 {
            return Err(io::Error::other("snapshot belongs to another slot"));
        }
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
            let mut file_off = 0usize;
            let mut at = 0usize;
            let mut reserve = |lo: usize, hi: usize, allocs: &mut Vec<usize>| -> io::Result<()> {
                if hi > lo {
                    let p = VirtualAlloc((base + lo) as *mut c_void, hi - lo, MEM_RESERVE, PAGE_NOACCESS);
                    if p as usize != base + lo {
                        return Err(io::Error::last_os_error());
                    }
                    allocs.push(base + lo);
                }
                Ok(())
            };
            for &(g0, n) in &info.layout.runs {
                let (lo, hi) = (g0 * GRAN, (g0 + n) * GRAN);
                if let Err(e) = reserve(at, lo, &mut allocs) {
                    return Err(fail(&views, &allocs, mapping, e));
                }
                if lo > at {
                    regions.push((at, lo, false));
                }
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
                file_off += hi - lo;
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
            let _ = PAGE_RW;
            Ok(Arena { claim: Some(self.claim), backing: Backing::View { _file: file, mapping, views, allocs } })
        }
    }
}

impl Arena {
    /// Write the arena to `path` and unmap it. Must be called between tasks. The file is
    /// in the OS cache but not flushed: fine for reviving within this boot.
    pub fn hibernate(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, false)
    }

    /// Like `hibernate`, but flushed to disk (for snapshots that must survive a power cut,
    /// e.g. on exit).
    pub fn hibernate_durable(self, path: &Path) -> io::Result<Hibernated> {
        self.hibernate_inner(path, true)
    }

    fn hibernate_inner(self, path: &Path, durable: bool) -> io::Result<Hibernated> {
        let tmp = path.with_extension("tmp");
        let h = self.hibernate_to(File::create(&tmp)?, durable)?;
        std::fs::rename(&tmp, path)?;
        Ok(h)
    }

    /// `hibernate` into an open, empty, writable file: a sandboxed content process gets the
    /// handle from its broker and needs no file system access of its own.
    pub fn hibernate_to(self, f: File, durable: bool) -> io::Result<Hibernated> {
        let slot = self.slot();
        let base = slot_base(slot);
        let h = unsafe { header(slot) };
        h.build_id = build_id();
        h.code_addr = code_addr();
        let len = round_up(h.top, GRAN);
        let snap = unsafe { snapshot_layout(h, base, len) };
        let mut w = io::BufWriter::with_capacity(1 << 20, f);
        let mut chunk = vec![0u8; GRAN];
        for &(g0, n) in &snap.runs {
            for g in g0..g0 + n {
                // Unreadable pages (uncommitted, no-access) are written as zeros.
                for (pi, page) in chunk.chunks_exact_mut(PAGE).enumerate() {
                    let off = g * GRAN + pi * PAGE;
                    if readable(snap.state_at(off)) {
                        page.copy_from_slice(unsafe { std::slice::from_raw_parts((base + off) as *const u8, PAGE) });
                    } else {
                        page.fill(0);
                    }
                }
                w.write_all(&chunk)?;
            }
        }
        let table_off = (snap.runs.iter().map(|r| r.1).sum::<usize>() * GRAN) as u64;
        let mut table = Vec::new();
        table.extend((snap.runs.len() as u32).to_le_bytes());
        for &(g0, n) in &snap.runs {
            table.extend((g0 as u32).to_le_bytes());
            table.extend((n as u32).to_le_bytes());
        }
        table.extend((snap.pages.len() as u32).to_le_bytes());
        for &(off, plen, state) in &snap.pages {
            table.extend(((off / PAGE) as u32).to_le_bytes());
            table.extend(((plen / PAGE) as u32).to_le_bytes());
            table.extend(state.to_le_bytes());
        }
        table.extend(table_off.to_le_bytes());
        table.extend(FOOTER_MAGIC.to_le_bytes());
        w.write_all(&table)?;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        if durable {
            f.sync_all()?;
        }
        drop(f);
        let claim = self.release();
        Ok(Hibernated { claim })
    }
}
