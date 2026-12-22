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

use crate::render_fx::{Chain, GpuFx};
use crate::render_guard::{FrameGuard, Part};
use crate::render_layers::{Body, Item, LayerFrame, Space};
use vello::peniko::Color;
use vello::wgpu;

const WGSL: &str = r#"
struct P { off: vec2<i32>, region: vec2<i32>, k: f32, first: f32, pad2: vec2<f32> };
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
    // The first pass starts the composite: nothing under it.
    let a = select(premul(textureLoad(acc, xy, 0)), vec4<f32>(0.0), p.first > 0.5);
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
    /// Changes when the texture is replaced (its bindings in the plan go stale).
    generation: u64,
}

pub(crate) struct Compositor {
    blend: wgpu::ComputePipeline,
    backdrop: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    held: Vec<Held>,
    generation: u64,
    plan: Option<Plan>,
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
        Compositor { blend: pipeline("blend"), backdrop: pipeline("backdrop"), layout, sampler, held: Vec::new(), generation: 0, plan: None }
    }

    /// Bring the item textures up to date and composite them; `lf.image` draws the result.
    pub(crate) fn run(&mut self, lf: LayerFrame, fx: &mut GpuFx, vello: &mut vello::Renderer, guard: &mut FrameGuard, device: &wgpu::Device, queue: &wgpu::Queue) {
        let LayerFrame { items, size: (w, h), shift, image } = lf;
        // 1. Changed items render (their filter jobs first) into the texture they had, so the
        //    plan's bindings stay valid; unchanged ones keep theirs.
        let mut parts = Vec::with_capacity(items.len());
        for (i, Item { space, hash, size, scene, jobs, body }) in items.into_iter().enumerate() {
            if let Some(scene) = scene {
                for job in jobs {
                    fx.run_job(job, vello, guard, device, queue);
                }
                let same = self.held.get(i).is_some_and(|h| (h.tex.width(), h.tex.height()) == size);
                if !same {
                    let tex = fx.fresh_target(device, size.0, size.1);
                    self.generation += 1;
                    let held = Held { hash, tex, generation: self.generation };
                    match self.held.get_mut(i) {
                        Some(old) => fx.give_back(std::mem::replace(old, held).tex),
                        None => self.held.push(held),
                    }
                }
                let params = vello::RenderParams { base_color: Color::TRANSPARENT, width: size.0, height: size.1, antialiasing_method: vello::AaConfig::Area };
                // An overflow here is caught by the frame's guard like any other render.
                let _ = guard.render(vello, device, queue, &scene, &self.held[i].tex.create_view(&Default::default()), &params, Part::Items);
                self.held[i].hash = hash;
            }
            let ok = self.held.get(i).is_some_and(|h| h.hash == hash);
            parts.push((space, body, ok));
        }
        while self.held.len() > parts.len() {
            if let Some(h) = self.held.pop() {
                fx.give_back(h.tex);
            }
        }
        // 2. The plan: rebuilt only when the structure changes (item textures, backdrop regions
        //    in the viewport, filter chains, size).
        let key = self.plan_key(&parts, (w, h), shift);
        if self.plan.as_ref().is_none_or(|p| p.key != key) {
            if let Some(old) = self.plan.take() {
                old.release(fx);
            }
            let plan = self.build(key, &parts, (w, h), shift, fx, device, queue);
            self.plan = Some(plan);
        }
        let Some(plan) = self.plan.as_ref() else { return };
        // 3. This frame: the offsets that move with the scroll, then every pass in one encoder.
        let mut bytes = vec![0u8; plan.slots as usize * STRIDE as usize];
        for s in &plan.steps {
            if let Step::Compose { slot, band, region, k, first, .. } = s {
                let off = if *band { shift as i32 } else { 0 };
                let p = &mut bytes[(*slot * STRIDE) as usize..][..32];
                for (j, v) in [0, off, region[0], region[1]].into_iter().enumerate() {
                    p[j * 4..j * 4 + 4].copy_from_slice(&v.to_le_bytes());
                }
                p[16..20].copy_from_slice(&k.to_le_bytes());
                p[20..24].copy_from_slice(&(if *first { 1.0f32 } else { 0.0 }).to_le_bytes());
            }
        }
        if !bytes.is_empty() {
            queue.write_buffer(&plan.params, 0, &bytes);
        }
        let mut enc = device.create_command_encoder(&Default::default());
        guard.begin(&mut enc, Part::Compute);
        if plan.clear {
            if device.features().contains(wgpu::Features::CLEAR_TEXTURE) {
                enc.clear_texture(&plan.acc[0], &wgpu::ImageSubresourceRange::default());
            }
            // ponytail: without CLEAR_TEXTURE a plan that does not start with a run keeps last
            // frame's pixels under its first backdrop; only pages starting with a backdrop and
            // drivers without the feature. Clear with a compute pass if that ever shows up.
        }
        // One compute pass for the whole composite: wgpu-core makes every pass its own D3D12
        // command list, ~0.1 ms of render-thread CPU each (tasks/gpu-cost.md). Dispatches in a
        // pass are separate usage scopes, so the order and barriers are as before.
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            for s in &plan.steps {
                match s {
                    Step::Chain(c) => fx.record_in(c, &mut pass),
                    Step::Compose { backdrop, bind, .. } => {
                        pass.set_pipeline(if *backdrop { &self.backdrop } else { &self.blend });
                        pass.set_bind_group(0, bind, &[]);
                        pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
                    }
                }
            }
        }
        guard.end(&mut enc);
        queue.submit([enc.finish()]);
        // The frame's scene draws the result (vello copies it into its image atlas).
        let base = wgpu::TexelCopyTextureInfoBase { texture: plan.acc[plan.result].clone(), mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All };
        vello.override_image(&image, Some(base));
    }

    /// What the plan depends on besides per-frame offsets.
    fn plan_key(&self, parts: &[(Space, Body, bool)], (w, h): (u32, u32), shift: f64) -> u64 {
        use std::hash::{BuildHasher, Hasher};
        let mut hs = foldhash::fast::FixedState::default().build_hasher();
        hs.write_u32(w);
        hs.write_u32(h);
        for (i, (space, body, ok)) in parts.iter().enumerate() {
            hs.write_u8(*space as u8 | (*ok as u8) << 2);
            if let Some(held) = self.held.get(i) {
                hs.write_u64(held.generation);
            }
            if let Body::Backdrop { k, ops, .. } = body {
                let (region, bw, bh) = viewport_region(*space, body, (w, h), shift).unwrap_or_default();
                hs.write_i32(region[0]);
                hs.write_i32(region[1]);
                hs.write_u32(bw);
                hs.write_u32(bh);
                hs.write_u64(k.to_bits());
                hs.write(format!("{ops:?}").as_bytes());
            }
        }
        hs.finish()
    }

    /// The composite's passes for this structure: accumulators, a filter chain per backdrop,
    /// and every pass's bindings, made once.
    #[allow(clippy::too_many_arguments)]
    fn build(&self, key: u64, parts: &[(Space, Body, bool)], (w, h): (u32, u32), shift: f64, fx: &mut GpuFx, device: &wgpu::Device, queue: &wgpu::Queue) -> Plan {
        let acc = [fx.fresh_target(device, w, h), fx.fresh_target(device, w, h)];
        let params = device.create_buffer(&wgpu::BufferDescriptor { label: Some("sarko-compose"), size: (parts.len().max(1) as u64) * STRIDE, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut steps = Vec::new();
        let (mut a, mut slots) = (0usize, 0u64);
        for (i, (space, body, ok)) in parts.iter().enumerate() {
            if !ok {
                continue; // nothing held for it (cannot happen unless the main thread lost track)
            }
            let held = &self.held[i].tex;
            let band = *space == Space::Band;
            match body {
                Body::Run => {
                    let bind = self.bind(device, &params, slots, held, &acc[a], &acc[1 - a], held);
                    steps.push(Step::Compose { backdrop: false, bind, slot: slots, band, region: [0, 0], k: 1.0, first: steps.is_empty() });
                }
                Body::Backdrop { k, ops, .. } => {
                    let Some((region, bw, bh)) = viewport_region(*space, body, (w, h), shift) else { continue };
                    let chain = fx.chain(device, queue, &acc[a], Some((region, *k)), bw, bh, ops, true);
                    let bind = self.bind(device, &params, slots, &chain.out, &acc[a], &acc[1 - a], held);
                    steps.push(Step::Chain(chain));
                    steps.push(Step::Compose { backdrop: true, bind, slot: slots, band, region, k: *k as f32, first: false });
                }
            }
            slots += 1;
            a = 1 - a;
        }
        // Without a first run to start the composite, it starts from transparent.
        let clear = !matches!(steps.first(), Some(Step::Compose { first: true, .. }));
        Plan { key, acc, steps, params, slots, result: a, clear }
    }

    /// Bindings of one composite pass (parameters at `slot` of `params`).
    #[allow(clippy::too_many_arguments)]
    fn bind(&self, device: &wgpu::Device, params: &wgpu::Buffer, slot: u64, layer: &wgpu::Texture, acc: &wgpu::Texture, out: &wgpu::Texture, cover: &wgpu::Texture) -> wgpu::BindGroup {
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sarko-compose"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view(layer)) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view(acc)) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: params, offset: slot * STRIDE, size: std::num::NonZeroU64::new(32) }) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view(out)) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&view(cover)) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        })
    }
}

/// A backdrop's region in the composite (viewport space), clipped to it as blitz-paint clips
/// it to the viewport when it paints the backdrop itself (same 1/k grid): origin and the filtered
/// image's size. None if nothing of it is visible.
fn viewport_region(space: Space, body: &Body, (w, h): (u32, u32), shift: f64) -> Option<([i32; 2], u32, u32)> {
    let Body::Backdrop { region, k, .. } = body else { return None };
    let off = if space == Space::Band { shift } else { 0.0 };
    let r = (*region + vello::kurbo::Vec2::new(0.0, -off)).intersect(vello::kurbo::Rect::new(0.0, 0.0, w as f64, h as f64));
    if r.width() < 1.0 || r.height() < 1.0 {
        return None;
    }
    Some(([r.x0.round() as i32, r.y0.round() as i32], (r.width() / k).ceil() as u32, (r.height() / k).ceil() as u32))
}

/// One step of a plan.
enum Step {
    Chain(Chain),
    Compose {
        backdrop: bool,
        bind: wgpu::BindGroup,
        slot: u64,
        /// The layer sits in band space: offset by the band shift each frame.
        band: bool,
        region: [i32; 2],
        k: f32,
        /// The first pass: the accumulator starts transparent.
        first: bool,
    },
}

/// The composite for one structure of items (`Compositor::build`), recorded every frame.
struct Plan {
    key: u64,
    acc: [wgpu::Texture; 2],
    steps: Vec<Step>,
    params: wgpu::Buffer,
    slots: u64,
    /// The accumulator holding the result.
    result: usize,
    clear: bool,
}

impl Plan {
    fn release(self, fx: &mut GpuFx) {
        for s in self.steps {
            if let Step::Chain(c) = s {
                fx.release(c);
            }
        }
        let [a, b] = self.acc;
        fx.give_back(a);
        fx.give_back(b);
    }

}
