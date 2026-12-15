//! The tab's GPU objects, outside every arena: adapter (process-wide), devices with their
//! error scopes, and every object by id. Rebuilt from the arena's descriptions after a revive
//! (`rebuild`), read back and dropped at freeze (`freeze`). All of it runs under
//! `arena::outside`.

use super::{desc, Entry, Saved};
use crate::js::{Arg, Ret};
use serde_json::Value as V;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use vello::wgpu;

/// Ids from here on are table-only (command buffers, canvas textures and their views): never
/// logged, gone at freeze.
pub(super) const TRANSIENT: u32 = 1 << 30;

/// Error kinds, as GPUErrorFilter indices: validation, out-of-memory, internal.
pub(super) const VALIDATION: u8 = 0;

/// A device's error scopes and uncaptured errors (filled by wgpu's error callback, which runs
/// synchronously inside the failing call).
#[derive(Default)]
pub(super) struct Errs {
    scopes: Vec<(u8, Option<(u8, String)>)>,
    uncaptured: Vec<(u8, String)>,
    /// Rebuilding after a revive: errors were reported in the object's first life.
    muted: bool,
    /// Errors reported so far (muted ones too): a create that bumps it made an invalid object.
    seq: u64,
}

impl Errs {
    pub(super) fn report(&mut self, kind: u8, msg: String) {
        self.seq += 1;
        if self.muted {
            return;
        }
        if let Some(s) = self.scopes.iter_mut().rev().find(|s| s.0 == kind) {
            s.1.get_or_insert((kind, msg));
        } else if self.uncaptured.len() < 256 {
            self.uncaptured.push((kind, msg));
        }
    }
}

pub(super) struct Dev {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub errs: Arc<Mutex<Errs>>,
}

impl Dev {
    pub(super) fn drain_errors(&self) -> Vec<(u8, String)> {
        std::mem::take(&mut lock(&self.errs).uncaptured)
    }
}

pub(super) enum Obj {
    /// Creation failed validation (the error went to the device); using it is an error too.
    Invalid,
    /// `usage`: what the page asked for (wgpu's has COPY_SRC/COPY_DST added for hibernation).
    /// `mapped`: (offset, size) of the page's current mapping.
    Buffer { b: wgpu::Buffer, usage: u32, mapped: Option<(u64, u64)> },
    /// `canvas`: a canvas context's current texture (not saved; redrawn every frame).
    Texture { t: wgpu::Texture, canvas: bool },
    View(wgpu::TextureView),
    Sampler(wgpu::Sampler),
    Bgl(wgpu::BindGroupLayout),
    Pl(wgpu::PipelineLayout),
    Bg(wgpu::BindGroup),
    Shader(wgpu::ShaderModule, String),
    Compute(wgpu::ComputePipeline),
    Render(wgpu::RenderPipeline),
    Cmd(Option<wgpu::CommandBuffer>),
    Query(wgpu::QuerySet),
}

pub(crate) struct Table {
    slot: usize,
    epoch: u64,
    devs: HashMap<u32, Dev>,
    /// id -> (device id, object).
    pub(super) objs: HashMap<u32, (u32, Obj)>,
    /// Canvas node -> its context's texture id (reused while size and format match).
    canvas: HashMap<u64, u32>,
    /// Ids of command buffers (never logged; above the arena's id range).
    next_cmd: u32,
    /// While rebuilding: buffers to recreate mapped (id -> restore mapped for the page).
    pub(super) remap: HashMap<u32, bool>,
    pub(super) rebuilding: bool,
    /// Destroyed buffers, textures and query sets (skipped at freeze).
    dead: std::collections::HashSet<u32>,
    /// Dedupe of transient objects (see super::dedupes).
    transient: HashMap<u64, u32>,
}

static TABLES: Mutex<Vec<Table>> = Mutex::new(Vec::new());
static EPOCH: AtomicU64 = AtomicU64::new(1);

fn tables() -> MutexGuard<'static, Vec<Table>> {
    // A panic inside wgpu (caught at the native boundary) must not wedge every tab.
    TABLES.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Process-unique: a revived arena's epoch never names a table of this process.
fn next_epoch() -> u64 {
    (std::process::id() as u64) << 32 | EPOCH.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn is_live(slot: usize, epoch: u64) -> bool {
    epoch != 0 && tables().iter().any(|t| t.slot == slot && t.epoch == epoch)
}

pub(super) fn with<R>(slot: usize, f: impl FnOnce(&mut Table) -> R) -> R {
    let mut all = tables();
    let i = match all.iter().position(|t| t.slot == slot) {
        Some(i) => i,
        None => {
            all.push(Table::new(slot, 0));
            all.len() - 1
        }
    };
    f(&mut all[i])
}

/// Replace the slot's table with one rebuilt from `log` and `saved`; returns its epoch.
pub(super) fn rebuild(slot: usize, log: &[Entry], saved: &[Saved]) -> u64 {
    let mut t = Table::new(slot, next_epoch());
    if !log.is_empty() {
        let t0 = std::time::Instant::now();
        t.remap = saved.iter().map(|s| (s.id, s.mapped)).collect();
        t.rebuilding = true;
        for e in log {
            let _ = t.create(e.op, e.id, e.parent, &e.json);
            if e.op == 962 {
                if let Some(d) = t.devs.get(&e.id) {
                    lock(&d.errs).muted = true;
                }
            }
            if e.destroyed {
                t.destroy(e.id);
            }
        }
        let bytes: usize = saved.iter().map(|s| s.data.len()).sum();
        for s in saved {
            t.restore(s);
        }
        t.remap.clear();
        t.rebuilding = false;
        for d in t.devs.values() {
            lock(&d.errs).muted = false;
        }
        if std::env::var_os("SARKO_GPU_TRACE").is_some() {
            eprintln!("gpu: rebuilt {} objects, {} KB contents in {:.1} ms", log.len(), bytes / 1024, t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let epoch = t.epoch;
    let mut all = tables();
    all.retain(|o| o.slot != slot); // the previous document's or life's objects
    all.push(t);
    epoch
}

/// Read back the slot's buffers and textures and drop its GPU objects.
pub(super) fn freeze(slot: usize, epoch: u64) -> Vec<(u32, Vec<u8>, bool)> {
    let t = {
        let mut all = tables();
        let Some(i) = all.iter().position(|t| t.slot == slot) else { return Vec::new() };
        all.remove(i)
    };
    if t.epoch != epoch || epoch == 0 {
        return Vec::new();
    }
    let t0 = std::time::Instant::now();
    let out = super::cmd::read_all(&t);
    if std::env::var_os("SARKO_GPU_TRACE").is_some() {
        eprintln!("gpu: froze {} objects, {} KB read back in {:.1} ms", t.objs.len(), out.iter().map(|o| o.1.len()).sum::<usize>() / 1024, t0.elapsed().as_secs_f64() * 1000.0);
    }
    out
}

// ---------------------------------------------------------------------------------------
// Adapter (process-wide) and devices.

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
pub(super) const FEATURES: &[(&str, wgpu::Features)] = &[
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
    let (_, a) = adapter()?;
    let info = a.get_info();
    let v = serde_json::json!({
        "features": features_json(a.features()),
        "limits": serde_json::to_value(a.limits()).ok()?,
        "info": { "vendor": format!("{:04x}", info.vendor), "architecture": "", "device": format!("{:04x}", info.device), "description": info.name },
    });
    Some(v.to_string())
}

fn create_device(v: &V) -> Result<Dev, desc::E> {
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

// ---------------------------------------------------------------------------------------
// Ops.

fn n(a: &[Arg], i: usize) -> f64 {
    a.get(i).map_or(0.0, Arg::num)
}

impl Table {
    fn new(slot: usize, epoch: u64) -> Table {
        Table { slot, epoch, devs: HashMap::new(), objs: HashMap::new(), canvas: HashMap::new(), next_cmd: TRANSIENT, remap: HashMap::new(), rebuilding: false, dead: Default::default(), transient: HashMap::new() }
    }

    pub(super) fn dev(&self, id: u32) -> Result<&Dev, String> {
        self.devs.get(&id).ok_or_else(|| "invalid GPUDevice".to_string())
    }

    pub(super) fn devs(&self) -> impl Iterator<Item = (&u32, &Dev)> {
        self.devs.iter()
    }

    /// A validation error on device `dev`.
    pub(super) fn invalid(&self, dev: u32, msg: impl Into<String>) {
        if let Some(d) = self.devs.get(&dev) {
            lock(&d.errs).report(VALIDATION, msg.into());
        }
    }

    pub(super) fn obj(&self, id: u32) -> Option<&Obj> {
        self.objs.get(&id).map(|o| &o.1)
    }

    /// The device of object `id` (or `id` itself for a device).
    pub(super) fn dev_of(&self, id: u32) -> u32 {
        if self.devs.contains_key(&id) { id } else { self.objs.get(&id).map_or(0, |o| o.0) }
    }

    /// A creating op (see super::creates). TypeErrors throw; validation errors go to the device
    /// and leave an invalid object.
    pub(super) fn create(&mut self, op: i32, id: u32, parent: u32, json: &str) -> Ret {
        let v: V = match serde_json::from_str(if json.is_empty() { "{}" } else { json }) {
            Ok(v) => v,
            Err(e) => return Ret::Throw(format!("TypeError: bad descriptor: {e}")),
        };
        if op == 962 {
            return match create_device(&v) {
                Ok(d) => {
                    self.devs.insert(id, d);
                    Ret::Num(id as f64)
                }
                Err(desc::E::Type(m)) => Ret::Throw(format!("TypeError: {m}")),
                Err(desc::E::Op(m) | desc::E::Invalid(m)) => Ret::Throw(format!("OperationError: {m}")),
            };
        }
        let dev = self.dev_of(parent);
        let seq = |t: &Table| t.devs.get(&dev).map_or(0, |d| lock(&d.errs).seq);
        let before = seq(self);
        let r = desc::create(self, op, id, parent, dev, &v);
        match r {
            Ok(o) => {
                if seq(self) != before {
                    // wgpu hands out an invalid object: never copy from it (freeze would fail).
                    self.dead.insert(id);
                }
                self.objs.insert(id, (dev, o));
                Ret::Num(id as f64)
            }
            Err(desc::E::Type(m)) => Ret::Throw(format!("TypeError: {m}")),
            Err(desc::E::Invalid(m) | desc::E::Op(m)) => {
                self.invalid(dev, m);
                self.objs.insert(id, (dev, Obj::Invalid));
                Ret::Num(id as f64)
            }
        }
    }

    /// A creating op on a transient parent: a transient id, deduped in the table.
    pub(super) fn create_transient(&mut self, op: i32, key: u64, parent: u32, json: &str) -> Ret {
        if let Some(&id) = self.transient.get(&key) {
            return Ret::Num(id as f64);
        }
        let id = self.next_cmd;
        self.next_cmd += 1;
        let r = self.create(op, id, parent, json);
        if matches!(r, Ret::Num(_)) {
            self.transient.insert(key, id);
        }
        r
    }

    pub(super) fn is_dead(&self, id: u32) -> bool {
        self.dead.contains(&id)
    }

    pub(super) fn destroy(&mut self, id: u32) -> Ret {
        self.dead.insert(id);
        match self.obj(id) {
            Some(Obj::Buffer { b, .. }) => b.destroy(),
            Some(Obj::Texture { t, .. }) => t.destroy(),
            Some(Obj::Query(q)) => q.destroy(),
            _ => {}
        }
        Ret::Undef
    }

    /// Recreated contents (rebuild): see Saved.
    fn restore(&mut self, s: &Saved) {
        let dev = self.dev_of(s.id);
        let Some(d) = self.devs.get(&dev) else { return };
        match self.objs.get_mut(&s.id).map(|o| &mut o.1) {
            Some(Obj::Buffer { b, usage, mapped }) => {
                let len = (s.data.len() as u64).min(b.size()) & !3;
                if b.size() % 4 == 0 && (s.mapped || *usage & 2 != 0) {
                    // Created mapped (desc::buffer): fill, and keep the page's mapping.
                    if let Ok(mut m) = b.get_mapped_range_mut(..) {
                        m.slice(..len as usize).copy_from_slice(&s.data[..len as usize]);
                    }
                    if s.mapped {
                        *mapped = Some((0, b.size()));
                    } else {
                        b.unmap();
                    }
                } else if len > 0 && *usage & 2 == 0 {
                    d.queue.write_buffer(b, 0, &s.data[..len as usize]);
                }
            }
            Some(Obj::Texture { t, .. }) => super::cmd::upload_texture(d, t, &s.data),
            _ => {}
        }
    }

    /// The remaining ops (not creating, not needing the page).
    pub(super) fn op(&mut self, op: i32, a: &[Arg]) -> Ret {
        let id = n(a, 0) as u32;
        match op {
            963 => match self.devs.get(&id) {
                Some(d) => Ret::Str(serde_json::json!({ "features": features_json(d.device.features()), "limits": serde_json::to_value(d.device.limits()).unwrap_or_default() }).to_string()),
                None => Ret::Null,
            },
            975 => match self.obj(id) {
                Some(Obj::Shader(_, info)) => Ret::Str(info.clone()),
                _ => Ret::Str("[]".into()),
            },
            976 => self.map_async(id, n(a, 1) as u32, n(a, 2) as u64, n(a, 3) as u64),
            977 => {
                let (off, size) = (n(a, 1) as u64, n(a, 2) as u64);
                match self.obj(id) {
                    Some(Obj::Buffer { b, mapped: Some((mo, ms)), .. }) if off >= *mo && off + size <= mo + ms && off % 8 == 0 && size % 4 == 0 => {
                        if size == 0 {
                            return Ret::Bytes(Vec::new());
                        }
                        match b.get_mapped_range(off..off + size) {
                            Ok(v) => Ret::Bytes(v.to_vec()),
                            Err(e) => Ret::Throw(format!("OperationError: {e}")),
                        }
                    }
                    _ => Ret::Throw("OperationError: getMappedRange: range not mapped or misaligned".into()),
                }
            }
            978 => {
                let off = n(a, 1) as u64;
                let data = a.get(2).map_or(&[][..], Arg::bytes);
                if let Some(Obj::Buffer { b, mapped: Some(_), .. }) = self.obj(id) {
                    if !data.is_empty() {
                        if let Ok(mut m) = b.get_mapped_range_mut(off..off + data.len() as u64) {
                            m.copy_from_slice(data);
                        }
                    }
                }
                Ret::Undef
            }
            979 => {
                if let Some((_, Obj::Buffer { b, mapped, .. })) = self.objs.get_mut(&id) {
                    if mapped.take().is_some_and(|(_, s)| s > 0) {
                        b.unmap();
                    }
                }
                Ret::Undef
            }
            981 => {
                let cid = self.next_cmd;
                self.next_cmd += 1;
                let cb = super::cmd::encode(self, id, a.get(1).map_or("", Arg::str));
                let o = match cb {
                    Ok(cb) => Obj::Cmd(Some(cb)),
                    Err(m) => {
                        self.invalid(id, m);
                        Obj::Cmd(None)
                    }
                };
                self.objs.insert(cid, (id, o));
                Ret::Num(cid as f64)
            }
            982 => {
                let Some(d) = self.devs.get(&id) else { return Ret::Undef };
                let mut cbs = Vec::new();
                let mut bad = false;
                for c in a.get(1).map_or("", Arg::str).split(',').filter_map(|s| s.parse::<u32>().ok()) {
                    match self.objs.remove(&c) {
                        Some((_, Obj::Cmd(Some(cb)))) => cbs.push(cb),
                        _ => bad = true,
                    }
                }
                if bad {
                    lock(&d.errs).report(VALIDATION, "submit: invalid or already submitted GPUCommandBuffer".into());
                    return Ret::Undef;
                }
                d.queue.submit(cbs);
                Ret::Undef
            }
            983 => {
                let (Some(d), Some(Obj::Buffer { b, .. })) = (self.devs.get(&id), self.obj(n(a, 1) as u32)) else {
                    self.invalid(id, "writeBuffer: invalid buffer");
                    return Ret::Undef;
                };
                d.queue.write_buffer(b, n(a, 2) as u64, a.get(3).map_or(&[][..], Arg::bytes));
                Ret::Undef
            }
            984 => super::cmd::write_texture(self, id, a.get(1).map_or("", Arg::str), a.get(2).map_or(&[][..], Arg::bytes)),
            985 => {
                if let Some(d) = self.devs.get(&id) {
                    lock(&d.errs).scopes.push((n(a, 1) as u8, None));
                }
                Ret::Undef
            }
            986 => {
                let Some(d) = self.devs.get(&id) else { return Ret::Null };
                match lock(&d.errs).scopes.pop() {
                    None => Ret::Str("!empty".into()),
                    Some((_, None)) => Ret::Null,
                    Some((_, Some((k, m)))) => Ret::Str(serde_json::json!([k, m]).to_string()),
                }
            }
            987 => {
                let Some(d) = self.devs.get(&id) else { return Ret::Str("[]".into()) };
                let errs = d.drain_errors();
                Ret::Str(serde_json::to_string(&errs).unwrap_or_default())
            }
            988 => {
                if let Some(d) = self.devs.get(&id) {
                    let _ = d.device.poll(wgpu::PollType::wait_indefinitely());
                }
                Ret::Undef
            }
            989 => self.canvas_texture(id, n(a, 1) as u64, n(a, 2) as u32, n(a, 3) as u32, a.get(4).map_or("", Arg::str), n(a, 5) as u32),
            993 => {
                if let Some(d) = self.devs.get(&id) {
                    d.device.destroy();
                }
                Ret::Undef
            }
            _ => Ret::Throw(format!("unknown gpu op {op}")),
        }
    }

    /// mapAsync(mode, offset, size), completed before returning (the page awaits it in a
    /// later task). "" on success, else the OperationError message (the validation error went
    /// to the device).
    fn map_async(&mut self, id: u32, mode: u32, off: u64, size: u64) -> Ret {
        let dev = self.dev_of(id);
        let Some(d) = self.devs.get(&dev) else { return Ret::Str("invalid device".into()) };
        let Some((_, Obj::Buffer { b, usage, mapped })) = self.objs.get_mut(&id) else {
            self.invalid(dev, "mapAsync: invalid buffer");
            return Ret::Str("invalid buffer".into());
        };
        let want = if mode & 1 != 0 { 1 } else { 2 }; // GPUMapMode READ / WRITE
        let fail = if mapped.is_some() {
            Some("buffer is already mapped")
        } else if mode != 1 && mode != 2 || *usage & want == 0 {
            Some("buffer usage does not allow this map mode")
        } else if off % 8 != 0 || size % 4 != 0 || off + size > b.size() {
            Some("map range out of bounds or misaligned")
        } else {
            None
        };
        if let Some(m) = fail {
            lock(&d.errs).report(VALIDATION, format!("mapAsync: {m}"));
            return Ret::Str(m.into());
        }
        if size == 0 {
            *mapped = Some((off, 0));
            return Ret::Str(String::new());
        }
        let res = Arc::new(Mutex::new(None));
        let r2 = res.clone();
        let m = if want == 1 { wgpu::MapMode::Read } else { wgpu::MapMode::Write };
        b.map_async(m, off..off + size, move |r| *lock(&r2) = Some(r.is_ok()));
        // ponytail: waits for the device to go idle; per-buffer submission tracking would let
        // other queued work keep running.
        let _ = d.device.poll(wgpu::PollType::wait_indefinitely());
        if *lock(&res) == Some(true) {
            *mapped = Some((off, size));
            Ret::Str(String::new())
        } else {
            Ret::Str("map failed".into())
        }
    }

    /// getCurrentTexture(): the canvas's texture, reused while size and format match.
    fn canvas_texture(&mut self, dev: u32, node: u64, w: u32, h: u32, format: &str, usage: u32) -> Ret {
        let Some(d) = self.devs.get(&dev) else { return Ret::Throw("InvalidStateError: invalid device".into()) };
        let Ok(fmt) = desc::en::<wgpu::TextureFormat>(format) else { return Ret::Throw(format!("TypeError: bad format {format}")) };
        if let Some(&id) = self.canvas.get(&node) {
            if let Some((dv, Obj::Texture { t, .. })) = self.objs.get(&id) {
                if *dv == dev && t.width() == w.max(1) && t.height() == h.max(1) && t.format() == fmt && t.usage().bits() & usage == usage {
                    return Ret::Num(id as f64);
                }
            }
            self.objs.remove(&id);
        }
        let t = d.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("canvas"),
            size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: wgpu::TextureUsages::from_bits_truncate(usage) | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let id = self.next_cmd;
        self.next_cmd += 1;
        self.objs.insert(id, (dev, Obj::Texture { t, canvas: true }));
        self.canvas.insert(node, id);
        Ret::Num(id as f64)
    }

    /// Read the canvas texture back as straight-alpha RGBA.
    pub(super) fn present(&mut self, dev: u32, tex: u32, alpha: &str) -> Option<(u32, u32, Vec<u8>)> {
        let d = self.devs.get(&dev)?;
        let Some(Obj::Texture { t, .. }) = self.obj(tex) else { return None };
        let (w, h) = (t.width(), t.height());
        let mut px = super::cmd::read_texture_rgba(d, t)?;
        if alpha == "premultiplied" {
            for p in px.chunks_exact_mut(4) {
                let a = p[3] as u32;
                if a != 0 && a != 255 {
                    for c in &mut p[..3] {
                        *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
        } else {
            px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        }
        Some((w, h, px))
    }

    pub(super) fn copy_external(&mut self, dev: u32, json: &str, w: u32, h: u32, rgba: &[u8]) -> Ret {
        super::cmd::copy_external(self, dev, json, w, h, rgba)
    }
}
