//! The renderer's side of zero-copy video (media/share.rs): the decoder's shared textures and
//! fence opened on wgpu's D3D12 device. Other backends never say which adapter they are on, so
//! players keep sending pixels.

use super::video::{self, Surface};
use vello::wgpu;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, ID3D12Resource};
use wgpu::hal::api::Dx12;

/// Tell the players which adapter the renderer is on (0: it cannot open their textures).
pub(crate) fn announce(device: &wgpu::Device) {
    // SAFETY: a query on the live device.
    let luid = unsafe { device.as_hal::<Dx12>() }.map_or(0, |d| {
        let l = unsafe { d.raw_device().GetAdapterLuid() };
        (l.HighPart as u64) << 32 | l.LowPart as u64
    });
    video::set_adapter(luid);
}

/// The surface's texture and fence on this device.
pub(crate) fn open(device: &wgpu::Device, s: &Surface) -> Option<(wgpu::Texture, ID3D12Fence)> {
    open_as(device, s, wgpu::TextureUsages::TEXTURE_BINDING, wgpu::TextureUses::RESOURCE)
}

/// `open` for another use than sampling (the selftest copies the texture out).
pub(crate) fn open_as(device: &wgpu::Device, s: &Surface, usage: wgpu::TextureUsages, state: wgpu::TextureUses) -> Option<(wgpu::Texture, ID3D12Fence)> {
    // SAFETY: the handles are alive while `s` is; the descriptor describes the texture the
    // producer made (BGRA8, one mip), which is in the COMMON state and initialised.
    unsafe {
        let hal = device.as_hal::<Dx12>()?;
        let (mut res, mut fence): (Option<ID3D12Resource>, Option<ID3D12Fence>) = (None, None);
        hal.raw_device().OpenSharedHandle(HANDLE(s.texture as *mut _), &mut res).ok()?;
        hal.raw_device().OpenSharedHandle(HANDLE(s.fence as *mut _), &mut fence).ok()?;
        let size = wgpu::Extent3d { width: s.size.0, height: s.size.1, depth_or_array_layers: 1 };
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let raw = wgpu::hal::dx12::Device::texture_from_raw(res?, format, wgpu::TextureDimension::D2, size, 1, 1);
        let desc = wgpu::TextureDescriptor { label: Some("sarko video shared"), size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage, view_formats: &[] };
        // Declared as already in its read state: no barrier is recorded, D3D12 promotes it from
        // COMMON and lets it decay, as the D3D11 writer needs.
        Some((device.create_texture_from_hal::<Dx12>(raw, &desc, state), fence?))
    }
}

/// The next submission waits (on the GPU) until the decoder finished writing `s`.
pub(crate) fn wait(queue: &wgpu::Queue, fence: &ID3D12Fence, s: &Surface) {
    // SAFETY: adding a wait to the live queue.
    if let Some(q) = unsafe { queue.as_hal::<Dx12>() } {
        q.add_wait_fence(fence.clone(), s.value);
    }
}
