//! CSS filters on the GPU for the GPU renderer (render.rs), through blitz-paint's
//! `GpuFilters` hook: the region's recorded commands are replayed into a small vello scene,
//! rendered to a texture, blurred by a separable Gaussian compute pass, and handed back as a
//! vello image (`register_texture`) that the frame's scene draws where the CPU result would go.
//! Replaces a CPU raster + CPU blur per filtered region (the panes.kabeers.network header stacks
//! five backdrop blurs: ~46 ms a frame on the CPU).
//!
//! Supports chains of blurs (filter: blur(), backdrop-filter: blur(): the expensive ones);
//! other chains decline and keep the exact CPU path (effects.rs). GPU objects live here, outside
//! every arena (invariant 4), and are rebuilt with the renderer.

use anyrender::Scene as Recording;
use blitz_paint::FilterOp;
use vello::kurbo::Affine;
use vello::peniko::{Color, ImageData};
use vello::wgpu;
use wgpu::util::DeviceExt;

const BLUR_WGSL: &str = r#"
struct Params { dir: vec2<i32>, radius: i32, clamp_edges: u32, sigma: f32, unpremul: u32, pad0: u32, pad1: u32 };
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var dst: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(2) var<uniform> p: Params;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = vec2<i32>(textureDimensions(src));
    let xy = vec2<i32>(id.xy);
    if (xy.x >= size.x || xy.y >= size.y) { return; }
    var acc = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var i = -p.radius; i <= p.radius; i++) {
        let w = select(1.0, exp(-f32(i * i) / (2.0 * p.sigma * p.sigma)), p.sigma > 0.0);
        var q = xy + p.dir * i;
        if (p.clamp_edges == 1u) {
            q = clamp(q, vec2<i32>(0), size - vec2<i32>(1));
            acc += w * textureLoad(src, q, 0);
        } else if (all(q >= vec2<i32>(0)) && all(q < size)) {
            acc += w * textureLoad(src, q, 0);
        }
        wsum += w;
    }
    var c = acc / wsum;
    // vello renders premultiplied colour; images it draws from textures are straight alpha.
    if (p.unpremul == 1u && c.a > 0.0) { c = vec4<f32>(c.rgb / c.a, c.a); }
    textureStore(dst, xy, c);
}
"#;

/// Blur pipeline and the textures handed to vello this frame and the last ones.
pub struct GpuFx {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    /// (image registered with vello, frame it was last drawn).
    live: Vec<(ImageData, u64)>,
    frame: u64,
}

impl GpuFx {
    pub fn new(device: &wgpu::Device) -> GpuFx {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("sarko-blur"), source: wgpu::ShaderSource::Wgsl(BLUR_WGSL.into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sarko-blur"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format: wgpu::TextureFormat::Rgba8Unorm, view_dimension: wgpu::TextureViewDimension::D2 },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("sarko-blur"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("sarko-blur"),
            layout: Some(&pl),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        GpuFx { pipeline, layout, live: Vec::new(), frame: 0 }
    }

    /// After a frame was rendered: forget textures not drawn in the last two frames.
    pub fn end_frame(&mut self, vello: &mut vello::Renderer) {
        self.frame += 1;
        let f = self.frame;
        let (keep, drop): (Vec<_>, Vec<_>) = std::mem::take(&mut self.live).into_iter().partition(|(_, at)| f - at <= 2);
        for (image, _) in drop {
            vello.unregister_texture(image);
        }
        self.live = keep;
    }
}

/// `GpuFilters` for one paint: borrows the renderer's device, queue and vello renderer.
pub struct Paint<'a> {
    pub fx: &'a mut GpuFx,
    /// Arena images and fonts in the replayed region are mirrored outside (render.rs).
    pub mirror: &'a std::cell::RefCell<crate::render::Mirror>,
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub vello: &'a mut vello::Renderer,
    /// Region renders join the frame's overflow check (render_guard.rs).
    pub guard: &'a mut crate::render_guard::FrameGuard,
}

fn texture(device: &wgpu::Device, w: u32, h: u32, extra: wgpu::TextureUsages) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sarko-fx"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | extra,
        view_formats: &[],
    })
}

impl blitz_paint::GpuFilters for Paint<'_> {
    fn filter(&mut self, rec: &Recording, transform: Affine, w: u32, h: u32, ops: &[FilterOp], clamp_edges: bool) -> Option<ImageData> {
        let sigmas: Vec<f32> = ops.iter().map(|op| if let FilterOp::Blur(s) = op { Some(*s) } else { None }).collect::<Option<_>>()?;
        if sigmas.is_empty() || w == 0 || h == 0 {
            return None;
        }
        // 1. The region's content into a texture.
        let mut scene = vello::Scene::new();
        crate::render::replay_outside(rec, &mut scene, transform, self.mirror);
        let src = texture(self.device, w, h, wgpu::TextureUsages::empty());
        let params = vello::RenderParams { base_color: Color::TRANSPARENT, width: w, height: h, antialiasing_method: vello::AaConfig::Area };
        // vello's dynamic buffer sizes, no wait (render_guard.rs); upstream's render_to_texture
        // would bring its fixed ~165 MB buffers into the pool.
        self.guard.render(self.vello, self.device, self.queue, &scene, &src.create_view(&Default::default()), &params).ok()?;
        // 2. Horizontal then vertical pass per blur; the last pass un-premultiplies.
        let mut enc = self.device.create_command_encoder(&Default::default());
        let mut cur = src;
        let passes = sigmas.len() * 2;
        for (i, (sigma, dir)) in sigmas.iter().flat_map(|&s| [(s, [1i32, 0]), (s, [0, 1])]).enumerate() {
            let last = i + 1 == passes;
            let out = texture(self.device, w, h, if last { wgpu::TextureUsages::COPY_SRC } else { wgpu::TextureUsages::empty() });
            let radius = (sigma * 3.0).ceil().clamp(0.0, 256.0) as i32;
            let mut u = Vec::with_capacity(32);
            for v in [dir[0], dir[1], radius] {
                u.extend_from_slice(&v.to_le_bytes());
            }
            u.extend_from_slice(&(clamp_edges as u32).to_le_bytes());
            u.extend_from_slice(&sigma.to_le_bytes());
            u.extend_from_slice(&(last as u32).to_le_bytes());
            u.extend_from_slice(&[0u8; 8]);
            let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("sarko-blur"), contents: &u, usage: wgpu::BufferUsages::UNIFORM });
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sarko-blur"),
                layout: &self.fx.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&cur.create_view(&Default::default())) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&out.create_view(&Default::default())) },
                    wgpu::BindGroupEntry { binding: 2, resource: ubuf.as_entire_binding() },
                ],
            });
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.fx.pipeline);
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
            }
            cur = out;
        }
        self.queue.submit([enc.finish()]);
        // 3. The result as an image of this frame's scene.
        let image = self.vello.register_texture(cur);
        self.fx.live.push((image.clone(), self.fx.frame));
        Some(image)
    }

    fn keep(&mut self, image: &ImageData) {
        let f = self.fx.frame;
        if let Some(e) = self.fx.live.iter_mut().find(|(i, _)| i.data.id() == image.data.id()) {
            e.1 = f;
        }
    }
}
