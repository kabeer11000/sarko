//! The decoder's side of zero-copy video: the frame shown is converted and scaled by the D3D11
//! video processor (vp.rs) straight into a texture the D3D12 renderer opens (NT handle), with a
//! shared fence to order the two. No CPU ever touches the pixels, unless something that is not
//! the compositor asks for them (`Surface::pixels`: a screenshot, the CPU renderer, a frame
//! under an opacity group).
//!
//! The decoder's own surfaces are slices of one unshareable texture array, so one GPU pass into
//! a shareable texture is needed; the video processor does colour conversion and scaling in it.

use super::{Decoder, TrackKind};
use crate::render::video::{self, Picture, Surface};
use windows::Win32::Media::MediaFoundation::{IMFDXGIBuffer, IMFSample};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use vello::peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIResource1};

/// Textures in flight at most: the one decoding into, the latest, and what the GPU still reads.
const POOL: usize = 6;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Tex {
    tex: ID3D11Texture2D,
    dev: ID3D11Device,
    handle: HANDLE,
    size: (u32, u32),
    id: u64,
}
// SAFETY: D3D11 devices are free-threaded and the player's device has multithread protection on
// its immediate context (player.rs `new_device`); the handle is just a kernel handle.
unsafe impl Send for Tex {}
unsafe impl Sync for Tex {}

struct Fence(HANDLE);
// SAFETY: a kernel handle.
unsafe impl Send for Fence {}
unsafe impl Sync for Fence {}

impl Drop for Tex {
    fn drop(&mut self) {
        // SAFETY: our handle, closed once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}
impl Drop for Fence {
    fn drop(&mut self) {
        // SAFETY: our handle, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub struct Producer {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext4,
    fence: ID3D11Fence,
    handle: Arc<Fence>,
    value: u64,
    pool: Vec<Arc<Tex>>,
}

impl Producer {
    /// None: this driver cannot share, or the decoder is on another adapter than the renderer
    /// (the frames are then read back, player.rs).
    pub fn new(dev: &ID3D11Device) -> Option<Producer> {
        // SARKO_VIDEO_SHARE=0: the readback path, for a driver that fails with shared textures.
        if std::env::var_os("SARKO_VIDEO_SHARE").is_some_and(|v| v == "0") {
            return None;
        }
        // SAFETY: plain queries and object creation on a live device.
        unsafe {
            let desc = dev.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?.GetDesc().ok()?;
            if video::adapter() != luid(desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart) {
                return None;
            }
            let ctx = dev.GetImmediateContext().ok()?.cast::<ID3D11DeviceContext4>().ok()?;
            let mut fence: Option<ID3D11Fence> = None;
            dev.cast::<ID3D11Device5>().ok()?.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence).ok()?;
            let fence = fence?;
            let handle = Arc::new(Fence(fence.CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null()).ok()?));
            Some(Producer { dev: dev.clone(), ctx, fence, handle, value: 0, pool: Vec::new() })
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.dev
    }

    /// Convert subresource `sub` of the decoder texture `src` into a free shared texture.
    pub fn frame(&mut self, vp: &mut super::super::vp::Vp, src: &ID3D11Texture2D, sub: u32) -> Option<Arc<Surface>> {
        let size = vp.output();
        self.pool.retain(|t| t.size == size || Arc::strong_count(t) > 1);
        let tex = match self.pool.iter().find(|t| t.size == size && Arc::strong_count(t) == 1) {
            Some(t) => t.clone(),
            None if self.pool.len() < POOL => {
                let t = Arc::new(self.texture(size)?);
                self.pool.push(t.clone());
                t
            }
            None => return None,
        };
        vp.blit(src, sub, &tex.tex)?;
        self.value += 1;
        // SAFETY: our fence on our context; Flush hands the work and the signal to the GPU.
        unsafe {
            self.ctx.Signal(&self.fence, self.value).ok()?;
            self.ctx.Flush();
        }
        let (keep, fence) = (tex.clone(), self.handle.clone());
        Some(Arc::new(Surface { id: tex.id, size, texture: tex.handle.0 as isize, fence: fence.0 .0 as isize, value: self.value, pixels: Box::new(move || read_back(&keep, &fence)) }))
    }

    fn texture(&self, size: (u32, u32)) -> Option<Tex> {
        let d = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
        };
        // SAFETY: a fully initialised descriptor on a live device.
        unsafe {
            let mut tex = None;
            self.dev.CreateTexture2D(&d, None, Some(&mut tex)).ok()?;
            let tex = tex?;
            let handle = tex.cast::<IDXGIResource1>().ok()?.CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null()).ok()?;
            Some(Tex { tex, dev: self.dev.clone(), handle, size, id: NEXT_ID.fetch_add(1, Relaxed) })
        }
    }
}

impl Decoder {
    /// The decoded frame converted into a texture shared with the renderer; None: not a GPU
    /// frame, or this driver or adapter cannot share.
    pub(super) fn share(&mut self, s: &IMFSample) -> Option<Arc<Surface>> {
        // SAFETY: a hardware sample's buffer is a D3D11 texture and a subresource index.
        let (tex, sub, dev, input) = unsafe {
            let dx = s.GetBufferByIndex(0).ok()?.cast::<IMFDXGIBuffer>().ok()?;
            let mut raw = std::ptr::null_mut();
            dx.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
            let tex = ID3D11Texture2D::from_raw(raw);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            let dev = tex.GetDevice().ok()?;
            (tex, dx.GetSubresourceIndex().ok()?, dev, (desc.Width, desc.Height))
        };
        // The source reader's frames are BGRA already, the MSE decoder's are NV12.
        let rgb = !matches!(self.video.as_ref()?.kind, TrackKind::Mse(_));
        if let Some(TrackKind::Mse(m)) = self.video.as_ref().map(|t| &t.kind)
            && m.size_of(s) != (self.w, self.h)
        {
            (self.w, self.h) = m.size_of(s);
            let mut sh = self.sh.lock().unwrap();
            (sh.w, sh.h) = (self.w, self.h);
        }
        let video = (self.w, self.h);
        let want = self.sh.lock().unwrap().want;
        let out = super::super::mft::fit_within(video, want);
        if video::adapter() == 0 {
            return None;
        }
        if self.producer.as_ref().is_none_or(|p| p.device() != &dev) {
            self.producer = Producer::new(&dev);
        }
        let producer = self.producer.as_mut()?;
        if self.vp.as_ref().is_none_or(|v| !v.fits(input, video, out)) {
            self.vp = super::super::vp::Vp::new(&dev, input, video, out, rgb);
        }
        producer.frame(self.vp.as_mut()?, &tex, sub)
    }

    /// Before the GPU device is released (suspend): the shown frame as pixels.
    pub(super) fn unshare(&mut self) {
        let Some((_, shown @ Picture::Surface(_), _)) = self.frames.latest() else { return };
        let Some(img) = shown.pixels() else { return };
        self.frames.publish(Picture::Pixels(img.clone()), 0.0);
        let mut sh = self.sh.lock().unwrap();
        sh.frame = Some(img);
        sh.serial += 1;
    }
}

fn luid(high: i32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

/// A known colour through the whole path: video processor, shared texture, fence, D3D12 import.
/// None: no D3D12 adapter here (nothing is shared then).
pub fn selfcheck() -> Option<Result<(), String>> {
    use crate::render::video_share;
    use vello::wgpu;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { display: None, backends: wgpu::Backends::DX12, flags: Default::default(), memory_budget_thresholds: Default::default(), backend_options: Default::default() });
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).ok()?;
    let before = video::adapter();
    video_share::announce(&device);
    let r = (|| {
        // The decoder's device, made on the announced adapter.
        let dev = super::new_device().ok_or("no D3D11 device")?.1;
        let (w, h) = (64u32, 32u32);
        let px: Vec<u8> = [40u8, 120, 200, 255].repeat((w * h) as usize);
        let d = D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, CPUAccessFlags: 0, MiscFlags: 0 };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr().cast(), SysMemPitch: w * 4, SysMemSlicePitch: 0 };
        let mut src = None;
        // SAFETY: `data` points at h rows of w * 4 bytes.
        unsafe { dev.CreateTexture2D(&d, Some(&data), Some(&mut src)) }.map_err(|e| e.to_string())?;
        let mut vp = super::super::vp::Vp::new(&dev, (w, h), (w, h), (w / 2, h / 2), true).ok_or("no video processor")?;
        let mut producer = Producer::new(&dev).ok_or("cannot share from this device")?;
        let s = producer.frame(&mut vp, &src.ok_or("no texture")?, 0).ok_or("no shared frame")?;
        let near = |p: &[u8]| p.iter().zip([40u8, 120, 200, 255]).all(|(a, b)| a.abs_diff(b) <= 2);
        let cpu = (s.pixels)().ok_or("no readback")?;
        if !near(&cpu.data.data()[..4]) {
            return Err(format!("readback {:?}", &cpu.data.data()[..4]));
        }
        let (tex, fence) = video_share::open_as(&device, &s, wgpu::TextureUsages::COPY_SRC, wgpu::TextureUses::COPY_SRC).ok_or("D3D12 cannot open it")?;
        video_share::wait(&queue, &fence, &s);
        let buf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 256 * (h / 2) as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let mut enc = device.create_command_encoder(&Default::default());
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None };
        enc.copy_texture_to_buffer(tex.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buf, layout }, tex.size());
        queue.submit([enc.finish()]);
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        let got = buf.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        if near(&got[..4]) { Ok(()) } else { Err(format!("D3D12 sees {:?}", &got[..4])) }
    })();
    video::set_adapter(before);
    Some(r)
}

/// The CPU copy, for consumers that are not the compositor.
fn read_back(t: &Tex, _fence: &Fence) -> Option<ImageData> {
    let (w, h) = (t.size.0 as usize, t.size.1 as usize);
    // SAFETY: the context is multithread protected; the mapped staging texture has `h` rows of
    // RowPitch >= w * 4 bytes.
    unsafe {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        t.tex.GetDesc(&mut d);
        (d.Usage, d.BindFlags, d.CPUAccessFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, 0);
        let mut staging = None;
        t.dev.CreateTexture2D(&d, None, Some(&mut staging)).ok()?;
        let staging = staging?;
        let ctx = t.dev.GetImmediateContext().ok()?;
        ctx.CopyResource(&staging, &t.tex);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).ok()?;
        let mut px = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            px.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w * 4));
        }
        ctx.Unmap(&staging, 0);
        Some(ImageData { data: Blob::from(px), format: ImageFormat::Bgra8, alpha_type: ImageAlphaType::Alpha, width: w as u32, height: h as u32 })
    }
}
