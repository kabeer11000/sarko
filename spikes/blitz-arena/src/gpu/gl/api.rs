//! GL entry points (op 1003 carries `F` by number; webgl.js gets `NAMES`): argument
//! validation and state changes for state, buffers, vertex arrays, programs, draws and queries.
//! Textures, framebuffers and renderbuffers: api_tex.rs; queries of state: params.rs.

use super::k::*;
use super::{cap_bit, draw, program, Ctx, Prog, Shader};
use crate::engine::Root;
use crate::js::{Arg, Ret};

macro_rules! fns {
    ($($n:ident),* $(,)?) => {
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum F { $($n),* }
        pub const NAMES: &[&str] = &[$(stringify!($n)),*];
        pub const ALL: &[F] = &[$(F::$n),*];
    };
}

fns!(
    activeTexture, blendColor, blendEquationSeparate, blendFuncSeparate, clearColor, clearDepth, clearStencil, colorMask,
    cullFace, depthFunc, depthMask, depthRange, enable, disable, isEnabled, frontFace, hint, lineWidth, pixelStorei,
    polygonOffset, sampleCoverage, scissor, stencilFuncSeparate, stencilMaskSeparate, stencilOpSeparate, viewport,
    getError, finish, flush, getParameter, getExtension, getSupportedExtensions, resize,
    createBuffer, deleteBuffer, bindBuffer, isBuffer, bufferData, bufferSubData, copyBufferSubData, getBufferSubData,
    bindBufferBase, bindBufferRange, getBufferParameter, getIndexedParameter,
    createVertexArray, deleteVertexArray, bindVertexArray, isVertexArray, enableVertexAttribArray, disableVertexAttribArray,
    vertexAttribPointer, vertexAttribDivisor, vertexAttrib, getVertexAttrib,
    createShader, deleteShader, shaderSource, compileShader, getShaderParameter, getShaderInfoLog, getShaderSource, isShader,
    createProgram, deleteProgram, attachShader, detachShader, linkProgram, useProgram, validateProgram, getProgramParameter,
    getProgramInfoLog, isProgram, getAttachedShaders, bindAttribLocation, getAttribLocation, getActiveAttrib, getActiveUniform,
    getUniformLocation, uniform, getUniform, getShaderPrecisionFormat, getUniformBlockIndex, uniformBlockBinding,
    getActiveUniformBlockParameter, getActiveUniformBlockName, getUniformIndices, getActiveUniforms, getFragDataLocation,
    clear, drawArrays, drawElements, readPixels,
    createQuery, deleteQuery, isQuery, beginQuery, endQuery, getQuery, getQueryParameter,
    fenceSync, deleteSync, isSync, clientWaitSync, getSyncParameter,
    createTexture, deleteTexture, bindTexture, isTexture, texParameter, getTexParameter, texImage, texStorage, copyTexImage,
    generateMipmap, createSampler, deleteSampler, bindSampler, isSampler, samplerParameter, getSamplerParameter,
    createFramebuffer, deleteFramebuffer, bindFramebuffer, isFramebuffer, framebufferTexture, framebufferRenderbuffer,
    checkFramebufferStatus, getFramebufferAttachmentParameter, drawBuffers, readBuffer, blitFramebuffer, clearBuffer,
    createRenderbuffer, deleteRenderbuffer, bindRenderbuffer, isRenderbuffer, renderbufferStorage, getRenderbufferParameter,
    getInternalformatParameter, synthError,
);

pub struct A<'a>(pub &'a [Arg]);

impl A<'_> {
    pub fn n(&self, i: usize) -> f64 {
        self.0.get(i).map_or(0.0, Arg::num)
    }
    pub fn u(&self, i: usize) -> u32 {
        let v = self.n(i);
        if v < 0.0 { 0 } else { v as u32 }
    }
    pub fn i(&self, i: usize) -> i32 {
        self.n(i) as i32
    }
    pub fn b(&self, i: usize) -> bool {
        self.n(i) != 0.0
    }
    pub fn f(&self, i: usize) -> f32 {
        self.n(i) as f32
    }
    pub fn s(&self, i: usize) -> &str {
        self.0.get(i).map_or("", Arg::str)
    }
    pub fn bytes(&self, i: usize) -> &[u8] {
        self.0.get(i).map_or(&[], Arg::bytes)
    }
    pub fn bytes_mut(&self, i: usize) -> &mut [u8] {
        self.0.get(i).map_or(&mut [], Arg::bytes_mut)
    }
    pub fn none(&self, i: usize) -> bool {
        self.0.get(i).is_none_or(Arg::is_none)
    }
}

fn cmp_func(f: u32) -> bool {
    (NEVER..=ALWAYS).contains(&f)
}

fn stencil_op(o: u32) -> bool {
    matches!(o, KEEP | ZERO | REPLACE | INCR | DECR | INVERT | INCR_WRAP | DECR_WRAP)
}

fn blend_factor(f: u32, dst: bool, v2: bool) -> bool {
    matches!(f, ZERO | ONE | SRC_COLOR | ONE_MINUS_SRC_COLOR | DST_COLOR | ONE_MINUS_DST_COLOR | SRC_ALPHA | ONE_MINUS_SRC_ALPHA | DST_ALPHA | ONE_MINUS_DST_ALPHA | CONSTANT_COLOR | ONE_MINUS_CONSTANT_COLOR | CONSTANT_ALPHA | ONE_MINUS_CONSTANT_ALPHA)
        || (f == SRC_ALPHA_SATURATE && (!dst || v2))
}

/// Buffer binding point for a target, or None (INVALID_ENUM).
fn buffer_slot(c: &mut Ctx, target: u32) -> Option<&mut u32> {
    match target {
        ARRAY_BUFFER => Some(&mut c.array_buffer),
        ELEMENT_ARRAY_BUFFER => Some(&mut c.vao_mut().element),
        COPY_READ_BUFFER | COPY_WRITE_BUFFER | PIXEL_PACK_BUFFER | PIXEL_UNPACK_BUFFER | UNIFORM_BUFFER | TRANSFORM_FEEDBACK_BUFFER if c.v2 => Some(c.generic.entry(target).or_insert(0)),
        _ => None,
    }
}

pub fn bound_buffer(c: &mut Ctx, target: u32) -> Option<u32> {
    buffer_slot(c, target).map(|s| *s)
}

pub fn call(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, f: usize, args: &[Arg]) -> Ret {
    let Some(&f) = ALL.get(f) else { return Ret::Undef };
    let a = A(args);
    if c.lost && f != F::getError {
        return match f {
            F::isEnabled | F::isBuffer | F::isProgram | F::isShader | F::isTexture | F::isFramebuffer | F::isRenderbuffer | F::isVertexArray | F::isSampler | F::isQuery | F::isSync => Ret::Bool(false),
            _ => Ret::Null,
        };
    }
    if let Some(r) = super::api_tex::call(p, slot, ctx, c, f, &a) {
        return r;
    }
    if let Some(r) = super::params::call(c, f, &a) {
        return r;
    }
    let r = &mut c.raster;
    match f {
        F::activeTexture => {
            let u = a.u(0).wrapping_sub(TEXTURE0);
            if u as usize >= super::MAX_UNITS {
                c.error(INVALID_ENUM);
            } else {
                c.active_unit = u;
            }
        }
        F::blendColor => r.blend_color = [a.f(0), a.f(1), a.f(2), a.f(3)].map(|v| v.clamp(0.0, 1.0)),
        F::blendEquationSeparate => {
            let minmax = c.v2 || c.extensions.iter().any(|e| e == "EXT_blend_minmax");
            let ok = |m| matches!(m, FUNC_ADD | FUNC_SUBTRACT | FUNC_REVERSE_SUBTRACT) || (minmax && matches!(m, MIN | MAX));
            if ok(a.u(0)) && ok(a.u(1)) {
                c.raster.blend_eq = [a.u(0), a.u(1)];
            } else {
                c.error(INVALID_ENUM);
            }
        }
        F::blendFuncSeparate => {
            let fs = [a.u(0), a.u(1), a.u(2), a.u(3)];
            if !(0..4).all(|i| blend_factor(fs[i], i % 2 == 1, c.v2)) {
                return err(c, INVALID_ENUM);
            }
            let constant = |x: u32| matches!(x, CONSTANT_COLOR | ONE_MINUS_CONSTANT_COLOR);
            let alpha = |x: u32| matches!(x, CONSTANT_ALPHA | ONE_MINUS_CONSTANT_ALPHA);
            if (constant(fs[0]) && alpha(fs[1])) || (alpha(fs[0]) && constant(fs[1])) {
                return err(c, INVALID_OPERATION);
            }
            c.raster.blend_func = fs;
        }
        F::clearColor => r.clear_color = [a.f(0), a.f(1), a.f(2), a.f(3)],
        F::clearDepth => r.clear_depth = a.f(0).clamp(0.0, 1.0),
        F::clearStencil => r.clear_stencil = a.i(0),
        F::colorMask => r.color_mask = [a.b(0), a.b(1), a.b(2), a.b(3)],
        F::cullFace => match a.u(0) {
            FRONT | BACK | FRONT_AND_BACK => r.cull_face = a.u(0),
            _ => c.error(INVALID_ENUM),
        },
        F::depthFunc => {
            if cmp_func(a.u(0)) {
                r.depth_func = a.u(0)
            } else {
                c.error(INVALID_ENUM)
            }
        }
        F::depthMask => r.depth_mask = a.b(0),
        F::depthRange => {
            if a.f(0) > a.f(1) {
                return err(c, INVALID_OPERATION);
            }
            c.raster.depth_range = [a.f(0).clamp(0.0, 1.0), a.f(1).clamp(0.0, 1.0)];
        }
        F::enable | F::disable => match cap_bit(a.u(0)).filter(|_| c.v2 || a.u(0) != RASTERIZER_DISCARD) {
            Some(b) if f == F::enable => r.caps |= b,
            Some(b) => r.caps &= !b,
            None => c.error(INVALID_ENUM),
        },
        F::isEnabled => {
            return match cap_bit(a.u(0)).filter(|_| c.v2 || a.u(0) != RASTERIZER_DISCARD) {
                Some(b) => Ret::Bool(r.caps & b != 0),
                None => {
                    c.error(INVALID_ENUM);
                    Ret::Bool(false)
                }
            }
        }
        F::frontFace => match a.u(0) {
            CW | CCW => r.front_face = a.u(0),
            _ => c.error(INVALID_ENUM),
        },
        F::hint => match (a.u(0), a.u(1)) {
            (GENERATE_MIPMAP_HINT, DONT_CARE | FASTEST | NICEST) => {
                c.hints.insert(a.u(0), a.u(1));
            }
            (FRAGMENT_SHADER_DERIVATIVE_HINT, DONT_CARE | FASTEST | NICEST) if c.v2 => {
                c.hints.insert(a.u(0), a.u(1));
            }
            (_, DONT_CARE | FASTEST | NICEST) => c.error(INVALID_ENUM),
            _ => c.error(INVALID_ENUM),
        },
        F::lineWidth => {
            if a.f(0) <= 0.0 || a.f(0).is_nan() {
                c.error(INVALID_VALUE)
            } else {
                r.line_width = a.f(0)
            }
        }
        F::pixelStorei => pixel_store(c, a.u(0), a.i(1)),
        F::polygonOffset => r.polygon_offset = [a.f(0), a.f(1)],
        F::sampleCoverage => r.sample_coverage = (a.f(0).clamp(0.0, 1.0), a.b(1)),
        F::scissor | F::viewport => {
            if a.i(2) < 0 || a.i(3) < 0 {
                return err(c, INVALID_VALUE);
            }
            let v = [a.i(0), a.i(1), a.i(2).min(32767), a.i(3).min(32767)];
            if f == F::scissor { r.scissor = v } else { r.viewport = v }
        }
        F::stencilFuncSeparate => {
            if !cmp_func(a.u(1)) {
                return err(c, INVALID_ENUM);
            }
            for face in faces(a.u(0)).unwrap_or_default() {
                let s = &mut c.raster.stencil[face];
                (s.func, s.reference, s.mask) = (a.u(1), a.i(2), a.u(3));
            }
            if faces(a.u(0)).is_none() {
                c.error(INVALID_ENUM)
            }
        }
        F::stencilMaskSeparate => match faces(a.u(0)) {
            Some(fs) => fs.into_iter().for_each(|i| c.raster.stencil[i].writemask = a.u(1)),
            None => c.error(INVALID_ENUM),
        },
        F::stencilOpSeparate => {
            if !(stencil_op(a.u(1)) && stencil_op(a.u(2)) && stencil_op(a.u(3))) {
                return err(c, INVALID_ENUM);
            }
            match faces(a.u(0)) {
                Some(fs) => fs.into_iter().for_each(|i| {
                    let s = &mut c.raster.stencil[i];
                    (s.fail, s.zfail, s.zpass) = (a.u(1), a.u(2), a.u(3));
                }),
                None => c.error(INVALID_ENUM),
            }
        }
        F::synthError => c.error(a.u(0)),
        F::getError => {
            let e = c.err;
            c.err = NO_ERROR;
            return Ret::Num(e as f64);
        }
        F::finish | F::flush => super::out::flush(slot, ctx, c, f == F::finish),
        F::resize => {
            let size = (a.u(0).min(8192), a.u(1).min(8192));
            if size != c.size {
                c.size = size;
                c.needs_clear = true;
            }
        }
        // Buffers.
        F::createBuffer => return new(c, |c, id| { let _ = c.bufs.insert(id, Default::default()); }),
        F::deleteBuffer => {
            let id = a.u(0);
            if c.bufs.remove(&id).is_some() {
                c.dropped = true;
                if c.array_buffer == id {
                    c.array_buffer = 0;
                }
                for v in c.vaos.values_mut() {
                    if v.element == id {
                        v.element = 0;
                    }
                    v.attrs.iter_mut().filter(|x| x.buf == id).for_each(|x| x.buf = 0);
                }
                c.generic.values_mut().filter(|b| **b == id).for_each(|b| *b = 0);
                c.ubo.iter_mut().filter(|b| b.0 == id).for_each(|b| *b = (0, 0, 0));
            }
        }
        F::bindBuffer => bind_buffer(c, a.u(0), a.u(1)),
        F::isBuffer => return Ret::Bool(c.bufs.get(&a.u(0)).is_some_and(|b| b.kind != 0)),
        F::bufferData => buffer_data(c, &a),
        F::bufferSubData => buffer_sub_data(slot, ctx, c, &a),
        F::copyBufferSubData => copy_buffer(slot, ctx, c, &a),
        F::getBufferSubData => {
            let Some(id) = bound_buffer(c, a.u(0)).filter(|&b| b != 0) else { return err_null(c, INVALID_OPERATION) };
            let (off, len) = (a.n(1) as usize, a.n(2) as usize);
            super::out::shadow(slot, ctx, c, id);
            let data = &c.bufs[&id].data;
            return match data.get(off..off + len) {
                Some(d) => Ret::Bytes(d.to_vec()),
                None => err_null(c, INVALID_VALUE),
            };
        }
        F::bindBufferBase | F::bindBufferRange => {
            let (target, index, buf) = (a.u(0), a.u(1) as usize, a.u(2));
            if target != UNIFORM_BUFFER && target != TRANSFORM_FEEDBACK_BUFFER {
                return err(c, INVALID_ENUM);
            }
            if buf != 0 && !c.bufs.contains_key(&buf) {
                return err(c, INVALID_OPERATION);
            }
            let (off, size) = if f == F::bindBufferRange { (a.n(3) as u64, a.n(4) as u64) } else { (0, 0) };
            if f == F::bindBufferRange && buf != 0 && (size == 0 || off % 256 != 0 && target == UNIFORM_BUFFER) {
                return err(c, INVALID_VALUE);
            }
            if target == UNIFORM_BUFFER {
                let Some(b) = c.ubo.get_mut(index) else { return err(c, INVALID_VALUE) };
                *b = (buf, off, size);
            } else if index >= 4 {
                return err(c, INVALID_VALUE);
            }
            bind_buffer(c, target, buf);
        }
        // Vertex arrays and attributes.
        F::createVertexArray => return new(c, |c, id| { let _ = c.vaos.insert(id, Default::default()); }),
        F::deleteVertexArray => {
            if a.u(0) != 0 && c.vaos.remove(&a.u(0)).is_some() && c.vao == a.u(0) {
                c.vao = 0;
            }
        }
        F::bindVertexArray => {
            if a.u(0) != 0 && !c.vaos.contains_key(&a.u(0)) {
                return err(c, INVALID_OPERATION);
            }
            c.vao = a.u(0);
            c.vao_mut().bound = true;
        }
        F::isVertexArray => return Ret::Bool(a.u(0) != 0 && c.vaos.get(&a.u(0)).is_some_and(|v| v.bound)),
        F::enableVertexAttribArray | F::disableVertexAttribArray => {
            let i = a.u(0) as usize;
            if i >= super::MAX_ATTRIBS {
                return err(c, INVALID_VALUE);
            }
            c.vao_mut().attrs[i].enabled = f == F::enableVertexAttribArray;
        }
        F::vertexAttribPointer => attrib_pointer(c, &a),
        F::vertexAttribDivisor => {
            let i = a.u(0) as usize;
            if i >= super::MAX_ATTRIBS {
                return err(c, INVALID_VALUE);
            }
            c.vao_mut().attrs[i].divisor = a.u(1);
        }
        F::vertexAttrib => {
            // (index, kind FLOAT/INT/UNSIGNED_INT, x, y, z, w)
            let i = a.u(0) as usize;
            if i >= super::MAX_ATTRIBS {
                return err(c, INVALID_VALUE);
            }
            c.const_attrs[i] = [a.f(2), a.f(3), a.f(4), a.f(5)];
            c.const_kinds[i] = a.u(1);
        }
        // Shaders and programs.
        F::createShader => {
            let kind = a.u(0);
            if kind != VERTEX_SHADER && kind != FRAGMENT_SHADER {
                return err_null(c, INVALID_ENUM);
            }
            return new(c, |c, id| { let _ = c.shaders.insert(id, Shader { kind, src: String::new(), compiled: false, log: String::new(), deleted: false, attached: 0 }); });
        }
        F::deleteShader => {
            if let Some(s) = c.shaders.get_mut(&a.u(0)) {
                s.deleted = true;
                if s.attached == 0 {
                    c.shaders.remove(&a.u(0));
                }
            }
        }
        F::shaderSource => match c.shaders.get_mut(&a.u(0)) {
            Some(s) => s.src = a.s(1).to_string(),
            None => c.error(INVALID_VALUE),
        },
        F::compileShader => {
            if !c.shaders.contains_key(&a.u(0)) {
                return err(c, INVALID_VALUE);
            }
            program::compile(c, a.u(0));
        }
        F::getShaderInfoLog => return c.shaders.get(&a.u(0)).map_or(Ret::Null, |s| Ret::Str(s.log.clone())),
        F::getShaderSource => return c.shaders.get(&a.u(0)).map_or(Ret::Null, |s| Ret::Str(s.src.clone())),
        F::isShader => return Ret::Bool(c.shaders.get(&a.u(0)).is_some_and(|s| !s.deleted)),
        F::createProgram => return new(c, |c, id| { let _ = c.progs.insert(id, Prog::default()); }),
        F::deleteProgram => {
            let id = a.u(0);
            if let Some(p) = c.progs.get_mut(&id) {
                p.deleted = true;
                if c.program != id {
                    remove_program(c, id);
                }
            }
        }
        F::attachShader | F::detachShader => {
            let (pid, sid) = (a.u(0), a.u(1));
            let (Some(p), Some(s)) = (c.progs.get(&pid), c.shaders.get(&sid)) else { return err(c, INVALID_VALUE) };
            let has = p.shaders.contains(&sid);
            let same = p.shaders.iter().any(|x| *x != sid && c.shaders.get(x).is_some_and(|o| o.kind == s.kind));
            if f == F::attachShader {
                if has || same {
                    return err(c, INVALID_OPERATION);
                }
                c.progs.get_mut(&pid).expect("checked").shaders.push(sid);
                c.shaders.get_mut(&sid).expect("checked").attached += 1;
            } else {
                if !has {
                    return err(c, INVALID_OPERATION);
                }
                c.progs.get_mut(&pid).expect("checked").shaders.retain(|x| *x != sid);
                let s = c.shaders.get_mut(&sid).expect("checked");
                s.attached -= 1;
                if s.deleted && s.attached == 0 {
                    c.shaders.remove(&sid);
                }
            }
        }
        F::linkProgram => {
            if !c.progs.contains_key(&a.u(0)) {
                return err(c, INVALID_VALUE);
            }
            program::link(c, a.u(0));
        }
        F::useProgram => {
            let id = a.u(0);
            if id != 0 && !c.progs.get(&id).is_some_and(|p| p.link_ok) {
                return err(c, INVALID_OPERATION);
            }
            let old = c.program;
            c.program = id;
            if old != id && c.progs.get(&old).is_some_and(|p| p.deleted) {
                remove_program(c, old);
            }
        }
        F::validateProgram => {
            if let Some(p) = c.progs.get_mut(&a.u(0)) {
                p.validated = p.link_ok;
            }
        }
        F::getProgramInfoLog => return c.progs.get(&a.u(0)).map_or(Ret::Null, |p| Ret::Str(p.log.clone())),
        F::isProgram => return Ret::Bool(c.progs.get(&a.u(0)).is_some_and(|p| !p.deleted)),
        F::getAttachedShaders => return c.progs.get(&a.u(0)).map_or(Ret::Null, |p| Ret::List(p.shaders.iter().map(|&s| s as f64).collect())),
        F::bindAttribLocation => {
            let name = a.s(2);
            if a.u(1) as usize >= super::MAX_ATTRIBS {
                return err(c, INVALID_VALUE);
            }
            if name.starts_with("gl_") || name.starts_with("webgl_") {
                return err(c, INVALID_OPERATION);
            }
            match c.progs.get_mut(&a.u(0)) {
                Some(p) => drop(p.binds.insert(name.to_string(), a.u(1))),
                None => c.error(INVALID_VALUE),
            }
        }
        F::getAttribLocation => {
            let l = c.progs.get(&a.u(0)).and_then(|p| p.linked.as_ref()).and_then(|l| l.attribs.iter().find(|x| x.0 == a.s(1)).map(|x| x.3 as f64));
            return Ret::Num(l.unwrap_or(-1.0));
        }
        F::getUniformLocation => {
            let Some(l) = c.progs.get(&a.u(0)).and_then(|p| p.linked.as_ref()) else { return err_null(c, INVALID_OPERATION) };
            return program::location(l, a.s(1)).map_or(Ret::Null, |(i, e)| Ret::List(vec![l.generation as f64, i as f64, e as f64]));
        }
        F::uniform => {
            // (program, generation, index, element, base type, cols, rows, transpose, values as u32 LE)
            if a.u(0) != c.program || c.progs.get(&a.u(0)).and_then(|p| p.linked.as_ref()).is_none_or(|l| l.generation != a.u(1)) {
                return err(c, INVALID_OPERATION);
            }
            let vals: Vec<u32> = a.bytes(8).chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            program::set_uniform(c, a.u(0), a.u(2), a.u(3), a.u(4), a.u(5), a.u(6), a.b(7), &vals);
        }
        F::getUniform => {
            let Some(l) = c.progs.get(&a.u(0)).and_then(|p| p.linked.as_ref()).filter(|l| l.generation == a.u(1)) else { return err_null(c, INVALID_OPERATION) };
            return match program::get_uniform(l, a.u(2), a.u(3)) {
                Some((ty, v)) => {
                    let mut out = vec![ty as f64];
                    out.extend(v);
                    Ret::List(out)
                }
                None => Ret::Null,
            };
        }
        F::clear => draw::clear(slot, ctx, c, a.u(0)),
        F::drawArrays => draw::draw(slot, ctx, c, &a, false),
        F::drawElements => draw::draw(slot, ctx, c, &a, true),
        F::readPixels => return draw::read_pixels(slot, ctx, c, &a),
        // Queries and syncs: the GPU is waited for when results are read, so they are always
        // available; occlusion answers "any samples passed" as true (ponytail).
        F::createQuery => return new(c, |c, id| { let _ = c.queries.insert(id, 0); }),
        F::deleteQuery => drop(c.queries.remove(&a.u(0))),
        F::isQuery => return Ret::Bool(c.queries.get(&a.u(0)).is_some_and(|t| *t != 0)),
        F::beginQuery => match c.queries.get_mut(&a.u(1)) {
            Some(t) => *t = a.u(0),
            None => c.error(INVALID_OPERATION),
        },
        F::endQuery | F::getQuery => {}
        F::getQueryParameter => {
            return match a.u(1) {
                QUERY_RESULT_AVAILABLE => Ret::Bool(true),
                QUERY_RESULT => Ret::Num(1.0),
                _ => err_null(c, INVALID_ENUM),
            }
        }
        F::fenceSync => {
            super::out::flush(slot, ctx, c, false);
            return new(c, |c, id| { let _ = c.syncs.insert(id, ()); });
        }
        F::deleteSync => drop(c.syncs.remove(&a.u(0))),
        F::isSync => return Ret::Bool(c.syncs.contains_key(&a.u(0))),
        F::clientWaitSync => return Ret::Num(ALREADY_SIGNALED as f64),
        F::getSyncParameter => {
            return match a.u(1) {
                OBJECT_TYPE => Ret::Num(SYNC_FENCE as f64),
                SYNC_STATUS => Ret::Num(SIGNALED as f64),
                SYNC_CONDITION => Ret::Num(SYNC_GPU_COMMANDS_COMPLETE as f64),
                SYNC_FLAGS => Ret::Num(0.0),
                _ => err_null(c, INVALID_ENUM),
            }
        }
        _ => {}
    }
    Ret::Undef
}

fn faces(face: u32) -> Option<Vec<usize>> {
    match face {
        FRONT => Some(vec![0]),
        BACK => Some(vec![1]),
        FRONT_AND_BACK => Some(vec![0, 1]),
        _ => None,
    }
}

pub fn err(c: &mut Ctx, e: u32) -> Ret {
    c.error(e);
    Ret::Undef
}

pub fn err_null(c: &mut Ctx, e: u32) -> Ret {
    c.error(e);
    Ret::Null
}

pub fn new(c: &mut Ctx, insert: impl FnOnce(&mut Ctx, u32)) -> Ret {
    let id = c.new_id();
    insert(c, id);
    Ret::Num(id as f64)
}

fn remove_program(c: &mut Ctx, id: u32) {
    if let Some(p) = c.progs.remove(&id) {
        c.dropped = true;
        for s in p.shaders {
            if let Some(sh) = c.shaders.get_mut(&s) {
                sh.attached -= 1;
                if sh.deleted && sh.attached == 0 {
                    c.shaders.remove(&s);
                }
            }
        }
    }
}

fn pixel_store(c: &mut Ctx, pname: u32, v: i32) {
    let align = |v: i32| matches!(v, 1 | 2 | 4 | 8);
    let (u, p) = (&mut c.unpack, &mut c.pack);
    match pname {
        UNPACK_ALIGNMENT if align(v) => u.alignment = v as u32,
        PACK_ALIGNMENT if align(v) => p.alignment = v as u32,
        UNPACK_ALIGNMENT | PACK_ALIGNMENT => c.error(INVALID_VALUE),
        UNPACK_FLIP_Y_WEBGL => u.flip_y = v != 0,
        UNPACK_PREMULTIPLY_ALPHA_WEBGL => u.premultiply = v != 0,
        UNPACK_COLORSPACE_CONVERSION_WEBGL if v as u32 == BROWSER_DEFAULT_WEBGL || v == 0 => {}
        _ if v < 0 && c.v2 => c.error(INVALID_VALUE),
        UNPACK_ROW_LENGTH if c.v2 => u.row_length = v as u32,
        UNPACK_IMAGE_HEIGHT if c.v2 => u.image_height = v as u32,
        UNPACK_SKIP_PIXELS if c.v2 => u.skip_pixels = v as u32,
        UNPACK_SKIP_ROWS if c.v2 => u.skip_rows = v as u32,
        UNPACK_SKIP_IMAGES if c.v2 => u.skip_images = v as u32,
        PACK_ROW_LENGTH if c.v2 => p.row_length = v as u32,
        PACK_SKIP_PIXELS if c.v2 => p.skip_pixels = v as u32,
        PACK_SKIP_ROWS if c.v2 => p.skip_rows = v as u32,
        _ => c.error(INVALID_ENUM),
    }
}

fn bind_buffer(c: &mut Ctx, target: u32, id: u32) {
    let v2 = c.v2;
    if id != 0 {
        let Some(b) = c.bufs.get_mut(&id) else { return c.error(INVALID_OPERATION) };
        // WebGL: element array buffers never serve other targets and vice versa (the copy
        // targets may bind either in WebGL 2).
        let want = if target == ELEMENT_ARRAY_BUFFER { 1 } else { 2 };
        let neutral = v2 && matches!(target, COPY_READ_BUFFER | COPY_WRITE_BUFFER);
        if b.kind != 0 && b.kind != want && !neutral {
            return c.error(INVALID_OPERATION);
        }
        if b.kind == 0 {
            b.kind = want;
        }
    }
    match buffer_slot(c, target) {
        Some(s) => *s = id,
        None => c.error(INVALID_ENUM),
    }
}

fn usage_ok(c: &Ctx, u: u32) -> bool {
    matches!(u, STREAM_DRAW | STATIC_DRAW | DYNAMIC_DRAW) || (c.v2 && matches!(u, STREAM_READ | STREAM_COPY | STATIC_READ | STATIC_COPY | DYNAMIC_READ | DYNAMIC_COPY))
}

/// `n` zero bytes, or None where the allocation fails: the page picks the size, and a failed
/// plain allocation would end the process.
pub fn zeros(n: usize) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, 0);
    Some(v)
}

/// bufferData(target, data | null, size, usage)
fn buffer_data(c: &mut Ctx, a: &A) {
    let target = a.u(0);
    let Some(id) = bound_buffer(c, target) else { return c.error(INVALID_ENUM) };
    if !usage_ok(c, a.u(3)) {
        return c.error(INVALID_ENUM);
    }
    if a.n(2) < 0.0 {
        return c.error(INVALID_VALUE);
    }
    if id == 0 {
        return c.error(INVALID_OPERATION);
    }
    let away = super::remote::on();
    let b = c.bufs.get_mut(&id).expect("bound buffers exist");
    let len = if a.none(1) { a.n(2) as usize } else { a.bytes(1).len() };
    b.usage = a.u(3);
    b.rev += 1;
    if away {
        b.size = len;
        return;
    }
    if len > 0 && len == b.data.len() {
        // Per-frame updates: same memory, same GPU buffer.
        if a.none(1) { b.data.fill(0) } else { b.data.copy_from_slice(a.bytes(1)) }
        b.dirty = Some((0, len));
        return;
    }
    if a.none(1) {
        let Some(z) = zeros(len) else { return c.error(OUT_OF_MEMORY) };
        b.data = z;
    } else {
        b.data = a.bytes(1).to_vec();
    }
    b.size = len;
    b.ver += 1;
    b.dirty = None;
}

/// bufferSubData(target, offset, data)
fn buffer_sub_data(slot: usize, ctx: u32, c: &mut Ctx, a: &A) {
    let Some(id) = bound_buffer(c, a.u(0)) else { return c.error(INVALID_ENUM) };
    if a.n(1) < 0.0 {
        return c.error(INVALID_VALUE);
    }
    if id == 0 {
        return c.error(INVALID_OPERATION);
    }
    let (off, d) = (a.n(1) as usize, a.bytes(2));
    let b = c.bufs.get_mut(&id).expect("bound buffers exist");
    if off + d.len() > b.size {
        return c.error(INVALID_VALUE);
    }
    if super::remote::on() {
        return;
    }
    super::out::shadow(slot, ctx, c, id);
    let b = c.bufs.get_mut(&id).expect("bound buffers exist");
    b.data[off..off + d.len()].copy_from_slice(d);
    let (s, e) = b.dirty.unwrap_or((off, off + d.len()));
    b.dirty = Some((s.min(off), e.max(off + d.len())));
    b.rev += 1;
}

/// copyBufferSubData(read target, write target, read offset, write offset, size): on the shadows.
fn copy_buffer(slot: usize, ctx: u32, c: &mut Ctx, a: &A) {
    let (Some(r), Some(w)) = (bound_buffer(c, a.u(0)), bound_buffer(c, a.u(1))) else { return c.error(INVALID_ENUM) };
    if r == 0 || w == 0 {
        return c.error(INVALID_OPERATION);
    }
    let (ro, wo, n) = (a.n(2), a.n(3), a.n(4));
    if ro < 0.0 || wo < 0.0 || n < 0.0 {
        return c.error(INVALID_VALUE);
    }
    if c.bufs[&r].kind != c.bufs[&w].kind {
        return c.error(INVALID_OPERATION);
    }
    let (ro, wo, n) = (ro as usize, wo as usize, n as usize);
    if ro + n > c.bufs[&r].size || wo + n > c.bufs[&w].size || r == w && ro.max(wo) < ro.min(wo) + n {
        return c.error(INVALID_VALUE);
    }
    if super::remote::on() {
        return;
    }
    super::out::shadow(slot, ctx, c, r);
    super::out::shadow(slot, ctx, c, w);
    let src = c.bufs[&r].data[ro..ro + n].to_vec();
    let b = c.bufs.get_mut(&w).expect("bound");
    b.data[wo..wo + n].copy_from_slice(&src);
    let (s, e) = b.dirty.unwrap_or((wo, wo + n));
    b.dirty = Some((s.min(wo), e.max(wo + n)));
    b.rev += 1;
}

/// vertexAttribPointer(index, size, type, normalized, stride, offset, integer)
fn attrib_pointer(c: &mut Ctx, a: &A) {
    let (i, size, ty, norm, stride, off, int) = (a.u(0) as usize, a.i(1), a.u(2), a.b(3), a.i(4), a.n(5), a.b(6));
    if i >= super::MAX_ATTRIBS || !(1..=4).contains(&size) || !(0..=255).contains(&stride) || off < 0.0 {
        return c.error(INVALID_VALUE);
    }
    let types_ok = match ty {
        BYTE | UNSIGNED_BYTE | SHORT | UNSIGNED_SHORT => true,
        FLOAT => !int,
        INT | UNSIGNED_INT => c.v2,
        HALF_FLOAT | INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV => c.v2 && !int,
        _ => false,
    };
    if !types_ok {
        return c.error(INVALID_ENUM);
    }
    let bytes = super::attrs::attr_bytes(ty);
    if (off as u64) % bytes as u64 != 0 || stride as u32 % bytes != 0 {
        return c.error(INVALID_OPERATION);
    }
    if c.array_buffer == 0 && off != 0.0 {
        return c.error(INVALID_OPERATION);
    }
    let buf = c.array_buffer;
    let at = &mut c.vao_mut().attrs[i];
    (at.buf, at.size, at.ty, at.norm, at.int, at.stride, at.offset) = (buf, size as u32, ty, norm, int, stride as u32, off as u64);
}
