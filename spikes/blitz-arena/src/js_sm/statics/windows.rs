//! Windows half of statics.rs: the MSVC `/MAP` (symbol, VA, owning object), `.data` from the
//! PE headers, and the TLS block through the TEB and `_tls_index`.

use super::{is_sm, map_path, Layout, Range};

/// (VA, size) of the exe's section named `name`.
fn section(name: &[u8]) -> Option<(usize, usize)> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> usize;
    }
    // Safety: reads the PE headers of our own mapped image.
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
                return Some((base + rd32(s + 12), rd32(s + 8)));
            }
        }
    }
    None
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

/// Where the exe is loaded (ASLR: per boot).
pub(super) fn image_base() -> usize {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> usize;
    }
    // Safety: no arguments to validate; our own module handle is its base address.
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

/// Load delta of the image against the map's "Preferred load address is" line: map VAs plus
/// this are runtime addresses.
fn map_delta(line: &str) -> Option<usize> {
    let hex = line.trim().strip_prefix("Preferred load address is ")?;
    Some(image_base().wrapping_sub(usize::from_str_radix(hex.trim(), 16).ok()?))
}

/// The running image's PE TimeDateStamp and SizeOfImage: a new link changes them.
pub(super) fn image_key() -> (u64, u64) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> usize;
    }
    // Safety: reads the PE headers of our own mapped image.
    unsafe {
        let base = GetModuleHandleW(std::ptr::null());
        let rd32 = |off: usize| std::ptr::read_unaligned((base + off) as *const u32) as u64;
        let pe = rd32(0x3c) as usize;
        (rd32(pe + 8), rd32(pe + 24 + 56))
    }
}

/// Parse the map. `anchor` is (symbol, runtime address) of a SpiderMonkey function, used to
/// reject a map that belongs to another build.
pub(super) fn parse_map(anchor: (&str, usize)) -> Result<Layout, String> {
    let path = map_path().ok_or("no linker map next to the exe (link with /MAP)")?;
    // Streamed (the map is ~80 MB); a symbol list (address, owner) is kept.
    // ponytail: filtering it to .data/.tls broke TLS ranges once (not root-caused); kept whole.
    use std::io::BufRead;
    let file = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (data_va, data_len) = section(b".data").ok_or("no .data section")?;
    let mut syms: Vec<(usize, bool)> = Vec::new();
    let (mut tls_start, mut tls_end, mut tls_index_addr, mut found) = (0, 0, 0, 0);
    let mut delta = None;
    let (mut dll_scopes, mut guards): (Vec<String>, Vec<(usize, String)>) = (Vec::new(), Vec::new());
    for line in std::io::BufReader::with_capacity(1 << 20, file).lines() {
        let Ok(line) = line else { continue };
        if delta.is_none() {
            delta = map_delta(&line);
        }
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() < 4 || !t[0].contains(':') || t[2].len() != 16 {
            continue;
        }
        let Ok(va) = usize::from_str_radix(t[2], 16) else { continue };
        let va = va.wrapping_add(delta.ok_or("no preferred load address in the map")?);
        match t[1] {
            "_tls_start" => tls_start = va,
            "_tls_end" => tls_end = va,
            "_tls_index" => tls_index_addr = va,
            s if s == anchor.0 => found = va,
            _ => {}
        }
        // RTTI type descriptors (`??_R0`) are not engine state: their `spare` word caches the
        // name `type_info::name()` allocates on the CRT heap (ICU's cache keys hash it). Kept in
        // a world, the pointer dangled in another process (Intl crash after revive).
        // mozilla::StaticDynamicallyLinkedFunctionPtr: a function-local static holding a module
        // handle and a GetProcAddress result. System DLLs move at every reboot, so it stays
        // per process (out of the world), and so does its init guard (`?$TSS0@` + the same
        // function scope): a world restoring "initialised" over an empty slot would call null.
        let dll_cache = t[1].contains("StaticDynamicallyLinkedFunctionPtr");
        if dll_cache {
            if let Some(scope) = t[1].split("?1??").nth(1).and_then(|r| r.split("@4").next()) {
                dll_scopes.push(scope.to_string());
            }
        } else if t[1].starts_with("?$TSS") {
            guards.push((syms.len(), t[1].to_string()));
        }
        syms.push((va, is_sm(t[t.len() - 1]) && !t[1].starts_with("??_R0") && !dll_cache));
    }
    for (i, name) in guards {
        if dll_scopes.iter().any(|s| name.contains(s.as_str())) {
            syms[i].1 = false;
        }
    }
    if found != anchor.1 {
        return Err(format!("{} does not match this exe ({} at {found:#x}, runs at {:#x})", path.display(), anchor.0, anchor.1));
    }
    let data = owned(&syms, data_va, data_va + data_len);
    let tls = owned(&syms, tls_start, tls_end).into_iter().map(|r| Range { addr: r.addr - tls_start, len: r.len }).collect();
    if tls_index_addr == 0 {
        return Err("no _tls_index in the map".into());
    }
    Ok(Layout { data, tls, tls_key: tls_index_addr })
}

/// The map symbol at or below `va` and the offset into it (audit diagnostics; streams the
/// map, ~0.5 s, so only called for hits).
pub(super) fn symbol_at(va: usize) -> Option<(String, usize)> {
    use std::io::BufRead;
    let file = std::fs::File::open(map_path()?).ok()?;
    let mut best: Option<(usize, String)> = None;
    let mut delta = None;
    for line in std::io::BufReader::with_capacity(1 << 20, file).lines().map_while(Result::ok) {
        if delta.is_none() {
            delta = map_delta(&line);
        }
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() < 4 || !t[0].contains(':') || t[2].len() != 16 {
            continue;
        }
        let Ok(a) = usize::from_str_radix(t[2], 16) else { continue };
        let a = a.wrapping_add(delta?);
        if a <= va && best.as_ref().is_none_or(|b| a > b.0) {
            best = Some((a, t[1].to_string()));
        }
    }
    best.map(|(a, name)| (name, va - a))
}

/// This thread's TLS block for the exe module (`key`: the address of `_tls_index`).
pub(super) fn tls_block(key: usize) -> usize {
    let teb_tls: usize;
    // Safety: TEB.ThreadLocalStoragePointer (gs:[0x58] on x64) and the exe's TLS index
    // (written by the loader) locate this thread's block.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) teb_tls);
        let idx = *(key as *const u32) as usize;
        *((teb_tls + idx * 8) as *const usize)
    }
}

/// Audit: does a world word point into private memory (system heap, stacks) or a system DLL
/// (its base changes at every reboot)? Our exe's moves are rebased (arena_rebase.rs).
pub(super) struct Private;

impl Private {
    pub(super) fn new() -> Private {
        Private
    }

    pub(super) fn check(&mut self, v: usize) -> Option<&'static str> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualQuery(addr: usize, info: *mut [usize; 6], len: usize) -> usize;
        }
        let mut mi = [0usize; 6];
        // Safety: VirtualQuery only reads the address-space layout.
        let ok = unsafe { VirtualQuery(v, &mut mi, 48) } != 0;
        // MEMORY_BASIC_INFORMATION: [base, alloc base, protect, size, state, type].
        if !ok || mi[4] as u32 != 0x1000 {
            return None; // not committed
        }
        match mi[5] as u32 {
            0x20000 => Some("heap"), // MEM_PRIVATE
            // MEM_IMAGE of a system DLL: its base changes at every reboot.
            0x100_0000 if mi[1] != image_base() => Some("dll"),
            _ => None,
        }
    }
}
