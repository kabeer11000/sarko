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

mod cmd;
mod desc;
mod device;
mod readback;
pub mod selftest;
mod table;

use crate::arena;
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use blitz_dom::node::{ImageData as DomImage, RasterImageData, SpecialElementData};
use blitz_dom::NodeId;
use std::collections::HashMap;
use std::sync::Arc;

/// Arena user word holding `*mut GpuState` (CLAUDE.md "Shared registries").
const WORD: usize = 5;

/// Native op table (one source of truth, handed to boot.js / webgpu.js as `OP`).
pub const OPS: &[(&str, i32)] = &[
    ("module", 960),
    ("adapter", 961),
    ("device", 962),
    ("deviceInfo", 963),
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
    ("deviceDestroy", 993),
    ("decodeImage", 994),
];

/// Ops that create an object from (parent id, JSON descriptor) and are replayed on rebuild.
fn creates(op: i32) -> bool {
    matches!(op, 962 | 964..=974 | 992)
}

/// Creating ops whose result depends only on the descriptor: an identical call returns the
/// existing object. Pages recreate bind groups and views every frame; without finalizers
/// (FinalizationRegistry callbacks do not run here) each would live until the page dies.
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
    let s = arena::with_slot(slot, || Box::into_raw(Box::new(GpuState { epoch: 0, next_id: 1, log: Vec::new(), dedupe: HashMap::new(), saved: Vec::new() })));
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

/// web::on_freeze (App::sleep, bfcache): read GPU contents back into the arena and drop the
/// tab's GPU objects. Quiescent point: no page code on the stack.
pub fn on_freeze(p: *mut Root) {
    let Some(st) = peek(p) else { return };
    let Some(slot) = arena::slot_of(p as usize) else { return };
    let epoch = st.epoch;
    let saved = arena::outside(|| table::freeze(slot, epoch));
    // Inside the arena: copies that hibernate with the tab.
    st.saved = saved.iter().map(|(id, data, mapped)| Saved { id: *id, data: data.clone(), mapped: *mapped }).collect();
    st.epoch = 0;
    arena::outside(|| drop(saved));
}

/// web::on_revive: a tab that used WebGPU will rebuild its objects on first use; open the
/// adapter (hundreds of ms in a fresh process: instance + driver load) off the page thread now.
pub fn on_revive(p: *mut Root) {
    if peek(p).is_some_and(|s| !s.log.is_empty()) {
        arena::outside(|| std::thread::spawn(device::warm));
    }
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
            // createImageBitmap(blob): (w, h as u32 LE) + straight RGBA, or null.
            let bytes = arg(0).bytes();
            let img = arena::outside(|| image::load_from_memory(bytes).ok().map(|i| i.to_rgba8())).map(|i| (i.width(), i.height(), i)).map(|(w, h, i)| {
                let mut out = Vec::with_capacity(8 + i.len());
                out.extend_from_slice(&w.to_le_bytes());
                out.extend_from_slice(&h.to_le_bytes());
                out.extend_from_slice(&i);
                arena::outside(|| drop(i));
                out
            });
            return match img.or_else(|| crate::imagecodec::decode(bytes).map(|(w, h, px)| [&w.to_le_bytes()[..], &h.to_le_bytes(), &px].concat())) {
                Some(b) => Ret::Bytes(b),
                None => Ret::Null,
            };
        }
        _ => {}
    }
    let Some(slot) = arena::slot_of(p as usize) else { return Ret::Throw("no tab".into()) };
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
                return Ret::Num(id as f64);
            }
        }
        let id = st.next_id;
        let r = with_table(slot, st, |t| t.create(op, id, parent, json));
        if let Ret::Throw(_) = r {
            return r;
        }
        st.next_id += 1;
        st.log.push(Entry { id, op, parent, json: json.to_string(), destroyed: false });
        if dedupes(op) {
            st.dedupe.insert(k, id);
        }
        return Ret::Num(id as f64);
    }
    match op {
        980 => {
            let id = arg(0).num() as u32;
            if let Some(e) = st.log.iter_mut().find(|e| e.id == id) {
                e.destroyed = true;
            }
            with_table(slot, st, |t| t.destroy(id))
        }
        990 => {
            // present(device, texture, canvas node, alpha mode): read the frame back and make it
            // the <canvas> element's raster image, like a 2D canvas (ponytail: readback; the
            // upgrade is handing the texture to the GPU compositor, tasks/gpu-apis.md).
            let node = arg(2).num() as u64;
            let frame = with_table(slot, st, |t| t.present(arg(0).num() as u32, arg(1).num() as u32, arg(3).str()));
            let Some((w, h, px)) = frame else { return Ret::Undef };
            set_image(p, node, w, h, &px);
            arena::outside(|| drop(px));
            Ret::Undef
        }
        991 => {
            // copyExternalImageToTexture from an element's raster image (img, canvas 2D).
            let node = arg(2).num();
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
fn set_image(p: *mut Root, node: u64, w: u32, h: u32, px: &[u8]) {
    // SAFETY: p is the live root of the arena we are running in (engine contract).
    let r = unsafe { &mut *p };
    let blob = vello::peniko::Blob::new(Arc::new(px.to_vec())); // copied into the arena
    if let Some(el) = r.doc.get_node_mut(NodeId::from_u64(node)).and_then(|n| n.element_data_mut()) {
        el.special_data = SpecialElementData::Image(Box::new(DomImage::Raster(RasterImageData { width: w, height: h, data: blob })));
        r.js.dirty = true;
    }
}

/// The raster image of element `node` (img, canvas 2D): (w, h, straight RGBA).
fn image_of(p: *mut Root, node: u64) -> Option<(u32, u32, vello::peniko::Blob<u8>)> {
    // SAFETY: as in set_image.
    let r = unsafe { &*p };
    match &r.doc.get_node(NodeId::from_u64(node))?.element_data()?.special_data {
        SpecialElementData::Image(img) => match &**img {
            DomImage::Raster(d) => Some((d.width, d.height, d.data.clone())),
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
