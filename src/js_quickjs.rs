//! QuickJS backend (csrc/shim.c). The runtime is allocated through the arena hooks
//! (opaque = slot), so the entire JS heap is inside the tab's arena and survives hibernation
//! with it. Only plain C types cross the FFI boundary.

use super::{Arg, Context, JsBackend, Ret};
use crate::arena;
use std::ffi::{c_char, c_int, c_void, CString};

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
    fn sk_set_budget_ms(ms: u64);
    fn sk_call_bytes(ctx: *mut Context, name: *const c_char, a: f64, p: *const u8, len: usize) -> f64;
}

/// Script time limit for the next entry (the shim arms its deadline from it).
fn budget() {
    unsafe { sk_set_budget_ms(super::time_limit_ms(5000)) }
}

pub struct QuickJs;

fn cstr(s: &str) -> CString {
    CString::new(s.replace(char::from(0), "")).unwrap_or_default()
}

impl JsBackend for QuickJs {
    fn name(&self) -> &'static str {
        "QuickJS-ng (interpreter, in tab arena)"
    }

    fn new_context(&self, slot: usize, host: *mut c_void) -> *mut Context {
        unsafe { sk_new(&FNS, slot as *mut c_void, host) }
    }

    fn eval(&self, ctx: *mut Context, src: &str, file: &str) -> bool {
        let file = cstr(file);
        // JS_Eval requires input[len] == '\0'.
        let mut code = String::with_capacity(src.len() + 1);
        code.push_str(src);
        code.push('\0');
        budget();
        unsafe { sk_eval(ctx, code.as_ptr() as *const c_char, src.len(), file.as_ptr()) == 0 }
    }

    fn call(&self, ctx: *mut Context, name: &str, a: f64, s: Option<&str>) -> f64 {
        let name = cstr(name);
        let (p, l) = s.map_or((std::ptr::null(), 0), |s| (s.as_ptr() as *const c_char, s.len()));
        budget();
        unsafe { sk_call(ctx, name.as_ptr(), a, p, l) }
    }

    fn call_bytes(&self, ctx: *mut Context, name: &str, a: f64, bytes: &[u8]) -> f64 {
        let name = cstr(name);
        budget();
        unsafe { sk_call_bytes(ctx, name.as_ptr(), a, bytes.as_ptr(), bytes.len()) }
    }

    fn load_module(&self, ctx: *mut Context, base: &str, name: &str) -> bool {
        let (b, n) = (cstr(base), cstr(name));
        budget();
        unsafe { sk_load_module(ctx, b.as_ptr(), n.as_ptr()) == 0 }
    }

    fn finish_import(&self, ctx: *mut Context, id: i32, base: &str, spec: &str) {
        let (b, s) = (cstr(base), cstr(spec));
        budget();
        unsafe { sk_finish_import(ctx, id, b.as_ptr(), s.as_ptr()) }
    }

    fn revived(&self, ctx: *mut Context) {
        unsafe { sk_revived(ctx) }
    }

    fn freeze(&self, _ctx: *mut Context) {}

    fn heap_size(&self, ctx: *mut Context) -> usize {
        unsafe { sk_heap_size(ctx) }
    }
    fn new_realm(&self, parent: *mut Context, host: *mut c_void) -> *mut Context {
        // A JSContext on the parent's JSRuntime (shim.c).
        unsafe { sk_new_realm(parent, host) }
    }
    fn free_realm(&self, ctx: *mut Context) {
        unsafe { sk_free_realm(ctx) }
    }
}

fn c_to_str<'a>(p: *const c_char) -> std::borrow::Cow<'a, str> {
    if p.is_null() {
        return "".into();
    }
    unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy()
}

/// Hand a string to C as a leaked box; C copies it and calls `sarko_ret_free` right away.
fn leak_str(s: String, out: &mut SkRet) {
    let b: Box<[u8]> = s.into_bytes().into_boxed_slice();
    out.len = b.len();
    out.str = Box::into_raw(b) as *const u8 as *const c_char;
}

fn ret_str(out: *mut SkRet, s: Option<String>) {
    let out = unsafe { &mut *out };
    if let Some(s) = s {
        out.kind = 2;
        leak_str(s, out);
    }
}

#[unsafe(no_mangle)]
extern "C" fn sarko_module_resolve(ctx: *mut Context, base: *const c_char, spec: *const c_char, out: *mut SkRet) {
    ret_str(out, super::module_resolve(unsafe { sk_page(ctx) }, &c_to_str(base), &c_to_str(spec)));
}

#[unsafe(no_mangle)]
extern "C" fn sarko_module_source(ctx: *mut Context, name: *const c_char, out: *mut SkRet) {
    ret_str(out, super::module_source(unsafe { sk_page(ctx) }, &c_to_str(name)));
}

#[unsafe(no_mangle)]
extern "C" fn sarko_module_dynamic(ctx: *mut Context, base: *const c_char, spec: *const c_char) -> c_int {
    super::module_dynamic(unsafe { sk_page(ctx) }, &c_to_str(base), &c_to_str(spec))
}

#[unsafe(no_mangle)]
extern "C" fn sarko_native(ctx: *mut Context, op: c_int, argc: c_int, args: *const SkArg, ret: *mut SkRet) {
    let host = unsafe { sk_page(ctx) };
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
    let result = super::dispatch(host, op, &args);
    let out = unsafe { &mut *ret };
    // Strings and lists are handed to C as leaked boxes; C copies them into JS values and
    // calls `sarko_ret_free` right away, so nothing outlives the call (and nothing can dangle
    // into an arena that is later hibernated).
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
            // Arena addresses are far below 2^53: exact as f64 (shim.c kind 7).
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
    super::log(unsafe { sk_page(ctx) }, level, &String::from_utf8_lossy(bytes));
}
