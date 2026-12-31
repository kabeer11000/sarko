//! Script cache: every new document evaluates the same ~450 KB of boot scripts
//! (jsdom::ensure_ctx), and page scripts repeat across reloads, tabs and visits. The first
//! time, a script (classic or module) is compiled to a stencil whose XDR encoding
//! (JS::EncodeStencil) is kept on the system heap; later documents decode it
//! (JS::DecodeStencil) instead of parsing. Boot scripts, external page scripts and modules are
//! also written to `<data>/js/` so a new process (browser restart, content process) starts warm.
//! Boot scripts from 4 KB, page scripts from 16 KB (encoding costs a little on the first load).
//!
//! Hibernation: decoding copies (borrowBuffer off), so the stencil, its ScriptSource (the
//! source text is kept: lazy inner functions compile from it on first call) and the scripts
//! live in the tab's arena like parsed ones: nothing in an arena points at the cache, and a
//! revived tab never needs it (invariants 4-5).
//!
//! Staleness: an entry is found by kind + script name + source (SipHash of all three, CRC32
//! and length of the source), and on disk also by the exe's build id (in the file name and
//! the header): a changed script or a new build never matches. A disk entry is checked
//! (header, lengths, CRC32 of the XDR) before SpiderMonkey sees it, and SpiderMonkey checks its
//! own XDR build id; any mismatch falls back to a parse. Writes go to a temp file renamed into
//! place, so readers in other processes see whole files only. Numbers: tasks/caches.md.
//!
//! Delazifications: a script compiled on a miss keeps collecting the functions compiled lazily
//! while the page runs (`Collecting`); then its entry is re-encoded with them, so later loads
//! decode those functions with bytecode instead of parsing them on first call. Numbers:
//! tasks/perf-js.md.

use super::*;
use mozjs::jsapi::JS::{FrontendContext, ReadOnlyCompileOptions, Stencil, TranscodeResult};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

/// Smallest boot script / page script worth a cache entry.
const MIN_BOOT: usize = 4 << 10;
const MIN_PAGE: usize = 16 << 10;
/// External classic scripts at least this long (bytes) are compiled on a helper thread as soon
/// as their code arrives (`prefetch`); the page thread then only decodes, and collects
/// delazifications as after its own compile (`FRESH`). SARKO_OT_MIN overrides (tests, A/B).
const MIN_OFFTHREAD: usize = 128 << 10;
/// Modules collect no delazifications (see `Collecting`), so they gain sooner.
const MIN_OFFTHREAD_MODULE: usize = 64 << 10;
/// XDR bytes kept in memory per process, and on disk per profile; least recently used go first.
const CAP: usize = 64 << 20;
const DISK_CAP: u64 = 256 << 20;
/// Longer entries leave memory once their file is written (a page rarely decodes one twice).
const DISK_ONLY: usize = 4 << 20;
/// How long a script compiled on a miss collects delazifications before its entry is
/// re-encoded (at the end of the first engine entry after that). Long
/// enough for a big application to start: YouTube still runs new code after 4 s.
pub(crate) const COLLECT: std::time::Duration = std::time::Duration::from_secs(8);
/// Largest entry (XDR bytes as compiled) that collects: the re-encode runs on the page thread
/// (~6 ms per MB it writes; a 4.7 MB entry took 27 ms), once per script version, and saves
/// hundreds of ms of parsing on every later visit.
// ponytail: page-thread encode; a worker would need the ScriptSource pinned meanwhile.
const COLLECT_MAX: usize = 24 << 20;

/// `mozilla::Vector<uint8_t, 0, MallocAllocPolicy>` (JS::TranscodeBuffer). Empty state:
/// begin = `sizeof(T)` (Vector.h CRAndStorage<0>::storage), no capacity. The trailing word is
/// DEBUG builds' mReserved; release SpiderMonkey ignores it.
#[repr(C)]
struct TranscodeBuffer {
    begin: *mut u8,
    len: usize,
    cap: usize,
    reserved: usize,
}

unsafe extern "C" {
    // Not in mozjs_sys's bindings (bindgen blocklist: TranscodeBuffer is a template).
    #[cfg_attr(
        windows,
        link_name = "?EncodeStencil@JS@@YA?AW4TranscodeResult@1@PEAVFrontendContext@js@@PEAUInitialStencilAndDelazifications@frontend@4@AEAV?$Vector@E$0A@VMallocAllocPolicy@mozilla@@@mozilla@@@Z"
    )]
    #[cfg_attr(not(windows), link_name = "_ZN2JS13EncodeStencilEPN2js15FrontendContextEPNS0_8frontend32InitialStencilAndDelazificationsERN7mozilla6VectorIhLm0ENS6_17MallocAllocPolicyEEE")]
    fn encode_stencil(fc: *mut FrontendContext, stencil: *mut Stencil, buf: *mut TranscodeBuffer) -> TranscodeResult;
    // Returns already_AddRefed<Stencil> by value. MSVC returns it through a hidden pointer
    // passed first (user-declared constructors; the reason mozjs has a C glue for the
    // global-script variant). Itanium in a release SpiderMonkey does not: the move constructor
    // and destructor are defaulted, so it comes back in a register like a plain pointer.
    #[cfg(windows)]
    #[link_name = "?CompileModuleScriptToStencil@JS@@YA?AU?$already_AddRefed@UInitialStencilAndDelazifications@frontend@js@@@@PEAVFrontendContext@js@@AEBVReadOnlyCompileOptions@1@AEAV?$SourceText@TUtf8Unit@mozilla@@@1@@Z"]
    fn compile_module_to_stencil_ret(
        out: *mut *mut Stencil,
        fc: *mut FrontendContext,
        opts: *const ReadOnlyCompileOptions,
        src: *mut mozjs::jsapi::JS::SourceText<mozjs::jsapi::mozilla::Utf8Unit>,
    ) -> *mut *mut Stencil;
    #[cfg(not(windows))]
    #[link_name = "_ZN2JS28CompileModuleScriptToStencilEPN2js15FrontendContextERKNS_22ReadOnlyCompileOptionsERNS_10SourceTextIN7mozilla8Utf8UnitEEE"]
    fn compile_module_to_stencil(
        fc: *mut FrontendContext,
        opts: *const ReadOnlyCompileOptions,
        src: *mut mozjs::jsapi::JS::SourceText<mozjs::jsapi::mozilla::Utf8Unit>,
    ) -> *mut Stencil;
}

#[cfg(windows)]
unsafe fn compile_module_to_stencil(
    fc: *mut FrontendContext,
    opts: *const ReadOnlyCompileOptions,
    src: *mut mozjs::jsapi::JS::SourceText<mozjs::jsapi::mozilla::Utf8Unit>,
) -> *mut Stencil {
    let mut out = null_mut();
    // Safety: as the caller's; `out` is the hidden return slot.
    unsafe { compile_module_to_stencil_ret(&mut out, fc, opts, src) };
    out
}

/// What identifies a script's stencil.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    /// SipHash (fixed keys: same in every process) of kind, name and source.
    sip: u64,
    /// CRC32 and length of the source: a second, independent check against collisions.
    crc: u32,
    len: u64,
}

impl Key {
    fn new(module: bool, file: &str, src: &str) -> Key {
        let mut h = std::hash::DefaultHasher::new();
        module.hash(&mut h);
        file.hash(&mut h);
        src.hash(&mut h);
        let mut c = flate2::Crc::new();
        c.update(src.as_bytes());
        Key { sip: h.finish(), crc: c.sum(), len: src.len() as u64 }
    }
}

/// Entry = the disk file's image: header, then the XDR. One format in memory and on disk.
/// Header (little endian): magic, exe build id, key.sip, key.crc, XDR crc, key.len, XDR len.
const MAGIC: &[u8; 8] = b"SKXDR\0\0\x01";
const HDR: usize = 48;

fn header(key: &Key, xdr: &[u8]) -> [u8; HDR] {
    let mut c = flate2::Crc::new();
    c.update(xdr);
    let mut h = [0u8; HDR];
    h[0..8].copy_from_slice(MAGIC);
    h[8..16].copy_from_slice(&arena::build_id().to_le_bytes());
    h[16..24].copy_from_slice(&key.sip.to_le_bytes());
    h[24..28].copy_from_slice(&key.crc.to_le_bytes());
    h[28..32].copy_from_slice(&c.sum().to_le_bytes());
    h[32..40].copy_from_slice(&key.len.to_le_bytes());
    h[40..48].copy_from_slice(&(xdr.len() as u64).to_le_bytes());
    h
}

/// A disk file is usable only if its header is this build's, for this key, and its XDR is
/// whole and unchanged.
fn valid(key: &Key, file: &[u8]) -> bool {
    file.len() > HDR && file[..HDR] == header(key, &file[HDR..])
}

struct Entry {
    bytes: Arc<Vec<u8>>,
    used: u64,
    /// Read from disk ahead of its script (`read_ahead`), which has not run yet.
    ahead: bool,
}

struct Cache {
    map: HashMap<Key, Entry>,
    bytes: usize,
    tick: u64,
    /// None with SARKO_STENCIL_DISK=0.
    disk: Option<Disk>,
}

struct Disk {
    /// `<data>/js`.
    dir: PathBuf,
    writer: mpsc::Sender<Job>,
    /// (key.sip, key.crc) of this build's files, read from the folder once: a miss never
    /// touches the disk (a file probe on the page thread waited seconds behind the writer's
    /// writes on a busy HDD). Files other processes write later are not seen until restart.
    index: std::collections::HashSet<(u64, u32)>,
}

/// Disk work, off the page thread.
enum Job {
    Write(Key, Arc<Vec<u8>>),
    /// A disk entry was used: refresh its time for the LRU.
    Touch(Key),
    /// Answer once every earlier job is done (selftest).
    Flush(mpsc::Sender<()>),
}

/// Page-script stencils compiled, decoded from memory, decoded from disk (selftest, bench).
static STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn count(i: usize) {
    STATS[i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub fn stats() -> [u64; 3] {
    STATS.each_ref().map(|s| s.load(std::sync::atomic::Ordering::Relaxed))
}

/// Wait until the disk writes queued so far are on disk (selftest; a browser exit may drop
/// pending writes, which only costs a parse next time).
pub fn flush() {
    let (tx, rx) = mpsc::channel();
    if with_cache(|c| c.disk.as_ref().map(|d| d.writer.send(Job::Flush(tx)).is_ok())) == Some(true) {
        let _ = rx.recv_timeout(std::time::Duration::from_secs(10));
    }
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// The cache, created on first use (outside every arena: it lives on the system heap).
fn with_cache<R>(f: impl FnOnce(&mut Cache) -> R) -> R {
    arena::outside(|| {
        let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let c = g.get_or_insert_with(|| {
            let disk = (std::env::var_os("SARKO_STENCIL_DISK").is_none_or(|v| v != "0")).then(|| {
                let dir = crate::engine::data_dir().join("js");
                let (writer_tx, rx) = mpsc::channel();
                let d = dir.clone();
                let _ = std::thread::Builder::new().name("stencil-disk".into()).spawn(move || writer(d, rx));
                Disk { index: scan(&dir), dir, writer: writer_tx }
            });
            Cache { map: HashMap::new(), bytes: 0, tick: 0, disk }
        });
        f(c)
    })
}

/// Bytes of XDR held by the cache (diagnostics).
pub(super) fn bytes() -> usize {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |c| c.bytes)
}

fn file_name(key: &Key) -> String {
    format!("{:016x}{:016x}{:08x}", arena::build_id(), key.sip, key.crc)
}

/// The keys of this build's files in `dir` (see `Disk::index`).
fn scan(dir: &Path) -> std::collections::HashSet<(u64, u32)> {
    let build = format!("{:016x}", arena::build_id());
    let names = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok());
    names
        .filter(|n| n.len() == 40 && n.starts_with(&build))
        .filter_map(|n| Some((u64::from_str_radix(&n[16..32], 16).ok()?, u32::from_str_radix(&n[32..], 16).ok()?)))
        .collect()
}

impl Cache {
    fn get(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        self.tick += 1;
        let e = self.map.get_mut(key)?;
        e.used = self.tick;
        Some(e.bytes.clone())
    }

    fn remove(&mut self, key: &Key) {
        if let Some(e) = self.map.remove(key) {
            self.bytes -= e.bytes.len();
        }
    }

    fn put(&mut self, key: Key, bytes: Arc<Vec<u8>>) {
        // ponytail: O(entries) scan per eviction; entries are scripts >= 4 KB (hundreds at most).
        while self.bytes + bytes.len() > CAP {
            let Some(old) = self.map.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| *k) else { break };
            self.remove(&old);
        }
        self.tick += 1;
        self.bytes += bytes.len();
        if let Some(e) = self.map.insert(key, Entry { bytes, used: self.tick, ahead: false }) {
            self.bytes -= e.bytes.len();
        }
    }

    fn send(&mut self, job: Job) {
        if let Some(d) = &mut self.disk {
            if let Job::Write(k, _) = &job {
                d.index.insert((k.sip, k.crc));
            }
            let _ = d.writer.send(job);
        }
    }
}

/// Look a script up: memory (stat 1), then (external page scripts) disk (stat 2).
fn lookup(key: &Key, persist: bool) -> Option<(Arc<Vec<u8>>, usize)> {
    with_cache(|c| {
        if let Some(b) = c.get(key) {
            if !c.map.get_mut(key).is_some_and(|e| std::mem::take(&mut e.ahead)) {
                return Some((b, 1));
            }
            if b.len() > DISK_ONLY {
                c.remove(key);
            }
            c.send(Job::Touch(*key));
            return Some((b, 2));
        }
        let d = c.disk.as_mut().filter(|d| persist && d.index.contains(&(key.sip, key.crc)))?;
        // ponytail: read under the lock (one page thread per process today); move the read
        // out if several page threads ever contend.
        let file = std::fs::read(d.dir.join(file_name(key))).ok().filter(|f| valid(key, f));
        let Some(file) = file else {
            d.index.remove(&(key.sip, key.crc)); // evicted or damaged: parse from now on
            return None;
        };
        let bytes = Arc::new(file);
        if bytes.len() <= DISK_ONLY {
            c.put(*key, bytes.clone());
        }
        c.send(Job::Touch(*key));
        Some((bytes, 2))
    })
}

/// Read a disk entry into memory on a helper thread: opening a file of some MB on the page
/// thread waited ~90 ms for the virus scanner on a repeat visit of YouTube.
fn read_ahead(key: Key, path: PathBuf) {
    let file = std::fs::read(path).ok().filter(|f| valid(&key, f));
    with_cache(|c| match file {
        Some(f) => {
            c.put(key, Arc::new(f));
            c.map.get_mut(&key).unwrap().ahead = true;
        }
        None => drop(c.disk.as_mut().map(|d| d.index.remove(&(key.sip, key.crc)))),
    });
}

/// Run a classic script in the current realm; false: its exception is pending. Boot and page
/// scripts are decoded from the stencil cache when present. `cx` is live.
pub(super) unsafe fn run(cx: *mut JSContext, src: &str, file: &str) -> bool {
    unsafe {
        eval(cx, src, file).unwrap_or_else(|| {
            let opts = CompileOptionsWrapper::new(&wrap(cx), cstr(file), 1);
            let mut source = transform_str_to_source_text(src);
            rooted!(in(cx) let mut rval = UndefinedValue());
            mozjs::jsapi::Evaluate2(cx, opts.ptr, &mut source, rval.handle_mut().into())
        })
    }
}

/// Evaluate a classic script through the cache; None when it does not apply (small script)
/// or failed before running anything (caller parses as usual). Some(ok) once the script ran.
unsafe fn eval(cx: *mut JSContext, src: &str, file: &str) -> Option<bool> {
    unsafe {
        let opts = CompileOptionsWrapper::new(&wrap(cx), cstr(file), 1);
        let (stencil, miss) = stencil(cx, opts.ptr, src, file, false)?;
        let iopts = instantiate_options(opts.ptr);
        rooted!(in(cx) let script = mozjs::jsapi::InstantiateGlobalStencil(cx, &iopts, stencil, null_mut()));
        if !script.get().is_null()
            && let Some(m) = miss
        {
            collect(cx, script.handle().into(), stencil, m);
        }
        mozjs::jsapi::StencilRelease(stencil);
        if script.get().is_null() {
            return Some(false);
        }
        rooted!(in(cx) let mut rval = UndefinedValue());
        Some(mozjs::jsapi::JS_ExecuteScript(cx, script.handle().into(), rval.handle_mut().into()))
    }
}

/// Compile a module record through the cache. None when the cache does not apply or the
/// source has errors (the caller compiles as usual, which reports them); Some(null) with an
/// exception pending if instantiation failed.
pub(super) unsafe fn module(cx: *mut JSContext, src: &str, url: &str) -> Option<*mut JSObject> {
    unsafe {
        let opts = CompileOptionsWrapper::new(&wrap(cx), cstr(url), 1);
        let (stencil, _) = stencil(cx, opts.ptr, src, url, true)?;
        let iopts = instantiate_options(opts.ptr);
        let m = mozjs::jsapi::InstantiateModuleStencil(cx, &iopts, stencil, null_mut());
        mozjs::jsapi::StencilRelease(stencil);
        Some(m)
    }
}

unsafe fn instantiate_options(opts: *const ReadOnlyCompileOptions) -> mozjs::jsapi::JS::InstantiateOptions {
    let ro = unsafe { &(*opts)._base };
    mozjs::jsapi::JS::InstantiateOptions {
        skipFilenameValidation: ro.skipFilenameValidation_,
        hideScriptFromDebugger: ro.hideScriptFromDebugger_,
        deferDebugMetadata: ro.deferDebugMetadata_,
        eagerDelazificationStrategy_: ro.eagerDelazificationStrategy_,
        eagerBaselineStrategy_: ro.eagerBaselineStrategy_,
    }
}

/// A cache miss: what `finish` needs to re-encode the entry later.
#[derive(Clone, Copy)]
struct Miss {
    key: Key,
    persist: bool,
    /// XDR bytes of the entry so far: a re-encoding no longer than this adds nothing.
    xdr: usize,
}

/// The script's stencil (an owned reference): decoded from the cache, or compiled and added
/// (then with the `Miss`).
unsafe fn stencil(cx: *mut JSContext, opts: *const ReadOnlyCompileOptions, src: &str, file: &str, module: bool) -> Option<(*mut Stencil, Option<Miss>)> {
    let boot = file.starts_with("sarko:");
    if src.len() < if boot { MIN_BOOT } else { MIN_PAGE } || !crate::boot::cache_on("st") {
        return None;
    }
    // Inline scripts often carry per-load data (ytInitialData): memory only. Boot scripts go to
    // disk too: compiling them took ~30 ms of the first page load of every process.
    let persist = !file.ends_with(')');
    let key = Key::new(module, file, src);
    if let Some((bytes, from)) = lookup(&key, persist) {
        // Safety: the entry is kept alive by our Arc for the call.
        if let Some(s) = unsafe { decode(cx, &bytes[HDR..]) } {
            if !boot {
                count(from);
            }
            let fresh = take_fresh(&key).filter(|&xdr| collects(module, xdr));
            if let Some(xdr) = fresh {
                return Some((s, Some(Miss { key, persist, xdr })));
            }
            // A later page of the site calls functions the first did not (YouTube's home and
            // watch pages share a bundle): the first hit per process collects too,
            // and writes the entry again if that adds 2%.
            let xdr = (bytes.len() - HDR) * 51 / 50;
            return Some((s, (!boot && collects(module, xdr) && first_hit(&key)).then_some(Miss { key, persist, xdr })));
        }
    }
    if !boot {
        count(0);
    }
    let (s, xdr) = unsafe { compile(cx, opts, src, key, module, persist) }?;
    Some((s, collects(module, xdr).then_some(Miss { key, persist, xdr })))
}

/// The first cache hit of `key` in this process. System heap, one word per script.
fn first_hit(key: &Key) -> bool {
    static SEEN: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());
    arena::outside(|| SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert(key.sip))
}

fn collects(module: bool, xdr: usize) -> bool {
    !module && xdr > 0 && xdr <= COLLECT_MAX && crate::boot::cache_on("dl")
}

unsafe fn decode(cx: *mut JSContext, bytes: &[u8]) -> Option<*mut Stencil> {
    // Safety: plain data options (no introducer), the range covers `bytes`, which outlive
    // the call; decoding copies everything it keeps (borrowBuffer off).
    unsafe {
        let opts: mozjs::jsapi::JS::ReadOnlyDecodeOptions = std::mem::zeroed();
        let start = bytes.as_ptr() as *mut u8;
        let range = mozjs::jsapi::JS::TranscodeRange {
            _phantom_0: Default::default(),
            mStart: mozjs::jsapi::mozilla::RangedPtr { _phantom_0: Default::default(), mPtr: start },
            mEnd: mozjs::jsapi::mozilla::RangedPtr { _phantom_0: Default::default(), mPtr: start.add(bytes.len()) },
        };
        let mut out: *mut Stencil = null_mut();
        let r = mozjs::jsapi::DecodeStencil(cx, &opts, &range, &mut out);
        if r != TranscodeResult::Ok || out.is_null() {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return None;
        }
        Some(out)
    }
}

/// Parse to a stencil (as Evaluate / CompileModule would) and keep its encoding; also returns
/// the XDR length (0 if encoding failed).
unsafe fn compile(cx: *mut JSContext, opts: *const ReadOnlyCompileOptions, src: &str, key: Key, module: bool, persist: bool) -> Option<(*mut Stencil, usize)> {
    unsafe {
        let fc = new_fc()?;
        let owning = mozjs::glue::OwningCompileOptions_for_fc(fc, opts);
        let (stencil, xdr) = if owning.is_null() { (null_mut(), 0) } else { compile_with(cx, fc, &(*owning)._base, src, key, module, persist) };
        if !owning.is_null() {
            mozjs::jsapi::DeleteOwningCompileOptions(owning);
        }
        // Parse errors: nothing ran; the caller's Evaluate / CompileModule reports them.
        mozjs::jsapi::JS::DestroyFrontendContext(fc);
        if stencil.is_null() { None } else { Some((stencil, xdr)) }
    }
}

/// The frontend part of `compile`, on any thread (`cx` is only passed to `keep`).
unsafe fn compile_with(cx: *mut JSContext, fc: *mut FrontendContext, opts: &ReadOnlyCompileOptions, src: &str, key: Key, module: bool, persist: bool) -> (*mut Stencil, usize) {
    unsafe {
        let mut source = transform_str_to_source_text(src);
        let stencil = if module {
            compile_module_to_stencil(fc, opts, &mut source)
        } else {
            let mut out = std::mem::MaybeUninit::<mozjs::jsapi::already_AddRefed<Stencil>>::uninit();
            mozjs::glue::CompileGlobalScriptToStencil_C(fc, opts, &mut source, out.as_mut_ptr());
            out.assume_init().mRawPtr
        };
        let xdr = if stencil.is_null() { 0 } else { keep(cx, fc, stencil, key, persist, 0) };
        (stencil, xdr)
    }
}

unsafe fn new_fc() -> Option<*mut FrontendContext> {
    unsafe {
        let fc = mozjs::jsapi::JS::NewFrontendContext(std::ptr::null());
        if fc.is_null() {
            return None;
        }
        // The page thread's quota for the engine (js_sm::new_context), from here.
        mozjs::jsapi::JS::SetNativeStackQuota(fc, mozjs::jsapi::JS::ThreadStackQuotaForSize(8 << 20));
        Some(fc)
    }
}

/// Encode `stencil` and make it `key`'s entry (memory, and disk with `persist`) when the XDR
/// is longer than `than` bytes. Returns the XDR length (0 if encoding failed).
unsafe fn keep(cx: *mut JSContext, fc: *mut FrontendContext, stencil: *mut Stencil, key: Key, persist: bool, than: usize) -> usize {
    unsafe {
        let mut buf = TranscodeBuffer { begin: std::mem::size_of::<u8>() as *mut u8, len: 0, cap: 0, reserved: 0 };
        let mut len = 0;
        if encode_stencil(fc, stencil, &mut buf) == TranscodeResult::Ok && buf.len > 0 {
            len = buf.len;
            if len > than {
                let xdr = std::slice::from_raw_parts(buf.begin, buf.len);
                with_cache(|c| {
                    let mut file = Vec::with_capacity(HDR + xdr.len());
                    file.extend_from_slice(&header(&key, xdr));
                    file.extend_from_slice(xdr);
                    let bytes = Arc::new(file);
                    if persist {
                        c.send(Job::Write(key, bytes.clone()));
                    }
                    c.put(key, bytes);
                });
            }
        }
        if buf.cap > 0 {
            // The vector's buffer came from SpiderMonkey's malloc (hooked: this arena).
            mozjs::jsapi::JS_free(cx, buf.begin as *mut c_void);
        }
        len
    }
}

// ---- Off-thread compile
//
// Parsing a multi-megabyte bundle takes hundreds of ms. A helper thread compiles it to the
// cache entry, inside the tab's arena (SpiderMonkey's frontend uses the world's string cache);
// the page thread then decodes it like any hit. Only the XDR (system heap) outlives the job.

/// Key hashes being compiled now.
static PENDING: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn pending_list() -> std::sync::MutexGuard<'static, Vec<u64>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Entries a helper compiled that no page has evaluated yet (key, XDR length): the first
/// decode is that script's first run, so it collects. System heap, like PENDING.
static FRESH: Mutex<Vec<(Key, usize)>> = Mutex::new(Vec::new());

fn take_fresh(key: &Key) -> Option<usize> {
    let mut v = FRESH.lock().unwrap_or_else(|e| e.into_inner());
    let i = v.iter().position(|(k, _)| k == key)?;
    Some(v.swap_remove(i).1)
}

/// Still compiling (`id` from `prefetch`)?
pub(crate) fn pending(id: u64) -> bool {
    pending_list().contains(&id)
}

/// Start compiling `src` on a helper thread if it is big and not cached. Some(id) while the
/// caller should hold the script back (`pending`). The slot's world is live (with_cx).
pub(super) unsafe fn prefetch(cx: *mut JSContext, slot: usize, src: &str, file: &str, module: bool) -> Option<u64> {
    static MIN: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let min = MIN.get_or_init(|| arena::outside(|| std::env::var("SARKO_OT_MIN").ok().and_then(|v| v.parse().ok())));
    let min = min.unwrap_or(if module { MIN_OFFTHREAD_MODULE } else { MIN_OFFTHREAD });
    if src.len() < min.max(MIN_PAGE) || !crate::boot::cache_on("st") {
        return None;
    }
    let key = Key::new(module, file, src);
    if pending(key.sip) {
        return Some(key.sip);
    }
    let (cached, path) = with_cache(|c| {
        let disk = c.disk.as_ref().filter(|d| d.index.contains(&(key.sip, key.crc)));
        (c.map.contains_key(&key), disk.map(|d| d.dir.join(file_name(&key))))
    });
    if cached {
        return None;
    }
    if let Some(path) = path {
        arena::outside(|| {
            pending_list().push(key.sip);
            world::push_job(
                slot,
                Box::new(move || {
                    arena::outside(|| read_ahead(key, path));
                    pending_list().retain(|&s| s != key.sip);
                }),
            );
        });
        return Some(key.sip);
    }
    unsafe {
        let opts = CompileOptionsWrapper::new(&wrap(cx), cstr(file), 1);
        let fc = new_fc()?;
        let owning = mozjs::glue::OwningCompileOptions_for_fc(fc, opts.ptr);
        mozjs::jsapi::JS::DestroyFrontendContext(fc);
        if owning.is_null() {
            return None;
        }
        arena::outside(|| {
            pending_list().push(key.sip);
            let (src, owning) = (src.to_owned(), owning as usize);
            world::push_job(
                slot,
                Box::new(move || {
                    // Safety: `owning` is this job's alone; the world stays live until drained.
                    let owning = owning as *mut mozjs::jsapi::JS::OwningCompileOptions;
                    let t0 = std::time::Instant::now();
                    let mut xdr = 0;
                    if let Some(fc) = new_fc() {
                        let (stencil, n) = compile_with(null_mut(), fc, &(*owning)._base, &src, key, module, true);
                        xdr = n;
                        if !stencil.is_null() {
                            mozjs::jsapi::StencilRelease(stencil);
                        }
                        mozjs::jsapi::JS::DestroyFrontendContext(fc);
                    }
                    mozjs::jsapi::DeleteOwningCompileOptions(owning);
                    if xdr > 0 {
                        arena::outside(|| FRESH.lock().unwrap_or_else(|e| e.into_inner()).push((key, xdr)));
                    }
                    if knobs().trim_log {
                        arena::outside(|| log::info!(target: "js", "sm off-thread compile: {} B -> XDR {xdr} B, {:.0} ms", src.len(), t0.elapsed().as_secs_f64() * 1e3));
                    }
                    pending_list().retain(|&s| s != key.sip);
                }),
            );
        });
    }
    Some(key.sip)
}

// ---- Delazifications (page thread, in the tab's slot)

/// A classic script compiled on a miss whose ScriptSourceObject holds its stencil and adds
/// every function compiled lazily from it (JS::StartCollectingDelazifications). `finish`
/// re-encodes it as the entry (EncodeStencil merges the delazifications in) at the end of the
/// first outermost entry after `due` (a hibernated tab keeps it and restarts it on revive), or
/// when the page is left; `abort` drops it when the realm goes away.
/// Lives in the tab's arena (SmCtx::collecting, traced by trace_ctx), like the stencil and
/// delazifications it keeps alive; one per miss, so bounded by the scripts a page compiles.
/// Modules do not collect: SpiderMonkey's full parser stops lazy parsing for the rest of a
/// module at its first `import` or `export` (Parser.cpp importDeclaration/exportDeclaration
/// call abortIfSyntaxParser, which disables the syntax parser), so a module's functions are
/// almost all compiled with it (tasks/perf-js.md).
pub(crate) struct Collecting {
    script: Box<Heap<*mut JSScript>>,
    miss: Miss,
    due: std::time::Instant,
}

impl Collecting {
    pub(crate) unsafe fn trace(&self, trc: *mut JSTracer) {
        use mozjs::gc::Traceable;
        // Safety: called from the context's root tracer during GC.
        unsafe { self.script.trace(trc) }
    }
}

unsafe fn collect(cx: *mut JSContext, script: mozjs::jsapi::HandleScript, stencil: *mut Stencil, miss: Miss) {
    use mozjs::jsapi::JS::CollectDelazificationsResult as R;
    let mut r = R::NotSupported;
    // Safety: `script` was just instantiated from `stencil` in this entry and is rooted.
    if !unsafe { mozjs::jsapi::JS::StartCollectingDelazifications(cx, script, stencil, &mut r) } || r != R::NewlyStarted {
        return;
    }
    // A boxed Heap: barriers need a fixed address before the first set.
    let h = Box::new(Heap::default());
    h.set(script.get());
    current().collecting.borrow_mut().push(Collecting { script: h, miss, due: std::time::Instant::now() + COLLECT });
}

/// Give `c`'s collections COLLECT from now (after a revive; an `Instant` may also be from an
/// earlier boot).
pub(super) fn restart(c: &SmCtx) {
    let due = std::time::Instant::now() + COLLECT;
    c.collecting.borrow_mut().iter_mut().for_each(|p| p.due = due);
}

/// Re-encode `c`'s collections that are due (all of them with `all`) as their cache entries:
/// otherwise no further one after 10 ms, so several big ones do not add up to a stall.
pub(super) unsafe fn finish(cx: *mut JSContext, c: &SmCtx, all: bool) {
    let started = std::time::Instant::now();
    loop {
        // One at a time, rooted before anything can GC (the rest stay traced in the list).
        let p = {
            let mut v = c.collecting.borrow_mut();
            if v.is_empty() {
                return;
            }
            let now = std::time::Instant::now();
            match v.iter().position(|p| all || p.due <= now) {
                Some(i) => v.swap_remove(i),
                None => return,
            }
        };
        rooted!(in(cx) let script = p.script.get());
        let mut out: *mut Stencil = null_mut();
        // Safety: the script is rooted; Finish hands over a reference to the stencil.
        unsafe {
            if !mozjs::jsapi::JS::FinishCollectingDelazifications(cx, script.handle().into(), &mut out) || out.is_null() {
                mozjs::jsapi::JS_ClearPendingException(cx);
                continue;
            }
            let t0 = std::time::Instant::now();
            if let Some(fc) = new_fc() {
                let len = keep(cx, fc, out, p.miss.key, p.miss.persist, p.miss.xdr);
                mozjs::jsapi::JS::DestroyFrontendContext(fc);
                if knobs().trim_log {
                    log::info!(target: "js", "sm delazifications: XDR {} -> {len} B, {:.2} ms", p.miss.xdr, t0.elapsed().as_secs_f64() * 1e3);
                }
            }
            mozjs::jsapi::StencilRelease(out);
        }
        if !all && started.elapsed().as_millis() >= 10 {
            return;
        }
    }
}

/// Stop `c`'s collections without re-encoding (its realm is going away).
pub(super) unsafe fn abort(c: &SmCtx) {
    for p in c.collecting.take() {
        // Safety: the scripts were traced until now; Abort only clears a flag (no GC).
        unsafe { mozjs::jsapi::JS::AbortCollectingDelazifications(p.script.get()) }
    }
}

// ---- Disk (writer thread; never enters an arena)

/// Disk jobs wait until the queue has been quiet for this long (the page has loaded), so
/// writes never compete with a load; a Flush runs them at once.
const QUIET: std::time::Duration = std::time::Duration::from_secs(2);

fn writer(dir: PathBuf, rx: mpsc::Receiver<Job>) {
    // Background mode: low CPU, I/O and memory priority for this thread (writes on a busy HDD
    // made the page thread's JS slower while youtube loaded).
    #[cfg(windows)]
    // Safety: plain Win32 call on the current thread's pseudo handle.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
    let _ = std::fs::create_dir_all(&dir);
    let mut total: Option<u64> = None;
    let mut n = 0u32;
    let mut queue: Vec<Job> = Vec::new();
    loop {
        let job = if queue.is_empty() {
            rx.recv().ok()
        } else {
            match rx.recv_timeout(QUIET) {
                Ok(j) => Some(j),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    queue.drain(..).for_each(|j| run_job(&dir, j, &mut total, &mut n));
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            }
        };
        let Some(job) = job else {
            queue.drain(..).for_each(|j| run_job(&dir, j, &mut total, &mut n));
            return;
        };
        let flush = matches!(job, Job::Flush(_));
        queue.push(job);
        if flush {
            queue.drain(..).for_each(|j| run_job(&dir, j, &mut total, &mut n));
        }
    }
}

fn run_job(dir: &Path, job: Job, total: &mut Option<u64>, n: &mut u32) {
    match job {
        Job::Touch(key) => {
            if let Ok(f) = std::fs::File::options().write(true).open(dir.join(file_name(&key))) {
                let _ = f.set_modified(std::time::SystemTime::now());
            }
        }
        Job::Flush(done) => {
            let _ = done.send(());
        }
        Job::Write(key, bytes) => {
            *n += 1;
            let tmp = dir.join(format!("tmp-{}-{n}", std::process::id()));
            if std::fs::write(&tmp, &*bytes).is_err() || std::fs::rename(&tmp, dir.join(file_name(&key))).is_err() {
                let _ = std::fs::remove_file(&tmp);
                return;
            }
            if bytes.len() > DISK_ONLY {
                with_cache(|c| c.remove(&key));
            }
            let t = total.get_or_insert_with(|| evict(dir, u64::MAX));
            *t += bytes.len() as u64;
            if *t > DISK_CAP {
                *t = evict(dir, DISK_CAP / 4 * 3);
            }
        }
    }
}

/// Delete the least recently used files until at most `keep` bytes remain; returns the total.
/// Other processes' writes and touches count too (the folder is the truth, not our tally).
fn evict(dir: &Path, keep: u64) -> u64 {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= keep {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_rejects_other_keys_and_damage() {
        let key = Key::new(false, "https://a/x.js", "let a = 1;");
        let xdr = b"0123456789".to_vec();
        let mut file = header(&key, &xdr).to_vec();
        file.extend_from_slice(&xdr);
        assert!(valid(&key, &file));
        assert!(!valid(&Key::new(false, "https://a/x.js", "let a = 2;"), &file), "other source");
        assert!(!valid(&Key::new(true, "https://a/x.js", "let a = 1;"), &file), "module vs script");
        assert!(!valid(&Key::new(false, "https://b/x.js", "let a = 1;"), &file), "other name");
        assert!(!valid(&key, &file[..file.len() - 1]), "truncated");
        let mut bad = file.clone();
        bad[HDR + 3] ^= 1;
        assert!(!valid(&key, &bad), "damaged");
        let mut other = file.clone();
        other[8] ^= 1;
        assert!(!valid(&key, &other), "other build");
    }

    #[test]
    fn evict_keeps_newest() {
        let dir = std::env::temp_dir().join(format!("sarko-stencil-evict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t0 = std::time::SystemTime::now() - std::time::Duration::from_secs(100);
        for i in 0..4u64 {
            let p = dir.join(format!("f{i}"));
            std::fs::write(&p, [0u8; 100]).unwrap();
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(t0 + std::time::Duration::from_secs(i * 10)).unwrap();
        }
        assert_eq!(evict(&dir, 250), 200);
        assert!(!dir.join("f0").exists() && !dir.join("f1").exists() && dir.join("f2").exists() && dir.join("f3").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
