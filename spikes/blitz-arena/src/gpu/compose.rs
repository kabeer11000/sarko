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
use std::sync::{Arc, Mutex, OnceLock};
use vello::peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};
use vello::wgpu;

struct Comp {
    /// Outside stand-in: what vello sees in the scene; its blob id keys the override.
    fake: ImageData,
    tex: wgpu::Texture,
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
}

static REG: Mutex<Option<Registry>> = Mutex::new(None);

fn reg<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    f(lock(&REG).get_or_insert_with(Default::default))
}

/// render_mirror.rs Mirror::blob: the stand-in for an arena blob presented here.
pub fn mirror_blob(arena_id: u64) -> Option<Blob<u8>> {
    reg(|r| r.by_arena.get(&arena_id).cloned())
}

/// render_mirror.rs Mirror::mip: stand-ins have no pixels to downscale.
pub fn is_stand_in(id: u64) -> bool {
    reg(|r| r.comps.values().any(|c| c.fake.data.id() == id))
}

/// render_gpu.rs GpuRender::frame, on the render thread before vello renders.
pub fn sync_overrides(vello: &mut vello::Renderer) {
    let pending = reg(|r| std::mem::take(&mut r.pending));
    for (img, tex) in pending {
        let info = tex.map(|texture| wgpu::TexelCopyTextureInfoBase { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All });
        vello.override_image(&img, info);
    }
}

/// Drop the slot's canvases (freeze, tab closed, navigation).
pub(super) fn drop_slot(slot: usize) {
    reg(|r| {
        let gone: Vec<(usize, u64)> = r.comps.keys().filter(|k| k.0 == slot).copied().collect();
        for k in gone {
            if let Some(c) = r.comps.remove(&k) {
                for id in c.arena_ids {
                    r.by_arena.remove(&id);
                }
                r.pending.push((c.fake, None));
            }
        }
    });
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

fn blit(device: &wgpu::Device) -> &'static Blit {
    // One device: only the renderer's device presents here.
    static B: OnceLock<Blit> = OnceLock::new();
    B.get_or_init(|| {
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
    })
}

/// Present `src` (the canvas texture) for canvas `node` of `slot`, whose element image will
/// carry arena blob `arena_id`; `flip`: rows are stored bottom-up (WebGL). Submitted, not
/// waited for. False if this device cannot.
pub(super) fn present(d: &Dev, slot: usize, node: u64, src: &wgpu::Texture, alpha: &str, arena_id: u64, flip: bool) -> bool {
    if !d.shared || src.sample_count() != 1 {
        return false;
    }
    let (w, h) = (src.width(), src.height());
    let b = blit(&d.device);
    let dst = reg(|r| {
        let c = r.comps.get(&(slot, node)).filter(|c| c.tex.width() == w && c.tex.height() == h);
        c.map(|c| c.tex.clone())
    });
    let dst = dst.unwrap_or_else(|| {
        let tex = d.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("canvas composite"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let fake = ImageData { data: Blob::new(Arc::new(Vec::<u8>::new())), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h };
        reg(|r| {
            if let Some(old) = r.comps.insert((slot, node), Comp { fake, tex: tex.clone(), arena_ids: [0; 2] }) {
                for id in old.arena_ids {
                    r.by_arena.remove(&id);
                }
                r.pending.push((old.fake, None));
            }
        });
        tex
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
        let Some(c) = r.comps.get_mut(&(slot, node)) else { return };
        let old = c.arena_ids[0];
        r.by_arena.remove(&old);
        c.arena_ids = [c.arena_ids[1], arena_id];
        r.by_arena.insert(arena_id, c.fake.data.clone());
        // Re-set every present: override_image marks the atlas copy dirty (once per frame).
        let fid = c.fake.data.id();
        r.pending.retain(|(i, _)| i.data.id() != fid);
        r.pending.push((c.fake.clone(), Some(c.tex.clone())));
    });
    true
}
