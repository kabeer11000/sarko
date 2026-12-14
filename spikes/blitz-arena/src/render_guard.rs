//! Lets the GPU renderer (render.rs) submit vello frames without waiting for them.
//!
//! vello allocates its intermediate buffers with bump allocators. Upstream reads the counters
//! back after every frame to detect overflow, which made the CPU wait for the GPU on every
//! frame (2-10 ms of `raster` on the main thread, tasks/perf-plan.md B1). Here every vello
//! render of a frame (the page, and the filter regions of render_fx.rs) uses our `bump`
//! buffer, and a one-workgroup pass folds its counters into `acc`, the frame's maximum.
//!
//! - On the GPU, the frame is copied from vello's `work` texture to the `shown` texture only
//!   if no render overflowed (`acc.failed == 0`). A coarse overflow leaves undefined pixels,
//!   so an overflowing frame shows the previous frame again instead of garbage.
//! - On the CPU, `acc` is copied into a small ring of mappable buffers and read once the GPU
//!   is done, one or two frames later, without blocking. Overflow grows vello's buffers and
//!   asks the caller to repaint (`take_repaint`).
//!
//! - Where the device supports timestamps inside encoders, the frame's GPU time (first render to
//!   guard) rides along in the same readback (`gpu_ms`, the bench's gpu column).
//!
//! All objects are GPU resources outside every arena (invariant 4).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use vello::low_level::vello_encoding::BumpAllocators;
use vello::wgpu;

const WGSL: &str = r#"
@group(0) @binding(0) var<storage, read> bump: array<u32, 8>;
@group(0) @binding(1) var<storage, read_write> acc: array<u32, 8>;

// Fold one render's counters into the frame's: failed flags OR, sizes max.
@compute @workgroup_size(8)
fn fold(@builtin(local_invocation_index) i: u32) {
    if (i == 0u) { acc[0] = acc[0] | bump[0]; } else { acc[i] = max(acc[i], bump[i]); }
}

@group(0) @binding(0) var<storage, read> frame: array<u32, 8>;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var dst: texture_storage_2d<rgba8unorm, write>;

// Show the new frame only if none of its renders overflowed.
@compute @workgroup_size(8, 8)
fn guard(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(src);
    if (frame[0] != 0u || id.x >= size.x || id.y >= size.y) { return; }
    textureStore(dst, id.xy, textureLoad(src, id.xy, 0));
}
"#;

/// Ring buffer slots: free, waiting for the GPU, readable.
const FREE: u8 = 0;
const MAPPING: u8 = 1;
const READY: u8 = 2;
const RING: usize = 3;
/// A ring slot: the bump counters, then the frame's two GPU timestamps.
const SLOT_BYTES: u64 = vello::Renderer::BUMP_SIZE + 16;

struct Slot {
    buf: wgpu::Buffer,
    state: Arc<AtomicU8>,
}

pub struct FrameGuard {
    /// Bump allocators of the render in flight (vello clears it at the start of each render).
    bump: wgpu::Buffer,
    /// The frame's folded counters; cleared after each frame is finished.
    acc: wgpu::Buffer,
    fold: wgpu::ComputePipeline,
    fold_bind: wgpu::BindGroup,
    guard: wgpu::ComputePipeline,
    guard_layout: wgpu::BindGroupLayout,
    ring: Vec<Slot>,
    /// The ring slot of the frame being built (taken by its first render), and the slot
    /// `finish` copied to, mapped by `submitted`.
    slot: Option<usize>,
    copied: Option<usize>,
    /// Timestamp queries (2 per slot), their resolve buffer, ns per tick.
    ts: Option<(wgpu::QuerySet, wgpu::Buffer, f32)>,
    /// GPU time of the last frame read back, ms (0 without timestamps).
    pub gpu_ms: f64,
    /// Frame size the counters belong to (vello's ptcl estimate depends on it).
    size: (u32, u32),
    repaint: bool,
}

fn storage(read_only: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None }
}

fn entry(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None }
}

fn pipeline(device: &wgpu::Device, module: &wgpu::ShaderModule, layout: &wgpu::BindGroupLayout, entry: &str) -> wgpu::ComputePipeline {
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("sarko-guard"), bind_group_layouts: &[Some(layout)], immediate_size: 0 });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("sarko-guard"),
        layout: Some(&pl),
        module,
        entry_point: Some(entry),
        compilation_options: Default::default(),
        cache: None,
    })
}

impl FrameGuard {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> FrameGuard {
        let buffer = |label, size, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false });
        let gpu = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST;
        let size = vello::Renderer::BUMP_SIZE;
        let (bump, acc) = (buffer("sarko-bump", size, gpu), buffer("sarko-bump-acc", size, gpu));
        let ring = (0..RING).map(|_| Slot { buf: buffer("sarko-bump-read", SLOT_BYTES, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST), state: Arc::new(AtomicU8::new(FREE)) }).collect();
        let want = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        let ts = device.features().contains(want).then(|| {
            let qs = device.create_query_set(&wgpu::QuerySetDescriptor { label: Some("sarko-frame-time"), ty: wgpu::QueryType::Timestamp, count: 2 * RING as u32 });
            (qs, buffer("sarko-frame-time", 256 * RING as u64, wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC), queue.get_timestamp_period())
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("sarko-guard"), source: wgpu::ShaderSource::Wgsl(WGSL.into()) });
        let fold_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("sarko-fold"), entries: &[entry(0, storage(true)), entry(1, storage(false))] });
        let fold_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sarko-fold"),
            layout: &fold_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: bump.as_entire_binding() }, wgpu::BindGroupEntry { binding: 1, resource: acc.as_entire_binding() }],
        });
        let guard_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sarko-guard"),
            entries: &[
                entry(0, storage(true)),
                entry(1, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                entry(2, wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format: wgpu::TextureFormat::Rgba8Unorm, view_dimension: wgpu::TextureViewDimension::D2 }),
            ],
        });
        FrameGuard {
            fold: pipeline(device, &module, &fold_layout, "fold"),
            guard: pipeline(device, &module, &guard_layout, "guard"),
            bump,
            acc,
            fold_bind,
            guard_layout,
            ring,
            slot: None,
            copied: None,
            ts,
            gpu_ms: 0.0,
            size: (1, 1),
            repaint: false,
        }
    }

    /// Render `scene` into `view` (Rgba8Unorm, storage) without waiting; its counters join
    /// the frame's.
    pub fn render(&mut self, vello: &mut vello::Renderer, device: &wgpu::Device, queue: &wgpu::Queue, scene: &vello::Scene, view: &wgpu::TextureView, params: &vello::RenderParams) -> Result<(), vello::Error> {
        if self.slot.is_none() {
            // The frame's first render: its readback slot, and the GPU start time.
            // ponytail: with every slot still in flight (GPU over RING frames behind) this
            // frame's counters are not read; the GPU-side guard still hides an overflow and a
            // later frame reports it. Grow RING if that ever shows up.
            self.slot = self.ring.iter().position(|s| s.state.load(Ordering::Acquire) == FREE);
            if let (Some(i), Some((qs, _, _))) = (self.slot, &self.ts) {
                let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("sarko-frame-time") });
                enc.write_timestamp(qs, 2 * i as u32);
                queue.submit([enc.finish()]);
            }
        }
        vello.render_to_texture_with_bump(device, queue, scene, view, params, &self.bump)?;
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("sarko-fold") });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.fold);
            pass.set_bind_group(0, &self.fold_bind, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        queue.submit([enc.finish()]);
        Ok(())
    }

    /// End of a frame of `size`: copy `work` to `shown` unless a render overflowed, queue the
    /// counters for reading, reset them for the next frame. Call `submitted` after submitting
    /// `enc`.
    pub fn finish(&mut self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder, work: &wgpu::TextureView, shown: &wgpu::TextureView, size: (u32, u32)) {
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sarko-guard"),
            layout: &self.guard_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.acc.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(work) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(shown) },
            ],
        });
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.guard);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(size.0.div_ceil(8), size.1.div_ceil(8), 1);
        }
        self.copied = self.slot.take();
        if let Some(i) = self.copied {
            enc.copy_buffer_to_buffer(&self.acc, 0, &self.ring[i].buf, 0, vello::Renderer::BUMP_SIZE);
            if let Some((qs, resolve, _)) = &self.ts {
                let q = 2 * i as u32;
                enc.write_timestamp(qs, q + 1);
                enc.resolve_query_set(qs, q..q + 2, resolve, 256 * i as u64);
                enc.copy_buffer_to_buffer(resolve, 256 * i as u64, &self.ring[i].buf, vello::Renderer::BUMP_SIZE, 16);
            }
        }
        enc.clear_buffer(&self.acc, 0, None);
        self.size = size;
    }

    /// After the encoder given to `finish` was submitted: map the counters' slot.
    pub fn submitted(&mut self) {
        let Some(i) = self.copied.take() else { return };
        let state = self.ring[i].state.clone();
        state.store(MAPPING, Ordering::Release);
        self.ring[i].buf.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            // A failed map leaves the slot unusable until the next map succeeds; count it free.
            state.store(if r.is_ok() { READY } else { FREE }, Ordering::Release);
        });
    }

    /// Read the counters of finished frames without blocking (or after the GPU finished, with
    /// `wait`). Grows vello's buffers on overflow. True if a frame was not shown and the
    /// caller should repaint.
    pub fn take_repaint(&mut self, device: &wgpu::Device, vello: &mut vello::Renderer, wait: bool) -> bool {
        let pending = self.ring.iter().any(|s| s.state.load(Ordering::Acquire) == MAPPING);
        if pending {
            let _ = device.poll(if wait { wgpu::PollType::wait_indefinitely() } else { wgpu::PollType::Poll });
        }
        for s in &self.ring {
            if s.state.load(Ordering::Acquire) != READY {
                continue;
            }
            let b = match s.buf.slice(..).get_mapped_range() {
                Ok(data) => {
                    let w = |i: usize| u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap_or_default());
                    if let Some((_, _, period)) = &self.ts {
                        let t = |i: usize| u64::from_le_bytes(data[32 + i * 8..40 + i * 8].try_into().unwrap_or_default());
                        if t(1) > t(0) {
                            self.gpu_ms = (t(1) - t(0)) as f64 * *period as f64 / 1e6;
                        }
                    }
                    Some(BumpAllocators { failed: w(0), binning: w(1), ptcl: w(2), tile: w(3), seg_counts: w(4), segments: w(5), blend: w(6), lines: w(7) })
                }
                Err(_) => None,
            };
            s.buf.unmap();
            s.state.store(FREE, Ordering::Release);
            let Some(b) = b else { continue };
            let grew = vello.grow_dynamic_sizes(&b, self.size.0, self.size.1);
            if grew {
                crate::render::trace(&format!("vello buffers grew: {:?}", vello.dynamic_sizes), std::time::Instant::now());
            }
            self.repaint |= b.failed != 0 || grew;
        }
        std::mem::take(&mut self.repaint)
    }
}
