//! The addresses in our exe's data that the exe itself refers to (arena_rebase.rs).

use super::image;

/// Where the exe's data lies (RVA ranges: every section but the code and `.rodata`, which on
/// Windows is ICU's data blob: live pointers go anywhere inside it), and which addresses there the
/// exe itself refers to: the target of any rel32 in its code, taken at every byte offset, or of a
/// base relocation. Only RVAs whose low two bytes are both under 32 are kept (for
/// `arena_rebase::stale_data`; bases are 64 KB aligned, so those bytes do not depend on the
/// base). Sorted. Reads all of the code (about 50 MB): once per process, and only after a move.
#[cfg(target_arch = "x86_64")]
pub(in super::super) fn data_refs() -> (Vec<(usize, usize)>, Vec<u32>) {
    let (base, end) = image();
    let size = end - base;
    // Safety: reads the PE headers and mapped sections of our own image, inside [base, end). The
    // bounds are the section table's own; the code and .reloc sections are readable and never
    // written after loading.
    unsafe {
        let rd = |at: usize| std::ptr::read_unaligned((base + at) as *const u32) as usize;
        let pe = rd(0x3c);
        let (count, opt) = (rd(pe + 6) & 0xffff, rd(pe + 20) & 0xffff);
        let (mut data, mut refs) = (Vec::new(), Vec::new());
        for i in 0..count {
            let at = pe + 24 + opt + 40 * i;
            let name = std::slice::from_raw_parts((base + at) as *const u8, 8);
            let (rva, stop) = (rd(at + 12), (rd(at + 12) + rd(at + 8)).min(size));
            if name == b".text\0\0\0" {
                let code = std::slice::from_raw_parts((base + rva) as *const u8, stop - rva);
                let part = code.len().div_ceil(4).max(1);
                std::thread::scope(|s| {
                    let jobs: Vec<_> = (0..4).map(|k| s.spawn(move || small_targets(code, k * part, part, rva, stop..size))).collect();
                    jobs.into_iter().for_each(|j| refs.extend(j.join().unwrap_or_default()));
                });
            } else if name != b".rodata\0" {
                data.push((rva, stop));
            }
            if name == b".reloc\0\0" {
                let mut block = rva;
                while block + 8 <= stop && rd(block + 4) >= 8 {
                    for e in (block + 8..(block + rd(block + 4)).min(stop)).step_by(2) {
                        let entry = std::ptr::read_unaligned((base + e) as *const u16) as usize;
                        let slot = rd(block) + (entry & 0xfff);
                        if entry >> 12 == 10 && slot + 8 <= size {
                            let to = std::ptr::read_unaligned((base + slot) as *const usize).wrapping_sub(base);
                            if to < size && to & 0xe0e0 == 0 {
                                refs.push(to as u32);
                            }
                        }
                    }
                    block += rd(block + 4);
                }
            }
        }
        refs.sort_unstable();
        refs.dedup();
        (data, refs)
    }
}

/// No rel32 to scan for: `stale_data` is off.
#[cfg(not(target_arch = "x86_64"))]
pub(in super::super) fn data_refs() -> (Vec<(usize, usize)>, Vec<u32>) {
    (Vec::new(), Vec::new())
}

/// The rel32 targets of `code[from..from + len]` (loaded at RVA `rva`) that lie in `within` and
/// have two small low bytes.
#[cfg(target_arch = "x86_64")]
fn small_targets(code: &[u8], from: usize, len: usize, rva: usize, within: std::ops::Range<usize>) -> Vec<u32> {
    let mut out = Vec::new();
    for i in from..(from + len).min(code.len().saturating_sub(3)) {
        let rel = i32::from_le_bytes([code[i], code[i + 1], code[i + 2], code[i + 3]]);
        let to = ((rva + i + 4) as u32).wrapping_add(rel as u32);
        if to & 0xe0e0 == 0 && within.contains(&(to as usize)) {
            out.push(to);
        }
    }
    out
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn finds_the_addresses_code_refers_to() {
        // At RVA 0x1000: `lea rax, [rip + d]` to 0x50102, then one to 0x50142 (not small).
        let mut code = vec![0x90u8; 64];
        for (at, to) in [(5usize, 0x50102u32), (20, 0x50142)] {
            code[at..at + 3].copy_from_slice(&[0x48, 0x8d, 0x05]);
            code[at + 3..at + 7].copy_from_slice(&(to - (0x1000 + at as u32 + 7)).to_le_bytes());
        }
        assert_eq!(small_targets(&code, 0, 64, 0x1000, 0x50000..0x60000), [0x50102]);
        // Split anywhere, also inside the operand.
        let split: Vec<u32> = (0..8).flat_map(|k| small_targets(&code, k * 9, 9, 0x1000, 0x50000..0x60000)).collect();
        assert_eq!(split, [0x50102]);
    }

    #[test]
    fn lists_the_references_of_this_exe() {
        let (ranges, refs) = data_refs();
        let all: usize = ranges.iter().map(|r| r.1 - r.0).sum::<usize>() / 64;
        // Most addresses are not referred to, or the filter would do nothing.
        assert!(refs.is_sorted() && !refs.is_empty() && refs.len() < all / 4, "{} of {all}", refs.len());
    }
}
