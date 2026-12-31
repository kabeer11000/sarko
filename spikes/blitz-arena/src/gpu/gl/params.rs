//! State queries: getParameter, get*Parameter, active attribute/uniform/block reflection,
//! extensions. Arrays come back as lists (webgl.js types them by pname), objects as ids.

use super::api::{bound_buffer, err_null, A, F};
use super::api_tex::{att_image, bits_of};
use super::format::Kind;
use super::k::*;
use super::program::shape;
use super::Ctx;
use crate::js::Ret;

const EXT1: &[&str] = &[
    "ANGLE_instanced_arrays", "EXT_blend_minmax", "EXT_frag_depth", "EXT_shader_texture_lod", "EXT_texture_filter_anisotropic", "OES_element_index_uint", "OES_standard_derivatives",
    "OES_texture_float", "OES_texture_float_linear", "OES_texture_half_float", "OES_texture_half_float_linear", "OES_vertex_array_object", "WEBGL_debug_renderer_info", "WEBGL_depth_texture", "WEBGL_lose_context",
];
const EXT2: &[&str] = &["EXT_color_buffer_float", "EXT_color_buffer_half_float", "EXT_texture_filter_anisotropic", "OES_texture_float_linear", "WEBGL_debug_renderer_info", "WEBGL_lose_context"];

fn num(v: impl Into<f64>) -> Ret {
    Ret::Num(v.into())
}

fn list(v: &[f64]) -> Ret {
    Ret::List(v.to_vec())
}

fn color_bits(c: &Ctx) -> [u32; 6] {
    if c.draw_fb == 0 {
        return [8, 8, 8, if c.attrs.alpha { 8 } else { 0 }, if c.attrs.depth { 24 } else { 0 }, if c.attrs.stencil { 8 } else { 0 }];
    }
    let Some(fb) = c.fbs.get(&c.draw_fb) else { return [0; 6] };
    let mut out = [0; 6];
    for (k, a) in &fb.att {
        let Some((f, ..)) = att_image(c, a) else { continue };
        let b = bits_of(f.internal, Some(f));
        match *k {
            COLOR_ATTACHMENT0 => out[..4].copy_from_slice(&b[..4]),
            DEPTH_ATTACHMENT => out[4] = b[4],
            STENCIL_ATTACHMENT => out[5] = b[5],
            _ => {}
        }
    }
    out
}

fn get_parameter(c: &mut Ctx, pname: u32) -> Ret {
    let r = c.raster;
    let v2 = c.v2;
    let unit = c.active_unit as usize;
    let st = |i: usize| r.stencil[i];
    if let Some(b) = super::cap_bit(pname).filter(|_| v2 || pname != RASTERIZER_DISCARD) {
        return Ret::Bool(r.caps & b != 0);
    }
    let ret = match pname {
        VENDOR => Ret::Str("WebKit".into()),
        RENDERER => Ret::Str("WebKit WebGL".into()),
        VERSION => Ret::Str(if v2 { "WebGL 2.0 (sarko)" } else { "WebGL 1.0 (sarko)" }.into()),
        SHADING_LANGUAGE_VERSION => Ret::Str(if v2 { "WebGL GLSL ES 3.00 (sarko)" } else { "WebGL GLSL ES 1.0 (sarko)" }.into()),
        // The real adapter (WEBGL_debug_renderer_info): its vendor and name, and the wgpu backend.
        UNMASKED_VENDOR_WEBGL | UNMASKED_RENDERER_WEBGL if c.extensions.iter().any(|e| e == "WEBGL_debug_renderer_info") => {
            let (vendor, renderer) = super::super::device::adapter_desc().unwrap_or_default();
            Ret::Str(if pname == UNMASKED_VENDOR_WEBGL { vendor } else { renderer })
        }
        MAX_TEXTURE_SIZE | MAX_CUBE_MAP_TEXTURE_SIZE | MAX_RENDERBUFFER_SIZE => num(8192),
        MAX_VIEWPORT_DIMS => list(&[8192.0, 8192.0]),
        MAX_VERTEX_ATTRIBS => num(super::MAX_ATTRIBS as u32),
        MAX_VERTEX_UNIFORM_VECTORS | MAX_FRAGMENT_UNIFORM_VECTORS => num(1024),
        MAX_VARYING_VECTORS => num(15),
        MAX_TEXTURE_IMAGE_UNITS | MAX_VERTEX_TEXTURE_IMAGE_UNITS => num(16),
        MAX_COMBINED_TEXTURE_IMAGE_UNITS => num(super::MAX_UNITS as u32),
        ALIASED_LINE_WIDTH_RANGE | ALIASED_POINT_SIZE_RANGE => list(&[1.0, 1.0]),
        SUBPIXEL_BITS => num(4),
        SAMPLE_BUFFERS | SAMPLES => {
            let samples = if c.draw_fb == 0 { if c.attrs.antialias { 4 } else { 0 } } else { c.fbs.get(&c.draw_fb).and_then(|f| f.att.values().next()).and_then(|a| att_image(c, a)).map_or(0, |i| i.3) };
            num(if pname == SAMPLES { samples } else { (samples > 0) as u32 })
        }
        MAX_TEXTURE_MAX_ANISOTROPY_EXT if c.extensions.iter().any(|e| e == "EXT_texture_filter_anisotropic") => num(16),
        RED_BITS | GREEN_BITS | BLUE_BITS | ALPHA_BITS | DEPTH_BITS | STENCIL_BITS => {
            let i = match pname {
                RED_BITS => 0,
                GREEN_BITS => 1,
                BLUE_BITS => 2,
                ALPHA_BITS => 3,
                DEPTH_BITS => 4,
                _ => 5,
            };
            num(color_bits(c)[i])
        }
        COMPRESSED_TEXTURE_FORMATS => list(&[]),
        IMPLEMENTATION_COLOR_READ_FORMAT | IMPLEMENTATION_COLOR_READ_TYPE => {
            let kind = super::draw::read_format(c);
            let Some(kind) = kind else { return err_null(c, INVALID_OPERATION) };
            num(match (pname, kind) {
                (IMPLEMENTATION_COLOR_READ_FORMAT, Kind::Int | Kind::Uint) => RGBA_INTEGER,
                (IMPLEMENTATION_COLOR_READ_FORMAT, _) => RGBA,
                (_, Kind::Int) => INT,
                (_, Kind::Uint) => UNSIGNED_INT,
                _ => UNSIGNED_BYTE,
            })
        }
        ACTIVE_TEXTURE => num(TEXTURE0 + c.active_unit),
        ARRAY_BUFFER_BINDING => num(c.array_buffer),
        ELEMENT_ARRAY_BUFFER_BINDING => num(c.vao().element),
        CURRENT_PROGRAM => num(c.program),
        FRAMEBUFFER_BINDING => num(c.draw_fb),
        READ_FRAMEBUFFER_BINDING if v2 => num(c.read_fb),
        RENDERBUFFER_BINDING => num(c.rb),
        TEXTURE_BINDING_2D => num(c.units[unit][0]),
        TEXTURE_BINDING_CUBE_MAP => num(c.units[unit][1]),
        TEXTURE_BINDING_3D if v2 => num(c.units[unit][2]),
        TEXTURE_BINDING_2D_ARRAY if v2 => num(c.units[unit][3]),
        SAMPLER_BINDING if v2 => num(c.unit_samplers[unit]),
        VERTEX_ARRAY_BINDING if v2 => num(c.vao),
        VERTEX_ARRAY_BINDING_OES => num(c.vao),
        COPY_READ_BUFFER_BINDING | COPY_WRITE_BUFFER_BINDING | PIXEL_PACK_BUFFER_BINDING | PIXEL_UNPACK_BUFFER_BINDING | UNIFORM_BUFFER_BINDING | TRANSFORM_FEEDBACK_BUFFER_BINDING if v2 => {
            let target = match pname {
                COPY_READ_BUFFER_BINDING => COPY_READ_BUFFER,
                COPY_WRITE_BUFFER_BINDING => COPY_WRITE_BUFFER,
                PIXEL_PACK_BUFFER_BINDING => PIXEL_PACK_BUFFER,
                PIXEL_UNPACK_BUFFER_BINDING => PIXEL_UNPACK_BUFFER,
                UNIFORM_BUFFER_BINDING => UNIFORM_BUFFER,
                _ => TRANSFORM_FEEDBACK_BUFFER,
            };
            num(c.generic.get(&target).copied().unwrap_or(0))
        }
        TRANSFORM_FEEDBACK_BINDING if v2 => Ret::Null,
        TRANSFORM_FEEDBACK_ACTIVE | TRANSFORM_FEEDBACK_PAUSED if v2 => Ret::Bool(false),
        BLEND_COLOR => list(&r.blend_color.map(f64::from)),
        BLEND_EQUATION_RGB => num(r.blend_eq[0]),
        BLEND_EQUATION_ALPHA => num(r.blend_eq[1]),
        BLEND_SRC_RGB => num(r.blend_func[0]),
        BLEND_DST_RGB => num(r.blend_func[1]),
        BLEND_SRC_ALPHA => num(r.blend_func[2]),
        BLEND_DST_ALPHA => num(r.blend_func[3]),
        COLOR_CLEAR_VALUE => list(&r.clear_color.map(f64::from)),
        COLOR_WRITEMASK => list(&r.color_mask.map(|b| b as u8 as f64)),
        CULL_FACE_MODE => num(r.cull_face),
        DEPTH_CLEAR_VALUE => num(r.clear_depth),
        DEPTH_FUNC => num(r.depth_func),
        DEPTH_RANGE => list(&r.depth_range.map(f64::from)),
        DEPTH_WRITEMASK => Ret::Bool(r.depth_mask),
        FRONT_FACE => num(r.front_face),
        GENERATE_MIPMAP_HINT => num(c.hints.get(&pname).copied().unwrap_or(DONT_CARE)),
        FRAGMENT_SHADER_DERIVATIVE_HINT if v2 => num(c.hints.get(&pname).copied().unwrap_or(DONT_CARE)),
        FRAGMENT_SHADER_DERIVATIVE_HINT_OES if c.extensions.iter().any(|e| e == "OES_standard_derivatives") => num(c.hints.get(&FRAGMENT_SHADER_DERIVATIVE_HINT).copied().unwrap_or(DONT_CARE)),
        LINE_WIDTH => num(r.line_width),
        PACK_ALIGNMENT => num(c.pack.alignment),
        UNPACK_ALIGNMENT => num(c.unpack.alignment),
        UNPACK_FLIP_Y_WEBGL => Ret::Bool(c.unpack.flip_y),
        UNPACK_PREMULTIPLY_ALPHA_WEBGL => Ret::Bool(c.unpack.premultiply),
        UNPACK_COLORSPACE_CONVERSION_WEBGL => num(BROWSER_DEFAULT_WEBGL),
        UNPACK_ROW_LENGTH if v2 => num(c.unpack.row_length),
        UNPACK_IMAGE_HEIGHT if v2 => num(c.unpack.image_height),
        UNPACK_SKIP_PIXELS if v2 => num(c.unpack.skip_pixels),
        UNPACK_SKIP_ROWS if v2 => num(c.unpack.skip_rows),
        UNPACK_SKIP_IMAGES if v2 => num(c.unpack.skip_images),
        PACK_ROW_LENGTH if v2 => num(c.pack.row_length),
        PACK_SKIP_PIXELS if v2 => num(c.pack.skip_pixels),
        PACK_SKIP_ROWS if v2 => num(c.pack.skip_rows),
        POLYGON_OFFSET_FACTOR => num(r.polygon_offset[0]),
        POLYGON_OFFSET_UNITS => num(r.polygon_offset[1]),
        SAMPLE_COVERAGE_VALUE => num(r.sample_coverage.0),
        SAMPLE_COVERAGE_INVERT => Ret::Bool(r.sample_coverage.1),
        SCISSOR_BOX => list(&r.scissor.map(f64::from)),
        VIEWPORT => list(&r.viewport.map(f64::from)),
        STENCIL_CLEAR_VALUE => num(r.clear_stencil),
        STENCIL_FUNC => num(st(0).func),
        STENCIL_REF => num(st(0).reference),
        STENCIL_VALUE_MASK => num(st(0).mask),
        STENCIL_WRITEMASK => num(st(0).writemask),
        STENCIL_FAIL => num(st(0).fail),
        STENCIL_PASS_DEPTH_FAIL => num(st(0).zfail),
        STENCIL_PASS_DEPTH_PASS => num(st(0).zpass),
        STENCIL_BACK_FUNC => num(st(1).func),
        STENCIL_BACK_REF => num(st(1).reference),
        STENCIL_BACK_VALUE_MASK => num(st(1).mask),
        STENCIL_BACK_WRITEMASK => num(st(1).writemask),
        STENCIL_BACK_FAIL => num(st(1).fail),
        STENCIL_BACK_PASS_DEPTH_FAIL => num(st(1).zfail),
        STENCIL_BACK_PASS_DEPTH_PASS => num(st(1).zpass),
        MAX_CLIENT_WAIT_TIMEOUT_WEBGL if v2 => num(0),
        MAX_3D_TEXTURE_SIZE if v2 => num(2048),
        MAX_ARRAY_TEXTURE_LAYERS if v2 => num(super::api_tex::MAX_LAYERS),
        MAX_COLOR_ATTACHMENTS | MAX_DRAW_BUFFERS if v2 => num(8),
        MAX_SAMPLES if v2 => num(4),
        MAX_UNIFORM_BUFFER_BINDINGS if v2 => num(24),
        MAX_VERTEX_UNIFORM_BLOCKS | MAX_FRAGMENT_UNIFORM_BLOCKS if v2 => num(10),
        MAX_COMBINED_UNIFORM_BLOCKS if v2 => num(20),
        MAX_UNIFORM_BLOCK_SIZE if v2 => num(16384),
        UNIFORM_BUFFER_OFFSET_ALIGNMENT if v2 => num(256),
        MAX_VERTEX_UNIFORM_COMPONENTS | MAX_FRAGMENT_UNIFORM_COMPONENTS if v2 => num(4096),
        MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS | MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS if v2 => num(4096 + 10 * 4096),
        MAX_VARYING_COMPONENTS if v2 => num(60),
        MAX_VERTEX_OUTPUT_COMPONENTS if v2 => num(64),
        MAX_FRAGMENT_INPUT_COMPONENTS if v2 => num(60),
        MAX_ELEMENT_INDEX if v2 => num(u32::MAX),
        MAX_ELEMENTS_INDICES | MAX_ELEMENTS_VERTICES if v2 => num(1 << 20),
        MAX_SERVER_WAIT_TIMEOUT if v2 => num(0),
        MAX_TEXTURE_LOD_BIAS if v2 => num(2),
        MIN_PROGRAM_TEXEL_OFFSET if v2 => num(-8),
        MAX_PROGRAM_TEXEL_OFFSET if v2 => num(7),
        MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS if v2 => num(64),
        MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS | MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS if v2 => num(4),
        READ_BUFFER if v2 => num(if c.read_fb == 0 { c.default_read_buf } else { c.fbs.get(&c.read_fb).map_or(NONE, |f| f.read_buf) }),
        x if v2 && (DRAW_BUFFER0..DRAW_BUFFER0 + 8).contains(&x) => {
            let i = (x - DRAW_BUFFER0) as usize;
            num(if c.draw_fb == 0 { if i == 0 { c.default_draw_buf } else { NONE } } else { c.fbs.get(&c.draw_fb).and_then(|f| f.draw_bufs.get(i).copied()).unwrap_or(NONE) })
        }
        _ => return err_null(c, INVALID_ENUM),
    };
    ret
}

pub fn call(c: &mut Ctx, f: F, a: &A) -> Option<Ret> {
    Some(match f {
        F::getParameter => get_parameter(c, a.u(0)),
        F::getSupportedExtensions => Ret::Str((if c.v2 { EXT2 } else { EXT1 }).join(",")),
        F::getExtension => {
            let name = a.s(0);
            let all = if c.v2 { EXT2 } else { EXT1 };
            match all.iter().find(|e| e.eq_ignore_ascii_case(name)) {
                Some(e) => {
                    if !c.extensions.iter().any(|x| x == e) {
                        c.extensions.push(e.to_string());
                    }
                    Ret::Str(e.to_string())
                }
                None => Ret::Null,
            }
        }
        F::getBufferParameter => {
            let Some(id) = bound_buffer(c, a.u(0)) else { return Some(err_null(c, INVALID_ENUM)) };
            let Some(b) = c.bufs.get(&id) else { return Some(err_null(c, INVALID_OPERATION)) };
            match a.u(1) {
                BUFFER_SIZE => num(b.size as f64),
                BUFFER_USAGE => num(b.usage),
                _ => err_null(c, INVALID_ENUM),
            }
        }
        F::getIndexedParameter => {
            let (target, i) = (a.u(0), a.u(1) as usize);
            match target {
                UNIFORM_BUFFER_BINDING | UNIFORM_BUFFER_START | UNIFORM_BUFFER_SIZE => {
                    let Some(&(b, off, size)) = c.ubo.get(i) else { return Some(err_null(c, INVALID_VALUE)) };
                    num(match target {
                        UNIFORM_BUFFER_BINDING => b as f64,
                        UNIFORM_BUFFER_START => off as f64,
                        _ => size as f64,
                    })
                }
                TRANSFORM_FEEDBACK_BUFFER_BINDING => Ret::Num(0.0),
                _ => err_null(c, INVALID_ENUM),
            }
        }
        F::getVertexAttrib => {
            let i = a.u(0) as usize;
            if i >= super::MAX_ATTRIBS {
                return Some(err_null(c, INVALID_VALUE));
            }
            let at = c.vao().attrs[i];
            match a.u(1) {
                VERTEX_ATTRIB_ARRAY_BUFFER_BINDING => num(at.buf),
                VERTEX_ATTRIB_ARRAY_ENABLED => Ret::Bool(at.enabled),
                VERTEX_ATTRIB_ARRAY_SIZE => num(at.size),
                VERTEX_ATTRIB_ARRAY_STRIDE => num(at.stride),
                VERTEX_ATTRIB_ARRAY_TYPE => num(at.ty),
                VERTEX_ATTRIB_ARRAY_NORMALIZED => Ret::Bool(at.norm),
                VERTEX_ATTRIB_ARRAY_INTEGER if c.v2 => Ret::Bool(at.int),
                VERTEX_ATTRIB_ARRAY_DIVISOR if c.v2 => num(at.divisor),
                0x88FE => num(at.divisor), // VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE
                VERTEX_ATTRIB_ARRAY_POINTER => num(at.offset as f64),
                CURRENT_VERTEX_ATTRIB => {
                    let mut v = vec![c.const_kinds[i] as f64];
                    v.extend(c.const_attrs[i].map(f64::from));
                    Ret::List(v)
                }
                _ => err_null(c, INVALID_ENUM),
            }
        }
        F::getShaderParameter => {
            let Some(s) = c.shaders.get(&a.u(0)) else { return Some(err_null(c, INVALID_VALUE)) };
            match a.u(1) {
                SHADER_TYPE => num(s.kind),
                DELETE_STATUS => Ret::Bool(s.deleted),
                COMPILE_STATUS => Ret::Bool(s.compiled),
                _ => err_null(c, INVALID_ENUM),
            }
        }
        F::getProgramParameter => {
            let Some(p) = c.progs.get(&a.u(0)) else { return Some(err_null(c, INVALID_VALUE)) };
            let l = p.linked.as_ref();
            match a.u(1) {
                DELETE_STATUS => Ret::Bool(p.deleted),
                LINK_STATUS => Ret::Bool(p.link_ok),
                VALIDATE_STATUS => Ret::Bool(p.validated),
                ATTACHED_SHADERS => num(p.shaders.len() as u32),
                ACTIVE_ATTRIBUTES => num(l.map_or(0, |l| l.attribs.len()) as u32),
                ACTIVE_UNIFORMS => num(l.map_or(0, |l| l.uniforms.len()) as u32),
                ACTIVE_UNIFORM_BLOCKS if c.v2 => num(l.map_or(0, |l| l.blocks.len()) as u32),
                TRANSFORM_FEEDBACK_BUFFER_MODE if c.v2 => num(SEPARATE_ATTRIBS),
                TRANSFORM_FEEDBACK_VARYINGS if c.v2 => num(0),
                _ => err_null(c, INVALID_ENUM),
            }
        }
        F::getActiveAttrib | F::getActiveUniform => {
            let Some(p) = c.progs.get(&a.u(0)) else { return Some(err_null(c, INVALID_VALUE)) };
            let Some(l) = p.linked.as_ref() else { return Some(err_null(c, INVALID_VALUE)) };
            let i = a.u(1) as usize;
            let info = if f == F::getActiveAttrib { l.attribs.get(i).map(|x| (x.2, x.1, x.0.clone())) } else { l.uniforms.get(i).map(|u| (u.size, u.ty, u.name.clone())) };
            match info {
                Some((size, ty, name)) => Ret::Str(format!("{size},{ty},{name}")),
                None => err_null(c, INVALID_VALUE),
            }
        }
        F::getShaderPrecisionFormat => {
            if !matches!(a.u(0), VERTEX_SHADER | FRAGMENT_SHADER) || !(LOW_FLOAT..=HIGH_INT).contains(&a.u(1)) {
                return Some(err_null(c, INVALID_ENUM));
            }
            if a.u(1) <= HIGH_FLOAT { list(&[127.0, 127.0, 23.0]) } else { list(&[31.0, 30.0, 0.0]) }
        }
        F::getUniformBlockIndex | F::uniformBlockBinding | F::getActiveUniformBlockParameter | F::getActiveUniformBlockName | F::getUniformIndices | F::getActiveUniforms | F::getFragDataLocation => {
            let Some(l) = c.progs.get_mut(&a.u(0)).and_then(|p| p.linked.as_mut()) else { return Some(err_null(c, INVALID_OPERATION)) };
            match blocks(l, f, a) {
                Ok(r) => r,
                Err(e) => err_null(c, e),
            }
        }
        _ => return None,
    })
}

/// Uniform block and active-uniform queries of a linked program.
fn blocks(l: &mut super::Linked, f: F, a: &A) -> Result<Ret, u32> {
    Ok(
            match f {
                F::getUniformBlockIndex => num(l.blocks.iter().position(|b| b.0 == a.s(1)).map_or(u32::MAX as f64, |i| i as f64)),
                F::uniformBlockBinding => {
                    let (i, b) = (a.u(1) as usize, a.u(2));
                    match l.blocks.get_mut(i) {
                        Some(x) if b < 24 => x.2 = b,
                        _ => return Err(INVALID_VALUE),
                    }
                    Ret::Undef
                }
                F::getActiveUniformBlockParameter => {
                    let i = a.u(1);
                    let Some(b) = l.blocks.get(i as usize) else { return Err(INVALID_VALUE) };
                    let members: Vec<f64> = l.uniforms.iter().enumerate().filter(|u| u.1.block == Some(i)).map(|u| u.0 as f64).collect();
                    match a.u(2) {
                        UNIFORM_BLOCK_BINDING => num(b.2),
                        UNIFORM_BLOCK_DATA_SIZE => num(b.1),
                        UNIFORM_BLOCK_ACTIVE_UNIFORMS => num(members.len() as u32),
                        UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES => Ret::List(members),
                        UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER | UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER => Ret::Bool(true),
                        _ => return Err(INVALID_ENUM),
                    }
                }
                F::getActiveUniformBlockName => l.blocks.get(a.u(1) as usize).map(|b| Ret::Str(b.0.clone())).ok_or(INVALID_VALUE)?,
                F::getUniformIndices => Ret::List(a.s(1).split(',').map(|n| l.uniforms.iter().position(|u| u.name == n || u.name.strip_suffix("[0]") == Some(n)).map_or(u32::MAX as f64, |i| i as f64)).collect()),
                F::getActiveUniforms => {
                    // (program, pname, indices...)
                    let pname = a.u(1);
                    let mut out = Vec::new();
                    for k in 2..a.0.len() {
                        let Some(u) = l.uniforms.get(a.u(k) as usize) else { return Err(INVALID_VALUE) };
                        let in_block = u.block.is_some();
                        out.push(match pname {
                            UNIFORM_TYPE => u.ty as f64,
                            UNIFORM_SIZE => u.size as f64,
                            UNIFORM_BLOCK_INDEX => u.block.map_or(-1.0, |b| b as f64),
                            UNIFORM_OFFSET => if in_block { u.off[0].unwrap_or(0) as f64 } else { -1.0 },
                            UNIFORM_ARRAY_STRIDE => if in_block { if u.size > 1 { u.stride as f64 } else { 0.0 } } else { -1.0 },
                            UNIFORM_MATRIX_STRIDE => if in_block { if shape(u.ty).1 > 1 { 16.0 } else { 0.0 } } else { -1.0 },
                            UNIFORM_IS_ROW_MAJOR => 0.0,
                            _ => return Err(INVALID_ENUM),
                        });
                    }
                    Ret::List(out)
                }
                _ => {
                    // getFragDataLocation: GLSL ES 3.00 outputs only.
                    let _ = l;
                    Ret::Num(-1.0)
                }
            }
    )
}
