//! Command buffers (webgpu.js records an encoder's commands and sends them once, at finish()),
//! render pipelines, texture uploads and readbacks (present, freeze).

use super::desc::{self, buffer_of, extent, origin, texture_of, u, view_of, E};
use super::table::{Dev, Obj, Table};
use crate::js::Ret;
use serde_json::Value as V;
use vello::wgpu;

fn id(v: &V) -> u32 {
    v.as_f64().unwrap_or(0.0) as u32
}

fn num(c: &[V], i: usize) -> f64 {
    c.get(i).and_then(V::as_f64).unwrap_or(0.0)
}

fn n32(c: &[V], i: usize) -> u32 {
    num(c, i) as u32
}

fn opt_u64(v: Option<&V>) -> Option<u64> {
    v.and_then(V::as_f64).map(|x| x as u64)
}

fn err(e: E) -> String {
    match e {
        E::Type(m) | E::Invalid(m) | E::Op(m) => m,
    }
}

fn color(v: Option<&V>) -> wgpu::Color {
    let Some(v) = v else { return wgpu::Color::TRANSPARENT };
    if let Some(a) = v.as_array() {
        let g = |i: usize| a.get(i).and_then(V::as_f64).unwrap_or(0.0);
        return wgpu::Color { r: g(0), g: g(1), b: g(2), a: g(3) };
    }
    let g = |k: &str| v.get(k).and_then(V::as_f64).unwrap_or(0.0);
    wgpu::Color { r: g("r"), g: g("g"), b: g("b"), a: g("a") }
}

fn store(v: &V, k: &str) -> wgpu::StoreOp {
    if v.get(k).and_then(V::as_str) == Some("discard") { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store }
}

/// GPUTexelCopyTextureInfo.
fn tex_info<'a>(t: &'a Table, v: &V) -> Result<wgpu::TexelCopyTextureInfo<'a>, E> {
    Ok(wgpu::TexelCopyTextureInfo {
        texture: texture_of(t, &v["texture"])?,
        mip_level: u(v, "mipLevel", 0) as u32,
        origin: origin(v.get("origin")),
        aspect: match v.get("aspect").and_then(V::as_str) {
            Some(s) => desc::en(s)?,
            None => wgpu::TextureAspect::All,
        },
    })
}

fn layout(v: &V) -> wgpu::TexelCopyBufferLayout {
    wgpu::TexelCopyBufferLayout { offset: u(v, "offset", 0), bytes_per_row: opt_u64(v.get("bytesPerRow")).map(|x| x as u32), rows_per_image: opt_u64(v.get("rowsPerImage")).map(|x| x as u32) }
}

fn buf_info<'a>(t: &'a Table, v: &V) -> Result<wgpu::TexelCopyBufferInfo<'a>, E> {
    Ok(wgpu::TexelCopyBufferInfo { buffer: buffer_of(t, &v["buffer"])?, layout: layout(v) })
}

/// encoder.finish(): replay the recorded commands into a wgpu command buffer.
pub(super) fn encode(t: &Table, dev: u32, json: &str) -> Result<wgpu::CommandBuffer, String> {
    let d = t.dev(dev)?;
    let cmds: Vec<V> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let mut enc = d.device.create_command_encoder(&Default::default());
    let mut it = cmds.iter().filter_map(V::as_array);
    while let Some(c) = it.next() {
        let at = |i: usize| c.get(i).unwrap_or(&V::Null);
        match c.first().and_then(V::as_str).unwrap_or("") {
            "c2b" => enc.copy_buffer_to_buffer(buffer_of(t, at(1)).map_err(err)?, num(c, 2) as u64, buffer_of(t, at(3)).map_err(err)?, num(c, 4) as u64, opt_u64(c.get(5))),
            "b2t" => enc.copy_buffer_to_texture(buf_info(t, at(1)).map_err(err)?, tex_info(t, at(2)).map_err(err)?, extent(at(3))),
            "t2b" => enc.copy_texture_to_buffer(tex_info(t, at(1)).map_err(err)?, buf_info(t, at(2)).map_err(err)?, extent(at(3))),
            "t2t" => enc.copy_texture_to_texture(tex_info(t, at(1)).map_err(err)?, tex_info(t, at(2)).map_err(err)?, extent(at(3))),
            "clr" => enc.clear_buffer(buffer_of(t, at(1)).map_err(err)?, num(c, 2) as u64, opt_u64(c.get(3))),
            "rqs" => match t.obj(id(at(1))) {
                Some(Obj::Query(q)) => enc.resolve_query_set(q, n32(c, 2)..n32(c, 2) + n32(c, 3), buffer_of(t, at(4)).map_err(err)?, num(c, 5) as u64),
                _ => return Err("resolveQuerySet: invalid GPUQuerySet".into()),
            },
            "cp" => {
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: None });
                for c in it.by_ref() {
                    match c.first().and_then(V::as_str).unwrap_or("") {
                        "end" => break,
                        "pip" => match t.obj(id(&c[1])) {
                            Some(Obj::Compute(p)) => pass.set_pipeline(p),
                            _ => return Err("setPipeline: invalid GPUComputePipeline".into()),
                        },
                        "bg" => pass.set_bind_group(n32(c, 1), bind_group(t, &c[2])?, &offsets(c.get(3))),
                        "wg" => pass.dispatch_workgroups(n32(c, 1), n32(c, 2).max(1), n32(c, 3).max(1)),
                        "wgi" => pass.dispatch_workgroups_indirect(buffer_of(t, &c[1]).map_err(err)?, num(c, 2) as u64),
                        _ => {}
                    }
                }
            }
            "rp" => render_pass(t, &mut enc, at(1), &mut it)?,
            _ => {}
        }
    }
    Ok(enc.finish())
}

fn offsets(v: Option<&V>) -> Vec<u32> {
    v.and_then(V::as_array).map_or(Vec::new(), |a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as u32).collect())
}

fn bind_group<'a>(t: &'a Table, v: &V) -> Result<Option<&'a wgpu::BindGroup>, String> {
    if v.is_null() {
        return Ok(None);
    }
    match t.obj(id(v)) {
        Some(Obj::Bg(g)) => Ok(Some(g)),
        _ => Err("setBindGroup: invalid GPUBindGroup".into()),
    }
}

fn render_pass<'c>(t: &Table, enc: &mut wgpu::CommandEncoder, v: &V, it: &mut impl Iterator<Item = &'c Vec<V>>) -> Result<(), String> {
    // A GPUTexture where a view is expected means its default view (made here, owned).
    let mut owned = std::collections::HashMap::new();
    let ds = v.get("depthStencilAttachment").filter(|d| !d.is_null());
    let atts = v.get("colorAttachments").and_then(V::as_array).into_iter().flatten().flat_map(|a| [a.get("view"), a.get("resolveTarget")]);
    for r in atts.chain([ds.and_then(|d| d.get("view"))]).flatten() {
        if let Some(Obj::Texture { t: tex, .. }) = t.obj(id(r)) {
            owned.entry(id(r)).or_insert_with(|| tex.create_view(&Default::default()));
        }
    }
    let mut colors = Vec::new();
    for a in v.get("colorAttachments").and_then(V::as_array).into_iter().flatten() {
        if a.is_null() {
            colors.push(None);
            continue;
        }
        let load = if a.get("loadOp").and_then(V::as_str) == Some("clear") { wgpu::LoadOp::Clear(color(a.get("clearValue"))) } else { wgpu::LoadOp::Load };
        colors.push(Some(wgpu::RenderPassColorAttachment {
            view: pick(&owned, t, &a["view"]).map_err(err)?,
            depth_slice: opt_u64(a.get("depthSlice")).map(|x| x as u32),
            resolve_target: match a.get("resolveTarget") {
                Some(r) if !r.is_null() => Some(pick(&owned, t, r).map_err(err)?),
                _ => None,
            },
            ops: wgpu::Operations { load, store: store(a, "storeOp") },
        }));
    }
    let depth = match v.get("depthStencilAttachment") {
        Some(a) if !a.is_null() => {
            let ops = |lk: &str, sk: &str, ck: &str, ro: &str, d: f64| -> Option<wgpu::Operations<f64>> {
                if a.get(ro).and_then(V::as_bool) == Some(true) || a.get(lk).is_none() {
                    return None;
                }
                let load = if a.get(lk).and_then(V::as_str) == Some("clear") { wgpu::LoadOp::Clear(a.get(ck).and_then(V::as_f64).unwrap_or(d)) } else { wgpu::LoadOp::Load };
                Some(wgpu::Operations { load, store: store(a, sk) })
            };
            let conv = |o: Option<wgpu::Operations<f64>>| o.map(|o| (o.load, o.store));
            let dops = conv(ops("depthLoadOp", "depthStoreOp", "depthClearValue", "depthReadOnly", 0.0)).map(|(l, s)| wgpu::Operations {
                load: match l {
                    wgpu::LoadOp::Clear(x) => wgpu::LoadOp::Clear(x as f32),
                    _ => wgpu::LoadOp::Load,
                },
                store: s,
            });
            let sops = conv(ops("stencilLoadOp", "stencilStoreOp", "stencilClearValue", "stencilReadOnly", 0.0)).map(|(l, s)| wgpu::Operations {
                load: match l {
                    wgpu::LoadOp::Clear(x) => wgpu::LoadOp::Clear(x as u32),
                    _ => wgpu::LoadOp::Load,
                },
                store: s,
            });
            Some(wgpu::RenderPassDepthStencilAttachment { view: pick(&owned, t, &a["view"]).map_err(err)?, depth_ops: dops, stencil_ops: sops })
        }
        _ => None,
    };
    let occlusion = match v.get("occlusionQuerySet").map(|q| t.obj(id(q))) {
        Some(Some(Obj::Query(q))) => Some(q),
        _ => None,
    };
    let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor { label: None, color_attachments: &colors, depth_stencil_attachment: depth, timestamp_writes: None, occlusion_query_set: occlusion, multiview_mask: None });
    for c in it.by_ref() {
        match c.first().and_then(V::as_str).unwrap_or("") {
            "end" => break,
            "pip" => match t.obj(id(&c[1])) {
                Some(Obj::Render(p)) => pass.set_pipeline(p),
                _ => return Err("setPipeline: invalid GPURenderPipeline".into()),
            },
            "bg" => pass.set_bind_group(n32(c, 1), bind_group(t, &c[2])?, &offsets(c.get(3))),
            "vb" => {
                let b = buffer_of(t, &c[2]).map_err(err)?;
                let off = num(c, 3) as u64;
                let end = opt_u64(c.get(4)).map_or(b.size(), |s| off + s);
                if end > off {
                    pass.set_vertex_buffer(n32(c, 1), b.slice(off..end));
                }
            }
            "ib" => {
                let b = buffer_of(t, &c[1]).map_err(err)?;
                let fmt = if c.get(2).and_then(V::as_str) == Some("uint32") { wgpu::IndexFormat::Uint32 } else { wgpu::IndexFormat::Uint16 };
                let off = num(c, 3) as u64;
                let end = opt_u64(c.get(4)).map_or(b.size(), |s| off + s);
                if end > off {
                    pass.set_index_buffer(b.slice(off..end), fmt);
                }
            }
            "d" => pass.draw(n32(c, 3)..n32(c, 3) + n32(c, 1), n32(c, 4)..n32(c, 4) + n32(c, 2)),
            "di" => pass.draw_indexed(n32(c, 3)..n32(c, 3) + n32(c, 1), num(c, 4) as i32, n32(c, 5)..n32(c, 5) + n32(c, 2)),
            "dind" => pass.draw_indirect(buffer_of(t, &c[1]).map_err(err)?, num(c, 2) as u64),
            "diind" => pass.draw_indexed_indirect(buffer_of(t, &c[1]).map_err(err)?, num(c, 2) as u64),
            "vp" => pass.set_viewport(num(c, 1) as f32, num(c, 2) as f32, num(c, 3) as f32, num(c, 4) as f32, num(c, 5) as f32, num(c, 6) as f32),
            "sc" => pass.set_scissor_rect(n32(c, 1), n32(c, 2), n32(c, 3), n32(c, 4)),
            "bc" => pass.set_blend_constant(color(c.get(1))),
            "sr" => pass.set_stencil_reference(n32(c, 1)),
            "oq" => pass.begin_occlusion_query(n32(c, 1)),
            "eoq" => pass.end_occlusion_query(),
            "bundles" => return Err("executeBundles: render bundles are not supported yet".into()),
            _ => {}
        }
    }
    Ok(())
}

fn pick<'a>(owned: &'a std::collections::HashMap<u32, wgpu::TextureView>, t: &'a Table, r: &V) -> Result<&'a wgpu::TextureView, E> {
    match owned.get(&id(r)) {
        Some(v) => Ok(v),
        None => view_of(t, r),
    }
}

/// createRenderPipeline.
pub(super) fn render_pipeline(t: &Table, device: &wgpu::Device, v: &V) -> Result<Obj, E> {
    let vs = v.get("vertex").ok_or_else(|| E::Type("vertex is required".into()))?;
    let vmod = desc::shader_of(t, &vs["module"])?;
    let mut attrs: Vec<Vec<wgpu::VertexAttribute>> = Vec::new();
    let vbufs_json: Vec<&V> = vs.get("buffers").and_then(V::as_array).into_iter().flatten().collect();
    for bl in &vbufs_json {
        let mut list = Vec::new();
        for a in bl.get("attributes").and_then(V::as_array).into_iter().flatten() {
            list.push(wgpu::VertexAttribute { format: desc::en(a.get("format").and_then(V::as_str).unwrap_or(""))?, offset: u(a, "offset", 0), shader_location: u(a, "shaderLocation", 0) as u32 });
        }
        attrs.push(list);
    }
    let mut vbufs = Vec::new();
    for (bl, list) in vbufs_json.iter().zip(&attrs) {
        vbufs.push((!bl.is_null()).then(|| wgpu::VertexBufferLayout {
            array_stride: u(bl, "arrayStride", 0),
            step_mode: if bl.get("stepMode").and_then(V::as_str) == Some("instance") { wgpu::VertexStepMode::Instance } else { wgpu::VertexStepMode::Vertex },
            attributes: list,
        }));
    }
    let p = v.get("primitive").unwrap_or(&V::Null);
    let primitive = wgpu::PrimitiveState {
        topology: en_or(p, "topology", wgpu::PrimitiveTopology::TriangleList)?,
        strip_index_format: match p.get("stripIndexFormat").and_then(V::as_str) {
            Some(s) => Some(desc::en(s)?),
            None => None,
        },
        front_face: en_or(p, "frontFace", wgpu::FrontFace::Ccw)?,
        cull_mode: match p.get("cullMode").and_then(V::as_str) {
            Some("front") => Some(wgpu::Face::Front),
            Some("back") => Some(wgpu::Face::Back),
            _ => None,
        },
        unclipped_depth: p.get("unclippedDepth").and_then(V::as_bool).unwrap_or(false),
        polygon_mode: wgpu::PolygonMode::Fill,
        conservative: false,
    };
    let depth_stencil = match v.get("depthStencil") {
        Some(ds) if !ds.is_null() => {
            let face = |k: &str| -> Result<wgpu::StencilFaceState, E> {
                let f = ds.get(k).unwrap_or(&V::Null);
                Ok(wgpu::StencilFaceState {
                    compare: en_or(f, "compare", wgpu::CompareFunction::Always)?,
                    fail_op: en_or(f, "failOp", wgpu::StencilOperation::Keep)?,
                    depth_fail_op: en_or(f, "depthFailOp", wgpu::StencilOperation::Keep)?,
                    pass_op: en_or(f, "passOp", wgpu::StencilOperation::Keep)?,
                })
            };
            Some(wgpu::DepthStencilState {
                format: desc::en(ds.get("format").and_then(V::as_str).unwrap_or(""))?,
                depth_write_enabled: ds.get("depthWriteEnabled").and_then(V::as_bool),
                depth_compare: match ds.get("depthCompare").and_then(V::as_str) {
                    Some(s) => Some(desc::en(s)?),
                    None => None,
                },
                stencil: wgpu::StencilState { front: face("stencilFront")?, back: face("stencilBack")?, read_mask: u(ds, "stencilReadMask", 0xFFFF_FFFF) as u32, write_mask: u(ds, "stencilWriteMask", 0xFFFF_FFFF) as u32 },
                bias: wgpu::DepthBiasState { constant: ds.get("depthBias").and_then(V::as_f64).unwrap_or(0.0) as i32, slope_scale: ds.get("depthBiasSlopeScale").and_then(V::as_f64).unwrap_or(0.0) as f32, clamp: ds.get("depthBiasClamp").and_then(V::as_f64).unwrap_or(0.0) as f32 },
            })
        }
        _ => None,
    };
    let ms = v.get("multisample").unwrap_or(&V::Null);
    let multisample = wgpu::MultisampleState { count: u(ms, "count", 1) as u32, mask: u(ms, "mask", 0xFFFF_FFFF), alpha_to_coverage_enabled: ms.get("alphaToCoverageEnabled").and_then(V::as_bool).unwrap_or(false) };
    let fs = v.get("fragment").filter(|f| !f.is_null());
    let mut targets = Vec::new();
    for tg in fs.and_then(|f| f.get("targets")).and_then(V::as_array).into_iter().flatten() {
        if tg.is_null() {
            targets.push(None);
            continue;
        }
        let comp = |c: Option<&V>| -> Result<wgpu::BlendComponent, E> {
            let c = c.unwrap_or(&V::Null);
            Ok(wgpu::BlendComponent { src_factor: en_or(c, "srcFactor", wgpu::BlendFactor::One)?, dst_factor: en_or(c, "dstFactor", wgpu::BlendFactor::Zero)?, operation: en_or(c, "operation", wgpu::BlendOperation::Add)? })
        };
        let blend = match tg.get("blend") {
            Some(bl) if !bl.is_null() => Some(wgpu::BlendState { color: comp(bl.get("color"))?, alpha: comp(bl.get("alpha"))? }),
            _ => None,
        };
        targets.push(Some(wgpu::ColorTargetState { format: desc::en(tg.get("format").and_then(V::as_str).unwrap_or(""))?, blend, write_mask: wgpu::ColorWrites::from_bits_truncate(u(tg, "writeMask", 0xF) as u32) }));
    }
    let fmod = match fs {
        Some(f) => Some(desc::shader_of(t, &f["module"])?),
        None => None,
    };
    let (vc, fc) = (desc::constants(vs), fs.map(desc::constants).unwrap_or_default());
    let vconsts: Vec<(&str, f64)> = vc.iter().map(|(k, x)| (k.as_str(), *x)).collect();
    let fconsts: Vec<(&str, f64)> = fc.iter().map(|(k, x)| (k.as_str(), *x)).collect();
    let pd = wgpu::RenderPipelineDescriptor {
        label: v.get("label").and_then(V::as_str),
        layout: desc::layout_of(t, v)?,
        vertex: wgpu::VertexState { module: vmod, entry_point: vs.get("entryPoint").and_then(V::as_str), compilation_options: wgpu::PipelineCompilationOptions { constants: &vconsts, zero_initialize_workgroup_memory: true }, buffers: &vbufs },
        primitive,
        depth_stencil,
        multisample,
        fragment: fmod.map(|m| wgpu::FragmentState { module: m, entry_point: fs.and_then(|f| f.get("entryPoint")).and_then(V::as_str), compilation_options: wgpu::PipelineCompilationOptions { constants: &fconsts, zero_initialize_workgroup_memory: true }, targets: &targets }),
        multiview_mask: None,
        cache: None,
    };
    Ok(Obj::Render(device.create_render_pipeline(&pd)))
}

fn en_or<T: serde::de::DeserializeOwned>(v: &V, k: &str, d: T) -> Result<T, E> {
    match v.get(k).and_then(V::as_str) {
        Some(s) => desc::en(s),
        None => Ok(d),
    }
}

/// queue.writeTexture(destination, data, dataLayout, size): JSON {destination, dataLayout, size}.
pub(super) fn write_texture(t: &Table, dev: u32, json: &str, data: &[u8]) -> Ret {
    let Ok(v) = serde_json::from_str::<V>(json) else { return Ret::Throw("TypeError: bad writeTexture arguments".into()) };
    let Ok(d) = t.dev(dev) else { return Ret::Undef };
    match tex_info(t, &v["destination"]) {
        Ok(dst) => d.queue.write_texture(dst, data, layout(&v["dataLayout"]), extent(&v["size"])),
        Err(e) => t.invalid(dev, err(e)),
    }
    Ret::Undef
}

/// copyExternalImageToTexture from straight-alpha RGBA `rgba` (w x h).
pub(super) fn copy_external(t: &Table, dev: u32, json: &str, w: u32, h: u32, rgba: &[u8]) -> Ret {
    let Ok(v) = serde_json::from_str::<V>(json) else { return Ret::Throw("TypeError: bad copyExternalImageToTexture arguments".into()) };
    let Ok(d) = t.dev(dev) else { return Ret::Undef };
    let dst = match tex_info(t, &v["destination"]) {
        Ok(x) => x,
        Err(e) => {
            t.invalid(dev, err(e));
            return Ret::Undef;
        }
    };
    let size = extent(&v["size"]);
    let o = origin(v.get("origin"));
    let (flip, premul) = (v.get("flipY").and_then(V::as_bool).unwrap_or(false), v.get("premultipliedAlpha").and_then(V::as_bool).unwrap_or(false));
    let bgra = matches!(dst.texture.format(), wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
    if !matches!(dst.texture.format(), wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb) && !bgra {
        t.invalid(dev, "copyExternalImageToTexture: only rgba8unorm/bgra8unorm destinations are supported");
        return Ret::Undef;
    }
    if o.x + size.width > w || o.y + size.height > h || rgba.len() < (w * h * 4) as usize {
        t.invalid(dev, "copyExternalImageToTexture: source rectangle out of bounds");
        return Ret::Undef;
    }
    let mut px = Vec::with_capacity((size.width * size.height * 4) as usize);
    for row in 0..size.height {
        let sy = if flip { h - 1 - (o.y + row) } else { o.y + row };
        let s = ((sy * w + o.x) * 4) as usize;
        for p in rgba[s..s + (size.width * 4) as usize].chunks_exact(4) {
            let a = p[3] as u32;
            let mut q = [p[0], p[1], p[2], p[3]];
            if premul {
                for c in &mut q[..3] {
                    *c = ((*c as u32 * a + 127) / 255) as u8;
                }
            }
            if bgra {
                q.swap(0, 2);
            }
            px.extend_from_slice(&q);
        }
    }
    let lay = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.width * 4), rows_per_image: Some(size.height) };
    d.queue.write_texture(dst, &px, lay, wgpu::Extent3d { depth_or_array_layers: 1, ..size });
    Ret::Undef
}

// ---------------------------------------------------------------------------------------
// Readback and upload (freeze/revive, present).

/// Most a tab saves at freeze; beyond it contents are lost (ponytail: a fixed cap; budget it
/// against the snapshot size per tab when pages hit it).
const SAVE_CAP: u64 = 256 << 20;

/// (bytes per texel, rows padded to 256) of an uncompressed format.
fn texel(t: &wgpu::Texture) -> Option<u32> {
    desc::saveable(t.format(), t.sample_count()).then(|| t.format().block_copy_size(None)).flatten()
}

/// Copies of every saved mip: (mip, size, padded bytes per row, staging buffer).
fn copy_texture(d: &Dev, enc: &mut wgpu::CommandEncoder, t: &wgpu::Texture) -> Vec<(u32, wgpu::Extent3d, u32, wgpu::Buffer)> {
    let Some(bpp) = texel(t) else { return Vec::new() };
    let mut out = Vec::new();
    for mip in 0..t.mip_level_count() {
        let mut size = t.size().mip_level_size(mip, t.dimension());
        if t.dimension() != wgpu::TextureDimension::D3 {
            size.depth_or_array_layers = t.depth_or_array_layers();
        }
        let row = (size.width * bpp).div_ceil(256) * 256;
        let buf = d.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (row * size.height * size.depth_or_array_layers) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: t, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(size.height) } },
            size,
        );
        out.push((mip, size, row, buf));
    }
    out
}

fn unpad(bpp: u32, size: wgpu::Extent3d, row: u32, data: &[u8], out: &mut Vec<u8>) {
    let w = (size.width * bpp) as usize;
    for r in 0..(size.height * size.depth_or_array_layers) as usize {
        out.extend_from_slice(&data[r * row as usize..r * row as usize + w]);
    }
}

/// Map every buffer for reading and wait. False if mapping failed.
fn map_all(d: &Dev, bufs: &[&wgpu::Buffer]) -> bool {
    let ok = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for b in bufs {
        let ok = ok.clone();
        b.map_async(wgpu::MapMode::Read, .., move |r| {
            if r.is_ok() {
                ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }
    let _ = d.device.poll(wgpu::PollType::wait_indefinitely());
    ok.load(std::sync::atomic::Ordering::Relaxed) == bufs.len()
}

/// Freeze: the contents of every live buffer and saveable texture, by id.
pub(super) fn read_all(t: &Table) -> Vec<(u32, Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut budget = SAVE_CAP;
    for (&dev, d) in t.devs() {
        let mut enc = d.device.create_command_encoder(&Default::default());
        let mut bufs: Vec<(u32, wgpu::Buffer, u64)> = Vec::new(); // (id, staging, size)
        let mut direct: Vec<(u32, &wgpu::Buffer)> = Vec::new(); // MAP_READ buffers
        let mut texs: Vec<(u32, u32, Vec<(u32, wgpu::Extent3d, u32, wgpu::Buffer)>)> = Vec::new();
        for (&id, (odev, o)) in &t.objs {
            if *odev != dev || t.is_dead(id) {
                continue;
            }
            match o {
                Obj::Buffer { b, mapped: Some((off, size)), .. } => {
                    // Mapped by the page: what the mapping holds now (the page writes back at unmap).
                    let mut data = vec![0u8; b.size() as usize];
                    if *size > 0 {
                        if let Ok(v) = b.get_mapped_range(*off..off + size) {
                            data[*off as usize..(off + size) as usize].copy_from_slice(&v);
                        }
                    }
                    out.push((id, data, true));
                }
                Obj::Buffer { b, usage, .. } if b.size() > 0 && b.size() <= budget => {
                    budget -= b.size();
                    if usage & 1 != 0 {
                        direct.push((id, b));
                    } else {
                        let s = d.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: b.size().div_ceil(4) * 4, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                        enc.copy_buffer_to_buffer(b, 0, &s, 0, b.size() & !3);
                        bufs.push((id, s, b.size()));
                    }
                }
                Obj::Texture { t: tex, canvas: false } => {
                    let bytes = texel(tex).map_or(0, |bpp| (tex.width() * tex.height() * tex.depth_or_array_layers() * bpp) as u64 * 4 / 3);
                    if bytes > 0 && bytes <= budget {
                        budget -= bytes;
                        texs.push((id, texel(tex).unwrap_or(4), copy_texture(d, &mut enc, tex)));
                    }
                }
                _ => {}
            }
        }
        d.queue.submit([enc.finish()]);
        let mut all: Vec<&wgpu::Buffer> = bufs.iter().map(|b| &b.1).chain(direct.iter().map(|b| b.1)).collect();
        all.extend(texs.iter().flat_map(|t| t.2.iter().map(|m| &m.3)));
        if !map_all(d, &all) {
            let errs: Vec<String> = d.drain_errors().into_iter().map(|e| e.1).collect();
            eprintln!("gpu: freeze readback failed on device {dev}; contents not saved: {errs:?}");
            continue;
        }
        for (id, s, size) in &bufs {
            if let Ok(v) = s.get_mapped_range(..) {
                out.push((*id, v[..*size as usize & !3].to_vec(), false));
            }
        }
        for (id, b) in &direct {
            if let Ok(v) = b.get_mapped_range(..) {
                out.push((*id, v.to_vec(), false));
            }
            b.unmap();
        }
        for (id, bpp, mips) in &texs {
            let mut data = Vec::new();
            for (_, size, row, s) in mips {
                if let Ok(v) = s.get_mapped_range(..) {
                    unpad(*bpp, *size, *row, &v, &mut data);
                }
            }
            out.push((*id, data, false));
        }
    }
    out
}

/// Revive: upload a texture's saved mips (the layout read_all produced).
pub(super) fn upload_texture(d: &Dev, t: &wgpu::Texture, data: &[u8]) {
    let Some(bpp) = texel(t) else { return };
    let mut at = 0usize;
    for mip in 0..t.mip_level_count() {
        let mut size = t.size().mip_level_size(mip, t.dimension());
        if t.dimension() != wgpu::TextureDimension::D3 {
            size.depth_or_array_layers = t.depth_or_array_layers();
        }
        let len = (size.width * bpp * size.height * size.depth_or_array_layers) as usize;
        if at + len > data.len() {
            return;
        }
        d.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: t, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &data[at..at + len],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.width * bpp), rows_per_image: Some(size.height) },
            size,
        );
        at += len;
    }
}

/// Present: mip 0 of an 8-bit RGBA/BGRA texture as RGBA (alpha untouched).
pub(super) fn read_texture_rgba(d: &Dev, t: &wgpu::Texture) -> Option<Vec<u8>> {
    let bgra = match t.format() {
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => false,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => true,
        _ => return None,
    };
    let (w, h) = (t.width(), t.height());
    let row = (w * 4).div_ceil(256) * 256;
    let buf = d.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (row * h) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    let mut enc = d.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        t.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    d.queue.submit([enc.finish()]);
    if !map_all(d, &[&buf]) {
        return None;
    }
    let v = buf.get_mapped_range(..).ok()?;
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    unpad(4, wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 }, row, &v, &mut px);
    if bgra {
        px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    }
    Some(px)
}
