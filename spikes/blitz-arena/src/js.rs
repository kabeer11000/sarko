//! The page side of JS: a page's engine (SpiderMonkey, js_sm/) runs inside the tab's arena;
//! only plain Rust types cross this boundary. DOM APIs are built in JS (prelude.js,
//! platform.js) on top of one native dispatcher, `__n(op, ...args)`, routed to the host
//! registered with `set_host`, plus the generated DOM bindings (src/bindings).
//!
//! Each context carries an opaque host pointer (e.g. the page that owns it), handed back to
//! the dispatcher. All calls run on the page thread inside the context's arena
//! (`Arena::enter`).

use crate::js_sm::SpiderMonkey as Engine;
use std::ffi::{c_void, CStr};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// An engine context (opaque; owned by the engine, allocated in the tab's arena).
#[repr(C)]
pub struct Context {
    _private: [u8; 0],
}

pub enum Arg {
    None,
    Num(f64),
    Str(String),
    /// The bytes of an ArrayBuffer or ArrayBufferView argument (empty if detached).
    Bytes(Bytes),
}

pub enum Bytes {
    Own(Vec<u8>),
    /// Memory that stays put and valid for as long as the argument list is alive: the buffer
    /// itself, for the ops in `borrows`, or shared memory (gpu/gl/remote.rs).
    Raw(*const u8, usize),
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Bytes::Own(v) => v,
            // SAFETY: whoever makes a Raw promises what the variant says.
            Bytes::Raw(p, n) => unsafe { std::slice::from_raw_parts(*p, *n) },
        }
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(v: Vec<u8>) -> Bytes {
        Bytes::Own(v)
    }
}

/// Native ops that move bulk bytes and run no script and no GC before they return: they get
/// the page's buffers in place instead of copies (putImageData, writeBuffer, writeTexture, gl).
pub fn borrows(op: i32) -> bool {
    matches!(op, 322 | 983 | 984 | 1003)
}

impl Arg {
    pub fn num(&self) -> f64 {
        match self {
            Arg::Num(n) => *n,
            Arg::Str(s) => s.trim().parse().unwrap_or(0.0),
            Arg::None | Arg::Bytes(_) => 0.0,
        }
    }
    pub fn int(&self) -> i64 {
        self.num() as i64
    }
    pub fn str(&self) -> &str {
        match self {
            Arg::Str(s) => s,
            _ => "",
        }
    }
    pub fn string(&self) -> String {
        match self {
            Arg::Str(s) => s.clone(),
            Arg::Num(n) => format!("{n}"),
            Arg::None | Arg::Bytes(_) => String::new(),
        }
    }
    pub fn bytes(&self) -> &[u8] {
        match self {
            Arg::Bytes(b) => b,
            Arg::Str(s) => s.as_bytes(),
            _ => &[],
        }
    }
    /// To write a result into the page's buffer (`borrows`); empty for a copy.
    #[allow(clippy::mut_from_ref)]
    pub fn bytes_mut(&self) -> &mut [u8] {
        match self {
            // SAFETY: as in `Bytes::deref`; JS buffers are writable and each op writes one.
            Arg::Bytes(Bytes::Raw(p, n)) => unsafe { std::slice::from_raw_parts_mut(*p as *mut u8, *n) },
            _ => &mut [],
        }
    }
    pub fn is_none(&self) -> bool {
        matches!(self, Arg::None)
    }
}

pub enum Ret {
    Undef,
    Num(f64),
    Str(String),
    Bool(bool),
    Null,
    List(Vec<f64>),
    /// A new Uint8Array holding these bytes.
    Bytes(Vec<u8>),
    /// An ArrayBuffer over this memory (address, bytes), which is never freed or moved while the
    /// tab lives: script and natives both write it.
    Memory(*mut u8, usize),
    /// The global object of another context of the same heap (iframes, same-origin access).
    Global(*mut Context),
    /// Run (source, file name) as a classic script in the calling realm (importScripts): its
    /// top-level declarations become globals, its exception reaches the caller.
    /// (source, file, true: another origin's, whose exceptions are not the caller's to read)
    Script(String, String, bool),
    Throw(String),
}

/// Native dispatcher: (host pointer, op, args) -> result. Runs inside the host's arena.
pub type NativeFn = fn(*mut c_void, i32, &[Arg]) -> Ret;
/// Console/error sink: (host pointer, level 0..2, message).
pub type LogFn = fn(*mut c_void, i32, &str);

static HOST: OnceLock<(NativeFn, LogFn)> = OnceLock::new();

/// ES module host: resolve(host, base, specifier), source(host, resolved name) (prefetched,
/// handed out once), dynamic(host, base, specifier) -> import() id (> 0) or 0 to reject.
pub struct ModuleHost {
    pub resolve: fn(*mut c_void, &str, &str) -> Option<String>,
    pub source: fn(*mut c_void, &str, u32) -> Option<String>,
    pub dynamic: fn(*mut c_void, &str, &str) -> i32,
}

static MODULES: OnceLock<ModuleHost> = OnceLock::new();

/// Register the process-wide module host (optional: without one, modules fail to load).
pub fn set_module_host(m: ModuleHost) {
    let _ = MODULES.set(m);
}

/// Register the process-wide dispatcher. Call once before creating contexts.
pub fn set_host(native: NativeFn, log: LogFn) {
    let _ = HOST.set((native, log));
}

// ---- Host side: called by the engine.

/// Run the host's native op `op` (panics become a thrown error: a panic must not unwind
/// through engine frames).
pub fn dispatch(host: *mut c_void, op: i32, args: &[Arg]) -> Ret {
    match HOST.get() {
        Some((native, _)) => guarded(host, || native(host, op, args), || format!("internal error in native op {op}")),
        None => Ret::Throw("no JS host registered".into()),
    }
}

/// A native call for `host`: nothing for a removed realm, a panic becomes a thrown error.
fn guarded(host: *mut c_void, f: impl FnOnce() -> Ret, what: impl FnOnce() -> String) -> Ret {
    if host.is_null() {
        // A function of a removed iframe's realm (free_realm): its document is gone. Browsers
        // do not throw there (a detached browsing context's setTimeout etc. do nothing), and
        // libraries keep such functions (rrweb/Sentry take untainted ones from a temporary
        // iframe), so the call quietly does nothing.
        return Ret::Undef;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Ret::Throw(what()))
}

/// Define global object `name` holding the DOM binding natives boot JS builds reflectors with
/// (bindings/sm.rs). False on failure.
pub fn define_bindings(ctx: *mut Context, name: &CStr) -> bool {
    Engine.define_bindings(ctx, name)
}

/// Report console output (levels 0-2) or an error the page did not catch (UNCAUGHT) to the host.
pub const UNCAUGHT: i32 = 3;

pub fn log(host: *mut c_void, level: i32, msg: &str) {
    match HOST.get() {
        Some((_, log)) if !host.is_null() => log(host, level, msg),
        _ => crate::arena::outside(|| log::info!(target: "page-console", "[js, removed frame] {msg}")),
    }
}

pub fn module_resolve(host: *mut c_void, base: &str, spec: &str) -> Option<String> {
    MODULES.get().and_then(|m| (m.resolve)(host, base, spec))
}

/// The source of module `name` for an import of `kind` (SpiderMonkey's ModuleType), or None:
/// not fetched, or a MIME type that kind of module must not have.
pub fn module_source(host: *mut c_void, name: &str, kind: u32) -> Option<String> {
    MODULES.get().and_then(|m| (m.source)(host, name, kind))
}

pub fn module_dynamic(host: *mut c_void, base: &str, spec: &str) -> i32 {
    MODULES.get().map_or(0, |m| (m.dynamic)(host, base, spec))
}

// ---- Script turns

/// Outermost engine entries so far (a "turn": a task, callback or event dispatch from Rust).
/// Process-global, seeded from the clock so a key saved in an arena (webstd::fresh) cannot
/// match a turn of another process after revive (tasks/blitz-statics.md).
static TURN: AtomicU64 = AtomicU64::new(0);

/// The engine starts an outermost entry (js_sm with_cx).
pub fn begin_turn() {
    if TURN.load(Ordering::Relaxed) == 0 {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64 | 1);
        TURN.store(seed, Ordering::Relaxed);
    }
    TURN.fetch_add(1, Ordering::Relaxed);
}

/// The current turn (see `begin_turn`).
pub fn turn() -> u64 {
    TURN.load(Ordering::Relaxed)
}

// ---- Script time limit (watchdog), per engine entry.

static TIME_LIMIT_MS: AtomicU64 = AtomicU64::new(0);

/// A content process: the broker asked to navigate away or stop, so a script that has held
/// the thread for half a second is ended now instead of at the time limit (ipc/content.rs).
pub static LEAVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Run `f` with every engine entry inside it limited to `ms` of script time (0 = the engine's
/// default, 10 s). A script over the limit is terminated (uncatchable) and reported as an error.
pub fn with_time_limit<R>(ms: u64, f: impl FnOnce() -> R) -> R {
    struct Restore(u64);
    impl Drop for Restore {
        fn drop(&mut self) {
            TIME_LIMIT_MS.store(self.0, Ordering::Relaxed);
        }
    }
    let _restore = Restore(TIME_LIMIT_MS.swap(ms, Ordering::Relaxed));
    f()
}

/// The time limit for the next entry, given the engine's default.
pub fn time_limit_ms(default_ms: u64) -> u64 {
    match TIME_LIMIT_MS.load(Ordering::Relaxed) {
        0 => default_ms,
        ms => ms,
    }
}

// ---- Page side: forwards to the engine.

/// Engine name for reports (bench, probes).
pub fn engine_name() -> &'static str {
    Engine.name()
}

/// Create a context inside `slot`'s arena; null on failure. Contexts of one slot share a heap
/// (workers get their own global). Must run inside `Arena::enter`.
pub fn new_context(slot: usize, host: *mut c_void) -> *mut Context {
    Engine.new_context(slot, host)
}

/// Run a classic script. False if it threw (reported through the log sink).
pub fn eval(ctx: *mut Context, src: &str, file: &str) -> bool {
    Engine.eval(ctx, src, file)
}

/// The native dispatcher as the global `name` (devtools, installed after boot).
pub fn define_native(ctx: *mut Context, name: &std::ffi::CStr) {
    Engine.define_native(ctx, name)
}

/// Call global function `name(a, s)`; its numeric (or boolean) result, else 0.
pub fn call(ctx: *mut Context, name: &str, a: f64, s: Option<&str>) -> f64 {
    Engine.call(ctx, name, a, s)
}

/// Load, link and evaluate the (prefetched) module `name`. False if it threw (reported).
pub fn load_module(ctx: *mut Context, base: &str, name: &str) -> bool {
    Engine.load_module(ctx, base, name)
}

/// Settle a parked import() whose module graph has been prefetched (or has failed).
pub fn finish_import(ctx: *mut Context, id: i32, base: &str, spec: &str) {
    Engine.finish_import(ctx, id, base, spec)
}

/// Call a global JS function with (number, ArrayBuffer copy of `bytes`): binary data
/// (fetch body chunks) without a string round trip.
pub fn call_bytes(ctx: *mut Context, name: &str, a: f64, bytes: &[u8]) -> f64 {
    Engine.call_bytes(ctx, name, a, bytes)
}

/// Compile a big script on a helper thread ahead of `eval`; Some(id) while `compiling(id)`.
pub fn prefetch(ctx: *mut Context, src: &str, file: &str, module: bool) -> Option<u64> {
    Engine.prefetch(ctx, src, file, module)
}

pub(crate) use crate::js_sm::compiling;

/// The arena was mapped back in, possibly in another process.
pub fn revived(ctx: *mut Context) {
    Engine.revived(ctx)
}

/// The page is being left for good: save what its scripts compiled for the next visit.
pub fn finish_scripts(ctx: *mut Context) {
    Engine.finish_scripts(ctx)
}

/// The arena is about to be written to disk: quiesce background work.
pub fn freeze(ctx: *mut Context) {
    Engine.freeze(ctx)
}

/// A new realm (own global) on `parent`'s heap, for an iframe of the same tab: objects can be
/// shared between the two (same-origin access) and the heap is one GC heap.
pub fn new_realm(parent: *mut Context, host: *mut c_void) -> *mut Context {
    Engine.new_realm(parent, host)
}

/// The context whose code is calling into the host now (the realm the native runs in, not the
/// entry's context); null outside a native call.
pub fn caller() -> *mut Context {
    Engine.caller()
}

/// Detach a realm from its host (the frame's document is gone) and release it. Functions of
/// the realm may still be referenced; their native calls do nothing from then on.
pub fn free_realm(ctx: *mut Context) {
    Engine.free_realm(ctx)
}
/// Give back the memory of realms just freed (web workers).
pub fn collect_realms(dead: &[*mut Context]) {
    Engine.collect_realms(dead)
}

/// Give a realm another host: a shared worker whose creating document went while others use it.
pub fn rehost(ctx: *mut Context, host: *mut c_void) {
    Engine.rehost(ctx, host)
}

/// Node ids whose (weak) reflector the GC collected since the last call: nodes script can
/// no longer reach (bindings/sm.rs `weak`). Call inside the tab's arena.
pub fn take_dead_nodes(ctx: *mut Context) -> Vec<f64> {
    Engine.take_dead_nodes(ctx)
}

/// Whether node `id` (jsdom's JS id) has a reflector in the context's realm: script may hold
/// it. Call inside the tab's arena.
pub fn has_reflector(ctx: *mut Context, id: f64) -> bool {
    Engine.has_reflector(ctx, id)
}

/// Drop the reflectors of every node but the document (another document takes its place;
/// preboot.rs). Call inside the tab's arena.
pub fn forget_nodes(ctx: *mut Context) {
    Engine.forget_nodes(ctx)
}

/// A full GC of the context's runtime now.
pub fn collect_garbage(ctx: *mut Context) {
    Engine.collect_garbage(ctx)
}

/// Bytes of JS heap in use.
pub fn heap_size(ctx: *mut Context) -> usize {
    Engine.heap_size(ctx)
}

/// GC memory counters (diagnostics, bench SARKO_ARENA_STATS): [GC heap bytes, GC chunks
/// (1 MiB each), unused chunks, nursery bytes].
pub fn gc_stats(ctx: *mut Context) -> [usize; 4] {
    Engine.gc_stats(ctx)
}
