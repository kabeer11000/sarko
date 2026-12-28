//! Rebase a revived arena whose snapshot was written while our exe or a system DLL sat at
//! another base. Windows picks new bases per boot (other OSes per exec; tasks/aslr.md), and
//! arenas hold pointers into both: vtables, function pointers, static data and JIT immediates
//! into the exe, plus CRT and system DLL handles and function pointers. Every value that
//! pointed into a moved image then moves by that image's delta.
//!
//! Snapshots record the exe (`code_addr`) and every loaded module (name, base, size, PE
//! timestamp; the snapshot table). A module loaded now with the same timestamp and size moves
//! by its delta. Another version (Windows Update) has no single delta: its base and named
//! exports are found again through the export list the old version left (`record_exports`);
//! any other pointer into it fails the revive, and the tab reloads from its URL.
//!
//! The scan is conservative: a stored word inside an old image range is taken for a pointer.
//! High-entropy ASLR bases (0x7FFx_xxxx_xxxx) are subnormals as doubles and 1.4e14 as
//! integers, so whole words of real data almost never fall in those windows. A u32 next to
//! padding can: the padding keeps the high half of a pointer that was there before, so the word
//! reads as {small integer, 0x7ff7}, inside an image that spans 0x7ff7_0000_0000. So a word in a
//! data page that points inside a function body is not moved (`in_body`), nor one that reads as
//! small one-byte fields beside padding and whose address nothing in the exe refers to
//! (`stale_data`). Data pages are scanned
//! per aligned word, executable pages (JIT code: the arena is over 2 GB from any image, so code
//! reaches images only through 64-bit immediates) at every byte offset. Free blocks are
//! patched too, harmlessly (and count as unresolved for an updated DLL: a stale word there
//! reloads the tab needlessly; ponytail, skip free blocks as `Arena::audit` does if it shows).
//!
//! ponytail: eager, at revive, over every stored page (react.dev: ~60 MB, tens of ms). Only
//! the first revive after a base moved pays it; the patched pages are dirty, so the next
//! hibernate stores them rebased. Upgrade path (tasks/aslr.md): offsets recorded at
//! hibernate (E), background file rebase after a reboot (G).

use super::*;
use std::sync::atomic::AtomicU64;

/// Last rebase in this process: (words patched, microseconds, modules with another version,
/// words that could not be moved), for selftests and logs.
pub static LAST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// An image range as it was when the snapshot was written, and how far it moved since.
#[derive(Clone)]
pub(super) struct Move {
    lo: usize,
    hi: usize,
    delta: isize,
    /// A DLL of another version: no single delta (`Remap`).
    remap: Option<std::sync::Arc<Remap>>,
    /// Our exe, not a DLL.
    exe: bool,
    /// The exe's functions (`os::functions`); empty for DLLs.
    funcs: &'static [[u32; 3]],
    /// The exe's data ranges and the addresses there it refers to (`os::data_refs`); None for DLLs.
    data: Option<&'static DataRefs>,
}

type DataRefs = (Vec<(usize, usize)>, Vec<u32>);

/// Whether `v` is three small bytes beside stale padding rather than a pointer into the exe's
/// data. A struct that ends in one-byte enums keeps the high part of a pointer that was there
/// before in its padding: {1, 1, 1, 0x70, 0x7ff6} is an address in read-only data. Moving it turned
/// the third byte, a border style of 1, into 0xbf, and painting jumped off its jump table
/// (tasks/aslr.md). A live pointer into data comes from code or data that names its target; one
/// computed from such a pointer (into the middle of a table) is only mistaken when its low three
/// bytes all happen to be small.
fn stale_data(m: &Move, v: usize) -> bool {
    let Some((ranges, refs)) = m.data else { return false };
    let rva = v - m.lo;
    v & 0xe0_e0e0 == 0 && ranges.iter().any(|r| (r.0..r.1).contains(&rva)) && refs.binary_search(&(rva as u32)).is_err()
}

/// Whether `rva` lies inside a function of the sorted table `funcs`, past its first byte. No live
/// data points there: such a word is a stale return address, or a u32 beside stale padding
/// (SlotMap's slot versions: moving those made DOM nodes vanish, tasks/aslr.md).
fn in_body(funcs: &[[u32; 3]], rva: usize) -> bool {
    // Most hits are sentinels in read-only data, after all code.
    if funcs.last().is_none_or(|f| rva >= f[1] as usize) {
        return false;
    }
    let i = funcs.partition_point(|f| f[0] as usize <= rva);
    i > 0 && funcs[i - 1][0] as usize != rva && rva < funcs[i - 1][1] as usize
}

/// Whether the exe's old range spans a 4 GB line that is not inside a function for `SMALL`
/// bytes: a small u32 beside stale padding then reads as a plausible pointer, and there are
/// hundreds per tab. Such a snapshot must not be rebased (the tab reloads with its page state).
/// ponytail: about 1% of bases on Windows, 2% where `os::functions` is empty, and integers of
/// `SMALL` or more can still be moved; clearing padding (or typed pointer offsets recorded at
/// hibernate) would lift both.
fn ambiguous(moves: &[Move]) -> bool {
    const SMALL: usize = 64;
    moves.iter().any(|m| {
        let line = (m.lo + 0xffff_ffff) & !0xffff_ffff; // `lo` itself when it is on a line
        m.exe && line <= m.hi && !(0..SMALL).all(|n| in_body(m.funcs, line - m.lo + n))
    })
}

/// An updated DLL: its base (a module handle) and named exports are found again.
pub(super) struct Remap {
    new_base: usize,
    /// Old export RVA -> address of the same name in the loaded version.
    by_rva: std::collections::HashMap<usize, usize>,
    /// The old version's writable sections (RVA ranges); empty when its export list is gone.
    rw: Vec<(usize, usize)>,
}

/// Read the loaded modules once ahead of the first revive (process start-up, off the revive
/// path; os::modules caches what it read).
pub fn warm() {
    drop(outside(os::modules));
}

/// Where export lists of the DLL versions this machine has run are kept (`record_exports`):
/// `<dir>/<name>-<stamp>-<size>.exports`, one "rva name" per line.
static EXPORTS_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

fn exports_file(dir: &std::path::Path, m: &Module) -> std::path::PathBuf {
    dir.join(format!("{}-{:08x}-{:x}.exports2", m.name, m.stamp, m.size))
}

/// Use `dir` for export lists and write the list of every loaded module version not seen
/// before, on a helper thread (a few ms per new version, nothing once written). A revive after
/// Windows Update reads the old version's list to find pointers again by name.
pub fn record_exports(dir: std::path::PathBuf) {
    let _ = EXPORTS_DIR.set(dir);
    outside(|| std::thread::Builder::new().name("dll-exports".into()).spawn(write_exports).ok());
}

fn write_exports() {
    let Some(dir) = EXPORTS_DIR.get() else { return };
    outside(|| {
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        for m in recorded_modules() {
            let path = exports_file(dir, &m);
            if path.exists() {
                continue;
            }
            let mut text = String::new();
            for (rva, name) in os::exports(m.base - test_shift()) {
                text += &format!("{rva:x} {name}\n");
            }
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    })
}

/// The remap of `old` (as recorded) onto `now`, another version of the same DLL.
fn remap(old: &Module, now: &Module) -> Remap {
    let (mut by_rva, mut rw) = (std::collections::HashMap::new(), Vec::new());
    if let Some(text) = EXPORTS_DIR.get().and_then(|d| std::fs::read_to_string(exports_file(d, old)).ok()) {
        for line in text.lines() {
            let Some((rva, name)) = line.split_once(' ') else { continue };
            let Ok(rva) = usize::from_str_radix(rva, 16) else { continue };
            if let Some(len) = name.strip_prefix("!rw:") {
                rw.extend(usize::from_str_radix(len, 16).ok().map(|len| (rva, rva + len)));
            } else if let Some(addr) = os::export_addr(now.base, name) {
                by_rva.insert(rva, addr);
            }
        }
    }
    Remap { new_base: now.base, by_rva, rw }
}

/// `os::data_refs`, read once and kept on the system heap (about 90 KB).
fn data_refs() -> &'static DataRefs {
    static REFS: std::sync::OnceLock<DataRefs> = std::sync::OnceLock::new();
    REFS.get_or_init(|| {
        outside(|| {
            let t = std::time::Instant::now();
            let refs = os::data_refs();
            log::info!(target: "arena", "rebase: {} data addresses the exe refers to, read in {:.1} ms", refs.1.len(), t.elapsed().as_secs_f64() * 1e3);
            refs
        })
    })
}

/// The moves that apply to a snapshot written with `code_addr` and `modules`, sorted.
pub(super) fn moves(code_addr: u64, modules: &[Module]) -> Vec<Move> {
    let mut out = Vec::new();
    let (lo, hi) = os::image();
    let delta = super::code_addr().wrapping_sub(code_addr) as isize;
    if delta != 0 {
        out.push(Move { lo: lo.wrapping_sub(delta as usize), hi: hi.wrapping_sub(delta as usize), delta, remap: None, exe: true, funcs: os::functions(), data: Some(data_refs()) });
    }
    let now = outside(os::modules);
    let mut other_version = 0;
    for m in modules {
        match now.iter().find(|n| n.name == m.name) {
            Some(n) if n.size == m.size && n.stamp == m.stamp => {
                if n.base != m.base {
                    out.push(Move { lo: m.base, hi: m.base + m.size, delta: n.base.wrapping_sub(m.base) as isize, remap: None, exe: false, funcs: &[], data: None });
                }
            }
            Some(n) => {
                other_version += 1;
                let r = outside(|| std::sync::Arc::new(remap(m, n)));
                out.push(Move { lo: m.base, hi: m.base + m.size, delta: 0, remap: Some(r), exe: false, funcs: &[], data: None });
            }
            None => {} // not loaded here: pointers into it are dead or the tab misbehaves
        }
    }
    LAST[2].store(other_version, Ordering::Relaxed);
    if !out.is_empty() {
        log::info!(target: "arena", "rebase: exe moved by {delta:#x}; {} module(s) moved, {other_version} of another version", out.len() - (delta != 0) as usize);
    }
    out.sort_by_key(|m| m.lo);
    out
}

/// Move every value inside a moved range. Returns how many could not be moved (pointers into
/// an updated DLL that are neither its base nor a named export): the arena must not run then.
///
/// Safety: the slot is mapped at `base` from a snapshot with `layout`, and nothing runs in it.
pub(super) unsafe fn rebase(base: usize, layout: &SnapLayout, moves: &[Move]) -> usize {
    let t = std::time::Instant::now();
    if ambiguous(moves) {
        log::warn!(target: "arena", "rebase: the old exe range spans a 4 GB line outside any function; the snapshot cannot be moved");
        return 1;
    }
    let (mut words, mut lost) = (0, 0);
    for &(off, len, state) in &layout.pages {
        if !readable(state) {
            continue;
        }
        // Only stored chunks hold data; the rest of a page run is fresh zero memory.
        for &(chunk, n, _) in &layout.runs {
            let (a, b) = (off.max(chunk * GRAN), (off + len).min((chunk + n) * GRAN));
            if a < b {
                // Safety: [a, b) is mapped and readable (caller; `readable(state)`).
                let (w, l) = unsafe { patch(base + a, b - a, state, moves) };
                words += w;
                lost += l;
            }
        }
    }
    LAST[0].store(words as u64, Ordering::Relaxed);
    LAST[1].store(t.elapsed().as_micros() as u64, Ordering::Relaxed);
    LAST[3].store(lost as u64, Ordering::Relaxed);
    lost
}

/// `rebase` over the live pages of a mapped slot (tests: simulate images that moved).
///
/// Safety: as for `rebase`; `top` bounds the slot's used part.
pub(super) unsafe fn rebase_live(base: usize, top: usize, moves: &[Move]) -> usize {
    // Safety: the query only reads the address-space layout.
    let pages = unsafe { os::query_pages(base, top) };
    // Safety: each run is mapped with the state the OS reports.
    pages.iter().filter(|p| readable(p.2)).map(|p| unsafe { patch(base + p.0, p.1, p.2, moves) }.0).sum()
}

/// The move whose old range holds `v` (`moves` sorted by `lo`).
fn find(moves: &[Move], v: usize) -> Option<&Move> {
    let i = moves.partition_point(|m| m.lo <= v).checked_sub(1)?;
    (v <= moves[i].hi).then(|| &moves[i])
}

fn is_exec(state: u32) -> bool {
    state & (PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
}

/// Values in `bytes` inside a moved range: (offset, new value) per hit, and how many could not
/// be moved. Aligned words only, unless `exec` (JIT code: every byte offset).
fn find_hits(bytes: &[u8], exec: bool, moves: &[Move]) -> (Vec<(usize, usize)>, usize) {
    let (Some(first), Some(last)) = (moves.first(), moves.last()) else { return (Vec::new(), 0) };
    let (min, max) = (first.lo, moves.iter().map(|m| m.hi).max().unwrap_or(last.hi));
    let (mut hits, mut lost) = (Vec::new(), 0);
    let mut i = 0;
    while i + 8 <= bytes.len() {
        let v = usize::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        if let Some(m) = (min..=max).contains(&v).then(|| find(moves, v)).flatten() {
            if !exec && (in_body(m.funcs, v - m.lo) || stale_data(m, v)) {
                i += 8;
                continue;
            }
            let new = match &m.remap {
                None => Some(v.wrapping_add(m.delta as usize)),
                Some(r) if v == m.lo => Some(r.new_base),
                Some(r) => r.by_rva.get(&(v - m.lo)).copied(),
            };
            // ponytail: an unresolved address in an updated DLL's code or read-only data is
            // taken for stale stack garbage (return addresses and the like in freed blocks and
            // padding; poisoning them leaves tabs working, tasks/aslr.md). Live state sits in
            // writable sections, so only those fail. A live read-only pointer would misbehave
            // later; record pointer offsets at hibernate if that ever shows up.
            let stale = |r: &Remap| !r.rw.is_empty() && !r.rw.iter().any(|&(a, b)| (a..b).contains(&(v - m.lo)));
            match (new, &m.remap) {
                (Some(n), _) => hits.push((i, n)),
                (None, Some(r)) if stale(r) => {}
                (None, _) => {
                    if lost < 4 {
                        // The words around it, to tell the structure holding it.
                        outside(|| {
                            let words = (i.saturating_sub(48)..(i + 56).min(bytes.len().saturating_sub(7))).step_by(8);
                            let around: Vec<String> = words.map(|k| format!("{:x}", usize::from_le_bytes(bytes[k..k + 8].try_into().unwrap()))).collect();
                            log::warn!(target: "arena", "rebase: no new address for {v:#x} (module {:#x} +{:#x}) at {:#x}; words around: {}", m.lo, v - m.lo, bytes.as_ptr() as usize + i, around.join(" "));
                        });
                    }
                    lost += 1
                }
            }
            i += 8;
        } else {
            i += if exec { 1 } else { 8 };
        }
    }
    (hits, lost)
}

/// Patch one page run with protection `state`; returns (values moved, values that could not be).
unsafe fn patch(addr: usize, len: usize, state: u32, moves: &[Move]) -> (usize, usize) {
    let exec = is_exec(state);
    let writable = state & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    // Find first, write after: pages without a hit stay clean views (no copy-on-write).
    // Safety: the run is mapped and readable (caller).
    let (hits, lost) = find_hits(unsafe { std::slice::from_raw_parts(addr as *const u8, len) }, exec, moves);
    let hits: Vec<(usize, usize)> = hits.into_iter().map(|(off, n)| (addr + off, n)).collect();
    if hits.is_empty() {
        return (0, lost);
    }
    // Read-only and execute-read runs (W^X JIT code) open for writing just for the patch.
    // Safety: the run is ours and mapped; protections are restored below.
    if !writable && !unsafe { os::protect(addr, len, if exec { PAGE_EXECUTE_WRITECOPY } else { PAGE_WRITECOPY }) } {
        return (0, lost + hits.len());
    }
    for &(p, new) in &hits {
        // Safety: writable now; unaligned for JIT immediates.
        unsafe { (p as *mut usize).write_unaligned(new) };
    }
    if !writable {
        // Safety: as above; read-only forms are the same for views and private pages.
        unsafe { os::protect(addr, len, state) };
    }
    // x86 keeps the instruction cache coherent; arm64 needs patched code flushed.
    // ponytail: Apple only; Linux/Android aarch64 add __clear_cache here when they land.
    #[cfg(target_vendor = "apple")]
    if exec {
        // Safety: the run is ours and mapped (above).
        unsafe { os::flush_icache(addr, len) };
    }
    (hits.len(), lost)
}

/// Per slot: a background file rebase (`start_file_rebase`) is running.
static REBASING: [std::sync::atomic::AtomicBool; MAX_SLOTS] = [const { std::sync::atomic::AtomicBool::new(false) }; MAX_SLOTS];
/// What a background rebase made the file record.
type Rebased = (u64, Vec<Module>, SnapLayout);
/// Per slot: the result of a finished background rebase.
static REBASED: [std::sync::Mutex<Option<Rebased>>; MAX_SLOTS] = [const { std::sync::Mutex::new(None) }; MAX_SLOTS];

/// Rebase the snapshot file `f` (described by `info`) on a helper thread if its images moved.
/// Only plain deltas: a snapshot pointing into an updated DLL is left to the revive, which
/// can refuse it.
pub(super) fn start_file_rebase(f: File, info: SnapInfo, writable: bool) {
    let moves = moves(info.code_addr, &info.modules);
    if moves.is_empty() || !writable || moves.iter().any(|m| m.remap.is_some()) || ambiguous(&moves) || REBASING[info.slot].swap(true, Ordering::AcqRel) {
        return;
    }
    let slot = info.slot;
    let job = move || {
        // One file at a time: a restore with many tabs must not read them all at once.
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let t = std::time::Instant::now();
        let r = rebase_file(&f, &info, &moves);
        match &r {
            Ok(Some(_)) => log::info!(target: "arena", "slot {slot}: snapshot file rebased in {:.1} ms", t.elapsed().as_secs_f64() * 1e3),
            Ok(None) => {}
            Err(e) => log::warn!(target: "arena", "slot {slot}: background rebase failed: {e}"),
        }
        *REBASED[slot].lock().unwrap_or_else(|e| e.into_inner()) = r.ok().flatten();
        REBASING[slot].store(false, Ordering::Release);
    };
    let spawned = outside(|| std::thread::Builder::new().name("arena-rebase".into()).spawn(job).is_ok());
    if !spawned {
        REBASING[slot].store(false, Ordering::Release);
    }
}

/// Before mapping `info`'s snapshot: wait for a background rebase of its slot and take what it
/// wrote, so the revive does not move the values a second time.
pub(super) fn finish_file_rebase(info: &mut SnapInfo) {
    while REBASING[info.slot].load(Ordering::Acquire) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if let Some((code, modules, layout)) = REBASED[info.slot].lock().unwrap_or_else(|e| e.into_inner()).take() {
        info.code_addr = code;
        info.modules = modules;
        info.layout = layout;
    }
}

/// Move the values of every stored run in the file, then record this process's exe and
/// modules. The footer is cleared first and written last: a crash part-way leaves a file that
/// fails to open (the tab reloads with its page state), never a half-moved one. Ok(None): the
/// new table would not fit (the revive rebases instead). Err also for a damaged file: moving
/// values would give damaged pages new checksums.
fn rebase_file(f: &File, info: &SnapInfo, moves: &[Move]) -> io::Result<Option<Rebased>> {
    let table_off = (info.data_chunks * GRAN) as u64;
    // Where the images are now (no test hooks: the values were just moved there).
    let now = outside(os::modules);
    let damaged = || io::Error::new(io::ErrorKind::InvalidData, "snapshot is damaged (page checksums do not match)");
    let mut new_sums = info.layout.sums.get().ok_or_else(damaged)?.clone();
    let table = encode_table(&info.layout, &now);
    if table_off + table.len() as u64 + 16 > info.file_len {
        return Ok(None);
    }
    write_at(f, &[0; 16], info.file_len - 16)?;
    let mut at_sum = 0; // index of the run's first page in the sums
    for &(g0, n, fc) in &info.layout.runs {
        let mut buf = vec![0u8; n * GRAN];
        read_at(f, &mut buf, (fc * GRAN) as u64)?;
        let base = g0 * GRAN;
        let run_sums = new_sums.get_mut(at_sum..at_sum + n * sums::PER_CHUNK).ok_or_else(damaged)?;
        at_sum += run_sums.len();
        for (pi, (page, &want)) in buf.chunks_exact(PAGE).zip(run_sums.iter()).enumerate() {
            if readable(info.layout.state_at(base + pi * PAGE)) && sums::sum(page) != want {
                return Err(damaged());
            }
        }
        let mut changed = vec![false; n * GRAN / PAGE];
        // Same page-state segments as the in-memory scan: contiguous, so a JIT immediate that
        // crosses a page is found.
        let mut at = 0;
        while at < buf.len() {
            let state = info.layout.state_at(base + at);
            let mut end = at + PAGE;
            while end < buf.len() && info.layout.state_at(base + end) == state {
                end += PAGE;
            }
            if readable(state) {
                let (hits, _) = find_hits(&buf[at..end], is_exec(state), moves);
                for (off, new) in hits {
                    let p = at + off;
                    buf[p..p + 8].copy_from_slice(&new.to_le_bytes());
                    changed[p / PAGE] = true;
                    changed[(p + 7) / PAGE] = true;
                }
            }
            at = end;
        }
        let mut pi = 0;
        while pi < changed.len() {
            if !changed[pi] {
                pi += 1;
                continue;
            }
            let start = pi;
            while pi < changed.len() && changed[pi] {
                pi += 1;
            }
            for (s, page) in run_sums[start..pi].iter_mut().zip(buf[start * PAGE..pi * PAGE].chunks_exact(PAGE)) {
                *s = sums::sum(page);
            }
            write_at(f, &buf[start * PAGE..pi * PAGE], (fc * GRAN + start * PAGE) as u64)?;
        }
    }
    let code = super::code_addr();
    let code_at = std::mem::offset_of!(Header, code_addr);
    write_at(f, &code.to_le_bytes(), code_at as u64)?;
    // The header's page changed with it.
    let mut page = vec![0u8; PAGE];
    read_at(f, &mut page, 0)?;
    new_sums[0] = sums::sum(&page);
    let layout = SnapLayout { sums: sums::ready(new_sums), ..info.layout.clone() };
    let mut table = encode_table(&layout, &now);
    table.resize((info.file_len - table_off - 16) as usize, 0);
    table.extend(table_off.to_le_bytes());
    table.extend(FOOTER_MAGIC.to_le_bytes());
    write_at(f, &table, table_off)?;
    f.sync_data()?;
    Ok(Some((code, now, layout)))
}

/// Test hook `SARKO_TEST_DLL_SHIFT=<hex>`: a hibernation records every module that much
/// higher and moves the arena's pointers into modules by it, as if written in a boot where
/// the DLLs sat there. A revive must move them back (the reboot stand-in of the selftests).
pub(super) fn test_shift() -> usize {
    static SHIFT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *SHIFT.get_or_init(|| outside(|| std::env::var("SARKO_TEST_DLL_SHIFT").ok().and_then(|v| usize::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0)))
}

/// Test hook `SARKO_TEST_DLL_UPDATE`: snapshots record every module as another version (as
/// after Windows Update), so a revive must remap through the export lists.
fn test_update() -> u32 {
    static BUMP: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BUMP.get_or_init(|| outside(|| std::env::var_os("SARKO_TEST_DLL_UPDATE").is_some() as u32))
}

/// Apply `test_shift` to the live slot before it is written.
///
/// Safety: as for `rebase_live`.
pub(super) unsafe fn apply_test_shift(base: usize, top: usize) {
    let shift = test_shift();
    if shift == 0 {
        return;
    }
    let mut ms: Vec<Move> = outside(os::modules).iter().map(|m| Move { lo: m.base, hi: m.base + m.size, delta: shift as isize, remap: None, exe: false, funcs: &[], data: None }).collect();
    ms.sort_by_key(|m| m.lo);
    // Safety: forwarded.
    unsafe { rebase_live(base, top, &ms) };
}

/// The module list as stored in the snapshot table: u32 count, then per module u64 base,
/// u32 size, u32 timestamp, u32 name length, name bytes.
pub(super) fn encode_modules(out: &mut Vec<u8>, mods: &[Module]) {
    out.extend((mods.len() as u32).to_le_bytes());
    for m in mods {
        out.extend((m.base as u64).to_le_bytes());
        out.extend((m.size as u32).to_le_bytes());
        out.extend(m.stamp.to_le_bytes());
        out.extend((m.name.len() as u32).to_le_bytes());
        out.extend(m.name.as_bytes());
    }
}

/// The modules a snapshot written now records (test hooks applied).
pub(super) fn recorded_modules() -> Vec<Module> {
    let (shift, bump) = (test_shift(), test_update());
    outside(|| os::modules().into_iter().map(|m| Module { base: m.base + shift, stamp: m.stamp.wrapping_add(bump), ..m }).collect())
}

/// Parse `encode_modules` output; an empty slice (older files: zero padding) is no modules.
pub(super) fn decode_modules(b: &[u8]) -> Option<Vec<Module>> {
    let mut at = 0;
    let mut take = |n: usize| -> Option<&[u8]> {
        let s = b.get(at..at + n)?;
        at += n;
        Some(s)
    };
    let u32_ = |s: &[u8]| u32::from_le_bytes(s.try_into().unwrap());
    let Some(n) = take(4).map(u32_) else { return Some(Vec::new()) };
    let mut out = Vec::with_capacity((n as usize).min(4096));
    for _ in 0..n {
        let base = u64::from_le_bytes(take(8)?.try_into().unwrap()) as usize;
        let size = u32_(take(4)?) as usize;
        let stamp = u32_(take(4)?);
        let len = u32_(take(4)?) as usize;
        let name = String::from_utf8(take(len)?.to_vec()).ok()?;
        out.push(Module { name, base, size, stamp });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: usize = 0x7ff7_0000_0000;

    /// The exe loaded 0x2000 below a 4 GB line, with one function over [line - 0x10, line + 0x100).
    fn exe_move() -> Move {
        Move { lo: LINE - 0x2000, hi: LINE + 0x4000, delta: -0x4166_0000, remap: None, exe: true, funcs: &[[0x1000, 0x1080, 0], [0x1ff0, 0x2100, 0]], data: None }
    }

    #[test]
    fn small_fields_beside_stale_padding_are_not_moved() {
        // Data at RVA 0x3000000 (code before it, a blob nothing names piecewise after it); the exe
        // refers to +0x10101. Old base 0x7ff66c750000: these words are {1, 1, 1..}.
        let data: &'static DataRefs = Box::leak(Box::new((vec![(0x300_0000, 0x500_0000)], vec![0x38c_0101])));
        let lo = 0x7ff6_6c75_0000;
        let moves = [Move { lo, hi: lo + 0x600_0000, delta: 0x1_07be_0000, remap: None, exe: true, funcs: &[], data: Some(data) }];
        let words = [
            0x7ff6_7001_0101usize, // referred to: a pointer
            0x7ff6_7001_0100,      // {0, 1, 1}: three one-byte fields
            0x7ff6_7000_0000,      // {0, 0, 0}
            0x7ff6_7001_2001,      // not all small
            0x7ff6_7201_0100,      // in the blob
            0x7ff6_6c75_0000,      // the exe's own handle
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let hits: Vec<usize> = find_hits(&bytes, false, &moves).0.iter().map(|h| h.0 / 8).collect();
        assert_eq!(hits, [0, 3, 4, 5]);
        assert_eq!(find_hits(&bytes, true, &moves).0.len(), words.len());
    }

    #[test]
    fn integers_beside_stale_padding_are_not_moved() {
        let moves = [exe_move()];
        let moved = |v: usize| v.wrapping_add(moves[0].delta as usize);
        // Slot versions 0 and 1 beside a stale 0x7ff7, a function, read-only data, a leaf function
        // the table does not list, one past a function's end.
        let words = [LINE, LINE + 1, LINE - 0x10, LINE + 0x3000, LINE - 0x2000 + 0x1100, LINE + 0x100];
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let (hits, lost) = find_hits(&bytes, false, &moves);
        assert_eq!(hits, (2..6).map(|i| (i * 8, moved(words[i]))).collect::<Vec<_>>());
        assert_eq!(lost, 0);
        // JIT immediates have no padding: all of them move.
        assert_eq!(find_hits(&bytes, true, &moves).0.len(), words.len());
    }

    #[test]
    fn a_4gb_line_outside_functions_is_refused() {
        assert!(!ambiguous(&[exe_move()]));
        assert!(ambiguous(&[Move { funcs: &[[0x1000, 0x1080, 0]], ..exe_move() }]));
        // A base exactly on a line: small integers point into the PE header.
        assert!(ambiguous(&[Move { lo: LINE, hi: LINE + 0x6000, ..exe_move() }]));
        // A function ending just above the line leaves larger small integers outside it.
        assert!(ambiguous(&[Move { funcs: &[[0x1ff0, 0x2014, 0]], ..exe_move() }]));
        assert!(!ambiguous(&[Move { exe: false, funcs: &[], ..exe_move() }]));
    }

    #[cfg(windows)]
    #[test]
    fn the_exe_lists_its_functions_in_order() {
        let f = os::functions();
        assert!(f.len() > 100 && f.is_sorted_by_key(|f| f[0]));
        // A frame of its own: a release build turns simpler functions into leaves, which have no
        // entry (this test sampled one and failed there).
        #[inline(never)]
        fn framed() {
            std::hint::black_box(&mut [0u8; 8192]);
        }
        framed();
        let rva = framed as fn() as usize - os::image().0;
        assert!(!in_body(f, rva) && in_body(f, rva + 1));
    }
}
