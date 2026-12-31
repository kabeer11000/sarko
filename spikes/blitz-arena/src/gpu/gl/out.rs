//! The GPU side of WebGL contexts, outside every arena: the device, wgpu buffers/textures
//! made from the arena state (by version/generation), caches, the pending command encoder;
//! uploads, present, freeze. Rebuilt lazily after a freeze or in another process.

use super::super::device;
use super::super::readback;
use super::super::table::{lock, Dev};
use super::format::{self, Kind};
use super::k::*;
use super::Ctx;
use crate::arena;
use crate::engine::Root;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use vello::wgpu;

pub struct GlOut {
    pub dev: Dev,
    /// The context is a content process's: its state is on the system heap.
    away: bool,
    /// GL buffer id -> (buffer, version, padded size).
    pub bufs: HashMap<u32, (wgpu::Buffer, u64)>,
    /// Texture / renderbuffer id -> (texture, generation).
    pub texs: HashMap<u32, (wgpu::Texture, u64)>,
    /// Multisampled renderbuffers kept single-sampled (pass.rs make_targets).
    pub single: std::collections::HashSet<u32>,
    /// Views of sampled textures: (texture, generation, binding kind, first level, last level).
    pub views: HashMap<(u32, u64, u8, u32, u32), wgpu::TextureView>,
    /// Vertex arrays WebGPU has no layout for (attrs.rs).
    pub converted: HashMap<super::attrs::ConvKey, super::attrs::Conv>,
    /// Single-sampled copies blits read from (blit.rs): (format, w, h).
    pub scratch: HashMap<(wgpu::TextureFormat, u32, u32), wgpu::Texture>,
    pub default: Option<DefaultFb>,
    /// The last draw and read targets, by what they depend on (pass.rs).
    pub targets: [Option<(Vec<u64>, std::sync::Arc<super::pass::Targets>)>; 2],
    /// The render pass still being recorded, by its targets' id. It locks `enc`: only
    /// `encoder` and `submit` touch that, and both end it first.
    pub open: Option<(u64, wgpu::RenderPass<'static>)>,
    pub modules: HashMap<(u32, u32), (wgpu::ShaderModule, wgpu::ShaderModule)>,
    pub pipelines: HashMap<u64, (wgpu::RenderPipeline, wgpu::BindGroupLayout)>,
    pub samplers: HashMap<u64, wgpu::Sampler>,
    /// Bind groups of the draws since the last flush, with what their key hashes by address
    /// (held, so no address comes back as something else).
    pub groups: HashMap<u64, (wgpu::BindGroup, Vec<wgpu::TextureView>, Vec<wgpu::Buffer>)>,
    /// Per-draw data (uniforms, generated indices, constant attributes).
    pub ring: wgpu::Buffer,
    pub ring_at: u64,
    /// Its bytes from `.0` on, uploaded at the next submit: wgpu makes a buffer per write, which
    /// was most of the cost of a draw.
    ring_new: (u64, Vec<u8>),
    enc: Option<wgpu::CommandEncoder>,
    /// Upload buffers (`staged`), and those the pending encoder reads.
    stages: Vec<Stage>,
    used: Vec<(wgpu::Buffer, Arc<AtomicBool>)>,
    pub dummies: HashMap<(u8, u8), wgpu::Texture>,
}

struct Stage {
    buf: wgpu::Buffer,
    /// Mapped: the GPU is done with it.
    ready: Arc<AtomicBool>,
    /// Flushes since its last use.
    idle: u32,
}

/// Uploads that go through a kept buffer, and how much of those a context holds (two 2048x2048
/// textures and a half: one filling, one the GPU reads).
const STAGE_MIN: u64 = 64 << 10;
const STAGE_MAX: u64 = 40 << 20;
/// From this size on an upload waits for a kept buffer when all are in use.
const STAGE_WAIT: u64 = 1 << 20;
/// Flushes after which an unused one is dropped, a few seconds of frames.
const STAGE_IDLE: u32 = 240;

/// The default framebuffer.
pub struct DefaultFb {
    /// What is read and presented.
    pub color: wgpu::Texture,
    /// What is drawn to with antialiasing; `stale`: not resolved into `color` yet.
    pub ms: Option<wgpu::Texture>,
    pub stale: bool,
    pub ds: Option<wgpu::Texture>,
    pub size: (u32, u32),
}

pub const RING: u64 = 4 << 20;
/// Largest drawing buffer that is antialiased (a 4K canvas; 4 samples of color and depth there
/// take 265 MB).
const MSAA_PIXELS: u64 = 9 << 20;

pub fn hash_of(v: &impl std::hash::Hash) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// Every live context by (slot, context, epoch), on the renderer's device or not. Each has its
/// own lock: one that compiles shaders does not hold up the others.
static OUTS: Mutex<Vec<Live>> = Mutex::new(Vec::new());

struct Live {
    key: (usize, u32, u64),
    shared: bool,
    out: Arc<Mutex<GlOut>>,
}

/// Run `f` on the context's GPU side (outside the arena), creating it first if the arena state
/// is not live in it (first use, after a freeze or in another process). wgpu errors are logged.
pub fn with<R>(slot: usize, ctx: u32, c: &mut Ctx, f: impl FnOnce(&mut GlOut, &mut Ctx) -> R) -> Option<R> {
    if super::remote::on() {
        return None; // the broker has the GPU side
    }
    arena::outside(|| {
        let live = lock(&OUTS).iter().find(|o| o.key == (slot, ctx, c.epoch) && c.epoch != 0).map(|o| o.out.clone());
        let out = match live {
            Some(o) => o,
            None => {
                lock(&OUTS).retain(|o| (o.key.0, o.key.1) != (slot, ctx));
                let dev = match device::create_device(&device::gl_request()) {
                    Ok(d) => d,
                    Err(e) if device::is_lost(&e) => {
                        drop_own_devices();
                        super::super::table::drop_own_devices();
                        device::reset();
                        device::create_device(&device::gl_request()).ok()?
                    }
                    Err(_) => return None,
                };
                let ring = dev.device.create_buffer(&wgpu::BufferDescriptor { label: Some("webgl ring"), size: RING, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                let epoch = super::next_gen();
                c.epoch = epoch;
                let shared = dev.shared.is_some();
                let out = Arc::new(Mutex::new(GlOut { dev, away: super::remote::is_owner(slot), bufs: HashMap::new(), texs: HashMap::new(), single: Default::default(), views: HashMap::new(), converted: HashMap::new(), scratch: HashMap::new(), default: None, targets: [None, None], open: None, modules: HashMap::new(), pipelines: HashMap::new(), samplers: HashMap::new(), groups: HashMap::new(), ring, ring_at: 0, ring_new: (0, Vec::new()), enc: None, stages: Vec::new(), used: Vec::new(), dummies: HashMap::new() }));
                lock(&OUTS).push(Live { key: (slot, ctx, epoch), shared, out: out.clone() });
                out
            }
        };
        let o = &mut *lock(&out);
        let (r, errs) = device::scoped(o.dev.shared.is_some().then(|| o.dev.device.clone()), || f(o, c));
        let errs: Vec<String> = errs.into_iter().map(|e| e.1).chain(o.dev.drain_errors().into_iter().map(|e| e.1)).collect();
        if !errs.is_empty() && std::env::var_os("SARKO_GL_QUIET").is_none() {
            log::warn!(target: "gpu", "wgpu: {}", errs.join(" | ").chars().take(600).collect::<String>());
        }
        Some(r)
    })
}

/// The own adapter lost its device (device.rs `reset`): contexts on own devices start over.
pub fn drop_own_devices() {
    let own: Vec<Live> = lock(&OUTS).extract_if(.., |o| !o.shared).collect();
    drop(own); // after the lock
}

pub fn drop_slot(slot: usize) {
    let gone: Vec<Live> = lock(&OUTS).extract_if(.., |o| o.key.0 == slot).collect();
    drop(gone); // after the lock
}

/// SARKO_GPU_TRACE: what the GPU memory of the device goes to, on stderr every ten seconds.
fn report(d: &wgpu::Device) {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if !super::bind::tracing() {
        return;
    }
    let mut last = lock(&LAST);
    if last.is_some_and(|t| t.elapsed().as_secs() < 10) {
        return;
    }
    *last = Some(std::time::Instant::now());
    let Some(r) = d.generate_allocator_report() else { return };
    let mut by: HashMap<&str, (u64, u32)> = HashMap::new();
    for a in &r.allocations {
        let e = by.entry(&a.name).or_default();
        *e = (e.0 + a.size, e.1 + 1);
    }
    let mut by: Vec<_> = by.into_iter().collect();
    by.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
    let top: Vec<_> = by.iter().take(12).map(|(n, (b, c))| format!("{n} {} MB in {c}", b >> 20)).collect();
    eprintln!("webgl memory: {} MB used of {} MB in {} blocks: {}", r.total_allocated_bytes >> 20, r.total_reserved_bytes >> 20, r.blocks.len(), top.join(", "));
}

impl GlOut {
    /// Submit the pending encoder.
    pub fn flush(&mut self) {
        self.submit();
        report(&self.dev.device);
        self.ring_at = 0;
        self.groups.clear();
        self.stages.retain_mut(|s| {
            s.idle += 1;
            s.idle < STAGE_IDLE
        });
    }

    pub fn submit(&mut self) {
        self.open = None;
        let (at, data) = &mut self.ring_new;
        if !data.is_empty() {
            self.dev.queue.write_buffer(&self.ring, *at, data);
            data.clear();
        }
        if let Some(e) = self.enc.take() {
            self.dev.queue.submit([e.finish()]);
        }
        for (buf, ready) in self.used.drain(..) {
            buf.map_async(wgpu::MapMode::Write, .., move |r| ready.store(r.is_ok(), Ordering::Release));
        }
    }

    /// Copy texels (tight rows of `row` bytes) into a texture through a buffer kept from earlier
    /// uploads, in order with the draws. False when it is not worth one or none is free: wgpu's
    /// own way makes a buffer per upload, and fresh memory costs more than the copy.
    fn staged(&mut self, to: wgpu::TexelCopyTextureInfo, data: &[u8], row: u32, size: wgpu::Extent3d) -> bool {
        let stride = row.div_ceil(256) * 256;
        let need = stride as u64 * size.height as u64 * size.depth_or_array_layers as u64;
        if !(STAGE_MIN..=STAGE_MAX).contains(&need) || to.texture.format().is_depth_stencil_format() {
            return false;
        }
        let free = |s: &Stage| (need..=need * 4).contains(&s.buf.size()) && s.ready.load(Ordering::Acquire);
        if !self.stages.iter().any(free) {
            let _ = self.dev.device.poll(wgpu::PollType::Poll);
        }
        let at = match self.stages.iter().position(free) {
            Some(at) => at,
            None => {
                // One of another size makes room.
                let held = |s: &[Stage]| s.iter().map(|s| s.buf.size()).sum::<u64>();
                let mut waited = false;
                while held(&self.stages) + need > STAGE_MAX {
                    match self.stages.iter().position(|s| s.ready.load(Ordering::Acquire)) {
                        Some(at) => drop(self.stages.swap_remove(at)),
                        // A burst of images goes at the speed of the GPU, not into buffers for all
                        // of it.
                        None if need >= STAGE_WAIT && !waited => {
                            waited = true;
                            self.submit();
                            let _ = self.dev.device.poll(wgpu::PollType::wait_indefinitely());
                        }
                        None => return false,
                    }
                }
                let buf = self.dev.device.create_buffer(&wgpu::BufferDescriptor { label: Some("webgl staging"), size: need, usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: true });
                self.stages.push(Stage { buf, ready: Arc::new(true.into()), idle: 0 });
                self.stages.len() - 1
            }
        };
        let buf = self.stages[at].buf.clone();
        let Ok(mut m) = buf.get_mapped_range_mut(..need) else {
            self.stages.swap_remove(at);
            return false;
        };
        if stride == row {
            m.copy_from_slice(&data[..need as usize]);
        } else {
            for (i, r) in data.chunks_exact(row as usize).take(need as usize / stride as usize).enumerate() {
                m.slice(i * stride as usize..).slice(..row as usize).copy_from_slice(r);
            }
        }
        drop(m);
        buf.unmap();
        let s = &mut self.stages[at];
        s.ready.store(false, Ordering::Relaxed);
        s.idle = 0;
        let ready = s.ready.clone();
        self.used.push((buf.clone(), ready));
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: Some(size.height) };
        self.encoder().copy_buffer_to_texture(wgpu::TexelCopyBufferInfo { buffer: &buf, layout }, to, size);
        true
    }

    /// The pending encoder, with no render pass open on it.
    pub fn encoder(&mut self) -> &mut wgpu::CommandEncoder {
        self.open = None;
        self.enc.get_or_insert_with(|| self.dev.device.create_command_encoder(&Default::default()))
    }

    /// Make `n` bytes of ring room without a flush in between (one draw's data).
    pub fn reserve(&mut self, n: u64) {
        if self.ring_at + n + 512 > RING {
            self.flush();
        }
    }

    /// Room in the ring for `data` (aligned); flushes when full. Returns its offset.
    pub fn ring_write(&mut self, data: &[u8], align: u64) -> u64 {
        let len = (data.len() as u64).div_ceil(4) * 4;
        let mut at = self.ring_at.div_ceil(align) * align;
        if at + len > RING {
            self.flush();
            at = 0;
        }
        let (from, new) = &mut self.ring_new;
        if new.is_empty() {
            *from = at;
        }
        // Up to `at`, the data, and zeros to a whole number of words.
        new.resize((at - *from) as usize, 0);
        new.extend_from_slice(data);
        new.resize((at - *from + len) as usize, 0);
        self.ring_at = at + len.max(4);
        at
    }

    /// The shadow of buffer `id` again, read from the GPU copy if only that is left (`buffer`).
    pub fn restore(&mut self, c: &mut Ctx, id: u32) {
        let Some(b) = c.bufs.get_mut(&id).filter(|b| b.data.len() != b.size) else { return };
        let mut data = None;
        if let Some((buf, _)) = self.bufs.get(&id).cloned() {
            let back = self.dev.device.create_buffer(&wgpu::BufferDescriptor { label: Some("webgl readback"), size: buf.size(), usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            self.encoder().copy_buffer_to_buffer(&buf, 0, &back, 0, buf.size());
            self.submit();
            if readback::map_all(&self.dev, &[&back]) {
                data = back.get_mapped_range(..).ok().map(|m| m[..b.size].to_vec());
            }
        }
        // Lost with the device.
        b.data = data.or_else(|| super::api::zeros(b.size)).unwrap_or_default();
    }

    /// The GPU copy of buffer `id`, written from the shadow when stale.
    pub fn buffer(&mut self, c: &mut Ctx, id: u32) -> Option<wgpu::Buffer> {
        let fresh = self.bufs.get(&id).filter(|x| c.bufs.get(&id).is_some_and(|b| x.1 == b.ver)).map(|x| x.0.clone());
        if fresh.is_none() {
            self.restore(c, id);
        }
        let b = c.bufs.get_mut(&id)?;
        // Bytes s..e (s on a 4-byte boundary, e too or the end), in the 4-byte units wgpu writes.
        let write = |queue: &wgpu::Queue, buf: &wgpu::Buffer, d: &[u8], s: usize, e: usize| {
            let whole = s + (e - s) / 4 * 4;
            if whole > s {
                queue.write_buffer(buf, s as u64, &d[s..whole]);
            }
            if whole < e {
                let mut last = [0u8; 4];
                last[..e - whole].copy_from_slice(&d[whole..e]);
                queue.write_buffer(buf, whole as u64, &last);
            }
        };
        match fresh {
            Some(buf) => {
                if let Some((s, e)) = b.dirty.take() {
                    self.submit(); // draws already recorded read the old bytes
                    let s = s & !3;
                    let e = (e.div_ceil(4) * 4).min(b.data.len());
                    write(&self.dev.queue, &buf, &b.data, s, e);
                }
                Some(buf)
            }
            None => {
                let size = (b.data.len().div_ceil(4) * 4).max(4) as u64;
                let buf = self.dev.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("webgl buffer"),
                    size,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
                write(&self.dev.queue, &buf, &b.data, 0, b.data.len());
                b.dirty = None;
                // Models: the draws need no copy here (indices they do), which was 600 MB of one
                // game. Not in an arena, whose memory is not this thread's to free.
                if self.away && b.kind != 1 && b.usage == STATIC_DRAW && b.size >= 4096 {
                    b.data = Vec::new();
                }
                self.bufs.insert(id, (buf.clone(), b.ver));
                Some(buf)
            }
        }
    }

    /// The GPU texture of texture `id`, (re)allocated for its current shape; saved contents
    /// (after a revive) are uploaded once.
    pub fn texture(&mut self, c: &mut Ctx, id: u32) -> Option<wgpu::Texture> {
        let t = c.texs.get_mut(&id)?;
        let al = t.alloc?;
        if let Some((tex, g)) = self.texs.get(&id) {
            if *g == t.generation {
                return Some(tex.clone());
            }
        }
        let f = format::fmt(al.internal)?;
        let dim = if t.target == TEXTURE_3D { wgpu::TextureDimension::D3 } else { wgpu::TextureDimension::D2 };
        let mut usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC;
        if f.renderable || matches!(f.kind, Kind::Depth | Kind::DepthStencil) || f.wgpu == wgpu::TextureFormat::Rgba8Unorm || f.wgpu == wgpu::TextureFormat::Rgba8UnormSrgb {
            usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
        }
        let tex = self.dev.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("webgl texture"),
            size: wgpu::Extent3d { width: al.w, height: al.h, depth_or_array_layers: al.layers.max(1) },
            mip_level_count: al.levels.max(1),
            sample_count: 1,
            dimension: dim,
            format: f.wgpu,
            usage,
            view_formats: &[],
        });
        if !t.saved.is_empty() {
            readback::upload_texture(&self.dev, &tex, &t.saved);
            t.saved = Vec::new();
        }
        self.texs.insert(id, (tex.clone(), t.generation));
        Some(tex)
    }

    pub fn renderbuffer(&mut self, c: &Ctx, id: u32) -> Option<wgpu::Texture> {
        let rb = c.rbs.get(&id)?;
        if let Some((t, g)) = self.texs.get(&id) {
            if *g == rb.generation {
                return Some(t.clone());
            }
        }
        let internal = match rb.internal {
            RGBA4 | RGB5_A1 => RGBA8,
            RGB565 => RGB8,
            x => x,
        };
        let f = format::fmt(internal)?;
        use wgpu::TextureFormatFeatureFlags as Can;
        let can = f.wgpu.guaranteed_format_features(self.dev.device.features()).flags;
        let need = if f.kind == Kind::Float { Can::MULTISAMPLE_X4 | Can::MULTISAMPLE_RESOLVE } else { Can::MULTISAMPLE_X4 };
        let multi = rb.samples > 0 && can.contains(need) && !matches!(f.kind, Kind::Int | Kind::Uint) && !self.single.contains(&id);
        let tex = self.dev.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("webgl renderbuffer"),
            size: wgpu::Extent3d { width: rb.w.max(1), height: rb.h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: if multi { 4 } else { 1 },
            dimension: wgpu::TextureDimension::D2,
            format: f.wgpu,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.texs.insert(id, (tex.clone(), rb.generation));
        Some(tex)
    }

    /// The default framebuffer at the drawing buffer size, cleared when (re)made or presented.
    pub fn default_fb(&mut self, c: &mut Ctx) {
        let size = (c.size.0.max(1), c.size.1.max(1));
        if self.default.as_ref().is_none_or(|d| d.size != size) {
            let samples = if c.attrs.antialias && size.0 as u64 * size.1 as u64 <= MSAA_PIXELS { 4 } else { 1 };
            let mk = |format, usage, samples| {
                self.dev.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("webgl default framebuffer"),
                    size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
            };
            let drawn = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
            let color = mk(wgpu::TextureFormat::Rgba8Unorm, drawn | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST, 1);
            let ms = (samples > 1).then(|| mk(wgpu::TextureFormat::Rgba8Unorm, drawn, samples));
            let ds = (c.attrs.depth || c.attrs.stencil).then(|| mk(if c.attrs.stencil { wgpu::TextureFormat::Depth24PlusStencil8 } else { wgpu::TextureFormat::Depth24Plus }, drawn, samples));
            self.targets = [None, None];
            self.default = Some(DefaultFb { color: color.clone(), ms: ms.clone(), ds, size, stale: false });
            c.needs_clear = true;
            if !c.saved_default.is_empty() && c.saved_default.len() == (size.0 * size.1 * 4) as usize {
                self.clear_default(c); // depth and stencil
                self.submit();
                readback::upload_texture(&self.dev, &color, &c.saved_default);
                c.saved_default = Vec::new();
                if let Some(ms) = &ms {
                    super::blit::spread(self, &color, ms);
                }
                if let Some(d) = &mut self.default {
                    d.stale = false;
                }
            }
        }
        if c.needs_clear {
            self.clear_default(c);
        }
    }

    fn clear_default(&mut self, c: &mut Ctx) {
        c.needs_clear = false;
        let Some(d) = &mut self.default else { return };
        d.stale = d.ms.is_some();
        let view = d.ms.as_ref().unwrap_or(&d.color).create_view(&Default::default());
        let dsv = d.ds.as_ref().map(|t| t.create_view(&Default::default()));
        let (a, stencil) = (if c.attrs.alpha { 0.0 } else { 1.0 }, c.attrs.stencil);
        self.encoder().begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("webgl implicit clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a }), store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: dsv.as_ref().map(|v| wgpu::RenderPassDepthStencilAttachment {
                view: v,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: stencil.then_some(wgpu::Operations { load: wgpu::LoadOp::Clear(0), store: wgpu::StoreOp::Store }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }

    /// Bring the single-sampled color up to date with what was drawn. None before first use.
    pub fn resolve_default(&mut self) -> Option<wgpu::Texture> {
        let d = self.default.as_mut()?;
        let color = d.color.clone();
        if let Some(ms) = d.ms.clone().filter(|_| std::mem::take(&mut d.stale)) {
            super::blit::resolve(self, &ms.create_view(&Default::default()), &color.create_view(&Default::default()));
        }
        Some(color)
    }

    /// Drop the GPU objects of buffers, textures and programs the page deleted.
    fn purge(&mut self, c: &mut Ctx) {
        if !std::mem::take(&mut c.dropped) {
            return;
        }
        self.bufs.retain(|id, _| c.bufs.contains_key(id));
        self.converted.retain(|k, _| c.bufs.contains_key(&k.0));
        self.texs.retain(|id, _| c.texs.contains_key(id) || c.rbs.contains_key(id));
        self.single.retain(|id| c.rbs.contains_key(id));
        self.views.retain(|k, _| c.texs.contains_key(&k.0));
        self.modules.retain(|k, _| c.progs.contains_key(&k.0));
        self.targets = [None, None];
    }

    /// A 1x1 texture for incomplete textures: (view dimension 0 2D | 1 cube | 2 3D | 3 array,
    /// kind 0 float | 1 int | 2 uint | 3 depth). GL reads (0, 0, 0, 1) from them.
    pub fn dummy(&mut self, dim: u8, kind: u8) -> wgpu::Texture {
        if let Some(t) = self.dummies.get(&(dim, kind)) {
            return t.clone();
        }
        let (format, texel): (_, Vec<u8>) = match kind {
            1 => (wgpu::TextureFormat::Rgba32Sint, [0i32, 0, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect()),
            2 => (wgpu::TextureFormat::Rgba32Uint, [0u32, 0, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect()),
            3 => (wgpu::TextureFormat::Depth32Float, 1f32.to_le_bytes().to_vec()),
            _ => (wgpu::TextureFormat::Rgba8Unorm, vec![0, 0, 0, 255]),
        };
        let layers = if dim == 1 { 6 } else { 1 };
        let tex = self.dev.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("webgl incomplete texture"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: layers },
            mip_level_count: 1,
            sample_count: 1,
            dimension: if dim == 2 { wgpu::TextureDimension::D3 } else { wgpu::TextureDimension::D2 },
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for z in 0..layers {
            self.dev.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d { x: 0, y: 0, z }, aspect: wgpu::TextureAspect::All },
                &texel,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(texel.len() as u32), rows_per_image: Some(1) },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
        }
        self.dummies.insert((dim, kind), tex.clone());
        tex
    }
}

/// flush, fenceSync and finish (`wait`: for the GPU to be done).
pub fn flush(slot: usize, ctx: u32, c: &mut Ctx, wait: bool) {
    with(slot, ctx, c, |o, _| {
        o.flush();
        if wait {
            let _ = o.dev.device.poll(wgpu::PollType::wait_indefinitely());
        }
    });
}

/// Write texels into `level` of texture `id` at `origin` (z: layer or 3D slice).
pub fn upload(slot: usize, ctx: u32, c: &mut Ctx, id: u32, level: u32, origin: [u32; 3], size: [u32; 3], data: &[u8]) {
    with(slot, ctx, c, |o, c| {
        let Some(tex) = o.texture(c, id) else { return };
        if level >= tex.mip_level_count() || size.iter().any(|&s| s == 0) {
            return;
        }
        let mip = tex.size().mip_level_size(level, tex.dimension());
        let layers = if tex.dimension() == wgpu::TextureDimension::D3 { mip.depth_or_array_layers } else { tex.depth_or_array_layers() };
        if origin[0] + size[0] > mip.width || origin[1] + size[1] > mip.height || origin[2] + size[2] > layers {
            return; // a level whose size does not fit the allocation: never sampled (incomplete)
        }
        let Some(bpp) = tex.format().block_copy_size(None) else { return };
        if data.len() < (size[0] * size[1] * size[2] * bpp) as usize {
            return;
        }
        let to = wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: level, origin: wgpu::Origin3d { x: origin[0], y: origin[1], z: origin[2] }, aspect: wgpu::TextureAspect::All };
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: size[2] };
        if o.staged(to, data, size[0] * bpp, extent) {
            return;
        }
        o.submit();
        o.dev.queue.write_texture(
            to,
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size[0] * bpp), rows_per_image: Some(size[1]) },
            extent,
        );
    });
}

/// Present the default framebuffer on the <canvas> (compositor or readback), then clear it
/// for the next frame unless preserveDrawingBuffer.
fn alpha_mode(c: &Ctx) -> &'static str {
    if !c.attrs.alpha { "opaque" } else if c.attrs.premultiplied { "premultiplied" } else { "straight" }
}

/// The default framebuffer, top-down with straight alpha. None before the context's first GPU
/// use in this process (nothing is created for a read).
pub fn snapshot(slot: usize, ctx: u32, c: &mut Ctx) -> Option<(u32, u32, Vec<u8>)> {
    let epoch = c.epoch;
    if !arena::outside(|| lock(&OUTS).iter().any(|o| o.key == (slot, ctx, epoch))) {
        return None;
    }
    let alpha = alpha_mode(c);
    // Presented (without preserveDrawingBuffer) or resized, and not drawn to since: the
    // drawing buffer is clear, whatever the texture still holds.
    if c.needs_clear {
        let (w, h) = (c.size.0.max(1), c.size.1.max(1));
        return Some((w, h, arena::outside(|| [0, 0, 0, if c.attrs.alpha { 0 } else { 255 }].repeat((w * h) as usize))));
    }
    with(slot, ctx, c, |o, c| {
        o.default_fb(c);
        let color = o.resolve_default()?;
        o.flush();
        readback::read_texture_rgba(&o.dev, &color).map(|mut px| {
            fix_frame(&mut px, color.width(), color.height(), alpha);
            (color.width(), color.height(), px)
        })
    })
    .flatten()
}

/// Buffer `id` has its bytes in the state (GlOut::restore).
pub fn shadow(slot: usize, ctx: u32, c: &mut Ctx, id: u32) {
    if c.bufs.get(&id).is_some_and(|b| b.data.len() != b.size) {
        with(slot, ctx, c, |o, c| o.restore(c, id));
    }
}

/// The frame the context's canvas shows.
pub fn presented(slot: usize, ctx: u32, c: &mut Ctx) -> Option<(u32, u32, Vec<u8>)> {
    let node = c.node;
    with(slot, ctx, c, |o, _| super::super::compose::frame(slot, node, |t| readback::read_texture_rgba(&o.dev, t)))?
}

/// A new blob over the shared (never read) bytes of canvas `node`'s element image: its id tells
/// the renderer the canvas changed.
pub fn canvas_blob(canvas_px: &mut HashMap<u64, std::sync::Arc<Vec<u8>>>, node: u64, w: u32, h: u32) -> vello::peniko::Blob<u8> {
    let px = canvas_px.entry(node).or_insert_with(|| std::sync::Arc::new(Vec::new()));
    if px.len() != (w * h * 4) as usize {
        *px = std::sync::Arc::new(vec![0u8; (w * h * 4) as usize]);
    }
    vello::peniko::Blob::new(px.clone() as std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>)
}

/// Hand the frame to the compositor, or return its pixels where that is not possible (no GPU
/// renderer, or another device).
pub fn present_gpu(slot: usize, ctx: u32, c: &mut Ctx, blob_id: u64) -> Option<(u32, u32, Vec<u8>)> {
    let (alpha, node) = (alpha_mode(c), c.node);
    let r = with(slot, ctx, c, |o, c| {
        o.default_fb(c);
        let color = o.resolve_default()?;
        o.flush();
        o.purge(c);
        if super::super::compose::present(&o.dev, slot, node, &color, alpha, blob_id, true) {
            return None;
        }
        let mut px = readback::read_texture_rgba(&o.dev, &color)?;
        fix_frame(&mut px, color.width(), color.height(), alpha);
        Some((color.width(), color.height(), px))
    })
    .flatten();
    if !c.attrs.preserve {
        c.needs_clear = true;
    }
    r
}

pub fn present(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, canvas_px: &mut HashMap<u64, std::sync::Arc<Vec<u8>>>) {
    let (node, w, h) = (c.node, c.size.0.max(1), c.size.1.max(1));
    let blob = canvas_blob(canvas_px, node, w, h);
    match present_gpu(slot, ctx, c, blob.id()) {
        None => super::super::set_image(p, node, w, h, blob),
        Some((w, h, px)) => {
            super::super::set_image(p, node, w, h, vello::peniko::Blob::new(std::sync::Arc::new(px.to_vec())));
            arena::outside(|| drop(px));
        }
    }
}

/// A read-back frame (bottom-up, as rendered) -> top-down straight RGBA for the element image.
fn fix_frame(px: &mut [u8], w: u32, h: u32, alpha: &str) {
    let row = (w * 4) as usize;
    for y in 0..(h / 2) as usize {
        let (a, b) = px.split_at_mut((h as usize - 1 - y) * row);
        a[y * row..(y + 1) * row].swap_with_slice(&mut b[..row]);
    }
    for p in px.chunks_exact_mut(4) {
        match alpha {
            "opaque" => p[3] = 255,
            "premultiplied" if p[3] != 0 && p[3] != 255 => {
                let a = p[3] as u32;
                for ch in &mut p[..3] {
                    *ch = ((*ch as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
            _ => {}
        }
    }
}

/// gl::on_freeze for one context: texture contents and the default framebuffer into the arena,
/// the frame onto the element; the GPU side is dropped by the caller.
pub fn freeze(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx) {
    if c.epoch == 0 {
        return;
    }
    if super::remote::on() {
        super::remote::freeze(ctx, c);
    } else {
        read_back(slot, ctx, c);
    }
    let (w, h) = (c.size.0.max(1), c.size.1.max(1));
    if c.saved_default.len() == (w * h * 4) as usize {
        let mut frame = c.saved_default.clone();
        fix_frame(&mut frame, w, h, alpha_mode(c));
        super::super::set_image(p, c.node, w, h, vello::peniko::Blob::new(std::sync::Arc::new(frame)));
    }
}

/// Textures and default framebuffer into the state; the GPU side is not live after this.
pub fn read_back(slot: usize, ctx: u32, c: &mut Ctx) {
    if c.epoch == 0 {
        return;
    }
    let ids: Vec<u32> = c.texs.keys().copied().collect();
    let bufs: Vec<u32> = c.bufs.keys().copied().collect();
    let got = with(slot, ctx, c, |o, c| {
        bufs.into_iter().for_each(|id| o.restore(c, id));
        o.flush();
        let mut out = Vec::new();
        for id in ids {
            let Some((t, _)) = o.texs.get(&id) else { continue };
            if let Some(data) = readback::read_texture_all(&o.dev, t) {
                out.push((id, data));
            }
        }
        let default = o.resolve_default().and_then(|color| {
            o.flush();
            readback::read_texture_rgba(&o.dev, &color)
        });
        (out, default)
    });
    let Some((texs, default)) = got else { return };
    for (id, data) in &texs {
        if let Some(t) = c.texs.get_mut(id) {
            t.saved = data.clone(); // into the arena
        }
    }
    if let Some(px) = &default {
        c.saved_default = px.clone();
    }
    arena::outside(|| drop((texs, default)));
    c.epoch = 0;
}
