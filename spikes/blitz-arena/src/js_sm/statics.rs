//! SpiderMonkey's process-wide state ("the world"): every byte of the exe's writable data
//! that belongs to a symbol from the mozjs static library (JS_Init state, helper-thread state,
//! JIT pool bookkeeping, singletons such as the source-text cache), plus SpiderMonkey's
//! thread-locals on the page thread (TlsContext, TlsGCContext, TlsJitContext, ...).
//!
//! Located through the linker map, which names the object file of every symbol or input
//! section (windows.rs: MSVC `/MAP`; linux.rs: mold `-Map`), parsed once per exe build and
//! cached beside the exe (`<exe>.smlayout`). A world is saved into and loaded from a flat
//! buffer of fixed layout: [u64 addr|tls-tag, u64 len, bytes]...

use std::path::PathBuf;

#[cfg(windows)]
#[path = "statics/windows.rs"]
mod os;
#[cfg(target_os = "linux")]
#[path = "statics/linux.rs"]
mod os;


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
    /// What the OS layer needs to find the calling thread's TLS block.
    tls_key: usize,
}

const TLS_TAG: u64 = 1 << 63;

/// Aligned world words known to hold numbers that can equal a mapped heap address (found by
/// symbol through the linker map; tasks/caches.md "World audit"): (substring of the MSVC
/// symbol, offset, the value when it is fixed). Everything else is still checked.
const NOT_POINTERS: &[(&str, usize, Option<usize>)] = &[
    // js::gc::gMappedMemorySizeBytes: bytes of GC memory mapped, a counter in 64 KiB steps.
    ("?gMappedMemorySizeBytes@gc@js@@", 0, None),
    // irregexp's static ICU UnicodeSet (CaseFolding::IgnoreSet): its inline code point list
    // ends with UNICODESET_HIGH = 0x110000 followed by a zero int32.
    ("?set@?1??IgnoreSet@CaseFolding@regexp@internal@v8@@", 0xc8, Some(0x110000)),
    // irregexp's static peephole sequence table (GetStandardSequences): a 1.0f and a zero int32
    // (0x3f800000), counted whenever that address happens to be mapped (2 of 3 jsrevive runs
    // on the compositor-layers branch).
    ("?object@?1??GetStandardSequences@", 0x18, Some(0x3f80_0000)),
];

fn not_pointer(symbol: &str, off: usize, v: usize) -> bool {
    NOT_POINTERS.iter().any(|&(s, o, want)| symbol.contains(s) && off == o && want.is_none_or(|w| w == v))
}

fn is_sm(owner: &str) -> bool {
    owner.starts_with("libmozjs_sys-") || owner.starts_with("jsglue") || owner.starts_with("jsapi")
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
    // MSVC link names the map after the crate (`deps/<crate>.map`), without cargo's hash; so
    // does build.rs for Linux links.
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

const CACHE_MAGIC: u64 = 0x7361_726b_6f53_4d31; // "sarkoSM1"; bump when the layout rules change

/// Where the parsed layout lives, first hit wins:
/// 1. EMBEDDED, a block inside the exe filled after linking by scripts/embed-smlayout.py
///    (release builds: one self-contained exe, no map or cache file shipped);
/// 2. a cache file (`<exe>.smlayout` beside the exe, else `<data dir>/<stem>.smlayout` when
///    the exe folder is read-only);
/// 3. the ~80 MB linker map, parsed (430-700 ms, seconds when not in the file cache, in every
///    process that runs JS, i.e. on every revive into a new process) and written to 2.
/// Reading 1 or 2 costs 0.2-0.6 ms. Words: magic, image key (2 words, os::image_key), anchor
/// address, tls key, data count, tls count, then (addr, len) pairs.
const EMBED_MARK: [u64; 2] = [u64::from_le_bytes(*b"sarkoSML"), u64::from_le_bytes(*b"ayoutEmb")];
const EMBED_WORDS: usize = 256; // 2 KB; today's layouts take ~80 words
#[used]
static EMBEDDED: [u64; EMBED_WORDS] = {
    let mut w = [0u64; EMBED_WORDS];
    w[0] = EMBED_MARK[0];
    w[1] = EMBED_MARK[1];
    w
};

fn cache_paths() -> Vec<PathBuf> {
    let Ok(exe) = std::env::current_exe() else { return Vec::new() };
    let stem = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    vec![exe.with_extension("smlayout"), crate::engine::data_dir().join(format!("{stem}.smlayout"))]
}

fn parse_words(w: &[u64], anchor: usize) -> Option<Layout> {
    let (stamp, size) = os::image_key();
    // The anchor check of `layout` holds here too: the words recorded the map's anchor.
    if w.len() < 7 || w[0] != CACHE_MAGIC || w[1] != stamp || w[2] != size || w[3] != anchor as u64 {
        return None;
    }
    let (nd, nt) = (w[5] as usize, w[6] as usize);
    let pairs = w.get(7..7 + 2 * (nd + nt))?;
    let mut r = pairs.chunks_exact(2).map(|p| Range { addr: p[0] as usize, len: p[1] as usize });
    let data = r.by_ref().take(nd).collect();
    Some(Layout { data, tls: r.collect(), tls_key: w[4] as usize })
}

fn load_embedded(anchor: usize) -> Option<Layout> {
    // Volatile: the patch lands after compilation, so the optimiser must not fold the zeros.
    // Safety: in-bounds reads of a static array.
    let w: Vec<u64> = (2..EMBED_WORDS).map(|i| unsafe { std::ptr::read_volatile(&EMBEDDED[i]) }).collect();
    parse_words(&w, anchor)
}

fn load_cache(anchor: usize) -> Option<Layout> {
    cache_paths().into_iter().find_map(|p| {
        let bytes = std::fs::read(p).ok()?;
        let w: Vec<u64> = bytes.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
        parse_words(&w, anchor)
    })
}

fn save_cache(l: &Layout, anchor: usize) {
    let (stamp, size) = os::image_key();
    let mut w = vec![CACHE_MAGIC, stamp, size, anchor as u64, l.tls_key as u64, l.data.len() as u64, l.tls.len() as u64];
    w.extend(l.data.iter().chain(&l.tls).flat_map(|r| [r.addr as u64, r.len as u64]));
    let bytes: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
    // Several processes may start at once: write a private file, then replace atomically.
    // A read-only exe folder falls through to the data folder.
    for path in cache_paths() {
        let tmp = path.with_extension(format!("smlayout.{}", std::process::id()));
        if std::fs::write(&tmp, &bytes).is_ok() {
            if std::fs::rename(&tmp, &path).is_ok() {
                return;
            }
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// The layout of this exe: embedded, else from the cache, else parsed from the map (and cached). `anchor` is
/// (symbol, runtime address) of a SpiderMonkey symbol, used to reject a map or cache that
/// belongs to another build.
pub fn layout(anchor: (&str, usize)) -> Result<Layout, String> {
    if let Some(l) = load_embedded(anchor.1).or_else(|| load_cache(anchor.1)) {
        return Ok(l);
    }
    let l = os::parse_map(anchor)?;
    save_cache(&l, anchor.1);
    Ok(l)
}

impl Layout {
    /// Size of a world buffer.
    pub fn size(&self) -> usize {
        self.data.iter().chain(&self.tls).map(|r| 16 + r.len).sum()
    }

    pub fn data_bytes(&self) -> usize {
        self.data.iter().map(|r| r.len).sum()
    }

    fn each(&self, mut f: impl FnMut(u64, usize, usize)) {
        let blk = os::tls_block(self.tls_key);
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

    /// Print every word of the world `buf` that points into memory another process would not
    /// have at the same address (os::private: system heap, stacks; on Linux also shared
    /// libraries, which move per exec). `pristine` tells apart words the tab never changed from
    /// the start-up state.
    ///
    /// Only 8-aligned addresses are read: a pointer field is naturally aligned on x64, and
    /// symbols start 4-aligned, so stepping from a symbol's start read int32 pairs as words
    /// (ICU's static `gRawGMT`/`gRawUNKNOWN` SimpleTimeZone: dstSavings 3600000 = 0x36ee80
    /// plus a zero int32 looked like a heap pointer whenever that address was mapped).
    pub fn audit(&self, buf: &[u8], pristine: &[u8]) -> usize {
        let mut private = os::Private::new();
        let (mut i, mut hits) = (0, 0);
        self.each(|key, _, len| {
            let base = (key & !TLS_TAG) as usize;
            let first = base.wrapping_neg() % 8;
            for off in (first..len.saturating_sub(7)).step_by(8) {
                let at = i + 16 + off;
                let v = u64::from_le_bytes(buf[at..at + 8].try_into().unwrap()) as usize;
                if v % 8 != 0 || !(0x10000..0x8000_0000_0000).contains(&v) || crate::arena::slot_of(v).is_some() {
                    continue;
                }
                if let Some(what) = private.check(v) {
                    let same = pristine.get(at..at + 8) == Some(&buf[at..at + 8]);
                    let tls = if key & TLS_TAG != 0 { "tls+" } else { "" };
                    // Symbol lookup streams the map: only for hits (rare).
                    let sym = if key & TLS_TAG == 0 { os::symbol_at(base + off) } else { None };
                    let name = sym.as_ref().map_or(String::new(), |(s, o)| format!(" <{s} + {o:#x}>"));
                    if sym.as_ref().is_some_and(|(s, o)| not_pointer(s, *o, v)) {
                        log::info!(target: "js", "SM WORLD numeric field at {tls}{:#x}{name} = {v:#x} (not a pointer, not counted)", base + off);
                        continue;
                    }
                    log::info!(target: "js", "SM WORLD {what} pointer at {tls}{:#x}{name} = {v:#x}{}", base + off, if same { " (pristine)" } else { "" });
                    hits += 1;
                }
            }
            i += 16 + len;
        });
        log::info!(target: "js", "SM WORLD audit: {hits} pointer(s) into private memory outside arenas");
        hits
    }

    /// Proof that `audit` still counts a real pointer: a copy of `buf` with a live system-heap
    /// address planted in the first aligned word of the first data range must audit one hit
    /// more than `buf` (pass the result of `audit(buf)` as `hits`). Call outside arenas.
    pub fn audit_catches_planted(&self, buf: &[u8], pristine: &[u8], hits: usize) -> bool {
        let Some(r) = self.data.first() else { return false };
        let off = 16 + r.addr.wrapping_neg() % 8;
        if r.len < off - 16 + 8 {
            return false;
        }
        let planted = Box::new(0u64);
        let mut copy = buf.to_vec();
        copy[off..off + 8].copy_from_slice(&(&*planted as *const u64 as u64).to_le_bytes());
        log::info!(target: "js", "SM WORLD audit self-check (planted heap pointer):");
        self.audit(&copy, pristine) == hits + 1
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
