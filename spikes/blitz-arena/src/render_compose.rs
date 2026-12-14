//! The render side of retained layers (render_layers.rs, tasks/perf-plan.md P3 step 3): keeps
//! each item's texture while its hash stays, renders changed items with vello, and composites the
//! items into the content texture the frame's scene draws.
//!
//! Composite, in paint order, into a region-size texture C (ping-pong, straight alpha like vello's
//! output, combined premultiplied):
//! - a run: C = run over C (band runs moved by the band shift);
//! - a backdrop: B = the filter chain on C's region (render_fx `backdrop_texture`), then
//!   C = mix(C, B, coverage), the coverage being the element's fill rendered in white inside its
//!   layers. That is the element's group compositing whenever its opacity/mask is 0 or 1, or it
//!   draws nothing else where the mask is fractional (render_layers.rs falls back otherwise).
//!
//! GPU objects only, outside every arena (invariant 4); a new render side starts empty and the
//! main thread resends every item (render_layers `State::reset`).

use crate::render_fx::GpuFx;
use crate::render_guard::FrameGuard;
use crate::render_layers::{Body, Item, LayerFrame, Space};
use vello::peniko::Color;
use vello::wgpu;

const WGSL: &str = r#"
struct P { off: vec2<i32>, region: vec2<i32>, k: f32, pad: f32, pad2: vec2<f32> };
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

// C = layer over C; the layer pixel for C's xy is at xy + off.
@compute @workgroup_size(8, 8)
fn blend(@builtin(global_invocation_id) id: vec3<u32>) {
    let s = vec2<i32>(textureDimensions(acc));
    let xy = vec2<i32>(id.xy);
    if (xy.x >= s.x || xy.y >= s.y) { return; }
    let a = premul(textureLoad(acc, xy, 0));
    let c = premul(load(layer, xy + p.off));
    textureStore(dst, xy, straight(c + a * (1.0 - c.a)));
}

// C = mix(C, B, coverage): B (`layer`, the filtered region at 1/k) sampled at C's xy, the
// coverage (`cover`, white inside the element) at xy + off.
@compute @workgroup_size(8, 8)
fn backdrop(@builtin(global_invocation_id) id: vec3<u32>) {
    let s = vec2<i32>(textureDimensions(acc));
    let xy = vec2<i32>(id.xy);
    if (xy.x >= s.x || xy.y >= s.y) { return; }
    let a = premul(textureLoad(acc, xy, 0));
    let cov = load(cover, xy + p.off).a;
    if (cov <= 0.0) { textureStore(dst, xy, straight(a)); return; }
    let uv = (vec2<f32>(xy - p.region) + 0.5) / p.k / vec2<f32>(textureDimensions(layer));
    let b = premul(textureSampleLevel(layer, samp, uv, 0.0));
    textureStore(dst, xy, straight(a * (1.0 - cov) + b * cov));
}
"#;

/// An item texture kept across frames.
struct Held {
    hash: u64,
    tex: wgpu::Texture,
}

pub(crate) struct Compositor {
    blend: wgpu::ComputePipeline,
    backdrop: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    held: Vec<Held>,
}

const STRIDE: u64 = 256;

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
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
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
        let params = device.create_buffer(&wgpu::BufferDescriptor { label: Some("sarko-compose"), size: 64 * STRIDE, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        Compositor { blend: pipeline("blend"), backdrop: pipeline("backdrop"), layout, sampler, params, held: Vec::new() }
    }

    /// Bring the item textures up to date and composite them; binds `lf.image` to the result.
    pub(crate) fn run(&mut self, lf: LayerFrame, fx: &mut GpuFx, vello: &mut vello::Renderer, guard: &mut FrameGuard, device: &wgpu::Device, queue: &wgpu::Queue) {
        let LayerFrame { items, size: (w, h), shift, image } = lf;
        // 1. Changed items render (their filter jobs first); unchanged ones keep their texture.
        let mut bodies = Vec::with_capacity(items.len());
        for (i, Item { space, hash, size, scene, jobs, body }) in items.into_iter().enumerate() {
            if let Some(scene) = scene {
                for job in jobs {
                    fx.run_job(job, vello, guard, device, queue);
                }
                let tex = fx.segment_target(device, size.0, size.1);
                let params = vello::RenderParams { base_color: Color::TRANSPARENT, width: size.0, height: size.1, antialiasing_method: vello::AaConfig::Area };
                // An overflow here is caught by the frame's guard like any other render.
                let _ = guard.render(vello, device, queue, &scene, &tex.create_view(&Default::default()), &params);
                let held = Held { hash, tex };
                match self.held.get_mut(i) {
                    Some(old) => fx.give_back(std::mem::replace(old, held).tex),
                    None => self.held.push(held),
                }
            }
            let ok = self.held.get(i).is_some_and(|h| h.hash == hash);
            bodies.push((space, body, ok));
        }
        while self.held.len() > bodies.len() {
            if let Some(h) = self.held.pop() {
                fx.give_back(h.tex);
            }
        }
        // 2. The composite, ping-pong between two region-size textures.
        let mut enc = device.create_command_encoder(&Default::default());
        let mut acc = if device.features().contains(wgpu::Features::CLEAR_TEXTURE) {
            let t = fx.segment_target(device, w, h);
            enc.clear_texture(&t, &wgpu::ImageSubresourceRange::default());
            t
        } else {
            fx.fresh_target(device, w, h) // new textures start zeroed
        };
        let mut slot = 0u64;
        for (i, (space, body, ok)) in bodies.into_iter().enumerate() {
            if !ok {
                continue; // nothing held for it (cannot happen unless the main thread lost track)
            }
            // Item space to C: band items sit `shift` lower in their texture.
            let off = if space == Space::Band { shift as i32 } else { 0 };
            let out = fx.segment_target(device, w, h);
            match body {
                Body::Run => {
                    let tex = &self.held[i].tex;
                    self.pass(device, queue, &mut enc, &self.blend, tex, &acc, &out, tex, [0, off], [0, 0], 1.0, slot);
                }
                Body::Backdrop { region, k, ops, .. } => {
                    // The region in C (viewport space), clipped to it as blitz-paint clips it to
                    // the viewport when it paints the backdrop itself (same 1/k sampling grid).
                    let region = (region + vello::kurbo::Vec2::new(0.0, -(off as f64))).intersect(vello::kurbo::Rect::new(0.0, 0.0, w as f64, h as f64));
                    if region.width() < 1.0 || region.height() < 1.0 {
                        fx.give_back(out);
                        continue;
                    }
                    let (bw, bh) = ((region.width() / k).ceil() as u32, (region.height() / k).ceil() as u32);
                    // The chain reads C as it is now: submit what composited it first.
                    queue.submit([std::mem::replace(&mut enc, device.create_command_encoder(&Default::default())).finish()]);
                    let b = fx.backdrop_texture(&acc, [region.x0.round() as i32, region.y0.round() as i32], k, bw, bh, &ops, device, queue);
                    let cover = &self.held[i].tex;
                    self.pass(device, queue, &mut enc, &self.backdrop, &b, &acc, &out, cover, [0, off], [region.x0.round() as i32, region.y0.round() as i32], k as f32, slot);
                    queue.submit([std::mem::replace(&mut enc, device.create_command_encoder(&Default::default())).finish()]);
                    fx.give_back(b);
                }
            }
            slot += 1;
            fx.give_back(std::mem::replace(&mut acc, out));
        }
        queue.submit([enc.finish()]);
        fx.bind(vello, image, acc);
    }

    /// One composite pass into `out`.
    #[allow(clippy::too_many_arguments)]
    fn pass(&self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, pipeline: &wgpu::ComputePipeline, layer: &wgpu::Texture, acc: &wgpu::Texture, out: &wgpu::Texture, cover: &wgpu::Texture, off: [i32; 2], region: [i32; 2], k: f32, slot: u64) {
        let offset = (slot % 64) * STRIDE;
        let mut p = Vec::with_capacity(32);
        for v in [off[0], off[1], region[0], region[1]] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        for v in [k, 0.0, 0.0, 0.0] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        queue.write_buffer(&self.params, offset, &p);
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sarko-compose"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view(layer)) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view(acc)) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &self.params, offset, size: std::num::NonZeroU64::new(32) }) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view(out)) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&view(cover)) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        let mut pass = enc.begin_compute_pass(&Default::default());
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind, &[]);
        let (w, h) = (out.width(), out.height());
        pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
    }
}
