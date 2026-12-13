//! QuickJS bindings, independent of any particular engine. The runtime is allocated through
//! the arena hooks (opaque = slot), so the entire JS heap is inside the tab's arena and
//! survives hibernation with it. Only plain C types cross the FFI boundary; DOM APIs are
//! built in JS on top of one native dispatcher (`__n(op, ...args)`) provided by the host.
//!
//! A host registers its dispatcher once per process with `set_host`. Each context carries an
//! opaque host pointer (e.g. the page that owns it), handed back to the dispatcher.

use crate::arena;
use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::OnceLock;

#[repr(C)]
pub struct Context {
    _private: [u8; 0],
}

#[repr(C)]
struct MallocFns {
    calloc: unsafe extern "C" fn(*mut c_void, usize, usize) -> *mut c_void,
    malloc: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void, *mut c_void),
    realloc: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void,
    usable: unsafe extern "C" fn(*const c_void) -> usize,
}

static FNS: MallocFns = MallocFns {
    calloc: arena::js_calloc,
    malloc: arena::js_malloc,
    free: arena::js_free,
    realloc: arena::js_realloc,
    usable: arena::js_usable_size,
};

#[repr(C)]
struct SkArg {
    kind: c_int,
    num: f64,
    str: *const c_char,
    len: usize,
}

#[repr(C)]
struct SkRet {
    kind: c_int,
    num: f64,
    str: *const c_char,
    len: usize,
    list: *const f64,
    list_len: usize,
}

unsafe extern "C" {
    fn sk_new(mf: *const MallocFns, opaque: *mut c_void, host: *mut c_void) -> *mut Context;
    fn sk_eval(ctx: *mut Context, src: *const c_char, len: usize, file: *const c_char) -> c_int;
    fn sk_call(ctx: *mut Context, name: *const c_char, a: f64, s: *const c_char, slen: usize) -> f64;
    fn sk_page(ctx: *mut Context) -> *mut c_void;
    fn sk_new_realm(parent: *mut Context, host: *mut c_void) -> *mut Context;
    fn sk_free_realm(ctx: *mut Context);
    fn sk_revived(ctx: *mut Context);
    fn sk_heap_size(ctx: *mut Context) -> usize;
    fn sk_load_module(ctx: *mut Context, base: *const c_char, name: *const c_char) -> c_int;
    fn sk_finish_import(ctx: *mut Context, id: c_int, base: *const c_char, spec: *const c_char);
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
    /// The global object of another context of the same runtime (iframes), else null.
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

/// Register the process-wide module host (optional: without one, modules fail to load).
pub fn set_module_host(m: ModuleHost) {
    let _ = MODULES.set(m);
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace(char::from(0), "")).unwrap_or_default()
}

/// Load, link and evaluate the (prefetched) module `name`. False if it threw (reported).
pub fn load_module(ctx: *mut Context, base: &str, name: &str) -> bool {
    let (b, n) = (cstr(base), cstr(name));
    unsafe { sk_load_module(ctx, b.as_ptr(), n.as_ptr()) == 0 }
}

/// Settle a parked import() whose module graph has been prefetched (or has failed).
pub fn finish_import(ctx: *mut Context, id: i32, base: &str, spec: &str) {
    let (b, s) = (cstr(base), cstr(spec));
    unsafe { sk_finish_import(ctx, id, b.as_ptr(), s.as_ptr()) }
}

fn c_to_str<'a>(p: *const c_char) -> std::borrow::Cow<'a, str> {
    if p.is_null() {
        return "".into();
    }
    unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy()
}

fn ret_str(out: *mut SkRet, s: Option<String>) {
    let out = unsafe { &mut *out };
    if let Some(s) = s {
        let b: Box<[u8]> = s.into_bytes().into_boxed_slice();
        out.kind = 2;
        out.len = b.len();
        out.str = Box::into_raw(b) as *const u8 as *const c_char;
    }
}

#[unsafe(no_mangle)]
extern "C" fn sarko_module_resolve(ctx: *mut Context, base: *const c_char, spec: *const c_char, out: *mut SkRet) {
    let r = MODULES.get().and_then(|m| (m.resolve)(unsafe { sk_page(ctx) }, &c_to_str(base), &c_to_str(spec)));
    ret_str(out, r);
}

#[unsafe(no_mangle)]
extern "C" fn sarko_module_source(ctx: *mut Context, name: *const c_char, out: *mut SkRet) {
    let r = MODULES.get().and_then(|m| (m.source)(unsafe { sk_page(ctx) }, &c_to_str(name)));
    ret_str(out, r);
}

#[unsafe(no_mangle)]
extern "C" fn sarko_module_dynamic(ctx: *mut Context, base: *const c_char, spec: *const c_char) -> c_int {
    MODULES.get().map_or(0, |m| (m.dynamic)(unsafe { sk_page(ctx) }, &c_to_str(base), &c_to_str(spec)))
}

/// Register the process-wide dispatcher. Call once before creating contexts.
pub fn set_host(native: NativeFn, log: LogFn) {
    let _ = HOST.set((native, log));
}

/// Create a runtime + context inside `slot`'s arena. Must run inside `Arena::enter`.
pub fn new_context(slot: usize, host: *mut c_void) -> *mut Context {
    unsafe { sk_new(&FNS, slot as *mut c_void, host) }
}

pub fn eval(ctx: *mut Context, src: &str, file: &str) -> bool {
    let file = CString::new(file.replace('\0', "")).unwrap_or_default();
    // JS_Eval requires input[len] == '\0'.
    let mut code = String::with_capacity(src.len() + 1);
    code.push_str(src);
    code.push('\0');
    unsafe { sk_eval(ctx, code.as_ptr() as *const c_char, src.len(), file.as_ptr()) == 0 }
}

/// Call a global JS function with (number, optional string).
pub fn call(ctx: *mut Context, name: &str, a: f64, s: Option<&str>) -> f64 {
    let name = CString::new(name).unwrap();
    let (p, l) = s.map_or((std::ptr::null(), 0), |s| (s.as_ptr() as *const c_char, s.len()));
    unsafe { sk_call(ctx, name.as_ptr(), a, p, l) }
}

/// A new realm (own global) on `parent`'s runtime, for an iframe of the same tab: objects can
/// be shared between the two (same-origin access) and the heap is one GC heap.
/// After the SpiderMonkey merge: a `JsBackend` method; SM = `new_context` (one runtime per slot).
pub fn new_realm(parent: *mut Context, host: *mut c_void) -> *mut Context {
    unsafe { sk_new_realm(parent, host) }
}

/// Detach a realm from its host (the frame's document is gone) and release it.
pub fn free_realm(ctx: *mut Context) {
    unsafe { sk_free_realm(ctx) }
}

pub fn revived(ctx: *mut Context) {
    unsafe { sk_revived(ctx) }
}

pub fn heap_size(ctx: *mut Context) -> usize {
    unsafe { sk_heap_size(ctx) }
}

#[unsafe(no_mangle)]
extern "C" fn sarko_native(ctx: *mut Context, op: c_int, argc: c_int, args: *const SkArg, ret: *mut SkRet) {
    let host = unsafe { sk_page(ctx) };
    let out = unsafe { &mut *ret };
    if host.is_null() {
        // A function of a removed iframe's realm (sk_free_realm): its document is gone.
        let b: Box<[u8]> = b"the frame of this function was removed".to_vec().into_boxed_slice();
        out.kind = 6;
        out.len = b.len();
        out.str = Box::into_raw(b) as *const u8 as *const c_char;
        return;
    }
    let raw = unsafe { std::slice::from_raw_parts(args, argc.max(0) as usize) };
    let args: Vec<Arg> = raw
        .iter()
        .map(|a| match a.kind {
            1 | 3 => Arg::Num(a.num),
            2 => {
                let bytes = unsafe { std::slice::from_raw_parts(a.str as *const u8, a.len) };
                Arg::Str(String::from_utf8_lossy(bytes).into_owned())
            }
            _ => Arg::None,
        })
        .collect();
    let result = match HOST.get() {
        Some((native, _)) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| native(host, op, &args)))
            .unwrap_or_else(|_| Ret::Throw(format!("internal error in native op {op}"))),
        None => Ret::Throw("no JS host registered".into()),
    };
    // Strings and lists are handed to C as leaked boxes; C copies them into JS values and
    // calls `sarko_ret_free` right away, so nothing outlives the call (and nothing can dangle
    // into an arena that is later hibernated).
    let leak_str = |s: String, out: &mut SkRet| {
        let b: Box<[u8]> = s.into_bytes().into_boxed_slice();
        out.len = b.len();
        out.str = Box::into_raw(b) as *const u8 as *const c_char;
    };
    match result {
        Ret::Undef => out.kind = 0,
        Ret::Num(n) => {
            out.kind = 1;
            out.num = n;
        }
        Ret::Bool(b) => {
            out.kind = 3;
            out.num = b as i32 as f64;
        }
        Ret::Null => out.kind = 4,
        Ret::Str(s) => {
            out.kind = 2;
            leak_str(s, out);
        }
        Ret::Throw(s) => {
            out.kind = 6;
            leak_str(s, out);
        }
        Ret::List(v) => {
            let b: Box<[f64]> = v.into_boxed_slice();
            out.kind = 5;
            out.list_len = b.len();
            out.list = Box::into_raw(b) as *const f64;
        }
        Ret::Global(c) => {
            // Arena addresses are far below 2^53: exact as f64.
            out.kind = 7;
            out.num = c as usize as f64;
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn sarko_ret_free(ret: *mut SkRet) {
    let r = unsafe { &mut *ret };
    unsafe {
        if !r.str.is_null() {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(r.str as *mut u8, r.len)));
            r.str = std::ptr::null();
        }
        if !r.list.is_null() {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(r.list as *mut f64, r.list_len)));
            r.list = std::ptr::null();
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn sarko_log(ctx: *mut Context, level: c_int, msg: *const c_char, len: usize) {
    let bytes = unsafe { std::slice::from_raw_parts(msg as *const u8, len) };
    let text = String::from_utf8_lossy(bytes);
    let page = unsafe { sk_page(ctx) };
    match HOST.get() {
        Some((_, log)) if !page.is_null() => log(page, level, &text),
        _ => crate::arena::outside(|| eprintln!("[js, removed frame] {text}")),
    }
}
