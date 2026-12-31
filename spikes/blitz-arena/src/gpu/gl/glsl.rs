//! GLSL ES 1.00 / 3.00 (WebGL) -> GLSL 450 for naga's GLSL frontend (Vulkan flavour).
//!
//! A token-level rewrite, not a compiler: naga does the parsing and type checking. What changes:
//! - The source is preprocessed first (`preprocess`): macros expanded and inactive `#if`
//!   branches gone, so that declarations are what the compiler would see. Precision
//!   statements/qualifiers go.
//! - Structs and constants declared after the first function but before a later uniform move
//!   up with the uniform block (three.js declares uniforms between functions).
//! - Attributes, varyings and fragment outputs get explicit locations (`Plan`).
//! - Loose uniforms move into one std140 block per stage (binding `BLOCK_VS`/`BLOCK_FS`),
//!   inserted before the first function. User uniform blocks get std140 and a binding.
//! - `sampler2D s` becomes a texture + sampler pair; every use of `s` becomes
//!   `sampler2D(s_t, s_s)` (naga's combined-sampler constructor), and `s_t, s_s` where it is
//!   passed to a function of the shader, whose sampler parameters are split the same way.
//!   `uniform sampler2D s[N]` is N pairs `s_k_t, s_k_s`, indexed by a literal.
//! - Matrix attributes and varyings (not IO in naga) are one vector per column, gathered into a
//!   global before the page's main (or split from it after).
//! - gl_VertexID / gl_InstanceID -> the Vulkan names.
//! - std140 has no bool in naga: a loose `uniform bool b` is an `int` member, read as `bool(b)`.
//! - ES 1.00 built-ins: texture2D/textureCube.. -> texture.., gl_FragColor/gl_FragData[k] ->
//!   declared outputs, identifiers reserved in GLSL 450 renamed.
//! - Vertex shaders: `main` wraps the page's main and maps GL clip space to wgpu's (y flipped so
//!   framebuffer memory keeps GL's bottom-up row order; z from [-w, w] to [0, w]).
//! - gl_PointSize is written to a dummy (wgpu draws 1-pixel points); gl_PointCoord is 0.5.
//!
//! ponytail: sampler arrays indexed by an expression, samplers in structs, mat2, bool arrays
//! and bools in structs or uniform blocks are not rewritten (naga rejects them).

use std::collections::HashMap;
use std::fmt::Write;

pub const BLOCK_VS: u32 = 0;
pub const BLOCK_FS: u32 = 1;
/// User uniform blocks: BLOCKS + block index.
pub const BLOCKS: u32 = 2;
/// Samplers: SAMPLERS + 2 * sampler index (texture), + 1 (sampler).
pub const SAMPLERS: u32 = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// A declared variable: GL-visible name, emitted name, GLSL type name, array length (0: none).
#[derive(Clone, Debug, Default)]
pub struct Var {
    pub name: String,
    pub emitted: String,
    pub ty: String,
    pub array: u32,
    pub loc: Option<u32>,
    pub interp: String,
}

/// Declarations found in one shader.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub v3: bool,
    pub ins: Vec<Var>,
    pub outs: Vec<Var>,
    pub uniforms: Vec<Var>,
    pub samplers: Vec<Var>,
    /// User uniform blocks: (block name, instance name).
    pub blocks: Vec<(String, String)>,
    /// ES 1.00 fragment outputs used: gl_FragColor (0) / gl_FragData[k].
    pub frag_data: Vec<u32>,
    toks: Vec<Tok>,
    /// Statement token ranges to replace: (start, end, kind).
    decls: Vec<(usize, usize, Decl)>,
    first_fn: Option<usize>,
    /// Structs and constants after `first_fn` that a later uniform may need: (start, end).
    hoist: Vec<(usize, usize)>,
}

#[derive(Clone, Debug)]
enum Decl {
    Drop,
    In(Vec<usize>),
    Out(Vec<usize>),
    Uniform,
    Sampler(Vec<usize>),
    Block(usize),
}

#[derive(Clone, Debug)]
struct Tok {
    ident: bool,
    text: String,
    /// GL-visible spelling (before renames).
    orig: String,
}

/// Where things go when emitting: locations by name, sampler and block bindings.
#[derive(Default, Debug)]
pub struct Plan {
    pub in_locs: HashMap<String, u32>,
    pub out_locs: HashMap<String, u32>,
    /// Sampler name -> program-wide sampler index.
    pub samplers: HashMap<String, u32>,
    /// Block name -> program-wide block index.
    pub blocks: HashMap<String, u32>,
    /// Fragment inputs the vertex shader does not write (and nothing reads): plain globals.
    pub unlinked: Vec<String>,
}

const PRECISION: &[&str] = &["highp", "mediump", "lowp"];
const RESERVED_450: &[&str] = &["sample", "buffer", "shared", "coherent", "restrict", "readonly", "writeonly", "patch", "subroutine", "precise", "noperspective", "resource", "common", "partition", "active", "filter", "input", "output", "superp"];

fn tokenize(src: &str, v3: bool) -> Vec<Tok> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let push = |out: &mut Vec<Tok>, ident: bool, s: &str| out.push(Tok { ident, text: s.to_string(), orig: s.to_string() });
    let mut line_start = true;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let end = src[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
            let nl = src[i..end].matches('\n').count();
            push(&mut out, false, if nl > 0 { "\n" } else { " " });
            i = end;
            continue;
        }
        if c == b'#' && line_start {
            let mut end = i;
            // Directive with backslash continuations.
            loop {
                while end < b.len() && b[end] != b'\n' {
                    end += 1;
                }
                if end > i && b[end - 1] == b'\\' && end < b.len() {
                    end += 1;
                    continue;
                }
                break;
            }
            let line = &src[i..end];
            let word = line[1..].trim_start().split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
            if !matches!(word, "version" | "extension" | "pragma") {
                push(&mut out, false, line);
            }
            i = end;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let w = &src[s..i];
            let mut t = Tok { ident: true, text: w.to_string(), orig: w.to_string() };
            if RESERVED_450.contains(&w) || (!v3 && w == "texture") {
                t.text = format!("_sarko_{w}");
            }
            out.push(t);
            line_start = false;
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || ((b[i] == b'+' || b[i] == b'-') && matches!(b[i - 1], b'e' | b'E'))) {
                i += 1;
            }
            push(&mut out, false, &src[s..i]);
            line_start = false;
            continue;
        }
        if c == b'\n' {
            line_start = true;
        } else if !c.is_ascii_whitespace() {
            line_start = false;
        }
        let ch = src[i..].chars().next().unwrap_or(' ');
        push(&mut out, false, &src[i..i + ch.len_utf8()]);
        i += ch.len_utf8();
    }
    out
}

fn is(t: &Tok, s: &str) -> bool {
    t.text == s
}

fn blank(t: &Tok) -> bool {
    !t.ident && t.text.trim().is_empty() && !t.text.starts_with('#')
}

const DEFINES: &[&str] = &["GL_ES", "GL_FRAGMENT_PRECISION_HIGH", "GL_OES_standard_derivatives", "GL_EXT_shader_texture_lod", "GL_EXT_frag_depth", "GL_EXT_draw_buffers"];

/// The source after GLSL's preprocessor, as tokens separated by spaces.
fn preprocess(src: &str, v3: bool) -> Result<String, String> {
    use pp_rs::token::{Punct as P, TokenValue as T};
    let mut pp = pp_rs::pp::Preprocessor::new(src);
    for d in DEFINES {
        let _ = pp.add_define(d, "1");
    }
    let _ = pp.add_define("__VERSION__", if v3 { "300" } else { "100" });
    // The built-in constants naga lacks, matching getParameter (params.rs).
    for (name, value) in [("gl_MaxVertexAttribs", "16"), ("gl_MaxVertexUniformVectors", "1024"), ("gl_MaxFragmentUniformVectors", "1024"), ("gl_MaxVaryingVectors", "15"), ("gl_MaxVertexTextureImageUnits", "16"), ("gl_MaxTextureImageUnits", "16"), ("gl_MaxCombinedTextureImageUnits", "32"), ("gl_MaxDrawBuffers", if v3 { "8" } else { "1" }), ("gl_MaxVertexOutputVectors", "16"), ("gl_MaxFragmentInputVectors", "15"), ("gl_MaxProgramTexelOffset", "7")] {
        let _ = pp.add_define(name, value);
    }
    let mut out = String::new();
    for t in pp {
        let t = t.map_err(|(e, at)| format!("preprocessor: {e:?} at byte {}", at.start))?;
        match t.value {
            T::Ident(s) => out.push_str(&s),
            T::Integer(n) => {
                let _ = write!(out, "{}{}", n.value, if n.signed { "" } else { "u" });
            }
            T::Float(f) => {
                let _ = write!(out, "{:?}", f.value);
            }
            T::Punct(p) => out.push_str(match p {
                P::AddAssign => "+=", P::SubAssign => "-=", P::MulAssign => "*=", P::DivAssign => "/=", P::ModAssign => "%=",
                P::LeftShiftAssign => "<<=", P::RightShiftAssign => ">>=", P::AndAssign => "&=", P::XorAssign => "^=", P::OrAssign => "|=",
                P::Increment => "++", P::Decrement => "--", P::LogicalAnd => "&&", P::LogicalOr => "||", P::LogicalXor => "^^",
                P::LessEqual => "<=", P::GreaterEqual => ">=", P::EqualEqual => "==", P::NotEqual => "!=", P::LeftShift => "<<", P::RightShift => ">>",
                P::LeftBrace => "{\n", P::RightBrace => "}\n", P::LeftParen => "(", P::RightParen => ")", P::LeftBracket => "[", P::RightBracket => "]",
                P::LeftAngle => "<", P::RightAngle => ">", P::Semicolon => ";\n", P::Comma => ",", P::Colon => ":", P::Dot => ".",
                P::Equal => "=", P::Bang => "!", P::Minus => "-", P::Tilde => "~", P::Plus => "+", P::Star => "*", P::Slash => "/",
                P::Percent => "%", P::Pipe => "|", P::Caret => "^", P::Ampersand => "&", P::Question => "?",
            }),
            T::Version(_) | T::Extension(_) | T::Pragma(_) => continue,
        }
        out.push(' ');
    }
    Ok(out)
}

/// Scan a shader's global declarations.
pub fn scan(src: &str, stage: Stage) -> Result<Scan, String> {
    let v3 = src.trim_start().starts_with("#version") && src.trim_start().lines().next().is_some_and(|l| l.contains("300"));
    let toks = tokenize(&preprocess(src, v3)?, v3);
    let mut s = Scan { v3, toks, ..Default::default() };
    let n = s.toks.len();
    let mut i = 0;
    while i < n {
        if blank(&s.toks[i]) || s.toks[i].text.starts_with('#') {
            i += 1;
            continue;
        }
        // One global statement: up to ';' at depth 0, or a function body.
        let start = i;
        let (mut paren, mut brace) = (0i32, 0i32);
        let mut func = false;
        let mut end = n;
        let mut j = i;
        while j < n {
            let t = &s.toks[j].text;
            match t.as_str() {
                "(" => paren += 1,
                ")" => paren -= 1,
                "{" => {
                    let head = &s.toks[start..j];
                    if brace == 0 && paren == 0 && head.iter().any(|t| is(t, ")")) && !head.iter().any(|t| is(t, "=") || is(t, "uniform") || is(t, "struct")) {
                        func = true;
                    }
                    brace += 1;
                }
                "}" => {
                    brace -= 1;
                    if brace == 0 && func {
                        end = j + 1;
                        break;
                    }
                }
                ";" if paren == 0 && brace == 0 => {
                    end = j + 1;
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        if func {
            s.first_fn.get_or_insert(start);
        } else {
            if s.first_fn.is_some() && s.toks[start..end].iter().find(|t| !blank(t)).is_some_and(|t| is(t, "struct") || is(t, "const")) {
                s.hoist.push((start, end));
            }
            declaration(&mut s, start, end, stage)?;
        }
        i = end;
    }
    let last_uniform = s.decls.iter().filter(|d| matches!(d.2, Decl::Uniform)).map(|d| d.0).max().unwrap_or(0);
    s.hoist.retain(|h| h.0 < last_uniform);
    // Uses of ES 1.00 fragment outputs.
    for k in 0..n {
        if s.toks[k].orig == "gl_FragColor" && !s.frag_data.contains(&0) {
            s.frag_data.push(0);
        }
        if s.toks[k].orig == "gl_FragData" {
            let idx = s.toks[k + 1..].iter().filter(|t| !blank(t)).nth(1).and_then(|t| t.text.parse::<u32>().ok());
            match idx {
                Some(x) if !s.frag_data.contains(&x) => s.frag_data.push(x),
                Some(_) => {}
                None => return Err("gl_FragData index must be a constant".into()),
            }
        }
    }
    Ok(s)
}

fn declaration(s: &mut Scan, start: usize, end: usize, stage: Stage) -> Result<(), String> {
    let idx: Vec<usize> = (start..end).filter(|&k| !blank(&s.toks[k])).collect();
    let word = |k: usize| s.toks[idx[k]].text.as_str();
    if idx.is_empty() {
        return Ok(());
    }
    // `invariant gl_Position;`: naga takes it on vertex outputs only, and nothing here
    // reorders math between passes.
    if word(0) == "precision" || word(0) == "invariant" && idx.len() <= 3 {
        s.decls.push((start, end, Decl::Drop));
        return Ok(());
    }
    let mut k = 0;
    let (mut storage, mut interp, mut loc) = (String::new(), String::new(), None);
    while k < idx.len() {
        let w = word(k);
        if w == "layout" {
            let close = (k..idx.len()).find(|&m| word(m) == ")").unwrap_or(idx.len() - 1);
            let inner: Vec<&str> = (k + 2..close).map(word).collect();
            if let Some(p) = inner.iter().position(|w| *w == "location") {
                loc = inner.get(p + 2).and_then(|v| v.parse().ok());
            }
            k = close + 1;
        } else if matches!(w, "attribute" | "varying" | "uniform" | "in" | "out" | "buffer") {
            storage = w.to_string();
            k += 1;
        } else if matches!(w, "flat" | "smooth" | "centroid" | "invariant") {
            if w != "invariant" {
                interp = w.to_string();
            }
            k += 1;
        } else if PRECISION.contains(&w) {
            k += 1;
        } else {
            break;
        }
    }
    if storage.is_empty() || k >= idx.len() {
        return Ok(()); // const, struct, prototype, plain global: kept
    }
    let ty = s.toks[idx[k]].text.clone();
    if storage == "uniform" && word((k + 1).min(idx.len() - 1)) == "{" {
        let close = (k..idx.len()).rev().find(|&m| word(m) == "}").unwrap_or(idx.len() - 1);
        let inst = (close + 1 < idx.len() && word(close + 1) != ";").then(|| s.toks[idx[close + 1]].orig.clone()).unwrap_or_default();
        s.blocks.push((s.toks[idx[k]].orig.clone(), inst));
        let b = s.blocks.len() - 1;
        s.decls.push((idx[k], end, Decl::Block(b)));
        // Qualifiers before the block name are re-emitted.
        s.decls.push((start, idx[k], Decl::Drop));
        return Ok(());
    }
    // Declarators: name ([N])? (, name ([N])?)*
    let mut vars = Vec::new();
    let mut m = k + 1;
    while m < idx.len() {
        let t = &s.toks[idx[m]];
        if !t.ident {
            m += 1;
            continue;
        }
        let mut v = Var { name: t.orig.clone(), emitted: t.text.clone(), ty: ty.clone(), array: 0, loc, interp: interp.clone() };
        if m + 1 < idx.len() && word(m + 1) == "[" {
            v.array = word(m + 2).parse().map_err(|_| format!("array size of '{}' must be a literal", v.name))?;
            m += 3;
        }
        vars.push(v);
        m += 1;
        while m < idx.len() && word(m) != "," {
            m += 1;
        }
    }
    let sampler = ty.contains("sampler");
    let list = |out: &mut Vec<Var>, vars: Vec<Var>| {
        let first = out.len();
        out.extend(vars);
        (first..out.len()).collect::<Vec<_>>()
    };
    let d = match (storage.as_str(), stage) {
        ("uniform", _) if sampler => Decl::Sampler(list(&mut s.samplers, vars)),
        ("uniform", _) => {
            s.uniforms.extend(vars);
            Decl::Uniform
        }
        ("attribute" | "in", Stage::Vertex) | ("varying" | "in", Stage::Fragment) => Decl::In(list(&mut s.ins, vars)),
        ("varying" | "out", Stage::Vertex) | ("out", Stage::Fragment) => Decl::Out(list(&mut s.outs, vars)),
        _ => return Err(format!("'{storage}' is not allowed here")),
    };
    s.decls.push((start, end, d));
    Ok(())
}

impl Scan {
    /// Whether the global `name` is used outside its declaration (GLSL's "static use").
    pub fn uses(&self, name: &str) -> bool {
        let mut prev = "";
        self.toks.iter().enumerate().filter(|(_, t)| !blank(t)).any(|(i, t)| {
            let member = std::mem::replace(&mut prev, t.text.as_str()) == ".";
            t.ident && t.orig == name && !member && !self.decls.iter().any(|d| (d.0..d.1).contains(&i))
        })
    }
}

/// Locations a type takes (matrices: one per column).
pub fn slots(ty: &str) -> u32 {
    match ty.strip_prefix("mat").or_else(|| ty.strip_prefix("dmat")) {
        Some(r) => r.chars().next().and_then(|c| c.to_digit(10)).unwrap_or(1),
        None => 1,
    }
}

/// The texture / sampler type names for a sampler type.
fn sampler_types(ty: &str) -> (String, &'static str, String) {
    let shadow = ty.ends_with("Shadow");
    let base = ty.trim_end_matches("Shadow");
    let prefix = &base[..base.find("sampler").unwrap_or(0)];
    let dim = &base[base.find("sampler").map_or(0, |p| p + 7)..];
    (format!("{prefix}texture{dim}"), if shadow { "samplerShadow" } else { "sampler" }, ty.to_string())
}

/// The std140 member type of a loose bool or bvec uniform (not arrays).
fn bool_as_int(v: &Var) -> Option<&'static str> {
    match (v.ty.as_str(), v.array) {
        ("bool", 0) => Some("int"),
        ("bvec2", 0) => Some("ivec2"),
        ("bvec3", 0) => Some("ivec3"),
        ("bvec4", 0) => Some("ivec4"),
        _ => None,
    }
}

fn is_sampler_type(w: &str) -> bool {
    w.strip_prefix(['i', 'u']).unwrap_or(w).starts_with("sampler") && w.len() > "sampler".len()
}

/// Names declared or defined as functions at global scope (and, harmlessly, constructors in
/// global initialisers: those never take a sampler).
fn function_names(toks: &[Tok]) -> std::collections::HashSet<&str> {
    let mut out = std::collections::HashSet::new();
    let (mut braces, mut prev) = (0i32, None::<&Tok>);
    for t in toks.iter().filter(|t| !blank(t) && !t.text.starts_with('#')) {
        match t.text.as_str() {
            "{" => braces += 1,
            "}" => braces -= 1,
            "(" if braces == 0 => {
                if let Some(p) = prev.filter(|p| p.ident && p.text != "layout") {
                    out.insert(p.text.as_str());
                }
            }
            _ => {}
        }
        prev = Some(t);
    }
    out
}

/// (GL name, emitted identifier) of each texture unit a sampler uniform takes.
pub fn sampler_elements(v: &Var) -> Vec<(String, String)> {
    if v.array == 0 {
        return vec![(v.name.clone(), v.emitted.clone())];
    }
    (0..v.array).map(|k| (format!("{}[{k}]", v.name), format!("{}_{k}", v.emitted))).collect()
}

/// GLSL 450 source for naga.
pub fn emit(s: &Scan, stage: Stage, plan: &Plan) -> String {
    let mut out = String::from("#version 450\n");
    if stage == Stage::Fragment {
        for &k in &s.frag_data {
            let _ = writeln!(out, "layout(location = {k}) out vec4 _sarko_frag{k};");
        }
    }
    let _ = writeln!(out, "float _sarko_pointsize;");
    // naga's GLSL frontend has no modf (three.js packs shadow depth with it).
    if s.toks.iter().any(|t| t.ident && t.text == "modf") {
        for ty in ["float", "vec2", "vec3", "vec4"] {
            let _ = writeln!(out, "{ty} _sarko_modf({ty} x, out {ty} i) {{ i = trunc(x); return x - i; }}");
        }
    }
    let sampler_names: HashMap<&str, &Var> = s.samplers.iter().map(|v| (v.emitted.as_str(), v)).collect();
    let block_binding = if stage == Stage::Vertex { BLOCK_VS } else { BLOCK_FS };
    let mut decl_at: HashMap<usize, (usize, &Decl)> = HashMap::new();
    for (a, b, d) in &s.decls {
        decl_at.insert(*a, (*b, d));
    }
    let uniform_block = || {
        let mut b = String::new();
        if !s.uniforms.is_empty() || stage == Stage::Vertex {
            let _ = write!(b, "layout(std140, set = 0, binding = {block_binding}) uniform _sarko_u{block_binding} {{");
            if stage == Stage::Vertex {
                // Viewport fit (draw.rs): clip xy * vp.xy + vp.zw * w.
                b.push_str(" vec4 _sarko_vp;");
            }
            for v in &s.uniforms {
                let _ = write!(b, " {} {}{};", bool_as_int(v).unwrap_or(&v.ty), v.emitted, if v.array > 0 { format!("[{}]", v.array) } else { String::new() });
            }
            b.push_str(" };\n");
        }
        b
    };
    let mut block_done = false;
    // Matrix IO: what `main` does before and after the page's own.
    let (mut before, mut after) = (String::new(), String::new());
    let gathers = stage == Stage::Fragment && s.ins.iter().any(|v| v.ty.starts_with("mat") && v.array == 0);
    let mut i = 0;
    let n = s.toks.len();
    let funcs = function_names(&s.toks);
    let bools: HashMap<&str, &str> = s.uniforms.iter().filter(|v| bool_as_int(v).is_some()).map(|v| (v.emitted.as_str(), v.ty.as_str())).collect();
    // Sampler parameters of the function being emitted: emitted name -> type.
    let mut params: HashMap<&str, &str> = HashMap::new();
    // One entry per open parenthesis: whether it is a call of one of the shader's functions.
    let mut calls: Vec<bool> = Vec::new();
    let mut braces = 0i32;
    let next = |from: usize| (from..n).find(|&k| !blank(&s.toks[k]));
    // A statement of its own (not of an `if` or a `case`) with more after it in its block.
    let ends_block = |i: usize| {
        (0..i).rev().find(|&k| !blank(&s.toks[k])).is_some_and(|k| [";", "{", "}"].iter().any(|x| is(&s.toks[k], x)))
            && (i..n).find(|&k| is(&s.toks[k], ";")).and_then(|k| next(k + 1)).is_some_and(|k| !is(&s.toks[k], "}"))
    };
    // The `;` of a wrapped `return`.
    let mut leave = None;
    while i < n {
        if Some(i) == s.first_fn && !block_done {
            for &(a, b) in &s.hoist {
                for t in s.toks[a..b].iter().filter(|t| !(t.ident && PRECISION.contains(&t.text.as_str()))) {
                    out.push_str(&t.text);
                }
                out.push('\n');
            }
            out.push_str(&uniform_block());
            block_done = true;
        }
        if let Some(&(_, end)) = s.hoist.iter().find(|h| h.0 == i) {
            i = end;
            continue;
        }
        if let Some((end, d)) = decl_at.get(&i) {
            let arr = |v: &Var| if v.array > 0 { format!("[{}]", v.array) } else { String::new() };
            match d {
                Decl::Drop | Decl::Uniform => {}
                Decl::In(vs) | Decl::Out(vs) => {
                    let (dir, locs) = if matches!(d, Decl::In(_)) { ("in", &plan.in_locs) } else { ("out", &plan.out_locs) };
                    let list = if matches!(d, Decl::In(_)) { &s.ins } else { &s.outs };
                    for &k in vs {
                        let v = &list[k];
                        if dir == "in" && plan.unlinked.contains(&v.name) {
                            let _ = write!(out, "{} {}{}; ", v.ty, v.emitted, arr(v));
                            continue;
                        }
                        let l = locs.get(&v.name).copied().or(v.loc).unwrap_or(0);
                        match v.ty.strip_prefix("mat").filter(|_| v.array == 0) {
                            Some(shape) => {
                                let cols = slots(&v.ty);
                                let column = format!("vec{}", shape.chars().last().unwrap_or('4'));
                                let name = &v.emitted;
                                for c in 0..cols {
                                    let _ = write!(out, "layout(location = {}) {} {dir} {column} _sarko_{name}_{c}; ", l + c, v.interp);
                                    if dir == "in" {
                                        let _ = write!(before, "{name}[{c}] = _sarko_{name}_{c}; ");
                                    } else {
                                        let _ = write!(after, "_sarko_{name}_{c} = {name}[{c}]; ");
                                    }
                                }
                                let _ = write!(out, "{} {name}; ", v.ty);
                            }
                            None => {
                                let _ = write!(out, "layout(location = {l}) {} {dir} {} {}{}; ", v.interp, v.ty, v.emitted, arr(v));
                            }
                        }
                    }
                }
                Decl::Sampler(vs) => {
                    for &k in vs {
                        let v = &s.samplers[k];
                        let (tex, smp, _) = sampler_types(&v.ty);
                        for (name, id) in sampler_elements(v) {
                            let b = SAMPLERS + 2 * plan.samplers.get(&name).copied().unwrap_or(k as u32);
                            let _ = write!(out, "layout(set = 0, binding = {b}) uniform {tex} {id}_t; layout(set = 0, binding = {}) uniform {smp} {id}_s; ", b + 1);
                        }
                    }
                }
                Decl::Block(b) => {
                    let name = &s.blocks[*b].0;
                    let binding = BLOCKS + plan.blocks.get(name).copied().unwrap_or(*b as u32);
                    let _ = write!(out, "layout(std140, set = 0, binding = {binding}) uniform ");
                    for t in &s.toks[i..*end] {
                        if !(t.ident && PRECISION.contains(&t.text.as_str())) && !t.text.starts_with('#') {
                            out.push_str(&t.text);
                        }
                    }
                }
            }
            i = *end;
            continue;
        }
        let t = &s.toks[i];
        if t.ident {
            let w = t.text.as_str();
            match w {
                _ if PRECISION.contains(&w) => {}
                "main" if stage == Stage::Vertex || gathers => out.push_str("_sarko_main"),
                "gl_FragColor" if !s.v3 => out.push_str("_sarko_frag0"),
                "gl_FragData" if !s.v3 => {
                    // gl_FragData [ k ] -> _sarko_fragk
                    let rest: Vec<usize> = (i + 1..n).filter(|&k| !blank(&s.toks[k])).take(3).collect();
                    if rest.len() == 3 {
                        let _ = write!(out, "_sarko_frag{}", s.toks[rest[1]].text);
                        i = rest[2] + 1;
                        continue;
                    }
                }
                // naga cannot validate statements after one that always leaves the block (what an
                // #ifdef switches off): it only seems to leave it.
                "return" | "discard" if ends_block(i) => {
                    let _ = write!(out, "if (true) {{ {w}");
                    leave = (i..n).find(|&k| is(&s.toks[k], ";"));
                }
                "modf" => out.push_str("_sarko_modf"),
                "gl_PointSize" => out.push_str("_sarko_pointsize"),
                "gl_VertexID" => out.push_str("int(gl_VertexIndex)"),
                "gl_InstanceID" => out.push_str("int(gl_InstanceIndex)"),
                // naga has no `const` parameters.
                "const" if braces == 0 && !calls.is_empty() => {}
                "gl_PointCoord" => out.push_str("vec2(0.5)"),
                "gl_FragDepthEXT" => out.push_str("gl_FragDepth"),
                "texture2D" | "textureCube" | "texture3D" if !s.v3 => out.push_str("texture"),
                "texture2DProj" if !s.v3 => out.push_str("textureProj"),
                "texture2DLod" | "textureCubeLod" | "texture2DLodEXT" | "textureCubeLodEXT" => out.push_str("textureLod"),
                "texture2DProjLod" | "texture2DProjLodEXT" => out.push_str("textureProjLod"),
                "texture2DGradEXT" | "textureCubeGradEXT" => out.push_str("textureGrad"),
                // A sampler parameter of a definition or prototype.
                _ if braces == 0 && !calls.is_empty() && is_sampler_type(w) => {
                    let mut k = next(i + 1);
                    while k.is_some_and(|k| PRECISION.contains(&s.toks[k].text.as_str())) {
                        k = next(k.unwrap_or(n) + 1);
                    }
                    match k.filter(|&k| s.toks[k].ident) {
                        Some(k) => {
                            let p = s.toks[k].text.as_str();
                            let (tex, smp, _) = sampler_types(w);
                            let _ = write!(out, "{tex} {p}_t, {smp} {p}_s");
                            params.insert(p, w);
                            i = k + 1;
                            continue;
                        }
                        None => out.push_str(w),
                    }
                }
                _ => match params.get(w).copied().or_else(|| sampler_names.get(w).map(|v| v.ty.as_str())) {
                    Some(ty) => {
                        let mut id = w.to_string();
                        // s[2] of a sampler array: element 2's pair.
                        if !params.contains_key(w) && sampler_names.get(w).is_some_and(|v| v.array > 0) {
                            let open = next(i + 1).filter(|&k| is(&s.toks[k], "["));
                            let index = open.and_then(|k| next(k + 1));
                            let close = index.and_then(|k| next(k + 1)).filter(|&k| is(&s.toks[k], "]"));
                            if let (Some(index), Some(close)) = (index, close) {
                                if let Ok(x) = s.toks[index].text.trim_end_matches('u').parse::<u32>() {
                                    let _ = write!(id, "_{x}");
                                    i = close;
                                }
                            }
                        }
                        if calls.last() == Some(&true) {
                            let _ = write!(out, "{id}_t, {id}_s");
                        } else {
                            let (_, _, comb) = sampler_types(ty);
                            let _ = write!(out, "{comb}({id}_t, {id}_s)");
                        }
                    }
                    None => match bools.get(w) {
                        // Not a member or swizzle of the same name.
                        Some(ty) if braces > 0 && (0..i).rev().find(|&k| !blank(&s.toks[k])).is_none_or(|k| !is(&s.toks[k], ".")) => {
                            let _ = write!(out, "{ty}({w})");
                        }
                        _ => out.push_str(w),
                    },
                },
            }
        } else {
            match t.text.as_str() {
                "(" => {
                    let prev = (0..i).rev().find(|&k| !blank(&s.toks[k]));
                    calls.push(prev.is_some_and(|k| funcs.contains(s.toks[k].text.as_str())));
                }
                ")" => {
                    calls.pop();
                }
                "{" => braces += 1,
                "}" => {
                    braces -= 1;
                    if braces == 0 {
                        params.clear();
                    }
                }
                ";" if braces == 0 => params.clear(),
                _ => {}
            }
            out.push_str(&t.text);
            if leave == Some(i) {
                out.push_str(" }");
            }
        }
        i += 1;
    }
    if !block_done {
        out.push_str(&uniform_block());
    }
    if stage == Stage::Vertex {
        let _ = write!(out, "\nvoid main() {{ {before}_sarko_main(); {after}gl_Position.xy = gl_Position.xy * _sarko_vp.xy + _sarko_vp.zw * gl_Position.w; gl_Position.y = -gl_Position.y; gl_Position.z = (gl_Position.z + gl_Position.w) * 0.5; }}\n");
    } else if gathers {
        let _ = write!(out, "\nvoid main() {{ {before}_sarko_main(); }}\n");
    }
    out
}

/// naga's GLSL frontend over the emitted source. Err: the info log.
pub fn parse(src: &str, stage: Stage) -> Result<naga::Module, String> {
    let mut defines = naga::FastHashMap::default();
    for d in DEFINES {
        defines.insert(d.to_string(), "1".to_string());
    }
    let stage = if stage == Stage::Vertex { naga::ShaderStage::Vertex } else { naga::ShaderStage::Fragment };
    naga::front::glsl::Frontend::default().parse(&naga::front::glsl::Options { stage, defines }, src).map_err(|e| e.emit_to_string(src))
}

/// Validate a module (what wgpu would reject at pipeline creation, reported at link time).
pub fn validate(m: &naga::Module) -> Result<naga::valid::ModuleInfo, String> {
    naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(m).map_err(|e| format!("{e:?}").chars().take(400).collect())
}
