//! Request handlers: one arm per protocol method (tasks/embed-protocol.md).

use super::netctl::{self, Answer};
use super::protocol::*;
use super::{frames, hooks, page, session, win, Exec, Find, Host, View};
use crate::engine::*;
use crate::net;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub(crate) fn encode_png(w: u32, h: u32, px: &[u32]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let data: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(&data).map_err(|e| e.to_string())?;
    wr.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "txt" => "text/plain",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

impl Host {
    pub(super) fn call(&mut self, req_id: u64, call: Call) -> Result<Value, String> {
        if !self.handshake && !matches!(call, Call::Hello { .. }) {
            return Err("handshake required: send hello first".into());
        }
        match call {
            Call::Hello { protocol, subscribe } => {
                if !(MIN_PROTOCOL..=PROTOCOL).contains(&protocol) {
                    return Err(format!("protocol {protocol} not supported (host speaks {MIN_PROTOCOL} to {PROTOCOL})"));
                }
                // v1/v2 clients answer permission requests; v3 clients say what they answer.
                self.subscribe(&if protocol < 3 { vec!["permission_request".to_string()] } else { subscribe })?;
                self.handshake = true;
                self.protocol = protocol;
                self.net.downloads.store(protocol >= 2, std::sync::atomic::Ordering::Relaxed);
                Ok(json!({ "protocol": protocol, "profile": self.profile, "features": FEATURES }))
            }
            Call::CreateView { url, parent_hwnd, rect, scale, visible, profile, preload, trusted, user_agent, target, restore_key } => {
                if let Some(p) = profile.filter(|p| *p != self.profile) {
                    return Err(format!("this host serves profile '{}', not '{p}': spawn one host per profile", self.profile));
                }
                if let Some(k) = restore_key.as_deref().filter(|k| !session::valid_key(k)) {
                    return Err(format!("restore_key '{k}': 1-64 letters, digits, - or _"));
                }
                if restore_key.as_ref().is_some_and(|k| self.views.iter().any(|v| v.restore_key.as_ref() == Some(k))) {
                    return Err("a view with this restore_key exists".into());
                }
                let target = target.unwrap_or_else(|| if parent_hwnd != 0 { "window" } else { "headless" }.into());
                let hwnd = match target.as_str() {
                    "window" => win::create_child(parent_hwnd as win::Hwnd, rect, visible)?,
                    "shared_memory" | "headless" => 0,
                    t => return Err(format!("unknown target '{t}' (window, shared_memory, headless)")),
                };
                let id = format!("v{}", self.next_view);
                self.next_view += 1;
                let frames = if target == "shared_memory" { Some(frames::Frames::create(self.dir.join("frames").join(format!("{}-{id}.bin", std::process::id())))?) } else { None };
                let frames_path = frames.as_ref().map(|f| f.path().display().to_string());
                if let Some(v) = restore_key.as_deref().and_then(|k| self.restore_view(k, &id, hwnd, rect, scale, visible)) {
                    self.views[v].frames = frames;
                    return Ok(json!({ "view": id, "restored": true, "frames_path": frames_path }));
                }
                // Configure the tab before its first document can arrive.
                let tab = self.eng.app.next_tab;
                let ua = user_agent.filter(|u| !u.is_empty());
                hooks::set_cfg(tab, |c| {
                    c.preload = preload;
                    c.trusted = trusted;
                    c.user_agent = ua.clone();
                });
                if let Some(ua) = ua {
                    self.net.headers.write().unwrap().entry(tab).or_default().user_agent = Some(ua);
                }
                let mut view = View::new(id.clone(), tab, hwnd, rect, scale, visible);
                view.frames = frames;
                view.restore_key = restore_key;
                self.eng.set_geometry(tab, &view.geometry());
                self.views.push(view);
                self.policy.lock().unwrap().host_nav = true;
                self.eng.app.new_tab(&normalize_url(&url));
                self.policy.lock().unwrap().host_nav = false;
                Ok(json!({ "view": id, "restored": false, "frames_path": frames_path }))
            }
            Call::Navigate { view, url } => {
                let (v, i) = self.find(&view)?;
                self.views[v].crashed = false;
                self.load(i, normalize_url(&url), true);
                Ok(json!({}))
            }
            Call::GoBack { view } => self.go(&view, -1),
            Call::GoForward { view } => self.go(&view, 1),
            Call::Reload { view } => self.go(&view, 0),
            Call::Stop { view } => {
                let (_, i) = self.find(&view)?;
                // ponytail: the pending URL stays in history (as Chromium shows it); restore
                // the previous entry if embedders want the old URL back.
                let app = &mut self.eng.app;
                if let Some(r) = app.tabs[i].doc_req.take() {
                    app.doc_reqs.remove(&r);
                }
                let id = app.tabs[i].id;
                app.forget_handlers(id);
                Ok(json!({}))
            }
            Call::SetRect { view, rect, scale } => {
                let (v, _) = self.find(&view)?;
                let w = &mut self.views[v];
                w.rect = rect;
                if let Some(s) = scale.filter(|s| *s > 0.0) {
                    w.scale = s;
                }
                w.dirty = true;
                if w.hwnd != 0 {
                    win::set_rect(w.hwnd, rect);
                }
                Ok(json!({}))
            }
            Call::SetVisible { view, visible } => {
                let (v, i) = self.find(&view)?;
                let w = &mut self.views[v];
                w.visible = visible;
                if w.hwnd != 0 {
                    win::set_visible(w.hwnd, visible);
                }
                if visible {
                    w.dirty = true;
                    if matches!(self.eng.app.tabs[i].state, State::Asleep(_)) {
                        let _ = self.revive(v);
                    }
                } else {
                    w.hidden_since = Instant::now();
                    win::forget_frame(w.hwnd);
                }
                Ok(json!({}))
            }
            Call::Focus { view } => {
                let (v, i) = self.find(&view)?;
                win::focus(self.views[v].hwnd);
                self.eng.app.active = i; // animation frames and focus requests follow focus
                Ok(json!({}))
            }
            Call::CloseView { view } => {
                let (v, i) = self.find(&view)?;
                win::destroy(self.views[v].hwnd);
                let tab = self.views[v].tab;
                if let Some(k) = self.views[v].restore_key.clone() {
                    self.discard_saved(&k);
                }
                self.eng.drop_tab(i);
                self.views.remove(v);
                self.forget_tab(tab);
                Ok(json!({}))
            }
            Call::HibernateView { view } => {
                let (v, _) = self.find(&view)?;
                let (ms, bytes) = self.hibernate(v, "requested")?;
                Ok(json!({ "ms": ms, "bytes": bytes }))
            }
            Call::ReviveView { view } => {
                let (v, _) = self.find(&view)?;
                let ms = self.revive(v)?;
                Ok(json!({ "ms": ms }))
            }
            Call::CaptureView { view, path } => {
                let (v, i) = self.find_doc(&view)?;
                let g = self.views[v].geometry();
                if self.views[v].rect.width <= 0 || self.views[v].rect.height <= 0 {
                    return Err("view has an empty rect".into());
                }
                let t0 = Instant::now();
                let png = encode_png(g.width, g.height, self.eng.render(i, &g).0)?;
                let render_ms = t0.elapsed().as_secs_f64() * 1000.0;
                let mut r = json!({ "width": g.width, "height": g.height, "render_ms": render_ms });
                match path {
                    Some(p) => {
                        std::fs::write(&p, &png).map_err(|e| format!("{p}: {e}"))?;
                        r["path"] = json!(p);
                    }
                    None => {
                        use base64::Engine;
                        r["png_base64"] = json!(base64::engine::general_purpose::STANDARD.encode(&png));
                    }
                }
                Ok(r)
            }
            Call::GetState { view } => {
                let mut out = Vec::new();
                for v in 0..self.views.len() {
                    if view.as_deref().is_none_or(|id| id == self.views[v].id) {
                        out.extend(self.state(v));
                    }
                }
                if view.is_some() && out.is_empty() {
                    return Err(format!("no view {}", view.unwrap()));
                }
                Ok(json!({ "views": out }))
            }
            Call::Shutdown {} => {
                self.quit = true;
                Ok(json!({}))
            }
            Call::SendInput { view, event } => {
                let (v, i) = self.find(&view)?;
                self.input(v, i, &event, 0)?;
                Ok(json!({}))
            }
            c => self.call_page(req_id, c),
        }
    }

    /// Page control, preload and IPC.
    fn call_page(&mut self, req_id: u64, call: Call) -> Result<Value, String> {
        match call {
            Call::ExecuteJavascript { view, code, await_promise } => {
                let (v, i) = self.find_doc(&view)?;
                let code = format!("__sarko_embed('x', [{{id}}, {}, {await_promise}])", serde_json::to_string(&code).unwrap_or_default());
                match self.run_js(v, i, &code)? {
                    (_, Some(res)) => res.map(|value| json!({ "value": value })),
                    (eid, None) => {
                        let tab = self.eng.app.tabs[i].id;
                        self.execs.insert(eid, Exec { req: req_id, tab, doc: hooks::doc_gen(tab) });
                        self.deferred = true;
                        Ok(Value::Null)
                    }
                }
            }
            Call::CheckBeforeUnload { view } => {
                let (v, i) = self.find_doc(&view)?;
                match self.run_js(v, i, "__sarko_embed('x', [{id}, \"__sarko_embed('beforeunload')\", false])")? {
                    (_, Some(res)) => Ok(json!({ "prevented": res?.as_bool().unwrap_or(false) })),
                    (_, None) => Ok(json!({ "prevented": false })),
                }
            }
            Call::InsertCss { view, css } => {
                let (v, i) = self.find_doc(&view)?;
                let key = format!("css{}", self.views[v].next_css);
                self.views[v].next_css += 1;
                page::insert_css(&self.eng.app.tabs[i], &key, &css)?;
                self.views[v].dirty = true;
                Ok(json!({ "key": key }))
            }
            Call::RemoveCss { view, key } => {
                let (v, i) = self.find_doc(&view)?;
                let removed = page::remove_css(&self.eng.app.tabs[i], &key)?;
                self.views[v].dirty = true;
                Ok(json!({ "removed": removed }))
            }
            Call::SetZoom { view, factor } => {
                let (v, _) = self.find(&view)?;
                if !(factor.is_finite() && factor > 0.0) {
                    return Err("zoom factor must be positive".into());
                }
                self.views[v].zoom = factor.clamp(0.25, 5.0);
                self.views[v].dirty = true;
                Ok(json!({ "factor": self.views[v].zoom }))
            }
            Call::GetZoom { view } => {
                let (v, _) = self.find(&view)?;
                Ok(json!({ "factor": self.views[v].zoom }))
            }
            Call::FindInPage { view, text, match_case, forward, new_session } => {
                let (v, i) = self.find_doc(&view)?;
                let same = self.views[v].find.as_ref().is_some_and(|f| f.text == text && f.match_case == match_case);
                if same && !new_session {
                    let f = self.views[v].find.as_mut().unwrap();
                    if f.count > 0 {
                        f.active = if forward { (f.active + 1) % f.count } else { (f.active + f.count - 1) % f.count };
                    }
                } else {
                    let count = page::find(&self.eng.app.tabs[i], &text, match_case)?;
                    let active = if forward || count == 0 { 0 } else { count - 1 };
                    self.views[v].find = Some(Find { text, match_case, count, active });
                }
                let (count, active) = self.views[v].find.as_ref().map_or((0, 0), |f| (f.count, f.active));
                if count > 0 {
                    if let Some((y, h)) = page::find_select(&self.eng.app.tabs[i], active)? {
                        self.scroll_into_view(v, i, y, h);
                    }
                }
                self.views[v].dirty = true;
                Ok(json!({ "matches": count, "active_match_ordinal": if count > 0 { active + 1 } else { 0 } }))
            }
            Call::StopFindInPage { view } => {
                let (v, i) = self.find_doc(&view)?;
                page::stop_find(&self.eng.app.tabs[i])?;
                self.views[v].find = None;
                self.views[v].dirty = true;
                Ok(json!({}))
            }
            Call::GetHtml { view } => {
                let (_, i) = self.find_doc(&view)?;
                Ok(json!({ "html": page::html(&self.eng.app.tabs[i])? }))
            }
            Call::GetText { view } => {
                let (_, i) = self.find_doc(&view)?;
                Ok(json!({ "text": page::text(&self.eng.app.tabs[i])? }))
            }
            Call::QuerySelector { view, selector, all } => {
                let (_, i) = self.find_doc(&view)?;
                page::query(&self.eng.app.tabs[i], &selector, all)
            }
            Call::ScrollTo { view, y, selector } => {
                let (v, i) = self.find_doc(&view)?;
                let target = match (y, selector) {
                    (Some(y), _) => y,
                    (None, Some(sel)) => page::element_y(&self.eng.app.tabs[i], &sel)?.ok_or_else(|| format!("no element matches '{sel}'"))?,
                    (None, None) => return Err("scroll_to needs y or selector".into()),
                };
                let cur = self.eng.app.tabs[i].root().map_or(0.0, |r| r.scroll);
                self.scroll_by(i, target - cur);
                self.views[v].dirty = true;
                Ok(json!({ "scroll_y": self.eng.app.tabs[i].root().map_or(0.0, |r| r.scroll) }))
            }
            Call::SetPreload { view, preload, trusted } => {
                let (v, _) = self.find(&view)?;
                hooks::set_cfg(self.views[v].tab, |c| {
                    c.preload = preload;
                    if let Some(t) = trusted {
                        c.trusted = t;
                    }
                });
                Ok(json!({}))
            }
            Call::IpcSend { view, channel, args } => {
                let (_, i) = self.find(&view)?;
                self.deliver(i, "ipc", json!([channel, args]));
                Ok(json!({}))
            }
            Call::IpcReply { view, invoke_id, ok, value, error } => {
                let (_, i) = self.find(&view)?;
                let payload = if ok { value } else { json!(error.unwrap_or_else(|| "error".into())) };
                self.deliver(i, "settle", json!([invoke_id, ok, payload]));
                Ok(json!({}))
            }
            Call::PermissionDecision { view, id, granted, data } => {
                let (v, _) = self.find(&view)?;
                let tab = self.views[v].tab;
                self.settle_permission(tab, id, granted, data);
                Ok(json!({}))
            }
            c => self.call_net(c),
        }
    }

    /// Network, lifecycle and policy.
    fn call_net(&mut self, call: Call) -> Result<Value, String> {
        match call {
            Call::SetUserAgent { view, user_agent } => {
                let ua = (!user_agent.is_empty()).then_some(user_agent);
                match view {
                    Some(view) => {
                        let (v, _) = self.find(&view)?;
                        let tab = self.views[v].tab;
                        hooks::set_cfg(tab, |c| c.user_agent = ua.clone());
                        self.net.headers.write().unwrap().entry(tab).or_default().user_agent = ua;
                    }
                    None => {
                        net::set_user_agent(ua.as_deref().unwrap_or(""));
                        hooks::set_profile_ua(ua);
                    }
                }
                Ok(json!({}))
            }
            Call::SetExtraHeaders { view, headers } => {
                let tab = match view {
                    Some(view) => self.views[self.find(&view)?.0].tab,
                    None => 0,
                };
                self.net.headers.write().unwrap().entry(tab).or_default().extra = headers;
                Ok(json!({}))
            }
            Call::SetRequestFilter { rules, intercept, intercept_types } => {
                let parsed = netctl::Rules::parse(&rules);
                let count = parsed.count;
                *self.net.rules.write().unwrap() = parsed;
                *self.net.intercept.write().unwrap() = intercept.then_some(intercept_types);
                Ok(json!({ "rules": count }))
            }
            Call::RequestDecision { id, action, url, headers } => {
                if !matches!(action.as_str(), "allow" | "block" | "cancel" | "redirect") {
                    return Err(format!("unknown action '{action}' (allow, block, redirect)"));
                }
                if action == "redirect" && url.is_none() {
                    return Err("redirect needs url".into());
                }
                if !self.net.answer(id, Answer::Decision { action, url, headers }) {
                    return Err(format!("no request {id} is waiting (answered already or timed out)"));
                }
                Ok(json!({}))
            }
            Call::RegisterProtocol { scheme } => {
                let s = scheme.trim_end_matches(':').to_ascii_lowercase();
                let valid = s.chars().next().is_some_and(|c| c.is_ascii_lowercase()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
                if !valid || ["http", "https", "file", "about", "data", "ws", "wss", "javascript"].contains(&s.as_str()) {
                    return Err(format!("cannot register scheme '{scheme}'"));
                }
                let mut schemes = self.net.schemes.write().unwrap();
                if !schemes.contains(&s) {
                    schemes.push(s);
                }
                hooks::set_schemes(schemes.clone());
                Ok(json!({}))
            }
            Call::UnregisterProtocol { scheme } => {
                let s = scheme.trim_end_matches(':').to_ascii_lowercase();
                let mut schemes = self.net.schemes.write().unwrap();
                schemes.retain(|x| *x != s);
                hooks::set_schemes(schemes.clone());
                Ok(json!({}))
            }
            Call::ProtocolResponse { id, status, mime, body, body_base64, path, error } => {
                let res = match (error, body, body_base64, path) {
                    (Some(e), ..) => Err(e),
                    (None, Some(b), _, _) => Ok((b.into_bytes(), None)),
                    (None, None, Some(b), _) => {
                        use base64::Engine;
                        base64::engine::general_purpose::STANDARD.decode(b).map(|b| (b, None)).map_err(|e| format!("body_base64: {e}"))
                    }
                    (None, None, None, Some(p)) => std::fs::read(&p).map(|b| (b, Some(mime_for(&p)))).map_err(|e| format!("{p}: {e}")),
                    (None, None, None, None) => Ok((Vec::new(), None)),
                };
                // The response URL is filled in by the Fetcher thread from the request.
                let res = res.map(|(body, guessed)| net::Response { url: String::new(), status, content_type: mime.or(guessed.map(String::from)).unwrap_or_else(|| "text/html".into()), body, headers: Vec::new() });
                if !self.net.answer(id, Answer::Protocol(res)) {
                    return Err(format!("no protocol request {id} is waiting (timed out?)"));
                }
                Ok(json!({}))
            }
            Call::SetProxy { proxy } => {
                net::set_proxy(proxy.as_deref().filter(|p| !p.is_empty()))?;
                Ok(json!({ "proxy": net::proxy() }))
            }
            Call::GetCookies { url } => {
                let list: Vec<Value> = net::cookies(url.as_deref())
                    .into_iter()
                    .map(|c| json!({ "name": c.name, "value": c.value, "domain": c.domain, "host_only": c.host_only, "path": c.path, "secure": c.secure, "http_only": c.http_only, "expires": c.expires, "same_site": format!("{:?}", c.same_site).to_ascii_lowercase() }))
                    .collect();
                Ok(json!({ "cookies": list }))
            }
            Call::SetCookie { url, cookie } => {
                net::set_cookie(&url, &cookie)?;
                self.save_cookies();
                Ok(json!({}))
            }
            Call::RemoveCookies { url, name } => {
                let removed = net::remove_cookies(url.as_deref(), name.as_deref());
                self.save_cookies();
                Ok(json!({ "removed": removed }))
            }
            Call::DownloadDecision { id, path } => {
                if !self.net.answer(id, Answer::Download(path)) {
                    return Err(format!("no download {id} is waiting for a decision"));
                }
                Ok(json!({}))
            }
            Call::DownloadUrl { view, url } => {
                let tab = match view {
                    Some(view) => self.views[self.find(&view)?.0].tab,
                    None => 0,
                };
                if self.protocol < 2 {
                    return Err("downloads need protocol 2".into());
                }
                let app = &mut self.eng.app;
                let req = app.next_req;
                app.next_req += 1;
                app.fetcher.start_kind(tab, req, normalize_url(&url), "download");
                Ok(json!({}))
            }
            Call::CancelDownload { id } => Ok(json!({ "cancelled": self.net.cancel_download(id) })),
            Call::GetMemory { view } => {
                let mut out = Vec::new();
                for v in &self.views {
                    if view.as_deref().is_some_and(|id| id != v.id) {
                        continue;
                    }
                    let Some(i) = self.eng.tab_index(v.tab) else { continue };
                    let t = &self.eng.app.tabs[i];
                    out.push(json!({ "view": v.id, "arena_bytes": t.arena().map_or(0, |a| a.used()), "js_heap_bytes": page::js_heap(t), "hibernated": matches!(t.state, State::Asleep(_)) }));
                }
                if view.is_some() && out.is_empty() {
                    return Err(format!("no view {}", view.unwrap()));
                }
                let (working_set, private) = super::process_memory();
                Ok(json!({ "views": out, "process": { "working_set_bytes": working_set, "private_bytes": private } }))
            }
            Call::SetHibernation { view, policy, idle_secs } => {
                let (v, _) = self.find(&view)?;
                match policy.as_str() {
                    "auto" => self.views[v].pinned = false,
                    "never" => self.views[v].pinned = true,
                    "now" => {
                        let (ms, bytes) = self.hibernate(v, "requested")?;
                        return Ok(json!({ "ms": ms, "bytes": bytes }));
                    }
                    p => return Err(format!("unknown policy '{p}' (auto, never, now)")),
                }
                if let Some(s) = idle_secs {
                    self.views[v].idle_after = Some(Duration::from_secs(s));
                }
                Ok(json!({}))
            }
            Call::SetAudioMuted { view, muted } => {
                let (v, _) = self.find(&view)?;
                self.views[v].muted = muted;
                Ok(json!({}))
            }
            Call::NavigationDecision { id, allow, url } => self.navigation_decision(id, allow, url.map(|u| normalize_url(&u))).map(|_| json!({})),
            Call::FileChooserReply { id, paths } => self.file_chooser_reply(id, paths).map(|_| json!({})),
            Call::AuthReply { id, user, password } => self.auth_reply(id, user, password).map(|_| json!({})),
            Call::SetPolicy { permissions, block_navigation, confirm, prompt, subscribe } => {
                if let Some(s) = subscribe {
                    self.subscribe(&s)?;
                }
                {
                    let mut p = self.policy.lock().unwrap();
                    if let Some(x) = permissions {
                        p.permissions = x;
                    }
                    if let Some(x) = block_navigation {
                        p.block_navigation = x;
                    }
                }
                if confirm.is_some() || prompt.is_some() {
                    hooks::set_dialogs(confirm, prompt);
                    self.push_page_settings();
                }
                Ok(json!({}))
            }
            Call::SetContentSettings { view, javascript, images, color_scheme, languages, popups } => {
                let (v, tab) = match view {
                    Some(view) => {
                        let (v, _) = self.find(&view)?;
                        (Some(v), self.views[v].tab)
                    }
                    None => (None, 0),
                };
                {
                    let mut p = self.policy.lock().unwrap();
                    if let Some(j) = javascript {
                        p.javascript.insert(tab, j);
                    }
                    if let Some(j) = popups {
                        p.popups.insert(tab, j);
                    }
                }
                {
                    let mut h = self.net.headers.write().unwrap();
                    let e = h.entry(tab).or_default();
                    if images.is_some() {
                        e.images = images;
                    }
                    match languages.as_deref() {
                        Some([]) => {
                            e.extra.remove("accept-language");
                        }
                        Some(l) => {
                            e.extra.insert("accept-language".into(), l.join(","));
                        }
                        None => {}
                    }
                }
                if let Some(l) = languages {
                    let l = (!l.is_empty()).then_some(l);
                    match v {
                        Some(_) => hooks::set_cfg(tab, |c| c.languages = l),
                        None => hooks::set_profile_languages(l),
                    }
                    self.push_page_settings();
                }
                if let Some(cs) = color_scheme {
                    let v = v.ok_or("color_scheme needs a view")?;
                    self.views[v].dark = match cs.as_str() {
                        "dark" => true,
                        "light" => false,
                        c => return Err(format!("color_scheme '{c}' (light, dark)")),
                    };
                    self.views[v].dirty = true;
                }
                Ok(json!({}))
            }
            Call::GetSavedViews {} => Ok(self.saved_views()),
            Call::DiscardSavedView { key } => Ok(json!({ "discarded": self.discard_saved(&key) })),
            c => Err(format!("unhandled request {c:?}")),
        }
    }
}
