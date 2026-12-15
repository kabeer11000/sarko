//! WebIDL conversions for the generated ops (tasks/bindings.md): arguments (arity, DOMString,
//! Node, Node?) and results (`ToJs`: primitives, strings, nodes, NodeList/HTMLCollection
//! snapshots, DOMException for `[Throws]`).

use super::sm::{current_ctx, id_of_this, reflector, slot, unwrap_this, MArgs, PROTO_NODE, SLOT_CTX};
use super::Id;
use crate::js_sm::SmCtx;
use mozjs::jsapi::{HandleValueArray, JSContext, JSObject, JSString, MutableHandleValue, Value};
use mozjs::jsval::{BooleanValue, DoubleValue, Int32Value, NullValue, ObjectValue, StringValue, UndefinedValue};
use mozjs::rooted;
use std::ffi::CStr;
use std::ptr::{null, null_mut};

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

/// The id node arguments of another document get (another realm's reflector).
pub const FOREIGN: Id = -1.0;

/// WebIDL `Node` conversion: None (TypeError thrown) for anything but a node.
pub unsafe fn node_arg_req(cx: *mut JSContext, v: Value, member: &str, iface: &str) -> Option<Id> {
    if v.is_null_or_undefined() {
        unsafe { throw_type(cx, &format!("Failed to execute '{member}' on '{iface}': parameter 1 is not of type 'Node'.")) };
        return None;
    }
    unsafe { node_arg(cx, v, member, iface) }.map(|n| n.unwrap_or(FOREIGN))
}

/// WebIDL `Node?` conversion: Some(None) for null or undefined, None (TypeError thrown) for a
/// non-node.
pub unsafe fn node_arg(cx: *mut JSContext, v: Value, member: &str, iface: &str) -> Option<Option<Id>> {
    if v.is_null_or_undefined() {
        return Some(None);
    }
    match unsafe { unwrap_this(v, PROTO_NODE) } {
        // A node of another document (another realm's reflector) is never in this one.
        Some((o, _)) if unsafe { slot(o, SLOT_CTX).to_private() } as *mut SmCtx != unsafe { current_ctx(cx) } => Some(Some(FOREIGN)),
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
/// `Node` (non-null): the node's reflector.
impl ToJs for Id {
    unsafe fn to_js(self, cx: *mut JSContext, ctx: *mut SmCtx, rval: MutableHandleValue) -> bool {
        unsafe { reflector(cx, ctx, self, rval) }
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
