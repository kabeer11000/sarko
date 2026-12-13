//! SpiderMonkey's process-wide state, located through the linker map (/MAP lists every
//! public and file-static symbol with its object file). "Adopting the SpiderMonkey world"
//! = copying every byte of the exe's writable data section that belongs to a symbol from
//! libmozjs_sys (C++ statics: JS_Init state, helper-thread state, exec-memory bookkeeping,
//! singletons, prefs) plus SpiderMonkey's thread-locals on the main thread (TlsContext,
//! TlsGCContext, TlsJitContext, ...), and writing them back in another process.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
pub struct Range {
    pub addr: usize,
    pub len: usize,
}

pub struct Layout {
    /// Writable data ranges owned by SpiderMonkey objects (absolute addresses).
    pub data: Vec<Range>,
    /// SpiderMonkey thread-locals: offsets into the module's TLS block.
    pub tls: Vec<Range>,
    pub tls_index_addr: usize,
    pub sm_symbols: usize,
}

pub fn map_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent().unwrap().join("deps").join("sm_arena.map")
}

fn is_sm(owner: &str) -> bool {
    owner.starts_with("libmozjs_sys-") || owner.starts_with("jsglue") || owner.starts_with("jsapi")
}

/// (VA, size) of the exe's section named `name`.
fn section(name: &[u8]) -> (usize, usize) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> usize;
    }
    unsafe {
        let base = GetModuleHandleW(std::ptr::null());
        let rd32 = |off: usize| std::ptr::read_unaligned((base + off) as *const u32) as usize;
        let rd16 = |off: usize| std::ptr::read_unaligned((base + off) as *const u16) as usize;
        let pe = rd32(0x3c);
        let sec0 = pe + 24 + rd16(pe + 20);
        for i in 0..rd16(pe + 6) {
            let s = sec0 + i * 40;
            let n = std::slice::from_raw_parts((base + s) as *const u8, 8);
            if n.starts_with(name) && (n.len() == name.len() || n[name.len()] == 0) {
                return (base + rd32(s + 12), rd32(s + 8));
            }
        }
    }
    panic!("no section {}", String::from_utf8_lossy(name));
}

/// Ranges [sym, next sym) owned by SpiderMonkey within [lo, hi), merged.
fn owned(syms: &[(usize, bool)], lo: usize, hi: usize) -> Vec<Range> {
    let mut v: Vec<(usize, bool)> = syms.iter().copied().filter(|s| s.0 >= lo && s.0 < hi).collect();
    v.sort();
    v.dedup_by_key(|s| s.0);
    let mut out: Vec<Range> = Vec::new();
    for (i, &(a, sm)) in v.iter().enumerate() {
        if !sm {
            continue;
        }
        let end = v.get(i + 1).map_or(hi, |n| n.0);
        match out.last_mut() {
            Some(r) if r.addr + r.len == a => r.len += end - a,
            _ => out.push(Range { addr: a, len: end - a }),
        }
    }
    out
}

pub fn layout(map: &Path) -> Layout {
    let text = std::fs::read_to_string(map).expect("linker map (link with /MAP)");
    let mut syms: Vec<(usize, bool)> = Vec::new();
    let (mut tls_start, mut tls_end, mut tls_index_addr) = (0, 0, 0);
    let mut sm_symbols = 0;
    for line in text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() < 4 || !t[0].contains(':') || t[2].len() != 16 {
            continue;
        }
        let Ok(va) = usize::from_str_radix(t[2], 16) else { continue };
        let owner = t[t.len() - 1];
        match t[1] {
            "_tls_start" => tls_start = va,
            "_tls_end" => tls_end = va,
            "_tls_index" => tls_index_addr = va,
            _ => {}
        }
        let sm = is_sm(owner);
        sm_symbols += sm as usize;
        syms.push((va, sm));
    }
    let (data_va, data_len) = section(b".data");
    let data = owned(&syms, data_va, data_va + data_len);
    let tls = owned(&syms, tls_start, tls_end)
        .into_iter()
        .map(|r| Range { addr: r.addr - tls_start, len: r.len })
        .collect();
    Layout { data, tls, tls_index_addr, sm_symbols }
}

/// This thread's TLS block for the exe module.
fn tls_block(l: &Layout) -> usize {
    let teb_tls: usize;
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) teb_tls) }; // TEB.ThreadLocalStoragePointer
    let idx = unsafe { *(l.tls_index_addr as *const u32) } as usize;
    unsafe { *((teb_tls + idx * 8) as *const usize) }
}

/// Serialise SpiderMonkey's statics and the calling thread's SpiderMonkey thread-locals.
pub fn capture(l: &Layout) -> Vec<u8> {
    let mut out = Vec::new();
    let mut put = |addr: usize, tag: u64, bytes: &[u8]| {
        out.extend((addr as u64 | tag).to_le_bytes());
        out.extend((bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(bytes);
    };
    for r in &l.data {
        put(r.addr, 0, unsafe { std::slice::from_raw_parts(r.addr as *const u8, r.len) });
    }
    let blk = tls_block(l);
    for r in &l.tls {
        put(r.addr, 1 << 63, unsafe { std::slice::from_raw_parts((blk + r.addr) as *const u8, r.len) });
    }
    out
}

/// Write captured state back. `data`/`tls` select the parts. Returns bytes written.
pub fn restore(l: &Layout, buf: &[u8], data: bool, tls: bool) -> usize {
    let blk = tls_block(l);
    let mut i = 0;
    let mut n = 0;
    while i < buf.len() {
        let a = u64::from_le_bytes(buf[i..i + 8].try_into().unwrap());
        let len = u64::from_le_bytes(buf[i + 8..i + 16].try_into().unwrap()) as usize;
        let bytes = &buf[i + 16..i + 16 + len];
        let dst = if a >> 63 == 1 { tls.then(|| blk + (a & !(1 << 63)) as usize) } else { data.then_some(a as usize) };
        if let Some(d) = dst {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), d as *mut u8, len) };
            n += len;
        }
        i += 16 + len;
    }
    n
}

/// Words of captured static data that point into `slot` (process state referencing the tab).
pub fn pointers_into(buf: &[u8], slot: usize) -> usize {
    let mut i = 0;
    let mut n = 0;
    while i < buf.len() {
        let len = u64::from_le_bytes(buf[i + 8..i + 16].try_into().unwrap()) as usize;
        let bytes = &buf[i + 16..i + 16 + len];
        n += bytes.chunks_exact(8).filter(|w| crate::arena::slot_of(u64::from_le_bytes((*w).try_into().unwrap()) as usize) == Some(slot)).count();
        i += 16 + len;
    }
    n
}

/// [symbol, next symbol) for a data symbol named exactly `name`.
pub fn symbol(map: &Path, name: &str) -> Option<Range> {
    let text = std::fs::read_to_string(map).ok()?;
    let mut vas: Vec<usize> = Vec::new();
    let mut hit = None;
    for line in text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() < 4 || !t[0].contains(':') || t[2].len() != 16 {
            continue;
        }
        let Ok(va) = usize::from_str_radix(t[2], 16) else { continue };
        if t[1] == name {
            hit = Some(va);
        }
        vas.push(va);
    }
    let a = hit?;
    let next = vas.into_iter().filter(|&v| v > a).min()?;
    Some(Range { addr: a, len: next - a })
}

/// Write back only the captured bytes that fall inside `r`. Returns bytes written.
pub fn restore_range(buf: &[u8], r: Range) -> usize {
    let mut i = 0;
    let mut n = 0;
    while i < buf.len() {
        let a = u64::from_le_bytes(buf[i..i + 8].try_into().unwrap()) as usize;
        let len = u64::from_le_bytes(buf[i + 8..i + 16].try_into().unwrap()) as usize;
        if a >> 63 == 0 {
            let (lo, hi) = (a.max(r.addr), (a + len).min(r.addr + r.len));
            if lo < hi {
                let src = &buf[i + 16 + (lo - a)..i + 16 + (hi - a)];
                unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), lo as *mut u8, hi - lo) };
                n += hi - lo;
            }
        }
        i += 16 + len;
    }
    n
}
