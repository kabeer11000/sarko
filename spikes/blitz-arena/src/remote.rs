//! Process per tab in the normal shell (SARKO_PROCESS=1 or Settings; tasks/process-model.md):
//! a tab showing a web page is `State::Remote` and runs in its own sandboxed content process
//! (this exe with `--content`, ipc::tabs). The window loop, chrome, address bar, menus,
//! internal pages and network stay here; the engine's `App` methods forward to the process
//! for remote tabs. Internal pages (new tab, settings, history...) stay in this process.
//!
//! The process table is `App::remote` (None: every tab in this process).

use crate::api::{events, TabEvent};
use crate::engine::{App, State};
use crate::ipc::os::Sandbox;
use crate::ipc::tabs::{RemoteTab, Tabs};
use crate::ipc::{page_op, Msg};
use crate::net::CacheMode;
use std::path::{Path, PathBuf};

/// What `State::Remote` holds.
#[derive(Clone, Copy)]
pub struct Remote {
    /// `RemoteTab::id`.
    pub id: u64,
    /// History entries before the process's first one (internal pages shown here).
    pub base: usize,
}

/// The content binary (this exe), if process mode is on.
pub fn content_exe() -> Option<PathBuf> {
    std::env::var("SARKO_PROCESS").is_ok_and(|v| v == "1").then(std::env::current_exe)?.ok()
}

/// Largest view any tab can get: the virtual screen (all monitors), at least 4K.
fn frame_cap() -> usize {
    #[cfg(windows)]
    // SAFETY: plain metric queries.
    let (w, h) = unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN};
        (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    };
    // ponytail: no screen query off Windows yet; 4K covers most single-monitor setups.
    #[cfg(not(windows))]
    let (w, h) = (0, 0);
    (w.max(3840) as usize) * (h.max(2160) as usize)
}

/// `dir` = the profile folder (hash seed); `tabs_dir` = where tab snapshots and the session
/// go (None: the profile). `w, h` = the page area in CSS px.
pub fn new_tabs(exe: PathBuf, dir: &Path, tabs_dir: Option<&Path>, w: usize, h: usize) -> Tabs {
    // tasks/sandbox.md: AppContainer (Windows) / namespaces + Landlock + seccomp (Linux).
    let sandbox = std::env::var("SARKO_SANDBOX").ok().and_then(|s| Sandbox::parse(&s)).unwrap_or(Sandbox::AppContainer);
    // This process opens the snapshot files for its content processes, so they live in the
    // profile like everything else.
    let tabs_dir = tabs_dir.unwrap_or(dir).to_path_buf();
    let _ = std::fs::create_dir_all(&tabs_dir);
    // One exe base for every content process of this broker: no rebase per revive.
    static PINNED: std::sync::Once = std::sync::Once::new();
    let t0 = std::time::Instant::now();
    PINNED.call_once(|| crate::ipc::os::pin_image(&exe));
    let pinned = t0.elapsed();
    let tabs = Tabs::new(exe, sandbox, crate::engine::profile_seed(dir), &tabs_dir, w as u32, h.max(1) as u32, frame_cap());
    log::debug!(target: "startup", "process mode: pin {pinned:?}, engine id {:?}", t0.elapsed() - pinned);
    tabs
}

/// Process mode for `app` from now on (before its first page loads).
pub fn install(app: &mut App, exe: PathBuf, tabs_dir: Option<&Path>) {
    let mut tabs = new_tabs(exe, &app.dir, tabs_dir, app.w, app.view().1 as usize);
    // Scenes name the font pack's mapping by address: set before any process is made ready.
    tabs.pack = std::sync::Arc::new(app.files.iter().map(|f| f.1).collect());
    tabs.defer = true;
    app.remote = Some(Box::new(tabs));
}

/// Pages that run in a content process; the rest (internal pages) stay here.
fn wants(url: &str) -> bool {
    // The DevTools front end talks to this process's server, which a sandboxed one cannot.
    ["http://", "https://", "file:", "data:"].iter().any(|p| url.starts_with(p)) && !crate::devtools::is_ui_url(url)
}

impl App {
    /// The active tab's page is in a content process that has not sent a frame yet.
    pub fn remote_waiting(&self) -> bool {
        self.remote_tab(self.active).is_some_and(|t| t.frame_w == 0)
    }

    /// The process table and tab `i`'s index in it, if the tab is remote.
    fn remote_at(&self, i: usize) -> Option<(&Tabs, usize)> {
        let State::Remote(r) = self.tabs.get(i)?.state else { return None };
        let tabs = self.remote.as_deref()?;
        Some((tabs, tabs.tabs.iter().position(|t| t.id == r.id)?))
    }

    /// Run `f` on the process table with tab `i`'s index in it.
    pub(crate) fn remote_with<T>(&mut self, i: usize, f: impl FnOnce(&mut Tabs, usize) -> T) -> Option<T> {
        let j = self.remote_at(i)?.1;
        Some(f(self.remote.as_deref_mut()?, j))
    }

    /// The process's side of tab `i`.
    pub fn remote_tab(&self, i: usize) -> Option<&RemoteTab> {
        self.remote_at(i).map(|(t, j)| &t.tabs[j])
    }

    /// View source / save page of the active tab: true if its document is in another process
    /// and was asked for (`save` = the folder to save into, None to view).
    pub(crate) fn ask_source(&mut self, save: Option<std::path::PathBuf>) -> bool {
        let Some(tabs) = self.remote.as_mut() else { return false };
        let Some(State::Remote(r)) = self.tabs.get(self.active).map(|t| &t.state) else { return false };
        let Some(j) = tabs.tabs.iter().position(|t| t.id == r.id) else { return false };
        (tabs.tabs[j].source, tabs.tabs[j].want_source) = (None, Some(save));
        tabs.send(j, &Msg::Page { op: crate::ipc::page_op::SOURCE, n: 0.0, text: String::new() });
        true
    }

    /// Tab `i` has a running content process.
    pub fn remote_live(&self, i: usize) -> bool {
        self.remote_tab(i).is_some_and(|t| t.proc.is_some())
    }

    /// Tab `i`'s process plays media: it stays in memory (as `Tabs::auto_sleep`).
    pub(crate) fn remote_audible(&self, i: usize) -> bool {
        self.remote_tab(i).and_then(|t| t.proc.as_ref()).is_some_and(|c| crate::media::audible(crate::media::owner(c.child.pid)))
    }

    /// Forward an input message to the active tab's process. False: the tab is local.
    pub(crate) fn remote_input(&mut self, m: impl FnOnce() -> Msg) -> bool {
        self.remote_with(self.active, |tabs, j| {
            let m = m();
            if let Some(c) = tabs.tabs[j].proc.as_mut().filter(|_| matches!(m, Msg::Wheel { .. } | Msg::KeyDown { .. })) {
                c.turns = c.turns.wrapping_add(1);
                c.waiting.get_or_insert_with(std::time::Instant::now);
            }
            tabs.send(j, &m);
        }).is_some()
    }

    /// The active tab's process has let a wheel turn or key wait too long (src/offthread.rs): the
    /// window scrolls for the next ones, and the page cannot cancel them.
    pub fn remote_busy(&self) -> bool {
        // `at`: an older engine's process does not say `Took`.
        let waiting = |c: &crate::ipc::broker::Content| c.at.and(c.waiting).is_some_and(|t| t.elapsed() >= crate::offthread::WAIT);
        self.remote_tab(self.active).and_then(|t| t.proc.as_ref()).is_some_and(waiting)
    }

    /// The same, and nothing in its page has the keyboard: scrolling keys scroll.
    pub fn remote_busy_keys(&self) -> bool {
        self.remote_busy() && self.remote_tab(self.active).and_then(|t| t.proc.as_ref()).is_some_and(|c| !c.focus)
    }

    /// A key that the window scrolled for already.
    pub fn remote_key_shown(&mut self, key: &str, code: &str, mods: crate::input::Mods) {
        self.remote_input(|| Msg::KeyDown { key: key.into(), code: code.into(), mods: crate::ipc::mods_to_bits(mods) | crate::ipc::KEY_SHOWN });
    }

    /// The active tab, in a content process, as far as scrolling it alone goes (src/offthread.rs),
    /// and how much already shown its last frame does not hold. None: the tab is local.
    pub(crate) fn remote_moves(&self) -> Option<(Result<crate::offthread::Page, &'static str>, f64)> {
        let t = self.remote_tab(self.active)?;
        Some(t.proc.as_ref().map_or((Err("no-document"), 0.0), |c| (c.moves.0.clone(), c.sent - c.moves.1)))
    }

    /// The scroll of tab `i` in a content process, as far as it is on its way there.
    pub(crate) fn remote_scroll(&self, i: usize) -> Option<crate::api::tabs::Scroll> {
        let c = self.remote_tab(i)?.proc.as_ref()?;
        let s = c.at?;
        Some(crate::api::tabs::Scroll { pos: (s.pos + c.sent - c.moves.1).clamp(0.0, s.max), ..s })
    }

    /// The active tab was scrolled ahead of its process: `wheel` under device point (x, y) of its view at
    /// `scale`, `view` of the viewport. False: the tab is local.
    pub fn remote_alone(&mut self, (x, y): (f32, f32), scale: f32, wheel: f64, view: f64, forced: bool) -> bool {
        self.remote_with(self.active, |tabs, j| {
            if let Some(c) = tabs.tabs[j].proc.as_mut() {
                c.sent += wheel + view;
            }
            tabs.send(j, &Msg::Alone { x: x / scale, y: y / scale, wheel, view, forced });
        }).is_some()
    }

    /// A navigation of tab `i`: true if a content process takes it. Moves the tab between
    /// this process and a content process as the URL needs.
    pub(crate) fn remote_load(&mut self, i: usize, url: &str, push: bool, mode: CacheMode) -> bool {
        if self.remote.is_none() {
            return false;
        }
        if let State::Remote(_) = self.tabs[i].state {
            if wants(url) {
                let same = !push && self.tabs[i].url() == url && mode != CacheMode::Default;
                self.remote_with(i, |tabs, j| {
                    if !same {
                        tabs.navigate(j, url);
                    } else if tabs.tabs[j].proc.is_some() {
                        let hard = mode == CacheMode::Reload;
                        tabs.send(j, &if hard { Msg::Page { op: page_op::RELOAD_HARD, n: 0.0, text: String::new() } } else { Msg::Go { delta: 0 } });
                    } else {
                        tabs.ensure_live(j);
                    }
                });
                self.tabs[i].doc_req = Some(0); // loading from now, not from the next tick
                self.chrome_dirty = true;
                return true;
            }
            self.remote_close(i);
            self.tabs[i].state = State::Blank;
            self.tabs[i].doc_req = None;
            return false;
        }
        if !wants(url) {
            return false;
        }
        self.leave_local(i);
        let tab = &mut self.tabs[i];
        if push {
            tab.history.truncate(tab.hist + 1);
            tab.history.push(url.to_string());
            tab.hist = tab.history.len() - 1;
        } else {
            tab.history[tab.hist] = url.to_string();
        }
        tab.history.truncate(tab.hist + 1);
        let base = tab.hist;
        let Some(tabs) = self.remote.as_deref_mut() else { return false };
        let j = tabs.open_for(url, self.tabs[i].id);
        let id = tabs.tabs[j].id;
        let tab = &mut self.tabs[i];
        tab.state = State::Remote(Remote { id, base });
        tab.title = url.to_string();
        tab.doc_req = Some(0);
        (self.content_dirty, self.chrome_dirty) = (true, true);
        true
    }

    /// Drop tab `i`'s document in this process (it moves to a content process).
    fn leave_local(&mut self, i: usize) {
        let id = self.tabs[i].id;
        self.forget_handlers(id);
        crate::bfcache::forget_tab(self, id);
        if let Some(r) = self.renderer.as_mut() {
            r.drop_last(id);
        }
        if let Some(req) = self.tabs[i].doc_req.take() {
            self.doc_reqs.remove(&req);
        }
        self.tabs[i].load.abandon();
        match std::mem::replace(&mut self.tabs[i].state, State::Blank) {
            State::Live(a) => {
                crate::gpu::on_close(a.slot());
                crate::media::on_close(a.slot());
            }
            State::Asleep(h) => {
                let p = self.snap_path(h.slot());
                drop(h);
                let _ = std::fs::remove_file(p);
            }
            _ => {}
        }
    }

    /// End tab `i`'s content process and delete its snapshot.
    pub(crate) fn remote_close(&mut self, i: usize) {
        self.remote_with(i, |tabs, j| tabs.close(j));
    }

    /// A remote tab whose content process wrote a snapshot and ended.
    pub fn remote_asleep(&self, id: u64) -> bool {
        let Some(State::Remote(r)) = self.tabs.iter().find(|t| t.id == id).map(|t| &t.state) else { return false };
        self.remote.as_ref().is_some_and(|tabs| tabs.tabs.iter().any(|t| t.id == r.id && t.snapshot.is_some()))
    }

    /// History step inside the process's own entries. False: not one of them.
    pub(crate) fn remote_go(&mut self, i: usize, delta: isize) -> bool {
        let State::Remote(r) = self.tabs[i].state else { return false };
        let to = self.tabs[i].hist as isize + delta;
        if to < r.base as isize || to >= self.tabs[i].history.len() as isize {
            return false;
        }
        self.remote_with(i, |tabs, j| tabs.send(j, &Msg::Go { delta: delta as i32 })).is_some()
    }

    /// Once per loop turn (`tick_js`): view size, messages from the processes, the active
    /// tab's frame request, and the tab strip's copy of each remote tab.
    pub(crate) fn remote_tick(&mut self) {
        if self.remote.is_none() {
            return;
        }
        let gpu = self.renderer.as_ref().is_some_and(|r| !r.retains_regions());
        let (vw, vh) = self.view();
        let active = self.remote_at(self.active).map(|a| a.1);
        let Some(mut tabs) = self.remote.take() else { return };
        if gpu != tabs.gpu {
            tabs.gpu = gpu; // GPU: processes send scenes instead of pixels
            tabs.tabs.iter_mut().for_each(|t| t.dirty = true);
        }
        tabs.resize(vw, vh);
        tabs.set_dpr(self.scale() as f32);
        tabs.active = active.unwrap_or(usize::MAX);
        let (chrome, frame) = tabs.pump();
        // Only its animated element moved: a host that paints those apart does it when ready.
        let anim = active.and_then(|j| tabs.tabs[j].page.as_ref()).is_some_and(|p| p.animated());
        if frame && anim && self.anim_frames.split && !self.content_dirty {
            self.anim_frames.remote_due = true;
        } else {
            self.content_dirty |= frame;
        }
        self.chrome_dirty |= chrome;
        if let Some(j) = active {
            tabs.request_frame(j);
        }
        tabs.sync_visible(self.visible);
        for i in 0..self.tabs.len() {
            let State::Remote(r) = self.tabs[i].state else { continue };
            let z = self.tab_zoom(i);
            let Some(j) = tabs.tabs.iter().position(|t| t.id == r.id) else { continue };
            tabs.set_zoom(j, z);
            // The context menu opened before the selection arrived.
            if let Some((text, editable)) = tabs.tabs[j].context.take().filter(|_| i == self.active) {
                let tab = self.tabs[i].id;
                events::push(&mut self.events, || TabEvent::Selection { tab, text: text.clone(), editable });
            }
            if tabs.tabs[j].source.is_some() {
                if let Some(save) = tabs.tabs[j].want_source.take() {
                    let tab = self.tabs[i].id;
                    events::push(&mut self.events, || TabEvent::Source { tab, save: save.clone() });
                }
            }
            // The process's answer to a find in the tab on screen.
            if let Some((count, index)) = tabs.tabs[j].found.take() {
                if i == self.active {
                    let tab = self.tabs[i].id;
                    events::push(&mut self.events, || TabEvent::Found { tab, count, index });
                }
            }
        }
        for tab in &mut self.tabs {
            let State::Remote(r) = tab.state else { continue };
            let Some(t) = tabs.tabs.iter().find(|t| t.id == r.id) else { continue };
            let base = r.base.min(tab.history.len());
            if !t.history.is_empty() && (tab.history[base..] != t.history[..] || tab.hist != base + t.hist) {
                tab.history.truncate(base);
                tab.history.extend_from_slice(&t.history);
                tab.hist = base + t.hist.min(t.history.len() - 1);
            }
            let loaded = tab.doc_req.is_some() && !t.loading;
            tab.doc_req = t.loading.then_some(0);
            if tab.title != t.title {
                tab.title = t.title.clone();
                events::push(&mut self.events, || TabEvent::Title { tab: tab.id, url: tab.url().to_string(), title: tab.title.clone() });
            }
            if loaded {
                events::push(&mut self.events, || TabEvent::Visited { tab: tab.id, url: tab.url().to_string(), title: tab.title.clone() });
            }
            if tab.note != t.note {
                tab.note = t.note.clone();
                self.chrome_dirty = true;
            }
        }
        let opened = std::mem::take(&mut tabs.opened);
        let windows = std::mem::take(&mut tabs.windows);
        for (tab, conn, text) in tabs.cdp.drain(..) {
            crate::devtools::from_page(tab, conn, text);
        }
        self.remote = Some(tabs);
        for (opener, window, req) in windows {
            crate::forms::open_tab(self, opener, req, window);
        }
        // New tabs the pages asked for.
        for (url, front) in opened {
            let cur = self.active;
            self.new_tab(&url);
            if !front {
                self.activate(cur);
            }
        }
    }

    /// postMessage to tab `i`, whose page is in a content process (popups `deliver`): revived
    /// if asleep. False: not now (loading, or being written), try again.
    pub(crate) fn post_remote(&mut self, i: usize, post: &crate::popups::Post) -> bool {
        self.remote_with(i, |tabs, j| {
            if tabs.tabs[j].hibernating.is_some() {
                return false;
            }
            tabs.ensure_live(j);
            let t = &tabs.tabs[j];
            if t.loading {
                return false;
            }
            let crate::popups::Post { frame, from, origin, target, data, bytes } = post.clone();
            tabs.send(j, &Msg::Popup { frame, from, origin, target, data, bytes });
            true
        })
        .unwrap_or(true)
    }

    /// Paint tab `i`'s last frame from its process into `region`. False: the tab is local.
    pub(crate) fn remote_paint(&mut self, i: usize, region: (u32, u32, u32, u32), content: &mut [u32]) -> bool {
        if !matches!(self.tabs[i].state, State::Remote(_)) {
            return false;
        }
        let id = self.tabs[i].id;
        self.remote_with(i, |tabs, j| tabs.painted(j));
        let anim_only = std::mem::take(&mut self.anim_frames.remote_only);
        let Some(mut r) = self.renderer.take() else {
            // Legacy in-arena raster (no renderer): pixels only.
            if let Some(t) = self.remote_tab(i) {
                let (fw, fh) = (t.frame_w as usize, t.frame_h as usize);
                for (y, row) in content.chunks_mut(region.2 as usize).take(region.3 as usize).enumerate() {
                    row.fill(0xffffff);
                    if y < fh && t.frame.len() >= fw * fh {
                        let n = fw.min(row.len());
                        row[..n].copy_from_slice(&t.frame[y * fw..y * fw + n]);
                    }
                }
            }
            return true;
        };
        r.set_tab(id);
        let s = r.scale();
        match self.remote_tab(i) {
            Some(t) if t.scene.is_some() => {
                let scene = t.scene.as_ref().expect("scene");
                let pid = t.proc.as_ref().map_or(0, |c| c.child.pid);
                if let Some(page) = &t.page {
                    if !(anim_only && r.paint_page_anim(region, page)) {
                        r.paint_page(region, page, pid);
                    }
                    self.renderer = Some(r);
                    return true;
                }
                r.use_filters(&t.filters);
                // The videos whose players here have them, at the size they are shown.
                let videos: Vec<_> = t.videos.iter().filter_map(|o| {
                    let want = ((o.rect.width() * s).round() as u32, (o.rect.height() * s).round() as u32);
                    Some((o, crate::media::remote_out(pid, o.handle, want)?))
                }).collect();
                // No fill under the compositor: its page would then overlap a layer, and every
                // frame would go through vello with the composite as an image (white flashes).
                if videos.is_empty() || !r.paint_remote(region, t.frame_id, scene, &videos) {
                    r.fill(region, 0xffffff);
                    r.paint_scene(scene, region);
                    t.videos.iter().for_each(|o| r.paint_scene(&o.above, region));
                }
            }
            Some(t) if t.frame_w > 0 && t.frame.len() >= (t.frame_w * t.frame_h) as usize => {
                // Pixels: device px at this scale, or CSS px (an older engine, or a view larger
                // than its section), scaled up (nearest). ponytail: told apart by the width, so a
                // frame older than a resize of over 10% may show stretched until the next one.
                let (css, device) = (region.2 as f64, s);
                let s = if (t.frame_w as f64 - css * s).abs() <= (t.frame_w as f64 - css).abs() { 1.0 } else { s };
                let (w, h) = ((t.frame_w as f64 * s) as usize, (t.frame_h as f64 * s) as usize);
                let mut rgba = Vec::with_capacity(w * h * 4);
                for y in 0..h {
                    let row = &t.frame[((y as f64 / s) as usize).min(t.frame_h as usize - 1) * t.frame_w as usize..];
                    for x in 0..w {
                        let p = row[((x as f64 / s) as usize).min(t.frame_w as usize - 1)];
                        rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, 255]);
                    }
                }
                let img = vello::peniko::ImageData { data: rgba.into(), format: vello::peniko::ImageFormat::Rgba8, alpha_type: vello::peniko::ImageAlphaType::Alpha, width: w as u32, height: h as u32 };
                r.fill(region, 0xffffff);
                r.draw_image(&img, region.0 as f64 * device, region.1 as f64 * device);
            }
            t => r.fill(region, if t.is_some_and(|t| t.proc.is_some()) { 0xffffff } else { 0xe8e8ec }),
        }
        self.renderer = Some(r);
        true
    }
}
