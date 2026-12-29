//! The wgpu side of one draw: shader modules, textures and samplers for the program's samplers,
//! vertex buffers (grouped per interleaved buffer; constants from the ring), indices (8-bit
//! widened, fans and loops expanded), the pipeline (cached by state) and the render pass.

use super::draw::{depth_state, key_of, targets_state, vertex_format};
use super::format::{self, Kind};
use super::k::*;
use super::out::GlOut;
use super::pass;
use super::program::shape;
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

/// Texture `id` sampled as `ty` through `s`: (view, filterable) if complete.
fn texture_view(o: &mut GlOut, c: &mut Ctx, id: u32, ty: u32, s: &Sampling) -> Option<(wgpu::TextureView, bool)> {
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
    let filterable = f.filterable && !matches!(f.kind, Kind::Depth | Kind::DepthStencil);
    if !kind_ok || (linear && !filterable && want == 0 && !matches!(f.kind, Kind::Depth | Kind::DepthStencil)) {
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
    let tex = o.texture(c, id)?;
    let view = tex.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(dim),
        base_mip_level: base,
        mip_level_count: Some(top - base + 1),
        aspect: if matches!(f.kind, Kind::Depth | Kind::DepthStencil) { wgpu::TextureAspect::DepthOnly } else { wgpu::TextureAspect::All },
        ..Default::default()
    });
    Some((view, filterable))
}

fn sampler(o: &mut GlOut, s: &Sampling, filtering: bool, shadow: bool) -> wgpu::Sampler {
    let key = key_of(&[s, &filtering, &shadow]);
    if let Some(x) = o.samplers.get(&key) {
        return x.clone();
    }
    let f = |lin: bool| if lin && filtering { wgpu::FilterMode::Linear } else { wgpu::FilterMode::Nearest };
    let mip = if filtering && matches!(s.min, NEAREST_MIPMAP_LINEAR | LINEAR_MIPMAP_LINEAR) { wgpu::MipmapFilterMode::Linear } else { wgpu::MipmapFilterMode::Nearest };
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
        anisotropy_clamp: 1,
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
    key: (u32, u64, u32, u64),
}

/// WebGPU steps instance buffers once per instance: a divisor above 1 gets a buffer with every
/// element repeated.
/// ponytail: built per draw and capped at 64 MB; cache by (buffer version, divisor) if a page
/// draws such instances every frame.
fn per_instance(o: &GlOut, c: &Ctx, buf: u32, offset: u64, stride: u64, divisor: u32, instances: u32) -> Option<wgpu::Buffer> {
    let data = &c.bufs.get(&buf)?.data;
    let size = stride.checked_mul(instances as u64).filter(|&s| s > 0 && s <= 64 << 20)?;
    let mut out = vec![0u8; size as usize];
    for (i, dst) in out.chunks_exact_mut(stride as usize).enumerate() {
        let at = offset as usize + (i / divisor as usize) * stride as usize;
        let src = data.get(at..).unwrap_or(&[]);
        let n = src.len().min(dst.len());
        dst[..n].copy_from_slice(&src[..n]);
    }
    let b = o.dev.device.create_buffer(&wgpu::BufferDescriptor { label: Some("webgl instances"), size: size.next_multiple_of(4), usage: wgpu::BufferUsages::VERTEX, mapped_at_creation: true });
    b.slice(..size).get_mapped_range_mut().ok()?.copy_from_slice(&out);
    b.unmap();
    Some(b)
}

#[allow(clippy::too_many_arguments)]
pub fn draw(o: &mut GlOut, c: &mut Ctx, mode: u32, first: u32, count: u32, instances: u32, index: Option<(u32, u64)>) {
    let prog = c.program;
    let Some(l) = c.progs.get(&prog).and_then(|p| p.linked.as_ref()) else { return };
    let (generation, attribs, samplers, outputs, vp) = (l.generation, l.attribs.clone(), l.samplers.clone(), l.outputs.clone(), l.vp);
    let units: Vec<i32> = (0..samplers.len()).map(|i| l.uniforms.iter().find_map(|u| u.sampler.filter(|s| s.0 == i as u32).map(|s| s.1)).unwrap_or(0)).collect();
    let blocks: Vec<(u32, u32)> = l.blocks.iter().map(|b| (b.1, b.2)).collect();
    let mut values = l.values.clone();
    if !o.modules.contains_key(&(prog, generation)) {
        let (vs, fs) = (l.vs.clone(), l.fs.clone());
        let (Ok(vm), Ok(fm)) = (glsl::parse(&vs, glsl::Stage::Vertex), glsl::parse(&fs, glsl::Stage::Fragment)) else { return trace("shader no longer parses") };
        let mk = |m: naga::Module| o.dev.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("webgl"), source: wgpu::ShaderSource::Naga(Cow::Owned(m)) });
        let pair = (mk(vm), mk(fm));
        o.modules.insert((prog, generation), pair);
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
        let unit = (units[i].max(0) as usize).min(super::MAX_UNITS - 1);
        let (bind, dim, dcode) = sampler_dim(ty);
        let kind = sampler_kind(ty);
        let id = c.units[unit][bind];
        let s = c.samplers.get(&c.unit_samplers[unit]).copied().or_else(|| c.texs.get(&id).map(|t| t.sampling)).unwrap_or_default();
        let (view, filterable) = match texture_view(o, c, id, ty, &s) {
            Some(x) => x,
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
        tex_entries.push((i as u32, view, smp, sample, dim, stype));
    }
    // Vertex buffers.
    let vattrs = c.vao().attrs;
    let mut slots: Vec<VSlot> = Vec::new();
    let mut consts: Vec<u8> = Vec::new();
    let mut const_attrs = Vec::new();
    for (_, gl_ty, size, loc) in &attribs {
        let (base, cols, _) = shape(*gl_ty);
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
            let Some(fmt) = vertex_format(&at) else { return trace("vertex format not supported") };
            let elem = (at.size * super::draw::attr_bytes(at.ty)) as u64;
            let stride = if at.stride == 0 { elem } else { at.stride as u64 };
            if stride % 4 != 0 {
                return trace("vertex stride not a multiple of 4");
            }
            let (base_off, rel) = (at.offset - at.offset % stride, at.offset % stride);
            if rel + fmt.size() > stride || base_off % 4 != 0 {
                return trace("vertex attribute layout not representable");
            }
            let step = if at.divisor > 0 { wgpu::VertexStepMode::Instance } else { wgpu::VertexStepMode::Vertex };
            let key = (at.buf, stride, at.divisor, base_off);
            let attr = wgpu::VertexAttribute { format: fmt, offset: rel, shader_location: sl };
            match slots.iter_mut().find(|s| s.key == key) {
                Some(s) => s.attrs.push(attr),
                None => {
                    let (buf, offset) = if at.divisor > 1 {
                        let Some(b) = per_instance(o, c, at.buf, base_off, stride, at.divisor, instances) else { return };
                        (b, 0)
                    } else {
                        let Some(b) = o.buffer(c, at.buf) else { return };
                        (b, base_off)
                    };
                    slots.push(VSlot { buf, offset, stride, step, attrs: vec![attr], key });
                }
            }
        }
    }
    if !const_attrs.is_empty() {
        let off = o.ring_write(&consts, 16);
        slots.push(VSlot { buf: o.ring.clone(), offset: off, stride: 0, step: wgpu::VertexStepMode::Instance, attrs: const_attrs, key: (0, 0, 0, 0) });
    }
    // Indices.
    let element = c.vao().element;
    let source: Option<Vec<u32>> = match (mode, index) {
        (LINE_LOOP | TRIANGLE_FAN, Some((ty, off))) => {
            let d = &c.bufs.get(&element).map(|b| b.data.as_slice()).unwrap_or(&[]);
            let n = super::draw::attr_bytes(ty) as usize;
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
        let len = c.bufs.get(&buf).map_or(0, |b| b.data.len() as u64);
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
    let key = key_of(&[&(prog, generation), &vlayout, &topology, &strip, &color_targets, &ds, &cull, &front, &tex_sig, &fs_off.is_some(), &ubos.len()]);
    let (pipe, bgl) = match o.pipelines.get(&key) {
        Some(p) => p.clone(),
        None => {
            let vis = wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT;
            let ubo = |binding| wgpu::BindGroupLayoutEntry { binding, visibility: vis, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None };
            let mut entries = vec![ubo(glsl::BLOCK_VS)];
            if fs_off.is_some() {
                entries.push(ubo(glsl::BLOCK_FS));
            }
            entries.extend(ubos.iter().map(|u| ubo(u.0)));
            for (i, _, _, sample, dim, stype) in &tex_entries {
                entries.push(wgpu::BindGroupLayoutEntry { binding: glsl::SAMPLERS + 2 * i, visibility: vis, ty: wgpu::BindingType::Texture { sample_type: *sample, view_dimension: *dim, multisampled: false }, count: None });
                entries.push(wgpu::BindGroupLayoutEntry { binding: glsl::SAMPLERS + 2 * i + 1, visibility: vis, ty: wgpu::BindingType::Sampler(*stype), count: None });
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
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState { module: fm, entry_point: Some("main"), compilation_options: Default::default(), targets: &color_targets }),
                multiview_mask: None,
                cache: None,
            });
            o.pipelines.insert(key, (pipe.clone(), bgl.clone()));
            (pipe, bgl)
        }
    };
    let ring = o.ring.clone();
    let mut bg_entries = vec![wgpu::BindGroupEntry { binding: glsl::BLOCK_VS, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &ring, offset: vs_off, size: std::num::NonZeroU64::new(values[0].len().max(16) as u64) }) }];
    if let Some(off) = fs_off {
        bg_entries.push(wgpu::BindGroupEntry { binding: glsl::BLOCK_FS, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &ring, offset: off, size: std::num::NonZeroU64::new(values[1].len() as u64) }) });
    }
    for (b, buf, off, size) in &ubos {
        bg_entries.push(wgpu::BindGroupEntry { binding: *b, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: buf, offset: *off, size: std::num::NonZeroU64::new(*size) }) });
    }
    for (i, view, smp, ..) in &tex_entries {
        bg_entries.push(wgpu::BindGroupEntry { binding: glsl::SAMPLERS + 2 * i, resource: wgpu::BindingResource::TextureView(view) });
        bg_entries.push(wgpu::BindGroupEntry { binding: glsl::SAMPLERS + 2 * i + 1, resource: wgpu::BindingResource::Sampler(smp) });
    }
    let bg = o.dev.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &bgl, entries: &bg_entries });
    let colors: Vec<Option<wgpu::RenderPassColorAttachment>> = t.colors.iter().map(|col| col.as_ref().map(|col| wgpu::RenderPassColorAttachment { view: &col.view, depth_slice: col.slice, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })).collect();
    let enc = o.encoder();
    let mut p = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("webgl draw"),
        color_attachments: &colors,
        depth_stencil_attachment: t.ds.as_ref().map(|(view, f)| wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: f.has_depth_aspect().then_some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
            stencil_ops: f.has_stencil_aspect().then_some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    p.set_pipeline(&pipe);
    p.set_bind_group(0, &bg, &[]);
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
