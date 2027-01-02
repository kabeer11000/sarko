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
//! Hook points ([CEReactions] members: custom element reactions, MutationObserver records):
//! hooks.rs. Argument and result conversions: convert.rs.
//!
//! Hibernation: classes, specs, jit infos and DOM callbacks are statics in the exe image (no
//! ASLR); reflectors, the table, the hook functions and the flags live in the tab arena;
//! slots hold an int and an arena pointer. Nothing here is process-global state.

use super::dom::Dom;
use super::Id;
use crate::js_sm::SmCtx;
use mozjs::jsapi::{
    CallArgs, HandleObject, HandleValueArray, Heap, JSClass, JSContext, JSFunctionSpec, JSJitGetterCallArgs, JSJitInfo,
    JSJitMethodCallArgs, JSNativeWrapper, JSObject, JSPropertySpec, JSString, JSTracer, JSValueType, MutableHandleValue, Value,
};
use mozjs::jsval::{BooleanValue, DoubleValue, ObjectValue, PrivateValue, UndefinedValue};
use mozjs::rooted;
use std::ffi::{c_void, CStr};
use std::ptr::{null, null_mut};

// The generated ops reach everything through this module (`rt`).
pub use super::convert::*;
pub use super::hooks::{finish_set, hooked, hooked_set, mutated, needs, take_raw, Hook};

// ---------------------------------------------------------------------------------------
// Classes and DOM callbacks

pub(super) const SLOT_ID: u32 = 0;
pub(super) const SLOT_CTX: u32 = 1;

const fn class(name: &'static CStr) -> JSClass {
    JSClass {
        name: name.as_ptr(),
        flags: mozjs::jsapi::JSCLASS_IS_DOMJSCLASS | (2 << mozjs::jsapi::JSCLASS_RESERVED_SLOTS_SHIFT),
        cOps: &CLASS_OPS.0,
        spec: null(),
        ext: null(),
        oOps: null(),
    }
}
static CLASS_OPS: Sync<mozjs::jsapi::JSClassOps> = Sync(mozjs::jsapi::JSClassOps {
    addProperty: None,
    delProperty: None,
    enumerate: None,
    newEnumerate: None,
    resolve: None,
    mayResolve: None,
    finalize: None,
    call: None,
    construct: None,
    trace: Some(group_trace),
});

unsafe extern "C" {
    /// `JS::IncrementalPreWriteBarrier(JSObject*)`: marks the object if an incremental GC is
    /// marking its zone, else does nothing.
    #[cfg_attr(windows, link_name = "?IncrementalPreWriteBarrier@JS@@YAXPEAVJSObject@@@Z")]
    #[cfg_attr(not(windows), link_name = "_ZN2JS26IncrementalPreWriteBarrierEP8JSObject")]
    fn incremental_pre_write_barrier(obj: *mut JSObject);
}

/// While a `Groups` collection runs, the reflectors of one detached tree keep each other
/// alive (top -> members, member -> top): script holding any of them reaches all of them
/// through the DOM. A no-op for every other GC.
unsafe extern "C" fn group_trace(trc: *mut JSTracer, obj: *mut JSObject) {
    use mozjs::gc::Traceable;
    unsafe {
        let v = slot(obj, SLOT_ID);
        if !v.is_number() {
            return;
        }
        // Safety: slot 1 is the realm's SmCtx (never freed); `groups` only changes outside GC.
        let dom = &(*(slot(obj, SLOT_CTX).to_private() as *const SmCtx)).dom;
        let id = v.to_number().to_bits();
        let Some(&top) = dom.groups.top.get(&id) else { return };
        if top.to_bits() != id {
            dom.cell(top).inspect(|h| h.trace(trc));
        } else {
            for &m in dom.groups.members.get(&id).into_iter().flatten() {
                dom.cell(m).inspect(|h| h.trace(trc));
            }
        }
    }
}

/// Detached trees the current collection may free as a whole.
#[derive(Default)]
struct Groups {
    /// Member id bits (the top's too) -> top.
    top: std::collections::BTreeMap<u64, Id>,
    /// Top id bits -> the other members with a reflector.
    members: std::collections::BTreeMap<u64, Vec<Id>>,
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
    pub(super) lists: [Heap<*mut JSObject>; 2],
    /// Which nodes custom element reactions or MutationObservers care about.
    pub(super) watch: super::hooks::Watch,
    /// The next hook point entered skips the check (set by `raw` for its one call).
    pub(super) raw: bool,
    /// The JS hook per hook point (generated HOOK_NAMES order; platform.js hook table).
    pub(super) hooks: [Heap<Value>; HOOKS],
    /// Nodes whose weak reflector died in a GC (`sweep`), for `take_dead` outside the GC.
    dead: std::cell::RefCell<Vec<Id>>,
    /// Filled only around `collect_garbage`'s own full GC (`group` / `ungroup`).
    groups: Groups,
    /// Interned node names (convert.rs `Name`): (local key, prefix key, kind, pinned atom).
    pub(super) names: std::cell::RefCell<Vec<(u64, u64, u8, *mut JSString)>>,
    /// Prototypes boot JS chose, by `Dom::plain_kind`: later reflectors of the kind need no
    /// script (`reflector`). Boxed: the post barriers keep the cells' addresses.
    protos: Vec<(u64, Box<Heap<*mut JSObject>>)>,
}

const HOOKS: usize = super::generated::dom::HOOK_NAMES.len();

impl RealmDom {
    /// The reflector of `id`, unless its slot was reused by a newer node (other version).
    /// Not for code a GC calls (`trace`, `sweep`, `weak`): the read barrier asserts there; use `cell`.
    fn get(&self, id: Id) -> *mut JSObject {
        let idx = (id as u64 & 0xffff_ffff) as usize;
        let (c, i) = (idx / CHUNK, idx % CHUNK);
        let o = self.chunks.get(c).and_then(|c| c.as_ref()).map_or(null_mut(), |c| c[i].get());
        if o.is_null() || unsafe { slot(o, SLOT_ID) }.to_number() != id {
            return null_mut();
        }
        // The table may be the only (weak) path to this object: between two slices of an
        // incremental GC, mark it before script gets hold of it (read barrier).
        // Safety: a live reflector (not yet swept: `sweep` clears dead cells).
        unsafe { incremental_pre_write_barrier(o) };
        o
    }

    /// The table cell of `id`, if it holds that node's reflector.
    fn cell(&self, id: Id) -> Option<&Heap<*mut JSObject>> {
        let idx = (id as u64 & 0xffff_ffff) as usize;
        let h = &self.chunks.get(idx / CHUNK)?.as_ref()?[idx % CHUNK];
        (!h.get().is_null() && unsafe { slot(h.get(), SLOT_ID) }.to_number() == id).then_some(h)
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
            for (_, h) in &self.protos {
                h.trace(trc);
            }
            for h in &self.hooks {
                h.trace(trc);
            }
            for l in &self.lists {
                if !l.get().is_null() {
                    l.trace(trc);
                }
            }
            for c in self.chunks.iter().flatten() {
                for h in c.iter() {
                    let o = h.get();
                    if !o.is_null() && slot(o, SLOT_ID).is_number() {
                        let id = slot(o, SLOT_ID).to_number();
                        if !self.groups.top.contains_key(&id.to_bits()) && !self.weak(host, id) {
                            h.trace(trc);
                        }
                    }
                }
            }
        }
    }

    /// The realm's weak-pointer callback (js_sm weak_ctx), during and after every GC: update
    /// the cells (moved or dead) and remember the weak nodes of dead ones. Every cell is
    /// updated, not only the weak ones: script runs between the slices of an incremental GC, so
    /// a node weak when `trace` ran may not be weak now, and its dead cell must still go.
    pub unsafe fn sweep(&self, trc: *mut JSTracer, host: *mut c_void) {
        unsafe {
            for c in self.chunks.iter().flatten() {
                for h in c.iter() {
                    let o = h.get();
                    if o.is_null() {
                        continue;
                    }
                    let v = slot(o, SLOT_ID);
                    // A cell that no longer holds a reflector (seen once in a release log, cause
                    // unknown) is dropped: a panic here aborts the browser with every tab.
                    if !v.is_number() {
                        log::error!(target: "js", "stale reflector cell dropped");
                        h.set(null_mut());
                        continue;
                    }
                    let id = v.to_number();
                    let weak = self.groups.top.contains_key(&id.to_bits()) || self.weak(host, id);
                    if !mozjs::jsapi::JS_UpdateWeakPointerAfterGC(trc, h as *const Heap<*mut JSObject> as *mut _) && weak {
                        self.dead.borrow_mut().push(id);
                    }
                }
            }
        }
    }

    /// Whether node `id` has a reflector: script may hold it.
    pub fn has(&self, id: Id) -> bool {
        self.cell(id).is_some()
    }

    /// Empty every cell but the document's (id 0).
    pub fn forget_nodes(&mut self) {
        for (i, h) in self.chunks.iter().flatten().flat_map(|c| c.iter()).enumerate() {
            if i != 0 {
                h.set(null_mut());
            }
        }
    }

    /// Nodes whose reflector died since the last call (unreachable from script for good).
    pub fn take_dead(&self) -> Vec<Id> {
        std::mem::take(&mut *self.dead.borrow_mut())
    }
}

impl RealmDom {
    /// Whether the reflector of node `id` is weak in any GC: a node with no parent which script
    /// can reach only through that reflector. Once it dies the node is garbage and is dropped
    /// with its subtree (web::reap). Two kinds: a childless `<canvas>` (its bitmap is freed
    /// too), and an inert subtree (`inert`) with no other reflector. A page replacing rows it
    /// built with createElement otherwise filled its 4 GiB slot. Trees with more reflectors are
    /// only weak in the collections `group` prepares.
    unsafe fn weak(&self, host: *mut c_void, id: Id) -> bool {
        if host.is_null() || id <= 0.0 {
            return false;
        }
        // Safety: a live host is the Root of the realm's tab (js_sm::SmCtx), read-only here.
        let root = unsafe { &*(host as *const crate::engine::Root) };
        let top = blitz_dom::NodeId::from_u64(id as u64);
        let Some(n) = root.doc.get_node(top).filter(|n| n.parent.is_none() && top != root.doc.root_node().id) else { return false };
        if n.children.is_empty() && n.element_data().is_some_and(|e| &*e.name.local == "canvas") {
            return true;
        }
        // `k as f64` is the id as script holds it (jsdom to_js).
        inert(root, top, |x| x == top || self.cell(crate::jsdom::to_js(x)).is_none()) == Some(false)
    }

    /// Before a full GC: group the reflectors of each inert detached tree, so that the tree is
    /// freed when script holds none of them. Returns the trees (top, members) with an image
    /// that may still load: the caller keeps those (`keep`) that have listeners.
    /// ponytail: a tree whose top has no reflector is kept; so are images and media with
    /// listeners, custom elements, shadow trees, frames, scripts and fragments.
    pub unsafe fn group(&mut self, host: *mut c_void) -> Vec<(Id, Vec<Id>)> {
        self.groups = Groups::default();
        let mut loading = Vec::new();
        if host.is_null() {
            return loading;
        }
        // Safety: as in `weak`.
        let root = unsafe { &*(host as *const crate::engine::Root) };
        let doc = &root.doc;
        let mut trees = std::collections::BTreeMap::<u64, Vec<Id>>::new();
        for h in self.chunks.iter().flatten().flat_map(|c| c.iter()) {
            let o = h.get();
            if o.is_null() {
                continue;
            }
            // Safety: a non-null cell holds a reflector (else `sweep` logs and drops it).
            let v = unsafe { slot(o, SLOT_ID) };
            if !v.is_number() || v.to_number() <= 0.0 {
                continue;
            }
            let mut x = blitz_dom::NodeId::from_u64(v.to_number() as u64);
            while let Some(p) = doc.get_node(x).and_then(|n| n.parent) {
                x = p;
            }
            if x != doc.root_node().id && doc.get_node(x).is_some() {
                trees.entry(x.as_u64()).or_default().push(v.to_number());
            }
        }
        for (top, mut members) in trees {
            let id = crate::jsdom::to_js(blitz_dom::NodeId::from_u64(top));
            let Some(at) = members.iter().position(|&m| m == id) else { continue };
            members.swap_remove(at);
            let Some(may_load) = inert(root, blitz_dom::NodeId::from_u64(top), |_| true) else { continue };
            self.groups.top.insert(id.to_bits(), id);
            self.groups.top.extend(members.iter().map(|m| (m.to_bits(), id)));
            if may_load {
                loading.push((id, members.clone()));
            }
            self.groups.members.insert(id.to_bits(), members);
        }
        loading
    }

    /// Take the tree of `top` out of this collection.
    pub fn keep(&mut self, top: Id) {
        self.groups.top.remove(&top.to_bits());
        for m in self.groups.members.remove(&top.to_bits()).unwrap_or_default() {
            self.groups.top.remove(&m.to_bits());
        }
    }

    /// After the GC: back to the rules of `weak`.
    pub fn ungroup(&mut self) {
        self.groups = Groups::default();
    }
}

/// Whether the detached subtree of `top` can be freed once script holds no reflector in it:
/// only elements that do nothing by themselves, no shadow tree, no live range boundary, and
/// `free(node)` for each node. Some(true): it holds an image whose load could still be heard
/// (it has a source and no `on*` attribute; listeners are the caller's to check).
fn inert(root: &crate::engine::Root, top: blitz_dom::NodeId, free: impl Fn(blitz_dom::NodeId) -> bool) -> Option<bool> {
    let (doc, sh) = (&root.doc, &root.js.shadow);
    let ranges = &root.js.editing.ranges;
    let (mut may_load, mut handlers) = (false, false);
    let mut stack = vec![top];
    while let Some(x) = stack.pop() {
        let k = x.as_u64();
        if sh.roots.contains_key(&k) || sh.hosts.contains_key(&k) || sh.lparent.contains_key(&k) || sh.manual_of.contains_key(&k) {
            return None;
        }
        // Range boundaries are node ids: script reaches the node through the Range.
        if ranges.live > 0 && ranges.slots.iter().flatten().any(|r| r.start.node == x || r.end.node == x) {
            return None;
        }
        let n = doc.get_node(x)?;
        match &n.data {
            blitz_dom::node::NodeData::Text(_) | blitz_dom::node::NodeData::Comment { .. } => {}
            blitz_dom::node::NodeData::Element(e) => {
                let has = |name: &str| e.attrs().iter().any(|a| &*a.name.local == name);
                handlers |= e.attrs().iter().any(|a| a.name.local.starts_with("on"));
                match &*e.name.local {
                    "img" | "input" => may_load |= has("src") || has("srcset"),
                    "div" | "span" | "p" | "a" | "b" | "i" | "em" | "strong" | "small" | "br" | "ul" | "ol" | "li"
                    | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "caption" | "col" | "colgroup"
                    | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "section" | "article" | "header" | "footer" | "nav"
                    | "main" | "aside" | "label" | "time" | "code" | "pre" | "blockquote" | "figure" | "figcaption"
                    | "dl" | "dt" | "dd" | "hr" | "sup" | "sub" | "abbr" | "mark" | "button" | "form" | "fieldset"
                    | "legend" | "select" | "option" | "optgroup" | "textarea" | "datalist"
                    | "svg" | "g" | "path" | "circle" | "ellipse" | "rect" | "line" | "polyline" | "polygon" | "defs" | "title" => {}
                    _ => return None,
                }
            }
            _ => return None,
        }
        if !free(x) {
            return None;
        }
        stack.extend(n.children.iter().copied());
    }
    (!(may_load && handlers)).then_some(may_load)
}

/// The SmCtx of the realm the code runs in.
pub(super) unsafe fn current_ctx(cx: *mut JSContext) -> *mut SmCtx {
    unsafe { mozjs::jsapi::JS::GetRealmPrivate(mozjs::jsapi::JS::GetCurrentRealmOrNull(cx)) as *mut SmCtx }
}

/// Reserved slot `i` of a reflector, read inline: our classes have 2 reserved slots, which
/// SpiderMonkey keeps as fixed slots right after the NativeObject header (shape, slots,
/// elements). Only for objects of NODE_CLASS / ELEMENT_CLASS.
pub(super) unsafe fn slot(obj: *mut JSObject, i: u32) -> Value {
    unsafe { *(obj as *const u8).add(3 * std::mem::size_of::<usize>()).cast::<Value>().add(i as usize) }
}

/// The specialized `this` Ion passes: slot 0's raw bits (a Double: the node id).
pub(super) fn id_of_this(this: *mut c_void) -> Id {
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

/// The reflector for node `id` of `ctx`'s realm: cached, else made with the prototype boot JS
/// chose for an earlier node of its kind, else built by boot JS (`wrap`).
pub(super) unsafe fn reflector(cx: *mut JSContext, ctx: *mut SmCtx, id: Id, out: MutableHandleValue) -> bool {
    unsafe {
        let o = (*ctx).dom.get(id);
        if !o.is_null() {
            out.set(ObjectValue(o));
            return true;
        }
        // jQuery asks for every element of each list it draws: 2 us a call into script each.
        let host = (*ctx).host;
        if let Some(kind) = (!host.is_null()).then(|| Dom::of(host).plain_kind(id)).flatten() {
            if let Some((_, proto)) = (*ctx).dom.protos.iter().find(|p| p.0 == kind) {
                rooted!(in(cx) let proto = proto.get());
                let _realm = mozjs::jsapi::JSAutoRealm::new(cx, proto.get()); // as the call below
                let o = new_reflector(cx, ctx, id, kind != TEXT_KIND, proto.handle().into());
                out.set(if o.is_null() { UndefinedValue() } else { ObjectValue(o) });
                return !o.is_null();
            }
        }
        rooted!(in(cx) let f = (*ctx).dom.make.get());
        rooted!(in(cx) let args = mozjs::gc::ValueArray::new([DoubleValue(id)]));
        rooted!(in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx));
        mozjs::jsapi::JS_CallFunctionValue(cx, global.handle().into(), f.handle().into(), &HandleValueArray::from(&args), out)
    }
}

// ---------------------------------------------------------------------------------------
// The `__sarko_b` natives used by boot JS (prelude.js, platform.js)

/// `Dom::plain_kind` of text nodes (no tag's: as atom data it is the empty name).
pub(super) const TEXT_KIND: u64 = 1;

/// A new object of our classes for node `id`, entered in the table; null if out of memory.
unsafe fn new_reflector(cx: *mut JSContext, ctx: *mut SmCtx, id: Id, element: bool, proto: HandleObject) -> *mut JSObject {
    unsafe {
        let o = mozjs::jsapi::JS_NewObjectWithGivenProto(cx, if element { &ELEMENT_CLASS } else { &NODE_CLASS }, proto);
        if !o.is_null() {
            mozjs::jsapi::JS_SetReservedSlot(o, SLOT_ID, &DoubleValue(id));
            mozjs::jsapi::JS_SetReservedSlot(o, SLOT_CTX, &PrivateValue(ctx as *const c_void));
            (*ctx).dom.set(id, o);
        }
        o
    }
}

/// `reflect(id, proto, settled)`: a new reflector of `id` in the current realm. `settled`: boot
/// is over and `proto` is that of every plain node of this kind (`Dom::plain_kind`).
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
        let o = new_reflector(cx, ctx, id, element, proto.handle().into());
        if o.is_null() {
            return false;
        }
        if (*args.get(2).ptr).is_boolean() && (*args.get(2).ptr).to_boolean() {
            let protos = &mut (*ctx).dom.protos;
            if let Some(kind) = Dom::of((*ctx).host).plain_kind(id).filter(|k| protos.iter().all(|p| p.0 != *k)) {
                let cell = Box::new(Heap::<*mut JSObject>::default());
                cell.set(proto.get());
                protos.push((kind, cell));
            }
        }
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

/// `hasCustom(id)`: whether the subtree of node `id` (itself included) holds a custom element
/// candidate, so platform.js can skip the reaction walks for plain insertions.
unsafe extern "C" fn has_custom(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = current_ctx(cx);
        let id = args.get(0).get();
        let found = !ctx.is_null() && !(*ctx).host.is_null() && id.is_number() && Dom::of((*ctx).host).has_custom(id.to_number());
        args.rval().set(BooleanValue(found));
        true
    }
}

/// `hasCustomBelow(id)`: the same for the logical children of node `id`.
unsafe extern "C" fn has_custom_below(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = current_ctx(cx);
        let id = args.get(0).get();
        let found = !ctx.is_null() && !(*ctx).host.is_null() && id.is_number() && Dom::of((*ctx).host).has_custom_below(id.to_number());
        args.rval().set(BooleanValue(found));
        true
    }
}

/// `path(id)`: the event path of node `id` as an Array of reflectors (the node, then its
/// ancestors), or null when shadow roots exist (webstd/shadow.js builds the retargeted path).
/// One crossing per dispatch instead of an id list plus a wrapper lookup per node.
unsafe extern "C" fn path(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let ctx = current_ctx(cx);
        let id = args.get(0).get();
        if ctx.is_null() || (*ctx).host.is_null() || !id.is_number() {
            args.rval().set(mozjs::jsval::NullValue());
            return true;
        }
        // Ids first (no JS runs while the tree is borrowed), then the reflectors.
        // ponytail: paths deeper than 256 take the JS path (null).
        let mut ids = [0f64; 256];
        let mut n = 0usize;
        let walked = Dom::of((*ctx).host).path(id.to_number(), |x| {
            if n == ids.len() {
                return false;
            }
            ids[n] = x;
            n += 1;
            true
        });
        if walked.is_none() || n == ids.len() {
            args.rval().set(mozjs::jsval::NullValue());
            return true;
        }
        rooted!(in(cx) let arr = mozjs::jsapi::NewArrayObject(cx, &HandleValueArray { length_: 0, elements_: null() }));
        if arr.get().is_null() {
            return false;
        }
        rooted!(in(cx) let mut v = UndefinedValue());
        for (i, &x) in ids[..n].iter().enumerate() {
            if !reflector(cx, ctx, x, v.handle_mut().into()) || !mozjs::jsapi::JS_SetElement(cx, arr.handle().into(), i as u32, v.handle().into()) {
                return false;
            }
        }
        args.rval().set(ObjectValue(arr.get()));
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
        let natives: [(&CStr, N, u32); 14] = [
            (c"path", path, 1),
            (c"tokens", super::tokens::native, 4),
            (c"hasCustom", has_custom, 1),
            (c"hasCustomBelow", has_custom_below, 1),
            (c"reflect", reflect, 3),
            (c"cached", cached, 1),
            (c"setMake", set_make, 1),
            (c"install", install, 0),
            (c"setListProtos", set_list_protos, 2),
            (c"observe", super::hooks::observe, 2),
            (c"watch", super::hooks::watch, 3),
            (c"reactive", super::hooks::reactive, 1),
            (c"watched", super::hooks::watched, 2),
            (c"raw", super::hooks::raw, 2),
        ];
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
pub type SetterOp = unsafe extern "C" fn(*mut JSContext, HandleObject, *mut c_void, mozjs::jsapi::JSJitSetterCallArgs) -> bool;
/// Setters write DOM state and may run JS (hooks, conversions).
pub const fn setter_info(f: SetterOp, proto: u16, depth: u16) -> JSJitInfo {
    info(mozjs::jsapi::JSJitInfo__bindgen_ty_1 { setter: Some(f) }, 1, proto, depth, Kind::Effectful)
}

const fn accessor(op: mozjs::jsapi::JSNative, info: *const JSJitInfo) -> mozjs::jsapi::JSPropertySpec_Accessor {
    mozjs::jsapi::JSPropertySpec_Accessor { native: JSNativeWrapper { op, info } }
}

/// A readonly WebIDL attribute (configurable).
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
/// A writable WebIDL attribute (configurable).
pub const fn prop_rw(name: &'static CStr, get: &'static JSJitInfo, set: &'static JSJitInfo, enumerable: bool) -> JSPropertySpec {
    JSPropertySpec {
        name: mozjs::jsapi::JSPropertySpec_Name { string_: name.as_ptr() },
        attributes_: if enumerable { mozjs::jsapi::JSPROP_ENUMERATE } else { 0 },
        kind_: mozjs::jsapi::JSPropertySpec_Kind::NativeAccessor,
        u: mozjs::jsapi::JSPropertySpec_AccessorsOrValue {
            accessors: mozjs::jsapi::JSPropertySpec_AccessorsOrValue_Accessors {
                getter: accessor(Some(generic_getter), get),
                setter: accessor(Some(generic_setter), set),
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

// `__sarko_id`: the node id for boot JS (not enumerable; undefined on anything but a reflector).
unsafe extern "C" fn get_id(_cx: *mut JSContext, _obj: HandleObject, this: *mut c_void, args: JSJitGetterCallArgs) -> bool {
    args.rval().set(DoubleValue(id_of_this(this)));
    true
}
static ID_INFO: JSJitInfo = getter_info(get_id, PROTO_NODE, 0, Kind::Pure(JSValueType::JSVAL_TYPE_DOUBLE));
static ID_PROPS: Table<[JSPropertySpec; 2]> = Table([prop(c"__sarko_id", &ID_INFO, false), PROP_END]);

// ---------------------------------------------------------------------------------------
// Generic natives (interpreter, baseline, and calls Ion cannot specialize)

/// `this` as a reflector implementing `proto`: (object, specialized this). WebIDL brand
/// checks are about the interface, not the realm: a cross-compartment wrapper of a reflector
/// (another frame's node) is unwrapped.
pub(super) unsafe fn unwrap_this(thisv: Value, proto: u16) -> Option<(*mut JSObject, *mut c_void)> {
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

unsafe extern "C" fn generic_setter(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let info = jitinfo(&args);
        let Some((o, this)) = unwrap_this(args.thisv().get(), info.__bindgen_anon_2.protoID) else { return throw_type(cx, "Illegal invocation") };
        if argc == 0 {
            return throw_type(cx, "Failed to set the property: 1 argument required, but only 0 present.");
        }
        rooted!(in(cx) let o = o);
        let ok = in_realm_of(cx, &args, o.get(), || mozjs::glue::CallJitSetterOp(info, cx, o.handle().into(), this, argc, vp));
        args.rval().set(UndefinedValue());
        ok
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
pub struct MArgs(pub(super) *mut Value, pub(super) u32);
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
