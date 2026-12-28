//! `__sarko_conform(o)` and `__sarko_conform(globalThis, true)`: the WebIDL shape passes of
//! conform-last.js (the last boot script) in native code. Every document ran them in JS over
//! ~700 globals and every interface's members (~3000 descriptors, ~1300 renames): a quarter
//! of a document's boot, most of it interpreter, IC and baseline-JIT warm-up for code that
//! runs once per document (tasks/tab-economy.md, round 5). Same rules as the JS it replaces:
//! - interfaces (in the global pass): prototype members enumerable, constants read-only;
//! - names: an operation's function is named after its key, an attribute's accessors
//!   "get <key>" / "set <key>" (an alias already installed under its own name, and a
//!   constructor, keep theirs);
//! - the global (with `true`): @@toStringTag on interface prototypes, interface objects and
//!   ECMAScript names not enumerable, the rest enumerable, engine plumbing (`__*`) hidden.
//!
//! Returns the number of functions renamed (a diagnostic; conform-last ignores it).

use super::*;
use mozjs::conversions::ToJSValConvertible;
use mozjs::jsapi::js::GetPropertyKeys;
use mozjs::jsapi::{JS_DefinePropertyById, JS_DefinePropertyById2, JS_GetOwnPropertyDescriptorById, JS_GetPropertyById, JS_HasOwnPropertyById, ObjectOpResult, PropertyDescriptor, PropertyKey, JSITER_HIDDEN, JSITER_OWNONLY, JSPROP_READONLY};
use mozjs::jsid::{StringId, SymbolId};

/// ECMAScript constructors keep their own @@toStringTag behaviour (conform-last's `ecma`).
fn ecma(k: &str) -> bool {
    k.ends_with("Error")
        || k.ends_with("Array")
        || matches!(
            k,
            "Object" | "Function" | "Number" | "Boolean" | "String" | "Symbol" | "BigInt" | "Date" | "RegExp" | "Promise" | "Proxy" | "Map" | "Set" | "WeakMap" | "WeakSet" | "WeakRef"
                | "FinalizationRegistry" | "ArrayBuffer" | "SharedArrayBuffer" | "DataView" | "Iterator" | "AsyncIterator" | "DisposableStack" | "AsyncDisposableStack"
        )
}

/// Globals that stay non-enumerable although they are not interface objects (ECMAScript
/// globals and namespaces).
fn ecma_global(k: &str) -> bool {
    matches!(
        k,
        "globalThis" | "NaN" | "Infinity" | "undefined" | "eval" | "uneval" | "isFinite" | "isNaN" | "parseFloat" | "parseInt" | "decodeURI" | "decodeURIComponent" | "encodeURI"
            | "encodeURIComponent" | "escape" | "unescape" | "console" | "Math" | "JSON" | "Reflect" | "Atomics" | "Intl" | "WebAssembly" | "CSS" | "Temporal"
    )
}

fn upper(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
}

struct Ids {
    name: PropertyKey,
    prototype: PropertyKey,
    tag: PropertyKey,
}

/// A string key from `s`, or None (exception cleared).
unsafe fn id_of(cx: *mut JSContext, s: &str) -> Option<PropertyKey> {
    unsafe {
        let st = mozjs::jsapi::JS_AtomizeAndPinStringN(cx, s.as_ptr() as *const _, s.len());
        if st.is_null() {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return None;
        }
        Some(StringId(st))
    }
}

/// The key as getOwnPropertyNames lists it (strings and indices; symbols are skipped).
unsafe fn key_name(cx: *mut JSContext, id: PropertyKey) -> Option<String> {
    if id.is_string() {
        Some(unsafe { string_of(cx, id.to_string()) })
    } else if id.is_int() {
        Some(id.to_int().to_string())
    } else {
        None
    }
}

/// Own property descriptor of `o[id]`, or None.
unsafe fn own(cx: *mut JSContext, o: mozjs::jsapi::HandleObject, id: PropertyKey, desc: mozjs::jsapi::MutableHandle<PropertyDescriptor>) -> bool {
    unsafe {
        rooted!(in(cx) let id = id);
        let mut none = true;
        if !JS_GetOwnPropertyDescriptorById(cx, o, id.handle().into(), desc, &mut none) {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return false;
        }
        !none
    }
}

/// `Object.defineProperty(o, id, desc)` with a complete descriptor; failures are ignored.
unsafe fn redefine(cx: *mut JSContext, o: mozjs::jsapi::HandleObject, id: PropertyKey, desc: mozjs::jsapi::Handle<PropertyDescriptor>) {
    unsafe {
        rooted!(in(cx) let id = id);
        let mut r = ObjectOpResult { code_: 0 };
        if !JS_DefinePropertyById(cx, o, id.handle().into(), desc, &mut r) {
            mozjs::jsapi::JS_ClearPendingException(cx);
        }
    }
}

/// conform-last's `named(o, f, n, k)`: rename `f` to `n` unless it has that name already, is
/// a constructor (capitalised, with a prototype) or, with `k`, is installed on `o` under its
/// own name too (an alias). True if it renamed.
unsafe fn named(cx: *mut JSContext, ids: &Ids, o: mozjs::jsapi::HandleObject, f: Value, n: &str, k: bool) -> bool {
    unsafe {
        if !f.is_object() || !mozjs::jsapi::IsCallable(f.to_object()) {
            return false;
        }
        rooted!(in(cx) let fo = f.to_object());
        rooted!(in(cx) let name_id = ids.name);
        rooted!(in(cx) let mut v = UndefinedValue());
        if !JS_GetPropertyById(cx, fo.handle().into(), name_id.handle().into(), v.handle_mut().into()) {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return false;
        }
        let cur = if v.get().is_string() { Some(string_of(cx, v.get().to_string())) } else { None };
        if cur.as_deref() == Some(n) {
            return false;
        }
        // `f.name || n`: a non-string name that is truthy is never capitalised.
        let probe = match &cur {
            Some(s) if !s.is_empty() => s.as_str(),
            None if !v.get().is_undefined() && !v.get().is_null() => "",
            _ => n,
        };
        if upper(probe) {
            rooted!(in(cx) let proto_id = ids.prototype);
            let mut has = false;
            if !JS_HasOwnPropertyById(cx, fo.handle().into(), proto_id.handle().into(), &mut has) {
                mozjs::jsapi::JS_ClearPendingException(cx);
            }
            if has {
                return false;
            }
        }
        if k && let Some(s) = cur.as_deref().filter(|s| !s.is_empty()) {
            let Some(alias) = id_of(cx, s) else { return false };
            rooted!(in(cx) let alias = alias);
            rooted!(in(cx) let mut w = UndefinedValue());
            if !JS_GetPropertyById(cx, o, alias.handle().into(), w.handle_mut().into()) {
                mozjs::jsapi::JS_ClearPendingException(cx);
            } else if w.get().is_object() && w.get().to_object() == fo.get() {
                return false;
            }
        }
        rooted!(in(cx) let mut nv = UndefinedValue());
        n.to_jsval(&mut wrap(cx), nv.handle_mut());
        // { value: n, configurable: true }: name is never writable or enumerable.
        if !JS_DefinePropertyById2(cx, fo.handle().into(), name_id.handle().into(), nv.handle().into(), JSPROP_READONLY as u32) {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return false;
        }
        true
    }
}

/// Names of every own property of `o` with `f(key, name, descriptor)` (getOwnPropertyNames
/// order), rooted.
unsafe fn each_own(cx: *mut JSContext, o: mozjs::jsapi::HandleObject, mut f: impl FnMut(PropertyKey, &str, mozjs::jsapi::MutableHandle<PropertyDescriptor>)) {
    unsafe {
        let mut keys = mozjs::rust::IdVector::new(&mut wrap(cx));
        if !GetPropertyKeys(cx, o, JSITER_OWNONLY | JSITER_HIDDEN, keys.handle_mut()) {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return;
        }
        rooted!(in(cx) let mut desc = PropertyDescriptor::default());
        for &id in keys.iter() {
            let Some(name) = key_name(cx, id) else { continue };
            if own(cx, o, id, desc.handle_mut().into()) {
                f(id, &name, desc.handle_mut().into());
            }
        }
    }
}

/// conform-last's `nameAll(o)`.
unsafe fn name_all(cx: *mut JSContext, ids: &Ids, o: mozjs::jsapi::HandleObject) -> u32 {
    let mut renamed = 0;
    unsafe {
        each_own(cx, o, |_, k, d| {
            let d = *d.ptr;
            if d.hasValue_() {
                if k != "constructor" {
                    renamed += named(cx, ids, o, d.value_, k, true) as u32;
                }
            } else {
                rooted!(in(cx) let s = d.setter_);
                if !d.getter_.is_null() {
                    renamed += named(cx, ids, o, ObjectValue(d.getter_), &format!("get {k}"), false) as u32;
                }
                if !s.get().is_null() {
                    renamed += named(cx, ids, o, ObjectValue(s.get()), &format!("set {k}"), false) as u32;
                }
            }
        });
    }
    renamed
}

/// WebIDL 3.7: an interface's operations and attributes are enumerable, its constants also
/// read-only and permanent. Boot scripts write classes (non-enumerable members) and
/// `Object.assign` (writable constants). `_` names are boot-script plumbing.
unsafe fn shape(cx: *mut JSContext, o: mozjs::jsapi::HandleObject, prototype: bool) {
    unsafe {
        each_own(cx, o, |id, k, d| {
            let desc = *d.ptr;
            let constant = k.len() > 1
                && upper(k)
                && k.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                && desc.hasValue_()
                && desc.value_.is_number();
            if !desc.configurable_() {
                return;
            }
            if constant {
                (*d.ptr).set_enumerable_(true);
                (*d.ptr).set_writable_(false);
                (*d.ptr).set_configurable_(false);
            } else if !desc.enumerable_()
                && !k.starts_with('_')
                // On the interface object: its static operations and attributes.
                && if prototype { k != "constructor" } else { !matches!(k, "name" | "length" | "prototype" | "caller" | "arguments") }
            {
                (*d.ptr).set_enumerable_(true);
            } else {
                return;
            }
            redefine(cx, o, id, d.handle());
        });
    }
}

/// Whether `o` (a constructor, or a prototype by its `constructor`) is ECMAScript's own.
unsafe fn builtin(cx: *mut JSContext, ids: &Ids, o: mozjs::jsapi::HandleObject) -> bool {
    unsafe {
        rooted!(in(cx) let mut v = UndefinedValue());
        rooted!(in(cx) let name_id = ids.name);
        rooted!(in(cx) let mut c = o.get());
        if !mozjs::jsapi::IsCallable(c.get()) {
            let Some(key) = id_of(cx, "constructor") else { return true };
            rooted!(in(cx) let key = key);
            if !JS_GetPropertyById(cx, o, key.handle().into(), v.handle_mut().into()) || !v.get().is_object() {
                mozjs::jsapi::JS_ClearPendingException(cx);
                return false;
            }
            c.set(v.get().to_object());
        }
        if !JS_GetPropertyById(cx, c.handle().into(), name_id.handle().into(), v.handle_mut().into()) || !v.get().is_string() {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return false;
        }
        ecma(&string_of(cx, v.get().to_string()))
    }
}

/// conform-last's `tag(k, C)`: an interface prototype carries its name as @@toStringTag
/// (WebIDL 3.7.3).
unsafe fn tag(cx: *mut JSContext, ids: &Ids, k: &str, c: Value) {
    unsafe {
        if !upper(k) || ecma(k) || !c.is_object() || !mozjs::jsapi::IsCallable(c.to_object()) {
            return;
        }
        rooted!(in(cx) let co = c.to_object());
        rooted!(in(cx) let mut p = UndefinedValue());
        rooted!(in(cx) let proto_id = ids.prototype);
        if !JS_GetPropertyById(cx, co.handle().into(), proto_id.handle().into(), p.handle_mut().into()) || !p.get().is_object() {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return;
        }
        rooted!(in(cx) let po = p.get().to_object());
        // Before the name check: a class can be exposed under another name than its own. Not an
        // ECMAScript object under an interface name (a list interface that is `Array`): its
        // members would show up in every `for in`.
        if !builtin(cx, ids, co.handle().into()) && !builtin(cx, ids, po.handle().into()) {
            shape(cx, co.handle().into(), false);
            shape(cx, po.handle().into(), true);
        }
        if k != "HTMLDocument" {
            rooted!(in(cx) let name_id = ids.name);
            rooted!(in(cx) let mut n = UndefinedValue());
            if !JS_GetPropertyById(cx, co.handle().into(), name_id.handle().into(), n.handle_mut().into()) {
                mozjs::jsapi::JS_ClearPendingException(cx);
                return;
            }
            if !n.get().is_string() || string_of(cx, n.get().to_string()) != k {
                return;
            }
        }
        rooted!(in(cx) let tag_id = ids.tag);
        let mut has = false;
        if !JS_HasOwnPropertyById(cx, po.handle().into(), tag_id.handle().into(), &mut has) {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return;
        }
        if !has {
            rooted!(in(cx) let mut v = UndefinedValue());
            k.to_jsval(&mut wrap(cx), v.handle_mut());
            if !JS_DefinePropertyById2(cx, po.handle().into(), tag_id.handle().into(), v.handle().into(), JSPROP_READONLY as u32) {
                mozjs::jsapi::JS_ClearPendingException(cx);
            }
        }
    }
}

/// The global pass: plumbing hidden, @@toStringTag, names, enumerability (WebIDL 3.7, 3.7.6).
unsafe fn global(cx: *mut JSContext, ids: &Ids, g: mozjs::jsapi::HandleObject) -> u32 {
    let mut renamed = 0;
    unsafe {
        each_own(cx, g, |id, k, d| {
            let desc = *d.ptr;
            if k.starts_with("__") {
                if desc.configurable_() && desc.enumerable_() {
                    (*d.ptr).set_enumerable_(false);
                    redefine(cx, g, id, d.handle());
                }
                return;
            }
            let callable = desc.hasValue_() && desc.value_.is_object() && mozjs::jsapi::IsCallable(desc.value_.to_object());
            if desc.hasValue_() {
                rooted!(in(cx) let v = desc.value_);
                tag(cx, ids, k, v.get());
                renamed += named(cx, ids, g, v.get(), k, true) as u32;
            } else {
                rooted!(in(cx) let s = desc.setter_);
                rooted!(in(cx) let gt = desc.getter_);
                if !gt.get().is_null() {
                    renamed += named(cx, ids, g, ObjectValue(gt.get()), &format!("get {k}"), false) as u32;
                }
                if !s.get().is_null() {
                    renamed += named(cx, ids, g, ObjectValue(s.get()), &format!("set {k}"), false) as u32;
                }
            }
            let enumerable = !(upper(k) && callable) && !ecma_global(k);
            // Re-read: tag/named ran script (getters) that may have changed the property.
            if own(cx, g, id, d) && (*d.ptr).configurable_() && (*d.ptr).enumerable_() != enumerable {
                (*d.ptr).set_enumerable_(enumerable);
                redefine(cx, g, id, d.handle());
            }
        });
    }
    renamed
}

/// `__sarko_conform(o[, isGlobal])`.
pub(super) unsafe extern "C" fn conform(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    // Panics must not unwind into SpiderMonkey.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let mut renamed = 0;
        if argc > 0 && args.get(0).is_object() {
            rooted!(in(cx) let o = args.get(0).to_object());
            let well_known = mozjs::jsapi::JS::GetWellKnownSymbol(cx, mozjs::jsapi::JS::SymbolCode::toStringTag);
            if let (Some(name), Some(prototype)) = (id_of(cx, "name"), id_of(cx, "prototype")) {
                let ids = Ids { name, prototype, tag: SymbolId(well_known) };
                renamed = if argc > 1 && args.get(1).is_boolean() && args.get(1).to_boolean() { global(cx, &ids, o.handle().into()) } else { name_all(cx, &ids, o.handle().into()) };
            }
        }
        args.rval().set(DoubleValue(renamed as f64));
        true
    }))
    .unwrap_or_else(|_| std::process::abort())
}

/// `__sarko_is_native(f)`: whether `f` is native code (a binding, an engine built-in, a bound
/// function or a callable proxy), i.e. what `Function.prototype.toString` prints as
/// "[native code]" at boot, without asking for the source text: conform-last's argument
/// checks skip natives, and the toString-and-regex test cost ~2 ms per document.
pub(super) unsafe extern "C" fn native(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    let _ = cx;
    // Safety: called by SpiderMonkey with a valid argument vector. A JSFunction's first fixed
    // slot holds its flags and argument count as a private uint32 (JS::shadow::Function,
    // js/public/shadow/Function.h: a NativeObject is shape, slots, elements, then the fixed
    // slots); the flags are its low 16 bits, and BASESCRIPT (1 << 5) or SELFHOSTLAZY (1 << 6)
    // mark an interpreted function (vm/FunctionFlags.h isInterpreted).
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let mut yes = false;
        if argc > 0 && args.get(0).is_object() && mozjs::jsapi::IsCallable(args.get(0).to_object()) {
            let o = args.get(0).to_object();
            yes = if mozjs::jsapi::JS_GetObjectFunction(o).is_null() {
                true
            } else {
                let flags = *(o as *const u64).add(3) as u16;
                flags & (1 << 5 | 1 << 6) == 0
            };
        }
        args.rval().set(BooleanValue(yes));
        true
    }
}
