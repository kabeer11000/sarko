//! Input (OS windows and `send_input` share one path into the engine), page -> host
//! messages, network events and view_state.

use super::hooks::{self, PageMsg};
use super::netctl::NetEvent;
use super::protocol::*;
use super::{page, win, Host};
use crate::api::InputEvent;
use crate::engine::*;
use serde_json::{json, Value};
use std::time::Instant;

fn origin_of(url: &str) -> String {
    url::Url::parse(url).map(|u| u.origin().ascii_serialization()).unwrap_or_default()
}

impl Host {
    /// Input the OS delivered to a view's window.
    pub fn on_input(&mut self, input: win::Input) {
        let (hwnd, ev, vk) = match input {
            win::Input::Destroyed { hwnd } => {
                // The parent died; capture still works.
                if let Some(v) = self.views.iter_mut().find(|w| w.hwnd == hwnd) {
                    v.hwnd = 0;
                }
                return;
            }
            win::Input::Event { hwnd, ev, vk } => (hwnd, ev, vk),
        };
        let Some(v) = self.views.iter().position(|w| w.hwnd == hwnd) else { return };
        let Some(i) = self.eng.tab_index(self.views[v].tab) else { return };
        let _ = self.input(v, i, &ev, vk);
    }

    /// One input event for view `v` (tab `i`), from its window or `send_input`. A hibernated
    /// view revives on a press, wheel or key.
    pub(super) fn input(&mut self, v: usize, i: usize, ev: &InputEvent, vk: u32) -> Result<(), String> {
        let wakes = !matches!(ev.kind.as_str(), "mouse_move" | "mouse_leave" | "key_up");
        if matches!(self.eng.app.tabs[i].state, State::Asleep(_)) {
            if !wakes {
                return Ok(());
            }
            self.revive(v)?;
        }
        if !matches!(self.eng.app.tabs[i].state, State::Live(_)) {
            return Ok(()); // no document yet
        }
        let id = self.views[v].id.clone();
        let g = self.views[v].geometry();
        let scroll = self.eng.app.tabs[i].root().map_or(0.0, |r| r.scroll);
        let t0 = Instant::now();
        let out = self.eng.input(i, &g, ev)?;
        self.note_busy(v, t0);
        if let Some((url, disposition)) = out.open {
            self.events.push(Event::NavigationRequested { view: id.clone(), url, disposition: disposition.into() });
        }
        if out.unhandled {
            // The host's own keys, then the embedder's accelerators.
            let go = match ev.key.as_str() {
                "ArrowLeft" if ev.alt && !ev.ctrl => Some(-1),
                "ArrowRight" if ev.alt && !ev.ctrl => Some(1),
                "F5" if !ev.alt => Some(0),
                _ => None,
            };
            if !go.is_some_and(|s| self.go(&id, s).is_ok()) {
                self.events.push(Event::UnhandledKey { view: id, key: vk, ctrl: ev.ctrl, shift: ev.shift, alt: ev.alt, dom_key: ev.key.clone(), code: ev.code.clone() });
            }
        }
        // Anything an event does (hover styles, focus, typing, scrolling) may change pixels.
        if ev.kind != "mouse_move" || self.eng.app.content_dirty || self.eng.app.tabs[i].root().map_or(0.0, |r| r.scroll) != scroll {
            self.views[v].dirty = true;
        }
        self.eng.app.content_dirty = false;
        let link = self.eng.hover_link(i);
        self.set_hover(v, link);
        let cursor = self.eng.cursor(i);
        if cursor != self.views[v].cursor {
            self.views[v].cursor = cursor;
            win::set_cursor(self.views[v].hwnd, cursor);
            self.events.push(Event::CursorChanged { view: self.views[v].id.clone(), cursor: cursor.name().into() });
        }
        Ok(())
    }

    fn set_hover(&mut self, v: usize, link: Option<String>) {
        let view = &mut self.views[v];
        if link != view.hover {
            view.hover = link.clone();
            self.events.push(Event::LinkHover { view: view.id.clone(), url: link });
        }
    }

    /// Page -> host messages (console, errors, bootstrap channel).
    pub(super) fn drain_page(&mut self) {
        for (tab, msg) in hooks::take() {
            let Some(view) = self.view_of(tab) else { continue };
            match msg {
                PageMsg::Console { level, text } => self.events.push(Event::ConsoleMessage { view, level: ["log", "warn", "error"][level.clamp(0, 2) as usize].into(), message: text }),
                PageMsg::Error(message) => self.events.push(Event::PageError { view, message }),
                PageMsg::Channel { kind, payload } => {
                    if let Ok(a) = serde_json::from_str::<Vec<Value>>(&payload) {
                        self.on_channel(tab, view, kind, a);
                    }
                }
            }
        }
    }

    fn on_channel(&mut self, tab: u64, view: String, kind: char, a: Vec<Value>) {
        let Some(i) = self.eng.tab_index(tab) else { return };
        let s = |k: usize| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let n = |k: usize| a.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let url = self.eng.app.tabs[i].url().to_string();
        match kind {
            'c' => self.events.push(Event::ConsoleMessage { view, level: ["log", "warn", "error"][n(0).min(2) as usize].into(), message: s(1) }),
            'r' => {
                let res = if a.get(1) == Some(&Value::Bool(true)) { serde_json::from_str(&s(2)).map_err(|e| e.to_string()) } else { Err(s(2)) };
                let id = n(0);
                if self.current_exec == Some(id) {
                    self.immediate = Some(res);
                } else if let Some(e) = self.execs.remove(&id) {
                    if e.tab == tab {
                        self.late.push(match res {
                            Ok(value) => Response::ok(e.req, json!({ "value": value })),
                            Err(err) => Response::err(e.req, err),
                        });
                    } else {
                        self.execs.insert(id, e);
                    }
                }
            }
            'i' | 'v' => {
                // ponytail: messages need both the bootstrap nonce and an allowed origin; an
                // isolated preload world would remove the shared-context gap entirely.
                if !hooks::allowed(tab, &url) {
                    if kind == 'v' {
                        self.deliver(i, "settle", json!([n(0), false, "IPC is not allowed for this page"]));
                    }
                    return;
                }
                let (invoke_id, k) = if kind == 'v' { (Some(n(0)), 1) } else { (None, 0) };
                let args = a.get(k + 1).and_then(|v| v.as_array()).cloned().unwrap_or_default();
                self.events.push(Event::IpcMessage { view, channel: s(k), args, invoke_id });
            }
            'p' => self.permission_request(tab, view, n(0), s(1), origin_of(&url)),
            'n' => {
                let opt = |k: usize| a.get(k).and_then(|v| v.as_str()).map(String::from);
                self.events.push(Event::Notification { view, title: s(0), body: s(1), icon: opt(2), tag: opt(3) });
            }
            'o' => {
                // window.open: content setting popups=false drops it.
                let popups = {
                    let p = self.policy.lock().unwrap();
                    p.popups.get(&tab).or_else(|| p.popups.get(&0)).copied()
                };
                if popups != Some(false) {
                    // Window features (other than noopener/noreferrer) ask for a popup.
                    let popup = s(2).split(',').any(|f| !matches!(f.trim(), "" | "noopener" | "noreferrer"));
                    let disposition = if popup { "new_window" } else { "foreground_tab" };
                    self.events.push(Event::NavigationRequested { view, url: s(0), disposition: disposition.into() });
                }
            }
            'd' if self.subscribed("dialog") => self.events.push(Event::Dialog { view, kind: s(0), message: s(1) }),
            _ => {}
        }
    }

    /// Events from request worker threads.
    pub(super) fn drain_net(&mut self) {
        for e in self.net.take() {
            let ev = match e {
                NetEvent::Request { id, tab, url, method, kind, initiator } => Event::Request { id, view: self.view_of(tab), url, method, resource_type: kind, initiator },
                NetEvent::Protocol { id, tab, url, method } => Event::ProtocolRequest { id, view: self.view_of(tab), url, method },
                NetEvent::LoadFailed { tab, url, error } => match self.view_of(tab) {
                    Some(view) => Event::LoadFailed { view, url, error },
                    None => continue,
                },
                NetEvent::DownloadStarted { id, tab, req, url, filename, mime, total } => {
                    self.download_navigation(tab, req);
                    Event::DownloadStarted { id, view: self.view_of(tab), url, filename, mime, total }
                }
                NetEvent::DownloadProgress { id, received, total } => Event::DownloadProgress { id, received, total },
                NetEvent::DownloadDone { id, state, path, error } => Event::DownloadDone { id, state: state.into(), path, error },
            };
            self.events.push(ev);
        }
    }

    /// A navigation turned out to be a download: the view keeps its current page.
    fn download_navigation(&mut self, tab: u64, req: u32) {
        let Some(i) = self.eng.tab_index(tab) else { return };
        let app = &mut self.eng.app;
        if app.tabs[i].doc_req != Some(req) {
            return;
        }
        app.tabs[i].doc_req = None;
        app.doc_reqs.remove(&req);
        let t = &mut app.tabs[i];
        // load() pushed the download URL as a history entry; drop it again.
        if matches!(t.state, State::Live(_)) && t.hist > 0 {
            t.history.remove(t.hist);
            t.hist -= 1;
        }
        app.refresh_title(i);
    }

    /// Fail awaited execute_javascript requests whose page went away.
    pub(super) fn expire_execs(&mut self) {
        let gone: Vec<u64> = self
            .execs
            .iter()
            .filter(|(_, e)| self.eng.tab_index(e.tab).is_none() || hooks::doc_gen(e.tab) != e.doc || self.views.iter().any(|v| v.tab == e.tab && v.crashed))
            .map(|(k, _)| *k)
            .collect();
        for k in gone {
            let e = self.execs.remove(&k).unwrap();
            self.late.push(Response::err(e.req, "the page navigated away or was closed before the script finished"));
        }
    }

    pub fn state(&self, v: usize) -> Option<ViewState> {
        let view = &self.views[v];
        let i = self.eng.tab_index(view.tab)?;
        let t = &self.eng.app.tabs[i];
        let loading = self.eng.loading(i);
        let progress = if t.doc_req.is_some() {
            0.1
        } else if loading && view.max_pending > 0 {
            let p = 0.1 + 0.9 * (1.0 - t.pending as f32 / view.max_pending as f32);
            (p * 20.0).round() / 20.0
        } else if loading {
            0.5
        } else {
            1.0
        };
        Some(ViewState {
            view: view.id.clone(),
            url: t.url().to_string(),
            title: t.title.clone(),
            loading,
            can_go_back: t.hist > 0,
            can_go_forward: t.hist + 1 < t.history.len(),
            hibernated: matches!(t.state, State::Asleep(_)),
            crashed: view.crashed,
            visible: view.visible,
            arena_bytes: t.arena().map_or(0, |a| a.used()),
            progress,
            zoom: view.zoom,
            favicon: view.favicon.clone(),
            theme_color: view.theme_color.clone(),
            audible: false,
            muted: view.muted,
            hibernation: if view.pinned { "never" } else { "auto" }.into(),
        })
    }

    /// Queue a view_state event for every view whose state changed since the last one.
    pub(super) fn emit_states(&mut self) {
        for v in 0..self.views.len() {
            if let Some(i) = self.eng.tab_index(self.views[v].tab) {
                let t = &self.eng.app.tabs[i];
                let view = &mut self.views[v];
                view.max_pending = if t.doc_req.is_some() { 0 } else { view.max_pending.max(t.pending) };
                let sig = self.sig(i);
                if self.views[v].meta_sig != Some(sig) && !self.eng.loading(i) {
                    self.eng.app.refresh_title(i); // script title changes in views that are not painted
                    let (favicon, theme) = page::meta(&self.eng.app.tabs[i]);
                    let view = &mut self.views[v];
                    view.meta_sig = Some(sig);
                    if !matches!(self.eng.app.tabs[i].state, State::Asleep(_)) {
                        view.favicon = favicon;
                        view.theme_color = theme;
                    }
                }
            }
            let st = self.state(v);
            if st.is_some() && st != self.views[v].sent {
                self.views[v].sent = st.clone();
                self.events.push(Event::ViewState(st.unwrap()));
            }
        }
    }
}
