#![allow(clashing_extern_declarations)] // small Win32 declarations per module; signatures differ only in pointer types
//! SpiderMonkey, the JS engine (prebuilt mozjs 153; Windows: MSVC target; see
//! tasks/js-engine.md). Behind `js.rs`: prelude.js/platform.js run on it
//! unchanged, with `__n(op, ...args)` a native function calling the shared dispatcher.
//!
//! Memory: hooks.rs routes SpiderMonkey's malloc and page reservations into the tab's arena;
//! world.rs gives each tab its own SpiderMonkey process state (statics + TLS), saved with the
//! tab and adopted on revive, and runs background tasks on a worker we own.
//!
//! Every entry (`with_cx`) runs on the page thread inside the tab's slot and makes the tab's
//! world live; background tasks may outlive it (world.rs drains them before a switch,
//! freeze, snapshot, reset or unmap).

mod conform;
mod hooks;
mod statics;
#[cfg(windows)]
pub(crate) use statics::map_for;
mod wasm_stream;
pub(crate) mod stencil;
mod watchdog;
pub(crate) mod world;

use crate::arena;
use crate::js::{self, Arg, Context, Ret};
use mozjs::conversions::{jsstr_to_string, Utf8Chars};
use mozjs::gc::ValueArray;
use mozjs::jsapi::{ModuleType, 
    CallArgs, GetModuleRequestSpecifier, GetModuleScript, GetPromiseState, Heap, IsPromiseObject, JSContext, JSObject, JSScript, JSString,
    JSTracer, OnNewGlobalHookOption, PromiseState, Value,
};
use mozjs::jsval::{BooleanValue, DoubleValue, NullValue, ObjectValue, StringValue, UndefinedValue};
use mozjs::rooted;
use mozjs::rust::{transform_str_to_source_text, CompileOptionsWrapper, RealmOptions, SIMPLE_GLOBAL_CLASS};
use std::cell::Cell;
use std::ffi::{c_void, CString};
use std::ptr::{null_mut, NonNull};

/// The engine (`js.rs` calls it as `js_sm::SpiderMonkey`).
pub struct SpiderMonkey;

/// One JS context = one global of the slot's runtime. In the tab's arena. The box is never
/// freed (realm privates and DOM reflectors point at it; `host` is null once removed).
pub struct SmCtx {
    global: Heap<*mut JSObject>,
    pub(crate) host: *mut c_void,
    slot: usize,
    /// The realm's DOM reflectors (bindings/sm.rs).
    pub(crate) dom: crate::bindings::sm::RealmDom,
    /// FinalizationRegistry cleanup functions SpiderMonkey queued for this realm (`fr_queue`),
    /// run after the entry's jobs (`run_jobs`). Traced by `trace_ctx`.
    fr: std::cell::RefCell<Vec<Box<Heap<*mut JSObject>>>>,
    /// Promises the rejection tracker reported for this realm (`track_rejection`; true =
    /// handled since), handed to JS after the entry's jobs (`run_jobs`). Traced by `trace_ctx`.
    rejections: std::cell::RefCell<Vec<(Box<Heap<*mut JSObject>>, bool)>>,
    /// Scripts collecting delazifications for the stencil cache (stencil.rs). Traced by
    /// `trace_ctx`.
    collecting: std::cell::RefCell<Vec<stencil::Collecting>>,
}

thread_local! {
    /// Context of the innermost engine entry on this thread (natives and hooks need its host).
    static CURRENT: Cell<*const SmCtx> = const { Cell::new(std::ptr::null()) };
    /// Nesting of `with_cx` entries on this thread (run_jobs: microtasks at the outermost only).
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn current() -> &'static SmCtx {
    // Safety: set by `with_cx` for the duration of every entry; SpiderMonkey only calls back
    // (natives, module hooks, the job preparer) from inside an entry.
    unsafe { &*CURRENT.with(|c| c.get()) }
}

/// Run an engine entry for `ctx`: inside its slot, its world live.
fn with_cx<R>(ctx: *mut Context, f: impl FnOnce(*mut JSContext, &SmCtx) -> R) -> R {
    let (r, ran) = entry(ctx, f);
    if ran >= LONG_TASK {
        // Not through `with_cx`: the observers' part is no task of its own, else a slow one would
        // report itself for ever. Workers have no Long Tasks API; the name is their script's there.
        entry(ctx, |cx, c| {
            if crate::web::calling_worker(c.host as *mut crate::engine::Root) == 0 {
                call_in(cx, c, "__sarko_longtask", ran.as_secs_f64() * 1e3, |_| UndefinedValue()); // webstd/perf.js
            }
        });
    }
    r
}

/// The entry itself, and how long the outermost one ran.
fn entry<R>(ctx: *mut Context, f: impl FnOnce(*mut JSContext, &SmCtx) -> R) -> (R, std::time::Duration) {
    // Safety: contexts are SmCtx boxes made by `new_context`, alive as long as their arena.
    let c = unsafe { &*(ctx as *const SmCtx) };
    let mut ran = std::time::Duration::ZERO;
    let r = arena::with_slot(c.slot, || {
        world::enter(c.slot);
        let cx = world::tab(c.slot).expect("SpiderMonkey world").cx;
        let prev = CURRENT.with(|cur| cur.replace(c));
        let outer = prev.is_null();
        DEPTH.with(|d| d.set(d.get() + 1));
        if outer {
            js::begin_turn(); // forced-layout cache key (webstd::fresh)
            watchdog::arm(cx, js::time_limit_ms(10_000));
        }
        // Safety (realm): the global is rooted by the context's tracer.
        let realm = unsafe { mozjs::jsapi::EnterRealm(cx, c.global.get()) };
        let r = f(cx, c);
        if outer {
            // Safety: outermost entry: no page code on the stack.
            unsafe { stencil::finish(cx, c, false) };
        }
        unsafe { mozjs::jsapi::LeaveRealm(cx, realm) };
        if outer {
            ran = watchdog::disarm();
        }
        CURRENT.with(|cur| cur.set(prev));
        DEPTH.with(|d| d.set(d.get() - 1));
        r
    });
    (r, ran)
}

/// A task of this length is a long one (Long Tasks API).
const LONG_TASK: std::time::Duration = std::time::Duration::from_millis(50);

/// A `mozjs::context::JSContext` view for the wrappers that take one.
fn wrap(cx: *mut JSContext) -> mozjs::context::JSContext {
    // Safety: cx is the live context of the current entry.
    unsafe { mozjs::context::JSContext::from_ptr(NonNull::new_unchecked(cx)) }
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

unsafe fn new_string(cx: *mut JSContext, s: &str) -> *mut JSString {
    let chars = Utf8Chars::from(s);
    unsafe { mozjs::jsapi::JS_NewStringCopyUTF8N(cx, &*chars) }
}

unsafe fn string_of(cx: *mut JSContext, s: *mut JSString) -> String {
    match NonNull::new(s) {
        Some(s) => unsafe { jsstr_to_string(&wrap(cx), s) },
        None => String::new(),
    }
}

/// ToString(v); None (exception cleared) if it threw.
unsafe fn to_string(cx: *mut JSContext, v: mozjs::jsapi::HandleValue) -> Option<String> {
    unsafe {
        let s = if v.get().is_string() { v.get().to_string() } else { mozjs::jsapi::js::ToStringSlow(cx, v) };
        if s.is_null() {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return None;
        }
        Some(string_of(cx, s))
    }
}

/// Report and clear the pending exception (message, then stack).
unsafe fn report(cx: *mut JSContext, host: *mut c_void) {
    unsafe {
        if !mozjs::jsapi::JS_IsExceptionPending(cx) {
            return; // uncatchable (out of memory, terminated)
        }
        rooted!(in(cx) let mut exc = UndefinedValue());
        mozjs::jsapi::JS_GetPendingException(cx, exc.handle_mut().into());
        mozjs::jsapi::JS_ClearPendingException(cx);
        let msg = to_string(cx, exc.handle().into()).unwrap_or_else(|| "<exception>".into());
        js::log(host, js::UNCAUGHT, &msg);
        if exc.get().is_object() {
            rooted!(in(cx) let obj = exc.get().to_object());
            rooted!(in(cx) let mut stack = UndefinedValue());
            if mozjs::jsapi::JS_GetProperty(cx, obj.handle().into(), c"stack".as_ptr(), stack.handle_mut().into()) && stack.get().is_string() {
                let s = string_of(cx, stack.get().to_string());
                if !s.is_empty() {
                    js::log(host, js::UNCAUGHT, &s);
                }
            } else {
                mozjs::jsapi::JS_ClearPendingException(cx);
            }
        }
        // HTML "report an exception": `error` at the window (window.onerror, error trackers).
        // Logged above, not by the page, so the embedder's page_error never depends on page JS.
        rooted!(in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx));
        if !global.get().is_null() {
            rooted!(in(cx) let mut f = UndefinedValue());
            if mozjs::jsapi::JS_GetProperty(cx, global.handle().into(), c"__sarko_uncaught".as_ptr(), f.handle_mut().into()) && f.get().is_object() {
                rooted!(in(cx) let args = ValueArray::new([exc.get()]));
                rooted!(in(cx) let mut r = UndefinedValue());
                let args = mozjs::jsapi::HandleValueArray::from(&args);
                mozjs::jsapi::JS_CallFunctionValue(cx, global.handle().into(), f.handle().into(), &args, r.handle_mut().into());
            }
            mozjs::jsapi::JS_ClearPendingException(cx);
        }
    }
}

unsafe fn throw(cx: *mut JSContext, msg: &str) {
    let m = cstr(msg);
    unsafe { mozjs::glue::ReportErrorUTF8(cx, m.as_ptr()) };
}

fn throw_type(cx: *mut JSContext, msg: &str) {
    mozjs::error::throw_type_error(&mut wrap(cx), &cstr(msg));
}

/// Run queued promise jobs (microtasks). Uncaught job errors arrive in `prepare`.
/// Only at the outermost entry (HTML "perform a microtask checkpoint" runs when the JS stack is
/// empty): a call a native op makes back into JS (live child lists, slotchange) must not run
/// the page's microtasks in the middle of its script (MutationObserver records were delivered
/// before the script's own takeRecords()).
unsafe fn run_jobs(cx: *mut JSContext) {
    if DEPTH.with(|d| d.get()) > 1 {
        return;
    }
    unsafe {
        mozjs::jsapi::RunJobs(cx);
        // FinalizationRegistry callbacks queued during this entry's GCs (as a task would).
        let c = current();
        // One at a time: what is still queued stays traced (trace_ctx) while script runs.
        let queued = c.fr.borrow().len();
        if queued > 0 {
            rooted!(in(cx) let global = c.global.get());
            for _ in 0..queued {
                let f = c.fr.borrow_mut().remove(0);
                rooted!(in(cx) let fv = ObjectValue(f.get()));
                rooted!(in(cx) let mut r = UndefinedValue());
                let none = mozjs::jsapi::HandleValueArray { length_: 0, elements_: std::ptr::null() };
                if !mozjs::jsapi::JS_CallFunctionValue(cx, global.handle().into(), fv.handle().into(), &none, r.handle_mut().into()) {
                    report(cx, c.host);
                }
            }
            mozjs::jsapi::RunJobs(cx);
        }
        // HTML "notify about rejected promises": the realm's webstd/rejections.js gets each
        // promise the tracker reported (it fires unhandledrejection a task later).
        loop {
            let tracked = c.rejections.borrow().len();
            if tracked == 0 {
                break;
            }
            rooted!(in(cx) let global = c.global.get());
            rooted!(in(cx) let mut hook = UndefinedValue());
            if !mozjs::jsapi::JS_GetProperty(cx, global.handle().into(), c"__sarko_rejection".as_ptr(), hook.handle_mut().into()) || !hook.get().is_object() {
                mozjs::jsapi::JS_ClearPendingException(cx);
                break;
            }
            // One at a time, as above: the hook can collect the ones not reported yet.
            for _ in 0..tracked {
                let (promise, handled) = c.rejections.borrow_mut().remove(0);
                rooted!(in(cx) let pobj = promise.get());
                rooted!(in(cx) let mut reason = UndefinedValue());
                mozjs::glue::JS_GetPromiseResult(pobj.handle().into(), reason.handle_mut().into());
                rooted!(in(cx) let args = ValueArray::new([ObjectValue(pobj.get()), reason.get(), BooleanValue(handled)]));
                rooted!(in(cx) let mut r = UndefinedValue());
                if !mozjs::jsapi::JS_CallFunctionValue(cx, global.handle().into(), hook.handle().into(), &mozjs::jsapi::HandleValueArray::from(&args), r.handle_mut().into()) {
                    report(cx, c.host);
                }
            }
            mozjs::jsapi::RunJobs(cx);
        }
        // WeakRef targets are kept alive only until the end of the job (ECMA-262 ClearKeptObjects).
        mozjs::jsapi::ClearKeptObjects(cx);
    }
}

/// Script environment preparer: SpiderMonkey runs uncaught-job reporting (and other host
/// callbacks) through it.
unsafe extern "C" fn prepare(global: mozjs::jsapi::HandleObject, closure: *mut mozjs::jsapi::ScriptEnvironmentPreparer_Closure) {
    let c = current();
    let cx = world::tab(c.slot).unwrap().cx;
    unsafe {
        let realm = mozjs::jsapi::EnterRealm(cx, global.get());
        if !mozjs::glue::RunScriptEnvironmentPreparerClosure(cx, closure) {
            report(cx, c.host);
        }
        mozjs::jsapi::LeaveRealm(cx, realm);
    }
}

/// Weak-pointer zones callback of a realm (sitefix): weak DOM reflectors (bindings/sm.rs).
/// Registered per realm and never removed (removal goes by callback, not data); a removed
/// realm's SmCtx stays allocated with a null host, which makes every reflector strong.
unsafe extern "C" fn weak_ctx(trc: *mut JSTracer, data: *mut c_void) {
    // Safety: `data` is an SmCtx made by `new_context`; the box is never freed.
    unsafe {
        let c = &*(data as *const SmCtx);
        // The dead list lives in the tab arena, whichever arena the GC started in.
        arena::with_slot(c.slot, || c.dom.sweep(trc, c.host));
    }
}

unsafe extern "C" fn trace_ctx(trc: *mut JSTracer, data: *mut c_void) {
    use mozjs::gc::Traceable;
    // Safety: `data` is a live SmCtx registered in `new_context`.
    unsafe {
        let c = &*(data as *const SmCtx);
        c.global.trace(trc);
        c.dom.trace(trc, c.host);
        for f in c.fr.borrow().iter() {
            f.trace(trc);
        }
        for (p, _) in c.rejections.borrow().iter() {
            p.trace(trc);
        }
        for p in c.collecting.borrow().iter() {
            p.trace(trc);
        }
    }
}

/// SpiderMonkey's FinalizationRegistry host hook (called during GC, must not GC): queue the
/// cleanup for the incumbent global's context, like the shell does.
unsafe extern "C" fn fr_queue(cleanup: *mut mozjs::jsapi::JSFunction, incumbent: *mut JSObject, _: *mut c_void) {
    // Safety: realm privates are SmCtx boxes (new_context), alive as long as their arena.
    unsafe {
        // No incumbent global (GC outside a script): the entry's context, if any.
        let realm = if incumbent.is_null() { std::ptr::null_mut() } else { mozjs::jsapi::JS::GetObjectRealmOrNull(incumbent) };
        let c = if realm.is_null() { CURRENT.with(|c| c.get()) } else { mozjs::jsapi::JS::GetRealmPrivate(realm) as *const SmCtx };
        if let Some(c) = c.as_ref() {
            let h = Box::new(Heap::default());
            h.set(cleanup as *mut JSObject);
            c.fr.borrow_mut().push(h);
        }
    }
}

/// SpiderMonkey's promise rejection tracker (HTML HostPromiseRejectionTracker): a promise
/// rejected with no handler, or handled after that, is queued for its realm's context; may
/// not run JS, so `run_jobs` delivers the list after the microtask checkpoint.
unsafe extern "C" fn track_rejection(_cx: *mut JSContext, _muted: bool, promise: mozjs::jsapi::HandleObject, state: mozjs::jsapi::PromiseRejectionHandlingState, _: *mut c_void) {
    // Safety: realm privates are SmCtx boxes (new_context), alive as long as their arena.
    unsafe {
        let realm = mozjs::jsapi::JS::GetObjectRealmOrNull(promise.get());
        let c = if realm.is_null() { CURRENT.with(|c| c.get()) } else { mozjs::jsapi::JS::GetRealmPrivate(realm) as *const SmCtx };
        if let Some(c) = c.as_ref() {
            let h = Box::new(Heap::default());
            h.set(promise.get());
            c.rejections.borrow_mut().push((h, state == mozjs::jsapi::PromiseRejectionHandlingState::Handled));
        }
    }
}

// ---------------------------------------------------------------------------------------
// __n: the native-op dispatcher

// WebGL calls carry up to 18 (texImage: context, entry point and 16 arguments).
const MAX_ARGS: u32 = 20;

unsafe extern "C" {
    /// SpiderMonkey's shell testing functions (inIon, gc, ...): only with SARKO_SM_TESTING=1.
    #[cfg_attr(windows, link_name = "?DefineTestingFunctions@js@@YA_NPEAUJSContext@@V?$Handle@PEAVJSObject@@@JS@@_N2@Z")]
    #[cfg_attr(not(windows), link_name = "_ZN2js22DefineTestingFunctionsEP9JSContextN2JS6HandleIP8JSObjectEEbb")]
    fn define_testing_functions(cx: *mut JSContext, obj: mozjs::jsapi::HandleObject, fuzzing_safe: bool, disable_oom: bool) -> bool;
    /// The module's import.meta object, created through meta_hook on first use and cached.
    #[cfg_attr(windows, link_name = "?GetOrCreateModuleMetaObject@js@@YAPEAVJSObject@@PEAUJSContext@@V?$Handle@PEAVJSObject@@@JS@@@Z")]
    #[cfg_attr(not(windows), link_name = "_ZN2js27GetOrCreateModuleMetaObjectEP9JSContextN2JS6HandleIP8JSObjectEE")]
    fn get_or_create_module_meta(cx: *mut JSContext, module: mozjs::jsapi::HandleObject) -> *mut JSObject;
}

/// document.all (HTML IsHTMLDDA, Annex B): falsy and typeof "undefined", yet a distinct object.
/// Scripts test `x !== document.all` (polymer-resin on YouTube). The class lives in the exe
/// image (no ASLR), so objects of it hibernate with the tab.
static HTMLDDA_CLASS: mozjs::jsapi::JSClass = mozjs::jsapi::JSClass {
    name: c"HTMLAllCollection".as_ptr(),
    flags: mozjs::jsapi::JSCLASS_EMULATES_UNDEFINED,
    cOps: std::ptr::null(),
    spec: std::ptr::null(),
    ext: std::ptr::null(),
    oOps: std::ptr::null(),
};

unsafe extern "C" fn htmldda(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    // Safety: called by SpiderMonkey with a valid argument vector.
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let o = mozjs::jsapi::JS_NewObject(cx, &HTMLDDA_CLASS);
        if o.is_null() {
            return false;
        }
        args.rval().set(ObjectValue(o));
        true
    }
}

/// `__sarko_platform_fn(f)`: whether `f` was defined by a boot script (conform.js shows such
/// functions as native code). Boot scripts are evaluated as "sarko:<name>"; code they compile
/// at run time (event handler attributes, string timers) is "sarko:<name> line N > eval"
/// (SpiderMonkey's FormatIntroducedFilename) and stays page code, except the API modules boot
/// scripts compile on first use. A function from another realm of the tab (an iframe asking
/// about its parent's functions) is looked through its cross-compartment wrapper.
unsafe extern "C" fn platform_fn(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    // Safety: called by SpiderMonkey with a valid argument vector; the function is rooted
    // while its script is looked up.
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let mut yes = false;
        if argc > 0 && args.get(0).is_object() {
            // Another realm's function (an iframe's Function.prototype.toString called on the
            // parent's createElement) arrives as a cross-compartment wrapper: look at its target.
            let o = args.get(0).to_object();
            let target = mozjs::jsapi::js::CheckedUnwrapDynamic(o, cx, false);
            let target = if target.is_null() { o } else { target };
            rooted!(in(cx) let f = mozjs::jsapi::JS_GetObjectFunction(target));
            if !f.get().is_null() {
                // The script lookup may delazify: do it in the function's own realm.
                let realm = mozjs::jsapi::EnterRealm(cx, target);
                let script = mozjs::jsapi::JS_GetFunctionScript(cx, f.handle().into());
                mozjs::jsapi::LeaveRealm(cx, realm);
                if script.is_null() {
                    mozjs::jsapi::JS_ClearPendingException(cx); // natives have no script; OOM delazifying
                } else {
                    let name = mozjs::jsapi::JS_GetScriptFilename(script);
                    if !name.is_null() {
                        let name = std::ffi::CStr::from_ptr(name).to_bytes();
                        // Lazily compiled API modules (canvas, IndexedDB, WebGL, WebGPU: a boot
                        // script's `new Function`, "sarko:web line 102 > Function") are platform
                        // code too; prelude's are event handler attributes, page code.
                        let lazy_module = name.ends_with(b" > Function") && !name.starts_with(b"sarko:prelude") && name.windows(3).filter(|w| *w == b" > ").count() == 1;
                        yes = name.starts_with(b"sarko:") && (lazy_module || !name.windows(3).any(|w| w == b" > "));
                    }
                }
            }
        }
        args.rval().set(mozjs::jsval::BooleanValue(yes));
        true
    }
}

unsafe extern "C" fn native(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let op = if argc > 0 && args.get(0).get().is_number() { args.get(0).get().to_number() as i32 } else { 0 };
        call_host(cx, &args, argc, 1, js::borrows(op), |host, a| js::dispatch(host, op, a))
    }
}

/// Where the bytes of an ArrayBuffer or ArrayBufferView are (any element type; a cross-compartment
/// wrapper is unwrapped), length 0 when detached. None for other objects. Good until script or
/// GC runs; those of shared memory may change at any time.
fn buffer_at(o: *mut JSObject) -> Option<(*const u8, usize)> {
    use mozjs::typedarray::{ArrayBuffer, ArrayBufferView};
    let detached = (std::ptr::NonNull::dangling().as_ptr() as *const u8, 0);
    // SAFETY: only addresses and lengths are taken. The view is asked directly, since mozjs's
    // accessors assert that it is not on shared memory.
    unsafe {
        if let Ok(v) = ArrayBufferView::from(o) {
            let (mut len, mut shared, mut data) = (0, false, null_mut());
            mozjs::jsapi::GetArrayBufferViewLengthAndData(*v.underlying_object(), &mut len, &mut shared, &mut data);
            return Some(if data.is_null() { detached } else { (data as *const u8, len) });
        }
        let b = ArrayBuffer::from(o).ok()?;
        Some(b.as_slice().map_or(detached, |s| (s.as_ptr(), s.len())))
    }
}
/// `__n`: arguments from index `first` on (at most MAX_ARGS),
/// `f(host, args)`, result into rval. False with an exception pending if it threw.
unsafe fn call_host(cx: *mut JSContext, args: &CallArgs, argc: u32, first: u32, borrow: bool, f: impl FnOnce(*mut c_void, &[Arg]) -> Ret) -> bool {
    unsafe {
        let mut list: [Arg; MAX_ARGS as usize] = std::array::from_fn(|_| Arg::None);
        let n = argc.min(first + MAX_ARGS).saturating_sub(first);
        let mut lent = 0u64;
        for (k, i) in (first..first + n).enumerate() {
            let v = args.get(i);
            let val = v.get();
            list[k] = if val.is_undefined() || val.is_null() {
                Arg::None
            } else if val.is_boolean() {
                Arg::Num(val.to_boolean() as i32 as f64)
            } else if val.is_number() {
                Arg::Num(val.to_number())
            } else if let Some((p, len)) = if val.is_object() { buffer_at(val.to_object()) } else { None } {
                if borrow {
                    lent |= 1 << k; // below, once no later argument can run script or GC
                    Arg::None
                } else {
                    // SAFETY: just asked for; nothing ran since.
                    Arg::Bytes(std::slice::from_raw_parts(p, len).to_vec().into())
                }
            } else {
                let s = if val.is_string() { val.to_string() } else { mozjs::jsapi::js::ToStringSlow(cx, v) };
                if s.is_null() {
                    return false; // ToString threw
                }
                Arg::Str(string_of(cx, s))
            };
        }
        for k in (0..n as usize).filter(|k| lent >> k & 1 != 0) {
            if let Some((p, len)) = buffer_at(args.get(first + k as u32).get().to_object()) {
                list[k] = Arg::Bytes(js::Bytes::Raw(p, len));
            }
        }
        // The realm the native runs in, not the entry's context (iframes call each other).
        let rc = mozjs::jsapi::JS::GetRealmPrivate(mozjs::jsapi::JS::GetCurrentRealmOrNull(cx)) as *const SmCtx;
        let host = if rc.is_null() { current().host } else { (*rc).host };
        let ret = f(host, &list[..n as usize]);
        let rval = args.rval();
        match ret {
            Ret::Undef => rval.set(UndefinedValue()),
            Ret::Null => rval.set(NullValue()),
            Ret::Num(n) => rval.set(DoubleValue(n)),
            Ret::Bool(b) => rval.set(BooleanValue(b)),
            Ret::Str(s) => {
                let js = new_string(cx, &s);
                if js.is_null() {
                    return false;
                }
                rval.set(StringValue(&*js));
            }
            Ret::Bytes(b) => {
                rooted!(in(cx) let mut arr = null_mut::<JSObject>());
                // cx is the live context; `arr` roots the new array until it is returned.
                if mozjs::typedarray::Uint8Array::create(&mut wrap(cx), mozjs::typedarray::CreateWith::Slice(&b), arr.handle_mut()).is_err() {
                    return false;
                }
                rval.set(ObjectValue(arr.get()));
            }
            Ret::Memory(at, len) => {
                let b = mozjs::jsapi::JS::NewArrayBufferWithUserOwnedContents(cx, len, at as *mut c_void);
                if b.is_null() {
                    return false;
                }
                rval.set(ObjectValue(b));
            }
            Ret::List(v) => {
                // Numbers are not GC things: a plain slice can back the HandleValueArray.
                let vals: Vec<Value> = v.iter().map(|&n| DoubleValue(n)).collect();
                let arr = mozjs::jsapi::HandleValueArray { length_: vals.len(), elements_: vals.as_ptr() };
                let a = mozjs::jsapi::NewArrayObject(cx, &arr);
                if a.is_null() {
                    return false;
                }
                rval.set(ObjectValue(a));
            }
            Ret::Global(other) => {
                if other.is_null() {
                    rval.set(NullValue());
                } else {
                    // Another realm's global (same-origin iframe): wrapped for this compartment.
                    rooted!(in(cx) let mut v = ObjectValue((*(other as *const SmCtx)).global.get()));
                    if !mozjs::jsapi::JS_WrapValue(cx, v.handle_mut().into()) {
                        return false;
                    }
                    rval.set(v.get());
                }
            }
            Ret::Script(src, file, muted) => {
                if !stencil::run(cx, &src, &file) {
                    if muted && mozjs::jsapi::JS_IsExceptionPending(cx) {
                        mozjs::jsapi::JS_ClearPendingException(cx);
                        throw(cx, "sarko:muted"); // web/worker.js importScripts
                    }
                    return false;
                }
                args.rval().set(UndefinedValue());
            }
            Ret::Throw(s) => {
                throw(cx, &s);
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------------------
// Modules. The host prefetches whole graphs, so loading is synchronous.
// Module records are kept by URL on the hidden global `__sarko_modules`; parked import()
// calls on `__sarko_imports` (payload) and `__sarko_import_reqs` (request), by id.

unsafe fn hidden(cx: *mut JSContext, name: &std::ffi::CStr) -> *mut JSObject {
    let c = current();
    unsafe {
        rooted!(in(cx) let global = c.global.get());
        rooted!(in(cx) let mut v = UndefinedValue());
        if mozjs::jsapi::JS_GetProperty(cx, global.handle().into(), name.as_ptr(), v.handle_mut().into()) && v.get().is_object() {
            return v.get().to_object();
        }
        rooted!(in(cx) let obj = mozjs::jsapi::JS_NewPlainObject(cx));
        rooted!(in(cx) let val = ObjectValue(obj.get()));
        mozjs::jsapi::JS_SetProperty(cx, global.handle().into(), name.as_ptr(), val.handle().into());
        obj.get()
    }
}

/// The module record for `url`: cached, or compiled from the host's prefetched source as a
/// module of `kind` (JavaScript, or `with { type: "json" | "text" }`). Null with an exception
/// pending on failure.
unsafe fn module(cx: *mut JSContext, url: &str, kind: ModuleType) -> *mut JSObject {
    let host = current().host;
    let other = matches!(kind, ModuleType::JSON | ModuleType::Text);
    let key: Vec<u16> = if other { format!("{}:{url}", kind as u32).encode_utf16().collect() } else { url.encode_utf16().collect() };
    unsafe {
        rooted!(in(cx) let map = hidden(cx, c"__sarko_modules"));
        rooted!(in(cx) let mut v = UndefinedValue());
        if mozjs::jsapi::JS_GetUCProperty(cx, map.handle().into(), key.as_ptr(), key.len(), v.handle_mut().into()) && v.get().is_object() {
            return v.get().to_object();
        }
        let Some(src) = js::module_source(host, url, kind as u32) else {
            throw_type(cx, &format!("could not load module '{url}'"));
            return null_mut();
        };
        if other {
            let opts = CompileOptionsWrapper::new(&wrap(cx), cstr(url), 1);
            rooted!(in(cx) let m = if matches!(kind, ModuleType::JSON) {
                let mut source = transform_str_to_source_text(&src);
                mozjs::jsapi::CompileJsonModule1(cx, opts.ptr, &mut source)
            } else {
                rooted!(in(cx) let text = StringValue(&*new_string(cx, &src)));
                mozjs::jsapi::CreateDefaultExportSyntheticModule(cx, text.handle().into())
            });
            if !m.get().is_null() {
                rooted!(in(cx) let mv = ObjectValue(m.get()));
                mozjs::jsapi::JS_SetUCProperty(cx, map.handle().into(), key.as_ptr(), key.len(), mv.handle().into());
            }
            return m.get();
        }
        // Through the stencil cache (stencil.rs); a parse reports errors when it does not apply.
        rooted!(in(cx) let m = match stencil::module(cx, &src, url) {
            Some(m) => m,
            None => {
                let opts = CompileOptionsWrapper::new(&wrap(cx), cstr(url), 1);
                let mut source = transform_str_to_source_text(&src);
                mozjs::jsapi::CompileModule1(cx, opts.ptr, &mut source)
            }
        });
        if m.get().is_null() {
            return null_mut();
        }
        // Create import.meta now: meta_hook reads the module's script, which SpiderMonkey
        // releases once the module has evaluated (ModuleObject::script() then hits
        // MOZ_RELEASE_ASSERT(ptr)); a first import.meta inside a function called later aborted
        // the process (12 of the Tranco top 500, tasks/corpus.md). Later uses get this object.
        if get_or_create_module_meta(cx, m.handle().into()).is_null() {
            return null_mut();
        }
        rooted!(in(cx) let mv = ObjectValue(m.get()));
        mozjs::jsapi::JS_SetUCProperty(cx, map.handle().into(), key.as_ptr(), key.len(), mv.handle().into());
        m.get()
    }
}

unsafe fn script_file(script: *mut JSScript) -> String {
    if script.is_null() {
        return String::new();
    }
    let p = unsafe { mozjs::jsapi::JS_GetScriptFilename(script) };
    if p.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

unsafe extern "C" fn load_hook(
    cx: *mut JSContext,
    referrer: mozjs::jsapi::Handle<*mut JSScript>,
    request: mozjs::jsapi::Handle<*mut JSObject>,
    _host_defined: mozjs::jsapi::HandleValue,
    payload: mozjs::jsapi::HandleValue,
    _line: u32,
    _col: mozjs::jsapi::ColumnNumberOneOrigin,
) -> bool {
    let host = current().host;
    unsafe {
        let spec = string_of(cx, GetModuleRequestSpecifier(cx, request));
        let base = script_file(referrer.get());
        rooted!(in(cx) let pobj = if payload.get().is_object() { payload.get().to_object() } else { null_mut() });
        if !pobj.get().is_null() && IsPromiseObject(pobj.handle().into()) {
            // import(): park until the host has prefetched the graph (`finish_import`).
            let id = js::module_dynamic(host, &base, &spec);
            if id <= 0 {
                // Resolution failed (HTML "resolve a module specifier" throws a TypeError).
                throw_type(cx, &format!("Failed to resolve module specifier \"{spec}\""));
                return false;
            }
            rooted!(in(cx) let payloads = hidden(cx, c"__sarko_imports"));
            rooted!(in(cx) let reqs = hidden(cx, c"__sarko_import_reqs"));
            rooted!(in(cx) let rv = ObjectValue(request.get()));
            return mozjs::jsapi::JS_SetElement(cx, payloads.handle().into(), id as u32, payload)
                && mozjs::jsapi::JS_SetElement(cx, reqs.handle().into(), id as u32, rv.handle().into());
        }
        let Some(url) = js::module_resolve(host, &base, &spec) else {
            throw_type(cx, &format!("Failed to resolve module specifier \"{spec}\""));
            return false;
        };
        let kind = mozjs::jsapi::GetModuleRequestType(cx, request);
        rooted!(in(cx) let m = module(cx, &url, kind));
        if m.get().is_null() {
            return false;
        }
        mozjs::jsapi::FinishLoadingImportedModule(cx, referrer, request, payload, m.handle().into(), false)
    }
}

unsafe extern "C" fn meta_hook(cx: *mut JSContext, record: mozjs::jsapi::HandleObject, meta: mozjs::jsapi::HandleObject) -> bool {
    unsafe {
        let url = script_file(GetModuleScript(record));
        rooted!(in(cx) let s = StringValue(&*new_string(cx, &url)));
        if !mozjs::jsapi::JS_SetProperty(cx, meta, c"url".as_ptr(), s.handle().into()) {
            return false;
        }
        // import.meta.resolve (HTML 8.1.5.4): a function bound to this module, which keeps the
        // module's name (its resolve base) in reserved slot 0.
        let f = mozjs::jsapi::NewFunctionWithReserved(cx, Some(meta_resolve), 1, 0, c"resolve".as_ptr());
        if f.is_null() {
            return false;
        }
        rooted!(in(cx) let fo = ObjectValue(mozjs::jsapi::JS_GetFunctionObject(f)));
        mozjs::jsapi::SetFunctionNativeReserved(fo.get().to_object(), 0, &s.get());
        mozjs::jsapi::JS_SetProperty(cx, meta, c"resolve".as_ptr(), fo.handle().into())
    }
}

/// `import.meta.resolve(specifier)`: the module host's resolution, or a TypeError.
unsafe extern "C" fn meta_resolve(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    // Safety: called by SpiderMonkey with a valid argument vector; the callee was made by
    // meta_hook, so reserved slot 0 holds the module name string.
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let base = *mozjs::jsapi::GetFunctionNativeReserved(args.callee(), 0);
        let base = if base.is_string() { string_of(cx, base.to_string()) } else { String::new() };
        let Some(spec) = to_string(cx, args.get(0)) else { return false };
        match js::module_resolve(current().host, &base, &spec) {
            Some(url) => {
                args.rval().set(StringValue(&*new_string(cx, &url)));
                true
            }
            None => {
                throw_type(cx, &format!("Failed to resolve module specifier \"{spec}\""));
                false
            }
        }
    }
}

thread_local! {
    /// Outcome of the last synchronous LoadRequestedModules: None ok, Some(error) failed.
    static LOAD_ERROR: Cell<Option<Value>> = const { Cell::new(None) };
}

unsafe extern "C" fn loaded_ok(_cx: *mut JSContext, _host_defined: mozjs::jsapi::HandleValue) -> bool {
    true
}

unsafe extern "C" fn loaded_err(_cx: *mut JSContext, _host_defined: mozjs::jsapi::HandleValue, error: mozjs::jsapi::HandleValue) -> bool {
    // Read right after LoadRequestedModules returns, before anything can GC.
    LOAD_ERROR.with(|e| e.set(Some(error.get())));
    true
}

/// Report a rejected module evaluation promise.
unsafe fn report_rejection(cx: *mut JSContext, host: *mut c_void, p: *mut JSObject) -> bool {
    unsafe {
        rooted!(in(cx) let p = p);
        if p.get().is_null() || !IsPromiseObject(p.handle().into()) || GetPromiseState(p.handle().into()) != PromiseState::Rejected {
            return false;
        }
        rooted!(in(cx) let mut v = UndefinedValue());
        mozjs::glue::JS_GetPromiseResult(p.handle().into(), v.handle_mut().into());
        mozjs::jsapi::JS_SetPendingException(cx, v.handle().into(), mozjs::jsapi::ExceptionStackBehavior::Capture);
        report(cx, host);
        true
    }
}

/// Measurement knobs (tasks/perf-js.md), read once per process on the system heap (never
/// inside a tab arena): SARKO_SM_GC=<JSGCParamKey>=<u32>,... and
/// SARKO_SM_JIT=<JSJitCompilerOption>=<u32>,... (numeric ids from jsapi), applied when a
/// tab's runtime is created; SARKO_SM_TRIM=<bits> for `trim_for_hibernation`; SARKO_SM_TRIM_LOG
/// times it and the stencil cache's delazification re-encodes (stencil.rs `finish`). Not
/// product settings: the defaults are the product.
struct Knobs {
    gc: Vec<(u32, u32)>,
    jit: Vec<(u32, u32)>,
    trim: u32,
    trim_log: bool,
}

fn knobs() -> &'static Knobs {
    static K: std::sync::OnceLock<Knobs> = std::sync::OnceLock::new();
    K.get_or_init(|| {
        arena::outside(|| {
            let pairs = |var: &str| -> Vec<(u32, u32)> {
                std::env::var(var).unwrap_or_default().split(',').filter_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    Some((k.trim().parse().ok()?, v.trim().parse().ok()?))
                }).collect()
            };
            Knobs {
                gc: pairs("SARKO_SM_GC"),
                jit: pairs("SARKO_SM_JIT"),
                trim: std::env::var("SARKO_SM_TRIM").ok().and_then(|v| v.parse().ok()).unwrap_or(5),
                trim_log: std::env::var_os("SARKO_SM_TRIM_LOG").is_some(),
            }
        })
    })
}

unsafe fn tuning(cx: *mut JSContext) {
    for &(k, v) in &knobs().gc {
        if k <= mozjs::jsapi::JSGCParamKey::JSGC_CONCURRENT_MARKING_ENABLED as u32 {
            // Safety: JSGCParamKey is a u32 enum and k is in its range.
            unsafe { mozjs::jsapi::JS_SetGCParameter(cx, std::mem::transmute::<u32, mozjs::jsapi::JSGCParamKey>(k), v) };
        }
    }
    for &(k, v) in &knobs().jit {
        if k < mozjs::jsapi::JSJitCompilerOption::JSJITCOMPILER_NOT_AN_OPTION as u32 {
            // Safety: as above, for JSJitCompilerOption.
            unsafe { mozjs::jsapi::JS_SetGlobalJitCompilerOption(cx, std::mem::transmute::<u32, mozjs::jsapi::JSJitCompilerOption>(k), v) };
        }
    }
}

/// `js::CompilationSelector` (mozilla::Variant<JSScript*, Zone*, ZonesInState, JSRuntime*>):
/// 16 bytes of storage (ZonesInState is a pointer and an enum), then a uint_fast8_t tag
/// (unsigned char on MSVC); alternative 3 is the runtime.
#[repr(C)]
struct CompilationSelector {
    storage: [usize; 2],
    tag: u8,
}

unsafe extern "C" {
    #[cfg_attr(windows, link_name = "?CancelOffThreadIonCompile@js@@YAXAEBV?$Variant@PEAVJSScript@@PEAVZone@JS@@UZonesInState@js@@PEAUJSRuntime@@@mozilla@@@Z")]
    #[cfg_attr(not(windows), link_name = "_ZN2js25CancelOffThreadIonCompileERKN7mozilla7VariantIJP8JSScriptPN2JS4ZoneENS_12ZonesInStateEP9JSRuntimeEEE")]
    fn cancel_off_thread_ion_compile(selector: *const CompilationSelector);
}

/// Run an incremental GC in progress to its end: a full collection asked for now would only
/// finish it (without what the caller prepared for its own), and a snapshot must not hold one.
unsafe fn finish_gc(cx: *mut JSContext) {
    // Safety: `cx` is the entered tab's context.
    unsafe {
        if mozjs::jsapi::IsIncrementalGCInProgress(cx) {
            mozjs::jsapi::FinishIncrementalGC(cx, mozjs::jsapi::GCReason::API);
        }
    }
}

/// Before a hibernation snapshot: drop memory the page cannot observe, so the snapshot
/// (which skips free large blocks and unreadable or zero pages) is smaller.
/// - An incremental GC in progress is aborted, not finished (a snapshot must not hold one):
///   finishing marked and swept the rest of the heap on the window thread, 86-89 ms on
///   YouTube against 0.2 ms to abort. Its garbage (1-3% of the snapshot) waits for the next
///   GC after the wake (tasks/render-perf.md).
/// - Off-thread Ion compiles that finished but were never linked keep their whole LifoAlloc
///   (MIR, LIR, code buffer) until the function runs again, up to 100 of them: 3-8 MB per tab
///   (tasks/caches.md). Cancelled; a function still hot after the revive compiles again.
/// - A nursery collection with MEM_PRESSURE shrinks the nursery to its minimum and decommits
///   the rest; SpiderMonkey grows it again on demand.
/// - Not by default: a full GC before the snapshot (bit 2; reason DEBUG_GC keeps JIT code)
///   shrank snapshots by another 1-2% but doubled the in-process revive on github
///   (tasks/perf-js.md, round 4).
/// SARKO_SM_TRIM=<bits> (1 cancel, 2 full GC, 4 nursery; default 5) for measurements.
/// Background frees and decommits run on the helper worker, drained by the caller.
unsafe fn trim_for_hibernation(cx: *mut JSContext) {
    use mozjs::jsapi::{GCOptions, GCReason};
    let t0 = std::time::Instant::now();
    let rt = unsafe { mozjs::jsapi::JS_GetRuntime(cx) };
    let sel = CompilationSelector { storage: [rt as usize, 0], tag: 3 };
    let bits = knobs().trim;
    unsafe {
        if mozjs::jsapi::IsIncrementalGCInProgress(cx) {
            mozjs::jsapi::AbortIncrementalGC(cx);
        }
        if bits & 1 != 0 {
            cancel_off_thread_ion_compile(&sel);
        }
        if bits & 2 != 0 {
            mozjs::jsapi::JS::PrepareForFullGC(cx);
            mozjs::jsapi::JS::NonIncrementalGC(cx, GCOptions::Normal, GCReason::DEBUG_GC);
        }
        if bits & 4 != 0 {
            mozjs::jsapi::JS::RunNurseryCollection(rt, GCReason::MEM_PRESSURE, std::mem::zeroed());
        }
    }
    if knobs().trim_log {
        log::info!(target: "js", "sm trim: {:.2} ms", t0.elapsed().as_secs_f64() * 1e3);
    }
}

// ---------------------------------------------------------------------------------------

impl SpiderMonkey {
    pub fn name(&self) -> &'static str {
        "SpiderMonkey 153 (baseline + Ion JIT, in tab arena)"
    }

    pub fn new_context(&self, slot: usize, host: *mut c_void) -> *mut Context {
        arena::with_slot(slot, || unsafe {
            let cx = match world::tab(slot) {
                Some(t) => {
                    world::enter(slot);
                    t.cx
                }
                None => {
                    let cx = world::create(slot);
                    use mozjs::jsapi::JSGCParamKey as K;
                    mozjs::jsapi::JS_SetGCParameter(cx, K::JSGC_MAX_BYTES, u32::MAX);
                    // Memory per tab: SpiderMonkey's defaults assume one runtime per process
                    // (nursery up to 64 MiB, one empty chunk kept). A tab gets a 4 MiB nursery
                    // and returns empty chunks at once.
                    // ponytail: fixed sizes; tune per tab (foreground vs background) if needed.
                    mozjs::jsapi::JS_SetGCParameter(cx, K::JSGC_MAX_NURSERY_BYTES, 4 << 20);
                    mozjs::jsapi::JS_SetGCParameter(cx, K::JSGC_MIN_EMPTY_CHUNK_COUNT, 0);
                    // Off by default for embedders: a major GC then stops the page for as long
                    // as the heap takes (200-270 ms with 1.5 M objects; 8 ms slices: 16 ms).
                    // ponytail: slices run only on allocation triggers; an idle tab finishes its
                    // collection when it allocates again (or hibernates). Drive slices from idle
                    // time if the memory held meanwhile shows up.
                    mozjs::jsapi::JS_SetGCParameter(cx, K::JSGC_INCREMENTAL_GC_ENABLED, 1);
                    mozjs::jsapi::JS_SetGCParameter(cx, K::JSGC_SLICE_TIME_BUDGET_MS, 8);
                    tuning(cx);
                    // Async stacks (the creation site of every promise, the awaiting stack of
                    // every async call) only for debuggee realms, as in Firefox
                    // (javascript.options.asyncstack_capture_debuggee_only): capturing them for
                    // every promise made promise jobs ~5x slower than Edge, which page key and
                    // input handlers (React, Lexical, YouTube) pay per keystroke. Error.stack
                    // keeps its synchronous frames.
                    // Safety: ContextOptionsRef returns the live context's options.
                    (*mozjs::jsapi::JS::ContextOptionsRef(cx)).set_asyncStackCaptureDebuggeeOnly_(true);
                    set_stack_quota(cx);
                    mozjs::glue::RegisterScriptEnvironmentPreparer(cx, Some(prepare));
                    mozjs::jsapi::JS_AddInterruptCallback(cx, Some(watchdog::interrupt));
                    let rt = mozjs::jsapi::JS_GetRuntime(cx);
                    mozjs::jsapi::SetModuleLoadHook(rt, Some(load_hook));
                    mozjs::jsapi::SetModuleMetadataHook(rt, Some(meta_hook));
                    crate::bindings::sm::runtime_created(cx); // DOM classes for Ion (bindings stream)
                    mozjs::jsapi::SetHostCleanupFinalizationRegistryCallback(cx, Some(fr_queue), null_mut()); // gpu-apis: FinalizationRegistry
                    mozjs::jsapi::SetPromiseRejectionTrackerCallback(cx, Some(track_rejection), null_mut()); // unhandledrejection
                    cx
                }
            };
            let c = Box::into_raw(Box::new(SmCtx { global: Heap::default(), host, slot, dom: Default::default(), fr: Default::default(), rejections: Default::default(), collecting: Default::default() }));
            let opts = RealmOptions::default();
            let g = mozjs::jsapi::JS_NewGlobalObject(cx, &SIMPLE_GLOBAL_CLASS, null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*opts);
            if g.is_null() {
                return null_mut();
            }
            (*c).global.set(g);
            // The realm knows its context: natives find their host from the realm they run in
            // (an iframe's function called by its parent runs in the iframe's realm).
            mozjs::jsapi::JS::SetRealmPrivate(mozjs::jsapi::JS::GetObjectRealmOrNull(g), c as *mut c_void);
            mozjs::jsapi::JS_AddExtraGCRootsTracer(cx, Some(trace_ctx), c as *mut c_void);
            mozjs::jsapi::JS_AddWeakPointerZonesCallback(cx, Some(weak_ctx), c as *mut c_void); // sitefix: weak reflectors
            let realm = mozjs::jsapi::EnterRealm(cx, g);
            rooted!(in(cx) let global = g);
            mozjs::jsapi::JS_DefineFunction(cx, global.handle().into(), c"__n".as_ptr(), Some(native), 1, 0);
            wasm_stream::install(cx, global.handle().into());
            mozjs::jsapi::JS_DefineFunction(cx, global.handle().into(), c"__sarko_htmldda".as_ptr(), Some(htmldda), 0, 0);
            mozjs::jsapi::JS_DefineFunction(cx, global.handle().into(), c"__sarko_platform_fn".as_ptr(), Some(platform_fn), 1, 0);
            mozjs::jsapi::JS_DefineFunction(cx, global.handle().into(), c"__sarko_conform".as_ptr(), Some(conform::conform), 2, 0); // conform-last.js
            mozjs::jsapi::JS_DefineFunction(cx, global.handle().into(), c"__sarko_is_native".as_ptr(), Some(conform::native), 1, 0); // conform-last.js
            // Read per context: selftests set it at run time (jsrevive.rs, gpu/selftest.rs).
            if arena::outside(|| std::env::var_os("SARKO_SM_TESTING").is_some()) {
                define_testing_functions(cx, global.handle().into(), true, true);
            }
            mozjs::jsapi::LeaveRealm(cx, realm);
            c as *mut Context
        })
    }

    /// Compile a big script on a helper thread ahead of `eval` (stencil.rs).
    pub fn prefetch(&self, ctx: *mut Context, src: &str, file: &str, module: bool) -> Option<u64> {
        with_cx(ctx, |cx, c| unsafe { stencil::prefetch(cx, c.slot, src, file, module) })
    }

    pub fn eval(&self, ctx: *mut Context, src: &str, file: &str) -> bool {
        with_cx(ctx, |cx, c| unsafe {
            let ok = stencil::run(cx, src, file);
            if !ok {
                report(cx, c.host);
            }
            run_jobs(cx);
            ok
        })
    }

    /// Define the native dispatcher as the global `name`, for code installed after boot. The
    /// caller deletes it again before any page script can run.
    pub fn define_native(&self, ctx: *mut Context, name: &std::ffi::CStr) {
        with_cx(ctx, |cx, c| unsafe {
            rooted!(in(cx) let global = c.global.get());
            mozjs::jsapi::JS_DefineFunction(cx, global.handle().into(), name.as_ptr(), Some(native), 1, 0);
        })
    }

    pub fn call(&self, ctx: *mut Context, name: &str, a: f64, s: Option<&str>) -> f64 {
        call_with(ctx, name, a, |cx| match s {
            // Safety: cx is the live context; the string is rooted by the caller right away.
            Some(s) => unsafe { StringValue(&*new_string(cx, s)) },
            None => UndefinedValue(),
        })
    }

    pub fn call_bytes(&self, ctx: *mut Context, name: &str, a: f64, bytes: &[u8]) -> f64 {
        call_with(ctx, name, a, |cx| {
            rooted!(in(cx) let mut buf = null_mut::<JSObject>());
            // Safety: cx is the live context; `buf` roots the new buffer until it is returned.
            let made = unsafe { mozjs::typedarray::ArrayBuffer::create(&mut wrap(cx), mozjs::typedarray::CreateWith::Slice(bytes), buf.handle_mut()) };
            if made.is_ok() { ObjectValue(buf.get()) } else { UndefinedValue() }
        })
    }

    pub fn load_module(&self, ctx: *mut Context, _base: &str, name: &str) -> bool {
        load_module(ctx, name)
    }

    pub fn finish_import(&self, ctx: *mut Context, id: i32, base: &str, spec: &str) {
        finish_import(ctx, id, base, spec)
    }

    pub fn revived(&self, ctx: *mut Context) {
        // with_cx adopts the tab's world (world::enter takes the revive path once per slot).
        with_cx(ctx, |cx, c| {
            // Delazification collections that slept with the tab get their time again: a wake
            // must not pay for the re-encode (stencil.rs).
            stencil::restart(c);
            unsafe { mozjs::jsapi::ResetRealmMathRandomSeed(cx) }
        })
    }

    /// The page is going away before its scripts' collection time was over: keep what they
    /// compiled for the next visit (stencil.rs).
    pub fn finish_scripts(&self, ctx: *mut Context) {
        with_cx(ctx, |cx, c| unsafe { stencil::finish(cx, c, true) });
    }

    pub fn freeze(&self, ctx: *mut Context) {
        // Delazification collections not due yet are snapshotted as they are (correct, only
        // larger) and re-encoded after a wake: finishing them here blocked the window for
        // 70-90 ms on YouTube (tasks/render-perf.md).
        // ponytail: lost if the tab closes asleep (that visit's cache only parses again).
        // `entry`, not `with_cx`, and due collections first: nothing may run after the trim
        // aborts a GC (a long-task report is page JS, which could start another).
        entry(ctx, |cx, c| unsafe {
            stencil::finish(cx, c, false);
            trim_for_hibernation(cx);
        });
        // Safety: as in with_cx.
        let c = unsafe { &*(ctx as *const SmCtx) };
        arena::with_slot(c.slot, || world::freeze(c.slot));
    }

    pub fn take_dead_nodes(&self, ctx: *mut Context) -> Vec<f64> {
        // Safety: `ctx` is an SmCtx made by `new_context` (never freed).
        unsafe { (*(ctx as *const SmCtx)).dom.take_dead() }
    }
    pub fn has_reflector(&self, ctx: *mut Context, id: f64) -> bool {
        // Safety: `ctx` is an SmCtx made by `new_context` (never freed).
        unsafe { (*(ctx as *const SmCtx)).dom.has(id) }
    }
    pub fn forget_nodes(&self, ctx: *mut Context) {
        // Safety: `ctx` is an SmCtx made by `new_context` (never freed).
        with_cx(ctx, |_, c| unsafe { (*(c as *const SmCtx as *mut SmCtx)).dom.forget_nodes() })
    }
    /// A full GC that also frees detached DOM trees script holds no reflector of
    /// (RealmDom::group); their nodes are in `take_dead_nodes` afterwards.
    pub fn collect_garbage(&self, ctx: *mut Context) {
        let c = ctx as *mut SmCtx;
        // Before `group`: a collection already running has traced without the groups.
        with_cx(ctx, |cx, _| unsafe { finish_gc(cx) });
        // Safety: `ctx` is an SmCtx made by `new_context` (never freed). `__sarko_listens` runs
        // no page code, and no borrow of `dom` is held across it.
        unsafe {
            let loading = (*c).dom.group((*c).host);
            for (top, members) in loading {
                if members.iter().chain([&top]).any(|&m| self.call(ctx, "__sarko_listens", m, None) != 0.0) {
                    (*c).dom.keep(top);
                }
            }
        }
        with_cx(ctx, |cx, _| unsafe {
            // `__sarko_listens` allocates: it may have started one, which marked without the
            // kept trees. Start over so JS_GC marks with the final groups.
            if mozjs::jsapi::IsIncrementalGCInProgress(cx) {
                mozjs::jsapi::AbortIncrementalGC(cx);
            }
            mozjs::jsapi::JS_GC(cx, mozjs::jsapi::GCReason::API)
        });
        unsafe { (*c).dom.ungroup() };
    }
    pub fn heap_size(&self, ctx: *mut Context) -> usize {
        with_cx(ctx, |cx, _| unsafe { mozjs::jsapi::JS_GetGCParameter(cx, mozjs::jsapi::JSGCParamKey::JSGC_BYTES) as usize })
    }
    pub fn gc_stats(&self, ctx: *mut Context) -> [usize; 4] {
        use mozjs::jsapi::JSGCParamKey as K;
        with_cx(ctx, |cx, _| [K::JSGC_BYTES, K::JSGC_TOTAL_CHUNKS, K::JSGC_UNUSED_CHUNKS, K::JSGC_NURSERY_BYTES].map(|k| unsafe { mozjs::jsapi::JS_GetGCParameter(cx, k) as usize }))
    }
    pub fn new_realm(&self, parent: *mut Context, host: *mut c_void) -> *mut Context {
        // Contexts of a slot are already separate globals (realms) on the tab's runtime.
        // Safety: `parent` is an SmCtx made by `new_context`.
        let slot = unsafe { (*(parent as *const SmCtx)).slot };
        self.new_context(slot, host)
    }
    pub fn define_bindings(&self, ctx: *mut Context, name: &std::ffi::CStr) -> bool {
        with_cx(ctx, |cx, c| unsafe {
            rooted!(in(cx) let global = c.global.get());
            crate::bindings::sm::define(cx, global.handle().into(), name)
        })
    }
    pub fn rehost(&self, ctx: *mut Context, host: *mut c_void) {
        // Safety: `ctx` is an SmCtx made by `new_context` (never freed); no code of the realm runs.
        unsafe { (*(ctx as *mut SmCtx)).host = host }
    }
    pub fn free_realm(&self, ctx: *mut Context) {
        let c = ctx as *mut SmCtx;
        // Safety: `ctx` is an SmCtx made by `new_context`; its slot's world exists.
        unsafe {
            let slot = (*c).slot;
            arena::with_slot(slot, || {
                if let Some(t) = world::tab(slot) {
                    world::enter(slot);
                    stencil::abort(&*c);
                    mozjs::jsapi::JS_RemoveExtraGCRootsTracer(t.cx, Some(trace_ctx), c as *mut c_void);
                    // The weak-pointer callback (weak_ctx) stays registered: empty the reflector
                    // table now, or later GCs read through pointers to collected objects.
                    (*c).dom = Default::default();
                }
            });
            // Unrooted, the realm goes with the next GC once nothing references it. Functions
            // still referenced elsewhere find a null host and throw (js::dispatch).
            // ponytail: the SmCtx box (3 words, in the arena) stays, as the realm's private
            // points at it; free it from a realm-destroy hook if many frames churn.
            (*c).host = std::ptr::null_mut();
        }
    }

    /// Collect the zones of realms just given to `free_realm` (all of one tab, no GC since, no
    /// script on the stack): every realm has a zone of its own, so the page's heap is not marked.
    pub fn collect_realms(&self, dead: &[*mut Context]) {
        let Some(&first) = dead.first() else { return };
        // Safety: the SmCtx boxes are never freed, and without a GC since `free_realm` their
        // globals are still valid cells; all belong to the first one's slot.
        unsafe {
            let slot = (*(first as *mut SmCtx)).slot;
            arena::with_slot(slot, || {
                if let Some(t) = world::tab(slot) {
                    world::enter(slot);
                    finish_gc(t.cx);
                    for &c in dead {
                        mozjs::jsapi::PrepareZoneForGC(t.cx, mozjs::jsapi::GetObjectZone((*(c as *mut SmCtx)).global.get()));
                    }
                    mozjs::jsapi::NonIncrementalGC(t.cx, mozjs::jsapi::GCOptions::Normal, mozjs::jsapi::GCReason::API);
                }
            });
        }
    }
}

/// Call global function `name(a, second)`; `second` builds the second argument in the entry.
fn call_with(ctx: *mut Context, name: &str, a: f64, second: impl FnOnce(*mut JSContext) -> Value) -> f64 {
    with_cx(ctx, |cx, c| call_in(cx, c, name, a, second))
}

/// `call_with` inside an entry.
fn call_in(cx: *mut JSContext, c: &SmCtx, name: &str, a: f64, second: impl FnOnce(*mut JSContext) -> Value) -> f64 {
    // Safety: cx is the live context of the current entry, in `c`'s realm.
    unsafe {
        rooted!(in(cx) let global = c.global.get());
        rooted!(in(cx) let mut f = UndefinedValue());
        let name = cstr(name);
        let mut out = 0.0;
        let got = mozjs::jsapi::JS_GetProperty(cx, global.handle().into(), name.as_ptr(), f.handle_mut().into());
        if got && f.get().is_object() && mozjs::jsapi::JS_ObjectIsFunction(f.get().to_object()) {
            rooted!(in(cx) let sv = second(cx));
            rooted!(in(cx) let args = ValueArray::new([DoubleValue(a), sv.get()]));
            rooted!(in(cx) let mut r = UndefinedValue());
            let hargs = mozjs::jsapi::HandleValueArray::from(&args);
            if mozjs::jsapi::JS_CallFunctionValue(cx, global.handle().into(), f.handle().into(), &hargs, r.handle_mut().into()) {
                if r.get().is_number() {
                    out = r.get().to_number();
                } else if r.get().is_boolean() {
                    out = r.get().to_boolean() as i32 as f64;
                }
            } else {
                report(cx, c.host);
            }
        } else if !got {
            report(cx, c.host);
        }
        run_jobs(cx);
        out
    }
}

fn load_module(ctx: *mut Context, name: &str) -> bool {
    with_cx(ctx, |cx, c| unsafe {
        rooted!(in(cx) let m = module(cx, name, ModuleType::JavaScript));
        if m.get().is_null() {
            report(cx, c.host);
            return false;
        }
        rooted!(in(cx) let undef = UndefinedValue());
        LOAD_ERROR.with(|e| e.set(None));
        let ok = mozjs::jsapi::LoadRequestedModules(cx, m.handle().into(), undef.handle().into(), Some(loaded_ok), Some(loaded_err));
        if let Some(err) = LOAD_ERROR.with(|e| e.take()) {
            rooted!(in(cx) let err = err);
            mozjs::jsapi::JS_SetPendingException(cx, err.handle().into(), mozjs::jsapi::ExceptionStackBehavior::Capture);
            report(cx, c.host);
            return false;
        }
        if !ok || !mozjs::jsapi::ModuleLink(cx, m.handle().into()) {
            report(cx, c.host);
            return false;
        }
        rooted!(in(cx) let mut rval = UndefinedValue());
        if !mozjs::jsapi::ModuleEvaluate(cx, m.handle().into(), rval.handle_mut().into()) {
            report(cx, c.host);
            run_jobs(cx);
            return false;
        }
        // The evaluation promise is the host's (HTML reports its rejection as an error below),
        // never an unhandledrejection.
        if rval.get().is_object() {
            rooted!(in(cx) let pr = rval.get().to_object());
            if IsPromiseObject(pr.handle().into()) && !mozjs::jsapi::SetAnyPromiseIsHandled(cx, pr.handle().into()) {
                mozjs::jsapi::JS_ClearPendingException(cx);
            }
        }
        run_jobs(cx);
        let p = if rval.get().is_object() { rval.get().to_object() } else { null_mut() };
        !report_rejection(cx, c.host, p)
    })
}

fn finish_import(ctx: *mut Context, id: i32, base: &str, spec: &str) {
    with_cx(ctx, |cx, c| unsafe {
        rooted!(in(cx) let payloads = hidden(cx, c"__sarko_imports"));
        rooted!(in(cx) let reqs = hidden(cx, c"__sarko_import_reqs"));
        rooted!(in(cx) let mut payload = UndefinedValue());
        rooted!(in(cx) let mut req = UndefinedValue());
        mozjs::jsapi::JS_GetElement(cx, payloads.handle().into(), id as u32, payload.handle_mut().into());
        mozjs::jsapi::JS_GetElement(cx, reqs.handle().into(), id as u32, req.handle_mut().into());
        if !payload.get().is_object() || !req.get().is_object() {
            return;
        }
        rooted!(in(cx) let undef = UndefinedValue());
        mozjs::jsapi::JS_SetElement(cx, payloads.handle().into(), id as u32, undef.handle().into());
        mozjs::jsapi::JS_SetElement(cx, reqs.handle().into(), id as u32, undef.handle().into());
        rooted!(in(cx) let request = req.get().to_object());
        let url = js::module_resolve(c.host, base, spec);
        rooted!(in(cx) let m = match &url {
            Some(u) => module(cx, u, mozjs::jsapi::GetModuleRequestType(cx, request.handle().into())),
            None => {
                throw_type(cx, &format!("Failed to resolve module specifier \"{spec}\""));
                null_mut()
            }
        });
        rooted!(in(cx) let referrer = null_mut::<JSScript>());
        // SpiderMonkey's ContinueDynamicImport only links and evaluates: the host loads the
        // imported module's requests first (the graph is prefetched, so this is synchronous).
        // Without it a freshly compiled module stays `New` and import() rejected with
        // "module record has unexpected status: New".
        let loaded = !m.get().is_null() && {
            LOAD_ERROR.with(|e| e.set(None));
            let ok = mozjs::jsapi::LoadRequestedModules(cx, m.handle().into(), undef.handle().into(), Some(loaded_ok), Some(loaded_err));
            match LOAD_ERROR.with(|e| e.take()) {
                Some(err) => {
                    rooted!(in(cx) let err = err);
                    mozjs::jsapi::JS_SetPendingException(cx, err.handle().into(), mozjs::jsapi::ExceptionStackBehavior::Capture);
                    false
                }
                None => ok,
            }
        };
        if !loaded {
            mozjs::jsapi::FinishLoadingImportedModuleFailedWithPendingException(cx, payload.handle().into());
        } else {
            mozjs::jsapi::FinishLoadingImportedModule(cx, referrer.handle().into(), request.handle().into(), payload.handle().into(), m.handle().into(), true);
        }
        run_jobs(cx);
    })
}

pub use hooks::spans as page_spans;
pub(crate) use stencil::pending as compiling;
pub use world::{jit_code_bytes, world_audit_hits};

/// Page-thread waits for background SpiderMonkey work at entry ends: (count, ms). Diagnostics.
pub fn drain_waits() -> (u64, f64) {
    use std::sync::atomic::Ordering::Relaxed;
    (world::DRAIN_WAITS[0].load(Relaxed), world::DRAIN_WAITS[1].load(Relaxed) as f64 / 1e6)
}

/// Bytes of SpiderMonkey process state swapped per tab world (diagnostics).
/// Wait for the script cache's queued disk writes (bench children that exit right after a run).
pub fn flush_script_cache() {
    stencil::flush()
}

/// Process-wide JS caches (system heap): (stencil cache, self-hosted XDR) bytes.
pub fn cache_bytes() -> (usize, usize) {
    (stencil::bytes(), world::self_hosted_bytes())
}

pub fn world_bytes() -> usize {
    world::world_bytes()
}

/// Process start-up work (hooks, statics layout, helper worker), done before any tab needs JS
/// so a spare process revives or opens a tab without it.
pub fn prewarm() {
    knobs();
    world::prewarm();
}

/// The native stack limit SpiderMonkey keeps in the context: an absolute address from the stack
/// base it records at context creation. Holds in every process because the page thread's
/// stack is pinned (common::PAGE_STACK).
/// ponytail: 8 MiB of the 32 MiB page-thread stack.
pub(crate) fn set_stack_quota(cx: *mut JSContext) {
    const Q: usize = 8 << 20;
    // Safety: a live context on its own thread (the page thread).
    unsafe { mozjs::jsapi::JS_SetNativeStackQuota(cx, Q, Q - (64 << 10), Q - (128 << 10)) };
}
