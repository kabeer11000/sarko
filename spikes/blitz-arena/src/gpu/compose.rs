//! WebGPU canvases on the GPU renderer without a readback. When the page's device is the
//! renderer's (device.rs `share`), present copies the canvas texture into a per-canvas
//! Rgba8Unorm texture (alpha mode applied) and vello draws that texture wherever the canvas
//! element's image is painted (`vello::Renderer::override_image`, keyed by an outside stand-in
//! blob). The element keeps an arena image of the right size whose blob id changes every
//! present (so retained layers repaint) while its bytes are shared and never read on this path;
//! the mirror (render_mirror.rs) swaps it for the stand-in. At freeze the pixels are read back
//! into the arena once (mod.rs), so a hibernated tab shows its last frame on any renderer.
//!
//! Everything here is outside arenas; the render thread only sees wgpu handles and outside
//! blobs (invariants 2 and 4).

use super::table::{lock, Dev};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use vello::peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};
use vello::wgpu;

struct Comp {
    /// Outside stand-in: what vello sees in the scene; its blob id keys the override.
    fake: ImageData,
    /// None: `fake` holds the pixels (`present_pixels`), or the broker has the texture
    /// (`stand_in`).
    tex: Option<wgpu::Texture>,
    /// Arena blob ids of the element image (the last two presents) mapped to `fake`.
    arena_ids: [u64; 2],
}

#[derive(Default)]
struct Registry {
    /// (slot, canvas node) -> compositor texture.
    comps: HashMap<(usize, u64), Comp>,
    /// Arena blob id -> stand-in blob (the mirror's lookup).
    by_arena: HashMap<u64, Blob<u8>>,
    /// For the render thread: overrides to set (Some) or remove (None) before its next frame.
    pending: Vec<(ImageData, Option<wgpu::Texture>)>,
    /// Replaced or dropped canvases of content processes, (slot, node, stand-in, scenes to go):
    /// scenes on their way or still being drawn use them, so they go some scenes later (`retire`).
    retired: Vec<(usize, u64, ImageData, u8)>,
    /// Arena blob id -> the canvas's pixels, while a renderer without its texture draws.
    pixels: HashMap<u64, Blob<u8>>,
}

impl Registry {
    /// Canvas `node`'s element image now carries arena blob `arena_id` (0: no element here).
    fn shown(&mut self, slot: usize, node: u64, arena_id: u64) {
        let Some(c) = self.comps.get_mut(&(slot, node)).filter(|_| arena_id != 0) else { return };
        self.by_arena.remove(&c.arena_ids[0]);
        c.arena_ids = [c.arena_ids[1], arena_id];
        self.by_arena.insert(arena_id, c.fake.data.clone());
    }

    /// `old`, canvas `node` of `slot`, is no longer presented.
    fn forget(&mut self, slot: usize, node: u64, old: Comp) {
        for id in old.arena_ids {
            self.by_arena.remove(&id);
        }
        if super::gl::remote::is_owner(slot) {
            self.retired.push((slot, node, old.fake, 3));
        } else if old.tex.is_some() {
            self.pending.push((old.fake, None));
        }
    }
}

static REG: Mutex<Option<Registry>> = Mutex::new(None);

fn reg<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    f(lock(&REG).get_or_insert_with(Default::default))
}

/// render_mirror.rs Mirror::blob: the stand-in for an arena blob presented here.
pub fn mirror_blob(arena_id: u64) -> Option<Blob<u8>> {
    reg(|r| r.pixels.get(&arena_id).or_else(|| r.by_arena.get(&arena_id)).cloned())
}

/// The canvases of `slot` the compositor shows.
pub(super) fn shown(slot: usize) -> Vec<u64> {
    reg(|r| r.comps.keys().filter(|k| k.0 == slot).map(|k| k.1).collect())
}

/// Draw canvases from `px` (canvas node, its pixels) instead of their textures; empty: as before.
pub(super) fn set_pixels(slot: usize, px: Vec<(u64, Blob<u8>)>) {
    reg(|r| {
        r.pixels.clear();
        for (node, b) in px {
            if let Some(c) = r.comps.get(&(slot, node)) {
                r.pixels.extend(c.arena_ids.map(|id| (id, b.clone())));
            }
        }
    });
}

/// render_mirror.rs Mirror::mip: stand-ins have no pixels to downscale.
pub fn is_stand_in(id: u64) -> bool {
    reg(|r| r.comps.values().any(|c| c.fake.data.id() == id))
}

/// render_gpu.rs GpuRender::frame, on the render thread before vello renders.
pub fn sync_overrides(vello: &mut vello::Renderer, instance: &wgpu::Instance, device: &wgpu::Device) {
    if !super::device::is_renderer(instance, device) {
        return; // the textures are another renderer's: a foreign handle ends the process
    }
    let pending = reg(|r| std::mem::take(&mut r.pending));
    for (img, tex) in pending {
        let info = tex.map(|texture| wgpu::TexelCopyTextureInfoBase { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All });
        vello.override_image(&img, info);
    }
}

/// Another device renders now (device.rs `share`): the textures here are of no use to it. Each
/// canvas is back with its next present.
pub(super) fn renderer_changed() {
    reg(|r| {
        r.pending.clear();
        let gone: Vec<(usize, u64)> = r.comps.iter().filter(|(_, c)| c.tex.is_some()).map(|(k, _)| *k).collect();
        for k in gone {
            for id in r.comps.remove(&k).map_or([0; 2], |c| c.arena_ids) {
                r.by_arena.remove(&id);
            }
        }
    });
}

/// Drop the slot's canvases (freeze, tab closed, navigation).
pub(super) fn drop_slot(slot: usize) {
    reg(|r| {
        let gone: Vec<(usize, u64)> = r.comps.keys().filter(|k| k.0 == slot).copied().collect();
        for k in gone {
            if let Some(c) = r.comps.remove(&k) {
                r.forget(slot, k.1, c);
            }
        }
    });
}

/// Another scene of content process `slot` is decoded (`all`: the process is gone): nothing draws
/// what was replaced three scenes ago (one may be decoding and one drawing during a present).
pub fn retire(slot: usize, all: bool) {
    reg(|r| {
        let (mut gone, mut keep) = (Vec::new(), Vec::new());
        for mut x in r.retired.drain(..) {
            x.3 -= (x.0 == slot) as u8;
            if x.0 == slot && (all || x.3 == 0) { gone.push((x.2, None)) } else { keep.push(x) }
        }
        r.retired = keep;
        r.pending.extend(gone);
    });
}

/// Content process: canvas `node` was presented before, in another size.
pub(super) fn resized(slot: usize, node: u64, w: u32, h: u32) -> bool {
    reg(|r| r.comps.get(&(slot, node)).is_some_and(|c| (c.fake.width, c.fake.height) != (w, h)))
}

/// Content process: canvas `node` was presented in the broker as a w x h frame; its element image
/// carries arena blob `arena_id`. The recorded scene refers to it by node (ipc/scene.rs).
pub(super) fn stand_in(slot: usize, node: u64, w: u32, h: u32, arena_id: u64) {
    reg(|r| {
        if r.comps.get(&(slot, node)).is_none_or(|c| (c.fake.width, c.fake.height) != (w, h)) {
            let fake = ImageData { data: Blob::new(Arc::new(Vec::<u8>::new())), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h };
            if let Some(old) = r.comps.insert((slot, node), Comp { fake, tex: None, arena_ids: [0; 2] }) {
                r.forget(slot, node, old);
            }
        }
        r.shown(slot, node, arena_id);
    });
}

/// Content process, recording a scene: the canvas whose stand-in blob `id` is.
pub fn node_of(id: u64) -> Option<u64> {
    reg(|r| r.comps.iter().find(|(_, c)| c.fake.data.id() == id).map(|(k, _)| k.1))
}

/// Broker, reading a scene: what canvas `node` of content process `slot` shows in this size, which
/// is the one before for a scene recorded just before a resize. None before its first present.
pub fn image(slot: usize, node: u64, size: (u32, u32)) -> Option<ImageData> {
    reg(|r| {
        let old = r.retired.iter().rev().filter(|x| (x.0, x.1) == (slot, node)).map(|x| &x.2);
        r.comps.get(&(slot, node)).map(|c| &c.fake).into_iter().chain(old).find(|i| (i.width, i.height) == size).cloned()
    })
}

/// Broker without a GPU renderer: a frame's pixels (straight RGBA, top row first).
pub(super) fn present_pixels(slot: usize, node: u64, w: u32, h: u32, px: Vec<u8>) {
    let fake = ImageData { data: Blob::from(px), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h };
    reg(|r| {
        if let Some(old) = r.comps.insert((slot, node), Comp { fake, tex: None, arena_ids: [0; 2] }) {
            r.forget(slot, node, old);
        }
    });
}

/// The pixels of the frame canvas `node` shows; `read` reads a texture back.
pub(super) fn frame(slot: usize, node: u64, read: impl FnOnce(&wgpu::Texture) -> Option<Vec<u8>>) -> Option<(u32, u32, Vec<u8>)> {
    let (img, tex) = reg(|r| r.comps.get(&(slot, node)).map(|c| (c.fake.clone(), c.tex.clone())))?;
    let px = match tex {
        Some(t) => read(&t)?,
        None => img.data.data().to_vec(),
    };
    Some((img.width, img.height, px))
}

/// Fullscreen-triangle copy of a canvas texture into Rgba8Unorm, per alpha mode.
struct Blit {
    layout: wgpu::BindGroupLayout,
    /// [opaque, premultiplied] x [as is, flipped vertically (WebGL's bottom-up rows)].
    pipes: [[wgpu::RenderPipeline; 2]; 2],
}

const BLIT: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
  return vec4f(p * 2.0 - 1.0, 0.0, 1.0);
}
fn at(p: vec4f, flip: bool) -> vec2i {
  let y = select(i32(p.y), i32(textureDimensions(src).y) - 1 - i32(p.y), flip);
  return vec2i(i32(p.x), y);
}
fn unpremul(c: vec4f) -> vec4f {
  if (c.a <= 0.0) { return vec4f(0.0); }
  return vec4f(c.rgb / c.a, c.a);
}
@fragment fn opaque(@builtin(position) p: vec4f) -> @location(0) vec4f { return vec4f(textureLoad(src, at(p, false), 0).rgb, 1.0); }
@fragment fn premul(@builtin(position) p: vec4f) -> @location(0) vec4f { return unpremul(textureLoad(src, at(p, false), 0)); }
@fragment fn opaque_flip(@builtin(position) p: vec4f) -> @location(0) vec4f { return vec4f(textureLoad(src, at(p, true), 0).rgb, 1.0); }
@fragment fn premul_flip(@builtin(position) p: vec4f) -> @location(0) vec4f { return unpremul(textureLoad(src, at(p, true), 0)); }
"#;

fn blit(instance: &wgpu::Instance, device: &wgpu::Device) -> Arc<Blit> {
    // One device at a time: only the renderer's presents here (both: device.rs `is_renderer`).
    static B: Mutex<Option<(wgpu::Instance, wgpu::Device, Arc<Blit>)>> = Mutex::new(None);
    let mut b = lock(&B);
    if let Some((_, _, b)) = b.as_ref().filter(|b| b.0 == *instance && b.1 == *device) {
        return b.clone();
    }
    let new = Arc::new({
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("canvas blit"), source: wgpu::ShaderSource::Wgsl(BLIT.into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: None,
            }],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipe = |fs: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("canvas blit"),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some(fs), compilation_options: Default::default(), targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())] }),
                multiview_mask: None,
                cache: None,
            })
        };
        Blit { pipes: [[pipe("opaque"), pipe("opaque_flip")], [pipe("premul"), pipe("premul_flip")]], layout }
    });
    *b = Some((instance.clone(), device.clone(), new.clone()));
    new
}

/// Present `src` (the canvas texture) for canvas `node` of `slot`, whose element image will
/// carry arena blob `arena_id`; `flip`: rows are stored bottom-up (WebGL). Submitted, not
/// waited for. False if this device cannot.
pub(super) fn present(d: &Dev, slot: usize, node: u64, src: &wgpu::Texture, alpha: &str, arena_id: u64, flip: bool) -> bool {
    let Some(instance) = d.shared.as_ref().filter(|_| src.sample_count() == 1 && d.is_renderer()) else { return false };
    let (w, h) = (src.width(), src.height());
    let b = blit(instance, &d.device);
    let dst = reg(|r| {
        let t = r.comps.get(&(slot, node)).and_then(|c| c.tex.clone());
        t.filter(|t| t.width() == w && t.height() == h)
    });
    let made = dst.is_none();
    let dst = dst.unwrap_or_else(|| {
        d.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("canvas composite"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    });
    let view = src.create_view(&Default::default());
    let bg = d.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &b.layout, entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }] });
    let out = dst.create_view(&Default::default());
    let mut enc = d.device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &out, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&b.pipes[(alpha == "premultiplied") as usize][flip as usize]);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }
    d.queue.submit([enc.finish()]);
    reg(|r| {
        // With its texture and not before: a scene read meanwhile (ipc/scene.rs) would draw nothing.
        if made {
            let fake = ImageData { data: Blob::new(Arc::new(Vec::<u8>::new())), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h };
            if let Some(old) = r.comps.insert((slot, node), Comp { fake, tex: Some(dst.clone()), arena_ids: [0; 2] }) {
                r.forget(slot, node, old);
            }
        }
        r.shown(slot, node, arena_id);
        let Some(c) = r.comps.get(&(slot, node)) else { return };
        // Re-set every present: override_image marks the atlas copy dirty (once per frame).
        let fid = c.fake.data.id();
        r.pending.retain(|(i, _)| i.data.id() != fid);
        r.pending.push((c.fake.clone(), c.tex.clone()));
    });
    true
}
