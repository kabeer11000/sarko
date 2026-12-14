//! SpiderMonkey's process-wide state ("the world"): every byte of the exe's writable data
//! that belongs to a symbol from the mozjs static library (JS_Init state, helper-thread state,
//! JIT pool bookkeeping, singletons such as the source-text cache), plus SpiderMonkey's
//! thread-locals on the page thread (TlsContext, TlsGCContext, TlsJitContext, ...).
//!
//! Located through the linker map, which names the object file of every symbol or input
//! section (windows.rs: MSVC `/MAP`; linux.rs: mold/GNU `-Map`). A world is saved into and
//! loaded from a flat buffer of fixed layout: [u64 addr|tls-tag, u64 len, bytes]...

use std::path::PathBuf;

#[cfg(windows)]
#[path = "statics/windows.rs"]
mod os;
#[cfg(target_os = "linux")]
#[path = "statics/linux.rs"]
mod os;

pub use os::layout;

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
    pub fn audit(&self, buf: &[u8], pristine: &[u8]) -> usize {
        let mut private = os::Private::new();
        let (mut i, mut hits) = (0, 0);
        self.each(|key, _, len| {
            for off in (0..len.saturating_sub(7)).step_by(8) {
                let at = i + 16 + off;
                let v = u64::from_le_bytes(buf[at..at + 8].try_into().unwrap()) as usize;
                if v % 8 != 0 || !(0x10000..0x8000_0000_0000).contains(&v) || crate::arena::slot_of(v).is_some() {
                    continue;
                }
                if let Some(what) = private.check(v) {
                    let same = pristine.get(at..at + 8) == Some(&buf[at..at + 8]);
                    let tls = if key & TLS_TAG != 0 { "tls+" } else { "" };
                    eprintln!("SM WORLD {what} pointer at {tls}{:#x} = {v:#x}{}", (key & !TLS_TAG) as usize + off, if same { " (pristine)" } else { "" });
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
