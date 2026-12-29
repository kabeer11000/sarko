//! CDP command handlers: Browser, Target, Page, Emulation, Input, Network/Log switches and the
//! sarko domain (Sarko.hibernate / Sarko.revive). Runtime, DOM and CSS commands go to the
//! page (page.js); unknown methods answer `{}` so front ends that probe optional domains go on.

use super::cdp::{index, tab_of, target_id, Devtools, Route};
use super::inject::{self, What};
use super::mut_lock;
use crate::engine::{App, Root, State};
use crate::input::Mods;
use serde_json::{json, Value};

impl Devtools {
    pub(super) fn command(&mut self, app: &mut App, conn: u32, text: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(text) else { return };
        let id = msg["id"].clone();
        let method = msg["method"].as_str().unwrap_or("").to_string();
        let p = msg.get("params").cloned().unwrap_or(json!({}));
        let session = msg["sessionId"].as_str().unwrap_or("").to_string();
        let tab = self.conns.get(&conn).and_then(|c| c.sessions.get(&session)).map(|s| s.tab);
        if !session.is_empty() && tab.is_none() {
            return self.reply(conn, &session, &id, Err(format!("Session with given id not found: {session}")));
        }
        // Runtime/DOM/CSS in the page (answered now, or later for awaitPromise).
        let page_side = matches!(method.as_str(), "Debugger.enable" | "Debugger.getScriptSource" | "Page.getResourceTree" | "Page.getResourceContent") || (method.starts_with("DOM.") || method.starts_with("CSS.") || method.starts_with("Runtime."))
            && !matches!(method.as_str(), "DOM.enable" | "DOM.disable" | "CSS.enable" | "CSS.disable" | "Runtime.enable" | "Runtime.disable" | "Runtime.runIfWaitingForDebugger" | "Runtime.addBinding" | "Runtime.removeBinding" | "Runtime.setAsyncCallStackDepth" | "Runtime.discardConsoleEntries" | "Runtime.getIsolateId" | "Runtime.getHeapUsage");
        if page_side {
            // A context id picks the tab when the session does not (browser-level evaluate).
            let tab = p["executionContextId"].as_i64().or(p["contextId"].as_i64()).and_then(|c| self.ctxs.get(&c).copied()).or(tab);
            let mut p = p;
            if let (Some(t), "Page.getResourceTree", true) = (tab, method.as_str(), p["frame"].is_null()) {
                p = json!({ "frame": self.frame(app, t) });
            }
            let res = match tab.and_then(|t| index(app, t)) {
                Some(i) => self.page_call(app, i, &method, &p, Route { conn, session: session.clone(), id: id.clone() }),
                None => Err("no target for this command".into()),
            };
            if let Err(e) = res {
                self.reply(conn, &session, &id, Err(e));
            }
            return;
        }
        if method == "Input.synthesizeScrollGesture" {
            // Answered by scroll_step when the gesture ends, as Chrome does.
            if let Err(e) = self.start_gesture(app, tab, &p, Route { conn, session: session.clone(), id: id.clone() }) {
                self.reply(conn, &session, &id, Err(e));
            }
            return;
        }
        // Not forwarded to content processes: an error, never a silent success.
        let injects = matches!(method.as_str(), "Page.addScriptToEvaluateOnNewDocument" | "Runtime.addBinding");
        if injects && tab.and_then(|t| index(app, t)).is_some_and(|i| matches!(app.tabs[i].state, State::Remote(_))) {
            return self.reply(conn, &session, &id, Err(format!("'{method}' is not supported for tabs in content processes (SARKO_PROCESS=1)")));
        }
        // What needs the document of a tab in a content process is run there (remote.rs).
        if let Some(i) = tab.and_then(|t| index(app, t)).filter(|&i| matches!(app.tabs[i].state, State::Remote(_))) {
            let there = matches!(method.as_str(), "Page.captureScreenshot" | "Page.getLayoutMetrics" | "Emulation.setDeviceMetricsOverride" | "Emulation.clearDeviceMetricsOverride" | "Network.getResponseBody");
            let also = matches!(method.as_str(), "Runtime.enable" | "Network.enable");
            if there || also {
                let mut p = p.clone();
                if let Some(raw) = p["requestId"].as_str().and_then(|id| self.doc_bodies.get(id)) {
                    p["requestId"] = json!(raw);
                }
                if let Err(e) = self.live(app, i) {
                    return self.reply(conn, &session, &id, Err(e));
                }
                self.forward(app, i, &method, &p, &Route { conn, session: session.clone(), id: id.clone() });
                if there {
                    return;
                }
            }
        }
        let replayed = self.conns.get(&conn).and_then(|c| c.sessions.get(&session)).is_some_and(|s| s.replayed);
        let res = self.handle(app, conn, &session, tab, &method, &p);
        self.reply(conn, &session, &id, res);
        if method == "Overlay.enable" {
            if let Some(tab) = tab {
                self.sess(conn, &session, |x| x.overlay = true);
                self.send_inspect(app, conn, &session, tab);
            }
        }
        if method == "Runtime.enable" {
            // Contexts are announced after the enable reply, as Chrome does.
            if let Some(tab) = tab {
                let t = self.track(tab);
                let (ctx, worlds) = (t.ctx, t.worlds.clone());
                let ev = self.ctx_event(app, tab, ctx, None);
                self.emit_one(conn, &session, "Runtime.executionContextCreated", ev);
                for w in worlds {
                    let id = self.new_ctx(tab);
                    let ev = self.ctx_event(app, tab, id, Some(&w));
                    self.emit_one(conn, &session, "Runtime.executionContextCreated", ev);
                }
                // Replay what the page logged before this client attached, as Chrome does (F12
                // starts the server after the page ran).
                let slot = index(app, tab).and_then(|i| app.tabs[i].arena()).map(|a| a.slot());
                if let Some(slot) = slot.filter(|_| !replayed) {
                    self.sess(conn, &session, |x| x.replayed = true);
                    for (level, text) in crate::console::console_lines(slot) {
                        let kind = ["log", "warning", "error"][level.clamp(0, 2) as usize];
                        let ev = json!({ "type": kind, "args": [{ "type": "string", "value": text }], "executionContextId": ctx, "timestamp": super::now_s() * 1000.0 });
                        self.emit_one(conn, &session, "Runtime.consoleAPICalled", ev);
                    }
                }
            }
        }
    }

    /// Hand a pending "Inspect" point to the front end of `tab`: the page hit-tests it and
    /// sends Overlay.inspectNodeRequested.
    pub(super) fn send_inspect(&mut self, app: &mut App, conn: u32, session: &str, tab: u64) {
        let Some((_, (x, y))) = self.inspect.filter(|&(t, _)| t == tab) else { return };
        self.inspect = None;
        let Some(i) = index(app, tab) else { return };
        let prev = std::mem::replace(&mut app.active, i);
        let (x, y) = app.page_xy(x, y - app.insets.top as f32); // the menu's window coordinates
        app.active = prev;
        let p = json!({ "x": x, "y": y });
        let _ = self.page_call(app, i, "Sarko.inspectAt", &p, Route { conn, session: session.to_string(), id: Value::Null });
    }

    /// Input.synthesizeScrollGesture: wheel `xDistance`/`yDistance` (positive scrolls up/left,
    /// as in Chrome) at `speed` px/s (default 800) from (x, y), one step per frame.
    fn start_gesture(&mut self, app: &mut App, tab: Option<u64>, p: &Value, route: Route) -> Result<(), String> {
        let i = tab.and_then(|t| index(app, t)).ok_or("'Input.synthesizeScrollGesture' needs a page session")?;
        self.live(app, i)?;
        let (x, y) = (p["x"].as_f64().unwrap_or(0.0) as f32, p["y"].as_f64().unwrap_or(0.0) as f32);
        let left = (-p["xDistance"].as_f64().unwrap_or(0.0), -p["yDistance"].as_f64().unwrap_or(0.0));
        let speed = p["speed"].as_f64().filter(|s| *s > 0.0).unwrap_or(800.0);
        let g = super::cdp::Gesture { tab: app.tabs[i].id, x, y, left, speed, last: std::time::Instant::now(), route };
        if let Some(old) = self.gesture.replace(g) {
            self.reply(old.route.conn, &old.route.session, &old.route.id, Err("replaced by a newer scroll gesture".into()));
        }
        Ok(())
    }

    /// One frame of the scroll gesture: the distance elapsed time at its speed covers.
    pub(super) fn scroll_step(&mut self, app: &mut App) {
        let Some(g) = self.gesture.as_mut() else { return };
        let Some(i) = index(app, g.tab) else {
            let g = self.gesture.take().unwrap();
            return self.reply(g.route.conn, &g.route.session, &g.route.id, Err("target closed".into()));
        };
        let max = g.speed * g.last.elapsed().as_secs_f64().min(0.1);
        g.last = std::time::Instant::now();
        let step = |left: f64| left.abs().min(max).copysign(left);
        let (dx, dy) = (step(g.left.0), step(g.left.1));
        g.left = (g.left.0 - dx, g.left.1 - dy);
        let (x, y, done) = (g.x, g.y, g.left == (0.0, 0.0));
        let prev = std::mem::replace(&mut app.active, i);
        app.wheel(x, y, dx, dy);
        app.tick_input();
        if prev < app.tabs.len() {
            app.active = prev;
        }
        if done {
            let g = self.gesture.take().unwrap();
            self.reply(g.route.conn, &g.route.session, &g.route.id, Ok(json!({})));
        }
    }

    fn emit_one(&self, conn: u32, session: &str, method: &str, params: Value) {
        let mut m = json!({ "method": method, "params": params });
        if !session.is_empty() {
            m["sessionId"] = json!(session);
        }
        self.send(conn, &m);
    }

    fn sess(&mut self, conn: u32, session: &str, f: impl FnOnce(&mut super::cdp::Sess)) {
        if let Some(s) = self.conns.get_mut(&conn).and_then(|c| c.sessions.get_mut(session)) {
            f(s);
        }
    }

    fn handle(&mut self, app: &mut App, conn: u32, session: &str, tab: Option<u64>, method: &str, p: &Value) -> Result<Value, String> {
        let target = |p: &Value| p["targetId"].as_str().and_then(tab_of).or(tab).and_then(|t| index(app, t)).ok_or_else(|| "No target with given id found".to_string());
        let need = || tab.and_then(|t| index(app, t)).ok_or_else(|| format!("'{method}' needs a page session"));
        let s = |b: bool| move |x: &mut super::cdp::Sess| x.runtime = b;
        Ok(match method {
            "Browser.getVersion" => json!({ "protocolVersion": "1.3", "product": super::product(), "revision": "", "userAgent": crate::net::user_agent(), "jsVersion": "" }),
            "Browser.close" => {
                self.quit = true;
                json!({})
            }
            "Browser.getWindowForTarget" => json!({ "windowId": 1, "bounds": { "left": 0, "top": 0, "width": app.w, "height": app.h, "windowState": "normal" } }),
            "Target.getBrowserContexts" => json!({ "browserContextIds": [] }),
            "Target.setDiscoverTargets" => {
                let on = p["discover"].as_bool().unwrap_or(false);
                if let Some(c) = self.conns.get_mut(&conn) {
                    c.discover = on;
                }
                if on {
                    for t in app.tabs.iter().map(|t| t.id).collect::<Vec<_>>() {
                        self.send(conn, &json!({ "method": "Target.targetCreated", "params": { "targetInfo": self.target_info(app, t) } }));
                    }
                }
                json!({})
            }
            "Target.setAutoAttach" if session.is_empty() => {
                // On a page socket only child targets (frames, workers) attach, and there are none:
                // attaching tabs would mix their consoles into the inspected page's.
                let page_socket = self.conns.get(&conn).is_some_and(|c| c.sessions.contains_key(""));
                let on = !page_socket && p["autoAttach"].as_bool().unwrap_or(false);
                let was = self.conns.get(&conn).is_some_and(|c| c.auto_attach);
                if let Some(c) = self.conns.get_mut(&conn) {
                    c.auto_attach = on;
                }
                if on && !was {
                    for t in app.tabs.iter().map(|t| t.id).collect::<Vec<_>>() {
                        self.track(t);
                        self.attach(app, conn, t);
                    }
                }
                json!({})
            }
            "Target.getTargets" => json!({ "targetInfos": app.tabs.iter().map(|t| self.target_info(app, t.id)).collect::<Vec<_>>() }),
            "Target.getTargetInfo" => match p["targetId"].as_str().and_then(tab_of).or(tab) {
                Some(t) => json!({ "targetInfo": self.target_info(app, t) }),
                None => json!({ "targetInfo": { "targetId": self.browser_id, "type": "browser", "title": "", "url": "", "attached": true, "canAccessOpener": false } }),
            },
            "Target.attachToTarget" => {
                let i = target(p)?;
                let tab = app.tabs[i].id;
                let _ = self.live(app, i); // a hibernated tab revives on attach
                self.track(tab);
                json!({ "sessionId": self.attach(app, conn, tab) })
            }
            "Target.detachFromTarget" => {
                let sid = p["sessionId"].as_str().unwrap_or(session).to_string();
                if let Some(c) = self.conns.get_mut(&conn) {
                    if let Some(s) = c.sessions.remove(&sid) {
                        inject::forget(|r| r.conn == conn && r.session == sid);
                        self.send(conn, &json!({ "method": "Target.detachedFromTarget", "params": { "sessionId": sid, "targetId": target_id(s.tab) } }));
                    }
                }
                json!({})
            }
            "Target.createTarget" if self.own_tabs => {
                let url = p["url"].as_str().filter(|u| !u.is_empty()).map_or("about:blank".to_string(), crate::engine::normalize_url);
                let cur = app.active;
                app.new_tab(&url);
                let t = app.tabs[app.tabs.len() - 1].id;
                if p["background"].as_bool() == Some(true) && cur < app.tabs.len() {
                    app.activate(cur);
                }
                // Announce (and auto-attach) now, so the reply follows attachedToTarget.
                self.after_created(app, t);
                json!({ "targetId": target_id(t) })
            }
            "Target.closeTarget" if self.own_tabs => {
                let i = target(p)?;
                app.close_tab(i);
                json!({ "success": true })
            }
            "Target.createTarget" | "Target.closeTarget" => return Err("the embedder owns this browser's views".into()),
            "Target.createBrowserContext" => return Err("browser contexts are not supported (one profile per process)".into()),
            "Target.activateTarget" | "Page.bringToFront" => {
                let i = target(p)?;
                app.activate(i);
                json!({})
            }
            "Runtime.enable" => {
                self.sess(conn, session, s(true));
                json!({})
            }
            "Runtime.disable" => {
                inject::forget(|r| r.conn == conn && r.session == session && matches!(r.what, What::Binding(_)));
                self.sess(conn, session, s(false));
                json!({})
            }
            "Page.enable" => {
                self.sess(conn, session, |x| x.page = true);
                json!({})
            }
            "Page.disable" => {
                inject::forget(|r| r.conn == conn && r.session == session && matches!(r.what, What::Script(..)));
                self.sess(conn, session, |x| x.page = false);
                json!({})
            }
            "Page.setLifecycleEventsEnabled" => {
                let on = p["enabled"].as_bool().unwrap_or(false);
                self.sess(conn, session, |x| x.lifecycle = on);
                json!({})
            }
            "Network.enable" => {
                self.sess(conn, session, |x| x.network = true);
                json!({})
            }
            "DOM.enable" | "DOM.disable" => {
                let on = method.ends_with(".enable");
                self.sess(conn, session, |x| x.dom = on);
                json!({})
            }
            "Network.getResponseBody" => {
                let id = p["requestId"].as_str().unwrap_or("");
                let id = self.doc_bodies.get(id).map_or(id, String::as_str);
                let body = super::body(id).ok_or("No resource with given identifier found")?;
                match String::from_utf8(body) {
                    Ok(text) => json!({ "body": text, "base64Encoded": false }),
                    Err(e) => {
                        use base64::Engine;
                        json!({ "body": base64::engine::general_purpose::STANDARD.encode(e.as_bytes()), "base64Encoded": true })
                    }
                }
            }
            // No JS debugger: breakpoints are accepted and never bind (tasks/devtools.md).
            "Debugger.setBreakpointByUrl" => json!({ "breakpointId": p["url"], "locations": [] }),
            "Network.disable" => {
                self.sess(conn, session, |x| x.network = false);
                json!({})
            }
            "Page.navigate" => {
                let i = need()?;
                let url = crate::engine::normalize_url(p["url"].as_str().ok_or("url required")?);
                let loader = self.loader();
                let t = app.tabs[i].id;
                self.track(t).loader = loader.clone();
                app.load(i, url, true);
                json!({ "frameId": target_id(t), "loaderId": loader })
            }
            "Page.reload" => {
                let i = need()?;
                let loader = self.loader();
                self.track(app.tabs[i].id).loader = loader;
                if p["ignoreCache"].as_bool() == Some(true) { app.reload_hard(i) } else { app.reload(i) }
                json!({})
            }
            "Page.stopLoading" => {
                app.stop(need()?);
                json!({})
            }
            "Page.getNavigationHistory" => {
                let t = &app.tabs[need()?];
                json!({ "currentIndex": t.hist, "entries": t.history.iter().enumerate().map(|(k, u)| json!({ "id": k, "url": u, "userTypedURL": u, "title": if k == t.hist { t.title.as_str() } else { "" }, "transitionType": "link" })).collect::<Vec<_>>() })
            }
            "Page.navigateToHistoryEntry" => {
                let i = need()?;
                let delta = p["entryId"].as_i64().unwrap_or(0) - app.tabs[i].hist as i64;
                app.go(i, delta as isize);
                json!({})
            }
            "Page.getFrameTree" => json!({ "frameTree": { "frame": self.frame(app, tab.ok_or("needs a page session")?), "childFrames": [] } }),
            "Page.getResourceTree" => json!({ "frameTree": { "frame": self.frame(app, tab.ok_or("needs a page session")?), "childFrames": [], "resources": [] } }),
            "Page.createIsolatedWorld" => {
                let t = tab.ok_or("needs a page session")?;
                let name = p["worldName"].as_str().unwrap_or("").to_string();
                let tr = self.track(t);
                if !tr.worlds.contains(&name) {
                    tr.worlds.push(name.clone());
                }
                let id = self.new_ctx(t);
                let ev = self.ctx_event(app, t, id, Some(&name));
                self.emit(t, |s| s.runtime, "Runtime.executionContextCreated", ev);
                json!({ "executionContextId": id })
            }
            "Page.addScriptToEvaluateOnNewDocument" => {
                let tab = app.tabs[need()?].id;
                let source = p["source"].as_str().ok_or("source required")?.to_string();
                let id = self.next_script;
                self.next_script += 1;
                if p["runImmediately"].as_bool() == Some(true) {
                    self.inject_now(app, tab, None, Some(&source));
                }
                mut_lock(&inject::REGS).push(inject::Reg { conn, session: session.to_string(), tab, what: What::Script(id, source) });
                json!({ "identifier": id.to_string() })
            }
            "Page.removeScriptToEvaluateOnNewDocument" => {
                let id = p["identifier"].as_str().and_then(|s| s.parse::<u64>().ok());
                let is = |r: &inject::Reg| r.conn == conn && r.session == session && matches!(r.what, What::Script(k, _) if Some(k) == id);
                if !mut_lock(&inject::REGS).iter().any(is) {
                    return Err("Script not found".into());
                }
                inject::forget(is);
                json!({})
            }
            "Runtime.addBinding" => {
                let tab = app.tabs[need()?].id;
                let name = p["name"].as_str().ok_or("name required")?.to_string();
                mut_lock(&inject::REGS).push(inject::Reg { conn, session: session.to_string(), tab, what: What::Binding(name.clone()) });
                self.inject_now(app, tab, Some(&name), None);
                json!({})
            }
            // As Chrome: the function stays, its calls go nowhere.
            "Runtime.removeBinding" => {
                let name = p["name"].as_str().ok_or("name required")?;
                inject::forget(|r| r.conn == conn && r.session == session && matches!(&r.what, What::Binding(n) if n == name));
                json!({})
            }
            "Page.getLayoutMetrics" => {
                let i = need()?;
                let vp = app.page_viewport(i);
                let s = (vp.hidpi_scale * vp.zoom) as f64;
                let (w, h) = (vp.window_size.0 as f64 / s, vp.window_size.1 as f64 / s);
                let r = app.tabs[i].root();
                let y = r.as_ref().map_or(0.0, |r| r.scroll);
                let (cw, ch) = r.map_or((w, h), |r| {
                    let doc: &blitz_dom::BaseDocument = &r.doc;
                    doc.try_root_element().map_or((w, h), |e| (e.scroll_width().max(w as f32) as f64, e.scroll_height().max(h as f32) as f64))
                });
                let lv = json!({ "pageX": 0, "pageY": y, "clientWidth": w, "clientHeight": h });
                let vv = json!({ "offsetX": 0, "offsetY": 0, "pageX": 0, "pageY": y, "clientWidth": w, "clientHeight": h, "scale": 1, "zoom": 1 });
                let cs = json!({ "x": 0, "y": 0, "width": cw, "height": ch });
                json!({ "layoutViewport": lv, "visualViewport": vv, "contentSize": cs, "cssLayoutViewport": lv, "cssVisualViewport": vv, "cssContentSize": cs })
            }
            "Page.captureScreenshot" => {
                let i = need()?;
                json!({ "data": self.screenshot(app, i)? })
            }
            "Emulation.setDeviceMetricsOverride" => {
                let i = need()?;
                let s = p["deviceScaleFactor"].as_f64().filter(|&s| s > 0.0).unwrap_or(1.0);
                let (w, h) = (p["width"].as_f64().unwrap_or(0.0), p["height"].as_f64().unwrap_or(0.0));
                let cur = app.page_viewport(i);
                let w = if w > 0.0 { (w * s).round() as u32 } else { cur.window_size.0 };
                let h = if h > 0.0 { (h * s).round() as u32 } else { cur.window_size.1 };
                let id = app.tabs[i].id;
                crate::arena::outside(|| app.overrides.viewports.insert(id, blitz_traits::shell::Viewport::new(w, h, s as f32, blitz_traits::shell::ColorScheme::Light)));
                // As in Chrome, the emulated device's screen is screenWidth x screenHeight, by
                // default the emulated viewport (window.screen never smaller than the window).
                let sw = p["screenWidth"].as_f64().filter(|&v| v > 0.0).map_or(w, |v| (v * s).round() as u32);
                let sh = p["screenHeight"].as_f64().filter(|&v| v > 0.0).map_or(h, |v| (v * s).round() as u32);
                for (slot, v) in blitz_dom::SARKO_SCREEN.iter().zip([sw, sh, sw, sh]) {
                    slot.store(v, std::sync::atomic::Ordering::Relaxed);
                }
                app.content_dirty = true;
                json!({})
            }
            "Emulation.clearDeviceMetricsOverride" => {
                let id = app.tabs[need()?].id;
                app.overrides.viewports.remove(&id);
                app.content_dirty = true;
                json!({})
            }
            "Input.dispatchMouseEvent" => {
                let i = need()?;
                self.live(app, i)?;
                mouse(app, i, p);
                json!({})
            }
            "Input.dispatchKeyEvent" | "Input.insertText" => {
                let i = need()?;
                self.live(app, i)?;
                key(app, i, method, p);
                json!({})
            }
            "Sarko.hibernate" => {
                let i = target(p)?;
                // A content process writes its snapshot and exits: waited for here.
                let remote = app.remote_with(i, |tabs, j| tabs.hibernate(j, false));
                let (ms, bytes) = match remote {
                    Some(r) => r.map(|(ms, b)| (ms, b as usize))?,
                    None => app.sleep(i)?,
                };
                json!({ "ms": ms, "bytes": bytes })
            }
            "Sarko.revive" => {
                let i = target(p)?;
                json!({ "ms": app.wake(i)? })
            }
            "Sarko.getFrameLog" => {
                // Quality gates (src/framelog.rs): presents, long tasks and process counters
                // since `sinceUs` (wall-clock us), plus the session tab's load timeline.
                use crate::framelog as fl;
                let since = p["sinceUs"].as_u64().unwrap_or(0);
                let (private, ws) = crate::render::process_memory();
                let t = tab.and_then(|t| index(app, t)).map(|i| &app.tabs[i].load.t);
                json!({
                    "now": fl::now_us(), "presents": fl::presents(since),
                    "longTasks": fl::long_tasks(since).iter().map(|&(end, ms)| json!([end, ms])).collect::<Vec<_>>(),
                    "scriptsKilled": fl::scripts_killed(), "video": fl::videos(since).iter().map(|&(at, lag)| json!([at, lag])).collect::<Vec<_>>(), "videoSkipped": fl::video_totals().0, "videoUploadUs": fl::video_totals().1, "videoCopies": fl::video_totals().2, "privateBytes": private, "workingSet": ws, "cpuMs": crate::common::process_cpu_ms(),
                    "renderer": app.renderer.as_ref().map(|r| r.backend()), "scale": app.renderer.as_ref().map(|r| r.scale()),
                    "firstPaintMs": t.and_then(|t| t.first_paint_ms), "commitMs": t.map(|t| t.commit_ms),
                })
            }
            "Sarko.getTargetState" => {
                let i = target(p)?;
                json!({ "state": match app.tabs[i].state {
                    State::Live(_) => "live",
                    State::Asleep(_) => "hibernated",
                    State::Blank => "blank",
                    State::Remote(_) if app.remote_tab(i).is_some_and(|t| t.snapshot.is_some()) => "hibernated",
                    State::Remote(_) => "live",
                } })
            }
            _ => json!({}),
        })
    }

    /// A binding or script for the documents tab `tab` shows now (top and started frames). With
    /// no page yet (loading, blank) there is nothing to do: the new document gets it.
    fn inject_now(&mut self, app: &mut App, tab: u64, binding: Option<&str>, script: Option<&str>) {
        let Some(i) = index(app, tab) else { return };
        if self.live(app, i).is_err() {
            return;
        }
        let t = &app.tabs[i];
        let (Some(a), Some(r)) = (t.arena(), t.root()) else { return };
        let top = r as *mut Root;
        a.enter(|| {
            for f in crate::frames::documents(top) {
                inject::run(f, binding.into_iter(), script.into_iter());
            }
        });
    }

    /// Target.createTarget: announce the new tab (and auto-attach) before the reply.
    fn after_created(&mut self, app: &App, tab: u64) {
        if self.tracks.contains_key(&tab) {
            return;
        }
        self.track(tab);
        let info = self.target_info(app, tab);
        let conns: Vec<(u32, bool, bool)> = self.conns.iter().map(|(&k, c)| (k, c.discover || c.auto_attach, c.auto_attach)).collect();
        for (conn, announce, auto) in conns {
            if announce {
                self.send(conn, &json!({ "method": "Target.targetCreated", "params": { "targetInfo": info } }));
            }
            if auto {
                self.attach(app, conn, tab);
            }
        }
    }

    /// Call page.js in tab `i`; the reply comes through op 1120 (now or after a promise).
    fn page_call(&mut self, app: &mut App, i: usize, method: &str, p: &Value, route: Route) -> Result<(), String> {
        self.live(app, i)?;
        if matches!(app.tabs[i].state, State::Remote(_)) {
            self.forward(app, i, method, p, &route);
            return Ok(());
        }
        let tab = &app.tabs[i];
        let watch = (method == "DOM.getDocument").then(|| route.clone());
        let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return Err("page is loading".into()) };
        let root = r as *mut Root;
        let call = self.next_call;
        self.next_call += 1;
        self.calls.insert(call, route);
        if let Some(w) = watch {
            self.watch.retain(|_, o| (o.conn, &o.session) != (w.conn, &w.session));
            self.watch.insert(call, w);
        }
        let req = json!({ "m": method, "p": p }).to_string();
        let ret = a.enter(|| {
            let ctx = crate::jsdom::ensure_ctx(root);
            if ctx.is_null() {
                return -1.0;
            }
            let mut v = crate::js::call(ctx, "__sarko_cdp", call as f64, Some(&req));
            if v == 0.0 {
                super::install(ctx); // a context from a process without the server
                v = crate::js::call(ctx, "__sarko_cdp", call as f64, Some(&req));
            }
            v
        });
        // Synchronous replies are already queued: send them now, in order.
        let outs = std::mem::take(&mut *super::mut_lock(&super::OUT));
        for (id, json) in outs {
            self.page_reply(id, &json);
        }
        if ret <= 0.0 && self.calls.remove(&call).is_some() {
            return Err("the page has no JavaScript context".into());
        }
        Ok(())
    }

    /// PNG of tab `i` at its viewport, painted by an offscreen CPU renderer owned here (the
    /// window's renderer, if any, is put back untouched).
    fn screenshot(&mut self, app: &mut App, i: usize) -> Result<String, String> {
        self.live(app, i)?;
        let vp = app.page_viewport(i);
        let (w, h) = (vp.window_size.0.max(1), vp.window_size.1.max(1));
        let mut r = crate::arena::outside(|| self.shot.take().unwrap_or_else(|| crate::render::Renderer::offscreen(crate::render::Want::Cpu, w, h)));
        r.set_scale(1.0);
        r.resize(w, h);
        let prev = app.renderer.replace(r);
        let dirty = app.content_dirty;
        let px = crate::imagecodec::decoding_now(|| {
            app.render_tab(i, vp, (0, 0, w, h), &mut []);
            app.renderer.as_mut().and_then(|r| r.present()).map(|p| p.to_vec())
        });
        // Not kept: its pixmaps, caches and image copies were ~80 MB until the session ended.
        crate::arena::outside(|| drop(std::mem::replace(&mut app.renderer, prev)));
        app.content_dirty = true; // the window repaints its own frame
        let _ = dirty;
        let px = px.ok_or("nothing was painted")?;
        let png = crate::embed::encode_png(w, h, &px)?;
        use base64::Engine;
        Ok(base64::engine::general_purpose::STANDARD.encode(png))
    }
}

/// CDP modifiers bit field: Alt 1, Ctrl 2, Meta 4, Shift 8.
fn mods(p: &Value) -> Mods {
    let m = p["modifiers"].as_u64().unwrap_or(0);
    Mods { alt: m & 1 != 0, ctrl: m & 2 != 0, shift: m & 8 != 0 }
}

/// Input goes through the engine's own input methods (input.rs), as the testdriver and
/// embedders do, never the OS. They act on the active tab: tab `i` is made active meanwhile.
fn mouse(app: &mut App, i: usize, p: &Value) {
    let prev = std::mem::replace(&mut app.active, i);
    let (x, y) = (p["x"].as_f64().unwrap_or(0.0) as f32, p["y"].as_f64().unwrap_or(0.0) as f32);
    let b = match p["button"].as_str() {
        Some("middle") => 1,
        Some("right") => 2,
        _ => 0,
    };
    let m = mods(p);
    app.tick_input();
    match p["type"].as_str() {
        Some("mousePressed") => {
            app.pointer_move(x, y, m);
            app.pointer_down(x, y, b, m);
        }
        Some("mouseReleased") => app.pointer_up(x, y, b, m),
        // CDP deltas have the DOM sign (positive deltaY scrolls down), as app.wheel's.
        Some("mouseWheel") => app.wheel(x, y, p["deltaX"].as_f64().unwrap_or(0.0), p["deltaY"].as_f64().unwrap_or(0.0)),
        _ => app.pointer_move(x, y, m),
    }
    app.tick_input();
    if prev < app.tabs.len() {
        app.active = prev;
    }
}

fn key(app: &mut App, i: usize, method: &str, p: &Value) {
    let prev = std::mem::replace(&mut app.active, i);
    app.tick_input();
    let text = p["text"].as_str().unwrap_or("");
    let k = p["key"].as_str().unwrap_or("");
    let code = p["code"].as_str().unwrap_or("");
    let m = mods(p);
    match (method, p["type"].as_str()) {
        ("Input.insertText", _) | (_, Some("char")) => {
            app.text_input(text);
        }
        (_, Some("keyUp")) => app.key_up(k, code, m),
        (_, t) => {
            let took = app.key_down(k, code, m);
            // keyDown with text types it (rawKeyDown does not), as in Chrome.
            if t == Some("keyDown") && !took && !text.is_empty() && !m.ctrl && !text.chars().any(char::is_control) {
                app.text_input(text);
            }
        }
    }
    app.tick_input();
    if prev < app.tabs.len() {
        app.active = prev;
    }
}
