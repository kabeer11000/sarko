//! Textures, samplers, framebuffers and renderbuffers: validation and state; uploads and
//! copies go through out.rs.

use super::api::{err, err_null, new, A, F};
use super::format::{self, Kind};
use super::k::*;
use super::{out, Alloc, Att, Ctx, Fb, Image, Rb, Sampling, Tex, UNIT_TARGETS};
use crate::engine::Root;
use crate::arena;
use crate::js::Ret;
use std::borrow::Cow;

/// (unit binding index, face) of a texImage target.
fn target_of(c: &Ctx, t: u32) -> Option<(usize, u32)> {
    match t {
        TEXTURE_2D => Some((0, 0)),
        TEXTURE_CUBE_MAP_POSITIVE_X..=TEXTURE_CUBE_MAP_NEGATIVE_Z => Some((1, t - TEXTURE_CUBE_MAP_POSITIVE_X)),
        TEXTURE_3D if c.v2 => Some((2, 0)),
        TEXTURE_2D_ARRAY if c.v2 => Some((3, 0)),
        _ => None,
    }
}

fn bind_index(c: &Ctx, t: u32) -> Option<usize> {
    UNIT_TARGETS.iter().position(|&x| x == t).filter(|&i| c.v2 || i < 2)
}

/// The texture bound to `target` on the active unit.
fn bound(c: &Ctx, bind: usize) -> u32 {
    c.units[c.active_unit as usize][bind]
}

/// Layers of an array texture (wgpu's default limit).
pub const MAX_LAYERS: i32 = 256;

pub fn max_size(bind: usize) -> u32 {
    if bind == 2 { 2048 } else { 8192 }
}

fn levels_for(w: u32, h: u32, d: u32) -> u32 {
    32 - w.max(h).max(d).max(1).leading_zeros()
}

/// Extension gates of WebGL 1 formats.
fn type_allowed(c: &Ctx, format: u32, ty: u32) -> bool {
    if c.v2 {
        return ty != HALF_FLOAT_OES || c.extensions.iter().any(|e| e == "OES_texture_half_float");
    }
    let has = |e: &str| c.extensions.iter().any(|x| x == e);
    match ty {
        FLOAT => has("OES_texture_float"),
        HALF_FLOAT_OES => has("OES_texture_half_float"),
        UNSIGNED_SHORT | UNSIGNED_INT | UNSIGNED_INT_24_8 => matches!(format, DEPTH_COMPONENT | DEPTH_STENCIL) && has("WEBGL_depth_texture"),
        UNSIGNED_BYTE => !matches!(format, SRGB_EXT | SRGB_ALPHA_EXT) || has("EXT_sRGB"),
        UNSIGNED_SHORT_5_6_5 | UNSIGNED_SHORT_4_4_4_4 | UNSIGNED_SHORT_5_5_5_1 => true,
        _ => false,
    }
}

pub fn call(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, f: F, a: &A) -> Option<Ret> {
    Some(match f {
        F::createTexture => new(c, |c, id| { let _ = c.texs.insert(id, Tex { max_level: 1000, ..Default::default() }); }),
        F::deleteTexture => {
            let id = a.u(0);
            if c.texs.remove(&id).is_some() {
                c.dropped = true;
                c.units.iter_mut().flatten().filter(|t| **t == id).for_each(|t| *t = 0);
                detach(c, TEXTURE, id);
            }
            Ret::Undef
        }
        F::bindTexture => {
            let (Some(bind), id) = (bind_index(c, a.u(0)), a.u(1)) else { return Some(err(c, INVALID_ENUM)) };
            if id != 0 {
                let Some(t) = c.texs.get_mut(&id) else { return Some(err(c, INVALID_OPERATION)) };
                if t.target != 0 && t.target != a.u(0) {
                    return Some(err(c, INVALID_OPERATION));
                }
                t.target = a.u(0);
            }
            c.units[c.active_unit as usize][bind] = id;
            Ret::Undef
        }
        F::isTexture => Ret::Bool(c.texs.get(&a.u(0)).is_some_and(|t| t.target != 0)),
        F::texParameter => {
            let Some(bind) = bind_index(c, a.u(0)) else { return Some(err(c, INVALID_ENUM)) };
            let id = bound(c, bind);
            if id == 0 {
                return Some(err(c, INVALID_OPERATION));
            }
            let (pname, v) = (a.u(1), a.n(2));
            match pname {
                TEXTURE_MAX_ANISOTROPY_EXT if !aniso_on(c) => c.error(INVALID_ENUM),
                TEXTURE_BASE_LEVEL | TEXTURE_MAX_LEVEL if c.v2 => {
                    if v < 0.0 {
                        return Some(err(c, INVALID_VALUE));
                    }
                    let t = c.texs.get_mut(&id).expect("bound");
                    if pname == TEXTURE_BASE_LEVEL { t.base_level = v as u32 } else { t.max_level = v as u32 }
                }
                _ => {
                    let v2 = c.v2;
                    let s = &mut c.texs.get_mut(&id).expect("bound").sampling;
                    if let Err(e) = set_sampling(s, pname, v, v2) {
                        c.error(e);
                    }
                }
            }
            Ret::Undef
        }
        F::getTexParameter => {
            let Some(bind) = bind_index(c, a.u(0)) else { return Some(err_null(c, INVALID_ENUM)) };
            let Some(t) = c.texs.get(&bound(c, bind)) else { return Some(err_null(c, INVALID_OPERATION)) };
            match a.u(1) {
                TEXTURE_MAX_ANISOTROPY_EXT if !aniso_on(c) => err_null(c, INVALID_ENUM),
                TEXTURE_BASE_LEVEL if c.v2 => Ret::Num(t.base_level as f64),
                TEXTURE_MAX_LEVEL if c.v2 => Ret::Num(t.max_level as f64),
                TEXTURE_IMMUTABLE_FORMAT if c.v2 => Ret::Bool(t.immutable.is_some()),
                TEXTURE_IMMUTABLE_LEVELS if c.v2 => Ret::Num(t.immutable.unwrap_or(0) as f64),
                pname => match get_sampling(&t.sampling, pname, c.v2) {
                    Some(r) => r,
                    None => err_null(c, INVALID_ENUM),
                },
            }
        }
        F::texImage => tex_image(p, slot, ctx, c, a),
        F::texStorage => tex_storage(c, a),
        F::copyTexImage => copy_tex_image(slot, ctx, c, a),
        F::generateMipmap => {
            let Some(bind) = bind_index(c, a.u(0)) else { return Some(err(c, INVALID_ENUM)) };
            let id = bound(c, bind);
            let Some(al) = c.texs.get(&id).and_then(|t| t.alloc) else { return Some(err(c, INVALID_OPERATION)) };
            let pot = |x: u32| x.is_power_of_two();
            let f = format::fmt(al.internal);
            if (!c.v2 && !(pot(al.w) && pot(al.h))) || f.is_none_or(|f| !(f.filterable || format::float_linear(c, al.internal)) || !f.renderable && c.v2 || matches!(f.kind, Kind::Depth | Kind::DepthStencil)) {
                return Some(err(c, INVALID_OPERATION));
            }
            if bind == 1 {
                let t = &c.texs[&id];
                let base = t.images.get(&(0, t.base_level));
                if al.w != al.h || base.is_none() || (1..6).any(|face| t.images.get(&(face, t.base_level)) != base) {
                    return Some(err(c, INVALID_OPERATION));
                }
            }
            super::blit::generate_mipmap(slot, ctx, c, id);
            let t = c.texs.get_mut(&id).expect("bound");
            let base = t.images.get(&(0, t.base_level)).copied().unwrap_or_default();
            for face in 0..al.layers.min(if bind == 1 { 6 } else { 1 }) {
                for l in 1..al.levels {
                    let d = if bind == 2 { (base.d >> l).max(1) } else { base.d };
                    t.images.insert((face, l), Image { w: (al.w >> l).max(1), h: (al.h >> l).max(1), d, internal: al.internal });
                }
            }
            Ret::Undef
        }
        F::createSampler => new(c, |c, id| { let _ = c.samplers.insert(id, Sampling::default()); }),
        F::deleteSampler => {
            if c.samplers.remove(&a.u(0)).is_some() {
                c.unit_samplers.iter_mut().filter(|s| **s == a.u(0)).for_each(|s| *s = 0);
            }
            Ret::Undef
        }
        F::bindSampler => {
            let unit = a.u(0) as usize;
            if unit >= super::MAX_UNITS {
                return Some(err(c, INVALID_VALUE));
            }
            if a.u(1) != 0 && !c.samplers.contains_key(&a.u(1)) {
                return Some(err(c, INVALID_OPERATION));
            }
            c.unit_samplers[unit] = a.u(1);
            Ret::Undef
        }
        F::isSampler => Ret::Bool(c.samplers.contains_key(&a.u(0))),
        F::samplerParameter => {
            let refuse = a.u(1) == TEXTURE_MAX_ANISOTROPY_EXT && !aniso_on(c);
            let Some(s) = c.samplers.get_mut(&a.u(0)) else { return Some(err(c, INVALID_OPERATION)) };
            if refuse {
                return Some(err(c, INVALID_ENUM));
            }
            if let Err(e) = set_sampling(s, a.u(1), a.n(2), true) {
                c.error(e);
            }
            Ret::Undef
        }
        F::getSamplerParameter => {
            let refuse = a.u(1) == TEXTURE_MAX_ANISOTROPY_EXT && !aniso_on(c);
            let Some(s) = c.samplers.get(&a.u(0)).filter(|_| !refuse) else { return Some(err_null(c, if refuse { INVALID_ENUM } else { INVALID_OPERATION })) };
            match get_sampling(s, a.u(1), true) {
                Some(r) => r,
                None => err_null(c, INVALID_ENUM),
            }
        }
        // Framebuffers.
        F::createFramebuffer => new(c, |c, id| { let _ = c.fbs.insert(id, Fb { draw_bufs: vec![COLOR_ATTACHMENT0], read_buf: COLOR_ATTACHMENT0, ..Default::default() }); }),
        F::deleteFramebuffer => {
            let id = a.u(0);
            if id != 0 && c.fbs.remove(&id).is_some() {
                if c.draw_fb == id {
                    c.draw_fb = 0;
                }
                if c.read_fb == id {
                    c.read_fb = 0;
                }
            }
            Ret::Undef
        }
        F::bindFramebuffer => {
            let id = a.u(1);
            if id != 0 && !c.fbs.contains_key(&id) {
                return Some(err(c, INVALID_OPERATION));
            }
            match a.u(0) {
                FRAMEBUFFER => (c.draw_fb, c.read_fb) = (id, id),
                DRAW_FRAMEBUFFER if c.v2 => c.draw_fb = id,
                READ_FRAMEBUFFER if c.v2 => c.read_fb = id,
                _ => c.error(INVALID_ENUM),
            }
            if let Some(f) = c.fbs.get_mut(&id) {
                f.bound = true;
            }
            Ret::Undef
        }
        F::isFramebuffer => Ret::Bool(c.fbs.get(&a.u(0)).is_some_and(|f| f.bound)),
        F::framebufferTexture | F::framebufferRenderbuffer => attach(c, f, a),
        F::checkFramebufferStatus => {
            let Some(fb) = fb_target(c, a.u(0)) else { return Some(err(c, INVALID_ENUM)).map(|_| Ret::Num(0.0)) };
            Ret::Num(status(c, fb) as f64)
        }
        F::getFramebufferAttachmentParameter => attachment_param(c, a),
        F::drawBuffers => {
            let bufs: Vec<u32> = (0..a.0.len()).map(|i| a.u(i)).collect();
            if c.draw_fb == 0 {
                if bufs.len() != 1 || !matches!(bufs[0], BACK | NONE) {
                    return Some(err(c, INVALID_OPERATION));
                }
                c.default_draw_buf = bufs[0];
            } else {
                if bufs.len() > 8 {
                    return Some(err(c, INVALID_VALUE));
                }
                if bufs.iter().enumerate().any(|(i, &b)| b != NONE && b != COLOR_ATTACHMENT0 + i as u32) {
                    return Some(err(c, INVALID_OPERATION));
                }
                c.fbs.get_mut(&c.draw_fb).expect("bound").draw_bufs = bufs;
            }
            Ret::Undef
        }
        F::readBuffer => {
            let b = a.u(0);
            if c.read_fb == 0 {
                if !matches!(b, BACK | NONE) {
                    return Some(err(c, INVALID_OPERATION));
                }
                c.default_read_buf = b;
            } else if b == NONE || (COLOR_ATTACHMENT0..COLOR_ATTACHMENT0 + 8).contains(&b) {
                c.fbs.get_mut(&c.read_fb).expect("bound").read_buf = b;
            } else {
                return Some(err(c, if b == BACK { INVALID_OPERATION } else { INVALID_ENUM }));
            }
            Ret::Undef
        }
        F::blitFramebuffer => {
            super::draw::blit(slot, ctx, c, a);
            Ret::Undef
        }
        F::clearBuffer => {
            super::draw::clear_buffer(slot, ctx, c, a);
            Ret::Undef
        }
        // Renderbuffers.
        F::createRenderbuffer => new(c, |c, id| { let _ = c.rbs.insert(id, Rb::default()); }),
        F::deleteRenderbuffer => {
            let id = a.u(0);
            if c.rbs.remove(&id).is_some() {
                c.dropped = true;
                if c.rb == id {
                    c.rb = 0;
                }
                detach(c, RENDERBUFFER, id);
            }
            Ret::Undef
        }
        F::bindRenderbuffer => {
            if a.u(0) != RENDERBUFFER {
                return Some(err(c, INVALID_ENUM));
            }
            if a.u(1) != 0 && !c.rbs.contains_key(&a.u(1)) {
                return Some(err(c, INVALID_OPERATION));
            }
            c.rb = a.u(1);
            if let Some(r) = c.rbs.get_mut(&c.rb) {
                r.bound = true;
            }
            Ret::Undef
        }
        F::isRenderbuffer => Ret::Bool(c.rbs.get(&a.u(0)).is_some_and(|r| r.bound)),
        F::renderbufferStorage => {
            // (target, samples, internal format, w, h)
            if a.u(0) != RENDERBUFFER {
                return Some(err(c, INVALID_ENUM));
            }
            if c.rb == 0 {
                return Some(err(c, INVALID_OPERATION));
            }
            let internal = match a.u(2) {
                DEPTH_STENCIL => DEPTH24_STENCIL8,
                RGBA4 | RGB565 | RGB5_A1 | DEPTH_COMPONENT16 | STENCIL_INDEX8 => a.u(2),
                x if c.v2 && format::fmt(x).is_some_and(|f| f.renderable) => x,
                _ => return Some(err(c, INVALID_ENUM)),
            };
            if a.i(3) < 0 || a.i(4) < 0 || a.u(3) > 8192 || a.u(4) > 8192 || a.u(1) > 4 {
                return Some(err(c, if a.u(1) > 4 { INVALID_OPERATION } else { INVALID_VALUE }));
            }
            let rb = c.rbs.get_mut(&c.rb).expect("bound");
            *rb = Rb { internal, w: a.u(3), h: a.u(4), samples: a.u(1), generation: super::next_gen(), bound: true };
            Ret::Undef
        }
        F::getRenderbufferParameter => {
            if a.u(0) != RENDERBUFFER {
                return Some(err_null(c, INVALID_ENUM));
            }
            let Some(rb) = c.rbs.get(&c.rb).copied() else { return Some(err_null(c, INVALID_OPERATION)) };
            let f = format::fmt(rb.internal);
            let bits = |i: usize| bits_of(rb.internal, f)[i] as f64;
            match a.u(1) {
                RENDERBUFFER_WIDTH => Ret::Num(rb.w as f64),
                RENDERBUFFER_HEIGHT => Ret::Num(rb.h as f64),
                RENDERBUFFER_INTERNAL_FORMAT => Ret::Num(if rb.internal == 0 { RGBA4 } else { rb.internal } as f64),
                RENDERBUFFER_SAMPLES if c.v2 => Ret::Num(rb.samples as f64),
                RENDERBUFFER_RED_SIZE => Ret::Num(bits(0)),
                RENDERBUFFER_GREEN_SIZE => Ret::Num(bits(1)),
                RENDERBUFFER_BLUE_SIZE => Ret::Num(bits(2)),
                RENDERBUFFER_ALPHA_SIZE => Ret::Num(bits(3)),
                RENDERBUFFER_DEPTH_SIZE => Ret::Num(bits(4)),
                RENDERBUFFER_STENCIL_SIZE => Ret::Num(bits(5)),
                _ => err_null(c, INVALID_ENUM),
            }
        }
        F::getInternalformatParameter => {
            if a.u(0) != RENDERBUFFER {
                return Some(err_null(c, INVALID_ENUM));
            }
            match format::fmt(a.u(1)) {
                Some(f) if f.renderable && a.u(2) == SAMPLES => Ret::List(if f.kind == Kind::Float { vec![4.0] } else { vec![] }),
                Some(_) if a.u(2) == SAMPLES => Ret::List(vec![]),
                _ => err_null(c, INVALID_ENUM),
            }
        }
        _ => return None,
    })
}

/// Bits per channel: R, G, B, A, depth, stencil.
pub fn bits_of(internal: u32, f: Option<format::Fmt>) -> [u32; 6] {
    match internal {
        RGBA4 => [4, 4, 4, 4, 0, 0],
        RGB565 => [5, 6, 5, 0, 0, 0],
        RGB5_A1 => [5, 5, 5, 1, 0, 0],
        DEPTH_COMPONENT16 => [0, 0, 0, 0, 16, 0],
        DEPTH_COMPONENT24 => [0, 0, 0, 0, 24, 0],
        DEPTH_COMPONENT32F => [0, 0, 0, 0, 32, 0],
        DEPTH24_STENCIL8 => [0, 0, 0, 0, 24, 8],
        DEPTH32F_STENCIL8 => [0, 0, 0, 0, 32, 8],
        STENCIL_INDEX8 => [0, 0, 0, 0, 0, 8],
        _ => match f {
            Some(f) => {
                let b = f.wgpu.block_copy_size(None).unwrap_or(4) * 8 / f.wgpu.components() as u32;
                let n = f.comps.min(f.wgpu.components() as u32);
                [b, if n > 1 { b } else { 0 }, if n > 2 { b } else { 0 }, if n > 3 { b } else { 0 }, 0, 0]
            }
            None => [0; 6],
        },
    }
}

/// EXT_texture_filter_anisotropic was asked for.
fn aniso_on(c: &Ctx) -> bool {
    c.extensions.iter().any(|e| e == "EXT_texture_filter_anisotropic")
}

fn set_sampling(s: &mut Sampling, pname: u32, v: f64, v2: bool) -> Result<(), u32> {
    let e = v as u32;
    match pname {
        TEXTURE_MIN_FILTER if matches!(e, NEAREST | LINEAR | NEAREST_MIPMAP_NEAREST | LINEAR_MIPMAP_NEAREST | NEAREST_MIPMAP_LINEAR | LINEAR_MIPMAP_LINEAR) => s.min = e,
        TEXTURE_MAG_FILTER if matches!(e, NEAREST | LINEAR) => s.mag = e,
        TEXTURE_WRAP_S | TEXTURE_WRAP_T | TEXTURE_WRAP_R if matches!(e, REPEAT | CLAMP_TO_EDGE | MIRRORED_REPEAT) => {
            if pname == TEXTURE_WRAP_R && !v2 {
                return Err(INVALID_ENUM);
            }
            s.wrap[match pname {
                TEXTURE_WRAP_S => 0,
                TEXTURE_WRAP_T => 1,
                _ => 2,
            }] = e;
        }
        TEXTURE_MIN_LOD if v2 => s.min_lod = v as f32,
        TEXTURE_MAX_LOD if v2 => s.max_lod = v as f32,
        TEXTURE_COMPARE_MODE if v2 && matches!(e, NONE | COMPARE_REF_TO_TEXTURE) => s.compare_mode = e,
        TEXTURE_COMPARE_FUNC if v2 && (NEVER..=ALWAYS).contains(&e) => s.compare_func = e,
        TEXTURE_MAX_ANISOTROPY_EXT if v >= 1.0 => s.aniso = v as f32,
        TEXTURE_MAX_ANISOTROPY_EXT => return Err(INVALID_VALUE),
        TEXTURE_MIN_FILTER | TEXTURE_MAG_FILTER | TEXTURE_WRAP_S | TEXTURE_WRAP_T | TEXTURE_COMPARE_MODE | TEXTURE_COMPARE_FUNC => return Err(INVALID_ENUM),
        TEXTURE_WRAP_R if v2 => return Err(INVALID_ENUM),
        _ => return Err(INVALID_ENUM),
    }
    Ok(())
}

fn get_sampling(s: &Sampling, pname: u32, v2: bool) -> Option<Ret> {
    Some(match pname {
        TEXTURE_MIN_FILTER => Ret::Num(s.min as f64),
        TEXTURE_MAG_FILTER => Ret::Num(s.mag as f64),
        TEXTURE_WRAP_S => Ret::Num(s.wrap[0] as f64),
        TEXTURE_WRAP_T => Ret::Num(s.wrap[1] as f64),
        TEXTURE_WRAP_R if v2 => Ret::Num(s.wrap[2] as f64),
        TEXTURE_MIN_LOD if v2 => Ret::Num(s.min_lod as f64),
        TEXTURE_MAX_LOD if v2 => Ret::Num(s.max_lod as f64),
        TEXTURE_COMPARE_MODE if v2 => Ret::Num(s.compare_mode as f64),
        TEXTURE_COMPARE_FUNC if v2 => Ret::Num(s.compare_func as f64),
        TEXTURE_MAX_ANISOTROPY_EXT => Ret::Num(s.aniso as f64),
        _ => return None,
    })
}

/// What a texImage call to (target, level) can change of the bound texture (remote.rs `image`).
pub fn shape(c: &Ctx, target: u32, level: u32) -> Option<(u32, u64, Option<Image>)> {
    let (bind, face) = target_of(c, target)?;
    let id = bound(c, bind);
    let t = c.texs.get(&id)?;
    Some((id, t.generation, t.images.get(&(face, level)).copied()))
}

/// texImage*/texSubImage*: (target, level, internal, w, h, d, border, format, type, source kind
/// 0 none | 1 client bytes | 2 RGBA bytes (w, h) | 3 element node, bytes, node, sub, x, y, z)
fn tex_image(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, a: &A) -> Ret {
    let (target, level, internal, w, h, d, border, fmt_, ty) = (a.u(0), a.i(1), a.u(2), a.i(3), a.i(4), a.i(5), a.i(6), a.u(7), a.u(8));
    let (src, sub, off) = (a.u(9), a.b(12), [a.i(13), a.i(14), a.i(15)]);
    let Some((bind, face)) = target_of(c, target) else { return err(c, INVALID_ENUM) };
    let id = bound(c, bind);
    if id == 0 {
        return err(c, INVALID_OPERATION);
    }
    let max_level = levels_for(max_size(bind), 0, 0) as i32;
    if level < 0 || level >= max_level || w < 0 || h < 0 || d < 0 || border != 0 || off.iter().any(|&o| o < 0) {
        return err(c, INVALID_VALUE);
    }
    let lim = max_size(bind) >> level;
    if !sub && (w as u32 > lim || h as u32 > lim || (bind == 1 && w != h) || (bind == 2 && d as u32 > lim) || (bind == 3 && d > MAX_LAYERS)) {
        return err(c, INVALID_VALUE);
    }
    if !c.v2 && !matches!(fmt_, ALPHA | RGB | RGBA | LUMINANCE | LUMINANCE_ALPHA | DEPTH_COMPONENT | DEPTH_STENCIL | SRGB_EXT | SRGB_ALPHA_EXT) {
        return err(c, INVALID_ENUM);
    }
    if !c.v2 && !sub && level > 0 && ((w > 0 && !(w as u32).is_power_of_two()) || (h > 0 && !(h as u32).is_power_of_two())) {
        return err(c, INVALID_VALUE);
    }
    let Some(bpp) = format::pixel_bytes(fmt_, ty) else { return err(c, INVALID_ENUM) };
    if !type_allowed(c, fmt_, ty) {
        return err(c, INVALID_ENUM);
    }
    let image = if sub {
        let Some(img) = c.texs[&id].images.get(&(face, level as u32)).copied() else { return err(c, INVALID_OPERATION) };
        if off[0] + w > img.w as i32 || off[1] + h > img.h as i32 || off[2] + d > img.d as i32 {
            return err(c, INVALID_VALUE);
        }
        img
    } else {
        if c.texs[&id].immutable.is_some() {
            return err(c, INVALID_OPERATION);
        }
        if !c.v2 && internal != fmt_ {
            return err(c, INVALID_OPERATION);
        }
        let Some(sized) = format::sized(internal, fmt_, ty) else { return err(c, INVALID_OPERATION) };
        if format::fmt(sized).is_none() {
            return err(c, INVALID_ENUM);
        }
        Image { w: w as u32, h: h as u32, d: d as u32, internal: sized }
    };
    let Some(f) = format::fmt(image.internal) else { return err(c, INVALID_OPERATION) };
    // Client data -> texels.
    let mut unpack = c.unpack;
    let (w, h, d) = (w as u32, h as u32, d as u32);
    // A content process only checks: its broker converts and uploads (remote.rs).
    let check = super::remote::on();
    let element;
    let texels = match src {
        0 => None,
        1 => {
            if (a.bytes(10).len() as u64) < format::client_size(&unpack, bpp, w, h, d) {
                return err(c, INVALID_OPERATION);
            }
            if check { f.wgpu.block_copy_size(None).map(|_| Cow::Borrowed(&[][..])) } else { arena::outside(|| format::convert(&f, fmt_, ty, &unpack, w, h, d, a.bytes(10))) }
        }
        3 if p.is_null() => return err(c, INVALID_OPERATION), // the broker has no page (remote.rs)
        3 if super::super::refused(p, a.n(11) as u64) => return Ret::Bool(false), // webgl.js: SecurityError
        _ => {
            let rgba = if src == 3 {
                let Some(i) = super::super::image_of(p, a.n(11) as u64) else { return Ret::Undef };
                element = i.2;
                element.data()
            } else {
                a.bytes(10)
            };
            if rgba.len() < (w * h * 4) as usize {
                return Ret::Undef;
            }
            let rgba = if check { &[0; 4][..] } else { &rgba[..(w * h * 4) as usize] };
            unpack = format::Unpack { alignment: 1, flip_y: c.unpack.flip_y, premultiply: c.unpack.premultiply, ..Default::default() };
            arena::outside(|| match format::from_rgba(rgba, fmt_, ty)? {
                _ if check => f.wgpu.block_copy_size(None).map(|_| Cow::Borrowed(&[][..])),
                Cow::Borrowed(b) => format::convert(&f, fmt_, ty, &unpack, w, h, 1, b),
                Cow::Owned(v) => format::convert(&f, fmt_, ty, &unpack, w, h, 1, &v).map(|t| Cow::Owned(t.into_owned())),
            })
        }
    };
    if src != 0 && texels.is_none() {
        return err(c, INVALID_OPERATION);
    }
    let t = c.texs.get_mut(&id).expect("bound");
    let had = t.generation;
    if !sub {
        t.images.insert((face, level as u32), image);
        realloc(t, bind);
    }
    // A new texture is all zeros.
    if check || (texels.is_none() && (sub || t.generation != had)) {
        return Ret::Undef;
    }
    let zero;
    let data = match &texels {
        Some(t) => &t[..],
        None => {
            let n = w as usize * h as usize * d.max(1) as usize * f.wgpu.block_copy_size(None).unwrap_or(4) as usize;
            let Some(z) = super::api::zeros(n) else { return err(c, OUT_OF_MEMORY) };
            zero = z;
            &zero
        }
    };
    let layer = if bind == 1 { face } else { 0 };
    out::upload(slot, ctx, c, id, level as u32, [off[0] as u32, off[1] as u32, off[2] as u32 + layer], [w, h, d.max(1)], data);
    arena::outside(|| drop(texels));
    Ret::Undef
}

/// Recompute the GPU shape from the base image; a change reallocates (new generation).
fn realloc(t: &mut Tex, bind: usize) {
    let Some(base) = t.images.get(&(0, t.base_level.min(30))).copied().or_else(|| t.images.get(&(0, 0)).copied()) else { return };
    let layers = match bind {
        1 => 6,
        2 | 3 => base.d.max(1),
        _ => 1,
    };
    let levels = levels_for(base.w, base.h, if bind == 2 { base.d } else { 1 });
    let al = Alloc { w: base.w.max(1), h: base.h.max(1), layers, internal: base.internal, levels };
    if t.alloc != Some(al) {
        t.alloc = Some(al);
        t.generation = super::next_gen();
        t.saved = Vec::new();
    }
}

/// texStorage2D/3D: (target, levels, internal, w, h, d)
fn tex_storage(c: &mut Ctx, a: &A) -> Ret {
    let Some(bind) = bind_index(c, a.u(0)) else { return err(c, INVALID_ENUM) };
    let id = bound(c, bind);
    let (levels, internal, w, h, d) = (a.i(1), a.u(2), a.i(3), a.i(4), a.i(5).max(1));
    if id == 0 || c.texs[&id].immutable.is_some() {
        return err(c, INVALID_OPERATION);
    }
    if levels < 1 || w < 1 || h < 1 || w.max(h) > max_size(bind) as i32 || (bind == 2 && d > max_size(bind) as i32) || (bind == 3 && d > MAX_LAYERS) {
        return err(c, INVALID_VALUE);
    }
    let Some(f) = format::fmt(internal).filter(|_| !matches!(internal, LUMINANCE | ALPHA | LUMINANCE_ALPHA | RGBA | RGB)) else { return err(c, INVALID_ENUM) };
    if levels as u32 > levels_for(w as u32, h as u32, if bind == 2 { d as u32 } else { 1 }) {
        return err(c, INVALID_OPERATION);
    }
    let (w, h, d) = (w as u32, h as u32, d as u32);
    let t = c.texs.get_mut(&id).expect("bound");
    t.images.clear();
    let faces = if bind == 1 { 6 } else { 1 };
    for l in 0..levels as u32 {
        for face in 0..faces {
            let dd = if bind == 2 { (d >> l).max(1) } else { d };
            t.images.insert((face, l), Image { w: (w >> l).max(1), h: (h >> l).max(1), d: dd, internal: f.internal });
        }
    }
    t.immutable = Some(levels as u32);
    t.alloc = Some(Alloc { w, h, layers: if bind == 1 { 6 } else if bind >= 2 { d } else { 1 }, internal, levels: levels as u32 });
    t.generation = super::next_gen();
    t.saved = Vec::new();
    Ret::Undef
}

/// copyTexImage2D / copyTexSubImage2D/3D: (sub, target, level, internal, xoff, yoff, zoff, x, y, w, h)
fn copy_tex_image(slot: usize, ctx: u32, c: &mut Ctx, a: &A) -> Ret {
    let (sub, target, level, internal) = (a.b(0), a.u(1), a.i(2), a.u(3));
    let (mut xo, mut yo, zo, mut x, mut y, mut w, mut h) = (a.i(4), a.i(5), a.i(6), a.i(7), a.i(8), a.i(9), a.i(10));
    let Some((bind, face)) = target_of(c, target).or_else(|| (c.v2 && matches!(target, TEXTURE_3D | TEXTURE_2D_ARRAY)).then(|| (bind_index(c, target).unwrap_or(0), 0))) else { return err(c, INVALID_ENUM) };
    let id = bound(c, bind);
    if id == 0 {
        return err(c, INVALID_OPERATION);
    }
    if level < 0 || w < 0 || h < 0 || xo < 0 || yo < 0 || zo < 0 || w.max(h) > max_size(bind) as i32 {
        return err(c, INVALID_VALUE);
    }
    let Some(read_fmt) = super::draw::read_format(c) else {
        let complete = status(c, c.read_fb) == FRAMEBUFFER_COMPLETE;
        return err(c, if complete { INVALID_OPERATION } else { INVALID_FRAMEBUFFER_OPERATION });
    };
    if super::pass::read_samples(c) > 0 {
        return err(c, INVALID_OPERATION);
    }
    // A framebuffer must not be copied into the image it reads.
    let source = c.fbs.get(&c.read_fb).and_then(|f| f.att.get(&f.read_buf));
    if source.is_some_and(|s| s.kind == TEXTURE && s.id == id && s.level == level as u32 && s.layer == if bind == 1 { face } else { zo as u32 }) {
        return err(c, INVALID_OPERATION);
    }
    if !c.v2 && !sub && level > 0 && !(w as u32 | 1 << 31).is_power_of_two() && w > 0 {
        return err(c, INVALID_VALUE);
    }
    let image = if sub {
        let Some(img) = c.texs[&id].images.get(&(face, level as u32)).copied() else { return err(c, INVALID_OPERATION) };
        if xo + w > img.w as i32 || yo + h > img.h as i32 || zo >= img.d.max(1) as i32 {
            return err(c, INVALID_VALUE);
        }
        img
    } else {
        if bind == 1 && w != h {
            return err(c, INVALID_VALUE);
        }
        let sized = match internal {
            RGBA | RGB | LUMINANCE | ALPHA | LUMINANCE_ALPHA => internal,
            x if c.v2 && format::fmt(x).is_some() => x,
            _ => return err(c, INVALID_ENUM),
        };
        let img = Image { w: w as u32, h: h as u32, d: 1, internal: match sized { RGBA => RGBA8, RGB => RGB8, x => x } };
        let t = c.texs.get_mut(&id).expect("bound");
        if t.immutable.is_some() {
            return err(c, INVALID_OPERATION);
        }
        t.images.insert((face, level as u32), img);
        realloc(t, bind);
        img
    };
    let Some(f) = format::fmt(image.internal) else { return err(c, INVALID_OPERATION) };
    if f.kind != read_fmt || (!c.v2 && matches!(f.internal, RGBA8 | ALPHA | LUMINANCE_ALPHA) && !c.attrs.alpha && c.read_fb == 0) {
        return err(c, INVALID_OPERATION);
    }
    if super::remote::on() {
        return Ret::Undef; // the broker copies
    }
    // copyTexSubImage leaves the texels of pixels outside the framebuffer as they are.
    if sub {
        let (fw, fh) = super::draw::read_size(slot, ctx, c);
        let (left, top) = (x.saturating_neg().max(0), y.saturating_neg().max(0));
        (xo, yo) = (xo.saturating_add(left), yo.saturating_add(top));
        (x, y) = (x.max(0), y.max(0));
        w = w.saturating_sub(left).min((fw as i32).saturating_sub(x));
        h = h.saturating_sub(top).min((fh as i32).saturating_sub(y));
        if w <= 0 || h <= 0 {
            return Ret::Undef;
        }
    }
    // The framebuffer region as RGBA8 (outside the framebuffer: zeros), converted.
    let rgba = super::draw::read_rgba(slot, ctx, c, x, y, w.max(0) as u32, h.max(0) as u32);
    let Some(client) = format::from_rgba(&rgba, RGBA, UNSIGNED_BYTE) else { return Ret::Undef };
    let u = format::Unpack { alignment: 1, ..Default::default() };
    let Some(texels) = format::convert(&f, RGBA, UNSIGNED_BYTE, &u, w as u32, h as u32, 1, &client) else { return Ret::Undef };
    let layer = if bind == 1 { face } else { zo.max(0) as u32 };
    out::upload(slot, ctx, c, id, level as u32, [xo as u32, yo as u32, layer], [w as u32, h as u32, 1], &texels);
    Ret::Undef
}

fn fb_target(c: &Ctx, target: u32) -> Option<u32> {
    match target {
        FRAMEBUFFER => Some(c.draw_fb),
        DRAW_FRAMEBUFFER if c.v2 => Some(c.draw_fb),
        READ_FRAMEBUFFER if c.v2 => Some(c.read_fb),
        _ => None,
    }
}

fn attachment_ok(c: &Ctx, at: u32) -> bool {
    let colors = if c.v2 || c.extensions.iter().any(|e| e == "WEBGL_draw_buffers") { 8 } else { 1 };
    (COLOR_ATTACHMENT0..COLOR_ATTACHMENT0 + colors).contains(&at) || matches!(at, DEPTH_ATTACHMENT | STENCIL_ATTACHMENT | DEPTH_STENCIL_ATTACHMENT)
}

/// framebufferTexture2D / framebufferTextureLayer (target, attachment, textarget | 0, texture,
/// level, layer) and framebufferRenderbuffer (target, attachment, RENDERBUFFER, renderbuffer).
fn attach(c: &mut Ctx, f: F, a: &A) -> Ret {
    let Some(fb) = fb_target(c, a.u(0)) else { return err(c, INVALID_ENUM) };
    let at = a.u(1);
    if !attachment_ok(c, at) {
        return err(c, INVALID_ENUM);
    }
    if fb == 0 {
        return err(c, INVALID_OPERATION);
    }
    let id = a.u(3);
    let att = if f == F::framebufferRenderbuffer {
        if a.u(2) != RENDERBUFFER {
            return err(c, INVALID_ENUM);
        }
        if id != 0 && !c.rbs.contains_key(&id) {
            return err(c, INVALID_OPERATION);
        }
        Att { kind: RENDERBUFFER, id, level: 0, layer: 0 }
    } else {
        let (level, layer) = (a.i(4), a.i(5));
        let layered = a.u(2) == 0;
        let face = if layered { None } else { target_of(c, a.u(2)).filter(|t| t.0 <= 1) };
        if !layered && face.is_none() {
            return err(c, INVALID_ENUM);
        }
        if id != 0 {
            let Some(t) = c.texs.get(&id) else { return err(c, INVALID_OPERATION) };
            let want = if layered { 0 } else if face.is_some_and(|f| f.0 == 1) { TEXTURE_CUBE_MAP } else { TEXTURE_2D };
            if layered && !matches!(t.target, TEXTURE_3D | TEXTURE_2D_ARRAY) || !layered && t.target != want {
                return err(c, INVALID_OPERATION);
            }
            if level < 0 || layer < 0 || (!c.v2 && level != 0) {
                return err(c, INVALID_VALUE);
            }
        }
        Att { kind: TEXTURE, id, level: level.max(0) as u32, layer: face.map_or(layer.max(0) as u32, |f| f.1) }
    };
    let fbo = c.fbs.get_mut(&fb).expect("bound");
    let set = |fbo: &mut Fb, k: u32| {
        if id == 0 {
            fbo.att.remove(&k);
        } else {
            fbo.att.insert(k, att);
        }
    };
    if at == DEPTH_STENCIL_ATTACHMENT {
        set(fbo, DEPTH_ATTACHMENT);
        set(fbo, STENCIL_ATTACHMENT);
        if !c.v2 {
            set(fbo, DEPTH_STENCIL_ATTACHMENT);
        }
    } else {
        set(fbo, at);
    }
    Ret::Undef
}

fn detach(c: &mut Ctx, kind: u32, id: u32) {
    for fb in c.fbs.values_mut() {
        fb.att.retain(|_, a| !(a.kind == kind && a.id == id));
    }
}

/// The image an attachment names: (format, w, h, samples).
pub fn att_image(c: &Ctx, a: &Att) -> Option<(format::Fmt, u32, u32, u32)> {
    if a.kind == RENDERBUFFER {
        let rb = c.rbs.get(&a.id)?;
        let internal = match rb.internal {
            RGBA4 | RGB5_A1 => RGBA8,
            RGB565 => RGB8,
            x => x,
        };
        return format::fmt(internal).filter(|_| rb.w > 0 && rb.h > 0).map(|f| (f, rb.w, rb.h, rb.samples));
    }
    let t = c.texs.get(&a.id)?;
    let face = if t.target == TEXTURE_CUBE_MAP { a.layer } else { 0 };
    let img = t.images.get(&(face, a.level))?;
    if img.w == 0 || img.h == 0 || (t.target != TEXTURE_CUBE_MAP && t.target != TEXTURE_2D && a.layer >= img.d) {
        return None;
    }
    format::fmt(img.internal).map(|f| (f, img.w, img.h, 0))
}

/// checkFramebufferStatus for framebuffer `fb` (0: the default one).
pub fn status(c: &Ctx, fb: u32) -> u32 {
    let Some(fbo) = c.fbs.get(&fb) else { return FRAMEBUFFER_COMPLETE };
    if fbo.att.is_empty() {
        return FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
    }
    let mut size = None;
    let mut samples = None;
    for (&k, a) in &fbo.att {
        let Some((f, w, h, s)) = att_image(c, a) else { return FRAMEBUFFER_INCOMPLETE_ATTACHMENT };
        let ok = match k {
            DEPTH_ATTACHMENT => matches!(f.kind, Kind::Depth | Kind::DepthStencil) && f.internal != STENCIL_INDEX8,
            STENCIL_ATTACHMENT => f.kind == Kind::DepthStencil,
            DEPTH_STENCIL_ATTACHMENT => f.kind == Kind::DepthStencil && f.internal != STENCIL_INDEX8,
            _ => f.renderable && !matches!(f.kind, Kind::Depth | Kind::DepthStencil) && (c.v2 || matches!(f.internal, RGBA8 | RGB8) || f.wgpu == vello::wgpu::TextureFormat::Rgba32Float && c.extensions.iter().any(|e| e == "WEBGL_color_buffer_float" || e == "OES_texture_float") || f.wgpu == vello::wgpu::TextureFormat::Rgba16Float && c.extensions.iter().any(|e| e == "EXT_color_buffer_half_float" || e == "OES_texture_half_float")),
        };
        if !ok {
            return FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
        }
        if *size.get_or_insert((w, h)) != (w, h) && !c.v2 {
            return FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
        }
        if *samples.get_or_insert(s) != s {
            return FRAMEBUFFER_INCOMPLETE_MULTISAMPLE;
        }
    }
    if !c.v2 {
        let (d, s, ds) = (fbo.att.contains_key(&DEPTH_ATTACHMENT), fbo.att.contains_key(&STENCIL_ATTACHMENT), fbo.att.contains_key(&DEPTH_STENCIL_ATTACHMENT));
        if d && s && !ds {
            return FRAMEBUFFER_UNSUPPORTED;
        }
    } else if let (Some(d), Some(s)) = (fbo.att.get(&DEPTH_ATTACHMENT), fbo.att.get(&STENCIL_ATTACHMENT)) {
        if d != s {
            return FRAMEBUFFER_UNSUPPORTED;
        }
    }
    FRAMEBUFFER_COMPLETE
}

fn attachment_param(c: &mut Ctx, a: &A) -> Ret {
    let Some(fb) = fb_target(c, a.u(0)) else { return err_null(c, INVALID_ENUM) };
    let (at, pname) = (a.u(1), a.u(2));
    if fb == 0 {
        if !c.v2 {
            return err_null(c, INVALID_OPERATION);
        }
        if !matches!(at, BACK | DEPTH | STENCIL) {
            return err_null(c, INVALID_ENUM);
        }
        let there = at == BACK || (at == DEPTH && c.attrs.depth) || (at == STENCIL && c.attrs.stencil);
        let bits = match at {
            BACK => [8, 8, 8, if c.attrs.alpha { 8 } else { 0 }, 0, 0],
            DEPTH => [0, 0, 0, 0, 24, 0],
            _ => [0, 0, 0, 0, 0, 8],
        };
        return match pname {
            FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => Ret::Num(if there { FRAMEBUFFER_DEFAULT } else { NONE } as f64),
            FRAMEBUFFER_ATTACHMENT_RED_SIZE..=FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE if there => Ret::Num(bits[(pname - FRAMEBUFFER_ATTACHMENT_RED_SIZE) as usize] as f64),
            FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE if there => Ret::Num(if at == STENCIL { UNSIGNED_INT } else { UNSIGNED_NORMALIZED } as f64),
            FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING if there => Ret::Num(LINEAR as f64),
            FRAMEBUFFER_ATTACHMENT_RED_SIZE..=FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE | FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE | FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => err_null(c, INVALID_OPERATION),
            _ => err_null(c, INVALID_ENUM),
        };
    }
    if !attachment_ok(c, at) {
        return err_null(c, INVALID_ENUM);
    }
    let fbo = &c.fbs[&fb];
    if at == DEPTH_STENCIL_ATTACHMENT && c.v2 && (pname == FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE || fbo.att.get(&DEPTH_ATTACHMENT) != fbo.att.get(&STENCIL_ATTACHMENT)) {
        return err_null(c, INVALID_OPERATION);
    }
    let key = if at == DEPTH_STENCIL_ATTACHMENT && c.v2 { DEPTH_ATTACHMENT } else { at };
    let Some(att) = fbo.att.get(&key).copied() else {
        return match pname {
            FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => Ret::Num(NONE as f64),
            FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => Ret::Null,
            _ => err_null(c, if c.v2 { INVALID_OPERATION } else { INVALID_ENUM }),
        };
    };
    let img = att_image(c, &att);
    match pname {
        FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => Ret::Num(att.kind as f64),
        FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => Ret::List(vec![att.kind as f64, att.id as f64]),
        FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL if att.kind == TEXTURE => Ret::Num(att.level as f64),
        FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE if att.kind == TEXTURE => {
            let cube = c.texs.get(&att.id).is_some_and(|t| t.target == TEXTURE_CUBE_MAP);
            Ret::Num(if cube { TEXTURE_CUBE_MAP_POSITIVE_X + att.layer } else { 0 } as f64)
        }
        FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER if att.kind == TEXTURE && c.v2 => Ret::Num(att.layer as f64),
        FRAMEBUFFER_ATTACHMENT_RED_SIZE..=FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE if c.v2 => {
            let bits = img.map_or([0; 6], |(f, ..)| bits_of(f.internal, Some(f)));
            Ret::Num(bits[(pname - FRAMEBUFFER_ATTACHMENT_RED_SIZE) as usize] as f64)
        }
        FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE if c.v2 => Ret::Num(match img.map(|i| i.0.kind) {
            Some(Kind::Int) => INT,
            Some(Kind::Uint) => UNSIGNED_INT,
            Some(Kind::Depth | Kind::DepthStencil) if at == STENCIL_ATTACHMENT => UNSIGNED_INT,
            _ => if img.is_some_and(|i| matches!(i.0.wgpu, vello::wgpu::TextureFormat::Rgba32Float | vello::wgpu::TextureFormat::Rgba16Float | vello::wgpu::TextureFormat::R32Float | vello::wgpu::TextureFormat::Rg32Float | vello::wgpu::TextureFormat::R16Float | vello::wgpu::TextureFormat::Rg16Float | vello::wgpu::TextureFormat::Depth32Float)) { FLOAT } else { UNSIGNED_NORMALIZED },
        } as f64),
        FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING if c.v2 => Ret::Num(if img.is_some_and(|i| i.0.wgpu == vello::wgpu::TextureFormat::Rgba8UnormSrgb) { SRGB } else { LINEAR } as f64),
        _ => err_null(c, INVALID_ENUM),
    }
}
