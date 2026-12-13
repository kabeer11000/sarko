//! One V8 world per process (process-per-tab). V8 keeps process-global state in C++ statics:
//! the platform, flags, the default IsolateGroup (read-only heap, code range bookkeeping),
//! embedded-blob pointers, the wasm engine, the JIT page registry, ICU, cppgc globals, once
//! flags. A revived isolate needs exactly the parent's values. So the reviving process
//! never initialises V8; it adopts the parent's whole V8 world:
//!
//! - `save` (parent, after the last V8 call, before hibernate): copies every byte of the
//!   exe's writable sections that belongs to V8 (rusty_v8.lib) (found with the linker map) into
//!   the arena, plus the committed pages of the pinned world region (the cppgc cage).
//! - `adopt` (child, after revive, before any V8 call): recreates the pinned region and
//!   writes the parent's bytes back over the child's statics.
//!
//! Words are classified in the parent: pointers into the slot, the pinned region or the
//! exe, and plain values, are adopted as they are. Pointers into a system DLL are relocated
//! by module (DLL bases change across reboots). Pointers into other process memory (heap,
//! stacks) were created by the child's own startup code (static constructors run before
//! main) and keep the child's value. If such a word is null in the child it is either a
//! plain value that looked like a pointer or state V8 created outside the arena (a bug); the
//! parent's value is taken and the report counts it as `ambiguous` for review.

use crate::arena::{self, slot_of};
use crate::pages;
use std::ffi::c_void;

/// Is a map "Lib:Object" entry part of V8? rusty_v8.lib reaches the link inside the v8
/// crate's rlib, so its C++ objects are "libv8-<hash>:<name>.obj" (the crate's own Rust
/// objects are ".rcgu.o"). V8 also links the temporal_rs/temporal_capi Rust crates.
fn is_v8(lib_obj: &str) -> bool {
    let (lib, obj) = lib_obj.split_once(':').unwrap_or((lib_obj, ""));
    (lib.starts_with("libv8-") && obj.ends_with(".obj")) || lib.starts_with("libtemporal")
}

#[derive(Clone, Copy, Debug)]
enum Fix {
    /// Keep the child's value (pointer into the child's own heap or stack).
    Keep,
    /// Pointer into a DLL: module index + offset.
    Reloc(u32, usize),
}

/// The saved world, allocated inside the arena (so it is part of the snapshot).
pub struct Saved {
    ranges: Vec<(usize, Vec<u8>)>,
    fixups: Vec<(usize, Fix)>,
    modules: Vec<String>,
    pinned_reservations: Vec<(usize, usize)>,
    pinned_pages: Vec<(usize, u32, Vec<u8>)>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub ranges: usize,
    pub bytes: usize,
    pub words_into_arena: usize,
    pub words_into_pinned: usize,
    pub words_into_exe: usize,
    pub relocated: usize,
    pub kept: usize,
    pub ambiguous: usize,
    pub pinned_committed: usize,
    /// Addresses of the `ambiguous` words (see `describe`).
    pub ambiguous_at: Vec<usize>,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> usize;
    fn GetCurrentProcess() -> *mut c_void;
    fn K32EnumProcessModules(p: *mut c_void, mods: *mut usize, cb: u32, needed: *mut u32) -> i32;
    fn K32GetModuleBaseNameW(p: *mut c_void, m: usize, name: *mut u16, n: u32) -> u32;
    fn K32GetModuleInformation(p: *mut c_void, m: usize, info: *mut [usize; 3], cb: u32) -> i32;
}

fn exe_base() -> usize {
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

/// Writable sections of the exe, except .tls (a per-thread template): (start, end).
fn writable_sections() -> Vec<(usize, usize)> {
    let base = exe_base();
    let rd32 = |off: usize| unsafe { std::ptr::read_unaligned((base + off) as *const u32) } as usize;
    let rd16 = |off: usize| unsafe { std::ptr::read_unaligned((base + off) as *const u16) } as usize;
    let pe = rd32(0x3c);
    let sec0 = pe + 24 + rd16(pe + 20);
    (0..rd16(pe + 6))
        .map(|i| sec0 + i * 40)
        .filter(|&s| rd32(s + 36) & 0x8000_0000 != 0)
        .filter(|&s| unsafe { std::slice::from_raw_parts((base + s) as *const u8, 8) } != b".tls\0\0\0\0")
        .map(|s| (base + rd32(s + 12), base + rd32(s + 12) + rd32(s + 8)))
        .collect()
}

/// The linker map written next to this exe's link output (`/MAP`), matched by timestamp.
fn find_map() -> std::io::Result<String> {
    let base = exe_base();
    let pe = unsafe { std::ptr::read_unaligned((base + 0x3c) as *const u32) } as usize;
    let stamp = format!("Timestamp is {:08x}", unsafe { std::ptr::read_unaligned((base + pe + 8) as *const u32) });
    let exe = std::env::current_exe()?;
    let dir = exe.parent().unwrap();
    let stem = exe.file_stem().unwrap().to_string_lossy().replace('-', "_");
    for d in [dir.to_path_buf(), dir.join("deps")] {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".map") && name.replace('-', "_").starts_with(&stem) {
                let text = std::fs::read_to_string(e.path())?;
                if text.lines().take(8).any(|l| l.contains(&stamp)) {
                    return Ok(text);
                }
            }
        }
    }
    Err(std::io::Error::other(format!("no linker map with '{stamp}' next to {}", exe.display())))
}

/// Byte ranges of the exe's writable sections that belong to V8: every symbol of
/// the map in a writable section owns the bytes up to the next symbol.
pub fn v8_ranges() -> std::io::Result<Vec<(usize, usize)>> {
    let map = find_map()?;
    let secs = writable_sections();
    let mut syms: Vec<(usize, bool)> = map
        .lines()
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            if t.len() < 4 || !t[0].contains(':') {
                return None;
            }
            let addr = usize::from_str_radix(t[2], 16).ok()?;
            secs.iter().any(|s| (s.0..s.1).contains(&addr)).then_some((addr, is_v8(t.last()?)))
        })
        .collect();
    syms.sort_unstable();
    syms.dedup_by_key(|s| s.0);
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (i, &(addr, v8)) in syms.iter().enumerate() {
        if !v8 {
            continue;
        }
        let sec_end = secs.iter().find(|s| (s.0..s.1).contains(&addr)).unwrap().1;
        let end = syms.get(i + 1).map_or(sec_end, |n| n.0.min(sec_end));
        match out.last_mut() {
            Some(r) if r.1 == addr => r.1 = end,
            _ => out.push((addr, end)),
        }
    }
    Ok(out)
}

fn modules() -> Vec<(String, usize, usize)> {
    let mut mods = vec![0usize; 1024];
    let mut needed = 0u32;
    let p = unsafe { GetCurrentProcess() };
    unsafe { K32EnumProcessModules(p, mods.as_mut_ptr(), (mods.len() * 8) as u32, &mut needed) };
    mods.truncate(needed as usize / 8);
    mods.into_iter()
        .map(|m| {
            let mut name = [0u16; 260];
            let n = unsafe { K32GetModuleBaseNameW(p, m, name.as_mut_ptr(), 260) } as usize;
            let mut info = [0usize; 3];
            unsafe { K32GetModuleInformation(p, m, &mut info, 24) };
            (String::from_utf16_lossy(&name[..n]), m, info[1] & 0xffff_ffff)
        })
        .collect()
}

/// Committed pages of the pinned world region, and its reservations.
fn pinned_layout() -> (Vec<(usize, usize)>, Vec<(usize, usize, u32)>) {
    let (mut res, mut pages_) = (Vec::new(), Vec::new());
    let mut at = pages::PINNED_BASE;
    while at < pages::PINNED_BASE + pages::PINNED_SIZE {
        let mi = pages::query(at);
        let end = (mi.base + mi.region_size).min(pages::PINNED_BASE + pages::PINNED_SIZE);
        if mi.state != 0x10000 && mi.alloc_base == at {
            // start of a reservation: find its end
            let mut e = end;
            loop {
                let n = pages::query(e);
                if n.alloc_base != at || n.state == 0x10000 {
                    break;
                }
                e = n.base + n.region_size;
            }
            res.push((at, e - at));
        }
        if mi.state == pages::MEM_COMMIT && mi.protect & 0x101 == 0 {
            pages_.push((at, end - at, mi.protect));
        }
        at = end;
    }
    (res, pages_)
}

/// Save this process's V8 world into the arena of `slot`. Call after the last V8 call,
/// right before hibernate. Returns the arena address of the saved world (also stored in
/// arena user word 2).
pub fn save(slot: usize) -> std::io::Result<Report> {
    let ranges = arena::outside(v8_ranges)?;
    let mods = arena::outside(modules);
    let exe = exe_base();
    let exe_end = mods.iter().find(|m| m.1 == exe).map_or(exe, |m| exe + m.2);
    let mut rep = Report { ranges: ranges.len(), ..Default::default() };
    let mut fixups: Vec<(usize, Fix)> = arena::outside(Vec::new);
    let mut used_mods: Vec<String> = arena::outside(Vec::new);
    let mut committed_cache: Vec<(usize, usize, bool)> = arena::outside(Vec::new);
    for &(lo, hi) in &ranges {
        rep.bytes += hi - lo;
        let mut a = lo.next_multiple_of(8);
        while a + 8 <= hi {
            let v = unsafe { *(a as *const usize) };
            a += 8;
            if !(0x10000..0x8000_0000_0000).contains(&v) {
                continue;
            }
            if slot_of(v) == Some(slot) {
                rep.words_into_arena += 1;
            } else if (pages::PINNED_BASE..pages::PINNED_BASE + pages::PINNED_SIZE).contains(&v) {
                rep.words_into_pinned += 1;
            } else if (exe..exe_end).contains(&v) {
                rep.words_into_exe += 1;
            } else if let Some(m) = mods.iter().find(|m| (m.1..m.1 + m.2).contains(&v)) {
                let idx = match used_mods.iter().position(|n| *n == m.0) {
                    Some(i) => i,
                    None => {
                        arena::outside(|| used_mods.push(m.0.clone()));
                        used_mods.len() - 1
                    }
                };
                arena::outside(|| fixups.push((a - 8, Fix::Reloc(idx as u32, v - m.1))));
                rep.relocated += 1;
            } else {
                let committed = match committed_cache.iter().find(|c| (c.0..c.1).contains(&v)) {
                    Some(c) => c.2,
                    None => {
                        let mi = pages::query(v);
                        let c = (mi.base, mi.base + mi.region_size, mi.state == pages::MEM_COMMIT);
                        arena::outside(|| committed_cache.push(c));
                        c.2
                    }
                };
                if committed {
                    arena::outside(|| fixups.push((a - 8, Fix::Keep)));
                    rep.kept += 1;
                }
            }
        }
    }
    let (pinned_reservations, pinned) = pinned_layout();
    let saved = arena::with_slot(slot, || {
        Box::new(Saved {
            ranges: ranges.iter().map(|&(lo, hi)| (lo, unsafe { std::slice::from_raw_parts(lo as *const u8, hi - lo) }.to_vec())).collect(),
            fixups: fixups.to_vec(),
            modules: used_mods.to_vec(),
            pinned_reservations: pinned_reservations.to_vec(),
            pinned_pages: pinned.iter().map(|&(a, n, p)| (a, p, unsafe { std::slice::from_raw_parts(a as *const u8, n) }.to_vec())).collect(),
        })
    });
    rep.pinned_committed = pinned.iter().map(|p| p.1).sum();
    *arena::user_word(slot, 2) = Box::into_raw(saved) as usize;
    Ok(rep)
}

/// Adopt the V8 world saved in the (revived) arena of `slot`. Call before any V8 call in
/// this process, after `hooks::install` and `pages::bind`.
pub fn adopt(slot: usize) -> std::io::Result<Report> {
    let w = *arena::user_word(slot, 2);
    if w == 0 {
        return Err(std::io::Error::other("arena holds no saved V8 world"));
    }
    let saved = unsafe { &*(w as *const Saved) };
    let mut rep = Report { ranges: saved.ranges.len(), ..Default::default() };
    // 1. The pinned world region (cppgc cage) at its address, with its committed pages.
    for &(a, n) in &saved.pinned_reservations {
        let p = unsafe { pages::VirtualAlloc(a as _, n, pages::MEM_RESERVE, pages::PAGE_NOACCESS) } as usize;
        if p != a {
            return Err(std::io::Error::other(format!("cannot reserve pinned region {a:#x}+{n:#x}: {}", std::io::Error::last_os_error())));
        }
    }
    for (a, prot, bytes) in &saved.pinned_pages {
        let (a, n) = (*a, bytes.len());
        unsafe {
            pages::VirtualAlloc(a as _, n, pages::MEM_COMMIT, pages::PAGE_READWRITE);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), a as *mut u8, n);
            let mut old = 0;
            pages::VirtualProtect(a as _, n, *prot, &mut old);
        }
        rep.pinned_committed += n;
    }
    // 2. The statics.
    let bases: Vec<usize> = arena::outside(|| {
        saved
            .modules
            .iter()
            .map(|m| {
                let wide: Vec<u16> = m.encode_utf16().chain([0]).collect();
                unsafe { GetModuleHandleW(wide.as_ptr()) }
            })
            .collect()
    });
    let child_values: Vec<usize> = arena::outside(|| saved.fixups.iter().map(|&(a, _)| unsafe { *(a as *const usize) }).collect());
    for (lo, bytes) in &saved.ranges {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), *lo as *mut u8, bytes.len()) };
        rep.bytes += bytes.len();
    }
    for (&(a, fix), &child) in saved.fixups.iter().zip(&child_values) {
        let v = match fix {
            Fix::Keep if child != 0 => {
                rep.kept += 1;
                child
            }
            Fix::Keep => {
                // Null in the child: either a plain value that happened to look like a
                // pointer (small integers hit low mapped regions), or state V8 created
                // outside the arena. Take the parent's value; `describe` lists them.
                rep.ambiguous += 1;
                rep.ambiguous_at.push(a);
                continue;
            }
            Fix::Reloc(m, rva) => {
                let base = bases[m as usize];
                if base == 0 {
                    return Err(std::io::Error::other(format!("module {} is not loaded", saved.modules[m as usize])));
                }
                rep.relocated += 1;
                base + rva
            }
        };
        unsafe { *(a as *mut usize) = v };
    }
    Ok(rep)
}

/// Map symbol (+offset) of each address, for diagnosis.
pub fn describe(addrs: &[usize]) -> Vec<String> {
    let Ok(map) = find_map() else { return vec![] };
    let mut syms: Vec<(usize, String)> = map
        .lines()
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            (t.len() >= 4 && t[0].contains(':')).then(|| Some((usize::from_str_radix(t[2], 16).ok()?, t[1].to_string())))?
        })
        .collect();
    syms.sort();
    addrs
        .iter()
        .map(|&a| {
            let i = syms.partition_point(|s| s.0 <= a);
            let s = if i > 0 { format!("{}+{:#x}", syms[i - 1].1, a - syms[i - 1].0) } else { "?".into() };
            format!("{a:#x} {s}")
        })
        .collect()
}
