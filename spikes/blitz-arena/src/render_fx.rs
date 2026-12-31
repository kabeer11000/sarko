//! CSS filters on the GPU for the GPU renderer (render.rs), through blitz-paint's
//! `GpuFilters` hook: the region's recorded commands are replayed into a small vello scene,
//! rendered to a texture, run through the filter chain by compute passes, and handed back as a
//! vello image (`register_texture`) that the frame's scene draws where the CPU result would go.
//!
//! Every op of the CPU path (blitz-paint effects.rs) runs here: blur, drop-shadow and the
//! colour matrices (saturate, hue-rotate, grayscale, sepia, invert, brightness, contrast,
//! opacity). The GPU uses the CPU's kernels (`BlurKernel`: exact weights for small deviations,
//! three boxes per axis otherwise, each pass re-sampling the edge like the CPU's re-padding),
//! keeps half floats between passes (f32 inside one) and rounds to 8 bits where the CPU
//! does (end of each op), so both paths agree within rounding (`gpu_matches_cpu` checks it).
//!
//! Textures are pooled by size and format; pass parameters go into one uniform buffer per
//! frame. GPU objects live here, outside every arena (invariant 4), and are rebuilt with the
//! renderer.

use blitz_paint::{BlurKernel, FilterOp};
use std::collections::HashSet;
use std::sync::Arc;
use vello::peniko::{Color, ImageData};
use vello::wgpu;

const OPS_WGSL: &str = r#"
struct P {
    dir: vec2<i32>, left: i32, right: i32,
    mode: u32, clamp_edges: u32, quant: u32, n: u32,
    off: vec2<i32>, pad: vec2<i32>,
    color: vec4<f32>,
    m0: vec4<f32>, m1: vec4<f32>, m2: vec4<f32>,
    misc: vec4<f32>,
    w: array<vec4<f32>, 4>,
};
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var aux: texture_2d<f32>;
@group(0) @binding(2) var<uniform> p: P;
@group(0) @binding(3) var dst: texture_storage_2d<rgba16float, write>; // MID

// 8-bit rounding where the CPU path stores u8: floor(v * 255 + 0.5), clamped.
fn q(c: vec4<f32>) -> vec4<f32> {
    if (p.quant == 0u) { return c; }
    return floor(clamp(c, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0 + 0.5) / 255.0;
}

fn at(xy: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    if (p.clamp_edges == 1u) { return textureLoad(src, clamp(xy, vec2<i32>(0), size - vec2<i32>(1)), 0); }
    if (any(xy < vec2<i32>(0)) || any(xy >= size)) { return vec4<f32>(0.0); }
    return textureLoad(src, xy, 0);
}

// One 1D pass along `dir`: exact weights (mode 0, centred on `left`) or a box of
// [-left, right] (mode 1), as blitz-paint's Kernel::run.
@compute @workgroup_size(8, 8)
fn conv(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = vec2<i32>(textureDimensions(src));
    let xy = vec2<i32>(id.xy);
    if (xy.x >= size.x || xy.y >= size.y) { return; }
    var acc = vec4<f32>(0.0);
    if (p.mode == 0u) {
        for (var i = 0; i < i32(p.n); i++) {
            acc += p.w[i / 4][i % 4] * at(xy + p.dir * (i - p.left), size);
        }
    } else {
        for (var i = -p.left; i <= p.right; i++) {
            acc += at(xy + p.dir * i, size);
        }
        acc = acc / f32(p.left + p.right + 1);
    }
    textureStore(dst, xy, q(acc));
}

// The filter chain's input from a vello render: vello stores straight alpha (fine.wgsl
// `rgba_sep`), the chain works on premultiplied colour (as the CPU path's pixmaps). The region
// at `off`, k x k box-averaged (k = n; the CPU path rasters at 1/k), premultiplied, edge
// pixels repeated outside the texture.
@compute @workgroup_size(8, 8)
fn crop(@builtin(global_invocation_id) id: vec3<u32>) {
    let out = vec2<i32>(textureDimensions(dst));
    let xy = vec2<i32>(id.xy);
    if (xy.x >= out.x || xy.y >= out.y) { return; }
    let size = vec2<i32>(textureDimensions(src));
    let k = i32(p.n);
    var acc = vec4<f32>(0.0);
    for (var j = 0; j < k; j++) {
        for (var i = 0; i < k; i++) {
            let c = textureLoad(src, clamp(p.off + xy * k + vec2<i32>(i, j), vec2<i32>(0), size - vec2<i32>(1)), 0);
            acc += vec4<f32>(c.rgb * c.a, c.a);
        }
    }
    textureStore(dst, xy, acc / f32(k * k));
}

// Drop shadow: `src` is the blurred source (its alpha is the shadow), `aux` the source drawn
// over it (source over shadow).
@compute @workgroup_size(8, 8)
fn shadow(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = vec2<i32>(textureDimensions(src));
    let xy = vec2<i32>(id.xy);
    if (xy.x >= size.x || xy.y >= size.y) { return; }
    let c = textureLoad(aux, xy, 0);
    let s = xy - p.off;
    var sa = 0.0;
    if (all(s >= vec2<i32>(0)) && all(s < size)) { sa = textureLoad(src, s, 0).a; }
    textureStore(dst, xy, q(min(c + p.color * sa * (1.0 - c.a), vec4<f32>(1.0))));
}

// Colour matrix on unpremultiplied colour (3x4, last column the offset) and an alpha factor.
@compute @workgroup_size(8, 8)
fn color(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = vec2<i32>(textureDimensions(src));
    let xy = vec2<i32>(id.xy);
    if (xy.x >= size.x || xy.y >= size.y) { return; }
    let c = textureLoad(src, xy, 0);
    if (c.a == 0.0) { textureStore(dst, xy, c); return; }
    let rgb = c.rgb / c.a;
    let na = clamp(c.a * p.misc.x, 0.0, 1.0);
    let v = clamp(vec3<f32>(dot(p.m0.xyz, rgb) + p.m0.w, dot(p.m1.xyz, rgb) + p.m1.w, dot(p.m2.xyz, rgb) + p.m2.w), vec3<f32>(0.0), vec3<f32>(1.0));
    textureStore(dst, xy, q(vec4<f32>(v * na, na)));
}
"#;

/// Last pass: premultiplied half floats to the straight-alpha 8-bit image vello draws.
const FINISH_WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var dst: texture_storage_2d<rgba8unorm, write>;
@compute @workgroup_size(8, 8)
fn finish(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(src);
    if (id.x >= size.x || id.y >= size.y) { return; }
    var c = textureLoad(src, vec2<i32>(id.xy), 0);
    if (c.a > 0.0) { c = vec4<f32>(c.rgb / c.a, c.a); }
    textureStore(dst, vec2<i32>(id.xy), c);
}
"#;

/// Bytes of one pass's parameters (`P` is 192 bytes; uniform offsets align to 256).
const STRIDE: u64 = 256;
/// Unused textures kept for the next chain (a full-window backdrop needs about 45 MB).
const POOL_BYTES: u64 = 48 << 20;
/// Between passes: half floats. Values stay in [0, 1] (premultiplied); 11 significant bits keep
/// six box passes within half an 8-bit step of f32, at half the bandwidth (tasks/gpu-cost.md).
/// The WGSL `dst` format (OPS_WGSL, marked MID) must match.
const MID: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const U8: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Pipelines, pooled textures, and the textures handed to vello this frame and the last ones.
pub struct GpuFx {
    conv: wgpu::ComputePipeline,
    crop: wgpu::ComputePipeline,
    shadow: wgpu::ComputePipeline,
    color: wgpu::ComputePipeline,
    finish: wgpu::ComputePipeline,
    ops_layout: wgpu::BindGroupLayout,
    finish_layout: wgpu::BindGroupLayout,
    /// Unused textures by (width, height, format).
    pool: Vec<((u32, u32, wgpu::TextureFormat), wgpu::Texture)>,
    /// (image registered with vello, its texture, frame it was last drawn).
    live: Vec<(ImageData, wgpu::Texture, u64)>,
    /// Images `ensure` made that no later frame spoiled (blob ids).
    made: HashSet<u64>,
    frame: u64,
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    let ty = wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false };
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None }
}

fn store_entry(binding: u32, format: wgpu::TextureFormat) -> wgpu::BindGroupLayoutEntry {
    let ty = wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format, view_dimension: wgpu::TextureViewDimension::D2 };
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None }
}

fn uniform_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: Some("sarko-fx"), size, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
}

fn texture_bytes(t: &wgpu::Texture) -> u64 {
    u64::from(t.width()) * u64::from(t.height()) * if t.format() == MID { 8 } else { 4 }
}

/// One pass's parameters, laid out as WGSL `P`.
#[derive(Default)]
struct Params {
    dir: [i32; 2],
    left: i32,
    right: i32,
    mode: u32,
    clamp_edges: bool,
    quant: bool,
    weights: Vec<f32>,
    off: [i32; 2],
    color: [f32; 4],
    m: [[f32; 4]; 3],
    alpha: f32,
    /// `P.n` when there are no weights (crop: the downsample factor).
    n: u32,
}

impl Params {
    fn bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(STRIDE as usize);
        let i32s = |b: &mut Vec<u8>, v: &[i32]| v.iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
        i32s(&mut b, &[self.dir[0], self.dir[1], self.left, self.right]);
        let n = if self.weights.is_empty() { self.n } else { self.weights.len() as u32 };
        for v in [self.mode, self.clamp_edges as u32, self.quant as u32, n] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        i32s(&mut b, &[self.off[0], self.off[1], 0, 0]);
        let f32s = |b: &mut Vec<u8>, v: &[f32]| v.iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
        f32s(&mut b, &self.color);
        for row in &self.m {
            f32s(&mut b, row);
        }
        f32s(&mut b, &[self.alpha, 0.0, 0.0, 0.0]);
        let mut w = [0.0f32; 16];
        w[..self.weights.len().min(16)].copy_from_slice(&self.weights[..self.weights.len().min(16)]);
        f32s(&mut b, &w);
        b.resize(STRIDE as usize, 0);
        b
    }
}

/// Which pipeline a pass runs.
#[derive(Clone, Copy)]
enum Kind {
    Conv,
    Shadow,
    Color,
    /// vello output to premultiplied, downsampled (the chain's first pass, `GpuFx::chain`).
    Crop,
    /// Premultiplied half floats to the straight-alpha RGBA8 result.
    Finish,
}

/// A filter chain built once (`GpuFx::chain`): its passes' bind groups and textures. Recording
/// it again costs only the dispatches.
pub(crate) struct Chain {
    steps: Vec<(Kind, wgpu::BindGroup)>,
    w: u32,
    h: u32,
    /// The result (straight alpha).
    pub out: wgpu::Texture,
    temps: Vec<wgpu::Texture>,
    /// Holds the chain's parameters (the bind groups refer to it).
    _ubuf: wgpu::Buffer,
}

/// The 1D passes of a blur of deviation `s` along `dir` (blitz-paint's Kernel, as on the CPU).
fn blur_passes(s: f32, dir: [i32; 2], clamp_edges: bool) -> Vec<Params> {
    match BlurKernel::new(s) {
        BlurKernel::Exact(k) => {
            let r = (k.len() / 2) as i32;
            vec![Params { dir, left: r, right: r, mode: 0, clamp_edges, weights: k, ..Default::default() }]
        }
        BlurKernel::Boxes(boxes) => boxes.iter().map(|&(l, r)| Params { dir, left: l as i32, right: r as i32, mode: 1, clamp_edges, ..Default::default() }).collect(),
    }
}

/// Both axes of a blur, rows first (as the CPU), rounded to 8 bits at the end.
fn blur(s: f32, clamp_edges: bool) -> Vec<Params> {
    let mut v = blur_passes(s, [1, 0], clamp_edges);
    v.extend(blur_passes(s, [0, 1], clamp_edges));
    if let Some(last) = v.last_mut() {
        last.quant = true;
    }
    v
}

impl GpuFx {
    pub fn new(device: &wgpu::Device) -> GpuFx {
        let module = |label, src: &str| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let (ops, fin) = (module("sarko-fx", OPS_WGSL), module("sarko-fx-finish", FINISH_WGSL));
        let uniform = wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let ops_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("sarko-fx"), entries: &[tex_entry(0), tex_entry(1), uniform, store_entry(3, MID)] });
        let finish_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("sarko-fx-finish"), entries: &[tex_entry(0), store_entry(1, U8)] });
        let pipeline = |layout: &wgpu::BindGroupLayout, module: &wgpu::ShaderModule, entry: &str| {
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("sarko-fx"), bind_group_layouts: &[Some(layout)], immediate_size: 0 });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("sarko-fx"),
                layout: Some(&pl),
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        GpuFx {
            conv: pipeline(&ops_layout, &ops, "conv"),
            crop: pipeline(&ops_layout, &ops, "crop"),
            shadow: pipeline(&ops_layout, &ops, "shadow"),
            color: pipeline(&ops_layout, &ops, "color"),
            finish: pipeline(&finish_layout, &fin, "finish"),
            ops_layout,
            finish_layout,
            pool: Vec::new(),
            live: Vec::new(),
            made: HashSet::new(),
            frame: 0,
        }
    }

    /// After a frame was rendered: forget textures not drawn in the last two frames (back to
    /// the pool), reuse the parameter buffer.
    pub fn end_frame(&mut self, vello: &mut vello::Renderer) {
        self.frame += 1;
        let f = self.frame;
        let (keep, drop): (Vec<_>, Vec<_>) = std::mem::take(&mut self.live).into_iter().partition(|(_, _, at)| f - at <= 2);
        for (image, tex, _) in drop {
            vello.unregister_texture(image);
            self.give(tex);
        }
        self.live = keep;
        let live = &self.live;
        self.made.retain(|id| live.iter().any(|l| l.0.data.id() == *id));
        // Backstop for sizes that are not asked for again (a resize, a region scrolled in):
        // oldest out first.
        let mut bytes: u64 = self.pool.iter().map(|(_, t)| texture_bytes(t)).sum();
        let mut old = 0;
        while bytes > POOL_BYTES && old < self.pool.len() {
            bytes -= texture_bytes(&self.pool[old].1);
            old += 1;
        }
        self.pool.drain(..old);
    }

    fn take(&mut self, device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
        if let Some(i) = self.pool.iter().position(|(k, _)| *k == (w, h, format)) {
            return self.pool.remove(i).1;
        }
        Self::create(device, w, h, format)
    }

    fn create(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
        let extra = if format == U8 { wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST } else { wgpu::TextureUsages::empty() };
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sarko-fx"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | extra,
            view_formats: &[],
        })
    }

    /// Drop the pooled (unused) filter textures (Renderer::trim); made again on demand. Live
    /// ones stay: the retained items' frames still bind them.
    pub fn trim(&mut self) {
        self.pool.clear();
    }

    fn give(&mut self, t: wgpu::Texture) {
        self.pool.push(((t.width(), t.height(), t.format()), t));
    }

    /// Bindings of one ops pass: `input`, `aux`, the parameters in `buf` at byte `offset`,
    /// output `out`.
    #[allow(clippy::too_many_arguments)]
    fn ops_bind(&self, device: &wgpu::Device, input: &wgpu::Texture, aux: &wgpu::Texture, buf: &wgpu::Buffer, offset: u64, out: &wgpu::Texture) -> wgpu::BindGroup {
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sarko-fx"),
            layout: &self.ops_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view(input)) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view(aux)) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: buf, offset, size: std::num::NonZeroU64::new(192) }) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view(out)) },
            ],
        })
    }

    /// Build a filter chain once (textures, parameters, bind groups): optionally `crop`
    /// (origin, k) of `src` first (vello's straight alpha to premultiplied, downsampled), else
    /// `src` is premultiplied already; then `ops`; then the straight-alpha RGBA8 `out`.
    /// Recording it again (`record`) costs only the dispatches; `release` gives its textures back.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn chain(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, src: &wgpu::Texture, crop: Option<([i32; 2], f64)>, w: u32, h: u32, ops: &[FilterOp], clamp_edges: bool) -> Chain {
        // The passes as (op index, kind, params); the crop is op "usize::MAX".
        let mut plan: Vec<(usize, Kind, Params)> = Vec::new();
        if let Some((off, k)) = crop {
            plan.push((usize::MAX, Kind::Crop, Params { off, n: (k.round() as u32).max(1), ..Default::default() }));
        }
        for (n, op) in ops.iter().enumerate() {
            match *op {
                FilterOp::Blur(s) if s > 0.0 => plan.extend(blur(s, clamp_edges).into_iter().map(|p| (n, Kind::Conv, p))),
                FilterOp::Blur(_) => {}
                FilterOp::Shadow(dx, dy, s, color) => {
                    // The shadow's blur samples transparent outside (the CPU blurs the alpha so).
                    if s > 0.0 {
                        plan.extend(blur(s, false).into_iter().map(|p| (n, Kind::Conv, p)));
                    }
                    let off = [dx.round() as i32, dy.round() as i32];
                    plan.push((n, Kind::Shadow, Params { off, color, quant: true, ..Default::default() }));
                }
                FilterOp::Color(m, alpha) => plan.push((n, Kind::Color, Params { m, alpha, quant: true, ..Default::default() })),
            }
        }
        let ubuf = uniform_buffer(device, (plan.len().max(1) as u64) * STRIDE);
        let bytes: Vec<u8> = plan.iter().flat_map(|(_, _, p)| p.bytes()).collect();
        if !bytes.is_empty() {
            queue.write_buffer(&ubuf, 0, &bytes);
        }
        let mut steps = Vec::with_capacity(plan.len() + 1);
        let mut temps: Vec<wgpu::Texture> = Vec::new();
        let mut cur: wgpu::Texture = src.clone();
        // The input of the op being run: a drop shadow draws it over the shadow.
        let mut op_input: wgpu::Texture = src.clone();
        for (i, (n, kind, _)) in plan.iter().enumerate() {
            if i == 0 || plan[i - 1].0 != *n {
                op_input = cur.clone();
            }
            // Ping-pong: any intermediate that is neither this pass's input nor the op's input
            // (dispatches in one compute pass are ordered, so reuse within the chain is safe).
            let out = match temps.iter().find(|t| **t != cur && **t != op_input) {
                Some(t) => t.clone(),
                None => {
                    let t = self.take(device, w, h, MID);
                    temps.push(t.clone());
                    t
                }
            };
            // Shadow: `src` is the blurred input (the input itself without a blur), aux the input.
            let (input, aux) = match kind {
                Kind::Shadow => (&cur, &op_input),
                _ => (&cur, &cur),
            };
            steps.push((*kind, self.ops_bind(device, input, aux, &ubuf, i as u64 * STRIDE, &out)));
            cur = out;
        }
        let out = self.take(device, w, h, U8);
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let finish = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sarko-fx-finish"),
            layout: &self.finish_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view(&cur)) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view(&out)) },
            ],
        });
        steps.push((Kind::Finish, finish));
        Chain { steps, w, h, out, temps, _ubuf: ubuf }
    }

    /// Encode a built chain's passes.
    pub(crate) fn record(&self, c: &Chain, enc: &mut wgpu::CommandEncoder) {
        self.record_in(c, &mut enc.begin_compute_pass(&Default::default()));
    }

    /// Encode a built chain's dispatches into an open compute pass (each dispatch is its own
    /// usage scope, so they still run in order).
    pub(crate) fn record_in(&self, c: &Chain, pass: &mut wgpu::ComputePass<'_>) {
        for (kind, bind) in &c.steps {
            pass.set_pipeline(match kind {
                Kind::Conv => &self.conv,
                Kind::Shadow => &self.shadow,
                Kind::Color => &self.color,
                Kind::Crop => &self.crop,
                Kind::Finish => &self.finish,
            });
            pass.set_bind_group(0, bind, &[]);
            pass.dispatch_workgroups(c.w.div_ceil(8), c.h.div_ceil(8), 1);
        }
    }

    /// Give a chain's textures back to the pool (queue order keeps them until its passes ran).
    pub(crate) fn release(&mut self, c: Chain) {
        for t in c.temps {
            self.give(t);
        }
        self.give(c.out);
    }

    /// Draw `image` (a placeholder) from `texture` this frame; both live until unused for two
    /// frames, then the texture goes back to the pool.
    pub(crate) fn bind(&mut self, vello: &mut vello::Renderer, image: ImageData, texture: wgpu::Texture) {
        let base = wgpu::TexelCopyTextureInfoBase { texture: texture.clone(), mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All };
        vello.override_image(&image, Some(base));
        // A stable placeholder (the layer composite) is bound again every frame: its last
        // texture goes back to the pool (queue order keeps it until earlier work read it).
        let id = image.data.id();
        match self.live.iter_mut().find(|(i, _, _)| i.data.id() == id) {
            Some(e) => {
                let old = std::mem::replace(&mut e.1, texture);
                e.2 = self.frame;
                self.give(old);
            }
            None => self.live.push((image, texture, self.frame)),
        }
    }

    /// A new (zeroed) RGBA8 texture, for what the compositor holds across frames. Never from
    /// the pool, so it must not go back there either: drop it (nothing would take it out).
    pub(crate) fn fresh_target(&mut self, device: &wgpu::Device, w: u32, h: u32) -> wgpu::Texture {
        Self::create(device, w, h, U8)
    }

    #[cfg(test)]
    /// Run `ops` on `src` (premultiplied RGBA8, `w` x `h`) into a straight-alpha RGBA8 texture
    /// from the pool, encoded into `enc` (the caller submits). A one-off `chain`.
    #[allow(clippy::too_many_arguments)]
    fn run(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, src: &wgpu::Texture, w: u32, h: u32, ops: &[FilterOp], clamp_edges: bool) -> wgpu::Texture {
        let c = self.chain(device, queue, src, None, w, h, ops, clamp_edges);
        self.record(&c, enc);
        // Later passes in queue order may reuse the intermediates.
        for t in c.temps {
            self.give(t);
        }
        c.out
    }
}

/// A filtered region recorded while painting (main thread), run by the render side
/// (render_gpu.rs, possibly on the render thread): `scene` is the region's content (already
/// through the Mirror: no arena memory), `image` the placeholder the frame's scene draws.
pub struct FxJob {
    pub scene: vello::Scene,
    pub w: u32,
    pub h: u32,
    pub ops: Vec<FilterOp>,
    pub clamp_edges: bool,
    pub image: ImageData,
    /// Filtered images `scene` draws (a content process's job only, ipc/scene.rs).
    pub needs: Vec<Arc<FxJob>>,
}

/// Filters on the GPU; SARKO_GPU_FX=0 keeps them on the CPU (A/B).
pub(crate) fn on() -> bool {
    std::env::var("SARKO_GPU_FX").as_deref() != Ok("0")
}

impl GpuFx {
    /// Render `job`'s region, run its filters, and bind its placeholder image to the result
    /// (a transparent texture if the region could not render).
    pub(crate) fn run_job(&mut self, job: &FxJob, vello: &mut vello::Renderer, guard: &mut crate::render_guard::FrameGuard, device: &wgpu::Device, queue: &wgpu::Queue) {
        let (w, h) = (job.w, job.h);
        let src = self.take(device, w, h, U8);
        let params = vello::RenderParams { base_color: Color::TRANSPARENT, width: w, height: h, antialiasing_method: vello::AaConfig::Area };
        // vello's dynamic buffer sizes, no wait (render_guard.rs); upstream's render_to_texture
        // would bring its fixed ~165 MB buffers into the pool.
        let out = match guard.render(vello, device, queue, &job.scene, &src.create_view(&Default::default()), &params, crate::render_guard::Part::Items) {
            // The filter chain, one submission per region (the next region's vello render may
            // reuse pooled textures, so this region's passes go first in queue order).
            Ok(()) => {
                let mut enc = device.create_command_encoder(&Default::default());
                // vello's straight alpha to the chain's premultiplied colour.
                let c = self.chain(device, queue, &src, Some(([0, 0], 1.0)), w, h, &job.ops, job.clamp_edges);
                guard.begin(&mut enc, crate::render_guard::Part::Filters);
                self.record(&c, &mut enc);
                guard.end(&mut enc);
                queue.submit([enc.finish()]);
                for t in c.temps {
                    self.give(t);
                }
                c.out
            }
            // New textures start zeroed (transparent); pooled ones may hold old pixels.
            Err(_) => device.create_texture(&wgpu::TextureDescriptor {
                label: Some("sarko-fx-blank"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: U8,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            }),
        };
        self.give(src);
        self.bind(vello, job.image.clone(), out);
    }

    /// Have the image of a content process's `job` drawable this frame: its frames come once
    /// and are drawn many times. False: it was still there from an earlier frame.
    pub(crate) fn ensure(&mut self, job: &FxJob, vello: &mut vello::Renderer, guard: &mut crate::render_guard::FrameGuard, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        let id = job.image.data.id();
        if self.made.contains(&id) && self.live.iter().any(|l| l.0.data.id() == id) {
            self.keep(id);
            return false;
        }
        for n in &job.needs {
            self.ensure(n, vello, guard, device, queue);
        }
        self.run_job(job, vello, guard, device, queue);
        self.made.insert(id);
        true
    }

    /// A render overflowed, perhaps one of `ensure`'s: make them all again.
    pub(crate) fn forget_made(&mut self) {
        self.made.clear();
    }

    /// A cached filtered image (blob id) is drawn again this frame: keep its texture.
    pub(crate) fn keep(&mut self, id: u64) {
        let f = self.frame;
        if let Some(e) = self.live.iter_mut().find(|(i, _, _)| i.data.id() == id) {
            e.2 = f;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A premultiplied test pixmap: opaque and translucent shapes, hard edges, a gradient.
    fn pixmap(w: usize, h: usize) -> Vec<u8> {
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let (r, g, b, a): (f32, f32, f32, f32) = if (8..40).contains(&x) && (10..30).contains(&y) {
                    (0.9, 0.2, 0.1, 1.0)
                } else if (x as f32 - 50.0).hypot(y as f32 - 34.0) < 12.0 {
                    (0.1, 0.4, 0.9, 0.6)
                } else if y > 44 {
                    (x as f32 / w as f32, 0.8, 0.3, y as f32 / h as f32 * 0.5)
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                };
                let p = &mut px[(y * w + x) * 4..][..4];
                for (i, v) in [r * a, g * a, b * a, a].into_iter().enumerate() {
                    p[i] = (v * 255.0 + 0.5) as u8;
                }
            }
        }
        px
    }

    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            display: None,
            backends: wgpu::Backends::VULKAN,
            flags: wgpu::InstanceFlags::default(),
            memory_budget_thresholds: Default::default(),
            backend_options: Default::default(),
        });
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
        pollster::block_on(adapter.request_device(&Default::default())).ok()
    }

    /// The GPU chain matches blitz-paint's CPU chain (effects.rs `apply`) within rounding:
    /// blur (exact and box kernels, with and without edge clamping), drop shadow, colour
    /// matrices (saturate, hue-rotate), and a chain of them.
    #[test]
    fn gpu_matches_cpu() {
        let Some((device, queue)) = device() else {
            log::info!(target: "render", "no GPU adapter: skipped");
            return;
        };
        let (w, h) = (72u32, 64u32);
        let input = pixmap(w as usize, h as usize);
        let saturate = |s: f32| -> [[f32; 4]; 3] {
            [
                [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0],
                [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0],
                [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0],
            ]
        };
        let hue = |deg: f32| -> [[f32; 4]; 3] {
            let (c, s) = (deg.to_radians().cos(), deg.to_radians().sin());
            [
                [0.213 + c * 0.787 - s * 0.213, 0.715 - c * 0.715 - s * 0.715, 0.072 - c * 0.072 + s * 0.928, 0.0],
                [0.213 - c * 0.213 + s * 0.143, 0.715 + c * 0.285 + s * 0.140, 0.072 - c * 0.072 - s * 0.283, 0.0],
                [0.213 - c * 0.213 - s * 0.787, 0.715 - c * 0.715 + s * 0.715, 0.072 + c * 0.928 + s * 0.072, 0.0],
            ]
        };
        let cases: Vec<(&str, Vec<FilterOp>, bool)> = vec![
            ("blur 1.5 (exact)", vec![FilterOp::Blur(1.5)], false),
            ("blur 3 (boxes, odd)", vec![FilterOp::Blur(3.0)], false),
            ("blur 5 (boxes) clamped", vec![FilterOp::Blur(5.0)], true),
            ("blur 2.4 (boxes, even)", vec![FilterOp::Blur(2.4)], false),
            ("drop-shadow", vec![FilterOp::Shadow(4.0, 3.0, 3.0, [0.1, 0.0, 0.2, 0.5])], false),
            ("drop-shadow sharp", vec![FilterOp::Shadow(-2.0, 5.0, 0.0, [0.0, 0.0, 0.0, 0.8])], false),
            ("saturate 0.3", vec![FilterOp::Color(saturate(0.3), 1.0)], false),
            ("hue-rotate 90 + opacity", vec![FilterOp::Color(hue(90.0), 0.7)], false),
            ("chain", vec![FilterOp::Blur(2.0), FilterOp::Color(saturate(1.6), 1.0), FilterOp::Shadow(2.0, 2.0, 1.0, [0.0, 0.0, 0.0, 0.6])], false),
        ];
        let mut fx = GpuFx::new(&device);
        let mut failed = Vec::new();
        for (name, ops, clamp) in cases {
            let mut cpu = input.clone();
            blitz_paint::apply_filters(&mut cpu, w as usize, h as usize, &ops, clamp);
            // GPU: upload, run, read the straight-alpha result back.
            let src = fx.take(&device, w, h, U8);
            queue.write_texture(src.as_image_copy(), &input, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None }, src.size());
            let mut enc = device.create_command_encoder(&Default::default());
            let out = fx.run(&device, &queue, &mut enc, &src, w, h, &ops, clamp);
            let stride = (w * 4).next_multiple_of(256);
            let buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (stride * h) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            enc.copy_texture_to_buffer(out.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None } }, out.size());
            queue.submit([enc.finish()]);
            buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            let data = buf.slice(..).get_mapped_range().expect("mapped");
            let (mut worst, mut over) = (0i32, 0usize);
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let g = &data[y * stride as usize + x * 4..][..4];
                    let c = &cpu[(y * w as usize + x) * 4..][..4];
                    // GPU output is straight alpha: premultiply to compare (8-bit, as vello does).
                    let a = g[3] as f32 / 255.0;
                    for i in 0..4 {
                        let gv = if i == 3 { g[3] as i32 } else { (g[i] as f32 * a + 0.5) as i32 };
                        let d = (gv - c[i] as i32).abs();
                        worst = worst.max(d);
                        over += (d > 2) as usize;
                    }
                }
            }
            println!("{name}: max diff {worst}, channels over 2: {over}");
            if worst > 3 || over > 0 {
                failed.push(format!("{name}: max {worst}, {over} channels over 2"));
            }
            drop(data);
            buf.unmap();
            fx.give(src);
            fx.give(out);
        }
        assert!(failed.is_empty(), "GPU and CPU filters differ: {failed:?}");
    }
}
