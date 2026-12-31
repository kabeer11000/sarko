//! The process-wide wgpu adapter and device creation (requestAdapter/requestDevice).

use super::desc;
use super::table::{lock, Dev, Errs};
use serde_json::Value as V;
use std::sync::{Arc, Mutex, OnceLock};
use vello::wgpu;

/// The GPU renderer's device (render.rs calls `share` once it is up): WebGPU devices whose
/// features and limits it covers are this device, so the first WebGPU call (also after a
/// revive) opens nothing, and canvases can be handed to the compositor without a readback.
struct Shared {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

static SHARED: Mutex<Option<Arc<Shared>>> = Mutex::new(None);

fn shared() -> Option<Arc<Shared>> {
    lock(&SHARED).clone()
}

/// render.rs Gpu::open, outside arenas: the renderer's instance, adapter, device and queue. The
/// newest renderer counts: pages still on an older one's device present by readback.
pub fn share(instance: &wgpu::Instance, adapter: &wgpu::Adapter, device: &wgpu::Device, queue: &wgpu::Queue) {
    let new = Arc::new(Shared { instance: instance.clone(), adapter: adapter.clone(), device: device.clone(), queue: queue.clone() });
    if lock(&SHARED).replace(new).is_some() {
        super::compose::renderer_changed();
    }
}

/// Whether `device` of `instance` is the current renderer's: a texture of any other must not reach
/// vello. wgpu compares devices by an id each instance counts anew: a replaced renderer's device
/// equals the new one without its instance.
pub(super) fn is_renderer(instance: &wgpu::Instance, device: &wgpu::Device) -> bool {
    lock(&SHARED).as_ref().is_some_and(|s| s.instance == *instance && s.device == *device)
}

/// Wait for the shared device's queue and let wgpu free what was dropped (diagnostics, trims).
pub fn poll_shared() {
    if let Some(s) = shared() {
        let _ = s.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

/// The renderer's adapter, else one opened here (renderer's backend order; CPU renderer,
/// content processes). Initialised outside every arena.
fn adapter() -> Option<wgpu::Adapter> {
    if let Some(s) = shared() {
        return Some(s.adapter.clone());
    }
    if super::gl::remote::on() {
        return None; // a sandboxed content process cannot open one
    }
    lock(&OWN).get_or_insert_with(|| {
        for (backends, backend_options) in crate::render::instance_order() {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                display: None,
                backends,
                flags: wgpu::InstanceFlags::from_build_config().with_env(),
                memory_budget_thresholds: Default::default(),
                backend_options,
            });
            if let Ok(a) = pollster::block_on(wgpu::util::initialize_adapter_from_env_or_default(&instance, None)) {
                return Some((instance, a));
            }
        }
        None
    })
    .as_ref()
    .map(|o| o.1.clone())
}

/// (None: not opened yet, or dropped after a device loss.)
static OWN: Mutex<Option<Option<(wgpu::Instance, wgpu::Adapter)>>> = Mutex::new(None);

/// Whether `create_device` failed because the adapter's device was removed (driver reset, or a
/// call the driver could not survive). D3D12 has one device per adapter: it stays removed, and
/// so does every later request, until all references are dropped (`reset`).
pub(super) fn is_lost(e: &desc::E) -> bool {
    matches!(e, desc::E::Op(m) if m.contains("lost"))
}

/// Forget the own adapter; the next use opens a new one. The caller drops the devices first.
pub(super) fn reset() {
    let old = lock(&OWN).take();
    drop(old);
}

/// (UNMASKED_VENDOR_WEBGL, UNMASKED_RENDERER_WEBGL): the adapter's vendor and name with the
/// backend, e.g. ("NVIDIA Corporation", "NVIDIA GeForce GTX 1070 (Dx12)"). None: no adapter here
/// or, in a content process, in the broker. Computed once, outside arenas; the caller gets copies.
pub fn adapter_desc() -> Option<(String, String)> {
    static DESC: OnceLock<Option<(String, String)>> = OnceLock::new();
    crate::arena::outside(|| {
        DESC.get_or_init(|| match adapter().map(|a| a.get_info()) {
            Some(i) => {
                let vendor = match i.vendor {
                    0x10de => "NVIDIA Corporation".to_string(),
                    0x1002 | 0x1022 => "AMD".to_string(),
                    0x8086 => "Intel".to_string(),
                    0x1414 => "Microsoft".to_string(),
                    0x5143 => "Qualcomm".to_string(),
                    0x106b => "Apple".to_string(),
                    v => format!("0x{v:04x}"),
                };
                Some((vendor, format!("{} ({:?})", i.name, i.backend)))
            }
            None => super::gl::remote::adapter(),
        })
        .clone()
    })
}

/// Open the adapter (on_revive's warm-up thread; no arena active).
pub(super) fn warm() {
    let _ = adapter();
}

/// Run `f` with error scopes on `on` (None: the renderer's device; wgpu's scopes are per thread, so the
/// render thread's errors stay its own): the errors `f` caused there, by GPUErrorFilter index.
pub(super) fn scoped<R>(on: Option<wgpu::Device>, f: impl FnOnce() -> R) -> (R, Vec<(u8, String)>) {
    let Some(device) = on.or_else(|| shared().map(|s| s.device.clone())) else { return (f(), Vec::new()) };
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let r = f();
    let mut errs = Vec::new();
    for (k, g) in [(0, validation), (2, internal), (1, oom)] {
        if let Some(e) = pollster::block_on(g.pop()) {
            errs.push((k, message(e)));
        }
    }
    (r, errs)
}

fn message(e: wgpu::Error) -> String {
    match e {
        wgpu::Error::OutOfMemory { .. } => "out of memory".to_string(),
        wgpu::Error::Validation { description, .. } | wgpu::Error::Internal { description, .. } => description,
    }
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

fn features_json(f: wgpu::Features) -> V {
    V::Array(FEATURES.iter().filter(|(_, b)| f.contains(*b)).map(|(n, _)| V::String((*n).into())).collect())
}

/// requestAdapter(): {features, limits, info} or None without a GPU.
pub(super) fn adapter_json() -> Option<String> {
    let a = adapter()?;
    let info = a.get_info();
    let v = serde_json::json!({
        "features": features_json(a.features()),
        "limits": serde_json::to_value(a.limits()).ok()?,
        // WebGPU's defaults for the limits wgpu knows (device.limits when none are required).
        "defaults": serde_json::to_value(wgpu::Limits::default()).ok()?,
        "info": { "vendor": format!("{:04x}", info.vendor), "architecture": "", "device": format!("{:04x}", info.device), "description": info.name },
    });
    Some(v.to_string())
}

/// The limits WebGL's device needs over WebGPU's defaults: eight RGBA8 draw buffers.
pub(super) fn gl_request() -> V {
    match adapter() {
        Some(a) => serde_json::json!({ "requiredLimits": { "maxColorAttachmentBytesPerSample": crate::render::color_bytes(&a) } }),
        None => serde_json::json!({}),
    }
}

pub(super) fn create_device(v: &V) -> Result<Dev, desc::E> {
    let t0 = std::time::Instant::now();
    let a = adapter().ok_or_else(|| desc::E::Op("no GPU adapter".into()))?;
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
    let mut limits = serde_json::to_value(crate::render::device_limits()).map_err(|e| desc::E::Op(e.to_string()))?;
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
    let errs = Arc::new(Mutex::new(Errs::default()));
    if let Some(s) = shared().filter(|s| s.device.features().contains(features) && limits.check_limits(&s.device.limits())) {
        // Errors on it come back through `scoped` (table::with), not a device callback.
        return Ok(Dev { device: s.device.clone(), queue: s.queue.clone(), errs, shared: Some(s.instance.clone()) });
    }
    let dd = wgpu::DeviceDescriptor {
        label: None,
        required_features: features,
        required_limits: limits,
        memory_hints: crate::render::memory_hints(),
        ..Default::default()
    };
    let (device, queue) = pollster::block_on(a.request_device(&dd)).map_err(|e| desc::E::Op(e.to_string()))?;
    if std::env::var_os("SARKO_GPU_TRACE").is_some() {
        log::info!(target: "gpu", "adapter {t_adapter:.1} ms, device {:.1} ms ({:?})", t0.elapsed().as_secs_f64() * 1000.0 - t_adapter, a.get_info().backend);
    }
    let sink = errs.clone();
    device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
        let kind = match e {
            wgpu::Error::OutOfMemory { .. } => 1,
            wgpu::Error::Validation { .. } => 0,
            wgpu::Error::Internal { .. } => 2,
        };
        lock(&sink).report(kind, message(e));
    }));
    Ok(Dev { device, queue, errs, shared: None })
}
