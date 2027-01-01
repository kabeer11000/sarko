//! What a host may read about a tab (`TabInfo`, borrowed, so it cannot outlive the tab) and
//! the verbs that change tabs: one path for the chrome, devtools, content processes and
//! embedders (`Engine::history_step` / `Engine::stop` forward here).
//!
//! Hibernation invariant: nothing read here points into a tab arena except `scroll_info` and
//! `js_stats`, which return numbers.

use crate::arena::Hibernated;
use crate::engine::{App, State, Tab};
use crate::ipc::{page_op, Msg};
use crate::net::CacheMode;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Life {
    Blank,
    Live,
    Asleep,
    /// In a content process; `asleep`: it wrote a snapshot and ended.
    Remote { asleep: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoadStage {
    Idle,
    /// Document request sent.
    Sent,
    /// Its response headers arrived.
    Headers,
    /// Document committed: sub-resources and external scripts still out.
    Resources { left: usize, load_fired: bool },
}

/// The page's vertical scroll, CSS px.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Scroll {
    pub pos: f64,
    pub max: f64,
    pub view: f64,
}

/// A live page's JavaScript context.
#[derive(Clone, Copy, Debug)]
pub struct JsStats {
    pub heap: usize,
    pub scripts: usize,
    pub errors: u32,
}

/// Read-only view of one tab. Cheap: borrows, allocates nothing, enters no arena.
#[derive(Clone, Copy)]
pub struct TabInfo<'a> {
    pub id: u64,
    pub url: &'a str,
    pub title: &'a str,
    pub note: &'a str,
    /// History entries behind and ahead.
    pub back: usize,
    pub forward: usize,
    pub life: Life,
    /// The document request in flight.
    pub req: Option<u32>,
    /// Sub-resource requests in flight.
    pub pending: usize,
    /// A document or sub-resources are in flight.
    pub loading: bool,
    /// Memory slot of a live or hibernated tab.
    pub slot: Option<usize>,
    pub last_active: Instant,
    pub timeline: &'a crate::loading::Timeline,
}

impl App {
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub fn tab_info(&self, i: usize) -> Option<TabInfo<'_>> {
        self.tabs.get(i).map(|t| self.info(i, t))
    }

    /// Tab `i`'s life alone (panics without a tab `i`).
    pub fn life(&self, i: usize) -> Life {
        self.info(i, &self.tabs[i]).life
    }

    pub fn tab_infos(&self) -> impl Iterator<Item = TabInfo<'_>> {
        self.tabs.iter().enumerate().map(|(i, t)| self.info(i, t))
    }

    /// The active tab (there is always one in a host with a tab strip).
    pub fn active_tab(&self) -> TabInfo<'_> {
        self.info(self.active, &self.tabs[self.active])
    }

    fn info<'a>(&'a self, i: usize, t: &'a Tab) -> TabInfo<'a> {
        let (life, slot) = match &t.state {
            State::Blank => (Life::Blank, None),
            State::Live(a) => (Life::Live, Some(a.slot())),
            State::Asleep(h) => (Life::Asleep, Some(h.slot())),
            State::Remote(_) => (Life::Remote { asleep: self.remote_tab(i).is_some_and(|r| r.snapshot.is_some()) }, None),
        };
        TabInfo {
            id: t.id,
            url: t.url(),
            title: &t.title,
            note: &t.note,
            back: t.hist,
            forward: t.history.len().saturating_sub(t.hist + 1),
            life,
            req: t.doc_req,
            pending: t.pending,
            loading: t.doc_req.is_some() || t.pending > 0,
            slot,
            last_active: t.last_active,
            timeline: &t.load.t,
        }
    }

    /// Memory tab `i`'s live arena holds. Not part of TabInfo: it walks the arena's pages
    /// (milliseconds on a large tab) and hosts read TabInfo on every loop turn.
    pub fn arena_bytes(&self, i: usize) -> usize {
        self.tabs.get(i).and_then(Tab::arena).map_or(0, |a| a.used())
    }

    /// Tab `i`'s history and the current entry.
    pub fn history(&self, i: usize) -> Option<(&[String], usize)> {
        self.tabs.get(i).map(|t| (&t.history[..], t.hist))
    }

    /// How far tab `i`'s load is.
    pub fn load_stage(&self, i: usize) -> LoadStage {
        let Some(t) = self.tabs.get(i) else { return LoadStage::Idle };
        match t.doc_req {
            Some(req) if crate::loading::headed(req) => LoadStage::Headers,
            Some(_) => LoadStage::Sent,
            None => {
                let left = t.pending + self.script_reqs.values().filter(|s| s.0 == t.id).count();
                let load_fired = t.root().is_some_and(|r| r.js.load_fired());
                LoadStage::Resources { left, load_fired }
            }
        }
    }

    /// Tab `i` is playing media.
    pub fn audible(&self, i: usize) -> bool {
        self.tabs.get(i).and_then(Tab::arena).is_some_and(|a| crate::media::audible(a.slot())) || self.remote_audible(i)
    }

    /// Tab `i` takes memory now: live here, or in a content process not told to hibernate.
    pub fn in_memory(&self, i: usize) -> bool {
        matches!(self.tabs[i].state, State::Live(_)) || self.remote_tab(i).is_some_and(|t| t.proc.is_some() && t.hibernating.is_none())
    }

    /// Tab `i` has a page running, here or in its process: one `sleep` can hibernate.
    pub fn awake(&self, i: usize) -> bool {
        self.tabs.get(i).is_some_and(|t| matches!(t.state, State::Live(_))) || self.remote_live(i)
    }

    /// Tab `i`'s content process plays media, so it stays in memory.
    pub fn held_by_media(&self, i: usize) -> bool {
        self.remote_audible(i)
    }

    /// `find` in the active page: (count, current match). None: the page is in its own process,
    /// which searches there and answers later.
    pub fn find_in_page(&mut self, query: &str, index: usize, step: isize) -> Option<(usize, usize)> {
        if self.remote_input(|| Msg::Page { op: page_op::FIND, n: step as f32, text: query.into() }) {
            return None;
        }
        Some(self.find(self.active, query, index, step))
    }

    /// Drop what `find_in_page` selected in the active page.
    pub fn find_close(&mut self) {
        self.remote_input(|| Msg::Page { op: page_op::FIND_CLOSE, n: 0.0, text: String::new() });
        self.find_clear(self.active);
    }

    /// A context menu opened: a page in its own process sends its link and selection later
    /// (a local page is read directly with `link_at` / `selection`).
    pub fn request_context(&mut self) {
        self.remote_input(|| Msg::Page { op: page_op::CONTEXT, n: 0.0, text: String::new() });
    }

    /// The page scroll of live tab `i`.
    pub fn scroll_info(&self, i: usize) -> Option<Scroll> {
        if let Some(s) = self.remote_scroll(i) {
            return Some(s);
        }
        let root = self.tabs.get(i)?.root()?;
        let height = root.doc.try_root_element().map_or(0.0, |r| r.final_layout().size.height as f64);
        let view = root.doc.viewport().logical_size().1 as f64;
        Some(Scroll { pos: root.scroll, max: (height - view).max(0.0), view })
    }

    /// The scroll position of tab `i` (0 without a live page).
    pub fn scroll_pos(&self, i: usize) -> f64 {
        self.tabs.get(i).and_then(Tab::root).map_or(0.0, |r| r.scroll)
    }

    /// Scroll the active page to `y` as the user (`scroll_by`: clamped, scroll events fire).
    pub fn scroll_to(&mut self, y: f64) {
        self.scroll_by(y - self.scroll_info(self.active).map_or(0.0, |s| s.pos));
    }

    /// Put back a position read with `scroll_pos` after the engine moved it (find in page):
    /// the page does not see it.
    pub fn restore_scroll(&mut self, i: usize, y: f64) {
        if let Some(r) = self.tabs.get(i).and_then(Tab::root) {
            r.scroll = y;
        }
    }

    /// The zoom of tab `i`'s document (1 without a live one).
    pub fn doc_zoom(&self, i: usize) -> f32 {
        self.tabs.get(i).and_then(Tab::root).map_or(1.0, |r| r.doc.viewport().zoom)
    }

    /// The document on screen in tab `i` is one of the host's own (`sarko:`).
    pub fn on_host_page(&self, i: usize) -> bool {
        self.tabs.get(i).and_then(Tab::root).is_some_and(|r| crate::engine::is_host_url(r.doc.url().as_str()))
    }

    /// The JS context of tab `i`'s live page, if it has one.
    pub fn js_stats(&self, i: usize) -> Option<JsStats> {
        let r = self.tabs.get(i).and_then(Tab::root).filter(|r| r.js.has_ctx())?;
        Some(JsStats { heap: crate::js::heap_size(r.js.ctx as *mut _), scripts: r.js.scripts.len(), errors: r.js.errors })
    }

    /// Call tab `i` `title` until its page says otherwise (a restored tab).
    pub(crate) fn name_tab(&mut self, i: usize, title: String) {
        self.remote_with(i, |tabs, j| tabs.tabs[j].title.clone_from(&title));
        self.tabs[i].title = title;
    }

    /// The icon tab `i`'s page names: from its document, or as its process said.
    pub fn page_icon(&self, i: usize) -> Option<String> {
        let t = self.tabs.get(i)?;
        if let (Some(a), Some(r)) = (t.arena(), t.root()) {
            return a.enter(|| crate::doc_query::icon_link(&r.doc));
        }
        // Its process said (page_op::ICON), before it said the load was done.
        self.remote_tab(i)?.icon.clone().filter(|u| ["http://", "https://", "data:"].iter().any(|p| u.starts_with(p)))
    }

    /// Page-area CSS px (0,0 = its top-left; what input.rs takes) to the document's CSS px:
    /// divides by the active document's zoom (DPI is already out).
    pub fn page_xy(&self, x: f32, y: f32) -> (f32, f32) {
        let s = self.doc_zoom(self.active);
        if s == 1.0 || x < 0.0 {
            return (x, y);
        }
        (x / s, y / s)
    }

    /// Something is in flight that nothing wakes the host for: poll at frame rate. Otherwise
    /// sleep until input, the waker or `next_js_due`.
    pub fn waiting(&self) -> bool {
        self.tabs.iter().any(|t| t.doc_req.is_some() || t.pending > 0 || t.root().is_some_and(|r| r.js.busy()))
            || self.events.as_ref().is_some_and(|q| !q.is_empty())
            || !self.handlers.is_empty()
            || !self.script_reqs.is_empty()
            || !self.js_fetch_reqs.is_empty()
            || !crate::engine::QUEUE.lock().is_ok_and(|q| q.is_empty())
            || self.remote.as_ref().is_some_and(|r| r.tabs.iter().any(|t| t.rendering || t.hibernating.is_some()))
    }

    /// Fetch `url` as a download for tab `tab` (0: no tab). `url` is already normalised.
    pub fn download_url(&mut self, tab: u64, url: String) {
        let req = self.next_req;
        self.next_req += 1;
        self.fetcher.start_kind(tab, req, url, "download");
    }

    /// Request `req` of tab `i` turned out to be a download: the tab keeps its current page.
    pub fn became_download(&mut self, i: usize, req: u32) {
        if self.tabs[i].doc_req != Some(req) {
            return;
        }
        self.tabs[i].doc_req = None;
        self.doc_reqs.remove(&req);
        let live = self.life(i) == Life::Live;
        let t = &mut self.tabs[i];
        // load() pushed the download URL as a history entry; drop it again.
        if live && t.hist > 0 {
            t.history.remove(t.hist);
            t.hist -= 1;
        }
        self.refresh_title(i);
    }

    /// No new tab gets an id up to `id` (a saved tab keeps its own).
    pub(crate) fn reserve_tab_id(&mut self, id: u64) {
        self.next_tab = self.next_tab.max(id + 1);
    }

    /// Push a tab saved by an earlier process (`id` reserved): asleep on `snapshot`, whose
    /// file is in its slot's place, else blank. Not activated or loaded.
    pub(crate) fn push_saved_tab(&mut self, id: u64, history: Vec<String>, hist: usize, title: String, snapshot: Option<Hibernated>) {
        self.tabs.push(Tab {
            id,
            state: snapshot.map_or(State::Blank, State::Asleep),
            title,
            history,
            hist,
            doc_req: None,
            pending: 0,
            note: String::new(),
            last_active: Instant::now(),
            load: Default::default(),
        });
    }

    /// Take tab `i`'s state and leave it blank; the snapshot if it was asleep. The caller owns
    /// the file: dropping the tab later deletes nothing.
    pub(crate) fn take_snapshot(&mut self, i: usize) -> Option<Hibernated> {
        match std::mem::replace(&mut self.tabs[i].state, State::Blank) {
            State::Asleep(h) => Some(h),
            _ => None,
        }
    }

    /// Move the tab at `from` to `to`; the active tab stays the same one.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() {
            return;
        }
        let active = self.tabs.get(self.active).map(|t| t.id);
        let t = self.tabs.remove(from);
        let to = to.min(self.tabs.len());
        self.tabs.insert(to, t);
        self.active = active.and_then(|id| self.tab_index(id)).unwrap_or(to);
    }

    /// Back/forward (history.go(delta) too; 0 reloads): the page kept in the back/forward
    /// cache, else the document from the HTTP cache even if stale (Fetch "force-cache").
    pub fn go(&mut self, i: usize, delta: isize) {
        if delta == 0 {
            return self.reload(i);
        }
        if self.remote_go(i, delta) {
            return;
        }
        let t = &mut self.tabs[i];
        let to = t.hist as isize + delta;
        if to < 0 || to as usize >= t.history.len() {
            return;
        }
        t.hist = to as usize;
        let url = t.url().to_string();
        self.load_mode(i, url, false, None, CacheMode::ForceCache);
    }

    /// F5 / Ctrl+R: the document is revalidated, its sub-resources come from the cache while
    /// fresh (Fetch "no-cache" for the document only, as Chromium does).
    pub fn reload(&mut self, i: usize) {
        let url = self.tabs[i].url().to_string();
        self.load_mode(i, url, false, None, CacheMode::NoCache);
    }

    /// Ctrl+Shift+R / Shift+F5 / Ctrl+F5: everything from the network (Fetch "reload"; the
    /// responses still refresh the cache).
    pub fn reload_hard(&mut self, i: usize) {
        let url = self.tabs[i].url().to_string();
        self.load_mode(i, url, false, None, CacheMode::Reload);
    }

    /// Stop loading: drop the document request (the old page stays) and every pending
    /// sub-resource. ponytail: page fetch()/XHR and scripts already requested still arrive,
    /// and the pending URL stays in history (as Chromium shows it).
    pub fn stop(&mut self, i: usize) {
        let stop = Msg::Page { op: page_op::STOP, n: 0.0, text: String::new() };
        if self.remote_with(i, |tabs, j| tabs.send(j, &stop)).is_some() {
            return;
        }
        let id = self.tabs[i].id;
        if let Some(req) = self.tabs[i].doc_req.take() {
            self.doc_reqs.remove(&req);
            self.refresh_title(i);
        }
        self.forget_handlers(id);
        self.chrome_dirty = true;
    }
}
