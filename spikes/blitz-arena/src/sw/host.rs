//! The hidden arenas service workers run in: started when there is something to say to a
//! version, dropped when idle or when a tab needs the slot. Main thread only.

use super::{with, State};
use crate::arena::{self, Arena};
use crate::engine::{App, Files, Root};
use crate::js;
use std::time::{Duration, Instant};

/// At most this many workers run at once.
const MAX_AWAKE: usize = 4;
const IDLE: Duration = Duration::from_secs(30);

struct Host {
    version: u32,
    arena: Arena,
    worker: u32,
    used: Instant,
}

impl Host {
    fn root(&self) -> *mut Root {
        self.arena.root() as *mut Root
    }
}

#[derive(Default)]
pub(super) struct Hosts {
    list: Vec<Host>,
    net: Option<crate::net::Fetcher>,
    /// Request id -> (version, the realm's fetch id).
    reqs: std::collections::HashMap<u32, (u32, u32)>,
    next_req: u32,
}

fn start(files: &Files, version: u32) -> Option<Host> {
    let (url, code) = with(|s| s.version(version).map(|(_, v)| (v.script_url.clone(), v.script.clone())))?;
    if !arena::slot_free() {
        return None;
    }
    // A worker may be the first realm of the process.
    crate::jsdom::install_host();
    let arena = Arena::create().ok()?;
    let slot = arena.slot();
    with(|s| {
        s.hosts.insert(slot, version);
    });
    let worker = arena.enter(|| {
        let config = blitz_dom::DocumentConfig {
            base_url: Some(url.clone()),
            font_ctx: Some(crate::common::pack_font_ctx(files)),
            style_threading: crate::engine::style_threading(),
            ..Default::default()
        };
        let doc = blitz_html::HtmlDocument::from_html("", config);
        let root = Box::new(Root { doc, scroll: 0.0, statics_fp: 0, js: Default::default(), anim: Default::default(), frame: Default::default() });
        let p = Box::into_raw(root);
        arena.set_root(p as usize);
        crate::web::spawn_service(p, &url, &code)
    });
    Some(Host { version, arena, worker, used: Instant::now() })
}

impl Hosts {
    fn drop_at(&mut self, i: usize) {
        let h = self.list.swap_remove(i);
        let slot = h.arena.slot();
        with(|s| {
            s.hosts.remove(&slot);
        });
        drop(h.arena);
    }

    /// The longest unused one goes (a slot is needed).
    pub fn drop_one(&mut self) -> bool {
        let Some(i) = (0..self.list.len()).min_by_key(|&i| self.list[i].used) else { return false };
        self.drop_at(i);
        true
    }

    /// A request answered by nobody in time: the worker may be looping.
    pub fn stop(&mut self, version: u32) {
        if let Some(i) = self.list.iter().position(|h| h.version == version) {
            self.drop_at(i);
        }
    }

    pub fn tick(&mut self, app: &mut App) {
        // Versions that are gone, then idle ones.
        for i in (0..self.list.len()).rev() {
            let v = self.list[i].version;
            if with(|s| s.version(v).is_none() && !s.to_worker.iter().any(|m| m.0 == v)) {
                self.drop_at(i);
            }
        }
        // Start the workers that have mail.
        let wanted: Vec<u32> = with(|s| s.to_worker.iter().map(|m| m.0).collect());
        for v in wanted {
            if self.list.iter().any(|h| h.version == v) {
                continue;
            }
            if with(|s| s.version(v).is_none()) {
                with(|s| s.to_worker.retain(|m| m.0 != v));
                continue;
            }
            if self.list.len() >= MAX_AWAKE {
                let idle = (0..self.list.len()).filter(|&i| !self.reqs.values().any(|r| r.0 == self.list[i].version)).min_by_key(|&i| self.list[i].used);
                let Some(i) = idle else { continue };
                self.drop_at(i);
            }
            match start(&app.files, v) {
                Some(h) => self.list.push(h),
                // No slot: its events cannot be handled.
                None => with(|s| {
                    s.to_worker.retain(|m| m.0 != v);
                    if s.version(v).is_some_and(|(_, x)| x.state == "installing") {
                        s.discard(v);
                    }
                }),
            }
        }
        for i in 0..self.list.len() {
            self.run(i);
        }
        self.fetches();
        for i in (0..self.list.len()).rev() {
            let h = &self.list[i];
            let waiting = self.reqs.values().any(|r| r.0 == h.version) || with(|s| s.version(h.version).is_some_and(|(_, v)| matches!(v.state, "installing" | "activating")));
            if !waiting && h.used.elapsed() > IDLE {
                self.drop_at(i);
            }
        }
    }

    /// Deliver its mail and run its tasks.
    fn run(&mut self, i: usize) {
        let h = &mut self.list[i];
        let (p, wid, version) = (h.root(), h.worker, h.version);
        h.arena.enter(|| crate::web::tick(p));
        let Some(ctx) = h.arena.enter(|| crate::web::started_worker(p, wid)) else {
            // close(), or the script could not be run.
            if h.arena.enter(|| crate::web::worker_ctx(p, wid)).is_none() {
                self.drop_at_version(version);
            }
            return;
        };
        let mail: Vec<String> = with(|s: &mut State| {
            let (mine, rest): (std::collections::VecDeque<_>, _) = std::mem::take(&mut s.to_worker).into_iter().partition(|m| m.0 == version);
            s.to_worker = rest;
            mine.into_iter().map(|m| m.1.to_string()).collect()
        });
        for m in mail {
            h.used = Instant::now();
            h.arena.enter(|| {
                js::call(ctx, "__sarko_sw", 0.0, Some(&m));
                crate::web::tick(p);
            });
        }
    }

    fn drop_at_version(&mut self, version: u32) {
        with(|s| {
            s.to_worker.retain(|m| m.0 != version);
            if s.version(version).is_some_and(|(_, x)| x.state == "installing") {
                s.discard(version);
            }
        });
        self.stop(version);
    }

    /// fetch() of the workers: no page's network pump sees their arenas.
    fn fetches(&mut self) {
        let waker = self.net.get_or_insert_with(crate::net::Fetcher::new);
        for h in &mut self.list {
            let p = h.root();
            // SAFETY: the host's root, alive while its arena is.
            let js_state = unsafe { &mut (*p).js };
            let starts: Vec<_> = js_state
                .fetches
                .iter_mut()
                .filter(|f| !f.issued)
                .map(|f| {
                    f.issued = true;
                    arena::outside(|| (f.id, f.url.as_str().to_owned(), f.method.as_str().to_owned(), f.body.as_slice().to_vec(), f.headers.clone()))
                })
                .collect();
            h.arena.enter(|| js_state.cancels.clear());
            for (fid, url, method, body, headers) in starts {
                h.used = Instant::now();
                if url.starts_with("blob:") {
                    h.arena.enter(|| crate::web::fetch_blob(p, fid, &url));
                    continue;
                }
                self.next_req += 1;
                self.reqs.insert(self.next_req, (h.version, fid));
                let body = (method != "GET" && method != "HEAD").then_some(body);
                waker.start_kind_with(0, self.next_req, url, method, body, headers, "xhr");
            }
        }
        for (_, req, res) in waker.poll() {
            let Some((version, fid)) = self.reqs.remove(&req) else { continue };
            let Some(h) = self.list.iter_mut().find(|h| h.version == version) else { continue };
            h.used = Instant::now();
            let p = h.root();
            h.arena.enter(|| match &res {
                Ok(r) => {
                    crate::jsdom::fetch_head(p, fid, r.status, &r.content_type, &r.url, &r.headers);
                    crate::jsdom::fetch_chunk(p, fid, &r.body);
                    crate::jsdom::fetch_end(p, fid, None);
                }
                Err(e) => crate::jsdom::fetch_end(p, fid, Some(e)),
            });
        }
    }

    pub fn next_due(&self) -> Option<f64> {
        let now = crate::jsdom::now_ms();
        let poll = (!self.reqs.is_empty()).then_some(now + 4.0);
        self.list.iter().fold(poll, |d, h| {
            let p = h.root();
            crate::caret::earliest(d, h.arena.enter(|| crate::web::next_due(p)))
        })
    }
}
