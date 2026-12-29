//! Readback and upload of buffer and texture contents: freeze (read_all), revive
//! (upload_texture) and canvas present (read_texture_rgba).

use super::desc;
use super::table::{Dev, Obj, Table};
use vello::wgpu;

/// Most a tab saves at freeze; beyond it contents are lost (ponytail: a fixed cap; budget it
/// against the snapshot size per tab when pages hit it).
const SAVE_CAP: u64 = 256 << 20;

/// (bytes per texel, rows padded to 256) of an uncompressed format.
fn texel(t: &wgpu::Texture) -> Option<u32> {
    desc::saveable(t.format(), t.sample_count()).then(|| t.format().block_copy_size(None)).flatten()
}

/// Copies of every saved mip: (mip, size, padded bytes per row, staging buffer).
fn copy_texture(d: &Dev, enc: &mut wgpu::CommandEncoder, t: &wgpu::Texture) -> Vec<(u32, wgpu::Extent3d, u32, wgpu::Buffer)> {
    let Some(bpp) = texel(t) else { return Vec::new() };
    let mut out = Vec::new();
    for mip in 0..t.mip_level_count() {
        let mut size = t.size().mip_level_size(mip, t.dimension());
        if t.dimension() != wgpu::TextureDimension::D3 {
            size.depth_or_array_layers = t.depth_or_array_layers();
        }
        let row = (size.width * bpp).div_ceil(256) * 256;
        let buf = d.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (row * size.height * size.depth_or_array_layers) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: t, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(size.height) } },
            size,
        );
        out.push((mip, size, row, buf));
    }
    out
}

pub(super) fn unpad(bpp: u32, size: wgpu::Extent3d, row: u32, data: &[u8], out: &mut Vec<u8>) {
    let w = (size.width * bpp) as usize;
    for r in 0..(size.height * size.depth_or_array_layers) as usize {
        out.extend_from_slice(&data[r * row as usize..r * row as usize + w]);
    }
}

/// Map every buffer for reading and wait. False if mapping failed.
pub(super) fn map_all(d: &Dev, bufs: &[&wgpu::Buffer]) -> bool {
    let ok = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for b in bufs {
        let ok = ok.clone();
        b.map_async(wgpu::MapMode::Read, .., move |r| {
            if r.is_ok() {
                ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }
    let _ = d.device.poll(wgpu::PollType::wait_indefinitely());
    ok.load(std::sync::atomic::Ordering::Relaxed) == bufs.len()
}

/// Freeze: the contents of every live buffer and saveable texture, by id.
pub(super) fn read_all(t: &Table) -> Vec<(u32, Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut budget = SAVE_CAP;
    for (&dev, d) in t.devs() {
        let mut enc = d.device.create_command_encoder(&Default::default());
        let mut bufs: Vec<(u32, wgpu::Buffer, u64)> = Vec::new(); // (id, staging, size)
        let mut direct: Vec<(u32, &wgpu::Buffer)> = Vec::new(); // MAP_READ buffers
        let mut texs: Vec<(u32, u32, Vec<(u32, wgpu::Extent3d, u32, wgpu::Buffer)>)> = Vec::new();
        for (&id, (odev, o)) in &t.objs {
            if *odev != dev || t.is_dead(id) {
                continue;
            }
            match o {
                Obj::Buffer { b, mapped: Some((off, size)), .. } => {
                    // Mapped by the page: what the mapping holds now (the page writes back at unmap).
                    let mut data = vec![0u8; b.size() as usize];
                    if *size > 0 {
                        if let Ok(v) = b.get_mapped_range(*off..off + size) {
                            data[*off as usize..(off + size) as usize].copy_from_slice(&v);
                        }
                    }
                    out.push((id, data, true));
                }
                Obj::Buffer { b, usage, .. } if b.size() > 0 && b.size() <= budget => {
                    budget -= b.size();
                    if usage & 1 != 0 {
                        direct.push((id, b));
                    } else {
                        let s = d.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: b.size().div_ceil(4) * 4, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                        enc.copy_buffer_to_buffer(b, 0, &s, 0, b.size() & !3);
                        bufs.push((id, s, b.size()));
                    }
                }
                Obj::Texture { t: tex, canvas: false, .. } => {
                    let bytes = texel(tex).map_or(0, |bpp| (tex.width() * tex.height() * tex.depth_or_array_layers() * bpp) as u64 * 4 / 3);
                    if bytes > 0 && bytes <= budget {
                        budget -= bytes;
                        texs.push((id, texel(tex).unwrap_or(4), copy_texture(d, &mut enc, tex)));
                    }
                }
                _ => {}
            }
        }
        d.queue.submit([enc.finish()]);
        let mut all: Vec<&wgpu::Buffer> = bufs.iter().map(|b| &b.1).chain(direct.iter().map(|b| b.1)).collect();
        all.extend(texs.iter().flat_map(|t| t.2.iter().map(|m| &m.3)));
        if !map_all(d, &all) {
            let errs: Vec<String> = d.drain_errors().into_iter().map(|e| e.1).collect();
            log::warn!(target: "gpu", "freeze readback failed on device {dev}; contents not saved: {errs:?}");
            continue;
        }
        for (id, s, size) in &bufs {
            if let Ok(v) = s.get_mapped_range(..) {
                out.push((*id, v[..*size as usize & !3].to_vec(), false));
            }
        }
        for (id, b) in &direct {
            if let Ok(v) = b.get_mapped_range(..) {
                out.push((*id, v.to_vec(), false));
            }
            b.unmap();
        }
        for (id, bpp, mips) in &texs {
            let mut data = Vec::new();
            for (_, size, row, s) in mips {
                if let Ok(v) = s.get_mapped_range(..) {
                    unpad(*bpp, *size, *row, &v, &mut data);
                }
            }
            out.push((*id, data, false));
        }
    }
    out
}

/// Revive: upload a texture's saved mips (the layout read_all produced).
pub(super) fn upload_texture(d: &Dev, t: &wgpu::Texture, data: &[u8]) {
    let Some(bpp) = texel(t) else { return };
    let mut at = 0usize;
    for mip in 0..t.mip_level_count() {
        let mut size = t.size().mip_level_size(mip, t.dimension());
        if t.dimension() != wgpu::TextureDimension::D3 {
            size.depth_or_array_layers = t.depth_or_array_layers();
        }
        let len = (size.width * bpp * size.height * size.depth_or_array_layers) as usize;
        if at + len > data.len() {
            return;
        }
        d.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: t, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &data[at..at + len],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.width * bpp), rows_per_image: Some(size.height) },
            size,
        );
        at += len;
    }
}

/// Present: mip 0 of an 8-bit RGBA/BGRA texture as RGBA (alpha untouched).
pub(super) fn read_texture_rgba(d: &Dev, t: &wgpu::Texture) -> Option<Vec<u8>> {
    let bgra = match t.format() {
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => false,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => true,
        _ => return None,
    };
    let (w, h) = (t.width(), t.height());
    let row = (w * 4).div_ceil(256) * 256;
    let buf = d.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (row * h) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    let mut enc = d.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        t.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    d.queue.submit([enc.finish()]);
    if !map_all(d, &[&buf]) {
        return None;
    }
    let v = buf.get_mapped_range(..).ok()?;
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    unpad(4, wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 }, row, &v, &mut px);
    if bgra {
        px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    }
    Some(px)
}

/// Every saved mip of a texture (the layout `upload_texture` reads), waited for.
pub(super) fn read_texture_all(d: &Dev, t: &wgpu::Texture) -> Option<Vec<u8>> {
    let bpp = texel(t)?;
    let mut enc = d.device.create_command_encoder(&Default::default());
    let mips = copy_texture(d, &mut enc, t);
    d.queue.submit([enc.finish()]);
    if !map_all(d, &mips.iter().map(|m| &m.3).collect::<Vec<_>>()) {
        return None;
    }
    let mut data = Vec::new();
    for (_, size, row, s) in &mips {
        unpad(bpp, *size, *row, &s.get_mapped_range(..).ok()?, &mut data);
    }
    Some(data)
}

/// A region of one mip and layer, tightly packed: (bytes, bytes per texel).
pub(super) fn read_region(d: &Dev, t: &wgpu::Texture, mip: u32, layer: u32, x: u32, y: u32, w: u32, h: u32, aspect: wgpu::TextureAspect) -> Option<(Vec<u8>, u32)> {
    let bpp = t.format().block_copy_size(Some(aspect)).or_else(|| t.format().block_copy_size(None))?;
    if w == 0 || h == 0 {
        return Some((Vec::new(), bpp));
    }
    let row = (w * bpp).div_ceil(256) * 256;
    let buf = d.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (row * h) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    let mut enc = d.device.create_command_encoder(&Default::default());
    let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: t, mip_level: mip, origin: wgpu::Origin3d { x, y, z: layer }, aspect },
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
        size,
    );
    d.queue.submit([enc.finish()]);
    if !map_all(d, &[&buf]) {
        return None;
    }
    let mut out = Vec::with_capacity((w * h * bpp) as usize);
    unpad(bpp, size, row, &buf.get_mapped_range(..).ok()?, &mut out);
    Some((out, bpp))
}
