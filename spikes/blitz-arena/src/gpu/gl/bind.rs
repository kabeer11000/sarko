//! The wgpu side of one draw: shader modules, textures and samplers for the program's samplers,
//! vertex buffers (grouped per interleaved buffer; constants from the ring), indices (8-bit
//! widened, fans and loops expanded), the pipeline (cached by state) and the render pass.

use super::attrs::{attr_bytes, converted, native, stride};
use super::draw::{depth_state, targets_state};
use super::format::{self, Kind};
use super::k::*;
use super::out::{hash_of, GlOut};
use super::pass;
use super::program::{shape, NOT_FS, NOT_VS};
use super::{glsl, Ctx, Sampling};
use std::borrow::Cow;
use vello::wgpu;

fn trace(msg: &str) {
    if std::env::var_os("SARKO_GL_TRACE").is_some() {
        log::info!(target: "gpu", "{msg}");
    }
}

/// (unit binding index, view dimension, dummy dimension code) of a sampler type.
fn sampler_dim(ty: u32) -> (usize, wgpu::TextureViewDimension, u8) {
    use wgpu::TextureViewDimension as D;
    match ty {
        SAMPLER_CUBE | SAMPLER_CUBE_SHADOW | INT_SAMPLER_CUBE | UNSIGNED_INT_SAMPLER_CUBE => (1, D::Cube, 1),
        SAMPLER_3D | INT_SAMPLER_3D | UNSIGNED_INT_SAMPLER_3D => (2, D::D3, 2),
        SAMPLER_2D_ARRAY | SAMPLER_2D_ARRAY_SHADOW | INT_SAMPLER_2D_ARRAY | UNSIGNED_INT_SAMPLER_2D_ARRAY => (3, D::D2Array, 3),
        _ => (0, D::D2, 0),
    }
}

/// 0 float, 1 int, 2 uint, 3 shadow.
fn sampler_kind(ty: u32) -> u8 {
    match ty {
        INT_SAMPLER_2D | INT_SAMPLER_3D | INT_SAMPLER_CUBE | INT_SAMPLER_2D_ARRAY => 1,
        UNSIGNED_INT_SAMPLER_2D | UNSIGNED_INT_SAMPLER_3D | UNSIGNED_INT_SAMPLER_CUBE | UNSIGNED_INT_SAMPLER_2D_ARRAY => 2,
        SAMPLER_2D_SHADOW | SAMPLER_CUBE_SHADOW | SAMPLER_2D_ARRAY_SHADOW => 3,
        _ => 0,
    }
}

fn address(w: u32) -> wgpu::AddressMode {
    match w {
        CLAMP_TO_EDGE => wgpu::AddressMode::ClampToEdge,
        MIRRORED_REPEAT => wgpu::AddressMode::MirrorRepeat,
        _ => wgpu::AddressMode::Repeat,
    }
}

fn mipmapped(s: &Sampling) -> bool {
    !matches!(s.min, NEAREST | LINEAR)
}

/// Texture `id` sampled as `ty` through `s`: (view, filterable, levels) if complete.
fn texture_view(o: &mut GlOut, c: &mut Ctx, id: u32, ty: u32, s: &Sampling) -> Option<(wgpu::TextureView, bool, (u32, u32))> {
    let (bind, dim, _) = sampler_dim(ty);
    let t = c.texs.get(&id)?;
    if t.target != super::UNIT_TARGETS[bind] {
        return None;
    }
    let al = t.alloc?;
    let f = format::fmt(al.internal)?;
    let want = sampler_kind(ty);
    let kind_ok = match f.kind {
        Kind::Int => want == 1,
        Kind::Uint => want == 2,
        Kind::Depth | Kind::DepthStencil => want == 0 || want == 3,
        Kind::Float => want == 0,
    };
    let linear = s.mag == LINEAR || matches!(s.min, LINEAR | LINEAR_MIPMAP_NEAREST | LINEAR_MIPMAP_LINEAR | NEAREST_MIPMAP_LINEAR);
    let wide = format::float_linear(c, al.internal);
    // An adapter that cannot filter them samples the nearest texel.
    let filterable = (f.filterable && !matches!(f.kind, Kind::Depth | Kind::DepthStencil)) || (wide && o.dev.device.features().contains(wgpu::Features::FLOAT32_FILTERABLE));
    if !kind_ok || (linear && !filterable && !wide && want == 0 && !matches!(f.kind, Kind::Depth | Kind::DepthStencil)) {
        return None;
    }
    let base = t.base_level.min(al.levels - 1);
    let top = if mipmapped(s) { t.max_level.min(al.levels - 1) } else { base };
    if top < base {
        return None;
    }
    let faces = if bind == 1 { 6 } else { 1 };
    for l in base..=top {
        for face in 0..faces {
            let img = t.images.get(&(face, l))?;
            if img.w != (al.w >> l).max(1) || img.h != (al.h >> l).max(1) || img.internal != al.internal {
                return None;
            }
        }
    }
    if !c.v2 && mipmapped(s) && !(al.w.is_power_of_two() && al.h.is_power_of_two()) {
        return None;
    }
    if !c.v2 && !(al.w.is_power_of_two() && al.h.is_power_of_two()) && (s.wrap[0] != CLAMP_TO_EDGE || s.wrap[1] != CLAMP_TO_EDGE) {
        return None;
    }
    let key = (id, t.generation, bind as u8, base, top);
    let tex = o.texture(c, id)?;
    if let Some(v) = o.views.get(&key) {
        return Some((v.clone(), filterable, (base, top)));
    }
    let view = tex.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(dim),
        base_mip_level: base,
        mip_level_count: Some(top - base + 1),
        aspect: if matches!(f.kind, Kind::Depth | Kind::DepthStencil) { wgpu::TextureAspect::DepthOnly } else { wgpu::TextureAspect::All },
        ..Default::default()
    });
    o.views.insert(key, view.clone());
    Some((view, filterable, (base, top)))
}

fn sampler(o: &mut GlOut, s: &Sampling, filtering: bool, shadow: bool) -> wgpu::Sampler {
    let key = hash_of(&(s.min, s.mag, s.wrap, s.min_lod.to_bits(), s.max_lod.to_bits(), s.compare_func, s.aniso.to_bits(), filtering, shadow));
    if let Some(x) = o.samplers.get(&key) {
        return x.clone();
    }
    let f = |lin: bool| if lin && filtering { wgpu::FilterMode::Linear } else { wgpu::FilterMode::Nearest };
    let mip = if filtering && matches!(s.min, NEAREST_MIPMAP_LINEAR | LINEAR_MIPMAP_LINEAR) { wgpu::MipmapFilterMode::Linear } else { wgpu::MipmapFilterMode::Nearest };
    // WebGPU wants every filter linear for it (three.js asks for it on trilinear textures only).
    let trilinear = filtering && s.mag == LINEAR && s.min == LINEAR_MIPMAP_LINEAR;
    let x = o.dev.device.create_sampler(&wgpu::SamplerDescriptor {
        label: None,
        address_mode_u: address(s.wrap[0]),
        address_mode_v: address(s.wrap[1]),
        address_mode_w: address(s.wrap[2]),
        mag_filter: f(s.mag == LINEAR),
        min_filter: f(matches!(s.min, LINEAR | LINEAR_MIPMAP_NEAREST | LINEAR_MIPMAP_LINEAR)),
        mipmap_filter: mip,
        lod_min_clamp: s.min_lod.clamp(0.0, 32.0),
        lod_max_clamp: if mipmapped(s) { s.max_lod.clamp(0.0, 32.0).max(s.min_lod.clamp(0.0, 32.0)) } else { 0.0 },
        compare: shadow.then(|| super::draw::compare(s.compare_func)),
        anisotropy_clamp: if trilinear { s.aniso.clamp(1.0, 16.0) as u16 } else { 1 },
        border_color: None,
    });
    o.samplers.insert(key, x.clone());
    x
}

struct VSlot {
    buf: wgpu::Buffer,
    offset: u64,
    stride: u64,
    step: wgpu::VertexStepMode,
    attrs: Vec<wgpu::VertexAttribute>,
    /// Source buffer, stride, divisor, offset (None: a converted array, never shared).
    key: Option<(u32, u64, u32, u64)>,
}

/// SARKO_GPU_TRACE: what a first draw spent building (tasks/gpu-apis.md).
pub(super) fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SARKO_GPU_TRACE").is_some())
}

pub(super) fn slow(what: &str, prog: u32, t0: std::time::Instant) {
    if tracing() {
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() % 1_000_000);
        eprintln!("webgl {what} {prog} {:.1} ms, done at {at}", t0.elapsed().as_secs_f64() * 1e3);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw(o: &mut GlOut, c: &mut Ctx, mode: u32, first: u32, count: u32, instances: u32, index: Option<(u32, u64)>) {
    let prog = c.program;
    let Some(l) = c.progs.get(&prog).and_then(|p| p.linked.as_ref()) else { return };
    let (generation, attribs, samplers, outputs, vp) = (l.generation, l.attribs.iter().map(|x| (x.1, x.2, x.3)).collect::<Vec<_>>(), l.samplers.clone(), l.outputs.clone(), l.vp);
    let units: Vec<i32> = (0..samplers.len()).map(|i| l.uniforms.iter().find_map(|u| u.sampler.filter(|s| s.0 == i as u32).map(|s| s.1)).unwrap_or(0)).collect();
    let blocks: Vec<(u32, u32)> = l.blocks.iter().map(|b| (b.1, b.2)).collect();
    let mut values = l.values.clone();
    if !o.modules.contains_key(&(prog, generation)) {
        let t0 = std::time::Instant::now();
        let (vs, fs) = (l.vs.clone(), l.fs.clone());
        let (Ok(vm), Ok(fm)) = (glsl::parse(&vs, glsl::Stage::Vertex), glsl::parse(&fs, glsl::Stage::Fragment)) else { return trace("shader no longer parses") };
        let mk = |m: naga::Module| o.dev.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("webgl"), source: wgpu::ShaderSource::Naga(Cow::Owned(m)) });
        let pair = (mk(vm), mk(fm));
        o.modules.insert((prog, generation), pair);
        slow("shader modules", prog, t0);
    }
    let Some(t) = pass::targets(o, c, false) else { return };
    // Viewport: the part inside the framebuffer, and the clip-space fit (glsl.rs _sarko_vp).
    let v = c.raster.viewport;
    let (fw, fh) = (t.size.0 as i32, t.size.1 as i32);
    let (x0, y0, x1, y1) = (v[0].max(0), v[1].max(0), (v[0] + v[2]).min(fw), (v[1] + v[3]).min(fh));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (cw, ch) = ((x1 - x0) as f32, (y1 - y0) as f32);
    let fit = [v[2] as f32 / cw, v[3] as f32 / ch, (2.0 * (v[0] - x0) as f32 + v[2] as f32 - cw) / cw, (2.0 * (v[1] - y0) as f32 + v[3] as f32 - ch) / ch];
    if let Some(dst) = values[0].get_mut(vp as usize..vp as usize + 16) {
        for (i, x) in fit.iter().enumerate() {
            dst[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
    let Some(rect) = pass::scissor(c, t.size) else { return };
    let triangles = matches!(mode, TRIANGLES | TRIANGLE_STRIP | TRIANGLE_FAN);
    let r = c.raster;
    let cull = if c.raster.caps & super::cap_bit(CULL_FACE).unwrap_or(0) != 0 && triangles {
        match r.cull_face {
            FRONT => Some(wgpu::Face::Front),
            BACK => Some(wgpu::Face::Back),
            _ => return,
        }
    } else {
        None
    };
    // Room for this draw's ring data (uniforms, constants, indices) without a flush between.
    o.reserve(values[0].len() as u64 + values[1].len() as u64 + 1024 + 256 + count as u64 * 8);
    // Textures and samplers.
    let mut tex_entries = Vec::new();
    for (i, &ty) in samplers.iter().enumerate() {
        let mut stages = wgpu::ShaderStages::NONE;
        stages.set(wgpu::ShaderStages::VERTEX, ty >> NOT_VS & 1 == 0);
        stages.set(wgpu::ShaderStages::FRAGMENT, ty >> NOT_FS & 1 == 0);
        if stages.is_empty() {
            continue;
        }
        let ty = ty & 0xffff;
        let unit = (units[i].max(0) as usize).min(super::MAX_UNITS - 1);
        let (bind, dim, dcode) = sampler_dim(ty);
        let kind = sampler_kind(ty);
        let id = c.units[unit][bind];
        let s = c.samplers.get(&c.unit_samplers[unit]).copied().or_else(|| c.texs.get(&id).map(|t| t.sampling)).unwrap_or_default();
        let (view, filterable) = match texture_view(o, c, id, ty, &s) {
            // A feedback loop: sampling a level that is being drawn to.
            Some((_, _, (base, top))) if t.textures.iter().any(|x| x.0 == id && (base..=top).contains(&x.1)) => return c.error(INVALID_OPERATION),
            Some((view, filterable, _)) => (view, filterable),
            None => {
                let d = o.dummy(dcode, kind);
                (d.create_view(&wgpu::TextureViewDescriptor { dimension: Some(dim), ..Default::default() }), kind == 0)
            }
        };
        let sample = match kind {
            1 => wgpu::TextureSampleType::Sint,
            2 => wgpu::TextureSampleType::Uint,
            3 => wgpu::TextureSampleType::Depth,
            _ => wgpu::TextureSampleType::Float { filterable },
        };
        let stype = match kind {
            3 => wgpu::SamplerBindingType::Comparison,
            0 if filterable => wgpu::SamplerBindingType::Filtering,
            _ => wgpu::SamplerBindingType::NonFiltering,
        };
        let smp = sampler(o, &s, stype == wgpu::SamplerBindingType::Filtering, kind == 3);
        tex_entries.push((i as u32, view, smp, sample, dim, stype, stages));
    }
    // Vertex buffers.
    let vattrs = c.vao().attrs;
    let mut slots: Vec<VSlot> = Vec::new();
    let mut consts: Vec<u8> = Vec::new();
    let mut const_attrs = Vec::new();
    for (gl_ty, size, loc) in &attribs {
        let (base, cols, rows) = shape(*gl_ty);
        for sl in *loc..*loc + cols * size {
            let Some(at) = vattrs.get(sl as usize).copied() else { continue };
            if !at.enabled {
                let vals = c.const_attrs[sl as usize];
                let (fmt, bytes): (_, Vec<u8>) = match base {
                    INT => (wgpu::VertexFormat::Sint32x4, vals.iter().flat_map(|x| (*x as i32).to_le_bytes()).collect()),
                    UNSIGNED_INT => (wgpu::VertexFormat::Uint32x4, vals.iter().flat_map(|x| (*x as u32).to_le_bytes()).collect()),
                    _ => (wgpu::VertexFormat::Float32x4, vals.iter().flat_map(|x| x.to_le_bytes()).collect()),
                };
                const_attrs.push(wgpu::VertexAttribute { format: fmt, offset: consts.len() as u64, shader_location: sl });
                consts.extend(bytes);
                continue;
            }
            let step = if at.divisor > 0 { wgpu::VertexStepMode::Instance } else { wgpu::VertexStepMode::Vertex };
            let Some(fmt) = native(&at, rows) else {
                o.restore(c, at.buf);
                let Some((buf, offset, stride, format)) = converted(o, c, &at, instances) else { return trace("vertex array too large to convert") };
                slots.push(VSlot { buf, offset, stride, step, attrs: vec![wgpu::VertexAttribute { format, offset: 0, shader_location: sl }], key: None });
                continue;
            };
            let stride = stride(&at);
            let (base_off, rel) = (at.offset - at.offset % stride, at.offset % stride);
            let key = Some((at.buf, stride, at.divisor, base_off));
            let attr = wgpu::VertexAttribute { format: fmt, offset: rel, shader_location: sl };
            match slots.iter_mut().find(|s| s.key == key) {
                Some(s) => s.attrs.push(attr),
                None => {
                    let Some(buf) = o.buffer(c, at.buf) else { return };
                    slots.push(VSlot { buf, offset: base_off, stride, step, attrs: vec![attr], key });
                }
            }
        }
    }
    if !const_attrs.is_empty() {
        let off = o.ring_write(&consts, 16);
        slots.push(VSlot { buf: o.ring.clone(), offset: off, stride: 0, step: wgpu::VertexStepMode::Instance, attrs: const_attrs, key: None });
    }
    // Indices.
    let element = c.vao().element;
    let source: Option<Vec<u32>> = match (mode, index) {
        (LINE_LOOP | TRIANGLE_FAN, Some((ty, off))) => {
            let d = &c.bufs.get(&element).map(|b| b.data.as_slice()).unwrap_or(&[]);
            let n = attr_bytes(ty) as usize;
            Some((0..count as usize).map(|i| {
                let p = off as usize + i * n;
                match n {
                    1 => d.get(p).copied().unwrap_or(0) as u32,
                    2 => d.get(p..p + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as u32),
                    _ => d.get(p..p + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                }
            }).collect())
        }
        (LINE_LOOP | TRIANGLE_FAN, None) => Some((first..first + count).collect()),
        _ => None,
    };
    let mut idx: Option<(wgpu::Buffer, u64, wgpu::IndexFormat, u32)> = None;
    if let Some(src) = source {
        let list: Vec<u32> = if mode == LINE_LOOP {
            let mut l = src.clone();
            if let Some(&f) = src.first() {
                l.push(f);
            }
            l
        } else {
            (1..src.len().saturating_sub(1)).flat_map(|i| [src[0], src[i], src[i + 1]]).collect()
        };
        if list.is_empty() {
            return;
        }
        let bytes: Vec<u8> = list.iter().flat_map(|x| x.to_le_bytes()).collect();
        let off = o.ring_write(&bytes, 4);
        idx = Some((o.ring.clone(), off, wgpu::IndexFormat::Uint32, list.len() as u32));
    } else if let Some((ty, off)) = index {
        if ty == UNSIGNED_BYTE {
            let d = c.bufs.get(&element).map(|b| b.data[off as usize..off as usize + count as usize].to_vec()).unwrap_or_default();
            let wide: Vec<u8> = d.iter().flat_map(|&b| (b as u16).to_le_bytes()).collect();
            let at = o.ring_write(&wide, 4);
            idx = Some((o.ring.clone(), at, wgpu::IndexFormat::Uint16, count));
        } else {
            let Some(buf) = o.buffer(c, element) else { return };
            idx = Some((buf, off, if ty == UNSIGNED_INT { wgpu::IndexFormat::Uint32 } else { wgpu::IndexFormat::Uint16 }, count));
        }
    }
    let topology = match mode {
        POINTS => wgpu::PrimitiveTopology::PointList,
        LINES => wgpu::PrimitiveTopology::LineList,
        LINE_STRIP | LINE_LOOP => wgpu::PrimitiveTopology::LineStrip,
        TRIANGLE_STRIP => wgpu::PrimitiveTopology::TriangleStrip,
        _ => wgpu::PrimitiveTopology::TriangleList,
    };
    let strip = idx.as_ref().filter(|_| topology.is_strip()).map(|i| i.2);
    // Uniform blocks.
    let vs_off = o.ring_write(&values[0], 256);
    let fs_off = (!values[1].is_empty()).then(|| o.ring_write(&values[1], 256));
    let mut ubos = Vec::new();
    for (i, (size, binding)) in blocks.iter().enumerate() {
        let (buf, off, bsize) = c.ubo.get(*binding as usize).copied().unwrap_or((0, 0, 0));
        let len = c.bufs.get(&buf).map_or(0, |b| b.size as u64);
        let avail = if bsize == 0 { len.saturating_sub(off) } else { bsize.min(len.saturating_sub(off)) };
        if buf == 0 || avail < *size as u64 {
            c.error(INVALID_OPERATION);
            return;
        }
        let Some(gb) = o.buffer(c, buf) else { return };
        ubos.push((glsl::BLOCKS + i as u32, gb, off, avail));
    }
    // Pipeline.
    let color_targets = targets_state(c, &t, &outputs);
    let ds = depth_state(c, &t, triangles);
    let front = if r.front_face == CCW { wgpu::FrontFace::Cw } else { wgpu::FrontFace::Ccw };
    let vlayout: Vec<(u64, wgpu::VertexStepMode, Vec<wgpu::VertexAttribute>)> = slots.iter().map(|s| (s.stride, s.step, s.attrs.clone())).collect();
    let tex_sig: Vec<_> = tex_entries.iter().map(|e| (e.3, e.4, e.5)).collect();
    let coverage = t.samples > 1 && r.caps & super::cap_bit(SAMPLE_ALPHA_TO_COVERAGE).unwrap_or(0) != 0;
    let key = hash_of(&((prog, generation), &vlayout, (topology, strip, cull, front), &color_targets, &ds, &tex_sig, (fs_off.is_some(), ubos.len(), t.samples, coverage)));
    let (pipe, bgl) = match o.pipelines.get(&key) {
        Some(p) => p.clone(),
        None => {
            let t0 = std::time::Instant::now();
            let vis = wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT;
            // The ring blocks move with every draw: their offsets are given at the draw.
            let ubo = |binding| wgpu::BindGroupLayoutEntry { binding, visibility: vis, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: matches!(binding, glsl::BLOCK_VS | glsl::BLOCK_FS), min_binding_size: None }, count: None };
            let mut entries = vec![ubo(glsl::BLOCK_VS)];
            if fs_off.is_some() {
                entries.push(ubo(glsl::BLOCK_FS));
            }
            entries.extend(ubos.iter().map(|u| ubo(u.0)));
            for (i, _, _, sample, dim, stype, stages) in &tex_entries {
                entries.push(wgpu::BindGroupLayoutEntry { binding: glsl::SAMPLERS + 2 * i, visibility: *stages, ty: wgpu::BindingType::Texture { sample_type: *sample, view_dimension: *dim, multisampled: false }, count: None });
                entries.push(wgpu::BindGroupLayoutEntry { binding: glsl::SAMPLERS + 2 * i + 1, visibility: *stages, ty: wgpu::BindingType::Sampler(*stype), count: None });
            }
            let bgl = o.dev.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &entries });
            let pl = o.dev.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
            let buffers: Vec<Option<wgpu::VertexBufferLayout>> = vlayout.iter().map(|(stride, step, attrs)| Some(wgpu::VertexBufferLayout { array_stride: *stride, step_mode: *step, attributes: attrs })).collect();
            let (vm, fm) = o.modules.get(&(prog, generation)).expect("made above");
            let pipe = o.dev.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("webgl"),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module: vm, entry_point: Some("main"), compilation_options: Default::default(), buffers: &buffers },
                primitive: wgpu::PrimitiveState { topology, strip_index_format: strip, front_face: front, cull_mode: cull, unclipped_depth: false, polygon_mode: wgpu::PolygonMode::Fill, conservative: false },
                depth_stencil: ds.clone(),
                multisample: wgpu::MultisampleState { count: t.samples, mask: !0, alpha_to_coverage_enabled: coverage },
                fragment: Some(wgpu::FragmentState { module: fm, entry_point: Some("main"), compilation_options: Default::default(), targets: &color_targets }),
                multiview_mask: None,
                cache: None,
            });
            o.pipelines.insert(key, (pipe.clone(), bgl.clone()));
            slow("pipeline", prog, t0);
            (pipe, bgl)
        }
    };
    let ring = o.ring.clone();
    let group = hash_of(&(key, tex_entries.iter().map(|e| (&e.1, &e.2)).collect::<Vec<_>>(), &ubos));
    if !o.groups.contains_key(&group) {
        let mut bg_entries = vec![wgpu::BindGroupEntry { binding: glsl::BLOCK_VS, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &ring, offset: 0, size: std::num::NonZeroU64::new(values[0].len().max(16) as u64) }) }];
        if fs_off.is_some() {
            bg_entries.push(wgpu::BindGroupEntry { binding: glsl::BLOCK_FS, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &ring, offset: 0, size: std::num::NonZeroU64::new(values[1].len() as u64) }) });
        }
        for (b, buf, off, size) in &ubos {
            bg_entries.push(wgpu::BindGroupEntry { binding: *b, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: buf, offset: *off, size: std::num::NonZeroU64::new(*size) }) });
        }
        for (i, view, smp, ..) in &tex_entries {
            bg_entries.push(wgpu::BindGroupEntry { binding: glsl::SAMPLERS + 2 * i, resource: wgpu::BindingResource::TextureView(view) });
            bg_entries.push(wgpu::BindGroupEntry { binding: glsl::SAMPLERS + 2 * i + 1, resource: wgpu::BindingResource::Sampler(smp) });
        }
        let bg = o.dev.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &bgl, entries: &bg_entries });
        let held = (bg, tex_entries.iter().map(|e| e.1.clone()).collect(), ubos.iter().map(|u| u.1.clone()).collect());
        o.groups.insert(group, held);
    }
    let bg = o.groups[&group].0.clone();
    let p = pass::open(o, &t);
    p.set_pipeline(&pipe);
    let offsets = [vs_off as u32, fs_off.unwrap_or(0) as u32];
    p.set_bind_group(0, &bg, &offsets[..1 + fs_off.is_some() as usize]);
    for (i, s) in slots.iter().enumerate() {
        p.set_vertex_buffer(i as u32, s.buf.slice(s.offset..));
    }
    p.set_viewport(x0 as f32, y0 as f32, cw, ch, r.depth_range[0], r.depth_range[1]);
    p.set_scissor_rect(rect[0], rect[1], rect[2], rect[3]);
    p.set_blend_constant(wgpu::Color { r: r.blend_color[0] as f64, g: r.blend_color[1] as f64, b: r.blend_color[2] as f64, a: r.blend_color[3] as f64 });
    p.set_stencil_reference(r.stencil[0].reference.clamp(0, 255) as u32);
    match idx {
        Some((buf, off, fmt, n)) => {
            p.set_index_buffer(buf.slice(off..), fmt);
            p.draw_indexed(0..n, 0, 0..instances);
        }
        None => p.draw(first..first + count, 0..instances),
    }
}
