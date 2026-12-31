//! WebGL 2 and 1 on wgpu (tasks/gpu-apis.md step 4). JS side: webgl.js (the context classes,
//! thin: argument conversion and wrappers); native ops 1000..=1009, one of which (1002) carries
//! every GL entry point by number (api.rs `F`).
//!
//! State split (hibernation invariant 4), like WebGPU's:
//! - In the tab arena (`Ctx`, under GpuState): the whole GL state machine: bindings, raster
//!   state, object descriptions, buffer contents (CPU shadows, authoritative: GPU-side buffer
//!   writes are done on the shadow), program sources and link results, uniform values, and
//!   between a freeze and the next use the texture contents read back.
//! - Outside (out.rs `GlOut`): the wgpu device and every wgpu object, created on use from the
//!   arena state and keyed by generation numbers; dropped at freeze, rebuilt lazily after.
//!
//! The default framebuffer is rendered upside down (glsl.rs flips clip-space y), so texture and
//! framebuffer memory keeps GL's bottom-up row order: readPixels, texImage and gl_FragCoord
//! need no flipping; presenting does (out.rs).

#![allow(non_upper_case_globals)] // GL names (FLOAT_MAT2x3)

pub mod api;
mod api_tex;
mod attrs;
mod bind;
mod blit;
mod draw;
pub mod format;
mod glsl;
pub mod k;
pub(super) mod out;
mod params;
mod pass;
mod program;
pub(crate) mod remote;

use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use std::collections::HashMap;

pub use program::Linked;

/// Contexts of one tab (in GpuState).
#[derive(Default)]
pub struct Contexts {
    next: u32,
    pub(crate) all: HashMap<u32, Ctx>,
    /// Calls webgl.js collected (one array per realm that uses WebGL): crossing into native code
    /// cost more than the calls. `[end, size epoch, (argument count, context, entry point,
    /// arguments)*]`. Run (`drain`) before anything looks at a context.
    batches: Vec<Box<[f64]>>,
}

/// Numbers in a batch, about 1000 draws with their uniforms.
const BATCH: usize = 8192;
/// Those before the first call.
const BATCH_HEAD: usize = 2;

impl Contexts {
    /// Have webgl.js read the canvas sizes again before the next draw.
    pub(super) fn size_changed(&mut self) {
        self.batches.iter_mut().for_each(|b| b[1] += 1.0);
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Attrs {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub antialias: bool,
    pub premultiplied: bool,
    pub preserve: bool,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Buf {
    #[serde(skip)] // sent beside the state (remote.rs)
    pub data: Vec<u8>,
    /// Bytes it holds. `data` is empty in a content process: its broker has them (remote.rs); and
    /// there while only the GPU has them (out.rs `restore`).
    pub size: usize,
    /// Highest index of a range that was drawn: (type, offset, count) -> (rev, index).
    #[serde(skip)]
    pub highest: HashMap<(u32, usize, usize), (u64, Option<u32>)>,
    pub usage: u32,
    /// First binding: ELEMENT_ARRAY_BUFFER (1) or another target (2); WebGL forbids mixing.
    pub kind: u8,
    /// Bytes changed since the GPU copy was written; `ver` changes when it must be recreated.
    pub dirty: Option<(usize, usize)>,
    pub ver: u64,
    /// Changes with every write (attrs.rs keeps converted copies by it).
    pub rev: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub d: u32,
    pub internal: u32,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Sampling {
    pub min: u32,
    pub mag: u32,
    pub wrap: [u32; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    pub compare_mode: u32,
    pub compare_func: u32,
    /// TEXTURE_MAX_ANISOTROPY_EXT.
    pub aniso: f32,
}

impl Default for Sampling {
    fn default() -> Self {
        Sampling { min: k::NEAREST_MIPMAP_LINEAR, mag: k::LINEAR, wrap: [k::REPEAT; 3], min_lod: -1000.0, max_lod: 1000.0, compare_mode: k::NONE, compare_func: k::LEQUAL, aniso: 1.0 }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Tex {
    /// TEXTURE_2D, TEXTURE_CUBE_MAP, TEXTURE_3D, TEXTURE_2D_ARRAY; 0 until first bound.
    pub target: u32,
    /// (face, level) -> image specification.
    #[serde(with = "remote::pairs")]
    pub images: HashMap<(u32, u32), Image>,
    pub sampling: Sampling,
    pub base_level: u32,
    pub max_level: u32,
    pub immutable: Option<u32>,
    /// Shape of the GPU texture (from the base image or texStorage); None: nothing to sample.
    pub alloc: Option<Alloc>,
    /// Bumped when the GPU texture must be reallocated (shape or format changed).
    pub generation: u64,
    /// Freeze readback (readback.rs layout) of the GPU texture `generation`, uploaded on next use.
    #[serde(skip)]
    pub saved: Vec<u8>,
}

/// A GPU texture's shape: base size, sized internal format, mip levels, layers (6 for cubes,
/// the depth for 3D and array textures).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Alloc {
    pub w: u32,
    pub h: u32,
    pub layers: u32,
    pub internal: u32,
    pub levels: u32,
}

#[derive(Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Rb {
    pub internal: u32,
    pub w: u32,
    pub h: u32,
    pub samples: u32,
    pub generation: u64,
    /// Bound at least once (isRenderbuffer).
    pub bound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Att {
    /// TEXTURE or RENDERBUFFER.
    pub kind: u32,
    pub id: u32,
    pub level: u32,
    /// Cube face (0..6) or array layer / 3D slice.
    pub layer: u32,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Fb {
    pub att: HashMap<u32, Att>,
    pub draw_bufs: Vec<u32>,
    pub read_buf: u32,
    /// Bound at least once (isFramebuffer).
    pub bound: bool,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Attr {
    pub enabled: bool,
    pub buf: u32,
    pub size: u32,
    pub ty: u32,
    pub norm: bool,
    pub int: bool,
    pub stride: u32,
    pub offset: u64,
    pub divisor: u32,
}

impl Default for Attr {
    fn default() -> Self {
        Attr { enabled: false, buf: 0, size: 4, ty: k::FLOAT, norm: false, int: false, stride: 0, offset: 0, divisor: 0 }
    }
}

pub const MAX_ATTRIBS: usize = 16;
pub const MAX_UNITS: usize = 32;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Vao {
    /// Bound at least once (isVertexArray).
    pub bound: bool,
    pub attrs: [Attr; MAX_ATTRIBS],
    pub element: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Shader {
    pub kind: u32,
    pub src: String,
    pub compiled: bool,
    pub log: String,
    pub deleted: bool,
    /// Programs it is attached to (deleted shaders live while attached).
    pub attached: u32,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Prog {
    pub shaders: Vec<u32>,
    pub binds: HashMap<String, u32>,
    pub linked: Option<Linked>,
    pub link_ok: bool,
    pub log: String,
    pub deleted: bool,
    pub validated: bool,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct Stencil {
    pub func: u32,
    pub reference: i32,
    pub mask: u32,
    pub fail: u32,
    pub zfail: u32,
    pub zpass: u32,
    pub writemask: u32,
}

/// Raster and fixed-function state that pipelines and passes read.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Raster {
    pub caps: u32,
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: i32,
    pub viewport: [i32; 4],
    pub scissor: [i32; 4],
    pub depth_range: [f32; 2],
    pub blend_color: [f32; 4],
    /// RGB, alpha.
    pub blend_eq: [u32; 2],
    /// src RGB, dst RGB, src alpha, dst alpha.
    pub blend_func: [u32; 4],
    pub color_mask: [bool; 4],
    pub depth_mask: bool,
    pub depth_func: u32,
    /// Front, back.
    pub stencil: [Stencil; 2],
    pub cull_face: u32,
    pub front_face: u32,
    pub line_width: f32,
    pub polygon_offset: [f32; 2],
    pub sample_coverage: (f32, bool),
}

/// Capability bits (enable/disable).
pub const CAPS: &[u32] = &[k::BLEND, k::CULL_FACE, k::DEPTH_TEST, k::DITHER, k::POLYGON_OFFSET_FILL, k::SAMPLE_ALPHA_TO_COVERAGE, k::SAMPLE_COVERAGE, k::SCISSOR_TEST, k::STENCIL_TEST, k::RASTERIZER_DISCARD];

pub fn cap_bit(cap: u32) -> Option<u32> {
    CAPS.iter().position(|&c| c == cap).map(|i| 1 << i)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Ctx {
    pub v2: bool,
    pub node: u64,
    pub attrs: Attrs,
    /// The GlOut generation this state is live in; 0 after a freeze. In a content process: 1
    /// while the broker has this state (remote.rs).
    pub epoch: u64,
    pub err: u32,
    pub lost: bool,
    next: u32,
    /// linkProgram counter (program::Linked::generation).
    pub next_link: u32,
    /// Drawing buffer size (the canvas's, set by webgl.js before default-framebuffer work).
    pub size: (u32, u32),
    /// The default framebuffer was presented without preserveDrawingBuffer: clear before use.
    pub needs_clear: bool,
    /// Buffers, textures or programs were deleted: out.rs drops their GPU objects at the next present.
    pub dropped: bool,
    /// Default framebuffer contents read back at freeze (RGBA8, w*h*4).
    #[serde(skip)]
    pub saved_default: Vec<u8>,
    pub bufs: HashMap<u32, Buf>,
    pub texs: HashMap<u32, Tex>,
    pub rbs: HashMap<u32, Rb>,
    pub fbs: HashMap<u32, Fb>,
    pub vaos: HashMap<u32, Vao>,
    pub shaders: HashMap<u32, Shader>,
    pub progs: HashMap<u32, Prog>,
    pub samplers: HashMap<u32, Sampling>,
    /// Queries and syncs: ids only (results are available immediately, see api.rs).
    pub queries: HashMap<u32, u32>,
    pub syncs: HashMap<u32, ()>,
    // Bindings.
    pub array_buffer: u32,
    pub vao: u32,
    pub generic: HashMap<u32, u32>,
    /// Indexed UNIFORM_BUFFER bindings: (buffer, offset, size; size 0 = whole buffer).
    pub ubo: Vec<(u32, u64, u64)>,
    pub active_unit: u32,
    /// Per unit: 2D, cube, 3D, 2D array texture; bound sampler object.
    pub units: [[u32; 4]; MAX_UNITS],
    pub unit_samplers: [u32; MAX_UNITS],
    pub draw_fb: u32,
    pub read_fb: u32,
    pub rb: u32,
    pub program: u32,
    pub raster: Raster,
    pub unpack: format::Unpack,
    pub pack: format::Unpack,
    pub const_attrs: [[f32; 4]; MAX_ATTRIBS],
    /// Integer type of each generic constant (FLOAT, INT, UNSIGNED_INT).
    pub const_kinds: [u32; MAX_ATTRIBS],
    pub hints: HashMap<u32, u32>,
    pub default_draw_buf: u32,
    pub default_read_buf: u32,
    pub extensions: Vec<String>,
}

pub const UNIT_TARGETS: [u32; 4] = [k::TEXTURE_2D, k::TEXTURE_CUBE_MAP, k::TEXTURE_3D, k::TEXTURE_2D_ARRAY];

impl Ctx {
    fn new(v2: bool, node: u64, attrs: Attrs, size: (u32, u32)) -> Ctx {
        let st = Stencil { func: k::ALWAYS, reference: 0, mask: !0, fail: k::KEEP, zfail: k::KEEP, zpass: k::KEEP, writemask: !0 };
        let raster = Raster {
            caps: cap_bit(k::DITHER).unwrap_or(0),
            clear_color: [0.0; 4],
            clear_depth: 1.0,
            clear_stencil: 0,
            viewport: [0, 0, size.0 as i32, size.1 as i32],
            scissor: [0, 0, size.0 as i32, size.1 as i32],
            depth_range: [0.0, 1.0],
            blend_color: [0.0; 4],
            blend_eq: [k::FUNC_ADD; 2],
            blend_func: [k::ONE, k::ZERO, k::ONE, k::ZERO],
            color_mask: [true; 4],
            depth_mask: true,
            depth_func: k::LESS,
            stencil: [st; 2],
            cull_face: k::BACK,
            front_face: k::CCW,
            line_width: 1.0,
            polygon_offset: [0.0; 2],
            sample_coverage: (1.0, false),
        };
        let mut vaos = HashMap::new();
        vaos.insert(0, Vao::default());
        Ctx {
            v2,
            node,
            attrs,
            epoch: 0,
            err: k::NO_ERROR,
            lost: false,
            next: 1,
            next_link: 0,
            size,
            needs_clear: false,
            dropped: false,
            saved_default: Vec::new(),
            bufs: HashMap::new(),
            texs: HashMap::new(),
            rbs: HashMap::new(),
            fbs: HashMap::new(),
            vaos,
            shaders: HashMap::new(),
            progs: HashMap::new(),
            samplers: HashMap::new(),
            queries: HashMap::new(),
            syncs: HashMap::new(),
            array_buffer: 0,
            vao: 0,
            generic: HashMap::new(),
            ubo: vec![(0, 0, 0); 24],
            active_unit: 0,
            units: [[0; 4]; MAX_UNITS],
            unit_samplers: [0; MAX_UNITS],
            draw_fb: 0,
            read_fb: 0,
            rb: 0,
            program: 0,
            raster,
            unpack: Default::default(),
            pack: Default::default(),
            const_attrs: [[0.0, 0.0, 0.0, 1.0]; MAX_ATTRIBS],
            const_kinds: [k::FLOAT; MAX_ATTRIBS],
            hints: HashMap::new(),
            default_draw_buf: k::BACK,
            default_read_buf: k::BACK,
            extensions: Vec::new(),
        }
    }

    /// Record the first error since the last getError.
    pub fn error(&mut self, e: u32) {
        if self.err == k::NO_ERROR {
            self.err = e;
        }
    }

    pub fn new_id(&mut self) -> u32 {
        let id = self.next;
        self.next += 1;
        id
    }

    pub fn vao(&self) -> &Vao {
        self.vaos.get(&self.vao).or_else(|| self.vaos.get(&0)).expect("default vertex array")
    }

    pub fn vao_mut(&mut self) -> &mut Vao {
        let id = if self.vaos.contains_key(&self.vao) { self.vao } else { 0 };
        self.vaos.get_mut(&id).expect("default vertex array")
    }
}

/// Process-unique generation numbers (pipeline caches, texture reallocation).
pub fn next_gen() -> u64 {
    super::table::next_epoch()
}

fn contexts<'a>(p: *mut Root, slot: usize) -> &'a mut Contexts {
    &mut super::state(p, slot).gl
}

/// Run the collected calls.
pub(super) fn drain(p: *mut Root, slot: usize) {
    for k in 0..contexts(p, slot).batches.len() {
        let mut i = BATCH_HEAD;
        let end = std::mem::replace(&mut contexts(p, slot).batches[k][0], BATCH_HEAD as f64) as usize;
        // No script runs in between, so the calls stay as they are.
        while let Some((id, f, a)) = batched(&contexts(p, slot).batches[k][..end.min(BATCH)], i) {
            i += 3 + a.len();
            let mut vals = [0u8; 64];
            let mut n = a.len();
            let mut args: [Arg; 24] = std::array::from_fn(|j| a.get(j).map_or(Arg::None, |v| Arg::Num(*v)));
            if f == api::F::uniform as usize && n > 8 {
                // The values follow its 8 arguments, which it takes as an array.
                for (d, v) in vals.chunks_exact_mut(4).zip(&a[8..]) {
                    let bits = match a[4] as u32 {
                        k::FLOAT => (*v as f32).to_bits(),
                        k::INT => *v as i32 as u32,
                        _ => *v as u32,
                    };
                    d.copy_from_slice(&bits.to_le_bytes());
                }
                // `vals` outlives the call.
                args[8] = Arg::Bytes(crate::js::Bytes::Raw(vals.as_ptr(), (n - 8).min(16) * 4));
                n = 9;
            }
            run(p, slot, id, f, &args[..n.min(24)]);
        }
    }
}

/// The call at `i` of a batch: context, entry point, arguments.
fn batched(b: &[f64], i: usize) -> Option<(u32, usize, &[f64])> {
    let n = *b.get(i)? as usize;
    Some((*b.get(i + 1)? as u32, *b.get(i + 2)? as usize, b.get(i + 3..(i + 3).checked_add(n)?)?))
}

fn run(p: *mut Root, slot: usize, id: u32, f: usize, args: &[Arg]) -> Ret {
    let Some(c) = contexts(p, slot).all.get_mut(&id) else { return Ret::Undef };
    if remote::on() { remote::call(p, slot, id, c, f, args) } else { api::call(p, slot, id, c, f, args) }
}

/// jsdom::native for ops 1000..=1009 (via gpu::native). Runs inside the tab arena.
pub fn native(p: *mut Root, slot: usize, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        1000 => Ret::Str(boot_js!("gpu/webgl.js").into()),
        1001 => {
            // Names for webgl.js: entry points, then the constant tables.
            let fns = api::NAMES.join(",");
            let kv = |t: &[(&str, u32)]| t.iter().map(|(n, v)| format!("{n}:{v}")).collect::<Vec<_>>().join(",");
            Ret::Str(format!("{fns}|{}|{}", kv(k::GL1), kv(k::GL2)))
        }
        1002 => {
            // getContext: (canvas node, version, alpha, depth, stencil, antialias, premultiplied, preserve, w, h).
            if super::device::adapter_desc().is_none() {
                return Ret::Num(0.0);
            }
            let b = |i: usize| arg(i).num() != 0.0;
            let attrs = Attrs { alpha: b(2), depth: b(3), stencil: b(4), antialias: b(5), premultiplied: b(6), preserve: b(7) };
            let cs = contexts(p, slot);
            cs.next += 1;
            let id = cs.next;
            cs.all.insert(id, Ctx::new(arg(1).num() >= 2.0, arg(0).num() as u64, attrs, (arg(8).num() as u32, arg(9).num() as u32)));
            Ret::Num(id as f64)
        }
        1003 => {
            // A GL call: (context, entry point, args...).
            drain(p, slot);
            run(p, slot, arg(0).num() as u32, arg(1).num() as usize, &a[2.min(a.len())..])
        }
        1004 => {
            // Present the default framebuffer (webgl.js, once after a task that drew to it).
            drain(p, slot);
            let id = arg(0).num() as u32;
            let st = super::state(p, slot);
            let Some(c) = st.gl.all.get_mut(&id) else { return Ret::Undef };
            if remote::on() {
                remote::present(p, slot, id, c, &mut st.canvas_px);
            } else {
                out::present(p, slot, id, c, &mut st.canvas_px);
            }
            Ret::Undef
        }
        1005 => {
            // The memory of a new batch, for the realm that asks.
            let b = &mut contexts(p, slot).batches;
            b.push(vec![0.0; BATCH].into());
            let b = b.last_mut().expect("just pushed");
            b[0] = BATCH_HEAD as f64;
            Ret::Memory(b.as_mut_ptr().cast(), BATCH * 8)
        }
        _ => Ret::Undef,
    }
}

/// gpu::canvas_pixels for a context with a live GPU side.
pub(super) fn snapshot(slot: usize, id: u32, c: &mut Ctx) -> Option<(u32, u32, Vec<u8>)> {
    if remote::on() { remote::snapshot(id, c) } else { out::snapshot(slot, id, c) }
}

/// gpu::read_back: the frame a context presented last (its drawing buffer is clear after that).
pub(super) fn presented(slot: usize, id: u32, c: &mut Ctx) -> Option<(u32, u32, Vec<u8>)> {
    if remote::on() { remote::frame(id, c) } else { out::presented(slot, id, c) }
}

/// gpu::on_freeze: read textures and default framebuffers back into the arena; drop GPU state.
pub fn on_freeze(p: *mut Root, slot: usize, cs: &mut Contexts) {
    for (id, c) in cs.all.iter_mut() {
        out::freeze(p, slot, *id, c);
    }
    arena::outside(|| on_close(slot));
}

/// gpu::on_close.
pub fn on_close(slot: usize) {
    if remote::on() {
        return remote::close();
    }
    out::drop_slot(slot);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A batch ends where its memory does, whatever the numbers in it say.
    #[test]
    fn batches() {
        let b = [0.0, 0.0, 2.0, 7.0, 5.0, 1.5, 2.5, 0.0, 7.0, 6.0];
        assert_eq!(batched(&b, 2), Some((7, 5, &[1.5, 2.5][..])));
        assert_eq!(batched(&b, 7), Some((7, 6, &[][..])));
        assert_eq!(batched(&b, 10), None);
        assert_eq!(batched(&b[..6], 2), None);
        for n in [f64::INFINITY, 1e300, 3.0] {
            assert_eq!(batched(&[n, 1.0, 1.0, 1.0, 1.0], 0), None);
        }
    }
}
