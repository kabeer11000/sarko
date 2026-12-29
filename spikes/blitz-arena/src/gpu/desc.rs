//! WebGPU descriptors (JSON from webgpu.js, GPU objects as ids) -> wgpu objects. Enum strings
//! go through wgpu-types' serde names, which are the WebGPU ones.

use super::table::{Obj, Table};
use serde_json::Value as V;
use vello::wgpu;

pub(super) enum E {
    /// A TypeError (bad enum value or dictionary member): thrown.
    Type(String),
    /// A validation error: reported to the device, the object is invalid.
    Invalid(String),
    /// requestDevice failure (OperationError).
    Op(String),
    /// An out-of-memory error: reported to the device, the object is invalid.
    Oom(String),
}

/// Largest texture handed to the driver. Far beyond it, D3D12 removes the device instead of
/// failing the allocation, which takes every WebGPU and WebGL context of the process with it.
const MAX_TEXTURE_BYTES: u64 = 4 << 30;

type R<T> = Result<T, E>;

pub(super) fn en<T: serde::de::DeserializeOwned>(s: &str) -> R<T> {
    serde_json::from_value(V::String(s.to_string())).map_err(|_| E::Type(format!("invalid enum value '{s}'")))
}

fn en_or<T: serde::de::DeserializeOwned>(v: &V, k: &str, d: T) -> R<T> {
    match v.get(k).and_then(V::as_str) {
        Some(s) => en(s),
        None => Ok(d),
    }
}

pub(super) fn u(v: &V, k: &str, d: u64) -> u64 {
    v.get(k).and_then(V::as_f64).map_or(d, |x| x as u64)
}

fn u32_(v: &V, k: &str, d: u32) -> u32 {
    u(v, k, d as u64) as u32
}

fn f(v: &V, k: &str, d: f64) -> f64 {
    v.get(k).and_then(V::as_f64).unwrap_or(d)
}

fn b(v: &V, k: &str) -> bool {
    v.get(k).and_then(V::as_bool).unwrap_or(false)
}

fn label(v: &V) -> Option<&str> {
    v.get("label").and_then(V::as_str)
}

/// A GPU object reference: webgpu.js writes them as "#<id>" (so the log compaction in mod.rs
/// can tell ids from other numbers); bare numbers are accepted too.
pub(super) fn id(v: &V) -> u32 {
    match v {
        V::String(s) => s.strip_prefix('#').and_then(|n| n.parse().ok()).unwrap_or(0),
        _ => v.as_f64().unwrap_or(0.0) as u32,
    }
}

/// GPUExtent3D / GPUOrigin3D: a sequence or a dictionary.
pub(super) fn extent(v: &V) -> wgpu::Extent3d {
    if let Some(a) = v.as_array() {
        let g = |i: usize, d: u32| a.get(i).and_then(V::as_f64).map_or(d, |x| x as u32);
        return wgpu::Extent3d { width: g(0, 1), height: g(1, 1), depth_or_array_layers: g(2, 1) };
    }
    wgpu::Extent3d { width: u32_(v, "width", 1), height: u32_(v, "height", 1), depth_or_array_layers: u32_(v, "depthOrArrayLayers", 1) }
}

pub(super) fn origin(v: Option<&V>) -> wgpu::Origin3d {
    let Some(v) = v else { return wgpu::Origin3d::ZERO };
    if let Some(a) = v.as_array() {
        let g = |i: usize| a.get(i).and_then(V::as_f64).map_or(0, |x| x as u32);
        return wgpu::Origin3d { x: g(0), y: g(1), z: g(2) };
    }
    wgpu::Origin3d { x: u32_(v, "x", 0), y: u32_(v, "y", 0), z: u32_(v, "z", 0) }
}

macro_rules! get {
    ($t:expr, $v:expr, $pat:ident, $what:literal) => {
        match $t.obj(id($v)) {
            Some(Obj::$pat(x)) => x,
            _ => return Err(E::Invalid(concat!("invalid ", $what).into())),
        }
    };
}

pub(super) fn buffer_of<'a>(t: &'a Table, v: &V) -> R<&'a wgpu::Buffer> {
    match t.obj(id(v)) {
        Some(Obj::Buffer { b, .. }) => Ok(b),
        _ => Err(E::Invalid("invalid GPUBuffer".into())),
    }
}

pub(super) fn texture_of<'a>(t: &'a Table, v: &V) -> R<&'a wgpu::Texture> {
    match t.obj(id(v)) {
        Some(Obj::Texture { t, .. }) => Ok(t),
        _ => Err(E::Invalid("invalid GPUTexture".into())),
    }
}

pub(super) fn view_of<'a>(t: &'a Table, v: &V) -> R<&'a wgpu::TextureView> {
    Ok(get!(t, v, View, "GPUTextureView"))
}

/// Uncompressed, single-sample color formats get COPY_SRC|COPY_DST so they can be saved and
/// restored across hibernation.
pub(super) fn saveable(format: wgpu::TextureFormat, samples: u32) -> bool {
    samples == 1 && !format.is_depth_stencil_format() && !format.is_compressed() && format.block_copy_size(None).is_some()
}

pub(super) fn create(t: &Table, op: i32, _id: u32, parent: u32, dev: u32, v: &V) -> R<Obj> {
    let d = t.dev(dev).map_err(E::Invalid)?;
    let device = &d.device;
    Ok(match op {
        964 => {
            let size = u(v, "size", 0);
            let usage = u32_(v, "usage", 0);
            // Checked here: the copy usages added below would hide these from wgpu.
            if usage == 0 || usage & !0x3ff != 0 || (usage & 1 != 0 && usage & !(1 | 8) != 0) || (usage & 2 != 0 && usage & !(2 | 4) != 0) {
                return Err(E::Invalid(format!("invalid buffer usage {usage:#x}")));
            }
            let mut wu = wgpu::BufferUsages::from_bits_truncate(usage);
            // Extra copy usages for freeze/revive, within what each map mode allows.
            wu |= if usage & 1 != 0 { wgpu::BufferUsages::COPY_DST } else if usage & 2 != 0 { wgpu::BufferUsages::COPY_SRC } else { wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST };
            let mut at_creation = b(v, "mappedAtCreation");
            let mut page_mapped = at_creation;
            if t.rebuilding {
                // Mapped again if the page had it mapped, or to fill a MAP_WRITE buffer.
                let saved = t.remap.get(&_id).copied();
                page_mapped = saved == Some(true) && size % 4 == 0;
                at_creation = saved.is_some_and(|m| m || usage & 2 != 0) && size % 4 == 0;
            }
            if at_creation && size % 4 != 0 {
                return Err(E::Invalid("mappedAtCreation size must be a multiple of 4".into()));
            }
            let buf = device.create_buffer(&wgpu::BufferDescriptor { label: label(v), size, usage: wu, mapped_at_creation: at_creation && size > 0 });
            let mapped = page_mapped.then_some((0, size));
            Obj::Buffer { b: buf, usage, mapped }
        }
        965 => {
            let format: wgpu::TextureFormat = en(v.get("format").and_then(V::as_str).unwrap_or(""))?;
            let samples = u32_(v, "sampleCount", 1);
            let bits = u32_(v, "usage", 0);
            // Checked here: the copy usages added below would hide these from wgpu.
            if bits == 0 || bits & !0x1f != 0 {
                return Err(E::Invalid(format!("invalid texture usage {bits:#x}")));
            }
            let mut usage = wgpu::TextureUsages::from_bits_truncate(bits);
            if saveable(format, samples) {
                usage |= wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST;
            }
            let mut vf = Vec::new();
            for x in v.get("viewFormats").and_then(V::as_array).into_iter().flatten() {
                vf.push(en::<wgpu::TextureFormat>(x.as_str().unwrap_or(""))?);
            }
            let size = extent(v.get("size").unwrap_or(&V::Null));
            let l = device.limits();
            let texel = format.block_copy_size(None).unwrap_or(4) as u64 / (format.block_dimensions().0 * format.block_dimensions().1) as u64;
            let bytes = (size.width as u64 * size.height as u64 * size.depth_or_array_layers as u64).saturating_mul(texel.max(1) * samples.max(1) as u64);
            // Over-limit sizes go on to wgpu: those are validation errors.
            if bytes > MAX_TEXTURE_BYTES && size.width.max(size.height) <= l.max_texture_dimension_2d && size.depth_or_array_layers <= l.max_texture_array_layers {
                return Err(E::Oom(format!("texture of {} MB", bytes >> 20)));
            }
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: label(v),
                size,
                mip_level_count: u32_(v, "mipLevelCount", 1),
                sample_count: samples,
                dimension: en_or(v, "dimension", wgpu::TextureDimension::D2)?,
                format,
                usage,
                view_formats: &vf,
            });
            Obj::Texture { t: tex, canvas: false, usage: bits }
        }
        966 => {
            let (tex, allowed) = match t.obj(parent) {
                Some(Obj::Texture { t, usage, .. }) => (t, *usage),
                _ => return Err(E::Invalid("createView: invalid GPUTexture".into())),
            };
            let opt = |k: &str| v.get(k).and_then(V::as_f64).map(|x| x as u32);
            let format = match v.get("format").and_then(V::as_str) {
                Some(s) => Some(en(s)?),
                None => None,
            };
            if opt("usage").is_some_and(|u| u & !allowed != 0) {
                return Err(E::Invalid("createView: usage is not a subset of the texture usage".into()));
            }
            let dimension = match v.get("dimension").and_then(V::as_str) {
                Some(s) => Some(en(s)?),
                None => None,
            };
            Obj::View(tex.create_view(&wgpu::TextureViewDescriptor {
                label: label(v),
                format,
                dimension,
                usage: opt("usage").filter(|&u| u != 0).map(wgpu::TextureUsages::from_bits_truncate),
                aspect: en_or(v, "aspect", wgpu::TextureAspect::All)?,
                base_mip_level: u32_(v, "baseMipLevel", 0),
                mip_level_count: opt("mipLevelCount"),
                base_array_layer: u32_(v, "baseArrayLayer", 0),
                array_layer_count: opt("arrayLayerCount"),
            }))
        }
        967 => Obj::Sampler(device.create_sampler(&wgpu::SamplerDescriptor {
            label: label(v),
            address_mode_u: en_or(v, "addressModeU", wgpu::AddressMode::ClampToEdge)?,
            address_mode_v: en_or(v, "addressModeV", wgpu::AddressMode::ClampToEdge)?,
            address_mode_w: en_or(v, "addressModeW", wgpu::AddressMode::ClampToEdge)?,
            mag_filter: en_or(v, "magFilter", wgpu::FilterMode::Nearest)?,
            min_filter: en_or(v, "minFilter", wgpu::FilterMode::Nearest)?,
            mipmap_filter: en_or(v, "mipmapFilter", wgpu::MipmapFilterMode::Nearest)?,
            lod_min_clamp: f(v, "lodMinClamp", 0.0) as f32,
            lod_max_clamp: f(v, "lodMaxClamp", 32.0) as f32,
            compare: match v.get("compare").and_then(V::as_str) {
                Some(s) => Some(en(s)?),
                None => None,
            },
            anisotropy_clamp: u32_(v, "maxAnisotropy", 1) as u16,
            border_color: None,
        })),
        968 => {
            let mut entries = Vec::new();
            for e in v.get("entries").and_then(V::as_array).into_iter().flatten() {
                entries.push(wgpu::BindGroupLayoutEntry { binding: u32_(e, "binding", 0), visibility: wgpu::ShaderStages::from_bits_truncate(u32_(e, "visibility", 0)), ty: binding_type(e)?, count: None });
            }
            Obj::Bgl(device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: label(v), entries: &entries }))
        }
        969 => {
            let mut layouts = Vec::new();
            for l in v.get("bindGroupLayouts").and_then(V::as_array).into_iter().flatten() {
                layouts.push(if l.is_null() { None } else { Some(get!(t, l, Bgl, "GPUBindGroupLayout")) });
            }
            Obj::Pl(device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: label(v), bind_group_layouts: &layouts, immediate_size: 0 }))
        }
        970 => bind_group(t, device, v)?,
        971 => {
            let code = v.get("code").and_then(V::as_str).unwrap_or("");
            let m = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: label(v), source: wgpu::ShaderSource::Wgsl(code.into()) });
            let info = pollster::block_on(m.get_compilation_info());
            let msgs: Vec<V> = info
                .messages
                .iter()
                .map(|m| {
                    let ty = match m.message_type {
                        wgpu::CompilationMessageType::Error => "error",
                        wgpu::CompilationMessageType::Warning => "warning",
                        wgpu::CompilationMessageType::Info => "info",
                    };
                    let (line, pos, off, len) = m.location.map_or((0, 0, 0, 0), |l| (l.line_number, l.line_position, l.offset, l.length));
                    serde_json::json!({ "message": m.message, "type": ty, "lineNum": line, "linePos": pos, "offset": off, "length": len })
                })
                .collect();
            Obj::Shader(m, V::Array(msgs).to_string(), code.to_string())
        }
        972 => {
            let c = v.get("compute").unwrap_or(&V::Null);
            let module = shader_of(t, &c["module"])?;
            let layout = layout_of(t, v)?;
            let constants = constants(c);
            let consts: Vec<(&str, f64)> = constants.iter().map(|(k, x)| (k.as_str(), *x)).collect();
            Obj::Compute(device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: label(v),
                layout,
                module,
                entry_point: c.get("entryPoint").and_then(V::as_str),
                compilation_options: wgpu::PipelineCompilationOptions { constants: &consts, zero_initialize_workgroup_memory: true },
                cache: None,
            }))
        }
        973 => super::cmd::render_pipeline(t, device, v)?,
        974 => {
            let index = v.as_f64().unwrap_or(0.0) as u32;
            match t.obj(parent) {
                Some(Obj::Compute(p)) => Obj::Bgl(p.get_bind_group_layout(index)),
                Some(Obj::Render(p)) => Obj::Bgl(p.get_bind_group_layout(index)),
                _ => return Err(E::Invalid("getBindGroupLayout: invalid pipeline".into())),
            }
        }
        992 => {
            let ty = match v.get("type").and_then(V::as_str) {
                Some("occlusion") => wgpu::QueryType::Occlusion,
                Some("timestamp") => wgpu::QueryType::Timestamp,
                _ => return Err(E::Type("invalid GPUQueryType".into())),
            };
            Obj::Query(device.create_query_set(&wgpu::QuerySetDescriptor { label: label(v), ty, count: u32_(v, "count", 0) }))
        }
        _ => return Err(E::Type(format!("not a creating op {op}"))),
    })
}

pub(super) fn shader_of<'a>(t: &'a Table, v: &V) -> R<&'a wgpu::ShaderModule> {
    match t.obj(id(v)) {
        Some(Obj::Shader(m, ..)) => Ok(m),
        _ => Err(E::Invalid("invalid GPUShaderModule".into())),
    }
}

pub(super) fn source_of<'a>(t: &'a Table, v: &V) -> &'a str {
    match t.obj(id(v)) {
        Some(Obj::Shader(_, _, code)) => code,
        _ => "",
    }
}

pub(super) fn constants(stage: &V) -> Vec<(String, f64)> {
    stage.get("constants").and_then(V::as_object).map_or(Vec::new(), |o| o.iter().filter_map(|(k, x)| Some((k.clone(), x.as_f64()?))).collect())
}

/// `layout`: "auto" (None) or a GPUPipelineLayout.
pub(super) fn layout_of<'a>(t: &'a Table, v: &V) -> R<Option<&'a wgpu::PipelineLayout>> {
    match v.get("layout") {
        Some(V::String(s)) if s == "auto" => Ok(None),
        Some(l) => Ok(Some(get!(t, l, Pl, "GPUPipelineLayout"))),
        None => Err(E::Type("layout is required".into())),
    }
}

fn binding_type(e: &V) -> R<wgpu::BindingType> {
    if let Some(x) = e.get("buffer") {
        let ty = match x.get("type").and_then(V::as_str).unwrap_or("uniform") {
            "uniform" => wgpu::BufferBindingType::Uniform,
            "storage" => wgpu::BufferBindingType::Storage { read_only: false },
            "read-only-storage" => wgpu::BufferBindingType::Storage { read_only: true },
            s => return Err(E::Type(format!("invalid GPUBufferBindingType '{s}'"))),
        };
        return Ok(wgpu::BindingType::Buffer { ty, has_dynamic_offset: b(x, "hasDynamicOffset"), min_binding_size: wgpu::BufferSize::new(u(x, "minBindingSize", 0)) });
    }
    if let Some(x) = e.get("sampler") {
        return Ok(wgpu::BindingType::Sampler(match x.get("type").and_then(V::as_str).unwrap_or("filtering") {
            "filtering" => wgpu::SamplerBindingType::Filtering,
            "non-filtering" => wgpu::SamplerBindingType::NonFiltering,
            "comparison" => wgpu::SamplerBindingType::Comparison,
            s => return Err(E::Type(format!("invalid GPUSamplerBindingType '{s}'"))),
        }));
    }
    if let Some(x) = e.get("texture") {
        let sample_type = match x.get("sampleType").and_then(V::as_str).unwrap_or("float") {
            "float" => wgpu::TextureSampleType::Float { filterable: true },
            "unfilterable-float" => wgpu::TextureSampleType::Float { filterable: false },
            "depth" => wgpu::TextureSampleType::Depth,
            "sint" => wgpu::TextureSampleType::Sint,
            "uint" => wgpu::TextureSampleType::Uint,
            s => return Err(E::Type(format!("invalid GPUTextureSampleType '{s}'"))),
        };
        return Ok(wgpu::BindingType::Texture { sample_type, view_dimension: en_or(x, "viewDimension", wgpu::TextureViewDimension::D2)?, multisampled: b(x, "multisampled") });
    }
    if let Some(x) = e.get("storageTexture") {
        let access = match x.get("access").and_then(V::as_str).unwrap_or("write-only") {
            "write-only" => wgpu::StorageTextureAccess::WriteOnly,
            "read-only" => wgpu::StorageTextureAccess::ReadOnly,
            "read-write" => wgpu::StorageTextureAccess::ReadWrite,
            s => return Err(E::Type(format!("invalid GPUStorageTextureAccess '{s}'"))),
        };
        return Ok(wgpu::BindingType::StorageTexture { access, format: en(x.get("format").and_then(V::as_str).unwrap_or(""))?, view_dimension: en_or(x, "viewDimension", wgpu::TextureViewDimension::D2)? });
    }
    Err(E::Invalid("bind group layout entry has no binding type".into()))
}

fn bind_group(t: &Table, device: &wgpu::Device, v: &V) -> R<Obj> {
    let layout = get!(t, &v["layout"], Bgl, "GPUBindGroupLayout");
    let list: Vec<&V> = v.get("entries").and_then(V::as_array).into_iter().flatten().collect();
    // GPUTexture as a resource: its default view (owned here, outlives the descriptor).
    let mut views = Vec::new();
    for e in &list {
        if let Some(Obj::Texture { t: tex, .. }) = e.get("resource").and_then(|r| t.obj(id(r))) {
            views.push(tex.create_view(&Default::default()));
        }
    }
    let mut vi = views.iter();
    let mut entries = Vec::new();
    for e in &list {
        let r = e.get("resource").unwrap_or(&V::Null);
        let resource = if r.is_object() {
            let buffer = buffer_of(t, &r["buffer"])?;
            wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer, offset: u(r, "offset", 0), size: r.get("size").and_then(V::as_f64).and_then(|s| wgpu::BufferSize::new(s as u64)) })
        } else {
            match t.obj(id(r)) {
                Some(Obj::Sampler(s)) => wgpu::BindingResource::Sampler(s),
                Some(Obj::View(view)) => wgpu::BindingResource::TextureView(view),
                Some(Obj::Buffer { b, .. }) => wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: b, offset: 0, size: None }),
                Some(Obj::Texture { .. }) => wgpu::BindingResource::TextureView(vi.next().ok_or_else(|| E::Invalid("bad texture".into()))?),
                _ => return Err(E::Invalid("createBindGroup: invalid resource".into())),
            }
        };
        entries.push(wgpu::BindGroupEntry { binding: u32_(e, "binding", 0), resource });
    }
    Ok(Obj::Bg(device.create_bind_group(&wgpu::BindGroupDescriptor { label: label(v), layout, entries: &entries })))
}
