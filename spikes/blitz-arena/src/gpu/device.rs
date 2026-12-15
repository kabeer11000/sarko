//! The process-wide wgpu adapter and device creation (requestAdapter/requestDevice).

use super::desc;
use super::table::{lock, Dev, Errs};
use serde_json::Value as V;
use std::sync::{Arc, Mutex, OnceLock};
use vello::wgpu;

/// (instance, adapter) or None without a usable GPU. Initialised outside every arena.
fn adapter() -> Option<&'static (wgpu::Instance, wgpu::Adapter)> {
    static GPU: OnceLock<Option<(wgpu::Instance, wgpu::Adapter)>> = OnceLock::new();
    GPU.get_or_init(|| {
        // The renderer's order (render.rs Gpu::backends): D3D12 first on Windows.
        let order = match wgpu::Backends::from_env() {
            Some(b) => vec![b],
            None if cfg!(windows) => vec![wgpu::Backends::DX12, wgpu::Backends::VULKAN, wgpu::Backends::GL],
            None => vec![wgpu::Backends::all()],
        };
        for backends in order {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                display: None,
                backends,
                flags: wgpu::InstanceFlags::from_build_config().with_env(),
                memory_budget_thresholds: Default::default(),
                backend_options: wgpu::BackendOptions::from_env_or_default(),
            });
            if let Ok(a) = pollster::block_on(wgpu::util::initialize_adapter_from_env_or_default(&instance, None)) {
                return Some((instance, a));
            }
        }
        None
    })
    .as_ref()
}

/// Open the adapter (on_revive's warm-up thread; no arena active).
pub(super) fn warm() {
    let _ = adapter();
}

/// WebGPU feature names (GPUFeatureName) and their wgpu flags.
const FEATURES: &[(&str, wgpu::Features)] = &[
    ("depth-clip-control", wgpu::Features::DEPTH_CLIP_CONTROL),
    ("depth32float-stencil8", wgpu::Features::DEPTH32FLOAT_STENCIL8),
    ("texture-compression-bc", wgpu::Features::TEXTURE_COMPRESSION_BC),
    ("texture-compression-etc2", wgpu::Features::TEXTURE_COMPRESSION_ETC2),
    ("texture-compression-astc", wgpu::Features::TEXTURE_COMPRESSION_ASTC),
    ("timestamp-query", wgpu::Features::TIMESTAMP_QUERY),
    ("indirect-first-instance", wgpu::Features::INDIRECT_FIRST_INSTANCE),
    ("shader-f16", wgpu::Features::SHADER_F16),
    ("rg11b10ufloat-renderable", wgpu::Features::RG11B10UFLOAT_RENDERABLE),
    ("bgra8unorm-storage", wgpu::Features::BGRA8UNORM_STORAGE),
    ("float32-filterable", wgpu::Features::FLOAT32_FILTERABLE),
    ("dual-source-blending", wgpu::Features::DUAL_SOURCE_BLENDING),
    ("clip-distances", wgpu::Features::CLIP_DISTANCES),
];

pub(super) fn features_json(f: wgpu::Features) -> V {
    V::Array(FEATURES.iter().filter(|(_, b)| f.contains(*b)).map(|(n, _)| V::String((*n).into())).collect())
}

/// requestAdapter(): {features, limits, info} or None without a GPU.
pub(super) fn adapter_json() -> Option<String> {
    let (_, a) = adapter()?;
    let info = a.get_info();
    let v = serde_json::json!({
        "features": features_json(a.features()),
        "limits": serde_json::to_value(a.limits()).ok()?,
        "info": { "vendor": format!("{:04x}", info.vendor), "architecture": "", "device": format!("{:04x}", info.device), "description": info.name },
    });
    Some(v.to_string())
}

pub(super) fn create_device(v: &V) -> Result<Dev, desc::E> {
    let t0 = std::time::Instant::now();
    let (_, a) = adapter().ok_or_else(|| desc::E::Op("no GPU adapter".into()))?;
    let t_adapter = t0.elapsed().as_secs_f64() * 1000.0;
    let mut features = wgpu::Features::empty();
    for n in v.get("requiredFeatures").and_then(V::as_array).into_iter().flatten() {
        let n = n.as_str().unwrap_or("");
        let f = FEATURES.iter().find(|f| f.0 == n).ok_or_else(|| desc::E::Type(format!("unknown feature '{n}'")))?.1;
        if !a.features().contains(f) {
            return Err(desc::E::Type(format!("feature '{n}' is not supported by the adapter")));
        }
        features |= f;
    }
    // requiredLimits over the WebGPU defaults, by their WebGPU names (wgpu-types serde).
    let mut limits = serde_json::to_value(wgpu::Limits::default()).map_err(|e| desc::E::Op(e.to_string()))?;
    if let (Some(req), Some(obj)) = (v.get("requiredLimits").and_then(V::as_object), limits.as_object_mut()) {
        for (k, val) in req {
            if val.is_null() {
                continue;
            }
            match obj.get_mut(k) {
                Some(slot) => *slot = val.clone(),
                None => return Err(desc::E::Op(format!("unknown limit '{k}'"))),
            }
        }
    }
    let limits: wgpu::Limits = serde_json::from_value(limits).map_err(|e| desc::E::Type(e.to_string()))?;
    let dd = wgpu::DeviceDescriptor {
        label: None,
        required_features: features,
        required_limits: limits,
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    };
    let (device, queue) = pollster::block_on(a.request_device(&dd)).map_err(|e| desc::E::Op(e.to_string()))?;
    if std::env::var_os("SARKO_GPU_TRACE").is_some() {
        eprintln!("gpu: adapter {t_adapter:.1} ms, device {:.1} ms ({:?})", t0.elapsed().as_secs_f64() * 1000.0 - t_adapter, a.get_info().backend);
    }
    let errs = Arc::new(Mutex::new(Errs::default()));
    let sink = errs.clone();
    device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
        let (kind, msg) = match e {
            wgpu::Error::OutOfMemory { .. } => (1, "out of memory".to_string()),
            wgpu::Error::Validation { description, .. } => (0, description),
            wgpu::Error::Internal { description, .. } => (2, description),
        };
        lock(&sink).report(kind, msg);
    }));
    Ok(Dev { device, queue, errs })
}
