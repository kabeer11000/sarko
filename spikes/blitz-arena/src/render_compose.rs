//! The render side of retained layers (render_layers.rs, tasks/compositor.md): keeps tile
//! textures by content hash, renders new tiles with vello, and composites the tiles into the
//! content texture the frame's scene draws.
//!
//! Composite, in paint order, into a region-size accumulator A (straight alpha like vello's
//! output, combined premultiplied), each pass limited to its item's rectangle on screen:
//! - a run tile: A = tile over A;
//! - a backdrop: B = the filter chain on A's region (render_fx), then A = mix(A, B, coverage),
//!   the coverage being the element's fill rendered in white inside its layers. That is the
//!   element's group compositing whenever its opacity/mask is 0 or 1, or it draws nothing else
//!   where the mask is fractional (render_layers.rs falls back otherwise).
//!
//! A pass writes the scratch texture S over its rectangle and copies it back to A (a storage
//! texture cannot be read and written in one pass), so a frame costs the area of its tiles, not
//! a full-region pass per item.
//!
//! GPU objects only, outside every arena (invariant 4). Tiles not drawn in a frame are released;
//! a tile that arrives without its scene and is not held (a new render side) is skipped and the
//! frame reported lost, so the main thread resends everything (render_layers `State::reset`).

use crate::render_fx::{Chain, GpuFx};
use crate::render_guard::FrameGuard;
use crate::render_layers::{Body, Item, LayerFrame, Space};
use std::collections::HashMap;
use vello::peniko::Color;
use vello::wgpu;

const WGSL: &str = r#"
struct P { off: vec2<i32>, region: vec2<i32>, k: f32, first: f32, base: vec2<i32> };
@group(0) @binding(0) var layer: texture_2d<f32>;
@group(0) @binding(1) var acc: texture_2d<f32>;
@group(0) @binding(2) var<uniform> p: P;
@group(0) @binding(3) var dst: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(4) var cover: texture_2d<f32>;
@group(0) @binding(5) var samp: sampler;

fn premul(c: vec4<f32>) -> vec4<f32> { return vec4<f32>(c.rgb * c.a, c.a); }
fn straight(c: vec4<f32>) -> vec4<f32> {
    if (c.a <= 0.0) { return vec4<f32>(0.0); }
    return vec4<f32>(c.rgb / c.a, c.a);
}
fn load(t: texture_2d<f32>, xy: vec2<i32>) -> vec4<f32> {
    let s = vec2<i32>(textureDimensions(t));
    if (any(xy < vec2<i32>(0)) || any(xy >= s)) { return vec4<f32>(0.0); }
    return textureLoad(t, xy, 0);
}

// A = layer over A over the pass's rectangle (from `base`); the layer pixel for A's xy is at
// xy + off. `first`: clear (nothing under it).
@compute @workgroup_size(8, 8)
fn blend(@builtin(global_invocation_id) id: vec3<u32>) {
    let s = vec2<i32>(textureDimensions(acc));
    let xy = vec2<i32>(id.xy) + p.base;
    if (xy.x >= s.x || xy.y >= s.y) { return; }
    let a = select(premul(textureLoad(acc, xy, 0)), vec4<f32>(0.0), p.first > 0.5);
    let c = premul(load(layer, xy + p.off));
    textureStore(dst, xy, straight(c + a * (1.0 - c.a)));
}

// A = mix(A, B, coverage): B (`layer`, the filtered region at 1/k) sampled at A's xy, the
// coverage (`cover`, white inside the element) at xy + off.
@compute @workgroup_size(8, 8)
fn backdrop(@builtin(global_invocation_id) id: vec3<u32>) {
    let s = vec2<i32>(textureDimensions(acc));
    let xy = vec2<i32>(id.xy) + p.base;
    if (xy.x >= s.x || xy.y >= s.y) { return; }
    let a = premul(textureLoad(acc, xy, 0));
    let cov = load(cover, xy + p.off).a;
    if (cov <= 0.0) { textureStore(dst, xy, straight(a)); return; }
    let uv = (vec2<f32>(xy - p.region) + 0.5) / p.k / vec2<f32>(textureDimensions(layer));
    let b = premul(textureSampleLevel(layer, samp, uv, 0.0));
    textureStore(dst, xy, straight(a * (1.0 - cov) + b * cov));
}
"#;

/// Uniform slot stride (wgpu's minimum uniform offset alignment).
const STRIDE: u64 = 256;
/// Released tile textures kept for reuse.
const FREE_MAX: usize = 24;

pub(crate) struct Compositor {
    blend: wgpu::ComputePipeline,
    backdrop: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Tile textures by content hash, with the frame they were last drawn in.
    held: HashMap<u64, (wgpu::Texture, u64)>,
    /// Released tile textures for reuse.
    free: Vec<wgpu::Texture>,
    /// Backdrop filter chains by what they depend on, with the frame they were last used in.
    chains: HashMap<u64, (Chain, u64)>,
    /// Bindings of a pass by what it binds (a tile, or a backdrop's chain and coverage), with
    /// the frame they were last used in: the pass's parameters are a dynamic offset.
    binds: HashMap<u64, (wgpu::BindGroup, u64)>,
    /// Accumulator A and scratch S (region size).
    acc: Option<[wgpu::Texture; 2]>,
    /// Pass parameters, one STRIDE slot per pass, and its capacity in slots.
    params: Option<(wgpu::Buffer, u64)>,
    frame: u64,
}

impl Compositor {
    pub(crate) fn new(device: &wgpu::Device) -> Compositor {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("sarko-compose"), source: wgpu::ShaderSource::Wgsl(WGSL.into()) });
        let tex = |binding, filterable| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sarko-compose"),
            entries: &[
                tex(0, true),
                tex(1, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: std::num::NonZeroU64::new(32) },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format: wgpu::TextureFormat::Rgba8Unorm, view_dimension: wgpu::TextureViewDimension::D2 },
                    count: None,
                },
                tex(4, false),
                wgpu::BindGroupLayoutEntry { binding: 5, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("sarko-compose"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("sarko-compose"),
                layout: Some(&pl),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sarko-compose"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        Compositor { blend: pipeline("blend"), backdrop: pipeline("backdrop"), layout, sampler, held: HashMap::new(), free: Vec::new(), chains: HashMap::new(), binds: HashMap::new(), acc: None, params: None, frame: 0 }
    }

    /// A texture for a new tile: a released one of that size, or a new one.
    fn texture(&mut self, fx: &mut GpuFx, device: &wgpu::Device, (w, h): (u32, u32)) -> wgpu::Texture {
        match self.free.iter().position(|t| (t.width(), t.height()) == (w, h)) {
            Some(i) => self.free.swap_remove(i),
            None => fx.fresh_target(device, w, h),
        }
    }

    /// Bring the tile textures up to date and composite them; `lf.image` draws the result.
    /// False if a tile was neither sent nor held: the main thread must resend everything.
    pub(crate) fn run(&mut self, lf: LayerFrame, fx: &mut GpuFx, vello: &mut vello::Renderer, guard: &mut FrameGuard, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        let LayerFrame { items, size: (w, h), scroll, image } = lf;
        self.frame += 1;
        let frame = self.frame;
        if self.acc.as_ref().is_none_or(|a| (a[0].width(), a[0].height()) != (w, h)) {
            self.acc = None;
            self.free.clear();
            for (_, (c, _)) in self.chains.drain() {
                fx.release(c); // they read the old accumulator
            }
            self.binds.clear();
            self.acc = Some([fx.fresh_target(device, w, h), fx.fresh_target(device, w, h)]);
        }
        // 1. New tiles render (their filter jobs first) into a texture of their own.
        let mut parts = Vec::with_capacity(items.len());
        let mut lost = false;
        for Item { space, hash, size, origin, scene, jobs, body, .. } in items {
            if let Some(scene) = scene {
                for job in jobs {
                    fx.run_job(job, vello, guard, device, queue);
                }
                let tex = match self.held.remove(&hash) {
                    Some((t, _)) => t,
                    None => self.texture(fx, device, size),
                };
                let params = vello::RenderParams { base_color: Color::TRANSPARENT, width: size.0, height: size.1, antialiasing_method: vello::AaConfig::Area };
                // An overflow here is caught by the frame's guard like any other render.
                let _ = guard.render(vello, device, queue, &scene, &tex.create_view(&Default::default()), &params);
                self.held.insert(hash, (tex, frame));
            }
            match self.held.get_mut(&hash) {
                Some(h) => h.1 = frame,
                None => {
                    lost = true;
                    continue;
                }
            }
            parts.push((space, hash, size, origin, body));
        }
        // 2. The passes: each item's rectangle on screen.
        let [acc, scratch] = self.acc.as_ref().expect("accumulator").clone();
        let screen = vello::kurbo::Rect::new(0.0, 0.0, w as f64, h as f64);
        let mut passes = Vec::with_capacity(parts.len());
        for (space, hash, size, origin, body) in &parts {
            let dy = if *space == Space::Band { scroll } else { 0.0 };
            let tex = &self.held[hash].0;
            let at = vello::kurbo::Rect::new(origin.0 as f64, origin.1 as f64 - dy, (origin.0 + size.0 as i32) as f64, origin.1 as f64 - dy + size.1 as f64);
            let off = [-origin.0, (dy as i32) - origin.1];
            match body {
                Body::Run => {
                    let r = at.intersect(screen);
                    if r.is_zero_area() {
                        continue;
                    }
                    passes.push((None, tex.clone(), r, off, [0, 0], 1.0, *hash));
                }
                Body::Backdrop { region, k, ops, .. } => {
                    // The region on screen, clipped to it as blitz-paint clips it to the viewport
                    // when it paints the backdrop itself (same 1/k grid).
                    let r = (*region + vello::kurbo::Vec2::new(0.0, -dy)).intersect(screen);
                    if r.width() < 1.0 || r.height() < 1.0 {
                        continue;
                    }
                    let reg = [r.x0.round() as i32, r.y0.round() as i32];
                    let (cw, ch) = ((r.width() / k).ceil() as u32, (r.height() / k).ceil() as u32);
                    use std::hash::{BuildHasher, Hasher};
                    let mut hs = foldhash::fast::FixedState::default().build_hasher();
                    hs.write(format!("{reg:?} {cw} {ch} {k} {ops:?}").as_bytes());
                    let key = hs.finish();
                    if !self.chains.contains_key(&key) {
                        let c = fx.chain(device, queue, &acc, Some((reg, *k)), cw, ch, ops, true);
                        self.chains.insert(key, (c, frame));
                    }
                    self.chains.get_mut(&key).expect("chain").1 = frame;
                    passes.push((Some(key), tex.clone(), r, off, reg, *k as f32, *hash));
                }
            }
        }
        // Parameters, one slot per pass (plus the clear).
        let slots = passes.len() as u64 + 1;
        if self.params.as_ref().is_none_or(|(_, n)| *n < slots) {
            let n = slots.next_power_of_two().max(16);
            let buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("sarko-compose"), size: n * STRIDE, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            self.params = Some((buf, n));
            self.binds.clear(); // they bind the old buffer
        }
        let (params, _) = self.params.as_ref().expect("params");
        let mut bytes = vec![0u8; (slots * STRIDE) as usize];
        let mut put = |slot: u64, off: [i32; 2], region: [i32; 2], k: f32, first: bool, base: [i32; 2]| {
            let p = &mut bytes[(slot * STRIDE) as usize..][..32];
            for (j, v) in [off[0], off[1], region[0], region[1]].into_iter().enumerate() {
                p[j * 4..j * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            p[16..20].copy_from_slice(&k.to_le_bytes());
            p[20..24].copy_from_slice(&(if first { 1.0f32 } else { 0.0 }).to_le_bytes());
            p[24..28].copy_from_slice(&base[0].to_le_bytes());
            p[28..32].copy_from_slice(&base[1].to_le_bytes());
        };
        // Slot 0 clears A (a blend pass with nothing under it and nothing to draw).
        put(0, [i32::MIN / 2, 0], [0, 0], 1.0, true, [0, 0]);
        for (i, (_, _, r, off, region, k, _)) in passes.iter().enumerate() {
            put(i as u64 + 1, *off, *region, *k, false, [r.x0 as i32, r.y0 as i32]);
        }
        queue.write_buffer(params, 0, &bytes);
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let (layout, sampler, binds) = (&self.layout, &self.sampler, &mut self.binds);
        let mut bind = |key: u64, layer: &wgpu::Texture, cover: &wgpu::Texture| {
            let e = binds.entry(key).or_insert_with(|| {
                let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("sarko-compose"),
                    layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view(layer)) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view(&acc)) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: params, offset: 0, size: std::num::NonZeroU64::new(32) }) },
                        wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view(&scratch)) },
                        wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&view(cover)) },
                        wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(sampler) },
                    ],
                });
                (bg, frame)
            });
            e.1 = frame;
            e.0.clone()
        };
        let mut enc = device.create_command_encoder(&Default::default());
        let copy_back = |enc: &mut wgpu::CommandEncoder, r: [u32; 4]| {
            let origin = wgpu::Origin3d { x: r[0], y: r[1], z: 0 };
            enc.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo { texture: &scratch, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyTextureInfo { texture: &acc, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                wgpu::Extent3d { width: r[2], height: r[3], depth_or_array_layers: 1 },
            );
        };
        let dispatch = |enc: &mut wgpu::CommandEncoder, pipeline: &wgpu::ComputePipeline, bg: &wgpu::BindGroup, slot: u64, r: [u32; 4]| {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bg, &[(slot * STRIDE) as u32]);
            pass.dispatch_workgroups(r[2].div_ceil(8), r[3].div_ceil(8), 1);
        };
        let full = [0, 0, w, h];
        // Binding keys: a tile's hash; a backdrop's chain key mixed with its coverage's hash.
        dispatch(&mut enc, &self.blend, &bind(0, &acc, &acc), 0, full);
        copy_back(&mut enc, full);
        for (i, (chain, tex, r, _, _, _, hash)) in passes.iter().enumerate() {
            let rect = [r.x0 as u32, r.y0 as u32, (r.x1.ceil() as u32).min(w) - r.x0 as u32, (r.y1.ceil() as u32).min(h) - r.y0 as u32];
            if rect[2] == 0 || rect[3] == 0 {
                continue;
            }
            let slot = i as u64 + 1;
            match chain {
                None => dispatch(&mut enc, &self.blend, &bind(*hash, tex, tex), slot, rect),
                Some(key) => {
                    let c = &self.chains[key].0;
                    fx.record(c, &mut enc);
                    dispatch(&mut enc, &self.backdrop, &bind(key ^ hash.rotate_left(17), &c.out, tex), slot, rect);
                }
            }
            copy_back(&mut enc, rect);
        }
        queue.submit([enc.finish()]);
        // 3. Release what this frame did not draw.
        let stale: Vec<u64> = self.held.iter().filter(|(_, (_, f))| *f != frame).map(|(k, _)| *k).collect();
        for k in stale {
            if let Some((t, _)) = self.held.remove(&k) {
                // Beyond FREE_MAX it is dropped: fx's pool keeps every texture it is given, and
                // fresh_target never takes from it (tiles leaked VRAM until the GPU paged).
                if self.free.len() < FREE_MAX {
                    self.free.push(t);
                }
            }
        }
        self.binds.retain(|_, (_, f)| *f == frame);
        let stale: Vec<u64> = self.chains.iter().filter(|(_, (_, f))| *f != frame).map(|(k, _)| *k).collect();
        for k in stale {
            if let Some((c, _)) = self.chains.remove(&k) {
                fx.release(c);
            }
        }
        // The frame's scene draws the result (vello copies it into its image atlas).
        let base = wgpu::TexelCopyTextureInfoBase { texture: acc, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All };
        vello.override_image(&image, Some(base));
        !lost
    }
}
