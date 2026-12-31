//! DevTools for tabs in content processes (SARKO_PROCESS=1). The server, sessions, targets and
//! page lifecycle stay in the broker, as for any tab; what needs the document (Runtime, DOM,
//! CSS, screenshot, emulation, response bodies) is forwarded to the tab's process (`Msg::Cdp`),
//! where a `Devtools` without a server runs the same handlers. Replies go back as `CdpOut` for
//! their connection; console lines and network events as `CdpOut` for `EVENTS`, which the
//! broker feeds into its own queues under the tab's id.
//! ponytail: a process started by a revive knows nothing of isolated worlds, bindings or
//! remote object handles of the one before it, and its console events start again only at the
//! next Runtime.enable or Network.enable.

use super::cdp::{Conn, Devtools, Sess};
use super::{mut_lock, LOGS, NET};
use crate::engine::App;
use serde_json::{json, Value};

/// The `conn` of a `CdpOut` that carries engine events, not a reply.
pub const EVENTS: u32 = u32::MAX;

/// The content process's side.
pub struct Page(Devtools);

impl Page {
    /// The first DevTools command of this process: start collecting console and network events.
    pub fn new(app: &mut App) -> Option<Page> {
        Devtools::embedded(app).map_err(|e| log::warn!(target: "devtools", "{e}")).ok().map(Page)
    }

    /// A command from connection `conn` of the broker.
    pub fn command(&mut self, app: &mut App, conn: u32, session: &str, text: &str) {
        if conn == EVENTS {
            return super::inject::replace(app, &serde_json::from_str(text).unwrap_or(Value::Null));
        }
        let c = self.0.conns.entry(conn).or_insert_with(|| Conn { w: None, sessions: Default::default(), discover: false, auto_attach: false });
        let Some(tab) = app.tabs.first().map(|t| t.id) else {
            // No document yet: say so, as for a tab in the broker, or the client waits forever.
            let id = serde_json::from_str::<Value>(text).map(|m| m["id"].clone()).unwrap_or(Value::Null);
            return self.0.reply(conn, session, &id, Err("page is loading".into()));
        };
        c.sessions.entry(session.to_string()).or_insert_with(|| Sess { tab, runtime: false, page: false, network: false, lifecycle: false, dom: false, overlay: false, replayed: false });
        let msg: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        match msg["method"].as_str() {
            // The broker answered it: send what the page logged before.
            Some("Runtime.enable") => {
                if let Some(slot) = app.tabs[0].arena().map(|a| a.slot()) {
                    for (level, line) in crate::console::console_lines(slot) {
                        mut_lock(&LOGS).push((Some(slot), level, line, true));
                    }
                }
            }
            Some("Network.enable") => {}
            _ => self.0.command(app, conn, text),
        }
    }

    /// What to send to the broker: (connection or `EVENTS`, message).
    pub fn drain(&mut self) -> Vec<(u32, String)> {
        for (id, json) in std::mem::take(&mut *mut_lock(&super::OUT)) {
            self.0.page_reply(id, &json);
        }
        let mut out = std::mem::take(&mut *self.0.captured.borrow_mut());
        out.extend(std::mem::take(&mut *mut_lock(&super::inject::CALLS)).into_iter().map(|(_, name, payload)| (EVENTS, json!({ "call": [name, payload] }).to_string())));
        out.extend(std::mem::take(&mut *mut_lock(&LOGS)).into_iter().map(|(_, level, msg, console)| (EVENTS, json!({ "log": [level, msg, console] }).to_string())));
        out.extend(std::mem::take(&mut *mut_lock(&NET)).into_iter().map(|(_, method, params)| (EVENTS, json!({ "net": [method, params] }).to_string())));
        out
    }
}

/// Network event names come back as text; the queues hold static ones.
fn method(name: &str) -> Option<&'static str> {
    ["Network.requestWillBeSent", "Network.responseReceived", "Network.loadingFinished", "Network.loadingFailed"].into_iter().find(|m| *m == name)
}

impl Devtools {
    /// Broker: what tab `tab`'s process sent.
    pub(super) fn from_page(&mut self, app: &App, tab: u64, conn: u32, text: &str) {
        if conn != EVENTS {
            // Only to a connection that has a session on that tab (the process is untrusted).
            if let Some(c) = self.conns.get(&conn).filter(|c| c.sessions.values().any(|s| s.tab == tab)) {
                if let Some(w) = &c.w {
                    let _ = super::server::send_frame(w, 1, text.as_bytes());
                }
            }
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(text) else { return };
        if let Some(l) = v["log"].as_array() {
            let (level, msg, console) = (l.first().and_then(Value::as_i64).unwrap_or(0) as i32, l.get(1).and_then(Value::as_str).unwrap_or(""), l.get(2).and_then(Value::as_bool).unwrap_or(false));
            self.log_event(tab, level, msg, console);
        } else if let Some([name, payload]) = v["call"].as_array().map(Vec::as_slice) {
            self.binding_called(tab, name.as_str().unwrap_or(""), payload.as_str().unwrap_or(""));
        } else if let Some((Some(name), Some(params))) = v["net"].as_array().map(|n| (n.first().and_then(Value::as_str).and_then(method), n.get(1))) {
            if app.tabs.iter().any(|t| t.id == tab) {
                mut_lock(&NET).push((tab, name, params.clone()));
            }
        }
    }

    /// Run `method` in the process of tab `i`; its reply comes back as `CdpOut`.
    pub(super) fn forward(&mut self, app: &mut App, i: usize, method: &str, params: &Value, route: &super::cdp::Route) {
        let mut m = json!({ "id": route.id, "method": method, "params": params });
        if !route.session.is_empty() {
            m["sessionId"] = json!(route.session);
        }
        let (conn, session, text) = (route.conn, route.session.clone(), m.to_string());
        app.remote_with(i, |tabs, j| tabs.command(j, crate::ipc::Msg::Cdp { conn, session, text }));
    }
}
