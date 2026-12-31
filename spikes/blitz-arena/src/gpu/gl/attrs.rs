//! Vertex attributes as wgpu vertex buffers. Layouts WebGPU has too are bound as they are
//! (`native`); the rest (8/16-bit integers read as floats, odd strides, packed and unaligned
//! data, divisors above 1) are converted from the buffer's CPU shadow into a tight 32-bit copy
//! (`converted`), kept until the buffer's contents change.

use super::k::*;
use super::out::GlOut;
use super::{Attr, Ctx};
use vello::wgpu;

pub fn attr_bytes(ty: u32) -> u32 {
    match ty {
        BYTE | UNSIGNED_BYTE => 1,
        SHORT | UNSIGNED_SHORT | HALF_FLOAT => 2,
        _ => 4,
    }
}

/// Bytes of one element of the array (the packed types hold all components in 4).
pub fn elem_bytes(at: &Attr) -> u64 {
    match at.ty {
        INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV => 4,
        ty => (at.size * attr_bytes(ty)) as u64,
    }
}

pub fn stride(at: &Attr) -> u64 {
    if at.stride == 0 { elem_bytes(at) } else { at.stride as u64 }
}

fn vertex_format(at: &Attr) -> Option<wgpu::VertexFormat> {
    use wgpu::VertexFormat as V;
    Some(match (at.ty, at.size, at.norm, at.int) {
        (FLOAT, 1, ..) => V::Float32,
        (FLOAT, 2, ..) => V::Float32x2,
        (FLOAT, 3, ..) => V::Float32x3,
        (FLOAT, 4, ..) => V::Float32x4,
        (HALF_FLOAT, 1, ..) => V::Float16,
        (HALF_FLOAT, 2, ..) => V::Float16x2,
        (HALF_FLOAT, 4, ..) => V::Float16x4,
        (UNSIGNED_BYTE, 1, true, _) => V::Unorm8,
        (UNSIGNED_BYTE, 2, true, _) => V::Unorm8x2,
        (UNSIGNED_BYTE, 3 | 4, true, _) => V::Unorm8x4,
        (BYTE, 1, true, _) => V::Snorm8,
        (BYTE, 2, true, _) => V::Snorm8x2,
        (BYTE, 3 | 4, true, _) => V::Snorm8x4,
        (UNSIGNED_SHORT, 1, true, _) => V::Unorm16,
        (UNSIGNED_SHORT, 2, true, _) => V::Unorm16x2,
        (UNSIGNED_SHORT, 3 | 4, true, _) => V::Unorm16x4,
        (SHORT, 1, true, _) => V::Snorm16,
        (SHORT, 2, true, _) => V::Snorm16x2,
        (SHORT, 3 | 4, true, _) => V::Snorm16x4,
        (UNSIGNED_BYTE, 1, false, true) => V::Uint8,
        (UNSIGNED_BYTE, 2, false, true) => V::Uint8x2,
        (UNSIGNED_BYTE, 3 | 4, false, true) => V::Uint8x4,
        (BYTE, 1, false, true) => V::Sint8,
        (BYTE, 2, false, true) => V::Sint8x2,
        (BYTE, 3 | 4, false, true) => V::Sint8x4,
        (UNSIGNED_SHORT, 1, false, true) => V::Uint16,
        (UNSIGNED_SHORT, 2, false, true) => V::Uint16x2,
        (UNSIGNED_SHORT, 3 | 4, false, true) => V::Uint16x4,
        (SHORT, 1, false, true) => V::Sint16,
        (SHORT, 2, false, true) => V::Sint16x2,
        (SHORT, 3 | 4, false, true) => V::Sint16x4,
        (INT, 1, _, true) => V::Sint32,
        (INT, 2, _, true) => V::Sint32x2,
        (INT, 3, _, true) => V::Sint32x3,
        (INT, 4, _, true) => V::Sint32x4,
        (UNSIGNED_INT, 1, _, true) => V::Uint32,
        (UNSIGNED_INT, 2, _, true) => V::Uint32x2,
        (UNSIGNED_INT, 3, _, true) => V::Uint32x3,
        (UNSIGNED_INT, 4, _, true) => V::Uint32x4,
        (UNSIGNED_INT_2_10_10_10_REV, 4, true, _) => V::Unorm10_10_10_2,
        _ => return None,
    })
}

/// The wgpu format if the array can be bound as it is, for a shader input of `rows` components.
pub fn native(at: &Attr, rows: u32) -> Option<wgpu::VertexFormat> {
    let f = vertex_format(at)?;
    let stride = stride(at);
    let rel = at.offset % stride;
    // Three components stored as four: the fourth would be read from the padding, not as 1.
    let padded = at.size == 3 && attr_bytes(at.ty) < 4;
    let ok = at.divisor <= 1 && stride % 4 == 0 && (at.offset - rel) % 4 == 0 && rel % f.size().min(4) == 0 && rel + f.size() <= stride && !(padded && rows == 4);
    ok.then_some(f)
}

/// A converted array in GlOut.
pub struct Conv {
    rev: u64,
    count: u64,
    pub buf: wgpu::Buffer,
}

/// Source buffer, offset, stride, type, size, normalized, integer, divisor.
pub type ConvKey = (u32, u64, u64, u32, u32, bool, bool, u32);

/// The array as a tight 32-bit one: (buffer, offset, stride, format).
pub fn converted(o: &mut GlOut, c: &Ctx, at: &Attr, instances: u32) -> Option<(wgpu::Buffer, u64, u64, wgpu::VertexFormat)> {
    use wgpu::VertexFormat as V;
    let b = c.bufs.get(&at.buf)?;
    let stride = stride(at);
    // Draws that start at different elements of one array share its copy. WebGPU steps instance
    // buffers once per instance: with a divisor above 1 every element is repeated instead.
    let repeat = at.divisor > 1;
    let (skip, rel) = if repeat { (0, at.offset) } else { (at.offset / stride, at.offset % stride) };
    let have = (b.data.len() as u64).checked_sub(rel + elem_bytes(at))? / stride + 1;
    let count = if repeat { instances as u64 } else { have };
    let tight = 4 * at.size as u64;
    if count * tight > 256 << 20 {
        return None;
    }
    let format = match (at.int, at.ty) {
        (true, BYTE | SHORT | INT) => [V::Sint32, V::Sint32x2, V::Sint32x3, V::Sint32x4],
        (true, _) => [V::Uint32, V::Uint32x2, V::Uint32x3, V::Uint32x4],
        _ => [V::Float32, V::Float32x2, V::Float32x3, V::Float32x4],
    }[at.size as usize - 1];
    let key = (at.buf, rel, stride, at.ty, at.size, at.norm, at.int, at.divisor);
    if let Some(x) = o.converted.get(&key).filter(|x| x.rev == b.rev && x.count >= count) {
        return Some((x.buf.clone(), skip * tight, tight, format));
    }
    let data = tighten(at, &b.data, rel as usize, stride as usize, count as usize);
    let buf = o.dev.device.create_buffer(&wgpu::BufferDescriptor { label: Some("webgl converted attribute"), size: data.len() as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    o.dev.queue.write_buffer(&buf, 0, &data);
    o.converted.insert(key, Conv { rev: b.rev, count, buf: buf.clone() });
    Some((buf, skip * tight, tight, format))
}

/// `count` elements from `rel` on, every component as 32 bits (float, or an integer for integer
/// attributes). Elements past the end of `data` are zero.
fn tighten(at: &Attr, data: &[u8], rel: usize, stride: usize, count: usize) -> Vec<u8> {
    let (n, comp, elem) = (at.size as usize, attr_bytes(at.ty) as usize, elem_bytes(at) as usize);
    let step = at.divisor.max(1) as usize;
    let mut out = Vec::with_capacity(count * n * 4);
    for i in 0..count {
        let from = rel + i / step * stride;
        let Some(e) = data.get(from..from + elem) else {
            out.resize(out.len() + n * 4, 0);
            continue;
        };
        for k in 0..n {
            let v = match at.ty {
                INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV => packed(at, u32::from_le_bytes([e[0], e[1], e[2], e[3]]), k as u32).to_bits(),
                _ => component(at, &e[k * comp..(k + 1) * comp]),
            };
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

fn component(at: &Attr, p: &[u8]) -> u32 {
    // The value, and what a normalized one is divided by.
    let (v, max) = match at.ty {
        BYTE => (p[0] as i8 as i64, 127.0),
        UNSIGNED_BYTE => (p[0] as i64, 255.0),
        SHORT => (i16::from_le_bytes([p[0], p[1]]) as i64, 32767.0),
        UNSIGNED_SHORT => (u16::from_le_bytes([p[0], p[1]]) as i64, 65535.0),
        INT => (i32::from_le_bytes([p[0], p[1], p[2], p[3]]) as i64, i32::MAX as f64),
        UNSIGNED_INT => (u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as i64, u32::MAX as f64),
        HALF_FLOAT => return half(u16::from_le_bytes([p[0], p[1]])).to_bits(),
        _ => return u32::from_le_bytes([p[0], p[1], p[2], p[3]]),
    };
    if at.int {
        v as u32
    } else if at.norm {
        ((v as f64 / max).max(-1.0) as f32).to_bits()
    } else {
        (v as f32).to_bits()
    }
}

/// Component `k` of a 2_10_10_10_REV word.
fn packed(at: &Attr, w: u32, k: u32) -> f32 {
    let bits = if k == 3 { 2 } else { 10 };
    let raw = (w >> (10 * k)) & ((1 << bits) - 1);
    let signed = at.ty == INT_2_10_10_10_REV;
    let v = if signed { ((raw << (32 - bits)) as i32 >> (32 - bits)) as f32 } else { raw as f32 };
    if at.norm { (v / ((1u32 << (bits - signed as u32)) - 1) as f32).max(-1.0) } else { v }
}

fn half(h: u16) -> f32 {
    let (sign, e, m) = (if h & 0x8000 != 0 { -1.0 } else { 1.0 }, (h >> 10) & 31, (h & 0x3ff) as f32);
    sign * match e {
        0 => m * 2f32.powi(-24),
        31 => if m == 0.0 { f32::INFINITY } else { f32::NAN },
        _ => (1.0 + m / 1024.0) * 2f32.powi(e as i32 - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ty: u32, size: u32, norm: bool, int: bool, stride: u32) -> Attr {
        Attr { enabled: true, buf: 1, size, ty, norm, int, stride, offset: 0, divisor: 0 }
    }

    fn floats(b: &[u8]) -> Vec<f32> {
        b.chunks_exact(4).map(|x| f32::from_le_bytes([x[0], x[1], x[2], x[3]])).collect()
    }

    /// glTF's JOINTS_0: unsigned shorts read as floats (skinned meshes were not drawn).
    #[test]
    fn unsigned_shorts_as_floats() {
        let a = at(UNSIGNED_SHORT, 4, false, false, 8);
        assert!(native(&a, 4).is_none());
        let data: Vec<u8> = [0u16, 1, 2, 65535, 7, 8, 9, 10].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(floats(&tighten(&a, &data, 0, 8, 2)), [0.0, 1.0, 2.0, 65535.0, 7.0, 8.0, 9.0, 10.0]);
    }

    #[test]
    fn odd_layouts() {
        // Three normalized bytes, tightly packed (stride 3), and a read past the end.
        let a = at(UNSIGNED_BYTE, 3, true, false, 0);
        assert!(native(&a, 3).is_none());
        assert_eq!(floats(&tighten(&a, &[255, 0, 255, 0, 255, 0], 0, 3, 3)), [1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        // Padded to four bytes: native for a vec3, not for a vec4 (its w must be 1).
        let a = at(BYTE, 3, true, false, 4);
        assert!(native(&a, 3).is_some() && native(&a, 4).is_none());
        // Signed values, normalized clamp, half floats, packed.
        assert_eq!(floats(&tighten(&at(SHORT, 1, true, false, 0), &(-32768i16).to_le_bytes(), 0, 2, 1)), [-1.0]);
        assert_eq!(floats(&tighten(&at(HALF_FLOAT, 1, false, false, 0), &0x3e00u16.to_le_bytes(), 0, 2, 1)), [1.5]);
        let w = 1u32 | (0x3ff << 10) | (2 << 20) | (1 << 30);
        let a = at(INT_2_10_10_10_REV, 4, false, false, 0);
        assert_eq!(elem_bytes(&a), 4);
        assert_eq!(floats(&tighten(&a, &w.to_le_bytes(), 0, 4, 1)), [1.0, -1.0, 2.0, 1.0]);
    }

    #[test]
    fn divisor_repeats_elements() {
        let a = Attr { divisor: 2, ..at(FLOAT, 1, false, false, 0) };
        assert!(native(&a, 1).is_none());
        let data: Vec<u8> = [1f32, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(floats(&tighten(&a, &data, 0, 4, 4)), [1.0, 1.0, 2.0, 2.0]);
    }
}
