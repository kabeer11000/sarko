//! Hook points: the native side of the platform.js hook table (tasks/bindings.md "Hook
//! points"). Every [CEReactions] member asks `needs`: does a custom element reaction or a
//! MutationObserver record depend on this very change (RealmDom `watch`: marks set by
//! platform.js on observed nodes and on elements with observed attributes)? If not, the member
//! is native end to end; if so, it calls the realm's JS hook for it, which runs the reactions
//! and records around the operation and calls the native back through `raw` (one call that
//! skips the check). `needs` may say yes too often (the hooks check exactly), never too rarely.
//!
//! Hibernation: the marks and the hook functions are RealmDom fields (tab arena, traced with
//! the reflector table), so an observed realm stays observed after a cross-process revive.

use super::dom::Dom;
use super::sm::{id_of_this, slot, unwrap_this, Applied, MArgs, ToJs, PROTO_NODE, SLOT_CTX};
use super::Id;
use crate::js_sm::SmCtx;
use mozjs::jsapi::{CallArgs, HandleObject, HandleValueArray, JSContext, MutableHandleValue, Value};
use mozjs::jsval::{BooleanValue, ObjectValue, UndefinedValue};
use mozjs::rooted;
use std::collections::{HashMap, HashSet};
use std::ptr::{null, null_mut};

/// What a hook point changes.
#[derive(Clone, Copy, PartialEq)]
pub enum Hook {
    Attr,
    /// textContent: the children, or a text node's data.
    Text,
    Insert,
    Remove,
}

// Kinds of MutationObserver records (platform.js `maskOf`); `<< DEEP`: with subtree.
const ATTRS: u8 = 1;
const CHILDREN: u8 = 2;
const DATA: u8 = 4;
const DEEP: u8 = 3;

/// The nodes reactions and records depend on, by JS id (ids are never reused: a dead node's mark
/// is only a few bytes, like its reflector cell).
#[derive(Default)]
pub struct Watch {
    /// The realm has custom element definitions.
    custom: bool,
    /// Customized built-ins without an `is` attribute exist: `has_custom` cannot see those.
    unseen: bool,
    /// MutationObserver targets -> record kinds.
    marks: HashMap<u64, u8>,
    /// Kinds observed on some target without a node id (an inert document): on every node.
    all: u8,
    /// The subtree kinds of all `marks`.
    deep: u8,
    /// One bit per marked id (`bit`): most ancestors need no map lookup.
    bloom: u64,
    /// Elements whose definition has observedAttributes.
    reactive: HashSet<u64>,
}

fn bit(id: Id) -> u64 {
    1 << (id as u64 & 63)
}

impl Watch {
    fn mark(&self, id: Id) -> u8 {
        if self.bloom & bit(id) == 0 { 0 } else { self.marks.get(&(id as u64)).copied().unwrap_or(0) }
    }

    /// Whether a record of one of `kinds` on `id` has an observer.
    fn records(&self, dom: &Dom, id: Id, kinds: u8) -> bool {
        if self.all & kinds != 0 || self.mark(id) & (kinds | kinds << DEEP) != 0 {
            return true;
        }
        let deep = self.deep & kinds << DEEP;
        deep != 0 && std::iter::successors(dom.above(id), |&p| dom.above(p)).any(|p| self.mark(p) & deep != 0)
    }
}

/// `watch(id, kinds, deep)`: the record kinds observed on node `id` now (0: none), and the
/// subtree kinds observed anywhere. A target without an id counts for every node.
pub(super) unsafe extern "C" fn watch(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = super::sm::current_ctx(cx);
        let num = |i: u32| Some(args.get(i).get()).filter(|v| v.is_number()).map(|v| v.to_number());
        if let (false, Some(kinds), Some(deep)) = (ctx.is_null(), num(1), num(2)) {
            let w = &mut (*ctx).dom.watch;
            w.deep = deep as u8;
            match num(0) {
                Some(id) if kinds > 0.0 => {
                    w.marks.insert(id as u64, kinds as u8);
                }
                Some(id) => {
                    w.marks.remove(&(id as u64));
                }
                // ponytail: stays set after a disconnect (inert documents are rarely observed).
                None => w.all |= kinds as u8 | kinds as u8 >> DEEP,
            }
            w.bloom = w.marks.keys().fold(0, |b, &id| b | bit(id as Id));
        }
        args.rval().set(UndefinedValue());
        true
    }
}

/// `reactive(id)`: the custom element `id` has observed attributes. Without an id: customized
/// built-ins that `has_custom` cannot see exist from now on.
pub(super) unsafe extern "C" fn reactive(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = super::sm::current_ctx(cx);
        let id = args.get(0).get();
        if !ctx.is_null() {
            let w = &mut (*ctx).dom.watch;
            if id.is_number() {
                w.reactive.insert(id.to_number() as u64);
            } else {
                w.unseen = true;
            }
        }
        args.rval().set(UndefinedValue());
        true
    }
}

/// `watched(id, kinds)`: whether a MutationObserver wants such records of node `id`; for
/// attributes (1) also whether its custom element reaction does.
pub(super) unsafe extern "C" fn watched(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = super::sm::current_ctx(cx);
        let (id, kinds) = (args.get(0).get(), args.get(1).get());
        // Anything unusual: yes, the caller then takes the full path.
        let yes = ctx.is_null() || (*ctx).host.is_null() || !id.is_number() || !kinds.is_int32() || {
            let (w, id, kinds) = (&(*ctx).dom.watch, id.to_number(), kinds.to_int32() as u8);
            kinds == ATTRS && w.reactive.contains(&(id as u64)) || w.records(&Dom::of((*ctx).host), id, kinds)
        };
        args.rval().set(BooleanValue(yes));
        true
    }
}

/// `observe(custom, hooks)`: whether the realm has custom element definitions; `hooks` maps hook
/// point names (HOOK_NAMES) to the JS functions natives call where `needs` says so.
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
        (*ctx).dom.watch.custom = on.is_boolean() && on.to_boolean();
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

/// Whether an attribute name starts with "on". Names are nearly always flat strings (literals);
/// another kind says yes, and the hook looks itself.
unsafe fn is_handler_name(name: Value) -> bool {
    unsafe {
        if !name.is_string() {
            return false;
        }
        let s = name.to_string();
        if mozjs::jsapi::JS_GetStringLength(s) < 3 {
            return false;
        }
        if !mozjs::jsapi::JS_StringIsLinear(s) {
            return true;
        }
        // Safety: a linear string of at least 3 units.
        let at = |i| mozjs::jsapi::glue::GetLinearStringCharAt(s as *mut mozjs::jsapi::JSLinearString, i) | 32;
        at(0) == b'o' as u16 && at(1) == b'n' as u16
    }
}

/// Hook points: does a custom element reaction or a MutationObserver record depend on this
/// change of reflector `obj`? `arg`: the node inserted or removed, or the attribute's name (an
/// `on<type>` one replaces the event handler set from script, prelude.js `dropHandler`). Runs
/// no JS.
pub unsafe fn needs(obj: HandleObject, h: Hook, arg: Value) -> bool {
    unsafe {
        let ctx = ctx_of(obj);
        let w = &(*ctx).dom.watch;
        if h == Hook::Attr && is_handler_name(arg) {
            return true;
        }
        let observers = w.all != 0 || !w.marks.is_empty();
        if !(w.custom || observers) || (*ctx).host.is_null() {
            return false;
        }
        let id = slot(obj.get(), super::sm::SLOT_ID).to_number();
        let dom = Dom::of((*ctx).host);
        let records = |id: Id, kinds: u8| observers && w.records(&dom, id, kinds);
        match h {
            Hook::Attr => w.custom && w.reactive.contains(&(id as u64)) || records(id, ATTRS),
            Hook::Text => w.custom && (w.unseen || dom.has_custom_below(id)) || records(id, CHILDREN | DATA),
            Hook::Insert | Hook::Remove => {
                // Not a node, or another document's: the hook throws or adopts.
                let Some((c, cid)) = unwrap_this(arg, PROTO_NODE) else { return true };
                if slot(c, SLOT_CTX).to_private() as *mut SmCtx != ctx {
                    return true;
                }
                let cid = id_of_this(cid);
                w.custom && (w.unseen || dom.has_custom(cid)) || records(id, CHILDREN)
                    // A subtree observer of anything follows the removed node (transient observer).
                    || h == Hook::Remove && records(id, ATTRS | DATA)
                    || h == Hook::Insert && observers && dom.above(cid).is_some_and(|p| records(p, CHILDREN))
            }
        }
    }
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

/// A hook point operation diverted to its JS hook (`needs`, or a node to adopt).
pub unsafe fn hooked(cx: *mut JSContext, obj: HandleObject, h: usize, a: &MArgs) -> Option<bool> {
    let args = HandleValueArray { length_: a.1 as usize, elements_: a.0 };
    unsafe { call_hook(cx, obj, h, &args, a.rval()) }
}

/// A hook point setter: Some(result) when its hook was needed and ran.
pub unsafe fn hooked_set(cx: *mut JSContext, obj: HandleObject, h: usize, kind: Hook, v: mozjs::jsapi::HandleValue) -> Option<bool> {
    unsafe {
        if take_raw(obj) || !needs(obj, kind, UndefinedValue()) {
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
