//! Browser chrome of the test browser: tab strip (the title bar of the frameless window,
//! frame.rs), toolbar, info bar, popups (menus, find bar, tooltips, settings, debug HUD) and the
//! diagnostics panel. Design and status: tasks/chrome-ui.md.
//!
//! The chrome is HTML built from `Shell` state (html.rs, panel.rs) and laid out by Blitz in the
//! chrome arena (slot 1). That arena is reset on every rebuild and never hibernated; its root
//! is a `Docs` (the bar plus one document per popup). Everything else (UI state, favicon cache,
//! console log) lives on the system heap. Rebuilds happen only when `Browser::chrome_dirty` is set:
//! a state change, a hover change, the spinner while a tab loads, the open panel twice a
//! second. With nothing loading and the panel closed, the chrome costs nothing per frame.
//!
//! Sizes are CSS px (the renderer applies DPI, `Browser::scale`).

pub mod commands;
mod events;
mod keys;
mod menus;
mod mouse;
pub mod progress;
mod snapshot;
pub(crate) mod source;
pub mod favicon;
pub mod find;
#[cfg_attr(not(windows), path = "frame_none.rs")]
pub mod frame;
mod html;
pub mod hud;
pub mod omnibox;
pub mod pages;
pub mod panel;
pub mod profile;
pub mod selftest;
mod selftest_basics;
pub mod settings;
mod settings_page;
pub mod win;

use crate::arena::Arena;
use crate::common;
use crate::api::downloads;
use crate::engine::{App, outside_copy};
use blitz_dom::{DocumentConfig, local_name};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/// The browser's toolbar (tab strip and address bar) above the page, CSS px.
pub const CHROME_H: usize = 84;
/// Diagnostics panel height (CSS px), taken from the bottom of the content area.
pub const PANEL_H: f32 = 250.0;
/// The bookmarks bar, a row under the toolbar when shown.
pub const BOOKMARKS_H: usize = 28;
static BOOKMARKS_BAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_bookmarks_bar(on: bool) {
    BOOKMARKS_BAR.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Height of the browser chrome above the page as it is now (CSS px).
pub fn chrome_h() -> usize {
    CHROME_H + if BOOKMARKS_BAR.load(std::sync::atomic::Ordering::Relaxed) { BOOKMARKS_H } else { 0 }
}

/// Page scrollbar width (CSS px), drawn over the right edge of the content.
pub const SCROLLBAR_W: f32 = 12.0;
pub const ZOOMS: [f32; 13] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 2.0, 3.0];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MenuKind {
    /// Right click on the page.
    Page,
    /// Right click on tab i.
    Tab(usize),
    /// Right click on the empty tab strip.
    Strip,
    /// The toolbar's "..." button.
    Main,
    /// Right click in the address bar.
    Address,
}

#[derive(Clone, Copy, Debug)]
pub struct Menu {
    pub kind: MenuKind,
    pub x: f32,
    pub y: f32,
}

/// A tab press that may turn into a drag (reorder).
#[derive(Clone, Copy, Debug)]
pub struct Drag {
    pub tab: usize,
    pub x0: f32,
    pub moved: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HibStat {
    pub sleep_ms: f64,
    pub bytes: usize,
    pub wake_ms: Option<f64>,
}

#[derive(Default)]
pub struct Shell {
    /// Dark theme (follows the Windows app theme at startup; toggled from the menu).
    pub dark: bool,
    /// Id of the chrome element under the pointer (hover style, tooltips).
    pub hover: Option<String>,
    pub hover_since: Option<Instant>,
    pub menu: Option<Menu>,
    /// Where the page context menu opened (window pixels), for its "Inspect".
    pub ctx_at: (f32, f32),
    /// The link and the selected text under that menu ("" = none).
    pub ctx_link: String,
    pub ctx_text: String,
    /// DevTools asked for (F12, Inspect); taken by the browser loop.
    pub inspect: Option<crate::devtools::Request>,
    pub panel: bool,
    pub find: Option<find::Find>,
    /// Closed tabs (history, index) for Ctrl+Shift+T, newest last.
    pub closed: Vec<(Vec<String>, usize)>,
    /// First tab shown when the strip overflows.
    pub tab_scroll: usize,
    /// Console lines scrolled up from the newest (diagnostics panel; 0 = follow new output).
    pub console_scroll: usize,
    pub drag: Option<Drag>,
    /// Page scrollbar thumb drag: (pointer y, scroll) at the press.
    pub sb_drag: Option<(f32, f64)>,
    /// Tooltip (tab index) once the pointer rested on a tab.
    pub tip: Option<String>,
    /// Address bar: caret (chars) and whether the whole text is selected.
    pub caret: usize,
    pub select_all: bool,
    /// Ids of pinned tabs: they lead the strip (icon only, no close button). `Browser::pinned`.
    pub pinned: std::collections::HashSet<u64>,
    /// Other end of a partial selection (chars); `caret` is the moving one.
    pub anchor: Option<usize>,
    /// The left button is down in the address bar (drag selects).
    pub url_drag: bool,
    /// The page context menu opened on a text field or editing host.
    pub ctx_editable: bool,
    /// Last hibernate/revive per tab id (diagnostics panel).
    pub hib: HashMap<u64, HibStat>,
    pub icons: favicon::Icons,
    pub stats: panel::Stats,
    /// Spinner frame while any tab loads.
    pub spin: u32,
    last_spin: Option<Instant>,
    /// The load line and the spinners moved: paint them again (the built toolbar stays).
    pub load_moved: bool,
    /// The status message on screen and since when (it goes after a while).
    status_since: Option<(String, Instant)>,
    panel_at: Option<Instant>,
    /// Window title last set (set only on change).
    pub title: String,
    /// Persisted settings (settings.rs).
    pub settings: settings::Settings,
    /// Settings changed: a shown internal page is regenerated (chrome_tick).
    pub pages_stale: bool,
    /// "Restart to update": the browser loop saves the session and starts the exe again.
    pub restart: bool,
    hud_at: Option<Instant>,
    /// History, bookmarks, per-site zoom (profile.rs).
    pub profile: profile::Profile,
    /// Address bar suggestions (omnibox.rs).
    pub omni: omnibox::Omni,
    /// Load indicator per tab id (progress.rs).
    pub loads: HashMap<u64, progress::Bar>,
    /// The status bubble (hovered link, short messages) is over the page.
    pub bubble: bool,
    downloads_at: Option<Instant>,
    /// What the built chrome documents came from: the same again is not rebuilt.
    built: u64,
}

/// sarko's own browser: the engine (`App`) and the chrome around it. The chrome reads tabs
/// through `App::tab_info` and changes them through `App`'s verbs (scripts/check.sh).
/// Fields drop in this order: the engine (tab arenas, renderer) before the chrome arena.
pub struct Browser {
    pub app: App,
    pub chrome: Option<Arena>,
    pub chrome_buf: Vec<u32>,
    /// The address bar's text while it is edited.
    pub edit: Option<String>,
    /// The hovered link.
    pub hover: Option<String>,
    pub shell: Shell,
}

impl std::borrow::Borrow<App> for Browser {
    fn borrow(&self) -> &App {
        &self.app
    }
}

impl std::borrow::BorrowMut<App> for Browser {
    fn borrow_mut(&mut self) -> &mut App {
        &mut self.app
    }
}

impl Browser {
    pub fn new(app: App, chrome: Option<Arena>) -> Browser {
        Browser { app, chrome, chrome_buf: Vec::new(), edit: None, hover: None, shell: Shell::default() }
    }
}

/// Root of the chrome arena: the bar and the popups, each with its region (CSS px).
pub struct Docs {
    pub bar: HtmlDocument,
    pub layers: Vec<((f32, f32, f32, f32), HtmlDocument)>,
    /// The status bubble: painted over the page, never hit.
    pub bubble: Option<((f32, f32, f32, f32), HtmlDocument)>,
    /// Hashes of what each was built from (bar, bubble, layers): Renderer::paint_chrome_document.
    keys: (u64, u64, Vec<u64>),
}

/// Tabs, buttons and menu entries of the chrome documents.
const PRESSABLE: &str = ".tab, .btn:not(.off), .x, .star, .badge, .bmi, .upd, [id^='m-'], [id^='om-']";

fn key(of: impl std::hash::Hash) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    of.hash(&mut h);
    h.finish()
}

impl Shell {
    pub fn note_sleep(&mut self, tab: u64, ms: f64, bytes: usize) {
        self.hib.insert(tab, HibStat { sleep_ms: ms, bytes, wake_ms: None });
    }

    pub fn note_wake(&mut self, tab: u64, ms: f64) {
        self.hib.entry(tab).or_default().wake_ms = Some(ms);
    }

    /// A chrome popup draws over the content (it must be repainted under it when that changes).
    pub fn has_overlay(&self) -> bool {
        self.menu.is_some() || self.find.is_some() || self.tip.is_some() || self.panel || self.settings.hud || self.bubble || !self.omni.items.is_empty()
    }

    /// Window pixels the diagnostics panel takes from the content area.
    pub fn panel_px(&self) -> usize {
        if self.panel { PANEL_H.round() as usize } else { 0 }
    }
}

impl Browser {
    /// Tell the engine how much of the window the toolbar and the panel take. Call after
    /// either changes, before input or painting uses the page area.
    pub fn sync_insets(&mut self) {
        self.app.set_insets(crate::api::Insets { top: chrome_h(), bottom: self.shell.panel_px() });
    }

    /// Hand the engine the zoom settings; call when the default or a site's zoom changes,
    /// and before the session restore.
    pub fn sync_zoom(&mut self) {
        self.app.set_zoom_prefs(self.shell.settings.zoom, &self.shell.profile.zoom);
    }

    /// Per-frame chrome upkeep: spinner, tooltip delay, favicons, panel refresh. Sets
    /// `chrome_dirty` only when something visible changed.
    /// Work the browser loop polls for at frame rate because nothing signals it: loads,
    /// requests and pending scripts, the tab tooltip timer, the open panel or HUD, a tab drag.
    /// Otherwise the loop sleeps until input or the next JS due time (browser.rs idle_update).
    pub fn polling(&self) -> bool {
        self.app.waiting()
            || self.shell.panel
            || self.shell.settings.hud
            || self.shell.drag.is_some()
            || self.shell.omni.pending()
            || !self.shell.loads.is_empty()
            || downloads::running()
            || self.shell.hover_since.is_some_and(|t| t.elapsed().as_millis() < 700)
    }

    pub fn chrome_tick(&mut self) {
        self.sync_insets();
        self.sync_pins(); // tabs DevTools closed
        pages::DARK.store(self.shell.dark, std::sync::atomic::Ordering::Relaxed);
        self.apply_tab_events();
        let now = Instant::now();
        if self.progress_tick() {
            self.app.invalidate_chrome();
        }
        // A status message is a passing note; a sign-in prompt stays until answered.
        match &self.shell.status_since {
            Some((text, at)) if *text == self.app.status => {
                if now.duration_since(*at).as_secs() >= 4 && !self.app.status.contains("sign-in") {
                    self.app.clear_status();
                    self.shell.status_since = None;
                    self.app.invalidate_chrome();
                }
            }
            _ => self.shell.status_since = (!self.app.status.is_empty()).then(|| (self.app.status.clone(), now)),
        }
        if self.shell.loads.is_empty() {
            self.shell.last_spin = None;
        } else {
            // The spinner and the bar's creep; faster while it fades. The GPU paints them over
            // the built bar; elsewhere they are part of it.
            let fading = self.shell.loads.values().any(|b| b.opacity() < 1.0);
            if self.shell.last_spin.is_none_or(|t| now.duration_since(t).as_millis() >= if fading { 33 } else { 40 }) {
                self.shell.loads.values_mut().for_each(progress::Bar::ease);
                self.shell.last_spin = Some(now);
                self.shell.spin = self.shell.spin.wrapping_add(1);
                self.shell.load_moved = html::loads_painted(self);
                if !self.shell.load_moved {
                    self.app.invalidate_chrome();
                }
            }
        }
        // Tooltip after the pointer rests 600 ms on a tab or a toolbar button.
        let want = self.shell.hover.clone().filter(|h| tab_of(h).is_some() || menus::hint(h).is_some()).filter(|_| self.shell.drag.is_none() && self.shell.menu.is_none());
        let want = want.filter(|_| self.shell.hover_since.is_some_and(|t| now.duration_since(t).as_millis() >= 600));
        if want != self.shell.tip {
            self.shell.tip = want;
            self.app.invalidate_chrome();
        }
        if self.shell.panel && self.shell.panel_at.is_none_or(|t| now.duration_since(t).as_millis() >= 500) {
            self.shell.panel_at = Some(now);
            self.app.invalidate_chrome();
        }
        if favicon::tick(self) {
            self.app.invalidate_chrome();
        }
        if crate::console::console_changed() && self.shell.panel {
            self.app.invalidate_chrome();
        }
        if self.shell.settings.hud && self.shell.hud_at.is_none_or(|t| now.duration_since(t).as_millis() >= 500) {
            self.shell.hud_at = Some(now);
            self.app.invalidate_chrome();
        }
        if frame::take_changed() {
            self.app.invalidate_chrome(); // window button hover (frameless window)
        }
        self.shell.profile.flush();
        self.find_follow();
        // The update button, the menu entry and sarko://settings/about follow the updater.
        let update = crate::update::take_changed();
        if update {
            self.app.invalidate_chrome();
        }
        let stale = std::mem::take(&mut self.shell.pages_stale);
        if stale || update {
            for i in 0..self.app.tab_count() {
                let Some(t) = self.app.tab_info(i) else { break };
                let wanted = (stale && t.url.starts_with("sarko://")) || t.url.starts_with("sarko://settings/about");
                if wanted && !t.loading && self.app.shown(i) {
                    self.app.reload(i);
                }
            }
        }
        if self.shell.omni.pending() && self.omni_tick() {
            self.app.invalidate_chrome();
        }
        // Downloads: the toolbar button and an open sarko://downloads follow progress, at most
        // twice a second.
        if self.shell.downloads_at.is_none_or(|t| now.duration_since(t).as_millis() >= 500) && downloads::take_changed() {
            self.shell.downloads_at = Some(now);
            self.app.invalidate_chrome();
            for i in 0..self.app.tab_count() {
                if self.app.tab_info(i).is_some_and(|t| t.url == pages::DOWNLOADS && !t.loading) && self.app.shown(i) {
                    self.app.reload(i);
                }
            }
        }
        self.apply_tab_events(); // pages of ours reloaded above
    }

    /// Rebuild the chrome documents in the chrome arena (call when `chrome_dirty`).
    pub fn render_chrome(&mut self) {
        if self.edit.is_none() && !self.shell.omni.items.is_empty() {
            self.shell.omni.clear(); // the field lost focus
        }
        let (wc, hc) = (self.app.w as f32, self.app.h as f32);
        let bar_html = html::bar(self, wc);
        let mut layers: Vec<((f32, f32, f32, f32), String)> = Vec::new();
        if self.shell.panel {
            layers.push(((0.0, hc - PANEL_H, wc, PANEL_H), panel::html(self, wc)));
        }
        if self.edit.is_some() && !self.shell.omni.items.is_empty() {
            let (x, w) = omnibox::field_x(wc);
            let (html, h) = omnibox::html(self);
            layers.push((html::padded((x, 80.0, w, h)), html));
        }
        if let Some(f) = &self.shell.find {
            let fw = 400f32.min(wc - 16.0);
            layers.push((html::padded((wc - fw - 16.0, chrome_h() as f32 + 4.0, fw, 46.0)), html::find_bar(self, f)));
        }
        if self.shell.settings.hud {
            let (w, h) = hud::SIZE;
            let x = (wc - w - SCROLLBAR_W - 8.0).max(0.0);
            layers.push(((x, chrome_h() as f32 + 8.0, w, h), hud::html(self)));
        }
        if let Some(id) = self.shell.tip.as_ref().filter(|_| self.shell.menu.is_none()) {
            if let Some(i) = tab_of(id).filter(|&i| i < self.app.tab_count()) {
                let (x, _) = html::tab_x(self, wc, i);
                layers.push((html::padded((x.min(wc - 368.0).max(html::PAD.0), frame::ROW_H + 2.0, 360.0, 62.0)), html::tooltip(self, i)));
            } else if let (Some(text), Some((x, y))) = (menus::hint(id), self.chrome_rect(id)) {
                let w = text.chars().count() as f32 * 6.6 + 20.0;
                layers.push(((x.min(wc - w).max(0.0), y + 4.0, w, 22.0), html::bubble(self, text)));
            }
        }
        if let Some(m) = self.shell.menu {
            let (items, h) = menus::menu(self, m.kind);
            let x = m.x.min(wc - 276.0).max(html::PAD.0);
            layers.push((html::padded((x, m.y.min(hc - h - html::PAD.2).max(html::PAD.1), 264.0, h)), items));
        }
        // Bottom-left over the page, as browsers show a link's address.
        let note = self.hover.as_deref().filter(|h| !h.is_empty()).unwrap_or(&self.app.status);
        let bubble = (!note.is_empty()).then(|| {
            let w = (note.chars().count() as f32 * 6.6 + 20.0).min(wc * 0.7);
            let panel = if self.shell.panel { PANEL_H } else { 0.0 };
            ((0.0, hc - panel - 22.0, w, 22.0), html::bubble(self, note))
        });
        self.shell.bubble = bubble.is_some();
        let dpi = self.app.scale() as f32;
        if frame::active() {
            frame::publish(dpi, wc, html::strip_end(self, wc), 6.0, self.shell.menu.is_some());
        }
        let gpu = self.app.has_renderer();
        let geometry = (self.app.w, chrome_h(), dpi.to_bits(), wc.to_bits(), gpu);
        let rect = |r: &(f32, f32, f32, f32)| [r.0, r.1, r.2, r.3].map(f32::to_bits);
        let keys = (
            key((&bar_html, geometry)),
            bubble.as_ref().map_or(0, |(r, h)| key((h, rect(r), geometry))),
            layers.iter().map(|(r, h)| key((h, rect(r), geometry))).collect::<Vec<u64>>(),
        );
        let built = key(&keys);
        let t0 = Instant::now();
        // The legacy path rasters into chrome_buf here, so it always builds.
        if gpu && built == self.shell.built && self.chrome.as_ref().is_some_and(|c| c.root() != 0) {
            self.app.chrome_painted();
            return;
        }
        self.shell.built = built;
        let mut shell = self.shell_snapshot(wc, dpi);
        let fresh = match self.chrome.take() {
            Some(old) => old.reset(),
            None => Arena::create(),
        };
        let chrome = match fresh {
            Ok(a) => a,
            Err(e) => {
                // Out of memory: no toolbar this frame, not an exit. The next change builds it.
                log::error!(target: "chrome", "no memory to redraw the toolbar: {e}");
                self.app.chrome_painted();
                return;
            }
        };
        let files = &self.app.files;
        let icons = &self.shell.icons;
        let w = self.app.w;
        let out = &mut self.chrome_buf;
        out.resize(w * chrome_h(), 0);
        let accent = u32::from_str_radix(&html::colour(&self.shell, "accent")[1..], 16).unwrap_or(0);
        let mut hits = Vec::new();
        favicon::serve(icons, || {
            chrome.enter(|| {
                let build = |html: &str, wc: f32, hc: f32| {
                    let config = DocumentConfig {
                        viewport: Some(Viewport::new((wc * dpi).round() as u32, (hc * dpi).round() as u32, dpi, ColorScheme::Light)),
                        font_ctx: Some(common::pack_font_ctx(files)),
                        net_provider: Some(Arc::new(favicon::ChromeNet)),
                        ..Default::default()
                    };
                    let mut doc = HtmlDocument::from_html(html, config);
                    doc.handle_messages();
                    doc.resolve_at_time_origin();
                    doc
                };
                let mut bar = build(&bar_html, wc, chrome_h() as f32);
                if !gpu {
                    // Legacy path (no Renderer): raster here, the shell copies chrome_buf.
                    use anyrender::render_to_buffer;
                    use anyrender_vello_cpu::VelloCpuImageRenderer;
                    let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(|sc| blitz_paint::paint_scene(sc, &mut bar, 1.0, w as u32, chrome_h() as u32, 0, 0), w as u32, chrome_h() as u32);
                    for (px, c) in out.iter_mut().zip(rgba.chunks_exact(4)) {
                        *px = crate::engine::blend_white(c);
                    }
                }
                let layers: Vec<((f32, f32, f32, f32), HtmlDocument)> = layers.iter().map(|(r, h)| (*r, build(h, r.2, r.3))).collect();
                // Where a press gets feedback while the engine is busy (src/press.rs).
                for (at, doc) in std::iter::once(((0.0, 0.0), &bar)).chain(layers.iter().map(|(r, d)| ((r.0, r.1), d))) {
                    let found = doc.query_selector_all(PRESSABLE).unwrap_or_default();
                    for r in found.iter().filter_map(|&n| doc.get_client_bounding_rect(n)) {
                        let px = |v: f64| (v * dpi as f64).round().max(0.0) as u32;
                        let rect = (px(r.x + at.0 as f64), px(r.y + at.1 as f64), px(r.width), px(r.height));
                        crate::arena::outside(|| hits.push(rect));
                    }
                }
                let bubble = bubble.as_ref().map(|(r, h): &((f32, f32, f32, f32), String)| (*r, build(h, r.2, r.3)));
                snapshot::boxes(&bar, dpi, &mut shell);
                let keys = (keys.0, keys.1, keys.2.clone()); // into the arena
                chrome.set_root(Box::into_raw(Box::new(Docs { bar, layers, bubble, keys })) as usize);
            })
        });
        shell.accent = accent;
        shell.hits.clone_from(&hits);
        crate::blocked::publish(shell);
        crate::press::publish(hits, (8.0 * dpi).round() as u32, accent);
        self.shell.stats.chrome_ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.chrome = Some(chrome);
        self.app.chrome_painted();
    }

    fn docs(&self) -> Option<(&Arena, &mut Docs)> {
        let chrome = self.chrome.as_ref()?;
        // SAFETY: the root is the `Docs` render_chrome boxed in this arena; it lives until the
        // next reset, which only render_chrome does (it takes the arena out of `self` first).
        (chrome.root() != 0).then(|| (chrome, unsafe { &mut *(chrome.root() as *mut Docs) }))
    }

    /// Paint the (already built) chrome documents through the renderer, after the content.
    pub fn paint_chrome(&mut self) {
        let px = |v: f32| v.round() as u32;
        let Some(chrome) = self.chrome.as_ref() else { return };
        if chrome.root() == 0 || self.app.renderer.is_none() {
            return;
        }
        // SAFETY: see `docs`.
        let docs = unsafe { &mut *(chrome.root() as *mut Docs) };
        let r = self.app.renderer.as_mut().unwrap();
        // A partial content repaint leaves the tab bar's pixels as they are (popups over the
        // content are painted: the repainted rectangle may lie under them).
        if !r.partial_pending() {
            r.paint_chrome_document(chrome, &mut docs.bar, (0, 0, self.app.w as u32, px(chrome_h() as f32)), docs.keys.0);
        }
        self.shell.load_moved = false;
        self.paint_loads();
        let Some(chrome) = self.chrome.as_ref() else { return };
        // SAFETY: see `docs`; `paint_loads` does not touch the chrome arena.
        let docs = unsafe { &mut *(chrome.root() as *mut Docs) };
        let r = self.app.renderer.as_mut().unwrap();
        let keys: Vec<u64> = docs.bubble.iter().map(|_| docs.keys.1).chain(docs.keys.2.iter().copied()).collect();
        for (((x, y, w, h), doc), key) in docs.bubble.iter_mut().chain(docs.layers.iter_mut()).zip(keys) {
            r.paint_chrome_document(chrome, doc, (px(*x), px(*y), px(*w), px(*h)), key);
        }
    }

    /// Caret position (chars) in the address bar text for window x.
    pub(crate) fn url_index(&self, x: f32) -> Option<usize> {
        let (chrome, docs) = self.docs()?;
        let doc = &docs.bar;
        let byte = chrome.enter(|| {
            let id = doc.query_selector("#url .ut").ok().flatten()?;
            let r = doc.get_client_bounding_rect(id)?;
            doc.get_node(id)?.text_offset_at_point(x - r.x as f32, r.height as f32 / 2.0)
        })?;
        let e = self.edit.as_deref()?;
        Some(e.char_indices().take_while(|&(b, _)| b < byte).count())
    }

    /// The selected char range of the address bar text.
    pub(crate) fn url_selection(&self) -> Option<(usize, usize)> {
        let len = self.edit.as_ref()?.chars().count();
        if self.shell.select_all {
            return (len > 0).then_some((0, len));
        }
        let (a, c) = (self.shell.anchor?.min(len), self.shell.caret.min(len));
        (a != c).then_some((a.min(c), a.max(c)))
    }

    /// Left and bottom edge (CSS px) of a toolbar or tab strip element of the built chrome.
    fn chrome_rect(&self, id: &str) -> Option<(f32, f32)> {
        let (chrome, docs) = self.docs()?;
        chrome.enter(|| {
            let n = docs.bar.query_selector(&format!("#{id}")).ok().flatten()?;
            let r = docs.bar.get_client_bounding_rect(n)?;
            Some((r.x as f32, (r.y + r.height) as f32))
        })
    }

    /// The id attribute of the chrome element at window pixel (x, y), popups first.
    pub fn chrome_hit(&self, x: f32, y: f32) -> Option<String> {
        let (chrome, docs) = self.docs()?;
        let doc = docs
            .layers
            .iter()
            .rev()
            .find(|((lx, ly, lw, lh), _)| x >= *lx && x < lx + lw && y >= *ly && y < ly + lh)
            .map(|((lx, ly, ..), d)| (d, x - lx, y - ly))
            .or_else(|| (y < chrome_h() as f32).then_some((&docs.bar, x, y)));
        let (doc, x, y) = doc?;
        chrome.enter(|| {
            let mut n = doc.element_from_point(x, y)?;
            loop {
                let node = doc.get_node(n)?;
                if let Some(id) = node.attr(local_name!("id")) {
                    return Some(outside_copy(id));
                }
                n = node.parent?;
            }
        })
    }

    /// True when window pixel (x, y) is chrome (bar, panel or a popup), not page.
    pub fn over_chrome(&self, x: f32, y: f32) -> bool {
        let (xc, yc) = (x, y);
        if yc < chrome_h() as f32 || y >= (chrome_h() + self.app.view().1 as usize) as f32 {
            return true;
        }
        self.docs().is_some_and(|(_, d)| d.layers.iter().any(|((lx, ly, lw, lh), _)| xc >= *lx && xc < lx + lw && yc >= *ly && yc < ly + lh))
    }

    /// Page scrollbar of the active tab in window pixels: (track x, track y, track h, thumb y,
    /// thumb h, max scroll in CSS px). None when the page fits.
    pub fn scrollbar(&self) -> Option<(f32, f32, f32, f32, f32, f64)> {
        let s = self.app.scroll_info(self.app.active)?;
        if s.max <= 1.0 {
            return None;
        }
        let (track_y, track_h) = (chrome_h() as f32, self.app.view().1 as f32);
        let thumb_h = (track_h * s.view as f32 / (s.max + s.view) as f32).max(24.0).min(track_h);
        let thumb_y = track_y + (track_h - thumb_h) * (s.pos / s.max).clamp(0.0, 1.0) as f32;
        let w = SCROLLBAR_W;
        Some((self.app.w as f32 - w, track_y, track_h, thumb_y, thumb_h, s.max))
    }

    /// Draw the page scrollbar over the content (after render_content).
    pub fn paint_scrollbar(&mut self) {
        let Some((x, _, _, ty, th, _)) = self.scrollbar() else { return };
        let hot = self.shell.sb_drag.is_some() || crate::offthread::dragging();
        let colour = if hot { 0x7d828a } else { 0xb4b8be };
        let Some(r) = self.app.renderer.as_mut() else { return };
        let inset = 3;
        let w = SCROLLBAR_W.round() as u32;
        r.fill((x as u32 + inset, ty as u32 + 2, w - 2 * inset, (th as u32).saturating_sub(4)), colour);
    }
}

/// Tab index of a tab-strip element id ("tab-3", "tab-3-t", "close-3", "icon-3").
pub fn tab_of(id: &str) -> Option<usize> {
    let rest = id.strip_prefix("tab-").or_else(|| id.strip_prefix("close-")).or_else(|| id.strip_prefix("icon-"))?;
    rest.trim_end_matches("-t").parse().ok()
}
