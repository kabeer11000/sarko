//! WebGPU validation rules wgpu does not enforce: the pipeline stage interfaces (read from
//! the WGSL with naga) and render bundle encoder descriptors.

use naga::{Binding, BuiltIn, Module, ShaderStage, TypeInner};
use serde_json::Value as V;

/// One entry point input or output.
struct Io {
    binding: Binding,
    kind: Option<(naga::ScalarKind, u8)>,
}

fn flatten(m: &Module, ty: naga::Handle<naga::Type>, binding: Option<&Binding>, out: &mut Vec<Io>) {
    let kind = match m.types[ty].inner {
        TypeInner::Scalar(s) => Some((s.kind, 1)),
        TypeInner::Vector { size, scalar } => Some((scalar.kind, size as u8)),
        TypeInner::Struct { ref members, .. } => {
            for f in members {
                flatten(m, f.ty, f.binding.as_ref(), out);
            }
            return;
        }
        _ => None,
    };
    if let Some(b) = binding {
        out.push(Io { binding: b.clone(), kind });
    }
}

/// (inputs, outputs) of the stage's entry point; None leaves the report to wgpu.
fn io(m: &Module, stage: ShaderStage, name: Option<&str>) -> Option<(Vec<Io>, Vec<Io>)> {
    let mut list = m.entry_points.iter().filter(|e| e.stage == stage && name.is_none_or(|n| e.name == n));
    let e = list.next().filter(|_| list.next().is_none())?;
    let (mut ins, mut outs) = (Vec::new(), Vec::new());
    for a in &e.function.arguments {
        flatten(m, a.ty, a.binding.as_ref(), &mut ins);
    }
    if let Some(r) = &e.function.result {
        flatten(m, r.ty, r.binding.as_ref(), &mut outs);
    }
    Some((ins, outs))
}

fn at(list: &[Io], location: u32) -> Option<&Io> {
    list.iter().find(|x| matches!(x.binding, Binding::Location { location: l, .. } if l == location))
}

/// Inter-stage variables, fragment outputs against the color targets, alphaToCoverage.
pub(super) fn render_pipeline(vs_code: &str, fs_code: Option<&str>, v: &V, targets: &[Option<wgpu::ColorTargetState>]) -> Result<(), String> {
    let coverage = v["multisample"]["alphaToCoverageEnabled"].as_bool() == Some(true);
    if coverage {
        let ok = targets.first().and_then(Option::as_ref).is_some_and(|t| t.format.components() == 4 && matches!(t.format.sample_type(None, None), Some(wgpu::TextureSampleType::Float { .. })));
        if fs_code.is_none() || !ok {
            return Err("alphaToCoverage needs a fragment stage whose first target is blendable and has alpha".into());
        }
    }
    if v["fragment"]["targets"].as_array().into_iter().flatten().any(|t| t["writeMask"].as_u64().is_some_and(|w| w > 0xF)) {
        return Err("invalid writeMask".into());
    }
    let Some(fs_code) = fs_code else { return Ok(()) };
    let (Ok(vm), Ok(fm)) = (naga::front::wgsl::parse_str(vs_code), naga::front::wgsl::parse_str(fs_code)) else { return Ok(()) };
    let Some((_, vouts)) = io(&vm, ShaderStage::Vertex, v["vertex"]["entryPoint"].as_str()) else { return Ok(()) };
    let Some((fins, fouts)) = io(&fm, ShaderStage::Fragment, v["fragment"]["entryPoint"].as_str()) else { return Ok(()) };
    for input in &fins {
        let Binding::Location { location, interpolation, sampling, .. } = input.binding else { continue };
        let Some(out) = at(&vouts, location) else { return Err(format!("fragment input {location} has no vertex output")) };
        let Binding::Location { interpolation: i, sampling: s, .. } = out.binding else { continue };
        // An omitted sampling means the default for the interpolation.
        let full = |i, s: Option<naga::Sampling>| s.unwrap_or(if i == Some(naga::Interpolation::Flat) { naga::Sampling::First } else { naga::Sampling::Center });
        if out.kind != input.kind || i != interpolation || full(i, s) != full(interpolation, sampling) {
            return Err(format!("vertex output and fragment input {location} differ in type or interpolation"));
        }
    }
    if coverage && fouts.iter().any(|x| matches!(x.binding, Binding::BuiltIn(BuiltIn::SampleMask))) {
        return Err("alphaToCoverage cannot be used with a sample_mask output".into());
    }
    for (i, target) in targets.iter().enumerate() {
        let Some(t) = target else { continue };
        let Some(out) = at(&fouts, i as u32) else {
            if !t.write_mask.is_empty() {
                return Err(format!("color target {i} has no fragment output, writeMask must be 0"));
            }
            continue;
        };
        let Some((kind, n)) = out.kind else { continue };
        let want = match t.format.sample_type(None, None) {
            Some(wgpu::TextureSampleType::Uint) => naga::ScalarKind::Uint,
            Some(wgpu::TextureSampleType::Sint) => naga::ScalarKind::Sint,
            _ => naga::ScalarKind::Float,
        };
        if kind != want || n < t.format.components() {
            return Err(format!("fragment output {i} does not match the color target format"));
        }
        let reads_alpha = |f: wgpu::BlendFactor| {
            use wgpu::BlendFactor as F;
            matches!(f, F::SrcAlpha | F::OneMinusSrcAlpha | F::SrcAlphaSaturated | F::Src1Alpha | F::OneMinusSrc1Alpha)
        };
        if n < 4 && t.blend.is_some_and(|b| reads_alpha(b.color.src_factor) || reads_alpha(b.color.dst_factor)) {
            return Err(format!("blending reads the source alpha, fragment output {i} must be a vec4"));
        }
    }
    Ok(())
}

/// createRenderBundleEncoder: the attachment formats it will be used with.
pub(super) fn bundle(features: wgpu::Features, v: &V) -> Result<(), String> {
    let parse = |x: &V| x.as_str().and_then(|s| super::desc::en::<wgpu::TextureFormat>(s).ok());
    let renderable = |f: wgpu::TextureFormat| f.guaranteed_format_features(features).allowed_usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT);
    let colors: Vec<&V> = v["colorFormats"].as_array().into_iter().flatten().collect();
    let limit = |k: &str, d: u64| v[k].as_u64().unwrap_or(d);
    if colors.len() as u64 > limit("maxColors", 8) {
        return Err("too many color formats".into());
    }
    let mut bytes = 0u32;
    for c in colors.iter().filter(|c| c.as_str() != Some("")) {
        let f = parse(c).filter(|&f| renderable(f) && !f.is_depth_stencil_format());
        let Some(f) = f else {
            if c.is_null() {
                continue;
            }
            return Err("colorFormats entry is not color renderable".into());
        };
        bytes = bytes.next_multiple_of(f.target_component_alignment().unwrap_or(1)) + f.target_pixel_byte_cost().unwrap_or(0);
    }
    if u64::from(bytes) > limit("maxBytes", 32) {
        return Err("color attachments take too many bytes per sample".into());
    }
    let depth = &v["depthStencilFormat"];
    if !depth.is_null() && !parse(depth).is_some_and(|f| f.is_depth_stencil_format()) {
        return Err("depthStencilFormat is not a depth or stencil format".into());
    }
    if depth.is_null() && colors.iter().all(|c| c.is_null()) {
        return Err("a render bundle needs at least one attachment".into());
    }
    if !matches!(v["sampleCount"].as_u64().unwrap_or(1), 1 | 4) {
        return Err("sampleCount must be 1 or 4".into());
    }
    Ok(())
}
