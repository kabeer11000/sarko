//! Draw calls: WebGL validation (attribute and index ranges, framebuffer completeness), then
//! the wgpu side: pipeline (cached by state), bind group (uniform blocks, textures and samplers
//! for the units the program's samplers name), vertex buffers, generated indices, render pass.
//! Entry points for clears and reads forward to pass.rs.

use super::api::A;
use super::api_tex::{att_image, status};
use super::format::Kind;
use super::k::*;
use super::out::GlOut;
use super::pass::{self, ClearVals, Targets};
use super::program::shape;
use super::{cap_bit, Attr, Ctx};
use crate::js::Ret;
use std::hash::{Hash, Hasher};
use vello::wgpu;

pub use pass::read_format;

pub fn attr_bytes(ty: u32) -> u32 {
    match ty {
        BYTE | UNSIGNED_BYTE => 1,
        SHORT | UNSIGNED_SHORT | HALF_FLOAT => 2,
        _ => 4,
    }
}

fn on(c: &Ctx, cap: u32) -> bool {
    c.raster.caps & cap_bit(cap).unwrap_or(0) != 0
}

fn draw_fb_ok(c: &mut Ctx) -> bool {
    if status(c, c.draw_fb) != FRAMEBUFFER_COMPLETE {
        c.error(INVALID_FRAMEBUFFER_OPERATION);
        return false;
    }
    true
}

/// gl.clear(mask)
pub fn clear(slot: usize, ctx: u32, c: &mut Ctx, mask: u32) {
    if mask & !(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) != 0 {
        return c.error(INVALID_VALUE);
    }
    if !draw_fb_ok(c) || on(c, RASTERIZER_DISCARD) {
        return;
    }
    if mask & COLOR_BUFFER_BIT != 0 && (0..8).any(|i| matches!(draw_kind(c, i), Some(Kind::Int | Kind::Uint))) {
        return c.error(INVALID_OPERATION);
    }
    let r = c.raster;
    pass::with(slot, ctx, c, |o, c| {
        let Some(t) = pass::targets(o, c, false) else { return };
        let color = (mask & COLOR_BUFFER_BIT != 0).then_some(r.clear_color.map(f64::from));
        // Integer targets are not cleared by clear() (clearBuffer does that).
        let colors = t.colors.iter().map(|col| col.as_ref().filter(|x| x.kind == Kind::Float).and(color)).collect();
        let v = ClearVals { colors, depth: (mask & DEPTH_BUFFER_BIT != 0).then_some(r.clear_depth), stencil: (mask & STENCIL_BUFFER_BIT != 0).then_some(r.clear_stencil as u32 & 0xff) };
        pass::clear(o, c, &t, &v);
    });
}

/// clearBuffer{fv,iv,uiv,fi}(buffer, drawbuffer, kind FLOAT/INT/UNSIGNED_INT, v0..v3[, stencil])
pub fn clear_buffer(slot: usize, ctx: u32, c: &mut Ctx, a: &A) {
    let (buffer, db, kind) = (a.u(0), a.i(1), a.u(2));
    let vals = [a.n(3), a.n(4), a.n(5), a.n(6)];
    let ok = match buffer {
        COLOR => (0..8).contains(&db),
        DEPTH | STENCIL | DEPTH_STENCIL => db == 0,
        _ => return c.error(INVALID_ENUM),
    };
    if !ok {
        return c.error(INVALID_VALUE);
    }
    if !draw_fb_ok(c) || on(c, RASTERIZER_DISCARD) {
        return;
    }
    pass::with(slot, ctx, c, |o, c| {
        let Some(t) = pass::targets(o, c, false) else { return };
        let mut v = ClearVals { colors: vec![None; t.colors.len()], depth: None, stencil: None };
        match buffer {
            COLOR => {
                let Some(Some(col)) = t.colors.get(db as usize) else { return };
                let want = match col.kind {
                    Kind::Int => INT,
                    Kind::Uint => UNSIGNED_INT,
                    _ => FLOAT,
                };
                if want != kind {
                    return c.error(INVALID_OPERATION);
                }
                v.colors[db as usize] = Some(vals);
            }
            DEPTH => v.depth = Some(vals[0].clamp(0.0, 1.0) as f32),
            STENCIL => v.stencil = Some(vals[0] as i32 as u32 & 0xff),
            _ => {
                v.depth = Some(vals[0].clamp(0.0, 1.0) as f32);
                v.stencil = Some(vals[1] as i32 as u32 & 0xff);
            }
        }
        pass::clear(o, c, &t, &v);
    });
}

pub fn read_pixels(slot: usize, ctx: u32, c: &mut Ctx, a: &A) -> Ret {
    pass::with(slot, ctx, c, |o, c| pass::read_pixels(o, c, a)).unwrap_or(Ret::Null)
}

pub fn read_rgba(slot: usize, ctx: u32, c: &mut Ctx, x: i32, y: i32, w: u32, h: u32) -> Vec<u8> {
    let r = pass::with(slot, ctx, c, |o, c| pass::read_rgba(o, c, x, y, w, h)).unwrap_or_default();
    r.clone() // into the arena (callers keep it)
}

/// Size of the framebuffer reads come from.
pub fn read_size(slot: usize, ctx: u32, c: &mut Ctx) -> (u32, u32) {
    pass::with(slot, ctx, c, |o, c| pass::targets(o, c, true).map(|t| t.size)).flatten().unwrap_or((0, 0))
}

pub fn blit(slot: usize, ctx: u32, c: &mut Ctx, a: &A) {
    if let Err(e) = blit_check(c, a) {
        return c.error(e);
    }
    pass::with(slot, ctx, c, |o, c| pass::blit(o, c, a));
}

/// Component type of the color buffer draw buffer `i` writes (None: no buffer).
fn draw_kind(c: &Ctx, i: usize) -> Option<Kind> {
    if c.draw_fb == 0 {
        return (i == 0 && c.default_draw_buf != NONE).then_some(Kind::Float);
    }
    let fbo = c.fbs.get(&c.draw_fb)?;
    let buf = *fbo.draw_bufs.get(i).filter(|&&b| b != NONE)?;
    att_image(c, fbo.att.get(&buf)?).map(|(f, ..)| f.kind)
}

/// blitFramebuffer's errors (GLES 3.0.6 section 4.3.3, WebGL 2.0 section 5).
fn blit_check(c: &Ctx, a: &A) -> Result<(), u32> {
    let r: [i64; 8] = std::array::from_fn(|i| a.i(i) as i64);
    let (mask, filter) = (a.u(8), a.u(9));
    if mask & !(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) != 0 {
        return Err(INVALID_VALUE);
    }
    if !matches!(filter, NEAREST | LINEAR) {
        return Err(INVALID_ENUM);
    }
    if [(0, 2), (1, 3), (4, 6), (5, 7)].iter().any(|&(x, y)| (r[y] - r[x]).abs() > i32::MAX as i64) {
        return Err(INVALID_VALUE);
    }
    if status(c, c.read_fb) != FRAMEBUFFER_COMPLETE || status(c, c.draw_fb) != FRAMEBUFFER_COMPLETE {
        return Err(INVALID_FRAMEBUFFER_OPERATION);
    }
    let color = mask & COLOR_BUFFER_BIT != 0;
    if mask & (DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT) != 0 && filter != NEAREST {
        return Err(INVALID_OPERATION);
    }
    if c.read_fb == 0 && c.draw_fb == 0 {
        return if mask != 0 { Err(INVALID_OPERATION) } else { Ok(()) };
    }
    let (read, draw) = (c.fbs.get(&c.read_fb), c.fbs.get(&c.draw_fb));
    let read_color = read.and_then(|f| f.att.get(&f.read_buf));
    let mut read_samples = 0;
    let mut draw_samples = 0;
    if color {
        let src = read_color.and_then(|a| att_image(c, a));
        if read.is_some() && src.is_none() {
            // Nothing to read, but something to write: an error.
            return if (0..8).any(|i| draw_kind(c, i).is_some()) { Err(INVALID_OPERATION) } else { Ok(()) };
        }
        let src_kind = src.map_or(Kind::Float, |s| s.0.kind);
        if matches!(src_kind, Kind::Int | Kind::Uint) && filter == LINEAR {
            return Err(INVALID_OPERATION);
        }
        read_samples = src.map_or(0, |s| s.3);
        if (0..8).any(|i| draw_kind(c, i).is_some_and(|k| k != src_kind)) {
            return Err(INVALID_OPERATION);
        }
        for buf in draw.map(|f| f.draw_bufs.as_slice()).unwrap_or(&[]) {
            let Some(at) = draw.and_then(|f| f.att.get(buf)) else { continue };
            if Some(at) == read_color {
                return Err(INVALID_OPERATION);
            }
            let Some(dst) = att_image(c, at) else { continue };
            draw_samples = draw_samples.max(dst.3);
            if read_samples > 0 && src.is_some_and(|s| s.0.internal != dst.0.internal) {
                return Err(INVALID_OPERATION);
            }
        }
    }
    for (bit, key) in [(DEPTH_BUFFER_BIT, DEPTH_ATTACHMENT), (STENCIL_BUFFER_BIT, STENCIL_ATTACHMENT)] {
        let (s, d) = (read.and_then(|f| f.att.get(&key)), draw.and_then(|f| f.att.get(&key)));
        let (Some(s), Some(d)) = (s, d) else { continue };
        if mask & bit == 0 {
            continue;
        }
        let (si, di) = (att_image(c, s), att_image(c, d));
        if s == d || si.map(|i| i.0.internal) != di.map(|i| i.0.internal) {
            return Err(INVALID_OPERATION);
        }
        read_samples = read_samples.max(si.map_or(0, |i| i.3));
        draw_samples = draw_samples.max(di.map_or(0, |i| i.3));
    }
    if draw_samples > 0 || (read_samples > 0 && r[..4] != r[4..]) {
        return Err(INVALID_OPERATION);
    }
    Ok(())
}

/// Max index in an element buffer range (from the shadow).
fn max_index(data: &[u8], ty: u32, off: usize, count: usize) -> Option<u32> {
    let n = attr_bytes(ty) as usize;
    let s = data.get(off..off + count * n)?;
    Some(match n {
        1 => s.iter().map(|&b| b as u32).max().unwrap_or(0),
        2 => s.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]) as u32).max().unwrap_or(0),
        _ => s.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).max().unwrap_or(0),
    })
}

/// What the GPU side needs of a validated draw.
struct Draw {
    mode: u32,
    first: u32,
    count: u32,
    instances: u32,
    /// (type, byte offset) for drawElements.
    index: Option<(u32, u64)>,
}

/// drawArrays(mode, first, count, instances) / drawElements(mode, count, type, offset, instances)
pub fn draw(slot: usize, ctx: u32, c: &mut Ctx, a: &A, indexed: bool) {
    let mode = a.u(0);
    let (first, count, ty, offset, instances) = if indexed { (0, a.i(1), a.u(2), a.n(3), a.i(4)) } else { (a.i(1), a.i(2), 0, 0.0, a.i(3)) };
    if mode > TRIANGLE_FAN {
        return c.error(INVALID_ENUM);
    }
    if indexed && !(ty == UNSIGNED_BYTE || ty == UNSIGNED_SHORT || (ty == UNSIGNED_INT && (c.v2 || c.extensions.iter().any(|e| e == "OES_element_index_uint")))) {
        return c.error(INVALID_ENUM);
    }
    if first < 0 || count < 0 || instances < 0 || offset < 0.0 {
        return c.error(INVALID_VALUE);
    }
    let Some(l) = c.progs.get(&c.program).and_then(|p| p.linked.as_ref()) else { return c.error(INVALID_OPERATION) };
    let attribs = l.attribs.clone();
    let outputs = l.outputs.clone();
    if !draw_fb_ok(c) {
        return;
    }
    // Each fragment output must have the type of the color buffer it writes.
    if outputs.iter().any(|&(i, kind)| draw_kind(c, i as usize).is_some_and(|k| k != kind)) && c.raster.color_mask.contains(&true) {
        return c.error(INVALID_OPERATION);
    }
    let (vattrs, element) = (c.vao().attrs, c.vao().element);
    let mut max_vertex: Option<u64> = (count > 0).then(|| first as u64 + count as u64 - 1);
    if indexed {
        let isz = attr_bytes(ty) as u64;
        if offset as u64 % isz != 0 {
            return c.error(INVALID_OPERATION);
        }
        let Some(b) = c.bufs.get(&element) else { return c.error(INVALID_OPERATION) };
        if offset as u64 + count as u64 * isz > b.data.len() as u64 {
            return c.error(INVALID_OPERATION);
        }
        max_vertex = if count > 0 { max_index(&b.data, ty, offset as usize, count as usize).map(u64::from) } else { None };
    }
    for (_, gl_ty, size, loc) in &attribs {
        let (base, cols, _) = shape(*gl_ty);
        for slot_ in *loc..*loc + cols * size {
            let Some(at) = vattrs.get(slot_ as usize) else { continue };
            // The array's (or the constant's) base type must be the shader input's.
            let given = match (at.enabled, at.int, at.ty) {
                (false, ..) => c.const_kinds[slot_ as usize],
                (true, false, _) => FLOAT,
                (true, true, BYTE | SHORT | INT) => INT,
                (true, true, _) => UNSIGNED_INT,
            };
            if c.v2 && given != base {
                return c.error(INVALID_OPERATION);
            }
            if !at.enabled {
                continue;
            }
            let Some(b) = c.bufs.get(&at.buf).filter(|_| at.buf != 0) else { return c.error(INVALID_OPERATION) };
            let elem = (at.size * attr_bytes(at.ty)) as u64;
            let stride = if at.stride == 0 { elem } else { at.stride as u64 };
            let n = if at.divisor == 0 { max_vertex.map(|m| m + 1) } else { (instances > 0).then(|| (instances as u64).div_ceil(at.divisor as u64)) };
            if let Some(n) = n.filter(|n| *n > 0) {
                if at.offset + (n - 1) * stride + elem > b.data.len() as u64 {
                    return c.error(INVALID_OPERATION);
                }
            }
        }
    }
    if count == 0 || instances == 0 || on(c, RASTERIZER_DISCARD) {
        return;
    }
    let d = Draw { mode, first: first as u32, count: count as u32, instances: instances as u32, index: indexed.then_some((ty, offset as u64)) };
    pass::with(slot, ctx, c, |o, c| exec(o, c, &d));
}

pub fn vertex_format(at: &Attr) -> Option<wgpu::VertexFormat> {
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
        (INT, 1, ..) => V::Sint32,
        (INT, 2, ..) => V::Sint32x2,
        (INT, 3, ..) => V::Sint32x3,
        (INT, 4, ..) => V::Sint32x4,
        (UNSIGNED_INT, 1, ..) => V::Uint32,
        (UNSIGNED_INT, 2, ..) => V::Uint32x2,
        (UNSIGNED_INT, 3, ..) => V::Uint32x3,
        (UNSIGNED_INT, 4, ..) => V::Uint32x4,
        (UNSIGNED_INT_2_10_10_10_REV, 4, true, _) => V::Unorm10_10_10_2,
        // ponytail: non-normalized 8/16-bit data read as float (GL converts; WebGPU has no such
        // format) would need a shader-side conversion; not drawn.
        _ => return None,
    })
}

fn blend_factor(f: u32) -> wgpu::BlendFactor {
    use wgpu::BlendFactor as B;
    match f {
        ZERO => B::Zero,
        ONE => B::One,
        SRC_COLOR => B::Src,
        ONE_MINUS_SRC_COLOR => B::OneMinusSrc,
        DST_COLOR => B::Dst,
        ONE_MINUS_DST_COLOR => B::OneMinusDst,
        SRC_ALPHA => B::SrcAlpha,
        ONE_MINUS_SRC_ALPHA => B::OneMinusSrcAlpha,
        DST_ALPHA => B::DstAlpha,
        ONE_MINUS_DST_ALPHA => B::OneMinusDstAlpha,
        CONSTANT_COLOR | CONSTANT_ALPHA => B::Constant,
        ONE_MINUS_CONSTANT_COLOR | ONE_MINUS_CONSTANT_ALPHA => B::OneMinusConstant,
        _ => B::SrcAlphaSaturated,
    }
}

fn blend_comp(eq: u32, src: u32, dst: u32) -> wgpu::BlendComponent {
    use wgpu::BlendOperation as O;
    let op = match eq {
        FUNC_SUBTRACT => O::Subtract,
        FUNC_REVERSE_SUBTRACT => O::ReverseSubtract,
        MIN => O::Min,
        MAX => O::Max,
        _ => O::Add,
    };
    let minmax = matches!(op, O::Min | O::Max);
    wgpu::BlendComponent { src_factor: if minmax { wgpu::BlendFactor::One } else { blend_factor(src) }, dst_factor: if minmax { wgpu::BlendFactor::One } else { blend_factor(dst) }, operation: op }
}

pub fn compare(f: u32) -> wgpu::CompareFunction {
    use wgpu::CompareFunction as C;
    match f {
        NEVER => C::Never,
        LESS => C::Less,
        EQUAL => C::Equal,
        LEQUAL => C::LessEqual,
        GREATER => C::Greater,
        NOTEQUAL => C::NotEqual,
        GEQUAL => C::GreaterEqual,
        _ => C::Always,
    }
}

fn stencil_op(o: u32) -> wgpu::StencilOperation {
    use wgpu::StencilOperation as S;
    match o {
        ZERO => S::Zero,
        REPLACE => S::Replace,
        INCR => S::IncrementClamp,
        DECR => S::DecrementClamp,
        INVERT => S::Invert,
        INCR_WRAP => S::IncrementWrap,
        DECR_WRAP => S::DecrementWrap,
        _ => S::Keep,
    }
}

fn exec(o: &mut GlOut, c: &mut Ctx, d: &Draw) {
    super::bind::draw(o, c, d.mode, d.first, d.count, d.instances, d.index);
}

/// Pipeline state shared by draws (bind.rs builds the rest).
pub fn targets_state(c: &Ctx, t: &Targets, outputs: &[(u32, Kind)]) -> Vec<Option<wgpu::ColorTargetState>> {
    let r = c.raster;
    let blend_on = on(c, BLEND);
    t.colors
        .iter()
        .enumerate()
        .map(|(i, col)| {
            col.as_ref().map(|col| {
                let has_out = outputs.iter().any(|x| x.0 == i as u32);
                let mut mask = wgpu::ColorWrites::empty();
                for (k, b) in [wgpu::ColorWrites::RED, wgpu::ColorWrites::GREEN, wgpu::ColorWrites::BLUE, wgpu::ColorWrites::ALPHA].into_iter().enumerate() {
                    if r.color_mask[k] && (k < 3 || !t.default || c.attrs.alpha) && has_out {
                        mask |= b;
                    }
                }
                let blend = (blend_on && col.kind == Kind::Float).then(|| wgpu::BlendState { color: blend_comp(r.blend_eq[0], r.blend_func[0], r.blend_func[1]), alpha: blend_comp(r.blend_eq[1], r.blend_func[2], r.blend_func[3]) });
                wgpu::ColorTargetState { format: col.format, blend, write_mask: mask }
            })
        })
        .collect()
}

pub fn depth_state(c: &Ctx, t: &Targets, triangles: bool) -> Option<wgpu::DepthStencilState> {
    let (_, f) = t.ds.as_ref()?;
    let r = c.raster;
    let depth = on(c, DEPTH_TEST) && f.has_depth_aspect();
    let stencil = on(c, STENCIL_TEST) && f.has_stencil_aspect();
    let face = |s: &super::Stencil| wgpu::StencilFaceState { compare: compare(s.func), fail_op: stencil_op(s.fail), depth_fail_op: stencil_op(s.zfail), pass_op: stencil_op(s.zpass) };
    let off = on(c, POLYGON_OFFSET_FILL) && triangles;
    Some(wgpu::DepthStencilState {
        format: *f,
        depth_write_enabled: Some(depth && r.depth_mask),
        depth_compare: Some(if depth { compare(r.depth_func) } else { wgpu::CompareFunction::Always }),
        stencil: if stencil {
            wgpu::StencilState { front: face(&r.stencil[0]), back: face(&r.stencil[1]), read_mask: r.stencil[0].mask & 0xff, write_mask: r.stencil[0].writemask & 0xff }
        } else {
            Default::default()
        },
        bias: if off { wgpu::DepthBiasState { constant: r.polygon_offset[1] as i32, slope_scale: r.polygon_offset[0], clamp: 0.0 } } else { Default::default() },
    })
}

pub fn key_of(parts: &[&dyn std::fmt::Debug]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in parts {
        format!("{p:?}").hash(&mut h);
    }
    h.finish()
}

