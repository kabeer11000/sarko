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
use std::sync::Mutex;
use vello::wgpu;

pub struct GlOut {
    slot: usize,
    ctx: u32,
    epoch: u64,
    pub dev: Dev,
    /// GL buffer id -> (buffer, version, padded size).
    pub bufs: HashMap<u32, (wgpu::Buffer, u64)>,
    /// Texture / renderbuffer id -> (texture, generation).
    pub texs: HashMap<u32, (wgpu::Texture, u64)>,
    /// Default framebuffer: color, depth-stencil, size.
    pub default: Option<(wgpu::Texture, Option<wgpu::Texture>, (u32, u32))>,
    pub modules: HashMap<(u32, u32), (wgpu::ShaderModule, wgpu::ShaderModule)>,
    pub pipelines: HashMap<u64, (wgpu::RenderPipeline, wgpu::BindGroupLayout)>,
    pub samplers: HashMap<u64, wgpu::Sampler>,
    /// Per-draw data (uniforms, generated indices, constant attributes).
    pub ring: wgpu::Buffer,
    pub ring_at: u64,
    pub enc: Option<wgpu::CommandEncoder>,
    pub dummies: HashMap<(u8, u8), wgpu::Texture>,
}

pub const RING: u64 = 4 << 20;

static OUTS: Mutex<Vec<GlOut>> = Mutex::new(Vec::new());

/// Run `f` on the context's GPU side (outside the arena), creating it first if the arena state
/// is not live in it (first use, after a freeze or in another process). wgpu errors are logged.
pub fn with<R>(slot: usize, ctx: u32, c: &mut Ctx, f: impl FnOnce(&mut GlOut, &mut Ctx) -> R) -> Option<R> {
    arena::outside(|| {
        let mut all = lock(&OUTS);
        let live = all.iter().position(|o| o.slot == slot && o.ctx == ctx && o.epoch == c.epoch && c.epoch != 0);
        let i = match live {
            Some(i) => i,
            None => {
                all.retain(|o| !(o.slot == slot && o.ctx == ctx));
                let dev = match device::create_device(&serde_json::json!({})) {
                    Ok(d) => d,
                    Err(e) if device::is_lost(&e) => {
                        all.retain(|o| o.dev.shared);
                        super::super::table::drop_own_devices();
                        device::reset();
                        device::create_device(&serde_json::json!({})).ok()?
                    }
                    Err(_) => return None,
                };
                let ring = dev.device.create_buffer(&wgpu::BufferDescriptor { label: Some("webgl ring"), size: RING, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                let epoch = super::next_gen();
                c.epoch = epoch;
                all.push(GlOut { slot, ctx, epoch, dev, bufs: HashMap::new(), texs: HashMap::new(), default: None, modules: HashMap::new(), pipelines: HashMap::new(), samplers: HashMap::new(), ring, ring_at: 0, enc: None, dummies: HashMap::new() });
                all.len() - 1
            }
        };
        let o = &mut all[i];
        let (r, errs) = device::scoped(|| f(o, c));
        let errs: Vec<String> = errs.into_iter().map(|e| e.1).chain(o.dev.drain_errors().into_iter().map(|e| e.1)).collect();
        if !errs.is_empty() && std::env::var_os("SARKO_GL_QUIET").is_none() {
            log::warn!(target: "gpu", "wgpu: {}", errs.join(" | ").chars().take(600).collect::<String>());
        }
        Some(r)
    })
}

/// The own adapter lost its device (device.rs `reset`): contexts on own devices start over.
pub fn drop_own_devices() {
    lock(&OUTS).retain(|o| o.dev.shared);
}

pub fn drop_slot(slot: usize) {
    let gone: Vec<GlOut> = {
        let mut all = lock(&OUTS);
        let (gone, keep) = std::mem::take(&mut *all).into_iter().partition(|o| o.slot == slot);
        *all = keep;
        gone
    };
    drop(gone);
}

impl GlOut {
    /// Submit the pending encoder.
    pub fn flush(&mut self) {
        if let Some(e) = self.enc.take() {
            self.dev.queue.submit([e.finish()]);
        }
        self.ring_at = 0;
    }

    pub fn encoder(&mut self) -> &mut wgpu::CommandEncoder {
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
        let mut padded;
        let bytes = if data.len() as u64 == len {
            data
        } else {
            padded = data.to_vec();
            padded.resize(len as usize, 0);
            &padded
        };
        if !bytes.is_empty() {
            self.dev.queue.write_buffer(&self.ring, at, bytes);
        }
        self.ring_at = at + len.max(4);
        at
    }

    /// The GPU copy of buffer `id`, written from the shadow when stale.
    pub fn buffer(&mut self, c: &mut Ctx, id: u32) -> Option<wgpu::Buffer> {
        let b = c.bufs.get_mut(&id)?;
        let fresh = self.bufs.get(&id).filter(|x| x.1 == b.ver).map(|x| x.0.clone());
        let pad = |d: &[u8]| {
            let mut v = d.to_vec();
            v.resize(d.len().div_ceil(4) * 4, 0);
            v
        };
        match fresh {
            Some(buf) => {
                if let Some((s, e)) = b.dirty.take() {
                    // Draws already recorded read the old bytes: submit them first.
                    if let Some(enc) = self.enc.take() {
                        self.dev.queue.submit([enc.finish()]);
                    }
                    let s = s & !3;
                    let e = e.min(b.data.len());
                    self.dev.queue.write_buffer(&buf, s as u64, &pad(&b.data[s..e]));
                }
                Some(buf)
            }
            None => {
                let size = (b.data.len().div_ceil(4) * 4).max(4) as u64;
                let buf = self.dev.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("webgl buffer"),
                    size,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                if !b.data.is_empty() {
                    self.dev.queue.write_buffer(&buf, 0, &pad(&b.data));
                }
                b.dirty = None;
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
        let tex = self.dev.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("webgl renderbuffer"),
            size: wgpu::Extent3d { width: rb.w.max(1), height: rb.h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: f.wgpu,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.texs.insert(id, (tex.clone(), rb.generation));
        Some(tex)
    }

    /// The default framebuffer at the drawing buffer size, cleared when (re)made or presented.
    pub fn default_fb(&mut self, c: &mut Ctx) -> (wgpu::Texture, Option<wgpu::Texture>) {
        let size = (c.size.0.max(1), c.size.1.max(1));
        if self.default.as_ref().is_none_or(|d| d.2 != size) {
            let mk = |format, usage| {
                self.dev.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("webgl default framebuffer"),
                    size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
            };
            let all = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST;
            let color = mk(wgpu::TextureFormat::Rgba8Unorm, all);
            let ds = (c.attrs.depth || c.attrs.stencil).then(|| mk(if c.attrs.stencil { wgpu::TextureFormat::Depth24PlusStencil8 } else { wgpu::TextureFormat::Depth24Plus }, wgpu::TextureUsages::RENDER_ATTACHMENT));
            self.default = Some((color, ds, size));
            c.needs_clear = true;
            if !c.saved_default.is_empty() && c.saved_default.len() == (size.0 * size.1 * 4) as usize {
                let color = &self.default.as_ref().expect("just set").0;
                readback::upload_texture(&self.dev, color, &c.saved_default);
                c.saved_default = Vec::new();
                c.needs_clear = false;
            }
        }
        let d = self.default.as_ref().expect("just set");
        let out = (d.0.clone(), d.1.clone());
        if c.needs_clear {
            c.needs_clear = false;
            let a = if c.attrs.alpha { 0.0 } else { 1.0 };
            let view = out.0.create_view(&Default::default());
            let dsv = out.1.as_ref().map(|t| t.create_view(&Default::default()));
            let stencil = c.attrs.stencil;
            let enc = self.encoder();
            let _ = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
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
        out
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

/// flush/finish, fenceSync.
pub fn flush(slot: usize, ctx: u32, c: &mut Ctx) {
    with(slot, ctx, c, |o, _| {
        o.flush();
        let _ = o.dev.device.poll(wgpu::PollType::wait_indefinitely());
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
        if let Some(e) = o.enc.take() {
            o.dev.queue.submit([e.finish()]);
        }
        o.dev.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: level, origin: wgpu::Origin3d { x: origin[0], y: origin[1], z: origin[2] }, aspect: wgpu::TextureAspect::All },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size[0] * bpp), rows_per_image: Some(size[1]) },
            wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: size[2] },
        );
    });
}

/// generateMipmap on 8-bit RGBA textures: box filter on the CPU (ponytail: other formats keep
/// their lower levels as uploaded; a render-pass downsampler covers them).
pub fn generate_mipmap(slot: usize, ctx: u32, c: &mut Ctx, id: u32) {
    with(slot, ctx, c, |o, c| {
        let Some(tex) = o.texture(c, id) else { return };
        if !matches!(tex.format(), wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb) || tex.dimension() == wgpu::TextureDimension::D3 {
            return;
        }
        o.flush();
        for layer in 0..tex.depth_or_array_layers() {
            let (mut w, mut h) = (tex.width(), tex.height());
            let Some((mut px, _)) = readback::read_region(&o.dev, &tex, 0, layer, 0, 0, w, h, wgpu::TextureAspect::All) else { return };
            for level in 1..tex.mip_level_count() {
                let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
                let mut next = vec![0u8; (nw * nh * 4) as usize];
                for y in 0..nh {
                    for x in 0..nw {
                        for ch in 0..4 {
                            let s = |xx: u32, yy: u32| px[((yy.min(h - 1) * w + xx.min(w - 1)) * 4 + ch) as usize] as u32;
                            let v = s(2 * x, 2 * y) + s(2 * x + 1, 2 * y) + s(2 * x, 2 * y + 1) + s(2 * x + 1, 2 * y + 1);
                            next[((y * nw + x) * 4 + ch) as usize] = ((v + 2) / 4) as u8;
                        }
                    }
                }
                o.dev.queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: level, origin: wgpu::Origin3d { x: 0, y: 0, z: layer }, aspect: wgpu::TextureAspect::All },
                    &next,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(nw * 4), rows_per_image: Some(nh) },
                    wgpu::Extent3d { width: nw, height: nh, depth_or_array_layers: 1 },
                );
                (px, w, h) = (next, nw, nh);
            }
        }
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
    if !arena::outside(|| lock(&OUTS).iter().any(|o| o.slot == slot && o.ctx == ctx && o.epoch == epoch)) {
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
        let (color, _) = o.default_fb(c);
        o.flush();
        readback::read_texture_rgba(&o.dev, &color).map(|mut px| {
            fix_frame(&mut px, color.width(), color.height(), alpha);
            (color.width(), color.height(), px)
        })
    })
    .flatten()
}

pub fn present(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, canvas_px: &mut HashMap<u64, std::sync::Arc<Vec<u8>>>) {
    let alpha = alpha_mode(c);
    let node = c.node;
    let (w, h) = (c.size.0.max(1), c.size.1.max(1));
    let px = canvas_px.entry(node).or_insert_with(|| std::sync::Arc::new(Vec::new()));
    if px.len() != (w * h * 4) as usize {
        *px = std::sync::Arc::new(vec![0u8; (w * h * 4) as usize]);
    }
    let blob = vello::peniko::Blob::new(px.clone() as std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>);
    let blob_id = blob.id();
    let r = with(slot, ctx, c, |o, c| {
        let (color, _) = o.default_fb(c);
        o.flush();
        if super::super::compose::present(&o.dev, slot, node, &color, alpha, blob_id, true) {
            return None;
        }
        readback::read_texture_rgba(&o.dev, &color).map(|px| (color.width(), color.height(), px))
    })
    .flatten();
    match r {
        None => super::super::set_image(p, node, w, h, blob),
        Some((w, h, mut px)) => {
            arena::outside(|| fix_frame(&mut px, w, h, alpha));
            super::super::set_image(p, node, w, h, vello::peniko::Blob::new(std::sync::Arc::new(px.to_vec())));
            arena::outside(|| drop(px));
        }
    }
    if !c.attrs.preserve {
        c.needs_clear = true;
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
    let ids: Vec<u32> = c.texs.keys().copied().collect();
    let got = with(slot, ctx, c, |o, _| {
        o.flush();
        let mut out = Vec::new();
        for id in ids {
            let Some((t, _)) = o.texs.get(&id) else { continue };
            if let Some(data) = readback::read_texture_all(&o.dev, t) {
                out.push((id, data));
            }
        }
        let default = o.default.as_ref().and_then(|d| readback::read_texture_rgba(&o.dev, &d.0));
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
        let mut frame = px.clone();
        let alpha = if !c.attrs.alpha { "opaque" } else if c.attrs.premultiplied { "premultiplied" } else { "straight" };
        fix_frame(&mut frame, c.size.0.max(1), c.size.1.max(1), alpha);
        let (w, h) = (c.size.0.max(1), c.size.1.max(1));
        if frame.len() == (w * h * 4) as usize {
            super::super::set_image(p, c.node, w, h, vello::peniko::Blob::new(std::sync::Arc::new(frame)));
        }
    }
    arena::outside(|| drop((texs, default)));
    c.epoch = 0;
}
