//! The render side of retained layers (render_layers.rs, tasks/perf-plan.md P3 step 3): keeps
//! each item's texture, a ring of rows, renders the rows that changed with vello, and composites
//! the items into the content texture the frame's scene draws.
//!
//! Composite, in paint order, into a region-size texture C (ping-pong, straight alpha like vello's
//! output, combined premultiplied; an item painting less than half the region is composited over
//! its own rectangle only and copied back):
//! - a run: C = run over C (the run's texture read from its ring offset);
//! - a backdrop: B = the filter chain on C's region (render_fx `backdrop_texture`), then
//!   C = mix(C, B, coverage), the coverage being the element's fill rendered in white inside its
//!   layers. That is the element's group compositing whenever its opacity/mask is 0 or 1, or it
//!   draws nothing else where the mask is fractional (render_layers.rs falls back otherwise).
//!
//! GPU objects only, outside every arena (invariant 4); a new render side starts empty and the
//! main thread resends every item (render_layers `State::reset`).

use crate::render_fx::{Chain, GpuFx};
use crate::render_guard::{FrameGuard, Part};
use crate::render::video::{Out, Picture, Surface};
#[cfg(windows)]
use crate::render::video_share;
use crate::render_layers::{Body, Draw, Item, LayerFrame};
use std::sync::Arc;
use vello::kurbo::Rect;
use vello::peniko::{Color, ImageData, ImageFormat};
use vello::wgpu;

const WGSL: &str = r#"
// off: item texel = composite pixel + off (y modulo the height if `wrap`: a ring of rows);
// at: the composite pixel of the dispatch's first invocation.
struct P { off: vec2<i32>, region: vec2<i32>, k: f32, first: f32, at: vec2<i32>, wrap: i32 };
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

// An item's texture: a ring of rows (scrolled content), or cropped to what it paints.
fn ring(t: texture_2d<f32>, xy: vec2<i32>) -> vec4<f32> {
    var at = xy + p.off;
    if (p.wrap != 0) { at.y = at.y % i32(textureDimensions(t).y); }
    return load(t, at);
}

// C = layer over C.
@compute @workgroup_size(8, 8)
fn blend(@builtin(global_invocation_id) id: vec3<u32>) {
    let s = vec2<i32>(textureDimensions(acc));
    let xy = vec2<i32>(id.xy) + p.at;
    if (xy.x >= s.x || xy.y >= s.y) { return; }
    // The first pass starts the composite: nothing under it.
    let a = select(premul(textureLoad(acc, xy, 0)), vec4<f32>(0.0), p.first > 0.5);
    let c = premul(ring(layer, xy));
    textureStore(dst, xy, straight(c + a * (1.0 - c.a)));
}

// C = mix(C, B, coverage): B (`layer`, the filtered region at 1/k) sampled at C's xy, the
// coverage (`cover`, white inside the element) a ring like the layers.
@compute @workgroup_size(8, 8)
fn backdrop(@builtin(global_invocation_id) id: vec3<u32>) {
    let s = vec2<i32>(textureDimensions(acc));
    let xy = vec2<i32>(id.xy) + p.at;
    if (xy.x >= s.x || xy.y >= s.y) { return; }
    let a = premul(textureLoad(acc, xy, 0));
    let cov = ring(cover, xy).a;
    if (cov <= 0.0) { textureStore(dst, xy, straight(a)); return; }
    let uv = (vec2<f32>(xy - p.region) + 0.5) / p.k / vec2<f32>(textureDimensions(layer));
    let b = premul(textureSampleLevel(layer, samp, uv, 0.0));
    // A video frame (`first` set) goes over C by its own alpha; a backdrop replaces C.
    let hide = cov * select(1.0, b.a, p.first > 0.5);
    textureStore(dst, xy, straight(a * (1.0 - hide) + b * cov));
}

// The dispatch's rectangle back into the accumulator it came from (an item smaller than half
// the region is composited there and back instead of over the whole region).
@compute @workgroup_size(8, 8)
fn back(@builtin(global_invocation_id) id: vec3<u32>) {
    let s = vec2<i32>(textureDimensions(acc));
    let xy = vec2<i32>(id.xy) + p.at;
    if (xy.x >= s.x || xy.y >= s.y) { return; }
    textureStore(dst, xy, textureLoad(acc, xy, 0));
}
"#;

/// An item texture kept across frames.
struct Held {
    tex: wgpu::Texture,
    /// Changes when the texture is replaced (its bindings in the plan go stale).
    generation: u64,
}

pub(crate) struct Compositor {
    blend: wgpu::ComputePipeline,
    backdrop: wgpu::ComputePipeline,
    back: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    held: Vec<Held>,
    generation: u64,
    /// Where rows are rendered before they are copied into an item's ring.
    scratch: Option<wgpu::Texture>,
    plan: Option<Plan>,
    /// Where the last frame's items are, and the viewport's row in the band.
    places: Vec<Place>,
    shift: i64,
    /// What the last frame's items are and whether their textures are held, and its size.
    parts: Vec<(Body, bool)>,
    size: (u32, u32),
    /// The frames of its video items.
    videos: Vec<Video>,
}

/// Where an item's texture lies (render_layers `Item`).
#[derive(Clone, Copy)]
struct Place {
    offset: u32,
    rows: u32,
    band: bool,
    origin: [u32; 2],
    bounds: [u32; 4],
}

impl Place {
    /// Whether compositing its rectangle there and back beats the whole `w` x `h` region.
    fn small(&self, w: u32, h: u32) -> bool {
        let [x0, y0, x1, y1] = self.bounds;
        2 * ((x1 - x0).min(w) as u64 * (y1 - y0).min(h) as u64) < w as u64 * h as u64
    }

    /// The composite pixels [x0, y0, x1, y1) it paints, scrolled content `up` rows up.
    fn rect(&self, up: i64, w: u32, h: u32) -> [u32; 4] {
        let [x0, y0, x1, y1] = self.bounds;
        let up = if self.band { up } else { 0 };
        let row = |y: u32| (y as i64 - up).clamp(0, h as i64) as u32;
        [x0.min(w), row(y0), x1.min(w), row(y1)]
    }
}

/// A video item's frame on the GPU.
struct Video {
    item: usize,
    out: Arc<Out>,
    /// Where it goes at the painted scroll, device px in the content region.
    rect: Rect,
    serial: u64,
    /// What is sampled: `uploaded`, or one of `opened`.
    tex: Option<wgpu::Texture>,
    /// The texture pixel frames are written into.
    uploaded: Option<wgpu::Texture>,
    /// The decoder's shared textures opened on this device (media/share.rs).
    #[cfg(windows)]
    opened: Vec<(u64, wgpu::Texture, windows::Win32::Graphics::Direct3D12::ID3D12Fence)>,
    /// The shared frame `tex` shows: held until the GPU is done with it.
    holds: Option<Arc<Surface>>,
}

impl Video {
    fn new(item: usize, out: Arc<Out>, rect: Rect) -> Video {
        Video { item, out, rect, serial: 0, tex: None, uploaded: None, #[cfg(windows)] opened: Vec::new(), holds: None }
    }

    /// Sample the decoder's texture itself; false: this device cannot open it.
    #[cfg(windows)]
    fn share(&mut self, s: &Arc<Surface>, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        let i = match self.opened.iter().position(|o| o.0 == s.id) {
            Some(i) => i,
            None => {
                let Some((tex, fence)) = video_share::open(device, s) else { return false };
                if self.opened.len() == 8 {
                    self.opened.remove(0);
                }
                self.opened.push((s.id, tex, fence));
                self.opened.len() - 1
            }
        };
        video_share::wait(queue, &self.opened[i].2, s);
        self.tex = Some(self.opened[i].1.clone());
        if let Some(old) = self.holds.replace(s.clone()) {
            queue.on_submitted_work_done(move || drop(old));
        }
        true
    }

    #[cfg(not(windows))]
    fn share(&mut self, _: &Arc<Surface>, _: &wgpu::Device, _: &wgpu::Queue) -> bool {
        false
    }

    /// Copy pixels to the GPU (software decode, a new video, drivers that cannot share).
    fn write(&mut self, frame: &ImageData, device: &wgpu::Device, queue: &wgpu::Queue) {
        let size = wgpu::Extent3d { width: frame.width, height: frame.height, depth_or_array_layers: 1 };
        let format = if frame.format == ImageFormat::Bgra8 { wgpu::TextureFormat::Bgra8Unorm } else { wgpu::TextureFormat::Rgba8Unorm };
        if self.uploaded.as_ref().is_none_or(|t| t.size() != size || t.format() != format) {
            self.uploaded = Some(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("sarko video"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            }));
        }
        let Some(tex) = &self.uploaded else { return };
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(frame.width * 4), rows_per_image: None };
        queue.write_texture(tex.as_image_copy(), frame.data.data(), layout, size);
        self.tex = Some(tex.clone());
        if let Some(old) = self.holds.take() {
            queue.on_submitted_work_done(move || drop(old));
        }
    }
}

const STRIDE: u64 = 256;
/// Bytes of one pass's parameters (the shader's `P`).
const PARAMS: usize = 48;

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
        #[cfg(windows)]
        video_share::announce(device);
        Compositor { blend: pipeline("blend"), backdrop: pipeline("backdrop"), back: pipeline("back"), layout, sampler, held: Vec::new(), generation: 0, scratch: None, plan: None, places: Vec::new(), shift: 0, parts: Vec::new(), size: (0, 0), videos: Vec::new() }
    }

    /// Bring the item textures up to date and composite them; the result is the texture `lf.image`
    /// stands for (render_list.rs draws it, or binds it to the image for a one-scene frame).
    pub(crate) fn run(&mut self, lf: LayerFrame, dy: i64, fx: &mut GpuFx, vello: &mut vello::Renderer, guard: &mut FrameGuard, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<wgpu::Texture> {
        let LayerFrame { items, size: (w, h), shift, .. } = lf;
        self.places.clear();
        self.shift = shift;
        // 1. Changed rows render, into the texture the item had, so the plan's bindings stay
        //    valid; unchanged items keep theirs.
        let params = |width, height| vello::RenderParams { base_color: Color::TRANSPARENT, width, height, antialiasing_method: vello::AaConfig::Area };
        let mut parts = Vec::with_capacity(items.len());
        for (i, Item { band, cols: tw, rows: th, origin, bounds, offset, draw, body }) in items.into_iter().enumerate() {
            self.places.push(Place { offset, rows: th, band, origin, bounds });
            let same = self.held.get(i).is_some_and(|x| (x.tex.width(), x.tex.height()) == (tw, th));
            // A render that overflows is caught by the frame's guard (the main thread then
            // resends every item whole).
            match draw {
                Draw::Keep => {}
                Draw::Full(scene) => {
                    if !same {
                        let tex = fx.fresh_target(device, tw, th);
                        self.generation += 1;
                        let held = Held { tex, generation: self.generation };
                        match self.held.get_mut(i) {
                            Some(old) => *old = held,
                            None => self.held.push(held),
                        }
                    }
                    if guard.render(vello, device, queue, &scene, &self.held[i].tex.create_view(&Default::default()), &params(tw, th), Part::Items).is_err() {
                        guard.fail();
                    }
                }
                Draw::Rows(rows) if same => {
                    if self.scratch.as_ref().is_none_or(|t| t.width() < w || t.height() < th) {
                        self.scratch = Some(fx.fresh_target(device, w, th));
                    }
                    let Some(scratch) = &self.scratch else { return None };
                    for (at, rows, scene) in rows {
                        if guard.render(vello, device, queue, &scene, &scratch.create_view(&Default::default()), &params(tw, rows), Part::Items).is_ok() {
                            let mut enc = device.create_command_encoder(&Default::default());
                            // Into the ring, in two pieces where it wraps.
                            let first = rows.min(th - at);
                            for (src, dst, n) in [(0, at, first), (first, 0, rows - first)] {
                                if n > 0 {
                                    let mut from = scratch.as_image_copy();
                                    from.origin.y = src;
                                    let mut to = self.held[i].tex.as_image_copy();
                                    to.origin.y = dst;
                                    enc.copy_texture_to_texture(from, to, wgpu::Extent3d { width: tw, height: n, depth_or_array_layers: 1 });
                                }
                            }
                            queue.submit([enc.finish()]);
                        } else {
                            guard.fail();
                        }
                    }
                }
                Draw::Rows(_) => {}
            }
            // Without a texture the item is left out (the main thread lost track).
            let ok = self.held.get(i).is_some_and(|x| (x.tex.width(), x.tex.height()) == (tw, th));
            if !ok {
                log::warn!(target: "render", "layer without a texture left out of the page: it may show white");
            }
            parts.push((body, ok));
        }
        self.held.truncate(parts.len());
        let mut old = std::mem::take(&mut self.videos);
        for (item, (body, ok)) in parts.iter().enumerate() {
            let Body::Video { out, rect } = body else { continue };
            if !ok {
                continue;
            }
            let mut v = match old.iter().position(|v| Arc::ptr_eq(&v.out, out)) {
                Some(i) => old.swap_remove(i),
                None => Video::new(item, out.clone(), *rect),
            };
            (v.item, v.rect) = (item, *rect);
            self.videos.push(v);
        }
        old.iter().for_each(|v| v.out.set_live(false));
        (self.parts, self.size) = (parts, (w, h));
        self.record(dy, fx, guard, device, queue)
    }

    /// Whether new video frames may be drawn without the engine: the render side tells the
    /// players, whose page then needs no repaint for them.
    pub(crate) fn set_live(&self, on: bool) {
        crate::render::video::none_live();
        self.videos.iter().for_each(|v| v.out.set_live(on));
    }

    /// A video has a frame the composite does not show yet.
    pub(crate) fn stale(&self) -> bool {
        self.videos.iter().any(|v| v.out.serial() != v.serial)
    }

    /// Point each video at its latest frame.
    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        for v in &mut self.videos {
            let Some((serial, picture, late_ms)) = v.out.latest() else { continue };
            if serial == v.serial {
                continue;
            }
            let t0 = std::time::Instant::now();
            let mut copied = false;
            let shared = match &picture {
                Picture::Surface(s) => v.share(s, device, queue),
                Picture::Pixels(_) => false,
            };
            if !shared {
                // A device that cannot open the decoder's textures: players send pixels again.
                if matches!(picture, Picture::Surface(_)) {
                    crate::render::video::set_adapter(0);
                }
                let Some(frame) = picture.pixels() else { continue };
                v.write(&frame, device, queue);
                copied = true;
            }
            let skipped = if v.serial == 0 { 0 } else { serial.saturating_sub(v.serial + 1) };
            v.serial = serial;
            crate::framelog::video(late_ms, skipped, copied, t0.elapsed());
        }
    }

    /// Composite the last frame's items, scrolled content `dy` device px further down the band
    /// than painted (the caller keeps it inside the band): the ring offsets, which move with
    /// the scroll, then every pass in one encoder.
    pub(crate) fn record(&mut self, dy: i64, fx: &mut GpuFx, guard: &mut FrameGuard, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<wgpu::Texture> {
        self.upload(device, queue);
        // The plan: rebuilt only when the structure changes (item textures, backdrop regions
        // in the viewport, filter chains, video frame sizes, size).
        let key = self.plan_key(&self.parts, self.size);
        if self.plan.as_ref().is_none_or(|p| p.key != key) {
            // The accumulators carry over (every frame writes them whole, or from each other).
            let acc = self.plan.take().map(|old| old.release(fx)).filter(|a| (a[0].width(), a[0].height()) == self.size);
            let plan = self.build(key, acc, &self.parts, self.size, fx, device, queue);
            self.plan = Some(plan);
        }
        let plan = self.plan.as_ref()?;
        let (w, h) = (plan.acc[0].width(), plan.acc[0].height());
        let mut bytes = vec![0u8; plan.slots as usize * STRIDE as usize];
        // Per slot, the pixels its passes cover.
        let mut covers = vec![[0, 0, w, h]; plan.slots as usize];
        for s in &plan.steps {
            let step = match s {
                Step::Compose { slot, item, region, k, first, back, .. } => Some((*slot, *item, *region, *k, *first, back.is_some())),
                Step::Video { slot, item, video, back, .. } => self.videos.get(*video).and_then(|v| {
                    let (rect, tex) = (v.rect, v.tex.as_ref()?);
                    let y = rect.y0 - if self.places[*item].band { dy as f64 } else { 0.0 };
                    Some((*slot, *item, [rect.x0.round() as i32, y.round() as i32], (rect.width() / tex.width() as f64) as f32, true, back.is_some()))
                }),
                Step::Chain(_) => None,
            };
            if let Some((slot, item, region, k, first, back)) = step {
                let place = self.places[item];
                let off = if place.band { (place.offset as i64 + dy).rem_euclid(place.rows.max(1) as i64) as i32 } else { -(place.origin[1] as i32) };
                let at = if back {
                    let r = place.rect(self.shift + dy, w, h);
                    covers[slot as usize] = r;
                    [r[0] as i32, r[1] as i32]
                } else {
                    [0, 0]
                };
                let p = &mut bytes[(slot * STRIDE) as usize..][..PARAMS];
                let first = if first { 1.0f32 } else { 0.0 };
                let words = [(-(place.origin[0] as i32)).to_le_bytes(), off.to_le_bytes(), region[0].to_le_bytes(), region[1].to_le_bytes(), k.to_le_bytes(), first.to_le_bytes(), at[0].to_le_bytes(), at[1].to_le_bytes(), i32::from(place.band).to_le_bytes()];
                p[..words.len() * 4].copy_from_slice(words.as_flattened());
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
                let (pipeline, bind, slot, back): (_, std::borrow::Cow<'_, wgpu::BindGroup>, _, _) = match s {
                    Step::Chain(c) => {
                        fx.record_in(c, &mut pass);
                        continue;
                    }
                    Step::Video { slot, item, video, from, back } => {
                        let Some(tex) = self.videos.get(*video).and_then(|v| v.tex.as_ref()) else { continue };
                        let bind = self.bind(device, &plan.params, *slot, tex, &plan.acc[*from], &plan.acc[1 - *from], &self.held[*item].tex);
                        (&self.backdrop, std::borrow::Cow::Owned(bind), *slot, back)
                    }
                    Step::Compose { backdrop, bind, slot, back, .. } => (if *backdrop { &self.backdrop } else { &self.blend }, std::borrow::Cow::Borrowed(bind), *slot, back),
                };
                let [x0, y0, x1, y1] = covers[slot as usize];
                let (gx, gy) = (x1.saturating_sub(x0).div_ceil(8), y1.saturating_sub(y0).div_ceil(8));
                if gx == 0 || gy == 0 {
                    continue;
                }
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &*bind, &[]);
                pass.dispatch_workgroups(gx, gy, 1);
                if let Some(back) = back {
                    pass.set_pipeline(&self.back);
                    pass.set_bind_group(0, back, &[]);
                    pass.dispatch_workgroups(gx, gy, 1);
                }
            }
        }
        guard.end(&mut enc);
        queue.submit([enc.finish()]);
        Some(plan.acc[plan.result].clone())
    }

    /// What the plan depends on besides per-frame offsets.
    fn plan_key(&self, parts: &[(Body, bool)], (w, h): (u32, u32)) -> u64 {
        use std::hash::{BuildHasher, Hasher};
        let mut hs = foldhash::fast::FixedState::default().build_hasher();
        hs.write_u32(w);
        hs.write_u32(h);
        for (i, (body, ok)) in parts.iter().enumerate() {
            hs.write_u8(*ok as u8);
            hs.write_u8(self.places[i].small(w, h) as u8);
            if let Some(held) = self.held.get(i) {
                hs.write_u64(held.generation);
            }
            hs.write_u8(self.videos.iter().any(|v| v.item == i && v.tex.is_some()) as u8);
            if let Body::Backdrop { k, ops, .. } = body {
                let (region, bw, bh) = viewport_region(body, (w, h)).unwrap_or_default();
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
    fn build(&self, key: u64, acc: Option<[wgpu::Texture; 2]>, parts: &[(Body, bool)], (w, h): (u32, u32), fx: &mut GpuFx, device: &wgpu::Device, queue: &wgpu::Queue) -> Plan {
        let acc = acc.unwrap_or_else(|| [fx.fresh_target(device, w, h), fx.fresh_target(device, w, h)]);
        let params = device.create_buffer(&wgpu::BufferDescriptor { label: Some("sarko-compose"), size: (parts.len().max(1) as u64) * STRIDE, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut steps = Vec::new();
        let (mut a, mut slots) = (0usize, 0u64);
        for (item, (body, ok)) in parts.iter().enumerate() {
            if !ok {
                continue; // nothing held for it (cannot happen unless the main thread lost track)
            }
            let held = &self.held[item].tex;
            // A small item goes there and back; the first pass must write the whole region.
            let small = !steps.is_empty() && self.places[item].small(w, h);
            let back = |slot| small.then(|| self.bind(device, &params, slot, held, &acc[1 - a], &acc[a], held));
            match body {
                Body::Run => {
                    let bind = self.bind(device, &params, slots, held, &acc[a], &acc[1 - a], held);
                    steps.push(Step::Compose { backdrop: false, bind, slot: slots, item, region: [0, 0], k: 1.0, first: steps.is_empty(), back: back(slots) });
                }
                Body::Backdrop { k, ops, .. } => {
                    let Some((region, bw, bh)) = viewport_region(body, (w, h)) else { continue };
                    let chain = fx.chain(device, queue, &acc[a], Some((region, *k)), bw, bh, ops, true);
                    let bind = self.bind(device, &params, slots, &chain.out, &acc[a], &acc[1 - a], held);
                    let back = back(slots);
                    steps.push(Step::Chain(chain));
                    steps.push(Step::Compose { backdrop: true, bind, slot: slots, item, region, k: *k as f32, first: false, back });
                }
                // The backdrop pass with the video frame as B.
                Body::Video { .. } => {
                    let Some(video) = self.videos.iter().position(|v| v.item == item && v.tex.is_some()) else { continue };
                    steps.push(Step::Video { slot: slots, item, video, from: a, back: back(slots) });
                }
            }
            slots += 1;
            if !small {
                a = 1 - a;
            }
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
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: params, offset: slot * STRIDE, size: std::num::NonZeroU64::new(PARAMS as u64) }) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view(out)) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&view(cover)) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        })
    }
}

/// A backdrop's region in the composite, clipped to it as blitz-paint clips it to the viewport
/// when it paints the backdrop itself (same 1/k grid): origin and the filtered image's size.
/// None if nothing of it is visible.
fn viewport_region(body: &Body, (w, h): (u32, u32)) -> Option<([i32; 2], u32, u32)> {
    let Body::Backdrop { region, k, .. } = body else { return None };
    let r = region.intersect(vello::kurbo::Rect::new(0.0, 0.0, w as f64, h as f64));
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
        /// The item drawn: its ring offset changes per frame.
        item: usize,
        region: [i32; 2],
        k: f32,
        /// The first pass: the accumulator starts transparent.
        first: bool,
        /// Copies the result back into the accumulator it came from (`Place::small`).
        back: Option<wgpu::BindGroup>,
    },
    /// The backdrop pass with `videos[video]`'s current frame as B, from accumulator `from`.
    /// Bound when recorded: the texture changes with the frame.
    Video { slot: u64, item: usize, video: usize, from: usize, back: Option<wgpu::BindGroup> },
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
    /// Give the filter textures back; the accumulators are returned.
    fn release(self, fx: &mut GpuFx) -> [wgpu::Texture; 2] {
        for s in self.steps {
            if let Step::Chain(c) = s {
                fx.release(c);
            }
        }
        self.acc
    }
}
