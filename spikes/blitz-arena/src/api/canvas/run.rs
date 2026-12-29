//! The canvas host's loop side: `pump` (network, timers, idle hibernation, dirty views,
//! events), `frame` (render a view into its texture) and `shutdown` (save keyed views).

use super::{Engine, Event, Frame, Pump, ViewId};
use crate::embed::session;
use crate::engine::State;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};
use vello::wgpu;

/// While a page is still loading, render it at most this often (as sarko-host).
const LOADING_FRAME: Duration = Duration::from_millis(250);
/// Without a waker, how often `pump` wants to run while something loads.
const POLL: Duration = Duration::from_millis(16);

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into())
}

fn earliest(a: Option<Instant>, b: Instant) -> Option<Instant> {
    Some(a.map_or(b, |a| a.min(b)))
}

impl Engine {
    /// One turn of the engine; never blocks. Delivers network results, runs due timers and
    /// animation frames, hibernates idle hidden views, queues events, and returns the visible
    /// views to render.
    pub fn pump(&mut self) -> Pump<'_> {
        let now = Instant::now();
        let app = &mut self.core.app;
        // Visible views are on screen (Page Visibility, no throttling: App::shown).
        app.shown_views.clear();
        app.shown_views.extend(self.views.iter().filter(|v| v.visible).map(|v| v.id.0));
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| {
            app.pump_network();
            app.tick_js();
        })) {
            // ponytail: the failing tab is unknown here (as in sarko-host); attribute it when
            // pump_network reports per-tab progress.
            log::error!(target: "embed", "panic while delivering network data or running timers: {}", panic_text(p));
        }
        // tick_js flags the active tab (the last one given input or created).
        if std::mem::take(&mut app.content_dirty) {
            let active = app.tabs.get(app.active).map(|t| t.id);
            if let Some(v) = self.views.iter_mut().find(|v| Some(v.id.0) == active) {
                v.dirty = true;
            }
        }
        if let Ok(mut q) = self.opened.lock() {
            for (opener, url) in q.drain(..) {
                self.events.push_back(Event::OpenWindow { opener: ViewId(opener), url });
            }
        }
        // A frame the GPU held back (vello buffers grew): which view it was is unknown.
        let repaint = self.core.app.renderer.as_mut().is_some_and(|r| r.take_repaint());
        let mut wake = self.core.app.next_js_due().map(|due| now + Duration::from_secs_f64(((due - crate::jsdom::now_ms()) / 1e3).max(0.0)));
        self.dirty.clear();
        for v in 0..self.views.len() {
            let id = self.views[v].id;
            let Some(i) = self.core.tab_index(id.0) else { continue };
            let loading = self.core.loading(i);
            let view = &self.views[v];
            let idle = !view.visible && view.hidden_since.elapsed() >= self.core.app.idle_after;
            if idle && matches!(self.core.app.tabs[i].state, State::Live(_)) && !loading && self.hibernate(id).is_ok() {
                continue;
            }
            let sig = self.core.sig(i);
            let view = &mut self.views[v];
            if sig != view.sig {
                view.sig = sig;
                view.dirty = true;
            }
            view.dirty |= repaint && view.visible;
            let Some(tab) = self.core.app.tab_info(i) else { continue };
            if view.url != tab.url {
                view.url = tab.url.to_string();
                self.events.push_back(Event::Url { view: id, url: view.url.clone() });
            }
            if view.title != tab.title {
                view.title = tab.title.to_string();
                self.events.push_back(Event::Title { view: id, title: view.title.clone() });
            }
            if view.loading != loading {
                view.loading = loading;
                self.events.push_back(Event::Loading { view: id, loading });
            }
            if loading && !self.waker {
                wake = earliest(wake, now + POLL);
            }
            if !(view.visible && view.dirty && view.g.width > 0 && view.g.height > 0) {
                continue;
            }
            match view.last_render.map(|t| t + LOADING_FRAME).filter(|t| loading && *t > now) {
                Some(t) => wake = earliest(wake, t),
                None => self.dirty.push(id),
            }
        }
        if !self.dirty.is_empty() {
            wake = Some(now);
        }
        Pump { dirty: &self.dirty, next_wake: wake }
    }

    /// Render the view if it is visible and changed (reviving it if hibernated); None when
    /// there is nothing new to show, so idle views cost no GPU work.
    pub fn frame(&mut self, id: ViewId) -> Option<Frame<'_>> {
        let v = self.view(id).ok()?;
        let i = self.tab(id).ok()?;
        let view = &self.views[v];
        let g = view.g;
        if !(view.visible && view.dirty && g.width > 0 && g.height > 0) {
            return None;
        }
        if view.last_render.is_some_and(|t| t.elapsed() < LOADING_FRAME) && self.core.loading(i) {
            return None;
        }
        if matches!(self.core.app.tabs[i].state, State::Asleep(_)) && self.wake(v, i).is_err() {
            return None;
        }
        if let Some(gpu) = &self.gpu {
            let out = &mut self.views[v].out;
            if out.as_ref().is_none_or(|(t, _)| (t.width(), t.height()) != (g.width, g.height)) {
                *out = Some(output(&gpu.device, g.width, g.height));
            }
            let r = self.core.app.renderer.as_mut()?;
            r.resize(g.width, g.height);
            r.set_output(&out.as_ref()?.1);
        }
        let core = &mut self.core;
        match catch_unwind(AssertUnwindSafe(|| core.render(i, &g).1)) {
            Ok(animating) => {
                let sig = self.core.sig(i);
                let view = &mut self.views[v];
                view.dirty = animating;
                view.last_render = Some(Instant::now());
                view.sig = sig; // rendering allocates in the arena; not a change
                // Start the fetches style and layout queued (images, fonts): the host only
                // pumps again when woken. After the sig: what this delivers is a change.
                self.core.app.pump_network();
            }
            Err(p) => {
                self.core.discard(i);
                self.views[v].dirty = false;
                self.events.push_back(Event::Crashed { view: id, reason: panic_text(p) });
                return None;
            }
        }
        match &self.views[v].out {
            Some((t, _)) if self.gpu.is_some() => Some(Frame::Gpu(t)),
            _ => Some(Frame::Cpu { pixels: self.core.app.renderer.as_ref()?.pixels(), width: g.width, height: g.height }),
        }
    }

    /// Save every view that has a restore key for the next process on this profile (durable
    /// snapshots; a view still loading keeps its URL and history only), close all views and
    /// write cookies, then unlock the profile (another process may take it). The engine is
    /// unusable afterwards.
    pub fn shutdown(&mut self) {
        crate::web::flush_profile(); // web stream: storage and cookies to disk
        for v in 0..self.views.len() {
            let (id, Some(key)) = (self.views[v].id, self.views[v].restore_key.clone()) else { continue };
            let Some(i) = self.core.tab_index(id.0) else { continue };
            let meta = session::save_tab(&mut self.core.app, &self.dir, &key, i);
            let meta = session::Meta { zoom: self.views[v].g.zoom, dark: self.views[v].g.dark, ..meta };
            session::write_meta(&self.dir, &key, &meta);
        }
        while let Some(v) = self.views.pop() {
            if let Some(i) = self.core.tab_index(v.id.0) {
                self.core.drop_tab(i);
            }
        }
        let _ = std::fs::write(self.dir.join("cookies.txt"), crate::net::save_cookies());
        self.lock = None;
    }
}

/// A view's texture: vello writes it (storage), the host samples or copies it.
fn output(device: &wgpu::Device, w: u32, h: u32) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sarko view"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    (tex, view)
}
