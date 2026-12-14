//! SpiderMonkey's process-wide state ("the world"): every byte of the exe's writable data
//! that belongs to a symbol from the mozjs static library (JS_Init state, helper-thread state,
//! JIT pool bookkeeping, singletons such as the source-text cache), plus SpiderMonkey's
//! thread-locals on the page thread (TlsContext, TlsGCContext, TlsJitContext, ...).
//!
//! Located through the linker map (`/MAP` lists every public and file-static symbol with its
//! object file), parsed once per exe build and cached beside the exe (`<exe>.smlayout`). A world is saved into and loaded from a flat buffer of fixed layout:
//! [u64 addr|tls-tag, u64 len, bytes]...

use std::path::PathBuf;

#[derive(Clone, Copy)]
struct Range {
    addr: usize,
    len: usize,
}

pub struct Layout {
    /// Writable data ranges owned by SpiderMonkey objects (absolute addresses).
    data: Vec<Range>,
    /// SpiderMonkey thread-locals: offsets into the exe's TLS block.
    tls: Vec<Range>,
    tls_index_addr: usize,
}

const TLS_TAG: u64 = 1 << 63;

fn is_sm(owner: &str) -> bool {
    owner.starts_with("libmozjs_sys-") || owner.starts_with("jsglue") || owner.starts_with("jsapi")
}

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

/// The linker map of the running exe: `<exe>.map` next to it, else the newest
/// `deps/<stem>-*.map` (cargo copies `deps/<stem>-<hash>.exe` up one level).
fn map_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let direct = exe.with_extension("map");
    if direct.exists() {
        return Some(direct);
    }
    let stem = exe.file_stem()?.to_string_lossy().replace('-', "_");
    let deps = exe.parent()?.join("deps");
    // MSVC link names the map after the crate (`deps/<crate>.map`), without cargo's hash.
    let plain = deps.join(format!("{stem}.map"));
    if plain.exists() {
        return Some(plain);
    }
    std::fs::read_dir(deps)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".map") && n.starts_with(&format!("{stem}-"))
        })
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

/// The running image's PE TimeDateStamp and SizeOfImage: a new link changes them.
fn image_key() -> (u64, u64) {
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

const CACHE_MAGIC: u64 = 0x7361_726b_6f53_4d31; // "sarkoSM1"; bump when the layout rules change

/// The parsed layout cached next to the exe (`<exe>.smlayout`, a few KB). Parsing the ~80 MB
/// map cost 430-700 ms (seconds when the map is not in the file cache) in every process
/// that runs JS, i.e. on every revive into a new process; the cache read is 0.2-0.6 ms. Words: magic, PE stamp, image size, anchor
/// address, tls index address, data count, tls count, then (addr, len) pairs.
fn cache_path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_extension("smlayout"))
}

fn load_cache(anchor: usize) -> Option<Layout> {
    let bytes = std::fs::read(cache_path()?).ok()?;
    let w: Vec<u64> = bytes.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let (stamp, size) = image_key();
    // The anchor check of `layout` holds for the cache too: it recorded the map's anchor.
    if w.len() < 7 || w[0] != CACHE_MAGIC || w[1] != stamp || w[2] != size || w[3] != anchor as u64 {
        return None;
    }
    let (nd, nt) = (w[5] as usize, w[6] as usize);
    let pairs = w.get(7..7 + 2 * (nd + nt))?;
    let mut r = pairs.chunks_exact(2).map(|p| Range { addr: p[0] as usize, len: p[1] as usize });
    let data = r.by_ref().take(nd).collect();
    Some(Layout { data, tls: r.collect(), tls_index_addr: w[4] as usize })
}

fn save_cache(l: &Layout, anchor: usize) {
    let Some(path) = cache_path() else { return };
    let (stamp, size) = image_key();
    let mut w = vec![CACHE_MAGIC, stamp, size, anchor as u64, l.tls_index_addr as u64, l.data.len() as u64, l.tls.len() as u64];
    w.extend(l.data.iter().chain(&l.tls).flat_map(|r| [r.addr as u64, r.len as u64]));
    let bytes: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
    // Several processes may start at once: write a private file, then replace atomically.
    // ponytail: a read-only exe folder just means no cache (every process parses the map);
    // fall back to the data folder if sarko is ever installed read-only.
    let tmp = path.with_extension(format!("smlayout.{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The layout of this exe: from the cache, else parsed from the map (and cached). `anchor` is
/// (symbol, runtime address) of a SpiderMonkey function, used to reject a map or cache that
/// belongs to another build.
pub fn layout(anchor: (&str, usize)) -> Result<Layout, String> {
    if let Some(l) = load_cache(anchor.1) {
        return Ok(l);
    }
    let l = parse_map(anchor)?;
    save_cache(&l, anchor.1);
    Ok(l)
}

fn parse_map(anchor: (&str, usize)) -> Result<Layout, String> {
    let path = map_path().ok_or("no linker map next to the exe (link with /MAP)")?;
    // Streamed (the map is ~80 MB); a symbol list (address, owner) is kept.
    // ponytail: filtering it to .data/.tls broke TLS ranges once (not root-caused); kept whole.
    use std::io::BufRead;
    let file = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (data_va, data_len) = section(b".data").ok_or("no .data section")?;
    let mut syms: Vec<(usize, bool)> = Vec::new();
    let (mut tls_start, mut tls_end, mut tls_index_addr, mut found) = (0, 0, 0, 0);
    for line in std::io::BufReader::with_capacity(1 << 20, file).lines() {
        let Ok(line) = line else { continue };
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() < 4 || !t[0].contains(':') || t[2].len() != 16 {
            continue;
        }
        let Ok(va) = usize::from_str_radix(t[2], 16) else { continue };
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
        syms.push((va, is_sm(t[t.len() - 1]) && !t[1].starts_with("??_R0")));
    }
    if found != anchor.1 {
        return Err(format!("{} does not match this exe ({} at {found:#x}, runs at {:#x})", path.display(), anchor.0, anchor.1));
    }
    let data = owned(&syms, data_va, data_va + data_len);
    let tls = owned(&syms, tls_start, tls_end).into_iter().map(|r| Range { addr: r.addr - tls_start, len: r.len }).collect();
    if tls_index_addr == 0 {
        return Err("no _tls_index in the map".into());
    }
    Ok(Layout { data, tls, tls_index_addr })
}

impl Layout {
    /// Size of a world buffer.
    pub fn size(&self) -> usize {
        self.data.iter().chain(&self.tls).map(|r| 16 + r.len).sum()
    }

    pub fn data_bytes(&self) -> usize {
        self.data.iter().map(|r| r.len).sum()
    }

    /// This thread's TLS block for the exe module.
    fn tls_block(&self) -> usize {
        let teb_tls: usize;
        // Safety: TEB.ThreadLocalStoragePointer (gs:[0x58] on x64) and the exe's TLS index
        // (written by the loader) locate this thread's block.
        unsafe {
            std::arch::asm!("mov {}, gs:[0x58]", out(reg) teb_tls);
            let idx = *(self.tls_index_addr as *const u32) as usize;
            *((teb_tls + idx * 8) as *const usize)
        }
    }

    fn each(&self, mut f: impl FnMut(u64, usize, usize)) {
        let blk = self.tls_block();
        for r in &self.data {
            f(r.addr as u64, r.addr, r.len);
        }
        for r in &self.tls {
            f(r.addr as u64 | TLS_TAG, blk + r.addr, r.len);
        }
    }

    /// Copy the live world (statics + the calling thread's TLS words) into `buf`.
    pub fn save(&self, buf: &mut [u8]) {
        let mut i = 0;
        self.each(|key, at, len| {
            buf[i..i + 8].copy_from_slice(&key.to_le_bytes());
            buf[i + 8..i + 16].copy_from_slice(&(len as u64).to_le_bytes());
            // Safety: [at, at + len) is a writable static range of our image or our TLS block.
            buf[i + 16..i + 16 + len].copy_from_slice(unsafe { std::slice::from_raw_parts(at as *const u8, len) });
            i += 16 + len;
        });
    }

    /// Print every word of the world `buf` that points into this process's private memory
    /// outside arenas (system heap, stacks): such a pointer dangles in another process.
    /// `pristine` tells apart words the tab never changed from the start-up state.
    pub fn audit(&self, buf: &[u8], pristine: &[u8]) -> usize {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualQuery(addr: usize, info: *mut [usize; 6], len: usize) -> usize;
        }
        let (mut i, mut hits) = (0, 0);
        self.each(|key, _, len| {
            for off in (0..len.saturating_sub(7)).step_by(8) {
                let at = i + 16 + off;
                let v = u64::from_le_bytes(buf[at..at + 8].try_into().unwrap()) as usize;
                if v % 8 != 0 || !(0x10000..0x8000_0000_0000).contains(&v) || crate::arena::slot_of(v).is_some() {
                    continue;
                }
                let mut mi = [0usize; 6];
                // Safety: VirtualQuery only reads the address-space layout.
                let ok = unsafe { VirtualQuery(v, &mut mi, 48) } != 0;
                if ok && mi[4] as u32 == 0x1000 && mi[5] as u32 == 0x20000 {
                    let same = pristine.get(at..at + 8) == Some(&buf[at..at + 8]);
                    let tls = if key & TLS_TAG != 0 { "tls+" } else { "" };
                    eprintln!("SM WORLD heap pointer at {tls}{:#x} = {v:#x}{}", (key & !TLS_TAG) as usize + off, if same { " (pristine)" } else { "" });
                    hits += 1;
                }
            }
            i += 16 + len;
        });
        eprintln!("SM WORLD audit: {hits} pointer(s) into private memory outside arenas");
        hits
    }

    /// Make `buf` (written by `save` with the same layout) the live world.
    pub fn load(&self, buf: &[u8]) {
        let mut i = 0;
        self.each(|key, at, len| {
            debug_assert_eq!(u64::from_le_bytes(buf[i..i + 8].try_into().unwrap()), key);
            // Safety: as in `save`. No SpiderMonkey code runs on any thread while this runs
            // (the caller drained the helper worker).
            unsafe { std::ptr::copy_nonoverlapping(buf[i + 16..].as_ptr(), at as *mut u8, len) };
            i += 16 + len;
        });
    }
}
