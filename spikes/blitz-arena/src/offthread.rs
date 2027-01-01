//! Scrolling the page without the engine (tasks/todo.md, "UI thread"): while a script runs, a
//! wheel turn goes from the window thread to the render thread, which redraws the retained
//! layers (render_layers.rs) at a new offset inside the painted band.
//!
//! - The engine says with each painted frame whether and how far its page may move alone
//!   (`Page`: not with fixed backgrounds; only until a sticky box sticks or unsticks; `blockers`
//!   are the boxes that scroll by themselves). The render thread adds what only it knows
//!   (backdrops over scrolled content, popups, no layers) and publishes where a wheel turn may
//!   be taken (`set_hint`).
//! - With non-passive wheel listeners (`blocking`) a turn goes to the engine first, so the page
//!   can cancel it; only if the engine does not take it within `WAIT` is it scrolled alone, and
//!   then the page cannot cancel it any more (Chrome's intervention).
//! - `TARGET` is the whole distance ever scrolled this way (CSS px of the page). The engine
//!   applies the part it has not yet at its next turn, and each frame says how much it holds
//!   (`Page::acked`), so the render thread shows `TARGET - acked` on top of it and both end at
//!   the same place.
//! - Keyboard scrolling keys go to the engine first too (the page may cancel them); only after
//!   `WAIT`, and only with nothing focused, the window thread scrolls them. The page's scrollbar
//!   is the window thread's whenever the page may be scrolled alone. Both move the viewport
//!   (`VIEW`, part of `TARGET`), not what is under the pointer.
//! - A wheel turn or key the engine let wait that could not be scrolled is reported once per
//!   reason to the log and telemetry (`refused`).
//!
//! - A page in a content process (remote.rs) is moved the same way: its process says `Page` with
//!   each frame (`Msg::Moves`) and is told what was scrolled ahead of it (`Msg::Alone`). The
//!   browser's own thread is never the busy one then, so that thread does the waiting: a turn or
//!   key the process has not answered (`Msg::Took`) within `WAIT` makes it scroll the next ones
//!   here (`App::remote_busy`).
//!
//! Window thread, render thread and engine thread only exchange numbers here: nothing points
//! into an arena, and nothing in an arena depends on it (invariant 5).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Boxes a page may have that scroll (or take the wheel) on their own; more: the engine
/// handles every wheel turn.
pub(crate) const MAX_BLOCKERS: usize = 128;

/// How long a wheel turn waits for a page that may cancel it.
pub const WAIT: Duration = Duration::from_millis(100);

/// What the engine says about the page it painted.
#[derive(Clone, Default)]
pub struct Page {
    /// Its scroll, the largest it can be, CSS px; device px per CSS px.
    pub scroll: f64,
    pub max: f64,
    pub k: f64,
    /// How much of `TARGET` this scroll includes.
    pub acked: f64,
    /// The scroll range it may move in alone (sticky boxes), CSS px.
    pub range: (f64, f64),
    /// Non-passive wheel listeners.
    pub blocking: bool,
    /// x0, y0, x1, y1 in device px relative to the page region.
    pub blockers: Vec<[f32; 4]>,
    /// A PageDown, CSS px of the page.
    pub step: f64,
    pub bar: Option<Bar>,
}

/// The page's scrollbar, window device px: its left edge, the track's top, the thumb's height
/// and how far the thumb travels.
#[derive(Clone, Copy, Default)]
pub struct Bar {
    pub x: f32,
    pub top: f32,
    pub thumb: f32,
    pub travel: f32,
}

/// Where a wheel turn may be taken (window device px).
pub struct Hint {
    pub rect: [f32; 4],
    pub blockers: Vec<[f32; 4]>,
    pub blocking: bool,
    pub scroll: f64,
    pub max: f64,
    pub acked: f64,
    pub step: f64,
    pub bar: Option<Bar>,
}

/// Or why the page may not be moved.
static HINT: Mutex<Result<Hint, &'static str>> = Mutex::new(Err("no-frame"));
/// The part of `TARGET` that scrolls the viewport (keys, scrollbar). Written under `HINT`.
static VIEW: AtomicU64 = AtomicU64::new(0);
/// No element has the keyboard (browser.rs, every turn).
static KEYS: AtomicBool = AtomicBool::new(false);
/// Scroll keys already scrolled that the engine has still to see, by key code.
static SKIP: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Scrollbar drag: pointer y and page scroll at the press.
static DRAG: Mutex<Option<(f32, f64)>> = Mutex::new(None);
static DRAGGING: AtomicBool = AtomicBool::new(false);
/// When a turn last had to be taken from a busy page.
static STALL: Mutex<Option<Instant>> = Mutex::new(None);
static REPORTED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
static TARGET: AtomicU64 = AtomicU64::new(0);
/// The last wheel point taken (window device px, two f32s).
static POINT: AtomicU64 = AtomicU64::new(0);
static TAKEN: AtomicU64 = AtomicU64::new(0);
static REDRAWS: AtomicU64 = AtomicU64::new(0);
/// A turn was taken from a page that had not handled it in time.
static FORCED: AtomicBool = AtomicBool::new(false);
/// Wakes the render thread.
static WAKE: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn set_wake(wake: Option<Box<dyn Fn() + Send>>) {
    *lock(&WAKE) = wake;
}

/// Wake the render thread (a wheel turn here, a press: src/press.rs).
pub(crate) fn wake() {
    if let Some(wake) = lock(&WAKE).as_ref() {
        wake();
    }
}

pub(crate) fn set_hint(hint: Result<Hint, &'static str>) {
    *lock(&HINT) = hint;
}

/// The window thread: a wheel turn of `dy` CSS px at device point (x, y). True if the render
/// thread scrolls it (the engine then takes it from `target`); false: it is the engine's.
/// `waited`: the engine did not take this turn within `WAIT`.
pub fn wheel(x: f32, y: f32, dy: f64, waited: bool) -> bool {
    let inside = |r: &[f32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
    let blocking = {
        let hint = lock(&HINT);
        let blocking = match hint.as_ref() {
            Ok(h) if inside(&h.rect) && !h.blockers.iter().any(inside) && (waited || !h.blocking) => h.blocking,
            _ => return false,
        };
        TARGET.store((target() + dy).to_bits(), Relaxed); // under `HINT`, as `view_by`
        blocking
    };
    if blocking {
        FORCED.store(true, Relaxed);
    }
    POINT.store((x.to_bits() as u64) << 32 | y.to_bits() as u64, Relaxed);
    TAKEN.fetch_add(1, Relaxed);
    wake();
    true
}

/// Why a turn at (x, y) that the engine let wait is not scrolled.
pub fn refusal(x: f32, y: f32) -> &'static str {
    let inside = |r: &[f32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
    match lock(&HINT).as_ref() {
        Err(why) => why,
        Ok(h) if !inside(&h.rect) => "outside-page",
        Ok(h) if h.blockers.iter().any(inside) => "nested-scroller",
        Ok(_) => "",
    }
}

/// Why nothing may be moved right now ("" if something may).
pub fn why() -> &'static str {
    lock(&HINT).as_ref().err().copied().unwrap_or("")
}

/// Log and count `why` once a run: what the owner's telemetry says about pages that freeze.
pub fn refused(why: &'static str) {
    let mut seen = lock(&REPORTED);
    if !why.is_empty() && why != "nothing-to-scroll" && !seen.contains(&why) {
        seen.push(why);
        log::info!(target: "ui", "busy page not scrolled off the main thread: {why}");
        crate::stats::event("session", None, None, Some(&format!("noscroll {why}")));
    }
}

/// A page was too busy to take a turn in the last half minute: the painted band is taller then
/// (render_layers.rs).
pub(crate) fn stalled_recently() -> bool {
    lock(&STALL).is_some_and(|t| t.elapsed() < Duration::from_secs(30))
}

pub fn stalled() {
    *lock(&STALL) = Some(Instant::now());
}

/// Where the shown page is heading, CSS px.
fn heading(h: &Hint) -> f64 {
    (h.scroll + target() - h.acked).clamp(0.0, h.max.max(0.0))
}

/// Scroll the viewport by `to(hint, heading)`, kept inside the page.
fn view_by(h: &Hint, to: f64) {
    let from = heading(h);
    let d = to.clamp(0.0, h.max.max(0.0)) - from;
    if d != 0.0 {
        VIEW.store((f64::from_bits(VIEW.load(Relaxed)) + d).to_bits(), Relaxed);
        TARGET.store((target() + d).to_bits(), Relaxed);
        TAKEN.fetch_add(1, Relaxed);
        wake();
    }
}

/// The engine: the whole distance, and the part of it that moves the viewport.
pub fn totals() -> (f64, f64) {
    let _writers = lock(&HINT);
    (target(), f64::from_bits(VIEW.load(Relaxed)))
}

pub fn set_keys(free: bool) {
    KEYS.store(free, Relaxed);
}

/// A scrolling key the engine let wait: scrolled here if it can be. `code` lets the engine
/// know not to scroll it again (`claim`).
#[derive(Clone, Copy)]
pub enum Step {
    Line(f64),
    Page(f64),
    End(f64),
}

pub fn key(code: u32, step: Step) -> bool {
    if !KEYS.load(Relaxed) || !press(step) {
        return false;
    }
    lock(&SKIP).push(code);
    true
}

/// Scroll the viewport by a key's step, if the page may be moved.
pub fn press(step: Step) -> bool {
    let hint = lock(&HINT);
    let Ok(h) = hint.as_ref() else { return false };
    let from = heading(h);
    view_by(h, match step {
        Step::Line(sign) => from + sign * 40.0,
        Step::Page(sign) => from + sign * h.step,
        Step::End(sign) => if sign < 0.0 { 0.0 } else { h.max },
    });
    true
}

/// The engine: whether this key press was scrolled already.
pub fn claim(code: u32) -> bool {
    let mut skip = lock(&SKIP);
    skip.iter().position(|&c| c == code).map(|i| skip.remove(i)).is_some()
}

/// A left press at (x, y): true if it is on the scrollbar of a page that may move alone.
pub fn bar_down(x: f32, y: f32) -> bool {
    let hint = lock(&HINT);
    let Ok(h) = hint.as_ref() else { return false };
    let Some(b) = h.bar.filter(|b| x >= b.x && x < h.rect[2] && y >= h.rect[1] && y < h.rect[3] && h.max > 0.0) else { return false };
    // A menu over it, or a scroller that reaches the edge: the engine's press.
    if h.blockers.iter().any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]) {
        return false;
    }
    let at = heading(h);
    let thumb = b.top + b.travel * (at / h.max) as f32;
    if y >= thumb && y < thumb + b.thumb {
        *lock(&DRAG) = Some((y, at));
        DRAGGING.store(true, Relaxed);
    } else {
        view_by(h, at + if y < thumb { -h.step } else { h.step });
    }
    true
}

pub fn bar_move(y: f32) {
    let Some((y0, s0)) = *lock(&DRAG) else { return };
    let hint = lock(&HINT);
    let Ok(h) = hint.as_ref() else { return };
    if let Some(b) = h.bar {
        view_by(h, s0 + (y - y0) as f64 * h.max / b.travel.max(1.0) as f64);
    }
}

pub fn bar_up() {
    *lock(&DRAG) = None;
    DRAGGING.store(false, Relaxed);
}

/// A point on the scroll thumb as shown (window device px), for the scroll test.
pub fn thumb() -> Option<(f32, f32)> {
    let hint = lock(&HINT);
    let h = hint.as_ref().ok()?;
    let b = h.bar.filter(|_| h.max > 0.0)?;
    Some(((b.x + h.rect[2]) / 2.0, b.top + b.travel * (heading(h) / h.max) as f32 + b.thumb / 2.0))
}

/// The thumb is held (it is drawn darker).
pub(crate) fn dragging() -> bool {
    DRAGGING.load(Relaxed)
}

/// Whether a turn taken since the last call was one its page could have cancelled.
pub fn take_forced() -> bool {
    FORCED.swap(false, Relaxed)
}

pub fn target() -> f64 {
    f64::from_bits(TARGET.load(Relaxed))
}

/// Where the last turn taken was (window device px).
pub fn point() -> (f32, f32) {
    let p = POINT.load(Relaxed);
    (f32::from_bits((p >> 32) as u32), f32::from_bits(p as u32))
}

pub(crate) fn redrawn() {
    REDRAWS.fetch_add(1, Relaxed);
}

/// (wheel turns taken, frames the render thread redrew for them).
pub fn counts() -> (u64, u64) {
    (TAKEN.load(Relaxed), REDRAWS.load(Relaxed))
}

/// Why a page of a content process may not move alone: its words (untrusted) as ours.
fn known(why: &str) -> &'static str {
    ["no-document", "fixed-background", "too-many-scrollers", "wheel-listener-nothing-to-scroll", "nothing-to-scroll", "no-layers"].into_iter().find(|w| *w == why).unwrap_or("page-process")
}

impl Page {
    /// A content process's side (ipc/content.rs): the page it just painted, for its broker. `got`:
    /// how much of what was scrolled without it (`Msg::Alone`) it has applied.
    pub(crate) fn tell(page: &Result<Page, &'static str>, got: f64, app: &crate::engine::App) -> crate::ipc::Msg {
        let at = app.scroll_info(0).map_or([0.0; 3], |s| [s.pos, s.max, s.view]);
        Self::message(page, got, at, app.page_has_focus())
    }

    fn message(page: &Result<Page, &'static str>, got: f64, at: [f64; 3], focus: bool) -> crate::ipc::Msg {
        let (why, p) = match page {
            Ok(p) => (String::new(), p.clone()),
            Err(why) => (why.to_string(), Page::default()),
        };
        crate::ipc::Msg::Moves { why, got, at, n: [p.scroll, p.max, p.k, p.range.0, p.range.1, p.step], flags: p.blocking as u8 | (focus as u8) << 1, blockers: p.blockers }
    }

    /// The broker's side of `tell`. The numbers are untrusted: they only ever move this page's
    /// own layers, and must not be able to panic a clamp.
    pub(crate) fn told(why: &str, n: [f64; 6], flags: u8, blockers: Vec<[f32; 4]>) -> Result<Page, &'static str> {
        if !why.is_empty() {
            return Err(known(why));
        }
        let [scroll, max, k, lo, hi, step] = n;
        // Without sticky boxes the range has no end.
        let (lo, hi) = (lo.max(-1e9), hi.min(1e9));
        let sane = [scroll, max, k, step].iter().all(|v| v.is_finite() && v.abs() < 1e9) && blockers.iter().flatten().all(|v| v.is_finite()) && max >= 0.0 && (0.05..=50.0).contains(&k) && lo <= scroll && scroll <= hi;
        if !sane {
            return Err("page-process");
        }
        Ok(Page { scroll, max, k, acked: 0.0, range: (lo, hi), blocking: flags & 1 != 0, blockers, step, bar: None })
    }
}

/// The active tab's page as just painted; None if it may not be moved without the engine.
/// `acked`: see `Page`.
pub fn page(app: &crate::engine::App, scrollbar: Option<(f32, f32, f32, f32, f32, f64)>, acked: f64) -> Result<Page, &'static str> {
    use blitz_dom::local_name;
    use style::properties::longhands::position::computed_value::T as Position;
    use style::properties::longhands::background_attachment::single_value::computed_value::T as Attachment;
    use style::values::computed::Overflow;
    use style::properties::longhands::visibility::computed_value::T as Visibility;
    let s = app.scale() as f32;
    let bar = scrollbar.map(|(x, top, track, _, thumb, _)| Bar { x: x * s, top: top * s, thumb: thumb * s, travel: (track - thumb) * s });
    if let Some((page, missing)) = app.remote_moves() {
        return page.map(|p| Page { acked: acked - missing, bar, ..p });
    }
    let Some((arena, root)) = app.tabs.get(app.active).and_then(|t| t.arena().zip(t.root())) else { return Err("no-document") };
    let doc = &root.doc;
    let k = doc.viewport().scale_f64();
    // Collected on the stack: nothing may allocate in the arena for this.
    let mut boxes = [[0f32; 4]; MAX_BLOCKERS];
    let mut n = 0;
    let (max, blocking, slack) = arena.enter(|| {
        let blocking = root.js.has_ctx() && crate::js::call(root.js.ctx as *mut _, "__sarko_wheel_blocking", 0.0, None) != 0.0;
        let html = doc.try_root_element().ok_or("no-document")?;
        for node in doc.sarko_scroll_boxes() {
            let Some(el) = node.element_data() else { continue };
            let Some(style) = node.primary_styles() else { continue };
            if style.get_background().background_attachment.0.iter().any(|a| *a == Attachment::Fixed) {
                return Err("fixed-background");
            }
            // A hidden menu or drawer takes no wheel.
            if style.get_inherited_box().visibility != Visibility::Visible {
                continue;
            }
            let layout = node.final_layout();
            let scrolls = |o: Overflow, more: f32| matches!(o, Overflow::Auto | Overflow::Scroll) && more > 0.5;
            // The root's and a propagating body's overflow is the viewport's.
            let viewport = node.id == html.id || el.name.local == local_name!("body");
            let own = matches!(el.name.local, local_name!("iframe") | local_name!("textarea") | local_name!("select"))
                // A sideways carousel passes a vertical turn on to the page.
                || (!viewport && scrolls(style.get_box().overflow_y, layout.scroll_height()));
            if own {
                let Some(r) = doc.get_client_bounding_rect(node.id).filter(|r| r.width > 0.0 && r.height > 0.0) else { continue };
                *boxes.get_mut(n).ok_or("too-many-scrollers")? = [r.x * k, r.y * k, (r.x + r.width) * k, (r.y + r.height) * k].map(|v| v as f32);
                n += 1;
            }
        }
        let view = doc.viewport().window_size.1 as f64 / k;
        let max = (html.final_layout().size.height.max(html.scroll_height()) as f64 - view).max(0.0);
        Ok::<_, &'static str>((max, blocking, doc.sarko_sticky_slack()))
    })?;
    // A page that cancels the wheel and has nothing to scroll (a map) keeps every turn.
    if blocking && max <= 0.0 {
        return Err("wheel-listener-nothing-to-scroll");
    }
    if max <= 0.0 {
        return Err("nothing-to-scroll");
    }
    let range = (root.scroll - slack.0 as f64, root.scroll + slack.1 as f64);
    // As the engine's PageDown (browser.rs).
    let step = app.view().1 as f64 / app.zoom() as f64 * 0.9;
    Ok(Page { scroll: root.scroll, max, k, acked, range, blocking, blockers: boxes[..n].to_vec(), step, bar })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::Msg;

    /// What `page` walks instead of the whole document: every box that scrolls, also one that
    /// starts to after load, and nothing of a page without any.
    #[test]
    fn the_style_pass_lists_the_scroll_boxes() {
        let html = "<style>.s { overflow: auto } .f::before { content: 'x'; background-attachment: fixed }</style><p>x</p><div id=a class=s>x</div><div id=b>x</div><div class=f>x</div><textarea></textarea>";
        let mut doc = blitz_html::HtmlDocument::from_html(html, blitz_dom::DocumentConfig::default());
        doc.resolve_at_time_origin();
        // The ::before is listed with its element.
        assert_eq!(doc.sarko_scroll_boxes().count(), 4);
        let b = doc.query_selector("#b").unwrap().expect("b");
        doc.mutate().set_attribute(b, blitz_dom::qual_name!("class"), "s");
        doc.resolve_at_time_origin();
        assert!(doc.sarko_scroll_boxes().any(|n| n.id == b));
        doc.mutate().remove_and_drop_node(b);
        assert!(!doc.sarko_scroll_boxes().any(|n| n.id == b));
    }

    #[test]
    fn a_page_crosses_processes() {
        let p = Page { scroll: 50.0, max: 900.0, k: 1.25, range: (0.0, 200.0), blocking: true, blockers: vec![[1.0, 2.0, 3.0, 4.0]], step: 600.0, ..Default::default() };
        let Msg::Moves { why, got, n, flags, blockers, .. } = Page::message(&Ok(p), 7.0, [0.0; 3], true) else { panic!() };
        assert_eq!((got, flags), (7.0, 3));
        let q = Page::told(&why, n, flags, blockers).unwrap();
        assert_eq!((q.scroll, q.max, q.k, q.range, q.blocking, q.blockers.len(), q.step), (50.0, 900.0, 1.25, (0.0, 200.0), true, 1, 600.0));
        assert_eq!(Page::told("fixed-background", n, 0, Vec::new()).err(), Some("fixed-background"));
        assert_eq!(Page::told("<made up>", n, 0, Vec::new()).err(), Some("page-process"));
        // Numbers that would panic a clamp, or move nothing sensible.
        for bad in [[f64::NAN, 900.0, 1.0, 0.0, 9.0, 1.0], [50.0, -1.0, 1.0, 0.0, 90.0, 1.0], [50.0, 900.0, 0.0, 0.0, 90.0, 1.0], [50.0, 900.0, 1.0, 90.0, 0.0, 1.0], [50.0, f64::INFINITY, 1.0, 0.0, 90.0, 1.0]] {
            assert!(Page::told("", bad, 0, Vec::new()).is_err(), "{bad:?}");
        }
        assert!(Page::told("", [50.0, 900.0, 1.0, f64::NAN, f64::NAN, 1.0], 0, Vec::new()).is_ok_and(|p| p.range == (-1e9, 1e9)));
        assert!(Page::told("", [50.0, 900.0, 1.0, f64::NEG_INFINITY, f64::INFINITY, 1.0], 0, Vec::new()).is_ok_and(|p| p.range == (-1e9, 1e9)));
        assert!(Page::told("", n, 0, vec![[f32::NAN; 4]]).is_err());
    }
}
