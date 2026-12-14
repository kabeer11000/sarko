//! `Arena::audit`: scan an arena for pointers that leave it (invariant 2), classify them by
//! target (heap, mapped file, DLL) and name the target.

use super::*;

/// Start addresses of every allocated block in every process heap, sorted.
fn heap_block_starts() -> Vec<usize> {
    const BUSY: u16 = 0x0004;
    let mut heaps = vec![std::ptr::null_mut(); 256];
    let n = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) } as usize;
    let mut out = Vec::new();
    for &h in &heaps[..n.min(heaps.len())] {
        unsafe {
            HeapLock(h);
            let mut e: HeapEntry = std::mem::zeroed();
            while HeapWalk(h, &mut e) != 0 {
                if e.flags & BUSY != 0 {
                    out.push(e.data);
                }
            }
            HeapUnlock(h);
        }
    }
    out.sort_unstable();
    out
}


impl Arena {
    /// Conservatively scan the live allocations of this arena for words that point outside
    /// it, other than into our own executable image. Those are invariant violations: they
    /// dangle after a revive in another process (heap, mapped files) or after a reboot
    /// (system DLL images, whose base is randomised per boot).
    pub fn audit(&self) -> Audit {
        let slot = self.slot();
        let base = slot_base(slot);
        let h = unsafe { header(slot) };
        // Free blocks hold stale data; skip them.
        let mut free: Vec<(usize, usize)> = Vec::new();
        for (c, &head) in h.free.iter().enumerate() {
            let mut b = head;
            while b != 0 {
                free.push((b, b + CLASSES[c]));
                b = unsafe { *(b as *const usize) };
            }
        }
        let mut b = h.large;
        while b != 0 {
            let size = unsafe { *((b + 8) as *const usize) };
            free.push((b, b + size));
            b = unsafe { *(b as *const usize) };
        }
        free.sort_unstable();
        let exe = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let mut regions: Vec<(usize, usize, u32, usize)> = Vec::new(); // start, end, kind, alloc_base
        let mut report = Audit::default();
        let mut heap_blocks: Option<Vec<usize>> = None;
        let mut fi = 0;
        let mut addr = base + HEADER_SIZE;
        let end = base + h.top;
        let mut readable_until = 0usize;
        while addr + 8 <= end {
            while fi < free.len() && free[fi].1 <= addr {
                fi += 1;
            }
            if fi < free.len() && free[fi].0 <= addr {
                addr = free[fi].1;
                continue;
            }
            // Skip decommitted / no-access ranges (e.g. left by a JS engine inside the slot).
            if addr >= readable_until {
                let mut mi = MemInfo::default();
                let ok = unsafe { VirtualQuery(addr as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
                if ok == 0 {
                    break;
                }
                let region_end = mi.base + mi.region_size;
                if mi.state != MEM_COMMIT || !readable(mi.protect) {
                    addr = region_end;
                    continue;
                }
                readable_until = region_end;
            }
            let v = unsafe { *(addr as *const usize) };
            addr += 8;
            // Real object pointers are 8-aligned; this filters most small integers that
            // happen to fall in low mapped regions.
            if v % 8 != 0 || !(0x10000..0x8000_0000_0000).contains(&v) || slot_of(v).is_some() {
                continue;
            }
            let region = match regions.iter().find(|r| v >= r.0 && v < r.1) {
                Some(r) => *r,
                None => {
                    let mut mi = MemInfo::default();
                    let ok = unsafe { VirtualQuery(v as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
                    if ok == 0 || mi.state != MEM_COMMIT {
                        continue;
                    }
                    let r = (mi.base, mi.base + mi.region_size, mi.kind, mi.alloc_base);
                    regions.push(r);
                    r
                }
            };
            let label = describe(region.2, region.3, v);
            let kind = match region.2 {
                MEM_IMAGE if region.3 == exe => continue,
                MEM_IMAGE => "dll",
                // Anonymous sections and the system locale tables sit at low addresses
                // where small integers land; too ambiguous to call a violation.
                MEM_MAPPED if label.ends_with("(anonymous)") || label.to_ascii_lowercase().ends_with(".nls") => {
                    report.noise += 1;
                    continue;
                }
                MEM_MAPPED => "mapped",
                MEM_PRIVATE => {
                    let blocks = heap_blocks.get_or_insert_with(heap_block_starts);
                    // A real pointer to a heap object is (near) the start of a live block.
                    let i = blocks.partition_point(|&b| b <= v);
                    if i == 0 || v - blocks[i - 1] > 64 {
                        report.noise += 1;
                        continue;
                    }
                    "heap"
                }
                _ => "other",
            };
            *report.counts.entry(kind).or_default() += 1;
            *report.targets.entry(label).or_default() += 1;
            // Callers confirm heap hits by offset (e2e::real_heap_hits): keep all of them.
            if report.samples.len() < 40 || kind == "heap" {
                report.samples.push((addr - 8 - base, v, kind));
            }
        }
        report
    }
}

/// Result of `Arena::audit`.
#[derive(Default, Debug)]
pub struct Audit {
    /// Outside pointers by region kind: "heap", "mapped", "dll", "other".
    pub counts: std::collections::BTreeMap<&'static str, usize>,
    /// Outside pointers by target (module or mapped file name, or heap region).
    pub targets: std::collections::BTreeMap<String, usize>,
    /// (arena offset, value, kind) of the first few hits, plus every heap hit.
    pub samples: Vec<(usize, usize, &'static str)>,
    /// Words that looked like outside pointers but were judged to be integers.
    pub noise: usize,
}

impl Audit {
    pub fn clean(&self) -> bool {
        self.counts.is_empty()
    }
}

fn wide_to_string(buf: &[u16], n: u32) -> String {
    let s = String::from_utf16_lossy(&buf[..n as usize]);
    s.rsplit(['\\', '/']).next().unwrap_or(&s).to_string()
}

fn describe(kind: u32, alloc_base: usize, v: usize) -> String {
    let mut buf = [0u16; 512];
    match kind {
        MEM_IMAGE => {
            let n = unsafe { GetModuleFileNameW(alloc_base as Handle, buf.as_mut_ptr(), buf.len() as u32) };
            let sym = unsafe { nearest_export(alloc_base, v) }.map_or(String::new(), |(name, off)| format!("!{name}+{off:#x}"));
            format!("dll {}{sym}", wide_to_string(&buf, n))
        }
        MEM_MAPPED => {
            let n = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), v as *const c_void, buf.as_mut_ptr(), buf.len() as u32) };
            format!("mapped {}", if n > 0 { wide_to_string(&buf, n) } else { "(anonymous)".into() })
        }
        _ => format!("heap region {alloc_base:#x}"),
    }
}

/// Nearest exported symbol at or below `v` in the PE image loaded at `base`.
unsafe fn nearest_export(base: usize, v: usize) -> Option<(String, usize)> {
    unsafe {
        let rd32 = |off: usize| std::ptr::read_unaligned((base + off) as *const u32) as usize;
        let rd16 = |off: usize| std::ptr::read_unaligned((base + off) as *const u16) as usize;
        if rd16(0) != 0x5a4d {
            return None; // "MZ"
        }
        let pe = rd32(0x3c);
        let export_rva = rd32(pe + 0x88); // optional header (PE32+) data directory 0
        if export_rva == 0 {
            return None;
        }
        let n_names = rd32(export_rva + 0x18);
        let funcs = rd32(export_rva + 0x1c);
        let names = rd32(export_rva + 0x20);
        let ords = rd32(export_rva + 0x24);
        let mut best: Option<(usize, usize)> = None; // (address, name index)
        for i in 0..n_names {
            let ord = rd16(ords + i * 2);
            let addr = base + rd32(funcs + ord * 4);
            if addr <= v && best.is_none_or(|(b, _)| addr > b) {
                best = Some((addr, i));
            }
        }
        let (addr, i) = best?;
        let name_ptr = (base + rd32(names + i * 4)) as *const std::ffi::c_char;
        let name = std::ffi::CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
        Some((name, v - addr))
    }
}
