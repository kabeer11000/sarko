//! Framebuffer targets (default or attachments) as wgpu views, clears (load-op or a quad that
//! honours scissor and masks), readPixels, blitFramebuffer and the RGBA reads of copyTexImage.

use super::api::A;
use super::api_tex::{att_image, status};
use super::format::{self, Kind};
use super::k::*;
use super::out::{self, GlOut};
use super::{Att, Ctx};
use crate::js::Ret;
use vello::wgpu;

pub struct Color {
    pub view: wgpu::TextureView,
    pub tex: wgpu::Texture,
    pub format: wgpu::TextureFormat,
    pub kind: Kind,
    pub level: u32,
    pub layer: u32,
    pub slice: Option<u32>,
}

pub struct Targets {
    /// By draw buffer index; None: NONE or nothing attached.
    pub colors: Vec<Option<Color>>,
    pub ds: Option<(wgpu::TextureView, wgpu::TextureFormat)>,
    pub size: (u32, u32),
    pub default: bool,
}

pub fn kind_of(f: wgpu::TextureFormat) -> Kind {
    use wgpu::TextureSampleType as S;
    match f.sample_type(None, None) {
        Some(S::Sint) => Kind::Int,
        Some(S::Uint) => Kind::Uint,
        Some(S::Depth) => Kind::Depth,
        _ => Kind::Float,
    }
}

fn att_view(o: &mut GlOut, c: &mut Ctx, a: &Att) -> Option<(wgpu::Texture, wgpu::TextureView, Option<u32>)> {
    let tex = if a.kind == RENDERBUFFER { o.renderbuffer(c, a.id)? } else { o.texture(c, a.id)? };
    if a.level >= tex.mip_level_count() {
        return None;
    }
    let three = tex.dimension() == wgpu::TextureDimension::D3;
    let view = tex.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(if three { wgpu::TextureViewDimension::D3 } else { wgpu::TextureViewDimension::D2 }),
        base_mip_level: a.level,
        mip_level_count: Some(1),
        base_array_layer: if three { 0 } else { a.layer },
        array_layer_count: Some(1),
        ..Default::default()
    });
    Some((tex, view, three.then_some(a.layer)))
}

/// The draw (`read == false`) or read framebuffer's targets.
pub fn targets(o: &mut GlOut, c: &mut Ctx, read: bool) -> Option<Targets> {
    let fb = if read { c.read_fb } else { c.draw_fb };
    if fb == 0 {
        let (color, ds) = o.default_fb(c);
        let buf = if read { c.default_read_buf } else { c.default_draw_buf };
        let col = (buf != NONE).then(|| Color { view: color.create_view(&Default::default()), format: color.format(), tex: color.clone(), kind: Kind::Float, level: 0, layer: 0, slice: None });
        let ds = ds.map(|t| (t.create_view(&Default::default()), t.format()));
        return Some(Targets { colors: vec![col], ds, size: (color.width(), color.height()), default: true });
    }
    let fbo = c.fbs.get(&fb)?;
    let bufs: Vec<u32> = if read { vec![fbo.read_buf] } else { fbo.draw_bufs.clone() };
    let atts: Vec<Option<Att>> = bufs.iter().map(|b| (*b != NONE).then(|| fbo.att.get(b).copied()).flatten()).collect();
    let ds_att = fbo.att.get(&DEPTH_ATTACHMENT).or(fbo.att.get(&STENCIL_ATTACHMENT)).copied();
    let mut size = (u32::MAX, u32::MAX);
    for a in fbo.att.values() {
        if let Some((_, w, h, _)) = att_image(c, a) {
            size = (size.0.min(w), size.1.min(h));
        }
    }
    let mut colors = Vec::new();
    for a in atts {
        colors.push(a.and_then(|a| {
            let (tex, view, slice) = att_view(o, c, &a)?;
            Some(Color { view, format: tex.format(), kind: kind_of(tex.format()), tex, level: a.level, layer: a.layer, slice })
        }));
    }
    let ds = ds_att.and_then(|a| att_view(o, c, &a)).map(|(t, v, _)| (v, t.format()));
    (size.0 != u32::MAX).then_some(Targets { colors, ds, size, default: false })
}

/// The color kind of the read buffer (None: incomplete framebuffer or NONE).
pub fn read_format(c: &Ctx) -> Option<Kind> {
    if c.read_fb == 0 {
        return (c.default_read_buf != NONE).then_some(Kind::Float);
    }
    if status(c, c.read_fb) != FRAMEBUFFER_COMPLETE {
        return None;
    }
    let fbo = c.fbs.get(&c.read_fb)?;
    let a = fbo.att.get(&fbo.read_buf)?;
    att_image(c, a).map(|i| match i.0.kind {
        Kind::Int => Kind::Int,
        Kind::Uint => Kind::Uint,
        _ => Kind::Float,
    })
}

/// Scissor rectangle clamped to the framebuffer (None: nothing to draw).
pub fn scissor(c: &Ctx, size: (u32, u32)) -> Option<[u32; 4]> {
    let full = [0, 0, size.0 as i32, size.1 as i32];
    let s = if c.raster.caps & super::cap_bit(SCISSOR_TEST).unwrap_or(0) != 0 { c.raster.scissor } else { full };
    let x0 = s[0].max(0);
    let y0 = s[1].max(0);
    let x1 = (s[0] + s[2]).min(size.0 as i32);
    let y1 = (s[1] + s[3]).min(size.1 as i32);
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
}

/// A clear value per color target (None: leave it), depth, stencil.
pub struct ClearVals {
    pub colors: Vec<Option<[f64; 4]>>,
    pub depth: Option<f32>,
    pub stencil: Option<u32>,
}

const QUAD: &str = r#"
struct C { f: vec4f, i: vec4i, u: vec4u, depth: vec4f }
@group(0) @binding(0) var<uniform> c: C;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
  return vec4f(p * 2.0 - 1.0, c.depth.x, 1.0);
}
"#;

/// Clear the draw framebuffer's targets within the scissor, honouring masks.
pub fn clear(o: &mut GlOut, c: &mut Ctx, t: &Targets, v: &ClearVals) {
    let Some(rect) = scissor(c, t.size) else { return };
    let r = c.raster;
    let full_rect = rect == [0, 0, t.size.0, t.size.1];
    let alpha_mask = !t.default || c.attrs.alpha;
    let mask = r.color_mask;
    let full_color = mask[0] && mask[1] && mask[2] && (mask[3] || !alpha_mask);
    let st_mask = r.stencil[0].writemask & 0xff;
    let ds_has_stencil = t.ds.as_ref().is_some_and(|d| d.1.has_stencil_aspect());
    let ds_has_depth = t.ds.as_ref().is_some_and(|d| d.1.has_depth_aspect());
    let simple = full_rect && full_color && (v.stencil.is_none() || st_mask == 0xff) && (v.depth.is_none() || r.depth_mask);
    let enc_targets: Vec<Option<wgpu::RenderPassColorAttachment>> = t
        .colors
        .iter()
        .zip(v.colors.iter().chain(std::iter::repeat(&None)))
        .map(|(col, val)| {
            col.as_ref().map(|col| {
                let load = match (simple, val) {
                    (true, Some(x)) => {
                        let a = if t.default && !c.attrs.alpha { 1.0 } else { x[3] };
                        wgpu::LoadOp::Clear(wgpu::Color { r: x[0], g: x[1], b: x[2], a })
                    }
                    _ => wgpu::LoadOp::Load,
                };
                wgpu::RenderPassColorAttachment { view: &col.view, depth_slice: col.slice, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } }
            })
        })
        .collect();
    let depth_load = match (simple, v.depth) {
        (true, Some(d)) if r.depth_mask => wgpu::LoadOp::Clear(d),
        _ => wgpu::LoadOp::Load,
    };
    let stencil_load = match (simple, v.stencil) {
        (true, Some(s)) => wgpu::LoadOp::Clear(s),
        _ => wgpu::LoadOp::Load,
    };
    let quad = if simple { None } else { Some(quad_pipeline(o, c, t, v)) };
    let uniform = quad.as_ref().map(|_| {
        let first = v.colors.iter().flatten().next().copied().unwrap_or([0.0; 4]);
        let mut b = Vec::with_capacity(64);
        first.iter().for_each(|x| b.extend_from_slice(&(*x as f32).to_le_bytes()));
        first.iter().for_each(|x| b.extend_from_slice(&(*x as i32).to_le_bytes()));
        first.iter().for_each(|x| b.extend_from_slice(&(*x as u32).to_le_bytes()));
        b.extend_from_slice(&v.depth.unwrap_or(0.0).to_le_bytes());
        b.extend_from_slice(&[0; 12]);
        o.ring_write(&b, 256)
    });
    let bg = quad.as_ref().zip(uniform).map(|((_, layout), off)| {
        o.dev.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &o.ring, offset: off, size: std::num::NonZeroU64::new(64) }) }],
        })
    });
    let enc = o.encoder();
    let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("webgl clear"),
        color_attachments: &enc_targets,
        depth_stencil_attachment: t.ds.as_ref().map(|(view, _)| wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: ds_has_depth.then_some(wgpu::Operations { load: depth_load, store: wgpu::StoreOp::Store }),
            stencil_ops: ds_has_stencil.then_some(wgpu::Operations { load: stencil_load, store: wgpu::StoreOp::Store }),
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    if let (Some((pipe, _)), Some(bg)) = (&quad, &bg) {
        pass.set_pipeline(pipe);
        pass.set_bind_group(0, bg, &[]);
        pass.set_scissor_rect(rect[0], rect[1], rect[2], rect[3]);
        pass.set_stencil_reference(v.stencil.unwrap_or(0));
        pass.draw(0..3, 0..1);
    }
}

/// The clear quad's pipeline for these targets and masks.
fn quad_pipeline(o: &mut GlOut, c: &Ctx, t: &Targets, v: &ClearVals) -> (wgpu::RenderPipeline, wgpu::BindGroupLayout) {
    use std::hash::{Hash, Hasher};
    let r = c.raster;
    let alpha_ok = !t.default || c.attrs.alpha;
    let mut mask = wgpu::ColorWrites::empty();
    for (i, b) in [wgpu::ColorWrites::RED, wgpu::ColorWrites::GREEN, wgpu::ColorWrites::BLUE, wgpu::ColorWrites::ALPHA].into_iter().enumerate() {
        if r.color_mask[i] && (i < 3 || alpha_ok) {
            mask |= b;
        }
    }
    let targets: Vec<Option<wgpu::ColorTargetState>> = t
        .colors
        .iter()
        .enumerate()
        .map(|(i, col)| col.as_ref().map(|col| wgpu::ColorTargetState { format: col.format, blend: None, write_mask: if v.colors.get(i).is_some_and(Option::is_some) { mask } else { wgpu::ColorWrites::empty() } }))
        .collect();
    let ds = t.ds.as_ref().map(|(_, f)| {
        let st = wgpu::StencilFaceState { compare: wgpu::CompareFunction::Always, fail_op: wgpu::StencilOperation::Keep, depth_fail_op: wgpu::StencilOperation::Keep, pass_op: wgpu::StencilOperation::Replace };
        wgpu::DepthStencilState {
            format: *f,
            depth_write_enabled: Some(v.depth.is_some() && r.depth_mask && f.has_depth_aspect()),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: if f.has_stencil_aspect() { wgpu::StencilState { front: st, back: st, read_mask: 0xff, write_mask: if v.stencil.is_some() { r.stencil[0].writemask & 0xff } else { 0 } } } else { Default::default() },
            bias: Default::default(),
        }
    });
    let mut h = std::collections::hash_map::DefaultHasher::new();
    "clear".hash(&mut h);
    for tg in &targets {
        tg.as_ref().map(|t| (format!("{:?}", t.format), t.write_mask.bits())).hash(&mut h);
    }
    format!("{ds:?}").hash(&mut h);
    let key = h.finish();
    if let Some(p) = o.pipelines.get(&key) {
        return p.clone();
    }
    // Fragment outputs typed per target (float, int, uint clear values).
    let (mut decl, mut body) = (String::new(), String::new());
    for (i, col) in t.colors.iter().enumerate() {
        if let Some(col) = col {
            let (ty, field) = match col.kind {
                Kind::Int => ("vec4i", "i"),
                Kind::Uint => ("vec4u", "u"),
                _ => ("vec4f", "f"),
            };
            decl.push_str(&format!(" @location({i}) o{i}: {ty},"));
            body.push_str(&format!(" o.o{i} = c.{field};"));
        }
    }
    let src = if decl.is_empty() { format!("{QUAD}@fragment fn fs() {{}}\n") } else { format!("{QUAD}struct O {{{decl} }}\n@fragment fn fs() -> O {{ var o: O;{body} return o; }}\n") };
    let module = o.dev.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("webgl clear"), source: wgpu::ShaderSource::Wgsl(src.into()) });
    let layout = o.dev.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None }],
    });
    let pl = o.dev.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
    let pipe = o.dev.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("webgl clear"),
        layout: Some(&pl),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: ds,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &targets }),
        multiview_mask: None,
        cache: None,
    });
    o.pipelines.insert(key, (pipe.clone(), layout.clone()));
    (pipe, layout)
}

/// One color target's pixels in a region (clamped to the target), raw texels plus the format.
fn read_target(o: &mut GlOut, col: &Color, x: u32, y: u32, w: u32, h: u32) -> Option<(Vec<u8>, u32)> {
    o.flush();
    let layer = if col.slice.is_some() { col.layer } else { col.layer.min(col.tex.depth_or_array_layers().saturating_sub(1)) };
    super::super::readback::read_region(&o.dev, &col.tex, col.level, layer, x, y, w, h, wgpu::TextureAspect::All)
}

/// RGBA8 of a read-framebuffer region (copyTexImage); outside the framebuffer: zeros.
pub fn read_rgba(o: &mut GlOut, c: &mut Ctx, x: i32, y: i32, w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    let Some(t) = targets(o, c, true) else { return out };
    let Some(Some(col)) = t.colors.into_iter().next() else { return out };
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w as i32).min(t.size.0 as i32), (y + h as i32).min(t.size.1 as i32));
    if x1 <= x0 || y1 <= y0 {
        return out;
    }
    let (rw, rh) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let Some((px, bpp)) = read_target(o, &col, x0 as u32, y0 as u32, rw, rh) else { return out };
    let alpha_one = t.default && !c.attrs.alpha;
    for row in 0..rh {
        for colx in 0..rw {
            let s = ((row * rw + colx) * bpp) as usize;
            let d = ((((y0 - y) as u32 + row) * w + (x0 - x) as u32 + colx) * 4) as usize;
            let mut rgba = texel_rgba8(col.format, &px[s..s + bpp as usize]);
            if alpha_one {
                rgba[3] = 255;
            }
            out[d..d + 4].copy_from_slice(&rgba);
        }
    }
    out
}

fn texel_rgba8(f: wgpu::TextureFormat, p: &[u8]) -> [u8; 4] {
    use wgpu::TextureFormat as T;
    let fl = |i: usize| (f32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    match f {
        T::Rgba8Unorm | T::Rgba8UnormSrgb => [p[0], p[1], p[2], p[3]],
        T::Bgra8Unorm | T::Bgra8UnormSrgb => [p[2], p[1], p[0], p[3]],
        T::Rg8Unorm => [p[0], p[1], 0, 255],
        T::R8Unorm => [p[0], 0, 0, 255],
        T::Rgba32Float => [fl(0), fl(4), fl(8), fl(12)],
        _ => [0, 0, 0, 255],
    }
}

/// readPixels(x, y, w, h, format, type, destination bytes, destination offset in bytes):
/// the destination with the region written per the pack state.
pub fn read_pixels(o: &mut GlOut, c: &mut Ctx, a: &A) -> Ret {
    let (x, y, w, h, fmt_, ty) = (a.i(0), a.i(1), a.i(2), a.i(3), a.u(4), a.u(5));
    let mut dest = a.bytes(6).to_vec();
    let off = a.n(7) as usize;
    let Some(kind) = read_format(c) else {
        c.error(if c.read_fb != 0 && status(c, c.read_fb) != FRAMEBUFFER_COMPLETE { INVALID_FRAMEBUFFER_OPERATION } else { INVALID_OPERATION });
        return Ret::Null;
    };
    let ok = match kind {
        Kind::Int => fmt_ == RGBA_INTEGER && ty == INT,
        Kind::Uint => fmt_ == RGBA_INTEGER && ty == UNSIGNED_INT,
        _ => fmt_ == RGBA && (ty == UNSIGNED_BYTE || (ty == FLOAT && c.v2)),
    };
    if format::pixel_bytes(fmt_, ty).is_none() {
        c.error(INVALID_ENUM);
        return Ret::Null;
    }
    if !ok {
        c.error(INVALID_OPERATION);
        return Ret::Null;
    }
    if w < 0 || h < 0 {
        c.error(INVALID_VALUE);
        return Ret::Null;
    }
    let bpp = format::pixel_bytes(fmt_, ty).unwrap_or(4);
    let need = format::client_size(&c.pack, bpp, w as u32, h as u32, 1) as usize;
    if off + need > dest.len() {
        c.error(INVALID_OPERATION);
        return Ret::Null;
    }
    let Some(t) = targets(o, c, true) else { return Ret::Null };
    let Some(Some(col)) = t.colors.into_iter().next() else { return Ret::Bytes(dest) };
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w).min(t.size.0 as i32), (y + h).min(t.size.1 as i32));
    if x1 <= x0 || y1 <= y0 {
        return Ret::Bytes(dest);
    }
    let (rw, rh) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let Some((px, tb)) = read_target(o, &col, x0 as u32, y0 as u32, rw, rh) else { return Ret::Bytes(dest) };
    let row = format::row_stride(&c.pack, bpp, w as u32) as usize;
    let alpha_one = t.default && !c.attrs.alpha;
    for r in 0..rh as usize {
        for cx in 0..rw as usize {
            let s = &px[(r * rw as usize + cx) * tb as usize..][..tb as usize];
            let dy = (y0 - y) as usize + r + c.pack.skip_rows as usize;
            let dx = (x0 - x) as usize + cx + c.pack.skip_pixels as usize;
            let d = off + dy * row + dx * bpp as usize;
            let Some(dst) = dest.get_mut(d..d + bpp as usize) else { continue };
            match (ty, col.format) {
                (UNSIGNED_BYTE, f) => {
                    let mut p = texel_rgba8(f, s);
                    if alpha_one {
                        p[3] = 255;
                    }
                    dst.copy_from_slice(&p);
                }
                (FLOAT, f) => {
                    let v: [f32; 4] = match f {
                        wgpu::TextureFormat::Rgba32Float => [0, 4, 8, 12].map(|i| f32::from_le_bytes([s[i], s[i + 1], s[i + 2], s[i + 3]])),
                        wgpu::TextureFormat::R32Float => [f32::from_le_bytes([s[0], s[1], s[2], s[3]]), 0.0, 0.0, 1.0],
                        wgpu::TextureFormat::Rg32Float => [f32::from_le_bytes([s[0], s[1], s[2], s[3]]), f32::from_le_bytes([s[4], s[5], s[6], s[7]]), 0.0, 1.0],
                        _ => texel_rgba8(f, s).map(|b| b as f32 / 255.0),
                    };
                    for (i, x) in v.iter().enumerate() {
                        dst[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
                    }
                }
                _ => {
                    // RGBA_INTEGER: 32-bit components (narrower formats widened).
                    let n = col.format.components() as usize;
                    let cb = tb as usize / n.max(1);
                    for i in 0..4 {
                        let v: u32 = if i < n {
                            let b = &s[i * cb..i * cb + cb];
                            match (cb, kind) {
                                (1, Kind::Int) => b[0] as i8 as i32 as u32,
                                (1, _) => b[0] as u32,
                                (2, Kind::Int) => i16::from_le_bytes([b[0], b[1]]) as i32 as u32,
                                (2, _) => u16::from_le_bytes([b[0], b[1]]) as u32,
                                _ => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                            }
                        } else if i == 3 {
                            1
                        } else {
                            0
                        };
                        dst[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                    }
                }
            }
        }
    }
    Ret::Bytes(dest)
}

/// blitFramebuffer, color only (ponytail: CPU sampling through RGBA8; depth/stencil are not
/// blitted). Pixels whose source lies outside the read buffer stay untouched (GLES 3.0.6
/// section 4.3.2); sRGB sources are filtered in linear space.
pub fn blit(o: &mut GlOut, c: &mut Ctx, a: &A) {
    let s = [a.i(0), a.i(1), a.i(2), a.i(3)].map(f64::from);
    let d = [a.i(4), a.i(5), a.i(6), a.i(7)];
    let mask = a.u(8);
    let linear = a.u(9) == LINEAR;
    if mask & COLOR_BUFFER_BIT == 0 || d[0] == d[2] || d[1] == d[3] {
        return;
    }
    let Some(read) = targets(o, c, true) else { return };
    let Some(Some(src_col)) = read.colors.into_iter().next() else { return };
    let (rw, rh) = (f64::from(read.size.0), f64::from(read.size.1));
    let Some(t) = targets(o, c, false) else { return };
    let Some([sx, sy, sw, sh]) = scissor(c, t.size) else { return };
    // Source coordinate of destination pixel centre `p` on one axis.
    let map = |p: i32, d0: i32, d1: i32, s0: f64, s1: f64| s0 + (f64::from(p - d0) + 0.5) * (s1 - s0) / f64::from(d1 - d0);
    // The destination pixels in [lo, hi) with a source inside [0, size): one interval.
    let span = |lo: i32, hi: i32, d0: i32, d1: i32, s0: f64, s1: f64, size: f64| {
        let inside = |p: &i32| (0.0..size).contains(&map(*p, d0, d1, s0, s1));
        let first = (lo..hi).find(inside)?;
        let last = (first..hi).rev().find(inside)?;
        Some((first, last + 1))
    };
    let (sx0, sy0) = (sx as i32, sy as i32);
    let Some((cx0, cx1)) = span(d[0].min(d[2]).max(sx0), d[0].max(d[2]).min(sx0 + sw as i32), d[0], d[2], s[0], s[2], rw) else { return };
    let Some((cy0, cy1)) = span(d[1].min(d[3]).max(sy0), d[1].max(d[3]).min(sy0 + sh as i32), d[1], d[3], s[1], s[3], rh) else { return };
    // The source texels the samples touch.
    let bx = (s[0].min(s[2]) - 1.0).max(0.0) as i32;
    let by = (s[1].min(s[3]) - 1.0).max(0.0) as i32;
    let bw = ((s[0].max(s[2]) + 1.0).min(rw) as i32 - bx).max(0) as u32;
    let bh = ((s[1].max(s[3]) + 1.0).min(rh) as i32 - by).max(0) as u32;
    if bw == 0 || bh == 0 {
        return;
    }
    let src = read_rgba(o, c, bx, by, bw, bh);
    let texel = |x: i32, y: i32| {
        let x = (x - bx).clamp(0, bw as i32 - 1) as usize;
        let y = (y - by).clamp(0, bh as i32 - 1) as usize;
        let i = (y * bw as usize + x) * 4;
        [src[i], src[i + 1], src[i + 2], src[i + 3]]
    };
    let src_srgb = src_col.format.is_srgb();
    let decode: [f32; 256] = std::array::from_fn(|v| {
        let v = v as f32 / 255.0;
        if !src_srgb {
            v
        } else if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    let (w, h) = ((cx1 - cx0) as u32, (cy1 - cy0) as u32);
    o.flush();
    for col in t.colors.iter().flatten() {
        if !matches!(col.format, wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb) {
            continue;
        }
        let dst_srgb = col.format.is_srgb();
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in cy0..cy1 {
            let v = map(y, d[1], d[3], s[1], s[3]);
            for x in cx0..cx1 {
                let u = map(x, d[0], d[2], s[0], s[2]);
                if !linear && src_srgb == dst_srgb {
                    px.extend_from_slice(&texel(u.floor() as i32, v.floor() as i32));
                    continue;
                }
                let (u, v) = if linear { (u - 0.5, v - 0.5) } else { (u.floor(), v.floor()) };
                let (x0, y0) = (u.floor() as i32, v.floor() as i32);
                let (ax, ay) = ((u - u.floor()) as f32, (v - v.floor()) as f32);
                let taps = [texel(x0, y0), texel(x0 + 1, y0), texel(x0, y0 + 1), texel(x0 + 1, y0 + 1)];
                let weights = [(1.0 - ax) * (1.0 - ay), ax * (1.0 - ay), (1.0 - ax) * ay, ax * ay];
                for ch in 0..4 {
                    let mut l: f32 = taps.iter().zip(weights).map(|(t, k)| if ch < 3 { decode[t[ch] as usize] * k } else { f32::from(t[ch]) / 255.0 * k }).sum();
                    if dst_srgb && ch < 3 {
                        l = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
                    }
                    px.push((l.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                }
            }
        }
        o.dev.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &col.tex, mip_level: col.level, origin: wgpu::Origin3d { x: cx0 as u32, y: cy0 as u32, z: col.layer.min(col.tex.depth_or_array_layers() - 1) }, aspect: wgpu::TextureAspect::All },
            &px,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
}

pub fn with<R>(slot: usize, ctx: u32, c: &mut Ctx, f: impl FnOnce(&mut GlOut, &mut Ctx) -> R) -> Option<R> {
    out::with(slot, ctx, c, f)
}
