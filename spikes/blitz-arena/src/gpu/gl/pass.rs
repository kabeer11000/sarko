//! Framebuffer targets (default or attachments) as wgpu views, clears (load-op or a quad that
//! honours scissor and masks), the open render pass, readPixels and the RGBA reads of copyTexImage.

use super::api::A;
use super::api_tex::{att_image, status};
use super::format::{self, Kind};
use super::k::*;
use super::out::{self, GlOut};
use super::{Att, Ctx};
use crate::js::Ret;
use std::sync::Arc;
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

pub struct Ds {
    pub view: wgpu::TextureView,
    pub tex: wgpu::Texture,
    pub format: wgpu::TextureFormat,
    pub level: u32,
    pub layer: u32,
}

pub struct Targets {
    /// Unique per process (the open render pass is matched by it).
    pub id: u64,
    /// By draw buffer index; None: NONE or nothing attached.
    pub colors: Vec<Option<Color>>,
    pub ds: Option<Ds>,
    pub size: (u32, u32),
    pub default: bool,
    /// Sample count of every attachment (1 or 4).
    pub samples: u32,
    /// (texture, level) of the attached textures: sampling one of them is a feedback loop.
    pub textures: Vec<(u32, u32)>,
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

/// What the targets of framebuffer `fb` depend on (GlOut keeps the last ones by it).
fn key(c: &Ctx, fb: u32, read: bool) -> Vec<u64> {
    if fb == 0 {
        return vec![0, c.size.0 as u64, c.size.1 as u64, if read { c.default_read_buf } else { c.default_draw_buf } as u64];
    }
    let Some(fbo) = c.fbs.get(&fb) else { return Vec::new() };
    let mut out = vec![fb as u64];
    let bufs = if read { std::slice::from_ref(&fbo.read_buf) } else { fbo.draw_bufs.as_slice() };
    for b in bufs.iter().chain(&[DEPTH_ATTACHMENT, STENCIL_ATTACHMENT]) {
        let Some(a) = fbo.att.get(b) else {
            out.push(0);
            continue;
        };
        let generation = if a.kind == RENDERBUFFER { c.rbs.get(&a.id).map(|r| r.generation) } else { c.texs.get(&a.id).map(|t| t.generation) };
        let size = att_image(c, a).map_or(0, |i| (i.1 as u64) << 32 | i.2 as u64);
        out.extend([1 + a.id as u64, generation.unwrap_or(0), (a.level as u64) << 32 | a.layer as u64, size]);
    }
    out
}

/// The draw (`read == false`) or read framebuffer's targets. The default framebuffer is given
/// multisampled to draw to and resolved to read from.
pub fn targets(o: &mut GlOut, c: &mut Ctx, read: bool) -> Option<Arc<Targets>> {
    let fb = if read { c.read_fb } else { c.draw_fb };
    if fb == 0 {
        o.default_fb(c); // the pending clear
        if read {
            o.resolve_default();
        } else if let Some(d) = &mut o.default {
            d.stale = d.ms.is_some();
        }
    }
    let key = key(c, fb, read);
    if let Some((k, t)) = &o.targets[read as usize] {
        if *k == key {
            return Some(t.clone());
        }
    }
    let t = Arc::new(make_targets(o, c, fb, read)?);
    o.targets[read as usize] = Some((key, t.clone()));
    Some(t)
}

fn make_targets(o: &mut GlOut, c: &mut Ctx, fb: u32, read: bool) -> Option<Targets> {
    let id = super::next_gen();
    if fb == 0 {
        let d = o.default.as_ref()?;
        let color = if read { &d.color } else { d.ms.as_ref().unwrap_or(&d.color) };
        let buf = if read { c.default_read_buf } else { c.default_draw_buf };
        let col = (buf != NONE).then(|| Color { view: color.create_view(&Default::default()), format: color.format(), tex: color.clone(), kind: Kind::Float, level: 0, layer: 0, slice: None });
        let ds = d.ds.as_ref().map(|t| Ds { view: t.create_view(&Default::default()), format: t.format(), tex: t.clone(), level: 0, layer: 0 });
        return Some(Targets { id, size: d.size, samples: color.sample_count(), colors: vec![col], ds, default: true, textures: Vec::new() });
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
    if size.0 == u32::MAX {
        return None;
    }
    // Not every format can be multisampled here (RGBA32F cannot): then none of the framebuffer is.
    let used: Vec<Att> = atts.iter().flatten().chain(&ds_att).copied().collect();
    let counts: Vec<u32> = used.iter().filter_map(|a| att_view(o, c, a)).map(|v| v.0.sample_count()).collect();
    if counts.iter().any(|n| *n != counts[0]) {
        for a in used.iter().filter(|a| a.kind == RENDERBUFFER) {
            if o.single.insert(a.id) {
                o.texs.remove(&a.id);
            }
        }
    }
    let mut colors = Vec::new();
    for a in atts {
        colors.push(a.and_then(|a| {
            let (tex, view, slice) = att_view(o, c, &a)?;
            Some(Color { view, format: tex.format(), kind: kind_of(tex.format()), tex, level: a.level, layer: a.layer, slice })
        }));
    }
    let ds = ds_att.and_then(|a| att_view(o, c, &a).map(|(tex, view, _)| Ds { view, format: tex.format(), tex, level: a.level, layer: a.layer }));
    let samples = colors.iter().flatten().map(|x| x.tex.sample_count()).chain(ds.as_ref().map(|d| d.tex.sample_count())).next().unwrap_or(1);
    let textures = used.iter().filter(|a| a.kind == TEXTURE).map(|a| (a.id, a.level)).collect();
    Some(Targets { id, colors, ds, size, default: false, samples, textures })
}

/// Samples of the read framebuffer's color buffer (reading pixels from it is an error if any).
pub fn read_samples(c: &Ctx) -> u32 {
    c.fbs.get(&c.read_fb).and_then(|f| f.att.get(&f.read_buf)).and_then(|a| att_image(c, a)).map_or(0, |i| i.3)
}

/// Load operations of a new render pass: colors by target, depth, stencil.
type Loads = (Vec<wgpu::LoadOp<wgpu::Color>>, wgpu::LoadOp<f32>, wgpu::LoadOp<u32>);

/// Begin a render pass on `t` and leave it open for the draws that follow.
fn begin<'a>(o: &'a mut GlOut, t: &Targets, loads: &Loads) -> &'a mut wgpu::RenderPass<'static> {
    let store = wgpu::StoreOp::Store;
    let colors: Vec<_> = t.colors.iter().enumerate().map(|(i, col)| col.as_ref().map(|col| wgpu::RenderPassColorAttachment { view: &col.view, depth_slice: col.slice, resolve_target: None, ops: wgpu::Operations { load: loads.0.get(i).copied().unwrap_or(wgpu::LoadOp::Load), store } })).collect();
    let pass = o
        .encoder()
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("webgl"),
            color_attachments: &colors,
            depth_stencil_attachment: t.ds.as_ref().map(|d| wgpu::RenderPassDepthStencilAttachment {
                view: &d.view,
                depth_ops: d.format.has_depth_aspect().then_some(wgpu::Operations { load: loads.1, store }),
                stencil_ops: d.format.has_stencil_aspect().then_some(wgpu::Operations { load: loads.2, store }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
        .forget_lifetime();
    &mut o.open.insert((t.id, pass)).1
}

/// The open render pass if it draws to `t`, else a new one: consecutive draws to one
/// framebuffer share a pass (a pass per draw loads and stores every attachment each time).
pub fn open<'a>(o: &'a mut GlOut, t: &Targets) -> &'a mut wgpu::RenderPass<'static> {
    if o.open.as_ref().is_some_and(|p| p.0 == t.id) {
        return &mut o.open.as_mut().expect("just checked").1;
    }
    begin(o, t, &(Vec::new(), wgpu::LoadOp::Load, wgpu::LoadOp::Load))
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
    let simple = full_rect && full_color && (v.stencil.is_none() || st_mask == 0xff) && (v.depth.is_none() || r.depth_mask);
    if simple {
        let colors = (0..t.colors.len())
            .map(|i| match v.colors.get(i).copied().flatten() {
                Some(x) => wgpu::LoadOp::Clear(wgpu::Color { r: x[0], g: x[1], b: x[2], a: if t.default && !c.attrs.alpha { 1.0 } else { x[3] } }),
                None => wgpu::LoadOp::Load,
            })
            .collect();
        begin(o, t, &(colors, v.depth.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear), v.stencil.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear)));
        return;
    }
    let (pipe, layout) = quad_pipeline(o, c, t, v);
    let first = v.colors.iter().flatten().next().copied().unwrap_or([0.0; 4]);
    let mut b = Vec::with_capacity(64);
    first.iter().for_each(|x| b.extend_from_slice(&(*x as f32).to_le_bytes()));
    first.iter().for_each(|x| b.extend_from_slice(&(*x as i32).to_le_bytes()));
    first.iter().for_each(|x| b.extend_from_slice(&(*x as u32).to_le_bytes()));
    b.extend_from_slice(&v.depth.unwrap_or(0.0).to_le_bytes());
    b.extend_from_slice(&[0; 12]);
    let off = o.ring_write(&b, 256);
    let bg = o.dev.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &o.ring, offset: off, size: std::num::NonZeroU64::new(64) }) }],
    });
    let pass = open(o, t);
    pass.set_pipeline(&pipe);
    pass.set_bind_group(0, &bg, &[]);
    pass.set_viewport(0.0, 0.0, t.size.0 as f32, t.size.1 as f32, 0.0, 1.0);
    pass.set_scissor_rect(rect[0], rect[1], rect[2], rect[3]);
    pass.set_stencil_reference(v.stencil.unwrap_or(0));
    pass.draw(0..3, 0..1);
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
    let ds = t.ds.as_ref().map(|d| {
        let f = &d.format;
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
    ("clear", t.samples).hash(&mut h);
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
        multisample: wgpu::MultisampleState { count: t.samples, ..Default::default() },
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &targets }),
        multiview_mask: None,
        cache: None,
    });
    o.pipelines.insert(key, (pipe.clone(), layout.clone()));
    (pipe, layout)
}

/// `f` on one color target's pixels in a region of it: (raw texels, bytes per row, per texel).
fn read_target<R>(o: &mut GlOut, col: &Color, x: u32, y: u32, w: u32, h: u32, f: impl FnOnce(&[u8], usize, usize) -> R) -> Option<R> {
    o.flush();
    let layer = if col.slice.is_some() { col.layer } else { col.layer.min(col.tex.depth_or_array_layers().saturating_sub(1)) };
    super::super::readback::read_region(&o.dev, &col.tex, col.level, layer, x, y, w, h, wgpu::TextureAspect::All, f)
}

/// RGBA8 of a read-framebuffer region (copyTexImage); outside the framebuffer: zeros.
pub fn read_rgba(o: &mut GlOut, c: &mut Ctx, x: i32, y: i32, w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    let Some(t) = targets(o, c, true) else { return out };
    let Some(Some(col)) = t.colors.first() else { return out };
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w as i32).min(t.size.0 as i32), (y + h as i32).min(t.size.1 as i32));
    if x1 <= x0 || y1 <= y0 {
        return out;
    }
    let (rw, rh) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let alpha_one = t.default && !c.attrs.alpha;
    read_target(o, col, x0 as u32, y0 as u32, rw, rh, |px, stride, bpp| {
        for row in 0..rh {
            let d = ((((y0 - y) as u32 + row) * w + (x0 - x) as u32) * 4) as usize;
            row_rgba8(col.format, &px[row as usize * stride..][..rw as usize * bpp], bpp, &mut out[d..d + rw as usize * 4], alpha_one);
        }
    });
    out
}

/// One row of texels as RGBA8; `opaque`: alpha is 1 whatever the texels say.
fn row_rgba8(f: wgpu::TextureFormat, src: &[u8], bpp: usize, dst: &mut [u8], opaque: bool) {
    if matches!(f, wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb) {
        dst.copy_from_slice(src);
    } else {
        dst.chunks_exact_mut(4).zip(src.chunks_exact(bpp)).for_each(|(d, s)| d.copy_from_slice(&texel_rgba8(f, s)));
    }
    if opaque {
        dst.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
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

/// readPixels(x, y, w, h, format, type, destination bytes, destination offset in bytes): writes
/// the region into the destination per the pack state; true if it did.
pub fn read_pixels(o: &mut GlOut, c: &mut Ctx, a: &A) -> Ret {
    let (x, y, w, h, fmt_, ty) = (a.i(0), a.i(1), a.i(2), a.i(3), a.u(4), a.u(5));
    let dest = a.bytes_mut(6);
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
    if read_samples(c) > 0 {
        c.error(INVALID_OPERATION);
        return Ret::Null;
    }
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
    let Some(Some(col)) = t.colors.first() else { return Ret::Bool(true) };
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + w).min(t.size.0 as i32), (y + h).min(t.size.1 as i32));
    if x1 <= x0 || y1 <= y0 {
        return Ret::Bool(true);
    }
    let (rw, rh) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let row = format::row_stride(&c.pack, bpp, w as u32) as usize;
    let alpha_one = t.default && !c.attrs.alpha;
    read_target(o, col, x0 as u32, y0 as u32, rw, rh, |px, stride, tb| for r in 0..rh as usize {
        if ty == UNSIGNED_BYTE {
            let d = off + ((y0 - y) as usize + r + c.pack.skip_rows as usize) * row + ((x0 - x) as usize + c.pack.skip_pixels as usize) * 4;
            // `need` bytes from `off` are there: checked above.
            if let Some(dst) = dest.get_mut(d..d + rw as usize * 4) {
                row_rgba8(col.format, &px[r * stride..][..rw as usize * tb], tb, dst, alpha_one);
            }
            continue;
        }
        for cx in 0..rw as usize {
            let s = &px[r * stride + cx * tb..][..tb];
            let dy = (y0 - y) as usize + r + c.pack.skip_rows as usize;
            let dx = (x0 - x) as usize + cx + c.pack.skip_pixels as usize;
            let d = off + dy * row + dx * bpp as usize;
            let Some(dst) = dest.get_mut(d..d + bpp as usize) else { continue };
            match (ty, col.format) {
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
                    let cb = tb / n.max(1);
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
    });
    Ret::Bool(true)
}

pub fn with<R>(slot: usize, ctx: u32, c: &mut Ctx, f: impl FnOnce(&mut GlOut, &mut Ctx) -> R) -> Option<R> {
    out::with(slot, ctx, c, f)
}
