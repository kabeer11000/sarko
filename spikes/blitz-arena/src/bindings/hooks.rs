//! Hook points: the native side of the platform.js hook table (tasks/bindings.md "Hook
//! points"). Every [CEReactions] member checks its realm's `observed` flag (RealmDom, set
//! through `observe` when the realm gets its first custom element definition or
//! MutationObserver registration, cleared when the last observer disconnects and no
//! definition exists). While it is clear the member is native end to end; while it is set the
//! member calls the realm's JS hook for it, which runs the reactions and records around the
//! operation and calls the native back through `raw` (one call that skips the check).
//! platform.js also swaps the prototype members themselves, so the check matters for
//! references taken before a swap (media.js, page code).
//!
//! Hibernation: the flags and the hook functions are RealmDom fields (tab arena, traced with
//! the reflector table), so an observed realm stays observed after a cross-process revive.

use super::sm::{slot, unwrap_this, Applied, MArgs, ToJs, PROTO_NODE, SLOT_CTX};
use crate::js_sm::SmCtx;
use mozjs::jsapi::{CallArgs, HandleObject, HandleValueArray, JSContext, MutableHandleValue, Value};
use mozjs::jsval::{ObjectValue, UndefinedValue};
use mozjs::rooted;
use std::ptr::{null, null_mut};

/// `observe(on, hooks)`: set the realm's observed flag; `hooks` (optional) maps hook point
/// names (HOOK_NAMES) to the JS functions natives call while it is set.
pub(super) unsafe extern "C" fn observe(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = super::sm::current_ctx(cx);
        if ctx.is_null() {
            return super::convert::throw_type(cx, "observe: no realm");
        }
        let table = args.get(1).get();
        if table.is_object() {
            rooted!(in(cx) let t = table.to_object());
            for (i, name) in super::generated::dom::HOOK_NAMES.iter().enumerate() {
                rooted!(in(cx) let mut f = UndefinedValue());
                if !mozjs::jsapi::JS_GetProperty(cx, t.handle().into(), name.as_ptr(), f.handle_mut().into()) {
                    return false;
                }
                (*ctx).dom.hooks[i].set(f.get());
            }
        }
        let on = args.get(0).get();
        (*ctx).dom.observed = on.is_boolean() && on.to_boolean();
        args.rval().set(UndefinedValue());
        true
    }
}

/// `raw(f, thisv, ...args)`: call `f` (a hook point's native) without the hook check, from the
/// JS hook that wraps it. The flag is set on `thisv`'s realm, taken by the native on entry
/// (before any argument conversion can run JS) and cleared after the call in any case.
pub(super) unsafe extern "C" fn raw(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let target = match unwrap_this(args.get(1).get(), PROTO_NODE) {
            Some((o, _)) => slot(o, SLOT_CTX).to_private() as *mut SmCtx,
            None => null_mut(),
        };
        if !target.is_null() {
            (*target).dom.raw = true;
        }
        let n = argc.saturating_sub(2) as usize;
        let rest = HandleValueArray { length_: n, elements_: if n > 0 { args.argv_.add(2) } else { null() } };
        rooted!(in(cx) let f = args.get(0).get());
        rooted!(in(cx) let thisv = args.get(1).get());
        let ok = mozjs::jsapi::Call(cx, thisv.handle().into(), f.handle().into(), &rest, args.rval());
        if !target.is_null() {
            (*target).dom.raw = false;
        }
        ok
    }
}

/// The realm's SmCtx behind a reflector.
unsafe fn ctx_of(obj: HandleObject) -> *mut SmCtx {
    unsafe { slot(obj.get(), SLOT_CTX).to_private() as *mut SmCtx }
}

/// Hook points: does the realm of reflector `obj` have custom elements or MutationObservers?
pub unsafe fn observed(obj: HandleObject) -> bool {
    unsafe { (*ctx_of(obj)).dom.observed }
}

/// Hook points: take the realm's `raw` flag (this call comes from the JS hook itself).
pub unsafe fn take_raw(obj: HandleObject) -> bool {
    unsafe { std::mem::take(&mut (*ctx_of(obj)).dom.raw) }
}

/// Call hook `h` of `obj`'s realm with `this` = obj and the call's arguments; None when the
/// realm has no hook for it (the native goes on itself).
unsafe fn call_hook(cx: *mut JSContext, obj: HandleObject, h: usize, args: &HandleValueArray, rval: MutableHandleValue) -> Option<bool> {
    unsafe {
        rooted!(in(cx) let f = (*ctx_of(obj)).dom.hooks[h].get());
        if !f.get().is_object() {
            return None;
        }
        rooted!(in(cx) let thisv = ObjectValue(obj.get()));
        Some(mozjs::jsapi::Call(cx, thisv.handle().into(), f.handle().into(), args, rval))
    }
}

/// A hook point operation diverted to its JS hook (observed realm, or a node to adopt).
pub unsafe fn hooked(cx: *mut JSContext, obj: HandleObject, h: usize, a: &MArgs) -> Option<bool> {
    let args = HandleValueArray { length_: a.1 as usize, elements_: a.0 };
    unsafe { call_hook(cx, obj, h, &args, a.rval()) }
}

/// A hook point setter: Some(result) when the realm is observed and its hook ran.
pub unsafe fn hooked_set(cx: *mut JSContext, obj: HandleObject, h: usize, v: mozjs::jsapi::HandleValue) -> Option<bool> {
    unsafe {
        if take_raw(obj) || !observed(obj) {
            return None;
        }
        rooted!(in(cx) let mut out = UndefinedValue());
        call_hook(cx, obj, h, &HandleValueArray::from(v), out.handle_mut().into())
    }
}

/// After a native DOM mutation: what jsdom.rs runs after every op (slotchange signals).
pub unsafe fn mutated(obj: HandleObject) {
    unsafe {
        let host = (*ctx_of(obj)).host;
        if !host.is_null() {
            crate::shadow::after_op(host as *mut crate::engine::Root);
            crate::jsdom::flush_kids(host as *mut crate::engine::Root); // live child lists
        }
    }
}

/// A setter's result: nothing, or the exception it threw.
pub unsafe fn finish_set<R: ToJs>(cx: *mut JSContext, obj: HandleObject, r: Applied<R>) -> bool {
    unsafe {
        mutated(obj);
        rooted!(in(cx) let mut out = UndefinedValue());
        super::sm::finish(cx, r, out.handle_mut().into())
    }
}
