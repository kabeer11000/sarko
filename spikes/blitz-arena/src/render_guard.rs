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
//! - Those pixels also sit in textures later frames draw again (layer items, filtered images:
//!   pooled, so with another tab's page in them), and those frames fail nothing. The `poison`
//!   flag, set on the GPU by a failed frame, hides them too; only a frame that draws everything
//!   anew (`finish`'s `whole`) clears it. `poisoned` is its CPU side, a readback late: while set,
//!   the main thread paints whole frames (render.rs `forget_failed`).
//! - On the CPU, `acc` is copied into a small ring of mappable buffers and read once the GPU
//!   is done, one or two frames later, without blocking. Overflow grows vello's buffers and
//!   asks the caller to repaint (`take_repaint`).
//!
//! - Where the device supports timestamps inside encoders, the frame's GPU time rides along in
//!   the same readback (`gpu_ms`, the bench's gpu column): the sum of begin/end pairs around
//!   each submission's GPU work (`begin` / `end`; vello's renders open theirs inside vello's
//!   encoder, after its CPU encode). A single first-to-last span counted the render thread's
//!   CPU work between submissions as GPU time (tasks/gpu-cost.md).
//!
//! All objects are GPU resources outside every arena (invariant 4).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use vello::low_level::vello_encoding::BumpAllocators;
use vello::wgpu;

const WGSL: &str = r#"
@group(0) @binding(0) var<storage, read> bump: array<u32, 8>;
@group(0) @binding(1) var<storage, read_write> acc: array<u32, 8>;

@group(0) @binding(2) var<storage, read> limits: array<u32, 4>;

// Fold one render's counters into the frame's: failed flags OR, sizes max. vello's coarse
// stage flags every overflow but the `segments` buffer's (its [2] is the capacity).
@compute @workgroup_size(8)
fn fold(@builtin(local_invocation_index) i: u32) {
    if (i == 0u) { acc[0] = acc[0] | bump[0] | select(0u, 0x100u, bump[5] > limits[2]); } else { acc[i] = max(acc[i], bump[i]); }
}

// [0]: a failed frame's pixels may sit in kept textures. [1]: this frame, FRAME_* below.
// [2]: `limits` above.
@group(0) @binding(1) var<storage, read_write> poison: array<u32, 4>;

@compute @workgroup_size(1)
fn settle() {
    if (bump[0] != 0u || poison[1] == 2u) { poison[0] = 1u; } else if (poison[1] == 1u) { poison[0] = 0u; }
}

@group(0) @binding(4) var<storage, read> hidden: array<u32, 4>;
@group(0) @binding(0) var<storage, read> frame: array<u32, 8>;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var dst: texture_storage_2d<rgba8unorm, write>;
struct Op { rect: vec4<u32>, off: vec4<i32>, color: vec4<f32>, mode: vec4<u32> };
@group(0) @binding(3) var<uniform> op: Op;

// Write the op's `rect` (x, y, w, h) of the shown frame only if none of the frame's renders
// overflowed (nor an earlier one it may draw from). Modes: 0 copy `src` (vello's target), 1 `src` (straight alpha, at xy + off)
// over white with the arithmetic of vello's low-quality image fill and output store
// (vello_shaders fine.wgsl), so a layer drawn here matches the same layer drawn by vello;
// 2 a solid colour.
@compute @workgroup_size(8, 8)
fn guard(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(dst);
    let p = id.xy + op.rect.xy;
    if (frame[0] != 0u || hidden[0] != 0u || id.x >= op.rect.z || id.y >= op.rect.w || p.x >= size.x || p.y >= size.y) { return; }
    var c = op.color;
    if (op.mode.x == 0u) {
        c = textureLoad(src, vec2<i32>(p), 0);
    } else if (op.mode.x == 1u) {
        let t = textureLoad(src, vec2<i32>(p) + op.off.xy, 0);
        let fg = vec4<f32>(t.rgb * t.a, t.a);
        let acc = vec4<f32>(1.0) * (1.0 - fg.a) + fg;
        let a_inv = 1.0 / max(acc.a, 1e-6);
        c = vec4<f32>(acc.rgb * a_inv, acc.a);
    }
    textureStore(dst, p, c);
}
"#;

/// One `finish` op's uniform slot (the minimum uniform offset alignment).
const OP_STRIDE: u64 = 256;

/// One write into the shown frame (`finish`), rectangle in device px (x, y, w, h).
pub enum Op<'a> {
    /// `src` at the same coordinates (vello's target).
    Copy((u32, u32, u32, u32), &'a wgpu::TextureView),
    /// `src` (straight alpha) with its origin at the rectangle's, blended over white.
    Over((u32, u32, u32, u32), &'a wgpu::TextureView),
    /// `Over`, with `src`'s origin at the given point instead.
    OverAt((u32, u32, u32, u32), (u32, u32), &'a wgpu::TextureView),
    /// An opaque 0RGB colour (`src` is any texture, unread).
    Fill((u32, u32, u32, u32), u32, &'a wgpu::TextureView),
}

/// What `settle` does with a frame that did not overflow: leave the poison, clear it, set it.
const FRAME_PART: u32 = 0;
const FRAME_WHOLE: u32 = 1;
const FRAME_BROKEN: u32 = 2;

/// Ring buffer slots: free, waiting for the GPU, readable.
const FREE: u8 = 0;
const MAPPING: u8 = 1;
const READY: u8 = 2;
const RING: usize = 3;
/// Timestamp pairs per frame (submissions beyond this go untimed).
const PAIRS: usize = 32;
const TS_BYTES: u64 = 16 * PAIRS as u64;
/// A ring slot: the bump counters, then the frame's timestamps.
const SLOT_BYTES: u64 = vello::Renderer::BUMP_SIZE + TS_BYTES;

/// What a timed submission does (`FrameGuard::gpu_parts`).
#[derive(Clone, Copy)]
pub enum Part {
    /// vello renders of layer items and filter regions.
    Items = 0,
    /// The layer composite, its backdrop-filter chains included (one compute pass).
    Compute = 1,
    /// The frame scene's vello render and the guard copy.
    Frame = 2,
    /// CSS `filter` chains of filter jobs (render_fx.rs `run_job`).
    Filters = 3,
}

struct Slot {
    buf: wgpu::Buffer,
    state: Arc<AtomicU8>,
}

pub struct FrameGuard {
    /// Bump allocators of the render in flight (vello clears it at the start of each render).
    bump: wgpu::Buffer,
    /// The frame's folded counters; cleared once copied for reading.
    acc: wgpu::Buffer,
    /// `acc` holds counters no slot was free for; the next frame's readback reports them.
    /// Some(true): a repaint was asked for to get that frame.
    unread: Option<bool>,
    fold: wgpu::ComputePipeline,
    fold_bind: wgpu::BindGroup,
    /// Module doc; its words 1 and 2 as last written, and what the CPU knows of word 0.
    poison: wgpu::Buffer,
    kind: u32,
    segments: u32,
    poisoned: bool,
    /// A render of this frame failed before it reached the GPU.
    broken: bool,
    settle: wgpu::ComputePipeline,
    settle_bind: wgpu::BindGroup,
    guard: wgpu::ComputePipeline,
    guard_layout: wgpu::BindGroupLayout,
    /// `finish`'s ops (uniform `Op` per OP_STRIDE bytes), grown as needed.
    ops: wgpu::Buffer,
    ring: Vec<Slot>,
    /// The ring slot of the frame being built (taken by its first render), and the slot
    /// `finish` copied to, mapped by `submitted`.
    slot: Option<usize>,
    copied: Option<usize>,
    /// Timestamp queries (2 * PAIRS per slot), their resolve buffer, ns per tick.
    ts: Option<(wgpu::QuerySet, wgpu::Buffer, f32)>,
    /// Queries written so far this frame; per slot, each pair's `Part` and the query count.
    stamps: u32,
    parts: [[u8; PAIRS]; RING],
    counts: [u32; RING],
    /// GPU time of the last frame read back, ms (0 without timestamps), and by `Part`.
    pub gpu_ms: f64,
    pub gpu_parts: [f64; 4],
    /// Frame size the counters belong to (vello's ptcl estimate depends on it).
    size: (u32, u32),
    repaint: bool,
    /// Antialiasing of every render: area (default); SARKO_VELLO_AA=msaa8|msaa16 for A/B
    /// (tasks/gpu-cost.md; the renderer then builds those pipelines too, render.rs).
    aa: vello::AaConfig,
}

/// SARKO_VELLO_AA (A/B only).
pub(crate) fn aa_from_env() -> vello::AaConfig {
    match std::env::var("SARKO_VELLO_AA").as_deref() {
        Ok("msaa8") => vello::AaConfig::Msaa8,
        Ok("msaa16") => vello::AaConfig::Msaa16,
        _ => vello::AaConfig::Area,
    }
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
        let poison = buffer("sarko-poison", 16, gpu);
        let ring = (0..RING).map(|_| Slot { buf: buffer("sarko-bump-read", SLOT_BYTES, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST), state: Arc::new(AtomicU8::new(FREE)) }).collect();
        let want = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        let ts = device.features().contains(want).then(|| {
            let qs = device.create_query_set(&wgpu::QuerySetDescriptor { label: Some("sarko-frame-time"), ty: wgpu::QueryType::Timestamp, count: (2 * PAIRS * RING) as u32 });
            (qs, buffer("sarko-frame-time", TS_BYTES * RING as u64, wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC), queue.get_timestamp_period())
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("sarko-guard"), source: wgpu::ShaderSource::Wgsl(WGSL.into()) });
        let fold_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("sarko-fold"), entries: &[entry(0, storage(true)), entry(1, storage(false)), entry(2, storage(true))] });
        let settle_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("sarko-settle"), entries: &[entry(0, storage(true)), entry(1, storage(false))] });
        let fold_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sarko-fold"),
            layout: &fold_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: bump.as_entire_binding() }, wgpu::BindGroupEntry { binding: 1, resource: acc.as_entire_binding() }, wgpu::BindGroupEntry { binding: 2, resource: poison.as_entire_binding() }],
        });
        let settle_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sarko-settle"),
            layout: &settle_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: acc.as_entire_binding() }, wgpu::BindGroupEntry { binding: 1, resource: poison.as_entire_binding() }],
        });
        let guard_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sarko-guard"),
            entries: &[
                entry(0, storage(true)),
                entry(1, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                entry(2, wgpu::BindingType::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format: wgpu::TextureFormat::Rgba8Unorm, view_dimension: wgpu::TextureViewDimension::D2 }),
                entry(3, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                entry(4, storage(true)),
            ],
        });
        FrameGuard {
            settle: pipeline(device, &module, &settle_layout, "settle"),
            settle_bind,
            poison,
            kind: FRAME_PART,
            segments: 0,
            poisoned: false,
            broken: false,
            unread: None,
            fold: pipeline(device, &module, &fold_layout, "fold"),
            guard: pipeline(device, &module, &guard_layout, "guard"),
            bump,
            acc,
            fold_bind,
            guard_layout,
            ops: buffer("sarko-guard-ops", 8 * OP_STRIDE, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST),
            ring,
            slot: None,
            copied: None,
            ts,
            stamps: 0,
            parts: [[0; PAIRS]; RING],
            counts: [0; RING],
            gpu_ms: 0.0,
            gpu_parts: [0.0; 4],
            size: (1, 1),
            repaint: false,
            aa: aa_from_env(),
        }
    }

    /// Render `scene` into `view` (Rgba8Unorm, storage) without waiting; its counters join
    /// the frame's.
    pub fn render(&mut self, vello: &mut vello::Renderer, device: &wgpu::Device, queue: &wgpu::Queue, scene: &vello::Scene, view: &wgpu::TextureView, params: &vello::RenderParams, part: Part) -> Result<(), vello::Error> {
        if let (Some(q), Some((qs, _, _))) = (self.next_stamp(part), &self.ts) {
            vello.begin_timestamp(Some((qs, q)));
        }
        let params = vello::RenderParams { base_color: params.base_color, width: params.width, height: params.height, antialiasing_method: self.aa };
        let segments = vello.dynamic_sizes.map_or(u32::MAX, |s| s.segments);
        if std::mem::replace(&mut self.segments, segments) != segments {
            queue.write_buffer(&self.poison, 8, &segments.to_le_bytes());
        }
        // The fold (and the end of the timed pair) ride at the end of vello's own encoder: one
        // submission per render instead of two (tasks/gpu-cost.md).
        let (fold, bind) = (self.fold.clone(), self.fold_bind.clone());
        let stamps = self.stamps;
        let end = self.end_query();
        vello.after_render(Some(Box::new(move |enc: &mut wgpu::CommandEncoder| {
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&fold);
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            if let Some((qs, q)) = end {
                enc.write_timestamp(&qs, q);
            }
        })));
        if let Err(e) = vello.render_to_texture_with_bump(device, queue, scene, view, &params, &self.bump) {
            // vello submitted nothing: drop the pair (neither query was written) and the fold.
            vello.begin_timestamp(None);
            vello.after_render(None);
            self.stamps = stamps - stamps % 2;
            return Err(e);
        }
        Ok(())
    }

    /// The frame's readback slot, taken by its first GPU work.
    // With every slot still in flight (GPU over RING frames behind) this frame's counters stay
    // in `acc` for a later frame to report (`unread`).
    fn take_slot(&mut self) -> Option<usize> {
        if self.slot.is_none() {
            self.slot = self.ring.iter().position(|s| s.state.load(Ordering::Acquire) == FREE);
            self.stamps = 0;
        }
        self.slot
    }

    /// The begin query of a timed submission of `part`, if timestamps are on and one is free.
    fn next_stamp(&mut self, part: Part) -> Option<u32> {
        let i = self.take_slot()?;
        if self.ts.is_none() || self.stamps % 2 == 1 || self.stamps as usize + 2 > 2 * PAIRS {
            return None;
        }
        self.parts[i][self.stamps as usize / 2] = part as u8;
        self.stamps += 1;
        Some((2 * PAIRS * i) as u32 + self.stamps - 1)
    }

    /// Start timing `enc`'s GPU work; `end` closes it at the end of the same encoder.
    pub fn begin(&mut self, enc: &mut wgpu::CommandEncoder, part: Part) {
        if let (Some(q), Some((qs, _, _))) = (self.next_stamp(part), &self.ts) {
            enc.write_timestamp(qs, q);
        }
    }

    /// Close the open timed submission (no-op without one).
    pub fn end(&mut self, enc: &mut wgpu::CommandEncoder) {
        if let Some((qs, q)) = self.end_query() {
            enc.write_timestamp(&qs, q);
        }
    }

    /// The query that closes the open timed submission, if one is open (counted as written).
    fn end_query(&mut self) -> Option<(wgpu::QuerySet, u32)> {
        let (Some(i), Some((qs, _, _))) = (self.slot, &self.ts) else { return None };
        if self.stamps % 2 == 0 {
            return None;
        }
        self.stamps += 1;
        Some((qs.clone(), (2 * PAIRS * i) as u32 + self.stamps - 1))
    }

    /// No render of this frame or an earlier one still has counters to check, and none that
    /// failed left its pixels in kept textures.
    pub fn idle(&self) -> bool {
        self.slot.is_none() && self.clean() && self.free()
    }

    fn free(&self) -> bool {
        self.ring.iter().all(|s| s.state.load(Ordering::Acquire) == FREE)
    }

    /// Counters on their way: `take_repaint` has more to say without another frame.
    pub fn pending(&self) -> bool {
        !self.free() || self.unread == Some(false)
    }

    /// A frame failed and no whole one was finished since.
    pub fn poisoned(&self) -> bool {
        self.poisoned
    }

    /// As far as the counters read tell, the shown frame is the last one finished.
    pub fn clean(&self) -> bool {
        !self.poisoned && self.unread.is_none()
    }

    /// A render of this frame returned an error: treat it as an overflow.
    pub fn fail(&mut self) {
        self.broken = true;
    }

    /// End of a frame of `size`: write `ops` into `shown` in order, on the GPU, unless one of
    /// the frame's renders overflowed; queue the counters for reading and reset them for the
    /// next frame. `whole`: it keeps nothing of earlier frames, neither in `shown` nor in the
    /// textures it draws. Call `submitted` after submitting `enc`.
    #[allow(clippy::too_many_arguments)]
    pub fn finish(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, shown: &wgpu::TextureView, size: (u32, u32), ops: &[Op], whole: bool) {
        let broken = std::mem::take(&mut self.broken);
        let kind = if broken { FRAME_BROKEN } else if whole { FRAME_WHOLE } else { FRAME_PART };
        if std::mem::replace(&mut self.kind, kind) != kind {
            queue.write_buffer(&self.poison, 4, &kind.to_le_bytes());
        }
        self.poisoned = broken || self.poisoned && !whole;
        let need = ops.len().max(1) as u64 * OP_STRIDE;
        if self.ops.size() < need {
            self.ops = device.create_buffer(&wgpu::BufferDescriptor { label: Some("sarko-guard-ops"), size: need.next_power_of_two(), usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        }
        let mut bytes = vec![0u8; ops.len() * OP_STRIDE as usize];
        for (op, b) in ops.iter().zip(bytes.chunks_exact_mut(OP_STRIDE as usize)) {
            let (rect, off, rgb, mode) = match *op {
                Op::Copy(r, _) => (r, (0, 0), 0, 0u32),
                Op::Over(r, _) => (r, (-(r.0 as i32), -(r.1 as i32)), 0, 1),
                Op::OverAt(r, o, _) => (r, (-(o.0 as i32), -(o.1 as i32)), 0, 1),
                Op::Fill(r, rgb, _) => (r, (0, 0), rgb, 2),
            };
            let color = [(rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255, 255].map(|c| c as f32 / 255.0);
            let words: [u32; 16] = [rect.0, rect.1, rect.2, rect.3, off.0 as u32, off.1 as u32, 0, 0, color[0].to_bits(), color[1].to_bits(), color[2].to_bits(), color[3].to_bits(), mode, 0, 0, 0];
            for (i, w) in words.into_iter().enumerate() {
                b[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
            }
        }
        if !bytes.is_empty() {
            queue.write_buffer(&self.ops, 0, &bytes);
        }
        self.begin(enc, Part::Frame);
        let binds: Vec<wgpu::BindGroup> = ops
            .iter()
            .enumerate()
            .map(|(i, op)| {
                let (Op::Copy(_, src) | Op::Over(_, src) | Op::OverAt(_, _, src) | Op::Fill(_, _, src)) = op;
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("sarko-guard"),
                    layout: &self.guard_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: self.acc.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(src) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(shown) },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &self.ops, offset: i as u64 * OP_STRIDE, size: wgpu::BufferSize::new(64) }),
                        },
                        wgpu::BindGroupEntry { binding: 4, resource: self.poison.as_entire_binding() },
                    ],
                })
            })
            .collect();
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.settle);
            pass.set_bind_group(0, &self.settle_bind, &[]);
            pass.dispatch_workgroups(1, 1, 1);
            pass.set_pipeline(&self.guard);
            for (op, bind) in ops.iter().zip(&binds) {
                let (Op::Copy(r, _) | Op::Over(r, _) | Op::OverAt(r, _, _) | Op::Fill(r, _, _)) = *op;
                pass.set_bind_group(0, bind, &[]);
                pass.dispatch_workgroups(r.2.div_ceil(8), r.3.div_ceil(8), 1);
            }
        }
        self.end(enc);
        self.copied = self.slot.take();
        if let Some(i) = self.copied {
            enc.copy_buffer_to_buffer(&self.acc, 0, &self.ring[i].buf, 0, vello::Renderer::BUMP_SIZE);
            self.counts[i] = self.stamps;
            if let Some((qs, resolve, _)) = &self.ts
                && self.stamps > 0
            {
                // Only the queries written this frame (unwritten ones must not be resolved).
                let (q, at) = ((2 * PAIRS * i) as u32, TS_BYTES * i as u64);
                enc.resolve_query_set(qs, q..q + self.stamps, resolve, at);
                enc.copy_buffer_to_buffer(resolve, at, &self.ring[i].buf, vello::Renderer::BUMP_SIZE, 8 * self.stamps as u64);
            }
            enc.clear_buffer(&self.acc, 0, None);
            self.unread = None;
        } else {
            self.unread.get_or_insert(false);
        }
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
        for (slot, s) in self.ring.iter().enumerate() {
            if s.state.load(Ordering::Acquire) != READY {
                continue;
            }
            let b = match s.buf.slice(..).get_mapped_range() {
                Ok(data) => {
                    let w = |i: usize| u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap_or_default());
                    if let Some((_, _, period)) = &self.ts
                        && self.counts[slot] > 0
                    {
                        let base = vello::Renderer::BUMP_SIZE as usize;
                        let t = |i: usize| u64::from_le_bytes(data[base + i * 8..base + 8 + i * 8].try_into().unwrap_or_default());
                        let mut parts = [0.0; 4];
                        for p in 0..self.counts[slot] as usize / 2 {
                            let (a, b) = (t(2 * p), t(2 * p + 1));
                            if b > a {
                                parts[self.parts[slot][p] as usize] += (b - a) as f64 * *period as f64 / 1e6;
                            }
                        }
                        self.gpu_parts = parts;
                        self.gpu_ms = parts.iter().sum();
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
            self.poisoned |= b.failed != 0;
            self.repaint |= b.failed != 0 || grew;
        }
        if self.unread == Some(false) && self.free() {
            self.unread = Some(true);
            self.repaint = true;
        }
        std::mem::take(&mut self.repaint)
    }

    /// Take every readback slot, as frames the GPU has not finished do, or give them back.
    #[cfg(test)]
    pub(crate) fn hold_ring(&self, on: bool) {
        self.ring.iter().for_each(|s| s.state.store(if on { MAPPING } else { FREE }, Ordering::Release));
    }
}
