//! The canvas-host API (roadmap Stage 5, tasks/embed.md "Canvas host"): a Rust app that draws
//! its whole UI on one wgpu surface links sarko, shares its wgpu device with it, and
//! composites each view's texture itself. No windows, no IPC, no threads the host does not
//! drive: the host calls `pump` from its own loop and sarko's network threads only call the
//! host's waker.
//!
//!   seed(profile)                   first thing in main (before the host makes its device)
//!   Engine::new(Config { profile, gpu, idle_after })   once per process
//!   set_waker(f)                    network results call f (wake the host loop)
//!   create_view(url, geometry, restore_key) -> ViewId; close_view
//!   navigate / back / forward / reload / stop
//!   set_geometry, set_visible       hidden views never render; idle hidden views hibernate
//!   hibernate(view), revive(view)   revive is also implicit on frame() and on input that wakes
//!   input(view, &Input) -> Outcome  typed pointer / wheel / key / text / IME
//!   pump() -> Pump { dirty, next_wake }   never blocks: network, timers, idle hibernation
//!   frame(view) -> Option<Frame>    renders a dirty view; Frame::Gpu is the view's own texture
//!   poll_event() -> Option<Event>   url, title, loading, cursor, open-window requests,
//!                                   hibernated, revived, crashed
//!   shutdown()                      views with a restore key are saved for the next process
//!
//! The host's loop: `pump()`, `frame(v)` for each id in `dirty` (sample the texture in its own
//! render pass, on the same queue: sarko's submission comes first, so no fence and no copy),
//! drain `poll_event()`, then sleep until `next_wake` or the waker fires. An idle engine
//! returns no dirty views and `next_wake: None`: no rendering and no wakeups.
//!
//! Link rules: the host is built like sarko's own binaries (no ASLR, `arena::Router` as the
//! global allocator, its loop inside `common::on_page_thread`); see examples/canvas_host.rs.
//!
//! Hibernation invariants: the device, view textures and the waker live in this struct on the
//! system heap, never in tab state (invariant 4); event strings are copied from tab state that
//! lives outside arenas (`Tab` url/title), with no arena entered (invariant 6); hibernation
//! happens in calls from the host loop, so no page code is on the stack (invariant 3), and the
//! engine draws no IME composition yet, so there is none to cancel.

mod run;

pub use super::{Button, Geometry, Ime, Input, Mods, Outcome, Wheel};
pub use crate::input::CursorIcon;
pub use crate::render::{instance_order, GpuDevice as Gpu};
/// The wgpu sarko renders with: a host must use this one, so device and textures are one type.
pub use vello::wgpu;

use crate::embed::session::{self, Saved};
use crate::api::Life;
use crate::engine::normalize_url;
use crate::render::Renderer;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Pin the process's hash seed to the profile's. Call it first in `main`, before making the
/// wgpu device or anything else that hashes (wgpu's maps share the process-global seed):
/// snapshots revive only in processes seeded from the same profile. `Engine::new` seeds too,
/// and fails if something hashed before.
pub fn seed(profile: &Path) -> Result<(), String> {
    std::fs::create_dir_all(profile).map_err(|e| format!("{}: {e}", profile.display()))?;
    if foldhash::set_global_seed(crate::engine::profile_seed(profile)) {
        Ok(())
    } else {
        Err("something hashed before canvas::seed (call it first in main)".into())
    }
}

pub struct Config {
    /// Profile folder: snapshots, saved views, cookies. One process at a time.
    pub profile: PathBuf,
    /// The host's device. None: sarko opens one (`Engine::gpu` hands it out), and if no GPU
    /// is usable views render on the CPU (`Frame::Cpu`). `SARKO_RENDER=cpu` forces the CPU.
    pub gpu: Option<Gpu>,
    /// Hidden views hibernate after this long.
    pub idle_after: Duration,
}

/// A view: one page (its tab's id, stable across hibernation and saved views).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewId(pub u64);

/// A rendered view.
pub enum Frame<'a> {
    /// The view's own texture: Rgba8Unorm, opaque, `TEXTURE_BINDING | COPY_SRC`, the view's
    /// device size. sRGB-encoded values: sample it as Unorm into a non-sRGB target (or convert)
    /// so colours are not encoded twice. Valid until the view is resized or closed; it keeps
    /// the last frame while the view is hidden or hibernated.
    Gpu(&'a wgpu::Texture),
    /// CPU fallback: 0RGB pixels, rows top-down, valid until the next `frame` call.
    Cpu { pixels: &'a [u32], width: u32, height: u32 },
}

/// What `pump` found.
pub struct Pump<'a> {
    /// Visible views whose pixels changed: call `frame` for each.
    pub dirty: &'a [ViewId],
    /// Call `pump` again at this time at the latest (timers, animations, loading throttle);
    /// None: only input or the waker can change anything.
    pub next_wake: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Url { view: ViewId, url: String },
    Title { view: ViewId, title: String },
    /// The document or its sub-resources started or finished loading.
    Loading { view: ViewId, loading: bool },
    /// The CSS cursor under the pointer changed.
    Cursor { view: ViewId, cursor: CursorIcon },
    Hibernated { view: ViewId, ms: f64, bytes: usize },
    Revived { view: ViewId, ms: f64 },
    /// A page asked for a new window (window.open, a form or link with a target): open a view
    /// for it if the host wants (middle/ctrl clicks come back in `Outcome::open` instead).
    OpenWindow { opener: ViewId, url: String },
    /// The page panicked (or its snapshot could not be revived) and was dropped; the view
    /// stays, blank, and reloads on `reload`.
    Crashed { view: ViewId, reason: String },
}

struct View {
    id: ViewId,
    g: Geometry,
    visible: bool,
    dirty: bool,
    /// (document request, sub-resources in flight, arena bytes, state): a change means the
    /// page changed without telling (as in sarko-host).
    sig: (bool, usize, usize, u8),
    last_render: Option<Instant>,
    hidden_since: Instant,
    /// The texture frames render into (GPU), recreated when the size changes.
    out: Option<(wgpu::Texture, wgpu::TextureView)>,
    restore_key: Option<String>,
    // Last reported to the host.
    url: String,
    title: String,
    loading: bool,
    cursor: CursorIcon,
}

/// The engine's answer to pages' new-window requests: never a tab of its own (it would have no
/// view); the request becomes `Event::OpenWindow`. A host that installs its own
/// `api::policy::Policy` replaces this one and must answer `new_window` with false.
struct OpenPolicy(Arc<Mutex<Vec<(u64, String)>>>);

impl super::policy::Policy for OpenPolicy {
    fn new_window(&mut self, opener: u64, url: &str) -> bool {
        if let Ok(mut q) = self.0.lock() {
            q.push((opener, url.to_string()));
        }
        false
    }
}

pub struct Engine {
    core: super::Engine,
    gpu: Option<Gpu>,
    views: Vec<View>,
    events: VecDeque<Event>,
    /// `Pump::dirty`, reused (no allocation per pump).
    dirty: Vec<ViewId>,
    waker: bool,
    /// Views saved by an earlier process, by restore key.
    saved: HashMap<String, Saved>,
    dir: PathBuf,
    /// New-window requests from pages (`OpenPolicy`), turned into events by `pump`.
    opened: Arc<Mutex<Vec<(u64, String)>>>,
    /// The profile folder's lock, released by `shutdown`.
    lock: Option<std::fs::File>,
}

impl Engine {
    /// Initialise the engine (process-wide: once) on the profile in `cfg.profile`.
    pub fn new(cfg: Config) -> Result<Engine, String> {
        let lock = session::lock_profile(&cfg.profile)?;
        let cpu = std::env::var("SARKO_RENDER").is_ok_and(|v| v == "cpu");
        let gpu = match cfg.gpu {
            _ if cpu => None,
            Some(g) => Some(g),
            None => Gpu::open().map_err(|e| log::warn!(target: "gpu", "no GPU ({e}); views render on the CPU")).ok(),
        };
        let mut core = super::Engine::new(cfg.profile.clone(), gpu.is_some(), cfg.idle_after)?;
        let gpu = gpu.and_then(|g| match Renderer::on_device(&g, 1, 1) {
            Ok(r) => {
                core.app.renderer = Some(r);
                Some(g)
            }
            Err(e) => {
                log::warn!(target: "gpu", "renderer on the host's device failed ({e}); views render on the CPU");
                None
            }
        });
        core.gpu = gpu.is_some();
        if let Ok(text) = std::fs::read_to_string(cfg.profile.join("cookies.txt")) {
            crate::net::load_cookies(&text);
        }
        let saved = session::claim_saved(&cfg.profile, &mut core.app);
        let opened = Arc::new(Mutex::new(Vec::new()));
        super::policy::install(Some(Box::new(OpenPolicy(opened.clone()))));
        Ok(Engine { core, gpu, views: Vec::new(), events: VecDeque::new(), dirty: Vec::new(), waker: false, saved, dir: cfg.profile, opened, lock: Some(lock) })
    }

    /// The device views render on (the host's, or the one sarko opened); None on the CPU.
    pub fn gpu(&self) -> Option<&Gpu> {
        self.gpu.as_ref()
    }

    /// `f` is called from sarko's threads whenever something waits for `pump`: wake the host
    /// loop (e.g. winit's `EventLoopProxy::send_event`). Without a waker, `pump` asks to be
    /// called every 16 ms while something loads. Process-wide (wake.rs): the last one set wins.
    pub fn set_waker(&mut self, f: impl Fn() + Send + Sync + 'static) {
        let f: crate::wake::Waker = Arc::new(f);
        crate::wake::set(Some(f.clone()));
        self.core.app.fetcher.set_waker(Some(f));
        self.waker = true;
    }

    /// Open `url` in a new view of size `g`. `restore_key` (letters, digits, - and _): if an
    /// earlier process saved a view under it (`shutdown`), that view comes back instead (its
    /// page revived from the snapshot at the first frame, `url` ignored); this view is saved
    /// under it at `shutdown`.
    pub fn create_view(&mut self, url: &str, g: Geometry, restore_key: Option<&str>) -> Result<ViewId, String> {
        if restore_key.is_some_and(|k| !session::valid_key(k)) {
            return Err("restore_key: 1-64 letters, digits, - or _".into());
        }
        if self.views.iter().any(|v| v.restore_key.is_some() && v.restore_key.as_deref() == restore_key) {
            return Err("restore_key is used by another view".into());
        }
        let app = &mut self.core.app;
        let id = match restore_key.and_then(|k| self.saved.remove(k).map(|s| (k, s))) {
            Some((k, saved)) => {
                let (meta, asleep) = session::adopt_tab(app, &self.dir, k, saved);
                self.core.set_geometry(meta.tab, &g);
                if !asleep {
                    let app = &mut self.core.app;
                    let i = app.tabs.len() - 1;
                    let url = app.tab_info(i).map_or_else(String::new, |t| t.url.to_string());
                    app.load(i, url, false);
                }
                meta.tab
            }
            None => {
                let id = app.next_tab;
                self.core.set_geometry(id, &g);
                self.core.app.new_tab(&normalize_url(url));
                id
            }
        };
        let id = ViewId(id);
        let view = View { id, g, visible: true, dirty: true, sig: (false, 0, 0, 0), last_render: None, hidden_since: Instant::now(), out: None, restore_key: restore_key.map(String::from), url: String::new(), title: String::new(), loading: false, cursor: CursorIcon::Default };
        self.views.push(view);
        Ok(id)
    }

    /// Close a view: its page, snapshot and saved state (it is not restored later).
    pub fn close_view(&mut self, id: ViewId) {
        let Some(v) = self.views.iter().position(|w| w.id == id) else { return };
        let view = self.views.remove(v);
        if let Some(i) = self.core.tab_index(id.0) {
            self.core.drop_tab(i);
        }
        if let Some(k) = &view.restore_key {
            let (json, snap) = session::files(&self.dir, k);
            let _ = std::fs::remove_file(json);
            let _ = std::fs::remove_file(snap);
        }
    }

    pub fn navigate(&mut self, id: ViewId, url: &str) -> Result<(), String> {
        let i = self.tab(id)?;
        self.core.app.load(i, normalize_url(url), true);
        Ok(())
    }

    pub fn back(&mut self, id: ViewId) -> Result<(), String> {
        self.go(id, -1)
    }

    pub fn forward(&mut self, id: ViewId) -> Result<(), String> {
        self.go(id, 1)
    }

    pub fn reload(&mut self, id: ViewId) -> Result<(), String> {
        self.go(id, 0)
    }

    pub fn stop(&mut self, id: ViewId) -> Result<(), String> {
        let i = self.tab(id)?;
        self.core.stop(i);
        Ok(())
    }

    fn go(&mut self, id: ViewId, step: isize) -> Result<(), String> {
        let i = self.tab(id)?;
        self.core.history_step(i, step)
    }

    /// The view's size, device scale, zoom and colour scheme (layout follows at its next frame).
    pub fn set_geometry(&mut self, id: ViewId, g: Geometry) -> Result<(), String> {
        let v = self.view(id)?;
        if self.views[v].g != g {
            self.views[v].g = g;
            self.views[v].dirty = true;
            self.core.set_geometry(id.0, &g);
        }
        Ok(())
    }

    /// Hidden views are not rendered (no GPU work) and get no animation frames; after
    /// `idle_after` hidden they hibernate. Shown again, they render at the next frame.
    pub fn set_visible(&mut self, id: ViewId, visible: bool) -> Result<(), String> {
        let v = self.view(id)?;
        let view = &mut self.views[v];
        if view.visible != visible {
            view.visible = visible;
            view.hidden_since = Instant::now();
            view.dirty |= visible;
        }
        Ok(())
    }

    /// Hibernate the view's page now: (ms, snapshot bytes). Refused while it loads. Its
    /// texture keeps the last frame; waking input, and `frame` once something makes the view
    /// dirty again (resized, shown again), revive it.
    pub fn hibernate(&mut self, id: ViewId) -> Result<(f64, usize), String> {
        let (v, i) = (self.view(id)?, self.tab(id)?);
        let (ms, bytes) = self.core.app.sleep(i)?;
        let sig = self.core.sig(i);
        let view = &mut self.views[v];
        view.sig = sig;
        view.dirty = false;
        self.events.push_back(Event::Hibernated { view: id, ms, bytes });
        Ok((ms, bytes))
    }

    /// Revive a hibernated view now (before showing it, say) instead of at its next frame or
    /// waking input: ms. A snapshot that fails reloads the page (Err, and Event::Crashed).
    pub fn revive(&mut self, id: ViewId) -> Result<f64, String> {
        let (v, i) = (self.view(id)?, self.tab(id)?);
        if !self.is_hibernated(id) {
            return Err("view is not hibernated".into());
        }
        self.wake(v, i)
    }

    /// Is the view's page hibernated?
    pub fn is_hibernated(&self, id: ViewId) -> bool {
        self.core.tab_index(id.0).is_some_and(|i| self.core.app.life(i) == Life::Asleep)
    }

    /// One input event for a view (device px of the view). Presses, wheel and keys revive a
    /// hibernated view first; pointer moves over it do nothing.
    pub fn input(&mut self, id: ViewId, ev: &Input) -> Result<Outcome, String> {
        let v = self.view(id)?;
        let i = self.tab(id)?;
        if self.core.app.life(i) == Life::Asleep {
            if !ev.wakes() {
                return Ok(Outcome::default());
            }
            self.wake(v, i)?;
        }
        if self.core.app.life(i) != Life::Live {
            return Ok(Outcome::default()); // no document yet
        }
        let g = self.views[v].g;
        let out = self.core.input(i, &g, ev);
        self.views[v].dirty |= out.repaint;
        let cursor = self.core.cursor(i);
        if cursor != self.views[v].cursor {
            self.views[v].cursor = cursor;
            self.events.push_back(Event::Cursor { view: id, cursor });
        }
        Ok(out)
    }

    /// Pages the engine holds (views, plus any tab a page opened without a view: none, see
    /// `OpenPolicy`).
    pub fn view_count(&self) -> usize {
        self.core.app.tabs.len()
    }

    /// The next event, if any.
    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// The view's current URL and title.
    pub fn url(&self, id: ViewId) -> Option<(&str, &str)> {
        let t = self.core.app.tab_info(self.core.tab_index(id.0)?)?;
        Some((t.url, t.title))
    }

    /// Document or sub-resources in flight.
    pub fn loading(&self, id: ViewId) -> bool {
        self.core.tab_index(id.0).is_some_and(|i| self.core.loading(i))
    }

    fn view(&self, id: ViewId) -> Result<usize, String> {
        self.views.iter().position(|v| v.id == id).ok_or_else(|| format!("no view {}", id.0))
    }

    fn tab(&self, id: ViewId) -> Result<usize, String> {
        self.core.tab_index(id.0).ok_or_else(|| format!("no view {}", id.0))
    }

    /// Revive view `v` (tab `i`); a snapshot that fails reloads its URL.
    fn wake(&mut self, v: usize, i: usize) -> Result<f64, String> {
        let id = self.views[v].id;
        self.views[v].dirty = true;
        match self.core.app.wake(i) {
            Ok(ms) => {
                self.events.push_back(Event::Revived { view: id, ms });
                Ok(ms)
            }
            Err(e) => {
                let reason = format!("revive failed ({e}); reloading");
                self.events.push_back(Event::Crashed { view: id, reason: reason.clone() });
                let url = self.core.app.tab_info(i).map_or_else(String::new, |t| t.url.to_string());
                self.core.app.load(i, url, false);
                Err(reason)
            }
        }
    }
}
