//! The tab's GPU objects, outside every arena: adapter (process-wide), devices with their
//! error scopes, and every object by id. Rebuilt from the arena's descriptions after a revive
//! (`rebuild`), read back and dropped at freeze (`freeze`). All of it runs under
//! `arena::outside`.

use super::{desc, Entry, Saved};
use crate::js::{Arg, Ret};
use serde_json::Value as V;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use vello::wgpu;

/// Ids from here on are table-only (command buffers, canvas textures and their views): never
/// logged, gone at freeze.
pub(super) const TRANSIENT: u32 = 1 << 30;

/// Error kinds, as GPUErrorFilter indices: validation, out-of-memory, internal.
pub(super) const VALIDATION: u8 = 0;
const OUT_OF_MEMORY: u8 = 1;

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
    /// The renderer's device (device.rs), with its instance: never destroyed by a page; errors via `scoped`.
    pub shared: Option<wgpu::Instance>,
}

impl Dev {
    /// Its textures can go to the compositor.
    pub(super) fn is_renderer(&self) -> bool {
        self.shared.as_ref().is_some_and(|i| super::device::is_renderer(i, &self.device))
    }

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
    /// `usage` as the page asked (wgpu's also has the copy usages freeze needs).
    Texture { t: wgpu::Texture, canvas: bool, usage: u32 },
    View(wgpu::TextureView),
    Sampler(wgpu::Sampler),
    Bgl(wgpu::BindGroupLayout),
    Pl(wgpu::PipelineLayout),
    Bg(wgpu::BindGroup),
    /// Module, compilation messages (JSON), WGSL source (iface.rs).
    Shader(wgpu::ShaderModule, String, String),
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
    /// The device the running op works on, and the object it created (shared-device errors
    /// arrive after the op: `with`).
    cur: u32,
    last: Option<u32>,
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
pub(super) fn next_epoch() -> u64 {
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
    let t = &mut all[i];
    t.last = None;
    let (r, errs) = super::device::scoped(t.shared_dev(), || f(&mut *t));
    if !errs.is_empty() {
        if let Some(id) = t.last {
            t.dead.insert(id); // an invalid object: never copied from at freeze
        }
        if let Some(d) = t.devs.get(&t.cur) {
            let mut e = lock(&d.errs);
            for (k, m) in errs {
                e.report(k, m);
            }
        }
    }
    r
}

/// Replace the slot's table with one rebuilt from `log` and `saved`; returns its epoch.
pub(super) fn rebuild(slot: usize, log: &[Entry], saved: &[Saved]) -> u64 {
    let mut t = Table::new(slot, next_epoch());
    if !log.is_empty() {
        let t0 = std::time::Instant::now();
        t.remap = saved.iter().map(|s| (s.id, s.mapped)).collect();
        t.rebuilding = true;
        for e in log {
            let (_, errs) = super::device::scoped(None, || t.create(e.op, e.id, e.parent, &e.json));
            if !errs.is_empty() {
                t.dead.insert(e.id);
            }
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
        super::device::scoped(None, || {
            for s in saved {
                t.restore(s);
            }
        });
        t.remap.clear();
        t.rebuilding = false;
        for d in t.devs.values() {
            lock(&d.errs).muted = false;
        }
        if std::env::var_os("SARKO_GPU_TRACE").is_some() {
            log::info!(target: "gpu", "rebuilt {} objects, {} KB contents in {:.1} ms", log.len(), bytes / 1024, t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let epoch = t.epoch;
    let mut all = tables();
    all.retain(|o| o.slot != slot); // the previous document's or life's objects
    all.push(t);
    epoch
}

/// The own adapter lost its device: every own device in every tab is dead. Drop them and
/// their objects, so that the next request opens a working device. The pages' ops on them
/// become no-ops, as the spec has it for a lost device.
pub(super) fn drop_own_devices() {
    for t in tables().iter_mut() {
        let dead: Vec<u32> = t.devs.iter().filter(|d| d.1.shared.is_none()).map(|d| *d.0).collect();
        t.devs.retain(|_, d| d.shared.is_some());
        t.objs.retain(|_, o| !dead.contains(&o.0));
    }
}

/// The slot's document is gone (tab closed, navigated): drop its GPU objects.
pub(super) fn drop_slot(slot: usize) {
    let gone: Vec<Table> = {
        let mut all = tables();
        let (gone, keep) = std::mem::take(&mut *all).into_iter().partition(|t| t.slot == slot);
        *all = keep;
        gone
    };
    drop(gone); // outside the lock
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
    let (out, _) = super::device::scoped(t.shared_dev(), || super::readback::read_all(&t));
    if std::env::var_os("SARKO_GPU_TRACE").is_some() {
        log::info!(target: "gpu", "froze {} objects, {} KB read back in {:.1} ms", t.objs.len(), out.iter().map(|o| o.1.len()).sum::<usize>() / 1024, t0.elapsed().as_secs_f64() * 1000.0);
    }
    out
}

// ---------------------------------------------------------------------------------------
// Ops.

fn n(a: &[Arg], i: usize) -> f64 {
    a.get(i).map_or(0.0, Arg::num)
}

impl Table {
    fn new(slot: usize, epoch: u64) -> Table {
        Table { slot, epoch, devs: HashMap::new(), objs: HashMap::new(), canvas: HashMap::new(), next_cmd: TRANSIENT, remap: HashMap::new(), rebuilding: false, dead: Default::default(), transient: HashMap::new(), cur: 0, last: None }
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
            return match super::device::create_device(&v) {
                Ok(d) => {
                    self.devs.insert(id, d);
                    Ret::Num(id as f64)
                }
                Err(desc::E::Type(m)) => Ret::Throw(format!("TypeError: {m}")),
                Err(desc::E::Op(m) | desc::E::Invalid(m) | desc::E::Oom(m)) => Ret::Throw(format!("OperationError: {m}")),
            };
        }
        let dev = self.dev_of(parent);
        self.cur = dev;
        let seq = |t: &Table| t.devs.get(&dev).map_or(0, |d| lock(&d.errs).seq);
        let before = seq(self);
        let r = desc::create(self, op, id, parent, dev, &v);
        match r {
            Ok(o) => {
                self.last = Some(id);
                if seq(self) != before {
                    // wgpu hands out an invalid object: never copy from it (freeze would fail).
                    self.dead.insert(id);
                }
                self.objs.insert(id, (dev, o));
                Ret::Num(id as f64)
            }
            Err(desc::E::Type(m)) => Ret::Throw(format!("TypeError: {m}")),
            Err(desc::E::Oom(m)) => {
                if let Some(d) = self.devs.get(&dev) {
                    lock(&d.errs).report(OUT_OF_MEMORY, m);
                }
                self.dead.insert(id);
                self.objs.insert(id, (dev, Obj::Invalid));
                Ret::Num(id as f64)
            }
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

    /// Every JS wrapper of `id` is gone: drop our handle (wgpu keeps what other objects use).
    pub(super) fn release(&mut self, id: u32) {
        self.objs.remove(&id);
        self.dead.remove(&id);
    }

    pub(super) fn is_valid(&self, id: u32) -> bool {
        !self.dead.contains(&id) && !matches!(self.obj(id), Some(Obj::Invalid))
    }

    pub(super) fn is_dead(&self, id: u32) -> bool {
        self.dead.contains(&id)
    }

    pub(super) fn destroy(&mut self, id: u32) -> Ret {
        self.cur = self.dev_of(id);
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
            Some(Obj::Texture { t, .. }) => super::readback::upload_texture(d, t, &s.data),
            _ => {}
        }
    }

    /// The remaining ops (not creating, not needing the page).
    pub(super) fn op(&mut self, op: i32, a: &[Arg]) -> Ret {
        let id = n(a, 0) as u32;
        self.cur = self.dev_of(id);
        match op {
            975 => match self.obj(id) {
                Some(Obj::Shader(_, info, _)) => Ret::Str(info.clone()),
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
            // (device, message) or (device, "", render bundle encoder descriptor).
            997 => {
                let Some(d) = self.devs.get(&id) else { return Ret::Undef };
                let mut msg = a.get(1).map_or("", Arg::str).to_string();
                if msg.is_empty() {
                    let v = serde_json::from_str(a.get(2).map_or("", Arg::str)).unwrap_or_default();
                    msg = super::iface::bundle(d.device.features(), &v).err().unwrap_or_default();
                }
                if !msg.is_empty() {
                    self.invalid(id, msg);
                }
                Ret::Undef
            }
            988 => {
                if let Some(d) = self.devs.get(&id) {
                    let _ = d.device.poll(wgpu::PollType::wait_indefinitely());
                }
                Ret::Undef
            }
            989 => self.canvas_texture(id, n(a, 1) as u64, n(a, 2) as u32, n(a, 3) as u32, a.get(4).map_or("", Arg::str), n(a, 5) as u32),
            993 => {
                if let Some(d) = self.devs.get(&id).filter(|d| d.shared.is_none()) {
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
        let live = !self.dead.contains(&id);
        let Some((_, Obj::Buffer { b, usage, mapped })) = self.objs.get_mut(&id).filter(|_| live) else {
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
            // COPY_SRC: readback present; TEXTURE_BINDING: the compositor's blit (compose.rs).
            usage: wgpu::TextureUsages::from_bits_truncate(usage) | wgpu::TextureUsages::COPY_SRC | if d.shared.is_some() { wgpu::TextureUsages::TEXTURE_BINDING } else { wgpu::TextureUsages::empty() },
            view_formats: &[],
        });
        let id = self.next_cmd;
        self.next_cmd += 1;
        self.objs.insert(id, (dev, Obj::Texture { t, canvas: true, usage: wgpu::TextureUsages::all().bits() }));
        self.canvas.insert(node, id);
        Ret::Num(id as f64)
    }

    /// Read the canvas texture back as straight-alpha RGBA.
    pub(super) fn present(&mut self, dev: u32, tex: u32, alpha: &str) -> Option<(u32, u32, Vec<u8>)> {
        self.cur = dev;
        let d = self.devs.get(&dev)?;
        let Some(Obj::Texture { t, .. }) = self.obj(tex) else { return None };
        let (w, h) = (t.width(), t.height());
        let mut px = super::readback::read_texture_rgba(d, t)?;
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

    /// The canvas's current texture read back (see gpu::canvas_pixels).
    pub(super) fn canvas_frame(&mut self, node: u64, alpha: &str) -> Option<(u32, u32, Vec<u8>)> {
        let tex = *self.canvas.get(&node)?;
        let dev = self.objs.get(&tex)?.0;
        self.present(dev, tex, alpha)
    }

    /// The renderer's device the last op ran on, if it did.
    fn shared_dev(&self) -> Option<wgpu::Device> {
        self.devs.get(&self.cur).filter(|d| d.shared.is_some()).map(|d| d.device.clone())
    }

    /// (w, h) if canvas texture `tex` of `dev` can be presented through the compositor.
    pub(super) fn compositable(&self, dev: u32, tex: u32) -> Option<(u32, u32)> {
        self.devs.get(&dev).filter(|d| d.is_renderer())?;
        match self.obj(tex) {
            Some(Obj::Texture { t, .. }) if t.sample_count() == 1 => Some((t.width(), t.height())),
            _ => None,
        }
    }

    pub(super) fn present_gpu(&mut self, dev: u32, tex: u32, alpha: &str, slot: usize, node: u64, arena_id: u64) -> bool {
        self.cur = dev;
        match (self.devs.get(&dev), self.obj(tex)) {
            (Some(d), Some(Obj::Texture { t, .. })) => super::compose::present(d, slot, node, t, alpha, arena_id, false),
            _ => false,
        }
    }

    pub(super) fn copy_external(&mut self, dev: u32, json: &str, w: u32, h: u32, rgba: &[u8]) -> Ret {
        self.cur = dev;
        super::cmd::copy_external(self, dev, json, w, h, rgba)
    }
}
