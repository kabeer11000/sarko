//! GL texture/renderbuffer formats -> wgpu formats, and pixel conversion of uploads
//! (texImage*/texSubImage*: format/type/unpack state -> tightly packed wgpu texels) and of
//! readPixels results.

use std::borrow::Cow;
use super::k::*;
use vello::wgpu::TextureFormat as T;

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Float,
    Int,
    Uint,
    Depth,
    DepthStencil,
}

/// A sized internal format.
#[derive(Clone, Copy, Debug)]
pub struct Fmt {
    pub internal: u32,
    pub wgpu: T,
    pub kind: Kind,
    pub renderable: bool,
    pub filterable: bool,
    /// Components the GL format has (3 for RGB formats stored as RGBA).
    pub comps: u32,
}

/// The sized internal format for texImage's (internalformat, format, type); WebGL 1's unsized
/// formats included.
pub fn sized(internal: u32, format: u32, ty: u32) -> Option<u32> {
    Some(match (internal, ty) {
        (RGBA, UNSIGNED_BYTE) | (RGBA, UNSIGNED_SHORT_4_4_4_4) | (RGBA, UNSIGNED_SHORT_5_5_5_1) => RGBA8,
        (RGB, UNSIGNED_BYTE) | (RGB, UNSIGNED_SHORT_5_6_5) => RGB8,
        (RGBA, FLOAT) => RGBA32F,
        (RGB, FLOAT) => RGB32F,
        (RGBA, HALF_FLOAT) | (RGBA, HALF_FLOAT_OES) => RGBA16F,
        (RGB, HALF_FLOAT) | (RGB, HALF_FLOAT_OES) => RGB16F,
        (LUMINANCE | ALPHA | LUMINANCE_ALPHA, _) => internal,
        (DEPTH_COMPONENT, UNSIGNED_SHORT) => DEPTH_COMPONENT16,
        (DEPTH_COMPONENT, UNSIGNED_INT) => DEPTH_COMPONENT24,
        (DEPTH_STENCIL, UNSIGNED_INT_24_8) => DEPTH24_STENCIL8,
        (SRGB_EXT, UNSIGNED_BYTE) => SRGB8,
        (SRGB_ALPHA_EXT, UNSIGNED_BYTE) => SRGB8_ALPHA8,
        _ if internal == format => return None, // unsized with an unsupported type
        _ => internal,
    })
}

pub fn fmt(internal: u32) -> Option<Fmt> {
    use Kind::*;
    let f = |wgpu, kind, renderable, filterable, comps| Some(Fmt { internal, wgpu, kind, renderable, filterable, comps });
    match internal {
        RGBA8 | RGB5_A1 | RGBA4 => f(T::Rgba8Unorm, Float, true, true, 4),
        RGB8 | RGB565 => f(T::Rgba8Unorm, Float, true, true, 3),
        LUMINANCE | ALPHA | LUMINANCE_ALPHA => f(T::Rgba8Unorm, Float, false, true, 4),
        SRGB8_ALPHA8 => f(T::Rgba8UnormSrgb, Float, true, true, 4),
        SRGB8 => f(T::Rgba8UnormSrgb, Float, false, true, 3),
        RGBA8_SNORM => f(T::Rgba8Snorm, Float, false, true, 4),
        R8 => f(T::R8Unorm, Float, true, true, 1),
        RG8 => f(T::Rg8Unorm, Float, true, true, 2),
        R8_SNORM => f(T::R8Snorm, Float, false, true, 1),
        RG8_SNORM => f(T::Rg8Snorm, Float, false, true, 2),
        R16F => f(T::R16Float, Float, true, true, 1),
        RG16F => f(T::Rg16Float, Float, true, true, 2),
        RGBA16F => f(T::Rgba16Float, Float, true, true, 4),
        RGB16F => f(T::Rgba16Float, Float, false, true, 3),
        R32F => f(T::R32Float, Float, true, false, 1),
        RG32F => f(T::Rg32Float, Float, true, false, 2),
        RGBA32F => f(T::Rgba32Float, Float, true, false, 4),
        RGB32F => f(T::Rgba32Float, Float, false, false, 3),
        R11F_G11F_B10F => f(T::Rg11b10Ufloat, Float, false, true, 3),
        RGB9_E5 => f(T::Rgb9e5Ufloat, Float, false, true, 3),
        RGB10_A2 => f(T::Rgb10a2Unorm, Float, true, true, 4),
        RGB10_A2UI => f(T::Rgb10a2Uint, Uint, true, false, 4),
        R8UI => f(T::R8Uint, Uint, true, false, 1),
        R8I => f(T::R8Sint, Int, true, false, 1),
        R16UI => f(T::R16Uint, Uint, true, false, 1),
        R16I => f(T::R16Sint, Int, true, false, 1),
        R32UI => f(T::R32Uint, Uint, true, false, 1),
        R32I => f(T::R32Sint, Int, true, false, 1),
        RG8UI => f(T::Rg8Uint, Uint, true, false, 2),
        RG8I => f(T::Rg8Sint, Int, true, false, 2),
        RG16UI => f(T::Rg16Uint, Uint, true, false, 2),
        RG16I => f(T::Rg16Sint, Int, true, false, 2),
        RG32UI => f(T::Rg32Uint, Uint, true, false, 2),
        RG32I => f(T::Rg32Sint, Int, true, false, 2),
        RGBA8UI => f(T::Rgba8Uint, Uint, true, false, 4),
        RGBA8I => f(T::Rgba8Sint, Int, true, false, 4),
        RGBA16UI => f(T::Rgba16Uint, Uint, true, false, 4),
        RGBA16I => f(T::Rgba16Sint, Int, true, false, 4),
        RGBA32UI => f(T::Rgba32Uint, Uint, true, false, 4),
        RGBA32I => f(T::Rgba32Sint, Int, true, false, 4),
        DEPTH_COMPONENT16 => f(T::Depth16Unorm, Depth, true, false, 1),
        DEPTH_COMPONENT24 | DEPTH_COMPONENT32F => f(T::Depth32Float, Depth, true, false, 1),
        DEPTH24_STENCIL8 | DEPTH32F_STENCIL8 => f(T::Depth24PlusStencil8, DepthStencil, true, false, 2),
        STENCIL_INDEX8 => f(T::Stencil8, DepthStencil, true, false, 1),
        _ => None,
    }
}

/// Whether OES_texture_float_linear (once script asked for it) makes `internal` filterable.
pub fn float_linear(c: &super::Ctx, internal: u32) -> bool {
    matches!(internal, R32F | RG32F | RGBA32F | RGB32F) && c.extensions.iter().any(|e| e == "OES_texture_float_linear")
}

/// Bytes per pixel of client data in (format, type).
pub fn pixel_bytes(format: u32, ty: u32) -> Option<u32> {
    let comps = match format {
        RED | RED_INTEGER | ALPHA | LUMINANCE | DEPTH_COMPONENT => 1,
        RG | RG_INTEGER | LUMINANCE_ALPHA | DEPTH_STENCIL => 2,
        RGB | RGB_INTEGER | SRGB_EXT => 3,
        RGBA | RGBA_INTEGER | SRGB_ALPHA_EXT => 4,
        _ => return None,
    };
    Some(match ty {
        UNSIGNED_BYTE | BYTE => comps,
        UNSIGNED_SHORT | SHORT | HALF_FLOAT | HALF_FLOAT_OES => 2 * comps,
        UNSIGNED_INT | INT | FLOAT => 4 * comps,
        UNSIGNED_SHORT_5_6_5 | UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1 => 2,
        UNSIGNED_INT_2_10_10_10_REV | UNSIGNED_INT_10F_11F_11F_REV | UNSIGNED_INT_5_9_9_9_REV | UNSIGNED_INT_24_8 => 4,
        FLOAT_32_UNSIGNED_INT_24_8_REV => 8,
        _ => return None,
    })
}

/// Unpack state (pixelStorei) that shapes client data.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Unpack {
    pub alignment: u32,
    pub row_length: u32,
    pub image_height: u32,
    pub skip_pixels: u32,
    pub skip_rows: u32,
    pub skip_images: u32,
    pub flip_y: bool,
    pub premultiply: bool,
}

impl Default for Unpack {
    fn default() -> Self {
        Unpack { alignment: 4, row_length: 0, image_height: 0, skip_pixels: 0, skip_rows: 0, skip_images: 0, flip_y: false, premultiply: false }
    }
}

/// Bytes of client data a (w, h, d) image needs, per the unpack state.
pub fn client_size(u: &Unpack, bpp: u32, w: u32, h: u32, d: u32) -> u64 {
    if w == 0 || h == 0 || d == 0 {
        return 0;
    }
    let row = row_stride(u, bpp, w) as u64;
    let rows = if u.image_height > 0 { u.image_height } else { h } as u64;
    let last_row = (u.skip_pixels as u64 + w as u64) * bpp as u64;
    (u.skip_images as u64 + d as u64 - 1) * rows * row + (u.skip_rows as u64 + h as u64 - 1) * row + last_row
}

pub fn row_stride(u: &Unpack, bpp: u32, w: u32) -> u32 {
    let len = if u.row_length > 0 { u.row_length } else { w } * bpp;
    len.div_ceil(u.alignment.max(1)) * u.alignment.max(1)
}

/// Rows y..y+h of images z..z+d of a client image, as an image of its own: the client bytes at
/// start..start+len under the same unpack state.
pub struct Band {
    pub y: u32,
    pub z: u32,
    pub h: u32,
    pub d: u32,
    pub start: usize,
    pub len: usize,
}

/// A (w, h, d) client image in bands of about `max` bytes. Empty: it has to go whole.
pub fn bands(u: &Unpack, bpp: u32, w: u32, h: u32, d: u32, max: usize) -> Vec<Band> {
    let row = row_stride(u, bpp, w) as usize;
    if w == 0 || h == 0 || u.skip_images > 0 {
        return Vec::new();
    }
    let rows = if u.image_height > 0 { u.image_height } else { h } as usize;
    let (bh, bd) = match max / (rows * row) {
        0 => (((max / row).max(1) as u32).min(h), 1),
        n => (h, n as u32),
    };
    let mut v = Vec::new();
    for z in (0..d).step_by(bd as usize) {
        for y in (0..h).step_by(bh as usize) {
            let (h1, d1) = (bh.min(h - y), bd.min(d - z));
            let from = if u.flip_y { h - y - h1 } else { y };
            v.push(Band { y, z, h: h1, d: d1, start: (z as usize * rows + from as usize) * row, len: client_size(u, bpp, w, h1, d1) as usize });
        }
    }
    v
}

fn half(v: f32) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
    let m = b & 0x7f_ffff;
    if e >= 31 {
        sign | 0x7c00 | if (b & 0x7fff_ffff) > 0x7f80_0000 { 0x200 } else { 0 }
    } else if e <= 0 {
        sign
    } else {
        sign | ((e as u16) << 10) | (m >> 13) as u16
    }
}

/// One client pixel (bytes) -> one wgpu texel appended to `out`.
fn texel(f: &Fmt, format: u32, ty: u32, p: &[u8], out: &mut Vec<u8>) {
    let u16le = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
    match (f.internal, format, ty) {
        (LUMINANCE, _, UNSIGNED_BYTE) => out.extend_from_slice(&[p[0], p[0], p[0], 255]),
        (ALPHA, _, UNSIGNED_BYTE) => out.extend_from_slice(&[0, 0, 0, p[0]]),
        (LUMINANCE_ALPHA, _, UNSIGNED_BYTE) => out.extend_from_slice(&[p[0], p[0], p[0], p[1]]),
        (_, _, UNSIGNED_SHORT_5_6_5) => {
            let v = u16le(0);
            let c = |x: u16, bits: u32| ((x as u32 * 255 + ((1 << bits) - 1) / 2) / ((1 << bits) - 1)) as u8;
            out.extend_from_slice(&[c(v >> 11, 5), c((v >> 5) & 63, 6), c(v & 31, 5), 255]);
        }
        (_, _, UNSIGNED_SHORT_4_4_4_4) => {
            let v = u16le(0);
            out.extend_from_slice(&[((v >> 12) as u8) * 17, ((v >> 8) as u8 & 15) * 17, ((v >> 4) as u8 & 15) * 17, (v as u8 & 15) * 17]);
        }
        (_, _, UNSIGNED_SHORT_5_5_5_1) => {
            let v = u16le(0);
            let c = |x: u16| ((x as u32 * 255 + 15) / 31) as u8;
            out.extend_from_slice(&[c(v >> 11), c((v >> 6) & 31), c((v >> 1) & 31), if v & 1 != 0 { 255 } else { 0 }]);
        }
        _ => {
            out.extend_from_slice(p);
            // RGB data stored as RGBA: a 1 alpha in the texel's own encoding.
            if f.comps == 3 && format != RGBA {
                match f.wgpu {
                    T::Rgba8Unorm | T::Rgba8UnormSrgb => out.push(255),
                    T::Rgba16Float => out.extend_from_slice(&half(1.0).to_le_bytes()),
                    T::Rgba32Float => out.extend_from_slice(&1f32.to_le_bytes()),
                    _ => {}
                }
            }
        }
    }
}

/// Client pixels -> tightly packed wgpu texels for a (w, h, d) region, honouring the unpack
/// state (alignment, row length, skips, flipY, premultiplyAlpha). `data` must hold
/// `client_size` bytes. None: a combination not converted here.
pub fn convert<'a>(f: &Fmt, format: u32, ty: u32, u: &Unpack, w: u32, h: u32, d: u32, data: &'a [u8]) -> Option<Cow<'a, [u8]>> {
    let bpp = pixel_bytes(format, ty)? as usize;
    let row = row_stride(u, bpp as u32, w) as usize;
    let rows = if u.image_height > 0 { u.image_height } else { h } as usize;
    let tb = f.wgpu.block_copy_size(None)? as usize;
    // Same layout as the texture and no per-pixel work: copy rows.
    let plain = bpp == tb && !(f.comps == 3 && format != RGBA) && !matches!(f.internal, LUMINANCE | ALPHA | LUMINANCE_ALPHA) && !matches!(ty, UNSIGNED_SHORT_5_6_5 | UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1);
    if f.internal == DEPTH_COMPONENT24 && ty == UNSIGNED_INT {
        // Depth32Float holds it: normalise.
        let mut out = Vec::with_capacity(w as usize * h as usize * d as usize * 4);
        for z in 0..d as usize {
            for y in 0..h as usize {
                let sy = if u.flip_y { h as usize - 1 - y } else { y };
                let at = (u.skip_images as usize + z) * rows * row + (u.skip_rows as usize + sy) * row + u.skip_pixels as usize * bpp;
                for x in 0..w as usize {
                    let p = &data[at + x * 4..at + x * 4 + 4];
                    out.extend_from_slice(&((u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as f64 / u32::MAX as f64) as f32).to_le_bytes());
                }
            }
        }
        return Some(out.into());
    }
    let premultiply_ = u.premultiply && matches!(f.wgpu, T::Rgba8Unorm | T::Rgba8UnormSrgb);
    let len = w as usize * h as usize * d as usize * tb;
    if plain && !u.flip_y && !premultiply_ && row == w as usize * bpp && rows == h as usize {
        let at = u.skip_images as usize * rows * row + u.skip_rows as usize * row + u.skip_pixels as usize * bpp;
        return data.get(at..at + len).map(Cow::Borrowed);
    }
    let mut out = Vec::with_capacity(len);
    for z in 0..d as usize {
        for y in 0..h as usize {
            let sy = if u.flip_y { h as usize - 1 - y } else { y };
            let at = (u.skip_images as usize + z) * rows * row + (u.skip_rows as usize + sy) * row + u.skip_pixels as usize * bpp;
            let src = data.get(at..at + w as usize * bpp)?;
            if plain {
                out.extend_from_slice(src);
            } else {
                for p in src.chunks_exact(bpp) {
                    texel(f, format, ty, p, &mut out);
                }
            }
        }
    }
    if premultiply_ {
        premultiply(&mut out);
    }
    Some(out.into())
}

pub fn premultiply(px: &mut [u8]) {
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a == 255 {
            continue;
        }
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
}

/// Straight RGBA8 from a DOM source (img, canvas, ImageData) -> client data in (format, type)
/// (the texImage2D(..., source) overloads: the browser converts to the requested type).
pub fn from_rgba(rgba: &[u8], format: u32, ty: u32) -> Option<Cow<'_, [u8]>> {
    if matches!((format, ty), (RGBA | RGBA_INTEGER | SRGB_ALPHA_EXT, UNSIGNED_BYTE)) {
        return Some(rgba[..rgba.len() / 4 * 4].into());
    }
    let mut out = Vec::new();
    for p in rgba.chunks_exact(4) {
        let f = |c: u8| c as f32 / 255.0;
        match (format, ty) {
            (RGB | RGB_INTEGER | SRGB_EXT, UNSIGNED_BYTE) => out.extend_from_slice(&p[..3]),
            (RG | RG_INTEGER, UNSIGNED_BYTE) => out.extend_from_slice(&p[..2]),
            (RED | RED_INTEGER | LUMINANCE, UNSIGNED_BYTE) => out.push(p[0]),
            (ALPHA, UNSIGNED_BYTE) => out.push(p[3]),
            (LUMINANCE_ALPHA, UNSIGNED_BYTE) => out.extend_from_slice(&[p[0], p[3]]),
            (RGBA, FLOAT) => p.iter().for_each(|&c| out.extend_from_slice(&f(c).to_le_bytes())),
            (RGB, FLOAT) => p[..3].iter().for_each(|&c| out.extend_from_slice(&f(c).to_le_bytes())),
            (RG, FLOAT) => p[..2].iter().for_each(|&c| out.extend_from_slice(&f(c).to_le_bytes())),
            (RED | LUMINANCE, FLOAT) => out.extend_from_slice(&f(p[0]).to_le_bytes()),
            (RGBA, HALF_FLOAT | HALF_FLOAT_OES) => p.iter().for_each(|&c| out.extend_from_slice(&half(f(c)).to_le_bytes())),
            (RGB, HALF_FLOAT | HALF_FLOAT_OES) => p[..3].iter().for_each(|&c| out.extend_from_slice(&half(f(c)).to_le_bytes())),
            (RG, HALF_FLOAT | HALF_FLOAT_OES) => p[..2].iter().for_each(|&c| out.extend_from_slice(&half(f(c)).to_le_bytes())),
            (RED | LUMINANCE, HALF_FLOAT | HALF_FLOAT_OES) => out.extend_from_slice(&half(f(p[0])).to_le_bytes()),
            (RGB, UNSIGNED_SHORT_5_6_5) => out.extend_from_slice(&(((p[0] as u16 >> 3) << 11) | ((p[1] as u16 >> 2) << 5) | (p[2] as u16 >> 3)).to_le_bytes()),
            (RGBA, UNSIGNED_SHORT_4_4_4_4) => out.extend_from_slice(&(((p[0] as u16 >> 4) << 12) | ((p[1] as u16 >> 4) << 8) | ((p[2] as u16 >> 4) << 4) | (p[3] as u16 >> 4)).to_le_bytes()),
            (RGBA, UNSIGNED_SHORT_5_5_5_1) => out.extend_from_slice(&(((p[0] as u16 >> 3) << 11) | ((p[1] as u16 >> 3) << 6) | ((p[2] as u16 >> 3) << 1) | (p[3] as u16 >> 7)).to_le_bytes()),
            _ => return None,
        }
    }
    Some(out.into())
}

/// An image converted in bands is the image converted whole, whatever the unpack state.
#[test]
fn bands_are_the_whole() {
    let (w, h, d) = (5u32, 7u32, 3u32);
    let f = fmt(sized(RGBA, RGBA, UNSIGNED_BYTE).unwrap()).unwrap();
    let base = Unpack::default();
    for u in [base, Unpack { flip_y: true, ..base }, Unpack { row_length: 6, skip_pixels: 1, skip_rows: 2, image_height: 9, alignment: 8, ..base }] {
        let data: Vec<u8> = (0..client_size(&u, 4, w, h, d)).map(|i| (i * 7 % 251) as u8).collect();
        let whole = convert(&f, RGBA, UNSIGNED_BYTE, &u, w, h, d, &data).unwrap();
        let layer = (w * h * 4) as usize;
        for max in [1, 50, 200, 400, 1 << 20] {
            let mut got = vec![0u8; whole.len()];
            for b in bands(&u, 4, w, h, d, max) {
                let part = convert(&f, RGBA, UNSIGNED_BYTE, &u, w, b.h, b.d, &data[b.start..b.start + b.len]).unwrap();
                let at = b.z as usize * layer + (b.y * w * 4) as usize;
                got[at..at + part.len()].copy_from_slice(&part);
            }
            assert!(got == whole.as_ref(), "{u:?} max {max}");
        }
    }
}