//! Scrolling the page without the engine (tasks/todo.md, "UI thread"): while a script runs, a
//! wheel turn goes from the window thread to the render thread, which redraws the retained
//! layers (render_layers.rs) at a new offset inside the painted band.
//!
//! - The engine says with each painted frame whether its page may move alone (`Page`: not with
//!   sticky boxes, fixed backgrounds or non-passive wheel listeners; `blockers` are the boxes
//!   that scroll by themselves). The render thread adds what only it knows (backdrops, popups,
//!   no layers) and publishes where a wheel turn may be taken (`set_hint`).
//! - `TARGET` is the whole distance ever scrolled this way (CSS px of the page). The engine
//!   applies the part it has not yet at its next turn, and each frame says how much it holds
//!   (`Page::acked`), so the render thread shows `TARGET - acked` on top of it and both end at
//!   the same place.
//!
//! Window thread, render thread and engine thread only exchange numbers here: nothing points
//! into an arena, and nothing in an arena depends on it (invariant 5).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// Boxes a page may have that scroll (or take the wheel) on their own; more: the engine
/// handles every wheel turn.
const MAX_BLOCKERS: usize = 32;

/// What the engine says about the page it painted.
#[derive(Clone, Default)]
pub struct Page {
    /// Its scroll, the largest it can be, CSS px; device px per CSS px.
    pub scroll: f64,
    pub max: f64,
    pub k: f64,
    /// How much of `TARGET` this scroll includes.
    pub acked: f64,
    /// x0, y0, x1, y1 in device px relative to the page region.
    pub blockers: Vec<[f32; 4]>,
}

/// Where a wheel turn may be taken (window device px).
pub struct Hint {
    pub rect: [f32; 4],
    pub blockers: Vec<[f32; 4]>,
}

static HINT: Mutex<Option<Hint>> = Mutex::new(None);
static TARGET: AtomicU64 = AtomicU64::new(0);
/// The last wheel point taken (window device px, two f32s).
static POINT: AtomicU64 = AtomicU64::new(0);
static TAKEN: AtomicU64 = AtomicU64::new(0);
static REDRAWS: AtomicU64 = AtomicU64::new(0);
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

pub(crate) fn set_hint(hint: Option<Hint>) {
    *lock(&HINT) = hint;
}

/// The window thread: a wheel turn of `dy` CSS px at device point (x, y). True if the render
/// thread scrolls it (the engine then takes it from `target`); false: it is the engine's.
pub fn wheel(x: f32, y: f32, dy: f64) -> bool {
    let inside = |r: &[f32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
    if !lock(&HINT).as_ref().is_some_and(|h| inside(&h.rect) && !h.blockers.iter().any(inside)) {
        return false;
    }
    // The window thread is the only writer.
    TARGET.store((target() + dy).to_bits(), Relaxed);
    POINT.store((x.to_bits() as u64) << 32 | y.to_bits() as u64, Relaxed);
    TAKEN.fetch_add(1, Relaxed);
    wake();
    true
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

/// The active tab's page as just painted; None if it may not be moved without the engine.
/// `acked`: see `Page`.
// ponytail: walks every node per painted frame (a few hundred us on large pages); keep a count
// of sticky and scrolling boxes in style resolution if it shows in a profile.
pub fn page(app: &crate::engine::App, acked: f64) -> Option<Page> {
    use blitz_dom::local_name;
    use style::properties::longhands::position::computed_value::T as Position;
    use style::properties::longhands::background_attachment::single_value::computed_value::T as Attachment;
    use style::values::computed::Overflow;
    let tab = app.tabs.get(app.active)?;
    let (arena, root) = (tab.arena()?, tab.root()?);
    let doc = &root.doc;
    let k = doc.viewport().scale_f64();
    // Collected on the stack: nothing may allocate in the arena for this.
    let mut boxes = [[0f32; 4]; MAX_BLOCKERS];
    let mut n = 0;
    let max = arena.enter(|| {
        if root.js.has_ctx() && crate::js::call(root.js.ctx as *mut _, "__sarko_wheel_blocking", 0.0, None) != 0.0 {
            return None;
        }
        let html = doc.try_root_element()?;
        for (_, node) in doc.tree().iter() {
            let Some(el) = node.element_data() else { continue };
            let Some(style) = node.primary_styles() else { continue };
            if style.get_box().position == Position::Sticky || style.get_background().background_attachment.0.iter().any(|a| *a == Attachment::Fixed) {
                return None;
            }
            let layout = node.final_layout();
            let scrolls = |o: Overflow, more: f32| matches!(o, Overflow::Auto | Overflow::Scroll) && more > 0.5;
            // The root's and a propagating body's overflow is the viewport's.
            let viewport = node.id == html.id || el.name.local == local_name!("body");
            let own = matches!(el.name.local, local_name!("iframe") | local_name!("textarea") | local_name!("select"))
                || (!viewport && (scrolls(style.get_box().overflow_y, layout.scroll_height()) || scrolls(style.get_box().overflow_x, layout.scroll_width())));
            if own {
                let Some(r) = doc.get_client_bounding_rect(node.id).filter(|r| r.width > 0.0 && r.height > 0.0) else { continue };
                *boxes.get_mut(n)? = [r.x * k, r.y * k, (r.x + r.width) * k, (r.y + r.height) * k].map(|v| v as f32);
                n += 1;
            }
        }
        let view = doc.viewport().window_size.1 as f64 / k;
        Some((html.final_layout().size.height.max(html.scroll_height()) as f64 - view).max(0.0))
    })?;
    Some(Page { scroll: root.scroll, max, k, acked, blockers: boxes[..n].to_vec() })
}
