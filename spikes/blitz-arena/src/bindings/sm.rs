//! SpiderMonkey runtime for the generated DOM bindings (tasks/bindings.md, M2).
//!
//! Reflectors: every DOM node seen by JS is one object of a DOM class (`JSCLASS_IS_DOMJSCLASS`),
//! `ELEMENT_CLASS` for elements and the document, `NODE_CLASS` for the other nodes. Reserved
//! slot 0 holds the node id as a Double (a slotmap key: version << 32 | index), slot 1 the realm's `SmCtx` (PrivateValue; the
//! box is never freed, and its host is null once the realm is gone). The prototype is whatever
//! boot JS chooses (platform.js classes, custom element constructors), so JS subclasses keep
//! working. Each realm keeps id -> reflector in `RealmDom` (inside its SmCtx, in the tab arena,
//! traced as roots like the old wrapper Map, which it replaces).
//!
//! Members: the generated specs (generated/dom.rs) are installed on the existing prototypes
//! with `JSJitInfo`, so Ion calls the getters/methods directly (no generic native call, no
//! argument vector); the interpreter and baseline go through `generic_getter/setter/method`,
//! which brand-check `this` and call the same op. Ion passes slot 0 raw (the specialized-this
//! argument), so ops decode the id as the f64 those bits are.
//!
//! Hibernation: classes, specs, jit infos and DOM callbacks are statics in the exe image (no
//! ASLR); reflectors and the table live in the tab arena; slots hold an int and an arena
//! pointer. Nothing here is process-global state.

use super::dom::Dom;
use super::Id;
use crate::js_sm::SmCtx;
use mozjs::jsapi::{
    CallArgs, HandleObject, HandleValueArray, Heap, JSClass, JSContext, JSFunctionSpec, JSJitGetterCallArgs, JSJitInfo,
    JSJitMethodCallArgs, JSNativeWrapper, JSObject, JSPropertySpec, JSString, JSTracer, JSValueType, MutableHandleValue, Value,
};
use mozjs::jsval::{BooleanValue, DoubleValue, Int32Value, NullValue, ObjectValue, PrivateValue, StringValue, UndefinedValue};
use mozjs::rooted;
use std::ffi::{c_void, CStr};
use std::ptr::{null, null_mut};

// ---------------------------------------------------------------------------------------
// Classes and DOM callbacks

const SLOT_ID: u32 = 0;
const SLOT_CTX: u32 = 1;

const fn class(name: &'static CStr) -> JSClass {
    JSClass {
        name: name.as_ptr(),
        flags: mozjs::jsapi::JSCLASS_IS_DOMJSCLASS | (2 << mozjs::jsapi::JSCLASS_RESERVED_SLOTS_SHIFT),
        cOps: null(),
        spec: null(),
        ext: null(),
        oOps: null(),
    }
}
pub static NODE_CLASS: JSClass = class(c"Node");
pub static ELEMENT_CLASS: JSClass = class(c"Element");

/// Prototype ids of the generated interfaces (JSJitInfo.protoID; depth = position in the chain).
pub const PROTO_NODE: u16 = 0;
pub const PROTO_ELEMENT: u16 = 1;

/// Does an object of class `c` implement interface `proto`?
fn class_matches(c: *const JSClass, proto: u16) -> bool {
    let element = std::ptr::eq(c, &ELEMENT_CLASS);
    match proto {
        PROTO_ELEMENT => element,
        _ => element || std::ptr::eq(c, &NODE_CLASS),
    }
}

unsafe extern "C" fn matches_proto(c: *const JSClass, proto: u32, _depth: u32) -> bool {
    class_matches(c, proto as u16)
}

struct Sync<T>(T);
// Safety: immutable statics of plain data and pointers into the exe image.
unsafe impl<T> std::marker::Sync for Sync<T> {}

// SpiderMonkey calls these for any DOM-class object without checking for null (error checks,
// exception reports): none of our classes is an Error or a DOMException.
unsafe extern "C" fn is_error(_c: *const JSClass) -> bool {
    false
}
unsafe extern "C" fn extract_exception(
    _cx: *mut JSContext,
    _obj: HandleObject,
    is_exception: *mut bool,
    _file: mozjs::jsapi::MutableHandle<*mut JSString>,
    _line: *mut u32,
    _column: *mut u32,
    _msg: mozjs::jsapi::MutableHandle<*mut JSString>,
) -> bool {
    unsafe { *is_exception = false };
    true
}

static DOM_CALLBACKS: Sync<mozjs::jsapi::js::DOMCallbacks> = Sync(mozjs::jsapi::js::DOMCallbacks {
    instanceClassMatchesProto: Some(matches_proto),
    instanceClassIsError: Some(is_error),
    extractExceptionInfo: Some(extract_exception),
});

// SpiderMonkey asks the embedder to keep a DOM object alive once it gains expandos or becomes
// a WeakMap key (a null callback is called anyway). Reflectors are held by RealmDom for the
// realm's lifetime already.
unsafe extern "C" fn preserve_wrapper(_cx: *mut JSContext, _obj: HandleObject) -> bool {
    true
}
unsafe extern "C" fn has_released_wrapper(_obj: HandleObject) -> bool {
    false
}

/// Once per runtime (js_sm new_context): lets Ion call DOM getters/methods of our classes.
pub unsafe fn runtime_created(cx: *mut JSContext) {
    unsafe {
        mozjs::jsapi::js::SetDOMCallbacks(cx, &DOM_CALLBACKS.0);
        mozjs::jsapi::js::SetPreserveWrapperCallbacks(cx, Some(preserve_wrapper), Some(has_released_wrapper));
    }
}

// ---------------------------------------------------------------------------------------
// Per-realm reflector table

const CHUNK: usize = 512;

/// id -> reflector of one realm, plus the JS function that builds a missing reflector
/// (prelude.js `wrap`). Chunks never move, so the Heap cells' post barriers stay valid.
#[derive(Default)]
pub struct RealmDom {
    chunks: Vec<Option<Box<[Heap<*mut JSObject>; CHUNK]>>>,
    make: Heap<Value>,
    /// NodeList.prototype and HTMLCollection.prototype (boot JS, `setListProtos`).
    lists: [Heap<*mut JSObject>; 2],
    /// Nodes whose weak reflector died in a GC (`sweep`), for `take_dead` outside the GC.
    dead: std::cell::RefCell<Vec<Id>>,
}

impl RealmDom {
    /// The reflector of `id`, unless its slot was reused by a newer node (other version).
    fn get(&self, id: Id) -> *mut JSObject {
        let idx = (id as u64 & 0xffff_ffff) as usize;
        let (c, i) = (idx / CHUNK, idx % CHUNK);
        let o = self.chunks.get(c).and_then(|c| c.as_ref()).map_or(null_mut(), |c| c[i].get());
        if o.is_null() || unsafe { slot(o, SLOT_ID) }.to_number() != id { null_mut() } else { o }
    }

    fn set(&mut self, id: Id, o: *mut JSObject) {
        let idx = (id as u64 & 0xffff_ffff) as usize;
        let (c, i) = (idx / CHUNK, idx % CHUNK);
        if self.chunks.len() <= c {
            self.chunks.resize_with(c + 1, || None);
        }
        self.chunks[c].get_or_insert_with(|| Box::new(std::array::from_fn(|_| Heap::default())))[i].set(o);
    }

    /// Called from the realm's extra-roots tracer (js_sm trace_ctx). Reflectors are roots,
    /// except weak ones (`weak`), which `sweep` updates after the GC.
    pub unsafe fn trace(&self, trc: *mut JSTracer, host: *mut c_void) {
        use mozjs::gc::Traceable;
        unsafe {
            self.make.trace(trc);
            for l in &self.lists {
                if !l.get().is_null() {
                    l.trace(trc);
                }
            }
            for c in self.chunks.iter().flatten() {
                for h in c.iter() {
                    let o = h.get();
                    if !o.is_null() && !weak(host, slot(o, SLOT_ID).to_number()) {
                        h.trace(trc);
                    }
                }
            }
        }
    }

    /// The realm's weak-pointer callback (js_sm weak_ctx), during and after every GC: update
    /// the cells of the weak reflectors (moved or dead) and remember the nodes of dead ones.
    /// The same nodes are weak here as in `trace`: no script runs inside a GC.
    pub unsafe fn sweep(&self, trc: *mut JSTracer, host: *mut c_void) {
        unsafe {
            for c in self.chunks.iter().flatten() {
                for h in c.iter() {
                    let o = h.get();
                    if o.is_null() {
                        continue;
                    }
                    let id = slot(o, SLOT_ID).to_number();
                    if weak(host, id) && !mozjs::jsapi::JS_UpdateWeakPointerAfterGC(trc, h as *const Heap<*mut JSObject> as *mut _) {
                        self.dead.borrow_mut().push(id);
                    }
                }
            }
        }
    }

    /// Nodes whose reflector died since the last call (unreachable from script for good).
    pub fn take_dead(&self) -> Vec<Id> {
        std::mem::take(&mut *self.dead.borrow_mut())
    }
}

/// Whether the reflector of node `id` is weak: a `<canvas>` with no parent and no children,
/// which script can reach only through that reflector. Once it dies the canvas is garbage, and
/// its bitmap (WebState.canvases, in the tab arena) is freed (web::drop_dead_canvases); before
/// this every scratch canvas a page ever drew stayed for the life of the tab.
/// ponytail: only such canvases; making every detached subtree collectable needs expando
/// preservation and freeing the nodes (tasks/sitefix.md).
unsafe fn weak(host: *mut c_void, id: Id) -> bool {
    if host.is_null() || id <= 0.0 {
        return false;
    }
    // Safety: a live host is the Root of the realm's tab (js_sm::SmCtx), read-only here.
    let doc = unsafe { &(*(host as *const crate::engine::Root)).doc };
    doc.get_node(blitz_dom::NodeId::from_u64(id as u64)).is_some_and(|n| {
        n.parent.is_none() && n.children.is_empty() && n.element_data().is_some_and(|e| &*e.name.local == "canvas")
    })
}

/// The SmCtx of the realm the code runs in.
unsafe fn current_ctx(cx: *mut JSContext) -> *mut SmCtx {
    unsafe { mozjs::jsapi::JS::GetRealmPrivate(mozjs::jsapi::JS::GetCurrentRealmOrNull(cx)) as *mut SmCtx }
}

/// Reserved slot `i` of a reflector, read inline: our classes have 2 reserved slots, which
/// SpiderMonkey keeps as fixed slots right after the NativeObject header (shape, slots,
/// elements). Only for objects of NODE_CLASS / ELEMENT_CLASS.
unsafe fn slot(obj: *mut JSObject, i: u32) -> Value {
    unsafe { *(obj as *const u8).add(3 * std::mem::size_of::<usize>()).cast::<Value>().add(i as usize) }
}

/// The specialized `this` Ion passes: slot 0's raw bits (a Double: the node id).
fn id_of_this(this: *mut c_void) -> Id {
    f64::from_bits(this as usize as u64)
}

/// The page behind a reflector (None once its realm was removed).
unsafe fn dom_of(obj: *mut JSObject) -> Option<(Dom<'static>, *mut SmCtx)> {
    unsafe {
        let ctx = slot(obj, SLOT_CTX).to_private() as *mut SmCtx;
        let host = (*ctx).host;
        if host.is_null() { None } else { Some((Dom::of(host), ctx)) }
    }
}

/// The reflector for node `id` of `ctx`'s realm: cached, else built by boot JS (`wrap`).
unsafe fn reflector(cx: *mut JSContext, ctx: *mut SmCtx, id: Id, out: MutableHandleValue) -> bool {
    unsafe {
        let o = (*ctx).dom.get(id);
        if !o.is_null() {
            out.set(ObjectValue(o));
            return true;
        }
        rooted!(in(cx) let f = (*ctx).dom.make.get());
        rooted!(in(cx) let args = mozjs::gc::ValueArray::new([DoubleValue(id)]));
        rooted!(in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx));
        mozjs::jsapi::JS_CallFunctionValue(cx, global.handle().into(), f.handle().into(), &HandleValueArray::from(&args), out)
    }
}

// ---------------------------------------------------------------------------------------
// The `__sarko_b` natives used by boot JS (prelude.js, platform.js)

/// Make `obj` the reflector of `id` in the current realm (its class must fit the node).
unsafe extern "C" fn reflect(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let (id, proto) = (args.get(0).get(), args.get(1).get());
        let ctx = current_ctx(cx);
        if !id.is_number() || !proto.is_object() || ctx.is_null() || (*ctx).host.is_null() {
            return throw_type(cx, "reflect(id, proto)");
        }
        let id = id.to_number();
        let element = matches!(Dom::of((*ctx).host).kind(id), Some(1 | 9));
        rooted!(in(cx) let proto = proto.to_object());
        let o = mozjs::jsapi::JS_NewObjectWithGivenProto(cx, if element { &ELEMENT_CLASS } else { &NODE_CLASS }, proto.handle().into());
        if o.is_null() {
            return false;
        }
        mozjs::jsapi::JS_SetReservedSlot(o, SLOT_ID, &DoubleValue(id));
        mozjs::jsapi::JS_SetReservedSlot(o, SLOT_CTX, &PrivateValue(ctx as *const c_void));
        (*ctx).dom.set(id, o);
        args.rval().set(ObjectValue(o));
        true
    }
}

/// The cached reflector of `id`, or undefined.
unsafe extern "C" fn cached(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = current_ctx(cx);
        let id = args.get(0).get();
        let o = if ctx.is_null() || !id.is_number() || id.to_number() < 0.0 { null_mut() } else { (*ctx).dom.get(id.to_number()) };
        args.rval().set(if o.is_null() { UndefinedValue() } else { ObjectValue(o) });
        true
    }
}

/// Register the realm's reflector factory (prelude.js `wrap`).
unsafe extern "C" fn set_make(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = current_ctx(cx);
        if !ctx.is_null() {
            (*ctx).dom.make.set(args.get(0).get());
        }
        args.rval().set(UndefinedValue());
        true
    }
}

/// Register NodeList.prototype and HTMLCollection.prototype for native list results.
unsafe extern "C" fn set_list_protos(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = current_ctx(cx);
        if !ctx.is_null() {
            for i in 0..2 {
                let v = args.get(i as u32).get();
                (*ctx).dom.lists[i].set(if v.is_object() { v.to_object() } else { null_mut() });
            }
        }
        args.rval().set(UndefinedValue());
        true
    }
}

/// Define the generated members on `globalThis[<Interface>].prototype`.
unsafe extern "C" fn install(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        rooted!(in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx));
        for (name, props, methods) in super::generated::dom::INTERFACES.0.iter() {
            rooted!(in(cx) let mut c = UndefinedValue());
            rooted!(in(cx) let mut p = UndefinedValue());
            if !mozjs::jsapi::JS_GetProperty(cx, global.handle().into(), name.as_ptr(), c.handle_mut().into()) || !c.get().is_object() {
                return throw_type(cx, "install: missing interface");
            }
            rooted!(in(cx) let co = c.get().to_object());
            if !mozjs::jsapi::JS_GetProperty(cx, co.handle().into(), c"prototype".as_ptr(), p.handle_mut().into()) || !p.get().is_object() {
                return throw_type(cx, "install: missing prototype");
            }
            rooted!(in(cx) let po = p.get().to_object());
            if !mozjs::jsapi::JS_DefineProperties(cx, po.handle().into(), props.as_ptr())
                || !mozjs::jsapi::JS_DefineFunctions(cx, po.handle().into(), methods.as_ptr())
                || (*name == c"Node" && !mozjs::jsapi::JS_DefineProperties(cx, po.handle().into(), ID_PROPS.0.as_ptr()))
            {
                return false;
            }
        }
        args.rval().set(UndefinedValue());
        true
    }
}

/// Define `name` (the boot JS handle object) on the global of the current entry.
pub unsafe fn define(cx: *mut JSContext, global: HandleObject, name: &CStr) -> bool {
    unsafe {
        rooted!(in(cx) let obj = mozjs::jsapi::JS_NewPlainObject(cx));
        if obj.get().is_null() {
            return false;
        }
        type N = unsafe extern "C" fn(*mut JSContext, u32, *mut Value) -> bool;
        let natives: [(&CStr, N, u32); 5] =
            [(c"reflect", reflect, 2), (c"cached", cached, 1), (c"setMake", set_make, 1), (c"install", install, 0), (c"setListProtos", set_list_protos, 2)];
        for (n, f, nargs) in natives {
            if mozjs::jsapi::JS_DefineFunction(cx, obj.handle().into(), n.as_ptr(), Some(f), nargs, 0).is_null() {
                return false;
            }
        }
        rooted!(in(cx) let v = ObjectValue(obj.get()));
        mozjs::jsapi::JS_SetProperty(cx, global, name.as_ptr(), v.handle().into())
    }
}

// ---------------------------------------------------------------------------------------
// Spec builders (const, for the generated statics)

pub type GetterOp = unsafe extern "C" fn(*mut JSContext, HandleObject, *mut c_void, JSJitGetterCallArgs) -> bool;
pub type MethodOp = unsafe extern "C" fn(*mut JSContext, HandleObject, *mut c_void, *const JSJitMethodCallArgs) -> bool;

/// How Ion may treat a member (JSJitInfo flags).
#[derive(Clone, Copy)]
pub enum Kind {
    /// May run arbitrary JS (builds reflectors, string conversions): no hoisting.
    Effectful,
    /// Pure read of DOM state, never fails, never runs JS; returns `ret`.
    Pure(JSValueType),
}

const fn bits(op: u32, kind: Kind) -> mozjs::jsapi::__BindgenBitfieldUnit<[u8; 4]> {
    // C bitfield order: type 4, aliasSet 4, returnType 8, isInfallible, isMovable,
    // isEliminatable, isAlwaysInSlot, isLazilyCachedInSlot, isTypedMethod, slotIndex 10.
    let v = match kind {
        Kind::Effectful => op | (2 << 4) | ((JSValueType::JSVAL_TYPE_UNKNOWN as u32) << 8),
        Kind::Pure(ret) => op | (1 << 4) | ((ret as u32) << 8) | (1 << 16) | (1 << 17) | (1 << 18),
    };
    mozjs::jsapi::__BindgenBitfieldUnit::new(v.to_le_bytes())
}

const fn info(f: mozjs::jsapi::JSJitInfo__bindgen_ty_1, op: u32, proto: u16, depth: u16, kind: Kind) -> JSJitInfo {
    JSJitInfo {
        __bindgen_anon_1: f,
        __bindgen_anon_2: mozjs::jsapi::JSJitInfo__bindgen_ty_2 { protoID: proto },
        __bindgen_anon_3: mozjs::jsapi::JSJitInfo__bindgen_ty_3 { depth },
        _bitfield_align_1: [],
        _bitfield_1: bits(op, kind),
    }
}
pub const fn getter_info(f: GetterOp, proto: u16, depth: u16, kind: Kind) -> JSJitInfo {
    info(mozjs::jsapi::JSJitInfo__bindgen_ty_1 { getter: Some(f) }, 0, proto, depth, kind)
}
pub const fn method_info(f: MethodOp, proto: u16, depth: u16, kind: Kind) -> JSJitInfo {
    info(mozjs::jsapi::JSJitInfo__bindgen_ty_1 { method: Some(f) }, 2, proto, depth, kind)
}

const fn accessor(op: mozjs::jsapi::JSNative, info: *const JSJitInfo) -> mozjs::jsapi::JSPropertySpec_Accessor {
    mozjs::jsapi::JSPropertySpec_Accessor { native: JSNativeWrapper { op, info } }
}

/// A WebIDL attribute (configurable), getter only: [CEReactions] setters stay in boot JS
/// (prelude.js puts them back on top of the native getter).
pub const fn prop(name: &'static CStr, get: &'static JSJitInfo, enumerable: bool) -> JSPropertySpec {
    JSPropertySpec {
        name: mozjs::jsapi::JSPropertySpec_Name { string_: name.as_ptr() },
        attributes_: if enumerable { mozjs::jsapi::JSPROP_ENUMERATE } else { 0 },
        kind_: mozjs::jsapi::JSPropertySpec_Kind::NativeAccessor,
        u: mozjs::jsapi::JSPropertySpec_AccessorsOrValue {
            accessors: mozjs::jsapi::JSPropertySpec_AccessorsOrValue_Accessors {
                getter: accessor(Some(generic_getter), get),
                setter: accessor(None, null()),
            },
        },
    }
}
pub const PROP_END: JSPropertySpec = JSPropertySpec {
    name: mozjs::jsapi::JSPropertySpec_Name { string_: null() },
    attributes_: 0,
    kind_: mozjs::jsapi::JSPropertySpec_Kind::NativeAccessor,
    u: mozjs::jsapi::JSPropertySpec_AccessorsOrValue {
        accessors: mozjs::jsapi::JSPropertySpec_AccessorsOrValue_Accessors { getter: accessor(None, null()), setter: accessor(None, null()) },
    },
};

/// A WebIDL operation (enumerable, writable, configurable).
pub const fn method(name: &'static CStr, info: &'static JSJitInfo, nargs: u16) -> JSFunctionSpec {
    JSFunctionSpec {
        name: mozjs::jsapi::JSPropertySpec_Name { string_: name.as_ptr() },
        call: JSNativeWrapper { op: Some(generic_method), info },
        nargs,
        flags: mozjs::jsapi::JSPROP_ENUMERATE as u16,
        selfHostedName: null(),
    }
}
pub const FN_END: JSFunctionSpec = JSFunctionSpec {
    name: mozjs::jsapi::JSPropertySpec_Name { string_: null() },
    call: JSNativeWrapper { op: None, info: null() },
    nargs: 0,
    flags: 0,
    selfHostedName: null(),
};

/// A static spec table (generated): JSPropertySpec/JSFunctionSpec hold raw pointers.
pub struct Table<T>(pub T);
// Safety: immutable statics; the pointers inside point at other statics and literals.
unsafe impl<T> std::marker::Sync for Table<T> {}

// `__id`: the node id for boot JS (not enumerable; undefined on anything but a reflector).
unsafe extern "C" fn get_id(_cx: *mut JSContext, _obj: HandleObject, this: *mut c_void, args: JSJitGetterCallArgs) -> bool {
    args.rval().set(DoubleValue(id_of_this(this)));
    true
}
static ID_INFO: JSJitInfo = getter_info(get_id, PROTO_NODE, 0, Kind::Pure(JSValueType::JSVAL_TYPE_DOUBLE));
static ID_PROPS: Table<[JSPropertySpec; 2]> = Table([prop(c"__id", &ID_INFO, false), PROP_END]);

// ---------------------------------------------------------------------------------------
// Generic natives (interpreter, baseline, and calls Ion cannot specialize)

/// `this` as a reflector implementing `proto`: (object, specialized this). WebIDL brand
/// checks are about the interface, not the realm: a cross-compartment wrapper of a reflector
/// (another frame's node) is unwrapped.
unsafe fn unwrap_this(thisv: Value, proto: u16) -> Option<(*mut JSObject, *mut c_void)> {
    if !thisv.is_object() {
        return None;
    }
    let mut o = thisv.to_object();
    if !class_matches(unsafe { mozjs::rust::get_object_class(o) }, proto) {
        if !unsafe { mozjs::glue::IsWrapper(o) } {
            return None;
        }
        o = unsafe { mozjs::jsapi::js::UncheckedUnwrap(o, true, null_mut()) };
        if o.is_null() || !class_matches(unsafe { mozjs::rust::get_object_class(o) }, proto) {
            return None;
        }
    }
    let v = unsafe { slot(o, SLOT_ID) };
    // Safety: Value is a 64-bit word; Ion passes exactly these bits.
    Some((o, unsafe { std::mem::transmute::<Value, u64>(v) } as usize as *mut c_void))
}

/// Run `call` for reflector `o`: directly when it is `this` itself; for a reflector reached
/// through a cross-compartment wrapper (another frame's node), inside its realm, with the
/// arguments wrapped in and the result wrapped back out.
unsafe fn in_realm_of(cx: *mut JSContext, args: &CallArgs, o: *mut JSObject, call: impl FnOnce() -> bool) -> bool {
    unsafe {
        let thisv = args.thisv().get();
        if thisv.is_object() && thisv.to_object() == o {
            return call();
        }
        let realm = mozjs::jsapi::EnterRealm(cx, o);
        let mut ok = true;
        for i in 0..args.argc_ {
            ok = ok && mozjs::jsapi::JS_WrapValue(cx, args.index_mut(i));
        }
        ok = ok && call();
        mozjs::jsapi::LeaveRealm(cx, realm);
        ok && mozjs::jsapi::JS_WrapValue(cx, args.rval())
    }
}

unsafe fn jitinfo(args: &CallArgs) -> &'static JSJitInfo {
    unsafe { &*mozjs::glue::RUST_FUNCTION_VALUE_TO_JITINFO(args.calleev().get()) }
}

unsafe extern "C" fn generic_getter(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let info = jitinfo(&args);
        let Some((o, this)) = unwrap_this(args.thisv().get(), info.__bindgen_anon_2.protoID) else {
            if std::ptr::eq(info, &ID_INFO) {
                args.rval().set(UndefinedValue());
                return true;
            }
            return throw_type(cx, "Illegal invocation");
        };
        rooted!(in(cx) let o = o);
        in_realm_of(cx, &args, o.get(), || mozjs::glue::CallJitGetterOp(info, cx, o.handle().into(), this, argc, vp))
    }
}

unsafe extern "C" fn generic_method(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let info = jitinfo(&args);
        let Some((o, this)) = unwrap_this(args.thisv().get(), info.__bindgen_anon_2.protoID) else { return throw_type(cx, "Illegal invocation") };
        rooted!(in(cx) let o = o);
        in_realm_of(cx, &args, o.get(), || mozjs::glue::CallJitMethodOp(info, cx, o.handle().into(), this, argc, vp))
    }
}

// ---------------------------------------------------------------------------------------
// Op helpers (called by the generated ops)

/// A member's Rust result, before conversion to JS.
pub enum Applied<R> {
    Done(R, *mut SmCtx),
    /// The realm was removed (its document is gone): the call does nothing.
    Gone,
    Panicked,
}

/// Run a member's implementation for `obj` (a reflector). Runs no JS.
pub unsafe fn apply<R>(obj: HandleObject, this: *mut c_void, f: impl FnOnce(&mut Dom, Id) -> R) -> Applied<R> {
    let Some((mut d, ctx)) = (unsafe { dom_of(obj.get()) }) else { return Applied::Gone };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut d, id_of_this(this)))) {
        Ok(r) => Applied::Done(r, ctx),
        Err(_) => Applied::Panicked,
    }
}

/// Store an applied result in `rval` (false with an exception pending if it threw).
pub unsafe fn finish<R: ToJs>(cx: *mut JSContext, r: Applied<R>, rval: MutableHandleValue) -> bool {
    match r {
        Applied::Done(r, ctx) => unsafe { r.to_js(cx, ctx, rval) },
        Applied::Gone => {
            rval.set(UndefinedValue());
            true
        }
        Applied::Panicked => unsafe { throw_type(cx, "internal error in a DOM binding") },
    }
}

/// A member without arguments: apply, then finish.
pub unsafe fn run<R: ToJs>(cx: *mut JSContext, obj: HandleObject, this: *mut c_void, rval: MutableHandleValue, f: impl FnOnce(&mut Dom, Id) -> R) -> bool {
    unsafe { finish(cx, apply(obj, this, f), rval) }
}

/// The arguments of a JIT method call: (argv, argc).
pub struct MArgs(*mut Value, u32);
impl MArgs {
    pub unsafe fn of(a: *const JSJitMethodCallArgs) -> MArgs {
        // Safety: JSJitMethodCallArgs is CallArgsBase: argv_ at 0, argc_ (unsigned) at 8.
        unsafe {
            let p = a as *const usize;
            MArgs(*p as *mut Value, *(p.add(1)) as u32)
        }
    }
    pub fn len(&self) -> u32 {
        self.1
    }
    pub fn get(&self, i: u32) -> Value {
        if i < self.1 { unsafe { *self.0.add(i as usize) } } else { UndefinedValue() }
    }
    pub fn rval(&self) -> MutableHandleValue {
        unsafe { MutableHandleValue::from_marked_location(self.0.offset(-2)) }
    }
}

/// WebIDL arity check: TypeError when fewer than `n` arguments were passed.
pub unsafe fn need(cx: *mut JSContext, a: &MArgs, n: u32, member: &str, iface: &str) -> bool {
    if a.len() >= n {
        return true;
    }
    let s = if n > 1 { "s" } else { "" };
    unsafe { throw_type(cx, &format!("Failed to execute '{member}' on '{iface}': {n} argument{s} required, but only {} present.", a.len())) }
}

/// WebIDL DOMString conversion: ToString(v), linear (null if it threw). Root the result.
pub unsafe fn str_arg(cx: *mut JSContext, v: Value) -> *mut JSString {
    unsafe {
        rooted!(in(cx) let v = v);
        let s = if v.get().is_string() { v.get().to_string() } else { mozjs::jsapi::js::ToStringSlow(cx, v.handle().into()) };
        if s.is_null() || mozjs::jsapi::JS_EnsureLinearString(cx, s).is_null() {
            return null_mut();
        }
        s
    }
}

/// The chars of a linear string (`str_arg`) as &str: ASCII Latin-1 in place, else a copy.
/// `f` must not run JS or allocate GC things (the chars are borrowed).
pub unsafe fn chars<R>(cx: *mut JSContext, s: *mut JSString, f: impl FnOnce(&str) -> R) -> R {
    // Safety: `s` is linear (str_arg), so reading its chars allocates nothing; `f` runs no JS.
    unsafe {
        let mut len = 0usize;
        if mozjs::jsapi::JS_DeprecatedStringHasLatin1Chars(s) {
            let p = mozjs::jsapi::JS_GetLatin1StringCharsAndLength(cx, null(), s, &mut len);
            let bytes = if p.is_null() { &[][..] } else { std::slice::from_raw_parts(p, len) };
            if bytes.is_ascii() {
                return f(std::str::from_utf8_unchecked(bytes));
            }
            return f(&bytes.iter().map(|&b| b as char).collect::<String>());
        }
        let p = mozjs::jsapi::JS_GetTwoByteStringCharsAndLength(cx, null(), s, &mut len);
        let units = if p.is_null() { &[][..] } else { std::slice::from_raw_parts(p, len) };
        f(&String::from_utf16_lossy(units))
    }
}

/// WebIDL `Node?` conversion: Some(None) for null, None (TypeError thrown) for a non-node.
pub unsafe fn node_arg(cx: *mut JSContext, v: Value, member: &str, iface: &str) -> Option<Option<Id>> {
    if v.is_null() {
        return Some(None);
    }
    match unsafe { unwrap_this(v, PROTO_NODE) } {
        // A node of another document (another realm's reflector) is never in this one.
        Some((o, _)) if unsafe { slot(o, SLOT_CTX).to_private() } as *mut SmCtx != unsafe { current_ctx(cx) } => Some(Some(-1.0)),
        Some((_, this)) => Some(Some(id_of_this(this))),
        None => {
            unsafe { throw_type(cx, &format!("Failed to execute '{member}' on '{iface}': parameter 1 is not of type 'Node'.")) };
            None
        }
    }
}

pub unsafe fn new_str(cx: *mut JSContext, s: &str) -> *mut JSString {
    unsafe {
        if s.is_ascii() {
            mozjs::jsapi::JS_NewStringCopyN(cx, s.as_ptr() as *const _, s.len())
        } else {
            let chars = mozjs::conversions::Utf8Chars::from(s);
            mozjs::jsapi::JS_NewStringCopyUTF8N(cx, &*chars)
        }
    }
}

/// new <ctor>(msg[, name]) from the current global, thrown. Always false.
unsafe fn throw_new(cx: *mut JSContext, ctor: &CStr, msg: &str, name: Option<&str>) -> bool {
    unsafe {
        rooted!(in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx));
        rooted!(in(cx) let mut c = UndefinedValue());
        if !mozjs::jsapi::JS_GetProperty(cx, global.handle().into(), ctor.as_ptr(), c.handle_mut().into()) {
            return false;
        }
        let m = new_str(cx, msg);
        if m.is_null() {
            return false;
        }
        rooted!(in(cx) let m = StringValue(&*m));
        let n = match name {
            Some(n) => new_str(cx, n),
            None => null_mut(),
        };
        rooted!(in(cx) let n = if n.is_null() { UndefinedValue() } else { StringValue(&*n) });
        rooted!(in(cx) let args = mozjs::gc::ValueArray::new([m.get(), n.get()]));
        rooted!(in(cx) let mut obj = null_mut::<JSObject>());
        if !mozjs::jsapi::Construct1(cx, c.handle().into(), &HandleValueArray::from(&args), obj.handle_mut().into()) {
            return false;
        }
        rooted!(in(cx) let v = ObjectValue(obj.get()));
        mozjs::jsapi::JS_SetPendingException(cx, v.handle().into(), mozjs::jsapi::ExceptionStackBehavior::Capture);
        false
    }
}

pub unsafe fn throw_type(cx: *mut JSContext, msg: &str) -> bool {
    unsafe { throw_new(cx, c"TypeError", msg, None) }
}

/// A DOM exception for a member that `[Throws]`.
pub struct DomErr {
    pub name: &'static str,
    pub msg: String,
}

/// Results of members, converted to JS values.
pub trait ToJs {
    unsafe fn to_js(self, cx: *mut JSContext, ctx: *mut SmCtx, rval: MutableHandleValue) -> bool;
}
impl ToJs for () {
    unsafe fn to_js(self, _: *mut JSContext, _: *mut SmCtx, rval: MutableHandleValue) -> bool {
        rval.set(UndefinedValue());
        true
    }
}
impl ToJs for bool {
    unsafe fn to_js(self, _: *mut JSContext, _: *mut SmCtx, rval: MutableHandleValue) -> bool {
        rval.set(BooleanValue(self));
        true
    }
}
impl ToJs for u16 {
    unsafe fn to_js(self, _: *mut JSContext, _: *mut SmCtx, rval: MutableHandleValue) -> bool {
        rval.set(Int32Value(self as i32));
        true
    }
}
impl ToJs for u32 {
    unsafe fn to_js(self, _: *mut JSContext, _: *mut SmCtx, rval: MutableHandleValue) -> bool {
        rval.set(DoubleValue(self as f64));
        true
    }
}
impl ToJs for String {
    unsafe fn to_js(self, cx: *mut JSContext, _: *mut SmCtx, rval: MutableHandleValue) -> bool {
        let s = unsafe { new_str(cx, &self) };
        if s.is_null() {
            return false;
        }
        rval.set(unsafe { StringValue(&*s) });
        true
    }
}
impl ToJs for Option<String> {
    unsafe fn to_js(self, cx: *mut JSContext, ctx: *mut SmCtx, rval: MutableHandleValue) -> bool {
        match self {
            Some(s) => unsafe { s.to_js(cx, ctx, rval) },
            None => {
                rval.set(NullValue());
                true
            }
        }
    }
}
/// `Node?`
impl ToJs for Option<Id> {
    unsafe fn to_js(self, cx: *mut JSContext, ctx: *mut SmCtx, rval: MutableHandleValue) -> bool {
        match self {
            Some(id) => unsafe { reflector(cx, ctx, id, rval) },
            None => {
                rval.set(NullValue());
                true
            }
        }
    }
}
/// An HTMLCollection result (a snapshot Array with HTMLCollection.prototype).
pub struct Collection(pub Vec<Id>);
impl ToJs for Collection {
    unsafe fn to_js(self, cx: *mut JSContext, ctx: *mut SmCtx, rval: MutableHandleValue) -> bool {
        unsafe { node_array(cx, ctx, self.0, 1, rval) }
    }
}
/// A NodeList result (a snapshot Array with NodeList.prototype).
impl ToJs for Vec<Id> {
    unsafe fn to_js(self, cx: *mut JSContext, ctx: *mut SmCtx, rval: MutableHandleValue) -> bool {
        unsafe { node_array(cx, ctx, self, 0, rval) }
    }
}
/// An Array of the reflectors of `ids` with list prototype `which` (0 NodeList, 1 HTMLCollection).
unsafe fn node_array(cx: *mut JSContext, ctx: *mut SmCtx, ids: Vec<Id>, which: usize, rval: MutableHandleValue) -> bool {
    {
        let this = ids;
        unsafe {
            rooted!(in(cx) let mut vals = Vec::<Value>::with_capacity(this.len()));
            rooted!(in(cx) let mut v = UndefinedValue());
            for id in this {
                if !reflector(cx, ctx, id, v.handle_mut().into()) {
                    return false;
                }
                vals.push(v.get());
            }
            rooted!(in(cx) let arr = mozjs::jsapi::NewArrayObject(cx, &HandleValueArray::from(&vals)));
            if arr.get().is_null() {
                return false;
            }
            rooted!(in(cx) let proto = (*ctx).dom.lists[which].get());
            if !proto.get().is_null() && !mozjs::jsapi::JS_SetPrototype(cx, arr.handle().into(), proto.handle().into()) {
                return false;
            }
            rval.set(ObjectValue(arr.get()));
            true
        }
    }
}
impl<T: ToJs> ToJs for Result<T, DomErr> {
    unsafe fn to_js(self, cx: *mut JSContext, ctx: *mut SmCtx, rval: MutableHandleValue) -> bool {
        match self {
            Ok(v) => unsafe { v.to_js(cx, ctx, rval) },
            Err(e) => unsafe { throw_new(cx, c"DOMException", &e.msg, Some(e.name)) },
        }
    }
}
