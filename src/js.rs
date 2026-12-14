//! Engine-neutral JS interface. A page's JS engine runs inside the tab's arena; only plain
//! Rust types cross this boundary. DOM APIs are built in JS (prelude.js, platform.js) on top
//! of one native dispatcher, `__n(op, ...args)`, which every backend exposes and routes to the
//! host registered with `set_host`.
//!
//! Backends implement `JsBackend`: QuickJS (`js_quickjs.rs`, the default and the only one in
//! the root crate) and SpiderMonkey (spikes/blitz-arena/src/js_sm, cargo feature
//! `spidermonkey`). One backend per process, chosen before the first context (`set_backend`);
//! a snapshot can only be revived by the backend that wrote it.
//!
//! Each context carries an opaque host pointer (e.g. the page that owns it), handed back to
//! the dispatcher.

use std::ffi::{c_void, CStr};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "js_quickjs.rs"]
mod quickjs;

/// An engine context (opaque; owned by the backend, allocated in the tab's arena).
#[repr(C)]
pub struct Context {
    _private: [u8; 0],
}

/// A JS engine behind the native-op interface. All methods run on the page thread inside
/// the context's arena (`Arena::enter`).
pub trait JsBackend: Sync {
    /// Engine name for reports (bench, probes).
    fn name(&self) -> &'static str;
    /// Create a context inside `slot`'s arena; null on failure. Contexts of one slot share a
    /// heap (workers get their own global).
    fn new_context(&self, slot: usize, host: *mut c_void) -> *mut Context;
    /// Run a classic script. False if it threw (reported through the log sink).
    fn eval(&self, ctx: *mut Context, src: &str, file: &str) -> bool;
    /// Call global function `name(a, s)`; its numeric (or boolean) result, else 0.
    fn call(&self, ctx: *mut Context, name: &str, a: f64, s: Option<&str>) -> f64;
    /// Call global function `name(a, buffer)` with a fresh ArrayBuffer copy of `bytes`.
    fn call_bytes(&self, ctx: *mut Context, name: &str, a: f64, bytes: &[u8]) -> f64;
    /// Load, link and evaluate the prefetched module graph of `name`. False if it threw.
    fn load_module(&self, ctx: *mut Context, base: &str, name: &str) -> bool;
    /// Settle a parked import() whose module graph has been prefetched (or has failed).
    fn finish_import(&self, ctx: *mut Context, id: i32, base: &str, spec: &str);
    /// The arena was mapped back in, possibly in another process.
    fn revived(&self, ctx: *mut Context);
    /// The arena is about to be written to disk: quiesce background work.
    fn freeze(&self, ctx: *mut Context);
    /// Bytes of JS heap in use.
    fn heap_size(&self, ctx: *mut Context) -> usize;
    /// A new realm (own global) on `parent`'s heap, for an iframe of the same tab: objects can
    /// be shared between the two (same-origin access) and the heap is one GC heap.
    fn new_realm(&self, parent: *mut Context, host: *mut c_void) -> *mut Context;
    /// Detach a realm from its host (the frame's document is gone) and release it. Functions
    /// of the realm may still be referenced; their native calls throw from then on.
    fn free_realm(&self, ctx: *mut Context);
    /// Define global object `name` holding one native function per registered binding
    /// (`set_bindings`), each calling `bind_call` with its table index. False on failure or
    /// if the engine has no bindings (QuickJS: SpiderMonkey only, owner decision 2026-12-14).
    fn define_bindings(&self, _ctx: *mut Context, _name: &CStr) -> bool {
        false
    }
}

pub enum Arg {
    None,
    Num(f64),
    Str(String),
}

impl Arg {
    pub fn num(&self) -> f64 {
        match self {
            Arg::Num(n) => *n,
            Arg::Str(s) => s.trim().parse().unwrap_or(0.0),
            Arg::None => 0.0,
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
            Arg::None => String::new(),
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
    /// The global object of another context of the same heap (iframes, same-origin access).
    Global(*mut Context),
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
    pub source: fn(*mut c_void, &str) -> Option<String>,
    pub dynamic: fn(*mut c_void, &str, &str) -> i32,
}

static MODULES: OnceLock<ModuleHost> = OnceLock::new();

/// A generated binding (spikes/blitz-arena/src/bindings, tasks/bindings.md): the native of one
/// WebIDL member, called with its already-converted JS arguments (`this` id first).
pub struct Binding {
    pub name: &'static CStr,
    pub nargs: u32,
    pub f: BindFn,
}
pub type BindFn = fn(*mut c_void, &[Arg]) -> Ret;

/// Process-wide, like the host: the engines' binding functions hold only a table index, so a
/// revived heap calls through this table in whatever process maps it.
static BINDINGS: OnceLock<&'static [Binding]> = OnceLock::new();
static BACKEND: OnceLock<&'static dyn JsBackend> = OnceLock::new();

/// Choose the process's JS engine. Call before the first context; later calls are ignored
/// (returns false). Without a call, QuickJS is used.
pub fn set_backend(b: &'static dyn JsBackend) -> bool {
    BACKEND.set(b).is_ok()
}

fn backend() -> &'static dyn JsBackend {
    *BACKEND.get_or_init(|| &quickjs::QuickJs)
}

/// Register the process-wide module host (optional: without one, modules fail to load).
pub fn set_module_host(m: ModuleHost) {
    let _ = MODULES.set(m);
}

/// Register the process-wide dispatcher. Call once before creating contexts.
pub fn set_host(native: NativeFn, log: LogFn) {
    let _ = HOST.set((native, log));
}

// ---- Host side, shared by every backend.

/// Run the host's native op `op` (panics become a thrown error: a panic must not unwind
/// through engine frames).
pub fn dispatch(host: *mut c_void, op: i32, args: &[Arg]) -> Ret {
    match HOST.get() {
        Some((native, _)) => guarded(host, || native(host, op, args), || format!("internal error in native op {op}")),
        None => Ret::Throw("no JS host registered".into()),
    }
}

/// Register the generated bindings (once per process, before any context or revive).
pub fn set_bindings(table: &'static [Binding]) {
    let _ = BINDINGS.set(table);
}

/// The registered bindings (empty without `set_bindings`).
pub fn bindings() -> &'static [Binding] {
    BINDINGS.get().copied().unwrap_or(&[])
}

/// Run binding `i` (as `dispatch`).
pub fn bind_call(host: *mut c_void, i: usize, args: &[Arg]) -> Ret {
    match bindings().get(i) {
        Some(b) => guarded(host, || (b.f)(host, args), || format!("internal error in {}", b.name.to_string_lossy())),
        None => Ret::Throw(format!("unknown binding {i}")),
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

/// See `JsBackend::define_bindings`.
pub fn define_bindings(ctx: *mut Context, name: &CStr) -> bool {
    backend().define_bindings(ctx, name)
}

/// Report console output or an error (level 2) to the host.
pub fn log(host: *mut c_void, level: i32, msg: &str) {
    match HOST.get() {
        Some((_, log)) if !host.is_null() => log(host, level, msg),
        _ => crate::arena::outside(|| eprintln!("[js, removed frame] {msg}")),
    }
}

pub fn module_resolve(host: *mut c_void, base: &str, spec: &str) -> Option<String> {
    MODULES.get().and_then(|m| (m.resolve)(host, base, spec))
}

pub fn module_source(host: *mut c_void, name: &str) -> Option<String> {
    MODULES.get().and_then(|m| (m.source)(host, name))
}

pub fn module_dynamic(host: *mut c_void, base: &str, spec: &str) -> i32 {
    MODULES.get().map_or(0, |m| (m.dynamic)(host, base, spec))
}

// ---- Script time limit (watchdog), per engine entry.

static TIME_LIMIT_MS: AtomicU64 = AtomicU64::new(0);

/// Run `f` with every engine entry inside it limited to `ms` of script time (0 = the engine's
/// default: QuickJS 5 s, SpiderMonkey 10 s). A script over the limit is terminated
/// (uncatchable) and reported as an error.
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

// ---- Page side: forwards to the selected backend.

/// Name of the process's JS engine.
pub fn engine_name() -> &'static str {
    backend().name()
}

/// Create a context inside `slot`'s arena. Must run inside `Arena::enter`.
pub fn new_context(slot: usize, host: *mut c_void) -> *mut Context {
    backend().new_context(slot, host)
}

pub fn eval(ctx: *mut Context, src: &str, file: &str) -> bool {
    backend().eval(ctx, src, file)
}

/// Call a global JS function with (number, optional string).
pub fn call(ctx: *mut Context, name: &str, a: f64, s: Option<&str>) -> f64 {
    backend().call(ctx, name, a, s)
}

/// Load, link and evaluate the (prefetched) module `name`. False if it threw (reported).
pub fn load_module(ctx: *mut Context, base: &str, name: &str) -> bool {
    backend().load_module(ctx, base, name)
}

/// Settle a parked import() whose module graph has been prefetched (or has failed).
pub fn finish_import(ctx: *mut Context, id: i32, base: &str, spec: &str) {
    backend().finish_import(ctx, id, base, spec)
}

/// Call a global JS function with (number, ArrayBuffer copy of `bytes`).
/// Call a global JS function with (number, ArrayBuffer copy of `bytes`): binary data
/// (fetch body chunks) without a string round trip.
pub fn call_bytes(ctx: *mut Context, name: &str, a: f64, bytes: &[u8]) -> f64 {
    backend().call_bytes(ctx, name, a, bytes)
}

pub fn revived(ctx: *mut Context) {
    backend().revived(ctx)
}

/// Quiesce before the context's arena is hibernated.
pub fn freeze(ctx: *mut Context) {
    backend().freeze(ctx)
}

/// See `JsBackend::new_realm`.
pub fn new_realm(parent: *mut Context, host: *mut c_void) -> *mut Context {
    backend().new_realm(parent, host)
}

/// See `JsBackend::free_realm`.
pub fn free_realm(ctx: *mut Context) {
    backend().free_realm(ctx)
}

pub fn heap_size(ctx: *mut Context) -> usize {
    backend().heap_size(ctx)
}
