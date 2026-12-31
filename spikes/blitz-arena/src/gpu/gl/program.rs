//! Shaders and programs: compileShader/linkProgram through glsl.rs and naga, reflection
//! (attributes, uniforms, uniform blocks), uniform values (std140 bytes per stage, in the arena).

use super::glsl::{self, Plan, Stage};
use super::k::*;
use super::{format::Kind, Ctx};
use crate::arena;
use std::collections::{HashMap, HashSet};

/// A linked program (arena): emitted sources, reflection and uniform values.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Linked {
    /// Per context link counter: names this link in caches (out.rs) and uniform locations.
    pub generation: u32,
    pub vs: String,
    pub fs: String,
    /// (name, GL type, array size, location).
    pub attribs: Vec<(String, u32, u32, u32)>,
    pub uniforms: Vec<Uni>,
    /// Per sampler index (glsl.rs SAMPLERS binding pair): GL sampler type, and the stages that
    /// do not read it (bits NOT_VS, NOT_FS).
    pub samplers: Vec<u32>,
    /// User uniform blocks by index: (name, data size, binding point).
    pub blocks: Vec<(String, u32, u32)>,
    /// Fragment outputs: (location, kind).
    pub outputs: Vec<(u32, Kind)>,
    /// std140 bytes of the loose-uniform block of each stage.
    pub values: [Vec<u8>; 2],
    /// Offset of `_sarko_vp` (glsl.rs) in the vertex block.
    pub vp: u32,
}

pub const NOT_VS: u32 = 16;
pub const NOT_FS: u32 = 17;
/// MAX_TEXTURE_IMAGE_UNITS.
const MAX_STAGE_TEXTURES: usize = 16;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Uni {
    pub name: String,
    pub ty: u32,
    pub size: u32,
    /// Byte offset in each stage's block (loose uniforms), or in the user block.
    pub off: [Option<u32>; 2],
    pub stride: u32,
    pub block: Option<u32>,
    /// Sampler uniforms: (sampler index, unit).
    pub sampler: Option<(u32, i32)>,
}

pub fn gl_type(ty: &str) -> u32 {
    match ty {
        "float" => FLOAT,
        "vec2" => FLOAT_VEC2,
        "vec3" => FLOAT_VEC3,
        "vec4" => FLOAT_VEC4,
        "int" => INT,
        "ivec2" => INT_VEC2,
        "ivec3" => INT_VEC3,
        "ivec4" => INT_VEC4,
        "uint" => UNSIGNED_INT,
        "uvec2" => UNSIGNED_INT_VEC2,
        "uvec3" => UNSIGNED_INT_VEC3,
        "uvec4" => UNSIGNED_INT_VEC4,
        "bool" => BOOL,
        "bvec2" => BOOL_VEC2,
        "bvec3" => BOOL_VEC3,
        "bvec4" => BOOL_VEC4,
        "mat2" | "mat2x2" => FLOAT_MAT2,
        "mat3" | "mat3x3" => FLOAT_MAT3,
        "mat4" | "mat4x4" => FLOAT_MAT4,
        "mat2x3" => FLOAT_MAT2x3,
        "mat2x4" => FLOAT_MAT2x4,
        "mat3x2" => FLOAT_MAT3x2,
        "mat3x4" => FLOAT_MAT3x4,
        "mat4x2" => FLOAT_MAT4x2,
        "mat4x3" => FLOAT_MAT4x3,
        "sampler2D" => SAMPLER_2D,
        "samplerCube" => SAMPLER_CUBE,
        "sampler3D" => SAMPLER_3D,
        "sampler2DArray" => SAMPLER_2D_ARRAY,
        "sampler2DShadow" => SAMPLER_2D_SHADOW,
        "samplerCubeShadow" => SAMPLER_CUBE_SHADOW,
        "sampler2DArrayShadow" => SAMPLER_2D_ARRAY_SHADOW,
        "isampler2D" => INT_SAMPLER_2D,
        "isampler3D" => INT_SAMPLER_3D,
        "isamplerCube" => INT_SAMPLER_CUBE,
        "isampler2DArray" => INT_SAMPLER_2D_ARRAY,
        "usampler2D" => UNSIGNED_INT_SAMPLER_2D,
        "usampler3D" => UNSIGNED_INT_SAMPLER_3D,
        "usamplerCube" => UNSIGNED_INT_SAMPLER_CUBE,
        "usampler2DArray" => UNSIGNED_INT_SAMPLER_2D_ARRAY,
        _ => 0,
    }
}

/// (base scalar type FLOAT/INT/UNSIGNED_INT/BOOL, columns, rows) of a GL type.
pub fn shape(ty: u32) -> (u32, u32, u32) {
    match ty {
        FLOAT => (FLOAT, 1, 1),
        FLOAT_VEC2 => (FLOAT, 1, 2),
        FLOAT_VEC3 => (FLOAT, 1, 3),
        FLOAT_VEC4 => (FLOAT, 1, 4),
        INT => (INT, 1, 1),
        INT_VEC2 => (INT, 1, 2),
        INT_VEC3 => (INT, 1, 3),
        INT_VEC4 => (INT, 1, 4),
        UNSIGNED_INT => (UNSIGNED_INT, 1, 1),
        UNSIGNED_INT_VEC2 => (UNSIGNED_INT, 1, 2),
        UNSIGNED_INT_VEC3 => (UNSIGNED_INT, 1, 3),
        UNSIGNED_INT_VEC4 => (UNSIGNED_INT, 1, 4),
        BOOL => (BOOL, 1, 1),
        BOOL_VEC2 => (BOOL, 1, 2),
        BOOL_VEC3 => (BOOL, 1, 3),
        BOOL_VEC4 => (BOOL, 1, 4),
        FLOAT_MAT2 => (FLOAT, 2, 2),
        FLOAT_MAT3 => (FLOAT, 3, 3),
        FLOAT_MAT4 => (FLOAT, 4, 4),
        FLOAT_MAT2x3 => (FLOAT, 2, 3),
        FLOAT_MAT2x4 => (FLOAT, 2, 4),
        FLOAT_MAT3x2 => (FLOAT, 3, 2),
        FLOAT_MAT3x4 => (FLOAT, 3, 4),
        FLOAT_MAT4x2 => (FLOAT, 4, 2),
        FLOAT_MAT4x3 => (FLOAT, 4, 3),
        _ => (INT, 1, 1), // samplers
    }
}

fn naga_type(m: &naga::Module, ty: naga::Handle<naga::Type>) -> u32 {
    use naga::{ScalarKind as S, TypeInner as T, VectorSize as V};
    let n = |v: V| v as u32;
    let base = |k: S| match k {
        S::Float => "",
        S::Sint => "i",
        S::Uint => "u",
        _ => "b",
    };
    let name = match &m.types[ty].inner {
        T::Scalar(s) => match s.kind {
            S::Float => "float".to_string(),
            S::Sint => "int".into(),
            S::Uint => "uint".into(),
            _ => "bool".into(),
        },
        T::Vector { size, scalar } => format!("{}vec{}", base(scalar.kind), n(*size)),
        T::Matrix { columns, rows, .. } => format!("mat{}x{}", n(*columns), n(*rows)),
        _ => String::new(),
    };
    gl_type(&name)
}

/// Leaf uniforms of a block member (structs and arrays of structs expanded).
fn leaves(m: &naga::Module, name: &str, ty: naga::Handle<naga::Type>, off: u32, out: &mut Vec<(String, u32, u32, u32, u32)>) {
    use naga::TypeInner as T;
    match &m.types[ty].inner {
        T::Struct { members, .. } => {
            for mem in members {
                leaves(m, &format!("{name}.{}", mem.name.as_deref().unwrap_or("")), mem.ty, off + mem.offset, out);
            }
        }
        T::Array { base, size, stride } => {
            let n = match size {
                naga::ArraySize::Constant(n) => n.get(),
                _ => 1,
            };
            if matches!(m.types[*base].inner, T::Struct { .. } | T::Array { .. }) {
                for i in 0..n {
                    leaves(m, &format!("{name}[{i}]"), *base, off + i * stride, out);
                }
            } else {
                out.push((format!("{name}[0]"), naga_type(m, *base), n, off, *stride));
            }
        }
        _ => out.push((name.to_string(), naga_type(m, ty), 1, off, 0)),
    }
}

/// The uniform-space global at (group 0, binding): its type.
fn block_of(m: &naga::Module, binding: u32) -> Option<(naga::Handle<naga::Type>, Option<String>)> {
    m.global_variables.iter().find(|(_, g)| g.binding.as_ref().is_some_and(|b| b.group == 0 && b.binding == binding)).map(|(_, g)| (g.ty, g.name.clone()))
}

/// The members of the uniform block at `binding` that `main`, or what it calls, reads: only those
/// are active uniforms (a page uploads every active one, for every object it draws).
fn members_read(m: &naga::Module, binding: u32) -> HashSet<u32> {
    use naga::{Expression as E, Statement as S};
    fn calls(b: &naga::Block, out: &mut Vec<naga::Handle<naga::Function>>) {
        for s in b {
            match s {
                S::Call { function, .. } => out.push(*function),
                S::Block(b) => calls(b, out),
                S::If { accept, reject, .. } => [accept, reject].into_iter().for_each(|b| calls(b, out)),
                S::Switch { cases, .. } => cases.iter().for_each(|c| calls(&c.body, out)),
                S::Loop { body, continuing, .. } => [body, continuing].into_iter().for_each(|b| calls(b, out)),
                _ => {}
            }
        }
    }
    let mut read = HashSet::new();
    let mut todo = Vec::new();
    let mut seen = HashSet::new();
    let mut f = &m.entry_points[0].function;
    loop {
        // Every function has a pointer to every member; the ones something is based on are read.
        for (_, e) in f.expressions.iter() {
            let (E::Load { pointer: at } | E::Access { base: at, .. } | E::AccessIndex { base: at, .. }) = *e else { continue };
            if let E::AccessIndex { base, index } = f.expressions[at] {
                if matches!(f.expressions[base], E::GlobalVariable(g) if m.global_variables[g].binding.as_ref().is_some_and(|b| b.binding == binding)) {
                    read.insert(index);
                }
            }
        }
        calls(&f.body, &mut todo);
        f = loop {
            match todo.pop() {
                None => return read,
                Some(h) if seen.insert(h) => break &m.functions[h],
                Some(_) => {}
            }
        };
    }
}

fn stage_of(kind: u32) -> Stage {
    if kind == VERTEX_SHADER { Stage::Vertex } else { Stage::Fragment }
}

/// compileShader: scan, emit with default locations and parse; the result is a compile status
/// and log (the link redoes it with the program's plan).
pub fn compile(c: &mut Ctx, id: u32) {
    let Some(sh) = c.shaders.get(&id) else { return };
    let (src, stage) = (sh.src.clone(), stage_of(sh.kind));
    let r = arena::outside(|| glsl::scan(&src, stage).and_then(|s| glsl::parse(&glsl::emit(&s, stage, &Plan::default()), stage).map(|_| ())).err().unwrap_or_default());
    let log = r.clone();
    arena::outside(|| drop(r));
    if let Some(sh) = c.shaders.get_mut(&id) {
        sh.compiled = log.is_empty();
        sh.log = log;
    }
}

/// What linking produced outside the arena (copied in by `link`).
struct Out {
    vs: String,
    fs: String,
    attribs: Vec<(String, u32, u32, u32)>,
    uniforms: Vec<(String, u32, u32, [Option<u32>; 2], u32, Option<u32>, Option<u32>)>,
    samplers: Vec<u32>,
    blocks: Vec<(String, u32)>,
    outputs: Vec<(u32, Kind)>,
    sizes: [u32; 2],
    vp: u32,
}

fn link_outside(vs_src: &str, fs_src: &str, binds: &HashMap<String, u32>) -> Result<Out, String> {
    let vs = glsl::scan(vs_src, Stage::Vertex).map_err(|e| format!("vertex shader: {e}"))?;
    let fs = glsl::scan(fs_src, Stage::Fragment).map_err(|e| format!("fragment shader: {e}"))?;
    if vs.v3 != fs.v3 {
        return Err("shader versions differ".into());
    }
    let mut plan = Plan::default();
    // Attributes: bound, explicit, then the lowest free locations.
    let mut used = [false; super::MAX_ATTRIBS];
    let mut attribs = Vec::new();
    let take = |l: u32, n: u32, used: &mut [bool; super::MAX_ATTRIBS]| (l..l + n).for_each(|x| if (x as usize) < used.len() { used[x as usize] = true });
    for v in &vs.ins {
        if let Some(l) = binds.get(&v.name).copied().or(v.loc) {
            plan.in_locs.insert(v.name.clone(), l);
            take(l, glsl::slots(&v.ty), &mut used);
        }
    }
    for v in &vs.ins {
        let n = glsl::slots(&v.ty);
        let l = match plan.in_locs.get(&v.name) {
            Some(&l) => l,
            None => {
                let l = (0..super::MAX_ATTRIBS as u32).find(|&l| (l..l + n).all(|x| (x as usize) < used.len() && !used[x as usize])).ok_or("too many attributes")?;
                take(l, n, &mut used);
                plan.in_locs.insert(v.name.clone(), l);
                l
            }
        };
        attribs.push((v.name.clone(), gl_type(&v.ty), v.array.max(1), l));
    }
    // Varyings: by name, in vertex-shader order.
    let mut vplan = Plan::default();
    let mut next = 0;
    for v in &vs.outs {
        vplan.out_locs.insert(v.name.clone(), next);
        next += glsl::slots(&v.ty) * v.array.max(1);
    }
    let mut fplan = Plan::default();
    for v in &fs.ins {
        let Some(&l) = vplan.out_locs.get(&v.name) else {
            // GLSL ES 3.00.6 section 4.3.10: an error only if the shader uses it.
            if fs.uses(&v.name) {
                return Err(format!("varying '{}' is not declared in the vertex shader", v.name));
            }
            fplan.unlinked.push(v.name.clone());
            continue;
        };
        let o = vs.outs.iter().find(|o| o.name == v.name).map(|o| &o.ty);
        if o != Some(&v.ty) {
            return Err(format!("varying '{}' has different types", v.name));
        }
        fplan.in_locs.insert(v.name.clone(), l);
    }
    let mut outputs = Vec::new();
    let mut nloc = 0;
    for v in &fs.outs {
        let l = v.loc.unwrap_or(nloc);
        nloc = l + v.array.max(1);
        fplan.out_locs.insert(v.name.clone(), l);
        let kind = if v.ty.starts_with('i') { Kind::Int } else if v.ty.starts_with('u') { Kind::Uint } else { Kind::Float };
        for x in 0..v.array.max(1) {
            outputs.push((l + x, kind));
        }
    }
    outputs.extend(fs.frag_data.iter().map(|&k| (k, Kind::Float)));
    // Samplers and blocks: one index space for both stages, by name.
    let mut samplers = Vec::new();
    for v in vs.samplers.iter().chain(&fs.samplers) {
        for (name, _) in glsl::sampler_elements(v) {
            if !plan.samplers.contains_key(&name) {
                plan.samplers.insert(name.clone(), samplers.len() as u32);
                samplers.push((name, gl_type(&v.ty)));
            }
        }
    }
    let mut blocks: Vec<String> = Vec::new();
    for (b, _) in vs.blocks.iter().chain(&fs.blocks) {
        if !blocks.contains(b) {
            plan.blocks.insert(b.clone(), blocks.len() as u32);
            blocks.push(b.clone());
        }
    }
    for p in [&mut vplan, &mut fplan] {
        p.samplers = plan.samplers.clone();
        p.blocks = plan.blocks.clone();
    }
    vplan.in_locs = plan.in_locs.clone();
    let vs_out = glsl::emit(&vs, Stage::Vertex, &vplan);
    let fs_out = glsl::emit(&fs, Stage::Fragment, &fplan);
    let vm = glsl::parse(&vs_out, Stage::Vertex).map_err(|e| format!("vertex shader: {e}"))?;
    let fm = glsl::parse(&fs_out, Stage::Fragment).map_err(|e| format!("fragment shader: {e}"))?;
    let vi = glsl::validate(&vm).map_err(|e| format!("vertex shader: {e}"))?;
    let fi = glsl::validate(&fm).map_err(|e| format!("fragment shader: {e}"))?;
    // The stages that read each sampler, not counting functions nothing calls: only those are
    // active uniforms and take one of a stage's 16 textures.
    let reads = |m: &naga::Module, info: &naga::valid::ModuleInfo, i: usize| {
        let at = glsl::SAMPLERS + 2 * i as u32;
        m.global_variables.iter().any(|(h, g)| g.binding.as_ref().is_some_and(|b| b.binding == at) && !info.get_entry_point(0)[h].is_empty())
    };
    let samplers: Vec<(String, u32)> = samplers.into_iter().enumerate().map(|(i, (n, t))| (n, t | (!reads(&vm, &vi, i) as u32) << NOT_VS | (!reads(&fm, &fi, i) as u32) << NOT_FS)).collect();
    for (stage, bit) in [("vertex", NOT_VS), ("fragment", NOT_FS)] {
        if samplers.iter().filter(|s| s.1 >> bit & 1 == 0).count() > MAX_STAGE_TEXTURES {
            return Err(format!("{stage} shader: more than {MAX_STAGE_TEXTURES} samplers"));
        }
    }
    // Loose uniforms: leaves of each stage's block, merged by name.
    let mut uniforms: Vec<(String, u32, u32, [Option<u32>; 2], u32, Option<u32>, Option<u32>)> = Vec::new();
    let mut sizes = [0u32; 2];
    let mut vp = 0;
    for (si, (m, scan, binding)) in [(&vm, &vs, glsl::BLOCK_VS), (&fm, &fs, glsl::BLOCK_FS)].into_iter().enumerate() {
        let Some((ty, _)) = block_of(m, binding) else { continue };
        let naga::TypeInner::Struct { members, span } = &m.types[ty].inner else { continue };
        sizes[si] = *span;
        let read = members_read(m, binding);
        for (i, mem) in members.iter().enumerate() {
            let emitted = mem.name.clone().unwrap_or_default();
            if emitted == "_sarko_vp" {
                vp = mem.offset;
                continue;
            }
            if !read.contains(&(i as u32)) {
                continue;
            }
            let name = scan.uniforms.iter().find(|v| v.emitted == emitted).map_or(emitted.clone(), |v| v.name.clone());
            let mut ls = Vec::new();
            leaves(m, &name, mem.ty, mem.offset, &mut ls);
            for (n, t, size, off, stride) in ls {
                // A bool is an int in the block (glsl.rs); GL still calls it a bool.
                let t = scan.uniforms.iter().find(|v| v.name == n && v.ty.starts_with('b')).map_or(t, |v| gl_type(&v.ty));
                match uniforms.iter_mut().find(|u| u.0 == n) {
                    Some(u) if u.1 != t => return Err(format!("uniform '{n}' has different types")),
                    Some(u) => u.3[si] = Some(off),
                    None => {
                        let mut o = [None; 2];
                        o[si] = Some(off);
                        uniforms.push((n, t, size, o, stride, None, None));
                    }
                }
            }
        }
    }
    for (i, (n, t)) in samplers.iter().enumerate().filter(|(_, s)| s.1 >> NOT_VS != 3) {
        uniforms.push((n.clone(), *t & 0xffff, 1, [None; 2], 0, None, Some(i as u32)));
    }
    let mut block_sizes = Vec::new();
    for (bi, b) in blocks.iter().enumerate() {
        let binding = glsl::BLOCKS + bi as u32;
        let found = block_of(&vm, binding).map(|t| (&vm, t)).or_else(|| block_of(&fm, binding).map(|t| (&fm, t)));
        let Some((m, (ty, inst))) = found else { continue };
        let naga::TypeInner::Struct { members, span } = &m.types[ty].inner else { continue };
        block_sizes.push((b.clone(), *span));
        let prefix = vs.blocks.iter().chain(&fs.blocks).find(|x| &x.0 == b).map(|x| x.1.clone()).filter(|s| !s.is_empty());
        let _ = inst;
        for mem in members {
            let mname = mem.name.clone().unwrap_or_default();
            let full = match &prefix {
                Some(_) => format!("{b}.{mname}"),
                None => mname,
            };
            let mut ls = Vec::new();
            leaves(m, &full, mem.ty, mem.offset, &mut ls);
            for (n, t, size, off, stride) in ls {
                uniforms.push((n, t, size, [Some(off), None], stride, Some(bi as u32), None));
            }
        }
    }
    Ok(Out { vs: vs_out, fs: fs_out, attribs, uniforms, samplers: samplers.into_iter().map(|s| s.1).collect(), blocks: block_sizes, outputs, sizes, vp })
}

/// linkProgram.
pub fn link(c: &mut Ctx, id: u32) {
    let Some(p) = c.progs.get(&id) else { return };
    let mut srcs = (None, None);
    for s in &p.shaders {
        if let Some(sh) = c.shaders.get(s) {
            let ok = sh.compiled.then(|| sh.src.clone());
            if sh.kind == VERTEX_SHADER { srcs.0 = Some(ok) } else { srcs.1 = Some(ok) }
        }
    }
    let binds = p.binds.clone();
    let t0 = std::time::Instant::now();
    let res = match srcs {
        (Some(Some(v)), Some(Some(f))) => arena::outside(|| link_outside(&v, &f, &binds)),
        (Some(None), _) | (_, Some(None)) => Err("a shader is not compiled".into()),
        _ => Err("a vertex and a fragment shader must be attached".into()),
    };
    // Copy into the arena (the results were built on the system heap).
    let linked = match &res {
        Ok(o) => {
            c.next_link += 1;
            Ok(Linked {
                generation: c.next_link,
                vs: o.vs.clone(),
                fs: o.fs.clone(),
                attribs: o.attribs.clone(),
                uniforms: o.uniforms.iter().map(|u| Uni { name: u.0.clone(), ty: u.1, size: u.2, off: u.3, stride: u.4, block: u.5, sampler: u.6.map(|s| (s, 0)) }).collect(),
                samplers: o.samplers.clone(),
                blocks: o.blocks.iter().map(|b| (b.0.clone(), b.1, 0)).collect(),
                outputs: o.outputs.clone(),
                values: [vec![0; o.sizes[0] as usize], vec![0; o.sizes[1] as usize]],
                vp: o.vp,
            })
        }
        Err(e) => Err(e.clone()),
    };
    arena::outside(|| drop(res));
    super::bind::slow("link", id, t0);
    let Some(p) = c.progs.get_mut(&id) else { return };
    match linked {
        Ok(l) => {
            p.linked = Some(l);
            p.link_ok = true;
            p.log = String::new();
        }
        Err(e) => {
            p.link_ok = false;
            p.log = e;
        }
    }
}

/// The uniform (index, element) for getUniformLocation's name: "u", "u[2]", "s.f", "a[1].b".
pub fn location(l: &Linked, name: &str) -> Option<(u32, u32)> {
    if name.starts_with("gl_") || name.starts_with("webgl_") || name.starts_with("_webgl_") {
        return None;
    }
    // Exact names first: each element of a sampler array is a uniform of its own.
    if let Some(i) = l.uniforms.iter().position(|u| u.block.is_none() && u.name == name) {
        return Some((i as u32, 0));
    }
    for (i, u) in l.uniforms.iter().enumerate() {
        if u.block.is_some() {
            continue;
        }
        if let Some(base) = u.name.strip_suffix("[0]") {
            if name == base {
                return Some((i as u32, 0));
            }
            if let Some(idx) = name.strip_prefix(base).and_then(|r| r.strip_prefix('[')).and_then(|r| r.strip_suffix(']')).and_then(|r| r.parse::<u32>().ok()) {
                return (idx < u.size).then_some((i as u32, idx));
            }
        }
    }
    None
}

/// uniform*(): store `vals` (f32 or i32/u32 bit patterns) at a location. `base`: FLOAT, INT or
/// UNSIGNED_INT of the call; `cols`/`rows`: the call's shape (rows only for vectors).
pub fn set_uniform(c: &mut Ctx, prog: u32, idx: u32, elem: u32, base: u32, cols: u32, rows: u32, transpose: bool, vals: &[u32]) {
    let Some(l) = c.progs.get_mut(&prog).and_then(|p| p.linked.as_mut()) else { return c.error(INVALID_OPERATION) };
    let Some(u) = l.uniforms.get_mut(idx as usize) else { return c.error(INVALID_OPERATION) };
    let (ub, ucols, urows) = shape(u.ty);
    let per = (ucols * urows) as usize;
    let call_per = (cols * rows) as usize;
    let type_ok = match u.sampler {
        Some(_) => base == INT && call_per == 1,
        None => (ub == base || ub == BOOL || (base == INT && ub == BOOL)) && ucols == cols && urows == rows,
    };
    if !type_ok || vals.is_empty() || vals.len() % call_per != 0 || (transpose && !c.v2) {
        return c.error(if transpose && !c.v2 { INVALID_VALUE } else { INVALID_OPERATION });
    }
    let count = vals.len() / per;
    if u.sampler.is_some() {
        if vals.iter().any(|&v| (v as i32) < 0 || v as usize >= super::MAX_UNITS) {
            return c.error(INVALID_VALUE);
        }
        // uniform1iv on a sampler array writes the following elements ("name[k]").
        let array = u.name.strip_suffix("[0]").or_else(|| u.name.ends_with(']').then(|| u.name.rsplit_once('[').map_or("", |x| x.0))).map(|b| format!("{b}["));
        if count > 1 && array.is_none() {
            return c.error(INVALID_OPERATION);
        }
        for (k, &v) in vals.iter().enumerate() {
            match l.uniforms.get_mut(idx as usize + k) {
                Some(Uni { name, sampler: Some((_, unit)), .. }) if k == 0 || array.as_ref().is_some_and(|a| name.starts_with(a.as_str())) => *unit = v as i32,
                _ => break,
            }
        }
        return;
    }
    if count > 1 && u.size == 1 {
        return c.error(INVALID_OPERATION);
    }
    let n = count.min((u.size - elem.min(u.size)) as usize);
    for (si, off) in u.off.iter().enumerate() {
        let Some(off) = off else { continue };
        let buf = &mut l.values[si];
        for e in 0..n {
            let at = (*off + (elem + e as u32) * u.stride) as usize;
            for col in 0..ucols as usize {
                for row in 0..urows as usize {
                    let src = if transpose { vals[e * per + row * ucols as usize + col] } else { vals[e * per + col * urows as usize + row] };
                    let src = if ub == BOOL { (src != 0 && (base != FLOAT || f32::from_bits(src) != 0.0)) as u32 } else { src };
                    let o = at + col * 16 + row * 4;
                    if let Some(d) = buf.get_mut(o..o + 4) {
                        d.copy_from_slice(&src.to_le_bytes());
                    }
                }
            }
        }
    }
}

/// getUniform: the values at a location (as f64; caller shapes them by type).
pub fn get_uniform(l: &Linked, idx: u32, elem: u32) -> Option<(u32, Vec<f64>)> {
    let u = l.uniforms.get(idx as usize)?;
    if let Some((_, unit)) = u.sampler {
        return Some((u.ty, vec![unit as f64]));
    }
    let (base, cols, rows) = shape(u.ty);
    let (si, off) = u.off.iter().enumerate().find_map(|(i, o)| o.map(|o| (i, o)))?;
    let at = (off + elem * u.stride) as usize;
    let buf = &l.values[si];
    let mut out = Vec::new();
    for col in 0..cols as usize {
        for row in 0..rows as usize {
            let o = at + col * 16 + row * 4;
            let b = u32::from_le_bytes(buf.get(o..o + 4)?.try_into().ok()?);
            out.push(match base {
                FLOAT => f32::from_bits(b) as f64,
                INT => b as i32 as f64,
                _ => b as f64,
            });
        }
    }
    Some((u.ty, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VS: &str = "attribute vec3 position; varying vec2 uv; void main() { uv = position.xy; gl_Position = vec4(position, 1.0); }";

    /// three.js declares varyings in fragment shaders whose vertex half never writes them; that
    /// only fails to link when the fragment shader reads one.
    #[test]
    fn unlinked_varyings() {
        let binds = HashMap::new();
        let unused = "precision highp float; varying vec2 uv; varying vec3 vNormal; void main() { gl_FragColor = vec4(uv, 0.0, 1.0); }";
        if let Err(e) = link_outside(VS, unused, &binds) {
            panic!("{e}");
        }
        let used = "precision highp float; varying vec2 uv; varying vec3 vNormal; void main() { gl_FragColor = vec4(uv, vNormal.x, 1.0); }";
        assert!(link_outside(VS, used, &binds).is_err_and(|e| e.contains("vNormal")));
    }

    /// Unread uniforms are not active; ones read through a function, an index or a member are.
    #[test]
    fn unread_uniforms() {
        let fs = "precision highp float; varying vec2 uv; struct S { float a; }; uniform S s; uniform mat4 idle, m; uniform vec4 list[4]; uniform float inner, never;
            float f() { return inner; } float g() { return never; }
            void main() { vec4 c = vec4(0.0); for (int i = 0; i < 4; i++) { c += list[i]; } if (uv.x > 0.5) { c.x += f() + s.a; } gl_FragColor = c * m; }";
        let o = link_outside(VS, fs, &HashMap::new()).unwrap_or_else(|e| panic!("{e}"));
        let mut names: Vec<_> = o.uniforms.iter().map(|u| u.0.as_str()).collect();
        names.sort();
        assert_eq!(names, ["inner", "list[0]", "m", "s.a"]);
    }

    /// Statements after one that leaves the block, and before the end (highpass.alexmichael.net).
    #[test]
    fn code_after_return() {
        let bad: Vec<String> = [
            "if (c.x < .4) discard; return; { c *= 2.; } float h = c.x; if (h < .5) discard; vec3 e = c * h; c = e;",
            "discard; c *= 2.;",
            "for (int i = 0; i < 2; i++) { if (fl) return; else return; c *= 2.; }",
            "if (fl) { return; } c = d;",
        ].into_iter().filter_map(|body| {
            let fs = format!("precision highp float; varying vec2 uv; struct Surf {{ vec3 alb; float r; }}; void surf(inout Surf s) {{ vec3 c = vec3(uv, 1.), d = c.zyx; bool fl = max(c.r, c.b) > .34; {body} s.alb += c; }} void main() {{ Surf s; s.alb = vec3(0.); s.r = 1.; surf(s); gl_FragColor = vec4(s.alb, 1.); }}");
            link_outside(VS, &fs, &HashMap::new()).err().map(|e| format!("{body}\n    {}", e.chars().take(200).collect::<String>()))
        }).collect();
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// A game's shader declares more textures than a stage may read and reads a few.
    #[test]
    fn unread_samplers() {
        let binds = HashMap::new();
        let decls: String = (0..20).map(|i| format!("uniform sampler2D t{i}; ")).collect();
        let fs = |reads: &str| format!("precision highp float; varying vec2 uv; {decls} vec4 idle() {{ return texture2D(t3, uv); }} void main() {{ gl_FragColor = {reads}; }}");
        let o = link_outside(VS, &fs("texture2D(t0, uv) + texture2D(t19, uv)"), &binds).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(o.uniforms.iter().map(|u| (u.0.as_str(), u.1, u.6)).collect::<Vec<_>>(), [("t0", SAMPLER_2D, Some(0)), ("t19", SAMPLER_2D, Some(19))]);
        let all: Vec<String> = (0..20).map(|i| format!("texture2D(t{i}, uv)")).collect();
        assert!(link_outside(VS, &fs(&all.join(" + ")), &binds).is_err_and(|e| e.contains("more than 16")));
    }
}
