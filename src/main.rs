//! sarko: a small browser whose tabs live in fixed-address arenas, so any tab can be
//! hibernated to disk and revived by mapping the file back (see arena.rs).

mod arena;
mod css;
mod dom;
#[cfg(test)]
mod e2e;
mod fonts;
mod html;
mod js;
mod layout;
mod net;
mod page;
mod paint;
mod style;

use arena::{Arena, Hibernated};
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};
use page::Page;
use paint::{Canvas, Clip, Painter};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use style::Rgba;

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

const TAB_H: f32 = 30.0;
const BAR_H: f32 = 36.0;
const TOP: f32 = TAB_H + BAR_H;
const STATUS_H: f32 = 22.0;
const HOME: &str = "about:home";

enum State {
    Live(Arena),
    Asleep(Hibernated),
    Unloaded,
}

struct Tab {
    id: u64,
    state: State,
    history: Vec<String>,
    hist: usize,
    title: String,
    inflight: HashSet<u32>,
    last_active: Instant,
    note: String,
}

impl Tab {
    fn page(&self) -> Option<*mut Page> {
        match &self.state {
            State::Live(a) if a.root() != 0 => Some(a.root() as *mut Page),
            _ => None,
        }
    }

    fn url(&self) -> &str {
        &self.history[self.hist]
    }

    /// Run `f` on the page inside its arena. Return values must not borrow arena memory
    /// beyond the call (copy strings out with `outside_copy`).
    fn with_page<R>(&self, f: impl FnOnce(*mut Page) -> R) -> Option<R> {
        match &self.state {
            State::Live(a) if a.root() != 0 => Some(a.enter(|| f(a.root() as *mut Page))),
            _ => None,
        }
    }
}

/// Copy an arena string to the system heap (and free the arena copy in its arena).
fn outside_copy(s: String) -> String {
    arena::outside(|| s.as_str().to_owned())
}

fn mb(bytes: usize) -> String {
    format!("{:.1} MB", bytes as f64 / 1048576.0)
}

struct Input {
    chars: Vec<u32>,
}

struct CharSink(Rc<RefCell<Input>>);

impl minifb::InputCallback for CharSink {
    fn add_char(&mut self, c: u32) {
        self.0.borrow_mut().chars.push(c);
    }
}

struct App {
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    fetcher: net::Fetcher,
    fonts: fonts::Fonts,
    painter: Painter,
    dir: PathBuf,
    edit: Option<String>,
    edit_fresh: bool,
    w: usize,
    h: usize,
    hover: Option<String>,
    status: String,
    idle_after: Duration,
    exiting: bool,
}

impl App {
    fn view(&self) -> (f32, f32) {
        (self.w as f32, (self.h as f32 - TOP - STATUS_H).max(1.0))
    }

    fn snap_path(&self, slot: usize) -> PathBuf {
        self.dir.join(format!("slot-{slot}.snap"))
    }

    fn new_tab(&mut self, url: &str) {
        self.tabs.push(Tab {
            id: self.next_id,
            state: State::Unloaded,
            history: vec![url.to_string()],
            hist: 0,
            title: url.to_string(),
            inflight: HashSet::new(),
            last_active: Instant::now(),
            note: String::new(),
        });
        self.next_id += 1;
        self.active = self.tabs.len() - 1;
        self.load(self.active, url.to_string(), false);
    }

    fn load(&mut self, i: usize, url: String, push: bool) {
        let (vw, vh) = self.view();
        let state = std::mem::replace(&mut self.tabs[i].state, State::Unloaded);
        let fresh = match state {
            State::Live(a) => a.reset(),
            State::Asleep(h) => {
                let path = self.snap_path(h.slot());
                drop(h);
                let _ = std::fs::remove_file(path);
                Arena::create()
            }
            State::Unloaded => Arena::create(),
        };
        let tab = &mut self.tabs[i];
        if push {
            tab.history.truncate(tab.hist + 1);
            tab.history.push(url.clone());
            tab.hist = tab.history.len() - 1;
        } else {
            tab.history[tab.hist] = url.clone();
        }
        tab.inflight.clear();
        tab.title = url.clone();
        tab.note.clear();
        match fresh {
            Ok(a) => {
                a.enter(|| {
                    let page = Box::new(Page::new(&url, vw, vh));
                    a.set_root(Box::into_raw(page) as usize);
                });
                tab.state = State::Live(a);
            }
            Err(e) => self.status = format!("cannot create tab arena: {e}"),
        }
    }

    fn navigate(&mut self, i: usize, url: String) {
        self.load(i, url, true);
    }

    /// Write a live tab to disk. Returns (milliseconds, snapshot bytes).
    fn sleep(&mut self, i: usize) -> Result<(f64, usize), String> {
        let state = std::mem::replace(&mut self.tabs[i].state, State::Unloaded);
        let State::Live(a) = state else {
            self.tabs[i].state = state;
            return Err("tab is not live".into());
        };
        if a.root() != 0 {
            a.enter(|| page::lifecycle(a.root() as *mut Page, "freeze"));
        }
        let bytes = a.used();
        let path = self.snap_path(a.slot());
        let t0 = Instant::now();
        let res = if self.exiting { a.hibernate_durable(&path) } else { a.hibernate(&path) };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let tab = &mut self.tabs[i];
        tab.inflight.clear();
        match res {
            Ok(h) => {
                tab.state = State::Asleep(h);
                tab.note = format!("hibernated {} in {ms:.1} ms", mb(bytes));
                Ok((ms, bytes))
            }
            Err(e) => Err(format!("hibernate failed, tab will reload: {e}")),
        }
    }

    /// Map a hibernated tab back in. Returns milliseconds.
    fn wake(&mut self, i: usize) -> Result<f64, String> {
        let state = std::mem::replace(&mut self.tabs[i].state, State::Unloaded);
        let State::Asleep(h) = state else {
            self.tabs[i].state = state;
            return Err("tab is not hibernated".into());
        };
        let path = self.snap_path(h.slot());
        let (vw, vh) = self.view();
        let t0 = Instant::now();
        let a = h.revive(&path).map_err(|e| e.to_string())?;
        let map_ms = t0.elapsed().as_secs_f64() * 1000.0;
        a.enter(|| {
            let p = a.root() as *mut Page;
            page::on_revive(p);
            unsafe { (*p).resize(vw, vh) };
        });
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let tab = &mut self.tabs[i];
        tab.state = State::Live(a);
        tab.note = format!("revived in {ms:.2} ms (map {map_ms:.2} ms)");
        Ok(ms)
    }

    /// Make the active tab live (revive or reload as needed).
    fn ensure_live(&mut self) {
        let i = self.active;
        self.tabs[i].last_active = Instant::now();
        match self.tabs[i].state {
            State::Live(_) => {}
            State::Asleep(_) => {
                if let Err(e) = self.wake(i) {
                    self.status = format!("revive failed ({e}); reloading");
                    let url = self.tabs[i].url().to_string();
                    self.load(i, url, false);
                }
            }
            State::Unloaded => {
                let url = self.tabs[i].url().to_string();
                self.load(i, url, false);
            }
        }
    }

    fn activate(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
            self.ensure_live();
            self.edit = None;
        }
    }

    fn close_tab(&mut self, i: usize) {
        let tab = self.tabs.remove(i);
        if i < self.active {
            self.active -= 1;
        }
        if let State::Asleep(h) = tab.state {
            let path = self.snap_path(h.slot());
            drop(h);
            let _ = std::fs::remove_file(path);
        }
        if self.tabs.is_empty() {
            self.new_tab(HOME);
        } else {
            self.activate(self.active.min(self.tabs.len() - 1));
        }
    }

    fn round_trip(&mut self) {
        let i = self.active;
        match self.sleep(i).and_then(|(sms, bytes)| self.wake(i).map(|wms| (sms, bytes, wms))) {
            Ok((sms, bytes, wms)) => {
                self.tabs[i].note = format!("hibernated {} in {sms:.1} ms, revived in {wms:.2} ms", mb(bytes));
            }
            Err(e) => {
                self.status = e;
                self.ensure_live();
            }
        }
    }

    fn sleep_background(&mut self) {
        for i in 0..self.tabs.len() {
            if i != self.active && matches!(self.tabs[i].state, State::Live(_)) {
                if let Err(e) = self.sleep(i) {
                    self.status = e;
                }
            }
        }
    }

    /// Start fetches for page requests not yet in flight (also re-issues requests that
    /// were in flight when the tab hibernated).
    fn pump_network(&mut self) -> bool {
        for tab in &mut self.tabs {
            if let Some(p) = tab.page() {
                let page = unsafe { &*p };
                for r in &page.requests {
                    if tab.inflight.insert(r.id) {
                        self.fetcher.start(tab.id, r.id, r.url.clone());
                    }
                }
            }
        }
        let mut changed = false;
        for (tab_id, req, res) in self.fetcher.poll() {
            let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) else { continue };
            if !tab.inflight.remove(&req) {
                continue;
            }
            tab.with_page(|p| page::on_response(p, req, &res));
            changed = true;
        }
        changed
    }

    fn sync_titles(&mut self) {
        for tab in &mut self.tabs {
            if let Some(p) = tab.page() {
                let page = unsafe { &*p };
                if !page.title.is_empty() && page.title != tab.title {
                    tab.title = page.title.clone();
                }
                if page.url != tab.history[tab.hist] {
                    tab.history[tab.hist] = page.url.clone();
                }
            }
        }
    }

    fn content_click(&mut self, x: f32, y: f32) {
        let i = self.active;
        let nav = self.tabs[i].with_page(|p| {
            let scroll = unsafe { (*p).scroll };
            page::click(p, x, y - TOP + scroll).map(outside_copy)
        });
        if let Some(Some(url)) = nav {
            self.navigate(i, url);
        }
    }

    fn page_nav_requests(&mut self) {
        for i in 0..self.tabs.len() {
            let nav = self.tabs[i].with_page(|p| unsafe { (*p).nav.take() }.map(outside_copy));
            if let Some(Some(url)) = nav {
                self.navigate(i, url);
            }
        }
    }

    fn run_timers(&mut self) -> bool {
        let now = page::now_ms();
        let mut active_fired = false;
        for (i, tab) in self.tabs.iter().enumerate() {
            let fired = tab.with_page(|p| page::run_timers(p, now)).unwrap_or(false);
            active_fired |= fired && i == self.active;
        }
        active_fired
    }

    fn auto_sleep(&mut self) {
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            let idle = i != self.active && t.last_active.elapsed() > self.idle_after;
            let loading = t.page().is_some_and(|p| unsafe { (*p).loading() });
            if idle && !loading && matches!(t.state, State::Live(_)) {
                if let Err(e) = self.sleep(i) {
                    self.status = e;
                }
            }
        }
    }

    fn relayout_active(&mut self) -> bool {
        let (vw, vh) = self.view();
        let fonts = &self.fonts;
        self.tabs[self.active]
            .with_page(|p| {
                let page = unsafe { &mut *p };
                page.resize(vw, vh);
                if page.dirty {
                    page.relayout(fonts);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false)
    }

    fn scroll_by(&mut self, dy: f32) {
        if let Some(p) = self.tabs[self.active].page() {
            let page = unsafe { &mut *p };
            page.scroll += dy;
            page.clamp_scroll();
        }
    }

    fn save_session(&mut self) {
        self.exiting = true;
        for i in 0..self.tabs.len() {
            if matches!(self.tabs[i].state, State::Live(_)) {
                if let Err(e) = self.sleep(i) {
                    eprintln!("{e}");
                }
            }
        }
        let mut out = format!("active\t{}\n", self.active);
        for t in &self.tabs {
            let slot = match &t.state {
                State::Asleep(h) => h.slot().to_string(),
                _ => "-".into(),
            };
            out += &format!("{slot}\t{}\t{}\n", t.hist, t.history.join("\u{1f}"));
        }
        if let Err(e) = std::fs::write(self.dir.join("session.txt"), out) {
            eprintln!("cannot save session: {e}");
        }
    }

    fn restore_session(&mut self) -> bool {
        let Ok(text) = std::fs::read_to_string(self.dir.join("session.txt")) else { return false };
        let mut lines = text.lines();
        let active: usize = lines.next().and_then(|l| l.strip_prefix("active\t")).and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut keep = HashSet::new();
        for line in lines {
            let mut parts = line.splitn(3, '\t');
            let (Some(slot), Some(hist), Some(urls)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let history: Vec<String> = urls.split('\u{1f}').map(String::from).collect();
            let hist = hist.parse::<usize>().unwrap_or(0).min(history.len().saturating_sub(1));
            let state = match slot.parse::<usize>() {
                Ok(s) => {
                    let path = self.snap_path(s);
                    match Hibernated::open(&path) {
                        Ok(h) if h.slot() == s => {
                            keep.insert(path);
                            State::Asleep(h)
                        }
                        Ok(_) => State::Unloaded,
                        Err(e) => {
                            eprintln!("snapshot not usable, tab will reload: {e}");
                            State::Unloaded
                        }
                    }
                }
                Err(_) => State::Unloaded,
            };
            let title = history[hist].clone();
            self.tabs.push(Tab {
                id: self.next_id,
                state,
                history,
                hist,
                title,
                inflight: HashSet::new(),
                last_active: Instant::now(),
                note: String::new(),
            });
            self.next_id += 1;
        }
        // Remove snapshots that no tab refers to.
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "snap" || x == "tmp") && !keep.contains(&p) {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        if self.tabs.is_empty() {
            return false;
        }
        self.active = active.min(self.tabs.len() - 1);
        let was_asleep = matches!(self.tabs[self.active].state, State::Asleep(_));
        self.ensure_live();
        if was_asleep {
            let note = &mut self.tabs[self.active].note;
            *note = format!("restored from disk: {note}");
        }
        true
    }

    // ---------------------------------------------------------------------------------
    // Drawing

    fn tab_rects(&self) -> (f32, Vec<(f32, f32)>) {
        let n = self.tabs.len().max(1) as f32;
        let tw = ((self.w as f32 - 44.0) / n).min(220.0);
        let rects = (0..self.tabs.len()).map(|i| (4.0 + i as f32 * tw, tw - 2.0)).collect();
        (4.0 + n * tw, rects)
    }

    fn url_box(&self) -> (f32, f32) {
        (100.0, self.w as f32 - 100.0 - 120.0)
    }

    fn fit(&self, text: &str, size: f32, max_w: f32) -> String {
        if self.fonts.width(0, text, size) <= max_w {
            return text.to_string();
        }
        let mut s = String::new();
        let mut w = self.fonts.width(0, "...", size);
        for c in text.chars() {
            w += self.fonts.advance(0, c, size);
            if w > max_w {
                break;
            }
            s.push(c);
        }
        s + "..."
    }

    fn draw(&mut self, buf: &mut [u32]) {
        let (w, h) = (self.w, self.h);
        let mut cv = Canvas { buf, w, h };
        let content = Clip { x0: 0, y0: TOP as i32, x1: w as i32, y1: (h as f32 - STATUS_H) as i32 };
        let tab = &self.tabs[self.active];
        let gray = Rgba(95, 99, 104, 255);
        match tab.page() {
            Some(p) if unsafe { (*p).layout.is_some() } => {
                let page = unsafe { &*p };
                self.painter.layout(&mut cv, &self.fonts, page.layout.as_ref().unwrap(), 0.0, TOP, page.scroll, content);
            }
            _ => {
                cv.fill(0.0, TOP, w as f32, h as f32, Rgba(255, 255, 255, 255), content);
                let msg = if tab.page().is_some() { "Loading..." } else { "Hibernated" };
                self.painter.text(&mut cv, &self.fonts, 20.0, TOP + 40.0, 16.0, 0, gray, msg, content);
            }
        }
        let full = cv.full();
        // Tab strip.
        cv.fill(0.0, 0.0, w as f32, TAB_H, Rgba(222, 225, 230, 255), full);
        let (plus_x, rects) = self.tab_rects();
        for (i, (x, tw)) in rects.into_iter().enumerate() {
            let t = &self.tabs[i];
            let asleep = matches!(t.state, State::Asleep(_));
            let bg = if i == self.active { Rgba(255, 255, 255, 255) } else { Rgba(235, 237, 240, 255) };
            cv.fill(x, 4.0, tw, TAB_H - 4.0, bg, full);
            let color = if asleep { Rgba(140, 144, 150, 255) } else { Rgba(32, 33, 36, 255) };
            let label = if asleep { format!("zz {}", t.title) } else { t.title.clone() };
            let label = self.fit(&label, 12.5, tw - 16.0);
            let clip = Clip { x0: x as i32, y0: 0, x1: (x + tw - 4.0) as i32, y1: TAB_H as i32 };
            self.painter.text(&mut cv, &self.fonts, x + 8.0, 21.0, 12.5, 0, color, &label, clip);
        }
        self.painter.text(&mut cv, &self.fonts, plus_x + 8.0, 22.0, 18.0, 0, gray, "+", full);
        // Toolbar.
        cv.fill(0.0, TAB_H, w as f32, BAR_H, Rgba(255, 255, 255, 255), full);
        cv.fill(0.0, TOP - 1.0, w as f32, 1.0, Rgba(218, 220, 224, 255), full);
        let tab = &self.tabs[self.active];
        let can_back = tab.hist > 0;
        let can_fwd = tab.hist + 1 < tab.history.len();
        let dim = |on: bool| if on { Rgba(60, 64, 67, 255) } else { Rgba(190, 192, 196, 255) };
        self.painter.text(&mut cv, &self.fonts, 12.0, TAB_H + 24.0, 18.0, 0, dim(can_back), "←", full);
        self.painter.text(&mut cv, &self.fonts, 40.0, TAB_H + 24.0, 18.0, 0, dim(can_fwd), "→", full);
        self.painter.text(&mut cv, &self.fonts, 68.0, TAB_H + 24.0, 18.0, 0, dim(true), "↻", full);
        let (ux, uw) = self.url_box();
        let editing = self.edit.is_some();
        cv.fill(ux, TAB_H + 5.0, uw, 26.0, Rgba(241, 243, 244, 255), full);
        if editing {
            let blue = Rgba(26, 115, 232, 255);
            for (x, y, ww, hh) in [(ux, TAB_H + 5.0, uw, 2.0), (ux, TAB_H + 29.0, uw, 2.0), (ux, TAB_H + 5.0, 2.0, 26.0), (ux + uw - 2.0, TAB_H + 5.0, 2.0, 26.0)] {
                cv.fill(x, y, ww, hh, blue, full);
            }
        }
        let text = self.edit.clone().unwrap_or_else(|| tab.url().to_string());
        let clip = Clip { x0: ux as i32 + 4, y0: TAB_H as i32, x1: (ux + uw) as i32 - 4, y1: TOP as i32 };
        let tw = self.painter.text(&mut cv, &self.fonts, ux + 10.0, TAB_H + 23.0, 14.0, 0, Rgba(32, 33, 36, 255), &text, clip);
        if editing {
            let c = if self.edit_fresh { Rgba(26, 115, 232, 60) } else { Rgba(32, 33, 36, 255) };
            if self.edit_fresh {
                cv.fill(ux + 9.0, TAB_H + 9.0, tw + 2.0, 18.0, c, clip);
            } else {
                cv.fill(ux + 10.0 + tw + 1.0, TAB_H + 9.0, 1.5, 18.0, c, clip);
            }
        }
        let bx = ux + uw + 10.0;
        cv.fill(bx, TAB_H + 5.0, 104.0, 26.0, Rgba(232, 240, 254, 255), full);
        self.painter.text(&mut cv, &self.fonts, bx + 12.0, TAB_H + 23.0, 13.0, 1, Rgba(25, 103, 210, 255), "Hibernate", full);
        // Status bar.
        let sy = h as f32 - STATUS_H;
        cv.fill(0.0, sy, w as f32, STATUS_H, Rgba(241, 243, 244, 255), full);
        let status = match &self.hover {
            Some(link) => link.clone(),
            None => self.status_line(),
        };
        let status = self.fit(&status, 12.0, w as f32 - 16.0);
        self.painter.text(&mut cv, &self.fonts, 8.0, sy + 15.0, 12.0, 0, Rgba(60, 64, 67, 255), &status, full);
    }

    fn status_line(&self) -> String {
        if !self.status.is_empty() {
            return self.status.clone();
        }
        let tab = &self.tabs[self.active];
        let mut parts = Vec::new();
        match &tab.state {
            State::Live(a) => {
                parts.push(format!("slot {}", a.slot()));
                parts.push(format!("arena {}", mb(a.used())));
                if let Some(p) = tab.page() {
                    let page = unsafe { &*p };
                    if page.js_heap() > 0 {
                        parts.push(format!("js heap {}", mb(page.js_heap())));
                    }
                    if page.loading() {
                        parts.push(format!("loading ({} pending)", page.requests.len()));
                    }
                    if page.js_errors > 0 {
                        parts.push(format!("{} js errors", page.js_errors));
                    }
                    if page.revives > 0 {
                        parts.push(format!("{} revives", page.revives));
                    }
                }
            }
            State::Asleep(h) => parts.push(format!("hibernated (slot {})", h.slot())),
            State::Unloaded => parts.push("unloaded".into()),
        }
        let asleep = self.tabs.iter().filter(|t| matches!(t.state, State::Asleep(_))).count();
        parts.push(format!("{} tabs, {asleep} hibernated", self.tabs.len()));
        if !tab.note.is_empty() {
            parts.push(tab.note.clone());
        }
        parts.join("  |  ")
    }
}

fn normalize_url(input: &str) -> String {
    let s = input.trim();
    if s.contains("://") || s.starts_with("about:") || s.starts_with("file:") {
        s.to_string()
    } else if s.contains('.') && !s.contains(' ') {
        format!("https://{s}")
    } else {
        let q: String = url::form_urlencoded::byte_serialize(s.as_bytes()).collect();
        format!("https://html.duckduckgo.com/html/?q={q}")
    }
}

fn data_dir() -> PathBuf {
    let base = std::env::var_os("SARKO_DATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("sarko")))
        .unwrap_or_else(|| PathBuf::from(".sarko"));
    let _ = std::fs::create_dir_all(&base);
    base
}

fn main() {
    let mut window = Window::new("sarko", 1200, 820, WindowOptions { resize: true, ..WindowOptions::default() })
        .expect("cannot open window");
    window.set_target_fps(60);
    let input = Rc::new(RefCell::new(Input { chars: Vec::new() }));
    window.set_input_callback(Box::new(CharSink(input.clone())));

    let idle_secs = std::env::var("SARKO_IDLE_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
    let mut app = App {
        tabs: Vec::new(),
        active: 0,
        next_id: 1,
        fetcher: net::Fetcher::new(),
        fonts: fonts::Fonts::load(),
        painter: Painter::new(),
        dir: data_dir(),
        edit: None,
        edit_fresh: false,
        w: 1200,
        h: 820,
        hover: None,
        status: String::new(),
        exiting: false,
        idle_after: Duration::from_secs(idle_secs),
    };
    let fresh = std::env::args().any(|a| a == "--fresh");
    if fresh || !app.restore_session() {
        app.new_tab(HOME);
    }
    for arg in std::env::args().skip(1).filter(|a| !a.starts_with("--")) {
        app.new_tab(&normalize_url(&arg));
    }

    let mut buf: Vec<u32> = Vec::new();
    let mut was_down = false;
    let mut last_mouse = (-1.0f32, -1.0f32);
    let mut needs_paint = true;

    while window.is_open() {
        let (w, h) = window.get_size();
        if w != app.w || h != app.h || buf.len() != w * h {
            app.w = w.max(1);
            app.h = h.max(1);
            buf = vec![0; app.w * app.h];
            needs_paint = true;
        }
        let ctrl = window.is_key_down(Key::LeftCtrl) || window.is_key_down(Key::RightCtrl);
        let shift = window.is_key_down(Key::LeftShift) || window.is_key_down(Key::RightShift);
        let alt = window.is_key_down(Key::LeftAlt) || window.is_key_down(Key::RightAlt);

        // Keyboard.
        let chars: Vec<u32> = std::mem::take(&mut input.borrow_mut().chars);
        for key in window.get_keys_pressed(KeyRepeat::Yes) {
            needs_paint = true;
            app.status.clear();
            if let Some(edit) = &mut app.edit {
                match key {
                    Key::Enter | Key::NumPadEnter => {
                        let url = normalize_url(edit);
                        app.edit = None;
                        if !url.is_empty() {
                            let i = app.active;
                            app.navigate(i, url);
                        }
                        continue;
                    }
                    Key::Escape => {
                        app.edit = None;
                        continue;
                    }
                    Key::Backspace => {
                        if app.edit_fresh {
                            edit.clear();
                        } else {
                            edit.pop();
                        }
                        app.edit_fresh = false;
                        continue;
                    }
                    _ => {}
                }
            }
            match key {
                Key::L if ctrl => {
                    app.edit = Some(app.tabs[app.active].url().to_string());
                    app.edit_fresh = true;
                }
                Key::T if ctrl => app.new_tab(HOME),
                Key::W if ctrl => app.close_tab(app.active),
                Key::Tab if ctrl => {
                    let n = app.tabs.len();
                    let next = if shift { (app.active + n - 1) % n } else { (app.active + 1) % n };
                    app.activate(next);
                }
                Key::H if ctrl && shift => app.sleep_background(),
                Key::H if ctrl => app.round_trip(),
                Key::F5 => {
                    let i = app.active;
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                }
                Key::Left if alt => {
                    let i = app.active;
                    if app.tabs[i].hist > 0 {
                        app.tabs[i].hist -= 1;
                        let url = app.tabs[i].url().to_string();
                        app.load(i, url, false);
                    }
                }
                Key::Right if alt => {
                    let i = app.active;
                    if app.tabs[i].hist + 1 < app.tabs[i].history.len() {
                        app.tabs[i].hist += 1;
                        let url = app.tabs[i].url().to_string();
                        app.load(i, url, false);
                    }
                }
                _ if app.edit.is_some() => {}
                Key::Down => app.scroll_by(40.0),
                Key::Up => app.scroll_by(-40.0),
                Key::PageDown | Key::Space => app.scroll_by(app.view().1 * 0.9),
                Key::PageUp => app.scroll_by(-app.view().1 * 0.9),
                Key::Home => app.scroll_by(-1e9),
                Key::End => app.scroll_by(1e9),
                _ => {}
            }
        }
        if let Some(edit) = &mut app.edit {
            for c in chars.into_iter().filter_map(char::from_u32).filter(|c| !c.is_control()) {
                if ctrl {
                    continue;
                }
                if app.edit_fresh {
                    edit.clear();
                    app.edit_fresh = false;
                }
                edit.push(c);
                needs_paint = true;
            }
        }

        // Mouse.
        let mouse = window.get_mouse_pos(MouseMode::Discard).unwrap_or((-1.0, -1.0));
        let down = window.get_mouse_down(MouseButton::Left);
        if down && !was_down {
            let (mx, my) = mouse;
            needs_paint = true;
            app.status.clear();
            if my < TAB_H {
                let (plus_x, rects) = app.tab_rects();
                if let Some(i) = rects.iter().position(|(x, tw)| mx >= *x && mx < x + tw) {
                    app.activate(i);
                } else if mx >= plus_x && mx < plus_x + 30.0 {
                    app.new_tab(HOME);
                }
            } else if my < TOP {
                let (ux, uw) = app.url_box();
                let i = app.active;
                if mx < 32.0 && app.tabs[i].hist > 0 {
                    app.tabs[i].hist -= 1;
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                } else if (32.0..60.0).contains(&mx) && app.tabs[i].hist + 1 < app.tabs[i].history.len() {
                    app.tabs[i].hist += 1;
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                } else if (60.0..90.0).contains(&mx) {
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                } else if mx >= ux && mx < ux + uw {
                    app.edit = Some(app.tabs[i].url().to_string());
                    app.edit_fresh = true;
                } else if mx >= ux + uw + 10.0 && mx < ux + uw + 114.0 {
                    app.round_trip();
                }
            } else if my < h as f32 - STATUS_H {
                app.edit = None;
                app.content_click(mx, my);
            }
        }
        was_down = down;
        if window.get_mouse_down(MouseButton::Middle) && mouse.1 < TAB_H {
            let (_, rects) = app.tab_rects();
            if let Some(i) = rects.iter().position(|(x, tw)| mouse.0 >= *x && mouse.0 < x + tw) {
                app.close_tab(i);
                needs_paint = true;
                while window.get_mouse_down(MouseButton::Middle) && window.is_open() {
                    window.update();
                }
            }
        }
        if mouse != last_mouse {
            last_mouse = mouse;
            let link = if mouse.1 >= TOP && mouse.1 < h as f32 - STATUS_H {
                app.tabs[app.active].page().and_then(|p| {
                    let page = unsafe { &*p };
                    page.link_at(mouse.0, mouse.1 - TOP + page.scroll)
                })
            } else {
                None
            };
            if link != app.hover {
                app.hover = link;
                needs_paint = true;
            }
        }
        if let Some((_, dy)) = window.get_scroll_wheel() {
            app.scroll_by(-dy * 5.0);
            needs_paint = true;
        }

        // Pages.
        if app.pump_network() {
            needs_paint = true;
        }
        if app.run_timers() {
            needs_paint = true;
        }
        app.page_nav_requests();
        if app.relayout_active() {
            needs_paint = true;
        }
        app.sync_titles();
        app.auto_sleep();
        if app.tabs[app.active].page().is_some_and(|p| unsafe { (*p).loading() }) {
            needs_paint = true; // keep the status bar fresh while loading
        }

        if needs_paint {
            app.draw(&mut buf);
            let title = format!("{} - sarko", app.tabs[app.active].title);
            window.set_title(&title);
            if window.update_with_buffer(&buf, app.w, app.h).is_err() {
                break;
            }
            needs_paint = false;
        } else {
            window.update();
        }
    }
    app.save_session();
}
