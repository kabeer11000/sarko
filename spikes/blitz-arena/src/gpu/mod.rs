//! WebGPU on wgpu (tasks/gpu-apis.md). JS side: boot.js (navigator.gpu, getContext('webgpu'),
//! constants) and the lazily evaluated webgpu.js (the API classes); native ops 960..=1099.
//!
//! State split (hibernation invariant 4):
//! - Per tab, in the arena (`GpuState`, arena user word 5): the *description* of every GPU
//!   object the page created (the creating op and its JSON descriptor, by id), and, between a
//!   freeze and the first use after revive, the contents of buffers and textures.
//! - Outside every arena (table.rs): the wgpu device, queue and objects, keyed by slot. A table
//!   is valid for one `epoch`; the arena state records the epoch it was built for. At freeze the
//!   table is read back and dropped (GPU memory freed); the first GPU op after a revive, in
//!   this or another process, finds no table for the state's epoch and rebuilds it by replaying
//!   the descriptions and uploading the saved contents. Revive itself does no GPU work.
//!
//! Every wgpu call runs in `arena::outside` (wgpu allocates, caches and may start threads).

mod bitmap;
mod cmd;
mod compose;
mod desc;
mod device;
mod iface;
pub mod gl;
mod readback;
pub mod selftest;
mod table;
pub use compose::{image, is_stand_in, mirror_blob, node_of, retire, sync_overrides};
pub use device::{poll_shared, share};

use crate::arena;
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use blitz_dom::node::{ImageData as DomImage, RasterImageData, SpecialElementData};
use blitz_dom::NodeId;
use std::collections::HashMap;
use std::sync::Arc;
use vello::peniko::Blob;

/// Arena user word holding `*mut GpuState` (CLAUDE.md "Shared registries").
const WORD: usize = 5;

/// Native op table (one source of truth, handed to boot.js / webgpu.js as `OP`).
pub const OPS: &[(&str, i32)] = &[
    ("module", 960),
    ("adapter", 961),
    ("device", 962),
    // 963 retired (deviceInfo: device.features/limits are what was requested, webgpu.js).
    ("buffer", 964),
    ("texture", 965),
    ("view", 966),
    ("sampler", 967),
    ("bindGroupLayout", 968),
    ("pipelineLayout", 969),
    ("bindGroup", 970),
    ("shader", 971),
    ("computePipeline", 972),
    ("renderPipeline", 973),
    ("getBindGroupLayout", 974),
    ("compilationInfo", 975),
    ("mapAsync", 976),
    ("getMapped", 977),
    ("writeMapped", 978),
    ("unmap", 979),
    ("destroy", 980),
    ("finish", 981),
    ("submit", 982),
    ("writeBuffer", 983),
    ("writeTexture", 984),
    ("pushScope", 985),
    ("popScope", 986),
    ("errors", 987),
    ("workDone", 988),
    ("canvasTexture", 989),
    ("present", 990),
    ("copyExternal", 991),
    ("querySet", 992),
    // Validation done by webgpu.js or iface.rs, reported into the device error scopes.
    ("validate", 997),
    ("deviceDestroy", 993),
    ("decodeImage", 994),
    ("release", 995),
    ("stats", 996),
    // WebGL (gl/mod.rs).
    ("glModule", 1000),
    ("glNames", 1001),
    ("glContext", 1002),
    ("gl", 1003),
    ("glPresent", 1004),
    ("glBatch", 1005),
];

/// Ops that create an object from (parent id, JSON descriptor) and are replayed on rebuild.
fn creates(op: i32) -> bool {
    matches!(op, 962 | 964..=974 | 992)
}

/// Creating ops whose result depends only on the descriptor: an identical call returns the
/// existing object (one more reference). Pages recreate bind groups and views every frame;
/// this keeps one object per distinct descriptor between garbage collections.
fn dedupes(op: i32) -> bool {
    matches!(op, 966..=974)
}

/// One creating call, replayed on rebuild.
pub(crate) struct Entry {
    pub id: u32,
    pub op: i32,
    pub parent: u32,
    pub json: String,
    /// buffer/texture destroy(): recreated destroyed, so dependants stay valid objects.
    pub destroyed: bool,
    /// Every wrapper was garbage collected (FinalizationRegistry, op 995). The object (and its
    /// contents) stay while a live entry may use it, e.g. a buffer only a bind group names;
    /// `compact` drops the rest from the log and the table.
    pub released: bool,
    /// Dedupe key (see `dedupes`).
    key: u64,
}

/// Contents read back at freeze (buffers: bytes; textures: every mip of every layer, tightly
/// packed). `mapped`: the buffer was mapped by the page, restore it mapped.
pub(crate) struct Saved {
    pub id: u32,
    pub data: Vec<u8>,
    pub mapped: bool,
}

/// Per-tab GPU state, allocated in the tab arena.
pub struct GpuState {
    /// The table generation this state is live in; 0 after a freeze.
    pub(crate) epoch: u64,
    next_id: u32,
    pub(crate) log: Vec<Entry>,
    dedupe: HashMap<u64, u32>,
    pub(crate) saved: Vec<Saved>,
    /// Live JS wrappers per id (dedupe hands one id to several wrappers).
    refs: HashMap<u32, u32>,
    released: usize,
    /// Canvases presented through the compositor (compose.rs): node -> (device, texture,
    /// alpha mode) for the readback at freeze, and the element image's shared bytes.
    gpu_canvases: HashMap<u64, (u32, u32, String)>,
    canvas_px: HashMap<u64, Arc<Vec<u8>>>,
    /// WebGL contexts (gl/mod.rs).
    gl: gl::Contexts,
}

fn peek<'a>(p: *mut Root) -> Option<&'a mut GpuState> {
    let slot = arena::slot_of(p as usize)?;
    let cell = *arena::user_word(slot, WORD);
    // SAFETY: the word is zero in a fresh arena and only ever set by `state` to a GpuState
    // allocated in this arena; it is saved and revived with the arena.
    (cell != 0).then(|| unsafe { &mut *(cell as *mut GpuState) })
}

fn state<'a>(p: *mut Root, slot: usize) -> &'a mut GpuState {
    if let Some(s) = peek(p) {
        return s;
    }
    let s = arena::with_slot(slot, || Box::into_raw(Box::new(GpuState { epoch: 0, next_id: 1, log: Vec::new(), dedupe: HashMap::new(), saved: Vec::new(), refs: HashMap::new(), released: 0, gpu_canvases: HashMap::new(), canvas_px: HashMap::new(), gl: Default::default() })));
    *arena::user_word(slot, WORD) = s as usize;
    // SAFETY: just allocated, lives as long as the arena.
    unsafe { &mut *s }
}

// ---------------------------------------------------------------------------------------
// Hooks (jsdom.rs, web/mod.rs; listed in tasks/gpu-apis.md).

/// jsdom::ensure_ctx, with the other captures: keep the native dispatcher for boot.js.
pub fn capture(ctx: *mut js::Context) {
    js::eval(ctx, "globalThis.__sarko_gpu_native = globalThis.__n;", "sarko:gpu-boot");
}

fn ops_js() -> String {
    let ops: Vec<String> = OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    format!("{{{}}}", ops.join(","))
}

/// jsdom::ensure_ctx, after web::install (wraps HTMLCanvasElement.getContext).
pub fn install(ctx: *mut js::Context) {
    let src = format!("(function (N, OP) {{\n{}\n}})(globalThis.__sarko_gpu_native, {});\ndelete globalThis.__sarko_gpu_native;", boot_js!("gpu/boot.js"), ops_js());
    js::eval(ctx, &src, "sarko:gpu");
}

/// html::attr_changed: a canvas may have a new size.
pub(crate) fn size_changed(p: *mut Root) {
    if let Some(st) = peek(p) {
        st.gl.size_changed();
    }
}

/// web::on_freeze (App::sleep, bfcache): read GPU contents back into the arena and drop the
/// tab's GPU objects. Quiescent point: no page code on the stack.
pub fn on_freeze(p: *mut Root) {
    let Some(st) = peek(p) else { return };
    let Some(slot) = arena::slot_of(p as usize) else { return };
    compact(slot, st);
    // Canvases on the compositor: their pixels into the arena once (shown after a revive).
    for (node, (dev, tex, alpha)) in std::mem::take(&mut st.gpu_canvases) {
        if let Some((w, h, px)) = with_table(slot, st, |t| t.present(dev, tex, &alpha)) {
            set_image(p, node, w, h, Blob::new(Arc::new(px.to_vec())));
            arena::outside(|| drop(px));
        }
    }
    gl::drain(p, slot);
    gl::on_freeze(p, slot, &mut st.gl);
    st.canvas_px = HashMap::new();
    arena::outside(|| compose::drop_slot(slot));
    let epoch = st.epoch;
    let saved = arena::outside(|| table::freeze(slot, epoch));
    // Inside the arena: copies that hibernate with the tab.
    st.saved = saved.iter().map(|(id, data, mapped)| Saved { id: *id, data: data.clone(), mapped: *mapped }).collect();
    st.epoch = 0;
    arena::outside(|| drop(saved));
}

/// The current pixels (top-down, straight alpha) of a WebGL or WebGPU <canvas>, for reads by
/// page code (drawImage, toDataURL, createPattern): the element's image is only updated after
/// the task, and on the GPU compositor it holds no pixels at all. None for any other canvas,
/// or before its first GPU use in this process (the element's image is current then).
pub(crate) fn canvas_pixels(p: *mut Root, node: u64) -> Option<(u32, u32, Blob<u8>)> {
    let st = peek(p)?;
    let slot = arena::slot_of(p as usize)?;
    gl::drain(p, slot);
    let frame = match st.gl.all.iter_mut().find(|c| c.1.node == node) {
        Some((&id, c)) => gl::snapshot(slot, id, c),
        None => {
            let epoch = st.epoch;
            let alpha = st.gpu_canvases.get(&node).map_or("premultiplied", |c| c.2.as_str());
            arena::outside(|| table::is_live(slot, epoch).then(|| table::with(slot, |t| t.canvas_frame(node, alpha))).flatten())
        }
    };
    let (w, h, px) = frame?;
    let blob = Blob::new(Arc::new(px.to_vec())); // copied into the arena
    arena::outside(|| drop(px));
    Some((w, h, blob))
}

/// Run `paint`, a CPU render of `p`'s page (a screenshot): its GPU canvases are read back first,
/// their textures belong to the window's renderer.
pub fn read_back<R>(p: *mut Root, paint: impl FnOnce() -> R) -> R {
    let Some(slot) = arena::slot_of(p as usize) else { return paint() };
    let nodes = arena::outside(|| compose::shown(slot));
    let px: Vec<_> = nodes.iter().filter_map(|&node| {
        arena::with_slot(slot, || {
            // WebGL: the frame on screen; a WebGPU canvas keeps its texture after presenting.
            let gl = peek(p)?.gl.all.iter_mut().find(|c| c.1.node == node).map(|(&id, c)| gl::presented(slot, id, c));
            Some((node, match gl {
                Some(frame) => arena::outside(|| frame.map(|f| Blob::from(f.2)))?,
                None => {
                    let (_, _, b) = canvas_pixels(p, node)?;
                    arena::outside(|| Blob::from(b.data().to_vec()))
                }
            }))
        })
    }).collect();
    arena::outside(|| compose::set_pixels(slot, px));
    let r = paint();
    arena::outside(|| compose::set_pixels(slot, Vec::new()));
    r
}

/// web::on_revive: a tab that used WebGPU will rebuild its objects on first use; open the
/// adapter (hundreds of ms in a fresh process: instance + driver load) off the page thread now.
pub fn on_revive(p: *mut Root) {
    if !gl::remote::on() && peek(p).is_some_and(|s| !s.log.is_empty()) {
        arena::outside(|| std::thread::spawn(device::warm));
    }
}

/// engine.rs close_tab / document_arrived: the slot's document is gone; free its GPU objects.
pub fn on_close(slot: usize) {
    arena::outside(|| {
        compose::drop_slot(slot);
        table::drop_slot(slot);
        gl::on_close(slot);
    });
}

/// Drop released entries no live entry can use, from the log and from the table: a live (or
/// kept) entry keeps its parent and every "#<id>" in its descriptor (desc::id). Ids only point backwards, so one pass from the end suffices.
fn compact(slot: usize, st: &mut GpuState) {
    if st.released == 0 {
        return;
    }
    let mut needed = std::collections::HashSet::new();
    let mut keep = vec![false; st.log.len()];
    for (i, e) in st.log.iter().enumerate().rev() {
        if e.released && !needed.contains(&e.id) {
            continue;
        }
        keep[i] = true;
        needed.insert(e.parent);
        needed.extend(e.json.split('#').skip(1).filter_map(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse::<u32>().ok()));
    }
    let gone: Vec<u32> = st.log.iter().zip(&keep).filter(|(_, k)| !**k).map(|(e, _)| e.id).collect();
    let mut k = keep.into_iter();
    st.log.retain(|_| k.next().unwrap_or(true));
    st.released = st.log.iter().filter(|e| e.released).count();
    let epoch = st.epoch;
    arena::outside(|| {
        if table::is_live(slot, epoch) {
            table::with(slot, |t| gone.iter().for_each(|&id| t.release(id)));
        }
    });
}

fn key(op: i32, parent: u32, json: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (op, parent, json).hash(&mut h);
    h.finish()
}

/// jsdom::native for ops 960..=1099. Runs inside the tab arena.
pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        960 => return Ret::Str(boot_js!("gpu/webgpu.js").into()),
        961 => return arena::outside(device::adapter_json).map_or(Ret::Null, Ret::Str),
        994 => {
            // createImageBitmap(blob): (bytes, upside down) -> the id its answer comes with.
            let id = crate::web::next_id();
            crate::web::own(p, id);
            let web = crate::web::state(p);
            web.decoding.push(id);
            bitmap::start(web.key(), id, arg(0).bytes(), arg(1).num() != 0.0);
            return Ret::Num(id as f64);
        }
        _ => {}
    }
    let Some(slot) = arena::slot_of(p as usize) else { return Ret::Throw("no tab".into()) };
    if (1000..=1009).contains(&op) {
        return gl::native(p, slot, op, a);
    }
    let st = state(p, slot);
    if creates(op) {
        let (parent, json) = (arg(0).num() as u32, arg(1).str());
        let k = key(op, parent, json);
        if parent >= table::TRANSIENT {
            // A view of a canvas texture: lives and dedupes in the table only (gone at freeze).
            return with_table(slot, st, |t| t.create_transient(op, k, parent, json));
        }
        if dedupes(op) {
            if let Some(&id) = st.dedupe.get(&k) {
                *st.refs.entry(id).or_insert(0) += 1;
                return Ret::Num(id as f64);
            }
        }
        let id = st.next_id;
        let mut r = with_table(slot, st, |t| t.create(op, id, parent, json));
        if op == 962 && matches!(&r, Ret::Throw(m) if m.contains("lost")) {
            arena::outside(|| {
                table::drop_own_devices();
                gl::out::drop_own_devices();
                device::reset();
            });
            r = with_table(slot, st, |t| t.create(op, id, parent, json));
        }
        if let Ret::Throw(_) = r {
            return r;
        }
        st.next_id += 1;
        st.log.push(Entry { id, op, parent, json: json.to_string(), destroyed: false, released: false, key: k });
        st.refs.insert(id, 1);
        // An invalid object is never shared: every identical call must report its error again.
        if dedupes(op) && with_table(slot, st, |t| t.is_valid(id)) {
            st.dedupe.insert(k, id);
        }
        return Ret::Num(id as f64);
    }
    match op {
        980 => {
            let id = arg(0).num() as u32;
            if let Ok(i) = st.log.binary_search_by_key(&id, |e| e.id) {
                st.log[i].destroyed = true;
            }
            with_table(slot, st, |t| t.destroy(id))
        }
        996 => {
            // Selftest introspection: [log entries, released entries, table objects, canvases
            // presented through the compositor].
            let n = with_table(slot, st, |t| t.objs.len());
            Ret::List(vec![st.log.len() as f64, st.released as f64, n as f64, st.gpu_canvases.len() as f64])
        }
        995 => {
            // A wrapper was garbage collected (webgpu.js FinalizationRegistry).
            let id = arg(0).num() as u32;
            let Some(n) = st.refs.get_mut(&id) else { return Ret::Undef };
            *n -= 1;
            if *n > 0 {
                return Ret::Undef;
            }
            st.refs.remove(&id);
            if let Ok(i) = st.log.binary_search_by_key(&id, |e| e.id) {
                let e = &mut st.log[i];
                e.released = true;
                if st.dedupe.get(&e.key) == Some(&id) {
                    st.dedupe.remove(&e.key);
                }
                st.released += 1;
            }
            if st.released > 64 && st.released * 2 > st.log.len() {
                compact(slot, st);
            }
            Ret::Undef
        }
        990 => {
            // present(device, texture, canvas node, alpha mode): read the frame back and make it
            // the <canvas> element's raster image, like a 2D canvas (ponytail: readback; the
            // upgrade is handing the texture to the GPU compositor, tasks/gpu-apis.md).
            let (dev, tex, node, alpha) = (arg(0).num() as u32, arg(1).num() as u32, arg(2).num() as u64, arg(3).str());
            // On the GPU renderer with its device: no readback (compose.rs). The element image
            // gets a new blob id over the same arena bytes, so the canvas repaints.
            if let Some((w, h)) = with_table(slot, st, |t| t.compositable(dev, tex)) {
                let len = (w * h * 4) as usize;
                let px = st.canvas_px.entry(node).or_insert_with(|| Arc::new(Vec::new()));
                if px.len() != len {
                    *px = Arc::new(vec![0u8; len]);
                }
                let blob = Blob::new(px.clone() as Arc<dyn AsRef<[u8]> + Send + Sync>);
                if with_table(slot, st, |t| t.present_gpu(dev, tex, alpha, slot, node, blob.id())) {
                    set_image(p, node, w, h, blob);
                    st.gpu_canvases.insert(node, (dev, tex, alpha.to_string()));
                    return Ret::Undef;
                }
            }
            let frame = with_table(slot, st, |t| t.present(dev, tex, alpha));
            let Some((w, h, px)) = frame else { return Ret::Undef };
            set_image(p, node, w, h, Blob::new(Arc::new(px.to_vec()))); // copied into the arena
            arena::outside(|| drop(px));
            Ret::Undef
        }
        991 => {
            // copyExternalImageToTexture from an element's raster image (img, canvas 2D).
            let node = arg(2).num();
            if node >= 0.0 && refused(p, node as u64) {
                return Ret::Bool(false); // webgpu.js: SecurityError
            }
            let src = if node >= 0.0 { image_of(p, node as u64) } else { None };
            let (w, h, bytes) = match &src {
                Some((w, h, b)) => (*w, *h, b.data()),
                None => (arg(4).num() as u32, arg(5).num() as u32, arg(3).bytes()),
            };
            with_table(slot, st, |t| t.copy_external(arg(0).num() as u32, arg(1).str(), w, h, bytes))
        }
        _ => with_table(slot, st, |t| t.op(op, a)),
    }
}

/// Run `f` on the tab's table outside the arena, rebuilding it first if it is not live (first
/// use, after a revive, or a new document in the slot).
fn with_table<R>(slot: usize, st: &mut GpuState, f: impl FnOnce(&mut table::Table) -> R) -> R {
    let epoch = st.epoch;
    if !arena::outside(|| table::is_live(slot, epoch)) {
        st.epoch = arena::outside(|| table::rebuild(slot, &st.log, &st.saved));
        st.saved = Vec::new(); // uploaded
    }
    arena::outside(|| table::with(slot, f))
}

/// Make `px` (straight-alpha RGBA, system heap) the raster image of <canvas> `node`.
fn set_image(p: *mut Root, node: u64, w: u32, h: u32, blob: Blob<u8>) {
    replace_image(p, node, w, h, blob);
    // SAFETY: p is the live root of the arena we are running in (engine contract).
    unsafe { (*p).js.dirty = true };
}

/// `set_image` without asking for a repaint (called while painting).
fn replace_image(p: *mut Root, node: u64, w: u32, h: u32, blob: Blob<u8>) {
    // SAFETY: as in set_image.
    let r = unsafe { &mut *p };
    if let Some(el) = r.doc.get_node_mut(NodeId::from_u64(node)).and_then(|n| n.element_data_mut()) {
        el.special_data = SpecialElementData::Image(Box::new(DomImage::Raster(RasterImageData { width: w, height: h, data: blob, encoded: None })));
    }
}

/// Content process, in the tab's arena, before it paints pixels itself (no GPU in the broker): the
/// WebGL frames the broker holds, onto their elements.
pub fn pull_canvases(p: *mut Root) {
    let Some(st) = peek(p) else { return };
    for (&id, c) in &st.gl.all {
        let Some((w, h, px)) = gl::remote::frame(id, c) else { continue };
        replace_image(p, c.node, w, h, Blob::new(Arc::new(px.to_vec()))); // copied into the arena
        arena::outside(|| drop(px));
    }
}

/// Whether element `node` has pixels the page may not read. One without any (an image still
/// loading, a video without a poster) uploads nothing and is no error.
fn refused(p: *mut Root, node: u64) -> bool {
    crate::web::canvas_tainted(p, node) && image_of(p, node).is_some()
}

/// The raster image of element `node` (img, canvas 2D): (w, h, straight RGBA).
fn image_of(p: *mut Root, node: u64) -> Option<(u32, u32, vello::peniko::Blob<u8>)> {
    if let Some(frame) = canvas_pixels(p, node).or_else(|| crate::web::canvas_2d(p, node)) {
        return Some(frame);
    }
    // SAFETY: as in set_image.
    let r = unsafe { &*p };
    match &r.doc.get_node(NodeId::from_u64(node))?.element_data()?.special_data {
        SpecialElementData::Image(img) => match &**img {
            // Natural-size pixels; an image kept encoded decodes into the cache (imagecodec.rs).
            DomImage::Raster(d) => crate::imagecodec::decoding_now(|| d.pixels(0)).map(|(b, w, h, _)| (w, h, b)),
            _ => None,
        },
        _ => None,
    }
}

#[test]
fn ops_unique() {
    let mut v: Vec<i32> = OPS.iter().map(|o| o.1).collect();
    v.sort();
    v.dedup();
    assert_eq!(v.len(), OPS.len());
    assert!(v.iter().all(|o| (960..1100).contains(o)));
}
