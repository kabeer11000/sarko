//! Copies drawn on the GPU: blitFramebuffer (color and depth, scaled, flipped, multisample
//! resolve) and generateMipmap. One quad pipeline per source kind and target format; the
//! fragment shader maps its pixel into the source and leaves pixels alone whose source lies
//! outside the read framebuffer (GLES 3.0.6 section 4.3.2). sRGB is filtered in linear space
//! (the views decode and encode).

use super::api::A;
use super::format::Kind;
use super::k::*;
use super::out::{self, GlOut};
use super::pass::{scissor, targets, Color, Ds};
use super::Ctx;
use vello::wgpu;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Src {
    Float,
    Int,
    Uint,
    Depth,
    /// Multisampled depth: sample 0, as GL resolves it.
    DepthMs,
}

const HEAD: &str = r#"
struct B { src: vec4f, dst: vec4f, size: vec2f, linear: f32, pad: f32 }
@group(0) @binding(0) var<uniform> b: B;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
  return vec4f(p * 2.0 - 1.0, 0.0, 1.0);
}
fn at(p: vec4f) -> vec2f {
  let u = b.src.xy + (p.xy - b.dst.xy) * (b.src.zw - b.src.xy) / (b.dst.zw - b.dst.xy);
  if (any(u < vec2f(0.0)) || any(u >= b.size)) { discard; }
  return u;
}
fn inside(p: vec2i) -> vec2i { return clamp(p, vec2i(0), vec2i(b.size) - 1); }
"#;

const FLOAT_FS: &str = r#"
@group(0) @binding(1) var t: texture_2d<f32>;
fn texel(p: vec2i) -> vec4f { return textureLoad(t, inside(p), 0); }
@fragment fn fs(@builtin(position) p: vec4f) -> @location(0) vec4f {
  let u = at(p);
  if (b.linear == 0.0) { return texel(vec2i(floor(u))); }
  let q = u - 0.5;
  let i = vec2i(floor(q));
  let f = fract(q);
  return mix(mix(texel(i), texel(i + vec2i(1, 0)), f.x), mix(texel(i + vec2i(0, 1)), texel(i + vec2i(1, 1)), f.x), f.y);
}
"#;

fn shader(src: Src) -> String {
    let load = |ty: &str, out: &str, value: &str| format!("{HEAD}@group(0) @binding(1) var t: {ty};\n@fragment fn fs(@builtin(position) p: vec4f) -> {out} {{ return textureLoad(t, inside(vec2i(floor(at(p)))), 0){value}; }}\n");
    match src {
        Src::Float => format!("{HEAD}{FLOAT_FS}"),
        Src::Int => load("texture_2d<i32>", "@location(0) vec4i", ""),
        Src::Uint => load("texture_2d<u32>", "@location(0) vec4u", ""),
        Src::Depth => load("texture_depth_2d", "@builtin(frag_depth) f32", ""),
        Src::DepthMs => load("texture_depth_multisampled_2d", "@builtin(frag_depth) f32", ""),
    }
}

/// Where a quad draws.
struct Dst<'a> {
    view: &'a wgpu::TextureView,
    slice: Option<u32>,
    format: wgpu::TextureFormat,
    samples: u32,
    mask: wgpu::ColorWrites,
}

/// Source and destination corners (x0, y0, x1, y1), the readable source size, the filter, and
/// the destination pixels to touch.
struct Map {
    src: [f32; 4],
    dst: [f32; 4],
    size: (u32, u32),
    linear: bool,
    rect: [u32; 4],
}

fn pipeline(o: &mut GlOut, src: Src, d: &Dst) -> (wgpu::RenderPipeline, wgpu::BindGroupLayout) {
    let key = out::hash_of(&("blit", src, d.format, d.samples, d.mask.bits()));
    if let Some(p) = o.pipelines.get(&key) {
        return p.clone();
    }
    let dev = &o.dev.device;
    let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("webgl blit"), source: wgpu::ShaderSource::Wgsl(shader(src).into()) });
    let sample_type = match src {
        Src::Float => wgpu::TextureSampleType::Float { filterable: false },
        Src::Int => wgpu::TextureSampleType::Sint,
        Src::Uint => wgpu::TextureSampleType::Uint,
        Src::Depth | Src::DepthMs => wgpu::TextureSampleType::Depth,
    };
    let layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
            wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: src == Src::DepthMs }, count: None },
        ],
    });
    let pl = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
    let depth = matches!(src, Src::Depth | Src::DepthMs);
    let color = [(!depth).then_some(wgpu::ColorTargetState { format: d.format, blend: None, write_mask: d.mask })];
    let pipe = dev.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("webgl blit"),
        layout: Some(&pl),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: depth.then(|| wgpu::DepthStencilState { format: d.format, depth_write_enabled: Some(true), depth_compare: Some(wgpu::CompareFunction::Always), stencil: Default::default(), bias: Default::default() }),
        multisample: wgpu::MultisampleState { count: d.samples, ..Default::default() },
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: if depth { &[] } else { &color } }),
        multiview_mask: None,
        cache: None,
    });
    o.pipelines.insert(key, (pipe.clone(), layout.clone()));
    (pipe, layout)
}

fn quad(o: &mut GlOut, src: Src, view: &wgpu::TextureView, d: &Dst, m: &Map) {
    let (pipe, layout) = pipeline(o, src, d);
    let vals = m.src.into_iter().chain(m.dst).chain([m.size.0 as f32, m.size.1 as f32, m.linear as u8 as f32, 0.0]);
    let bytes: Vec<u8> = vals.flat_map(f32::to_le_bytes).collect();
    let off = o.ring_write(&bytes, 256);
    let bg = o.dev.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &o.ring, offset: off, size: std::num::NonZeroU64::new(bytes.len() as u64) }) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
        ],
    });
    let depth = matches!(src, Src::Depth | Src::DepthMs);
    let keep = wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store };
    let color = [Some(wgpu::RenderPassColorAttachment { view: d.view, depth_slice: d.slice, resolve_target: None, ops: keep })];
    let mut p = o.encoder().begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("webgl blit"),
        color_attachments: if depth { &[] } else { &color },
        depth_stencil_attachment: depth.then(|| wgpu::RenderPassDepthStencilAttachment {
            view: d.view,
            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
            stencil_ops: d.format.has_stencil_aspect().then_some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    p.set_pipeline(&pipe);
    p.set_bind_group(0, &bg, &[]);
    p.set_scissor_rect(m.rect[0], m.rect[1], m.rect[2], m.rect[3]);
    p.draw(0..3, 0..1);
}

/// Resolve a multisampled view into a single-sampled one of the same size and format.
pub fn resolve(o: &mut GlOut, ms: &wgpu::TextureView, into: &wgpu::TextureView) {
    o.encoder().begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("webgl resolve"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: ms, depth_slice: None, resolve_target: Some(into), ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
}

/// Draw all of the RGBA8 texture `from` onto the multisampled `to` (a revived drawing buffer).
pub fn spread(o: &mut GlOut, from: &wgpu::Texture, to: &wgpu::Texture) {
    let (w, h) = (from.width(), from.height());
    let all = [0.0, 0.0, w as f32, h as f32];
    let (src, view) = (from.create_view(&Default::default()), to.create_view(&Default::default()));
    let d = Dst { view: &view, slice: None, format: to.format(), samples: to.sample_count(), mask: wgpu::ColorWrites::ALL };
    quad(o, Src::Float, &src, &d, &Map { src: all, dst: all, size: (w, h), linear: false, rect: [0, 0, w, h] });
}

/// A color image as a sampled single-sampled 2D view: multisampled ones are resolved and slices
/// of 3D textures copied into a scratch texture first.
fn flat(o: &mut GlOut, col: &Color) -> wgpu::TextureView {
    if col.tex.sample_count() == 1 && col.slice.is_none() {
        return col.view.clone();
    }
    let size = col.tex.size().mip_level_size(col.level, wgpu::TextureDimension::D2);
    let (w, h) = (size.width, size.height);
    let tex = o.scratch.entry((col.format, w, h)).or_insert_with(|| {
        o.dev.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("webgl scratch"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: col.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    });
    let tex = tex.clone();
    let view = tex.create_view(&Default::default());
    if col.tex.sample_count() > 1 {
        resolve(o, &col.view, &view);
    } else {
        let from = wgpu::TexelCopyTextureInfo { texture: &col.tex, mip_level: col.level, origin: wgpu::Origin3d { x: 0, y: 0, z: col.layer }, aspect: wgpu::TextureAspect::All };
        o.encoder().copy_texture_to_texture(from, tex.as_image_copy(), wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 });
    }
    view
}

/// blitFramebuffer (validated by draw.rs `blit_check`).
/// ponytail: stencil is copied only with an unscaled whole-image blit between single-sampled
/// buffers (WebGPU shaders cannot write stencil).
pub fn blit(o: &mut GlOut, c: &mut Ctx, a: &A) {
    let s = [a.i(0), a.i(1), a.i(2), a.i(3)];
    let d = [a.i(4), a.i(5), a.i(6), a.i(7)];
    let (mask, linear) = (a.u(8), a.u(9) == LINEAR);
    if d[0] == d[2] || d[1] == d[3] || s[0] == s[2] || s[1] == s[3] {
        return;
    }
    let (Some(read), Some(t)) = (targets(o, c, true), targets(o, c, false)) else { return };
    let Some([cx, cy, cw, ch]) = scissor(c, t.size) else { return };
    let (x0, y0) = (d[0].min(d[2]).max(cx as i32), d[1].min(d[3]).max(cy as i32));
    let (x1, y1) = (d[0].max(d[2]).min((cx + cw) as i32), d[1].max(d[3]).min((cy + ch) as i32));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let map = Map { src: s.map(|v| v as f32), dst: d.map(|v| v as f32), size: read.size, linear, rect: [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32] };
    // The whole of both framebuffers, one to one.
    let whole = s == d && s == [0, 0, read.size.0 as i32, read.size.1 as i32] && read.size == t.size && map.rect == [0, 0, t.size.0, t.size.1];
    let level_size = |tex: &wgpu::Texture, level: u32| ((tex.width() >> level).max(1), (tex.height() >> level).max(1));
    if let Some(Some(src)) = read.colors.first().filter(|_| mask & COLOR_BUFFER_BIT != 0) {
        let exact = whole && level_size(&src.tex, src.level) == read.size;
        let mut view = None;
        for col in t.colors.iter().flatten() {
            let direct = exact && src.tex.sample_count() > 1 && t.samples == 1 && col.slice.is_none() && col.format == src.format && !t.default && level_size(&col.tex, col.level) == t.size;
            if direct {
                resolve(o, &src.view, &col.view);
                continue;
            }
            let kind = match src.kind {
                Kind::Int => Src::Int,
                Kind::Uint => Src::Uint,
                _ => Src::Float,
            };
            let v = view.get_or_insert_with(|| flat(o, src)).clone();
            let write = if t.default && !c.attrs.alpha { wgpu::ColorWrites::COLOR } else { wgpu::ColorWrites::ALL };
            quad(o, kind, &v, &Dst { view: &col.view, slice: col.slice, format: col.format, samples: t.samples, mask: write }, &map);
        }
    }
    let (Some(from), Some(to)) = (&read.ds, &t.ds) else { return };
    let (depth, stencil) = (mask & DEPTH_BUFFER_BIT != 0 && from.format.has_depth_aspect() && to.format.has_depth_aspect(), mask & STENCIL_BUFFER_BIT != 0 && from.format.has_stencil_aspect());
    let whole = whole && from.format == to.format && level_size(&from.tex, from.level) == read.size && level_size(&to.tex, to.level) == t.size;
    if whole && read.samples == 1 && t.samples == 1 && (depth || !from.format.has_depth_aspect()) && (stencil || !from.format.has_stencil_aspect()) && (depth || stencil) {
        fn image(x: &Ds) -> wgpu::TexelCopyTextureInfo<'_> {
            wgpu::TexelCopyTextureInfo { texture: &x.tex, mip_level: x.level, origin: wgpu::Origin3d { x: 0, y: 0, z: x.layer }, aspect: wgpu::TextureAspect::All }
        }
        o.encoder().copy_texture_to_texture(image(from), image(to), wgpu::Extent3d { width: t.size.0, height: t.size.1, depth_or_array_layers: 1 });
    } else if depth {
        let view = from.tex.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2),
            aspect: wgpu::TextureAspect::DepthOnly,
            base_mip_level: from.level,
            mip_level_count: Some(1),
            base_array_layer: from.layer,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let src = if from.tex.sample_count() > 1 { Src::DepthMs } else { Src::Depth };
        quad(o, src, &view, &Dst { view: &to.view, slice: None, format: to.format, samples: t.samples, mask: wgpu::ColorWrites::empty() }, &map);
    }
}

/// generateMipmap: every level is the one above it, averaged 2x2.
/// ponytail: 3D textures and formats WebGPU cannot render to keep their levels as uploaded.
pub fn generate_mipmap(slot: usize, ctx: u32, c: &mut Ctx, id: u32) {
    out::with(slot, ctx, c, |o, c| {
        let Some(tex) = o.texture(c, id) else { return };
        if tex.dimension() == wgpu::TextureDimension::D3 || !tex.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT) {
            return;
        }
        let mut passes = 0;
        for layer in 0..tex.depth_or_array_layers() {
            // The driver keeps memory for every pass of a batch: 3500 for the mips of a few
            // arrays held 1 GB for good. In small batches the passes reuse it.
            passes += tex.mip_level_count();
            if passes > 64 {
                passes = 0;
                o.submit();
            }
            let view = |level: u32| {
                tex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2), base_mip_level: level, mip_level_count: Some(1), base_array_layer: layer, array_layer_count: Some(1), ..Default::default() })
            };
            let mut above = view(0);
            for level in 1..tex.mip_level_count() {
                let (w, h) = ((tex.width() >> (level - 1)).max(1), (tex.height() >> (level - 1)).max(1));
                let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
                let next = view(level);
                let m = Map { src: [0.0, 0.0, w as f32, h as f32], dst: [0.0, 0.0, nw as f32, nh as f32], size: (w, h), linear: true, rect: [0, 0, nw, nh] };
                quad(o, Src::Float, &above, &Dst { view: &next, slice: None, format: tex.format(), samples: 1, mask: wgpu::ColorWrites::ALL }, &m);
                above = next;
            }
        }
    });
}
