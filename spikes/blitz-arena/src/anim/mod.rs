//! Animation clock, CSS animation/transition events and settings (stream: animations).
//!
//! Stylo (via Blitz) already runs CSS animations and transitions: each resolve samples them at
//! the document's frame time, restyles only animated nodes (RESTYLE_SELF on their sets) and
//! damages layout only when an animated property needs it (transform and opacity are
//! paint-only). What sarko adds here:
//! - the clock: a document's frame time lives in its `BaseDocument` (inside the tab arena) and
//!   advances only while the tab is the active one, by the wall time between its resolves.
//!   Background and hibernated tabs are paused; a revived tab (any process) continues from the
//!   frame it was hibernated at. Tests swap the wall clock for a manual one.
//! - frames on demand: `render_content` asks for another frame only while
//!   `sarko_needs_frames` (a running or delayed animation/transition); idle pages cost nothing.
//! - events: after each resolve the document's animation sets are diffed against the previous
//!   frame (`Track`, inside the arena) and animationstart/iteration/end/cancel and
//!   transitionrun/start/end/cancel are dispatched to page JS by anim.js, which also
//!   implements document.timeline, getAnimations() and element.animate() on top of Stylo.
//! - `prefers-reduced-motion`: a process setting (`set_reduced_motion`), default from Windows'
//!   "Show animations in Windows" like Chromium; `SARKO_REDUCED_MOTION=0|1` overrides.

use crate::engine::{App, Root};
use crate::js;
use blitz_dom::BaseDocument;
use blitz_traits::time::Timestamp;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use style::animation::{AnimationState, KeyframesIterationState};
use style::selector_parser::PseudoElement;

pub mod damage;
pub mod presence;
pub mod throttle;
mod partial_check;
pub mod selftest;

/// Process clock state (system heap / exe image, never arena data): the tab that resolved
/// last and when. Only that tab's clock advances; any other tab starts at dt = 0.
struct Clock {
    manual: Option<Duration>,
    last: Option<(u64, Duration)>,
}

static CLOCK: Mutex<Clock> = Mutex::new(Clock { manual: None, last: None });
static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn clock() -> std::sync::MutexGuard<'static, Clock> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn wall(c: &Clock) -> Duration {
    c.manual.unwrap_or_else(|| T0.get_or_init(Instant::now).elapsed())
}

/// Tests: replace the wall clock with a manual one starting now (`advance` moves it).
pub fn use_manual_clock() {
    let mut c = clock();
    c.manual = Some(Duration::ZERO);
    c.last = None;
}

/// Move the manual clock forward (no-op on the wall clock).
pub fn advance(ms: u64) {
    if let Some(t) = clock().manual.as_mut() {
        *t += Duration::from_millis(ms);
    }
}

/// Stop advancing `tab`'s clock until its next resolve (hibernate, revive, tab switch).
pub fn pause(tab: u64) {
    let mut c = clock();
    if c.last.is_some_and(|(t, _)| t == tab) {
        c.last = None;
    }
}

/// Advance the document's frame time by the wall time since `tab`'s previous resolve and
/// restyle/relayout at it. Must run inside the tab's arena.
pub fn resolve(tab: u64, doc: &mut BaseDocument) {
    catch_up(tab, doc);
    doc.resolve_at_frame_time();
}

/// Advance the frame time without a resolve. Also run before a turn's page JS while nothing
/// animates: frames stop then, and an animation a forced style flush created at the last
/// frame's time was over (no paint, no events) by the next frame.
pub fn catch_up(tab: u64, doc: &mut BaseDocument) {
    let dt = {
        let mut c = clock();
        let now = wall(&c);
        let dt = match c.last {
            Some((t, at)) if t == tab => now.saturating_sub(at),
            _ => Duration::ZERO,
        };
        c.last = Some((tab, now));
        dt
    };
    if !dt.is_zero() {
        let t = doc.frame_time().since_origin() + dt;
        doc.set_frame_time(Timestamp::from_duration(t));
    }
}

/// Before a frame's resolve: record animations that a forced style flush created since the
/// last frame, so one that this resolve finishes and drops still gets its events.
pub fn note(r: &mut Root) {
    if r.doc.sarko_animations().sets.read().is_empty() {
        return;
    }
    for mut s in snapshot(&r.doc) {
        if !s.trans && !r.anim.seen.iter().any(|p| same(p, &s)) {
            s.state = PENDING;
            r.anim.seen.push(s);
        }
    }
}

/// Document timeline time in milliseconds (what document.timeline.currentTime reports).
pub fn timeline_ms(doc: &BaseDocument) -> f64 {
    (doc.frame_time() - doc.time_origin()).as_secs_f64() * 1000.0
}

// ---------------------------------------------------------------------------------------
// Events. `Track` lives in the Root (tab arena), so a revived tab does not re-fire events
// for animations that were already running. A Vec, not a HashMap: std's RandomState would
// hash differently in the reviving process.

#[derive(Default)]
pub struct Track {
    seen: Vec<Seen>,
}

#[derive(Clone, PartialEq)]
struct Seen {
    node: u64,
    pseudo: &'static str,
    /// true: transition (name = property), false: CSS animation (name = animation-name).
    trans: bool,
    name: String,
    /// Transitions: start time (a replaced transition is a new one). Animations: 0.
    start: f64,
    state: u8,
    iter: f64,
    /// Seconds: duration (one iteration) and delay.
    dur: f64,
    delay: f64,
    /// Timeline time (s) at which it ends (infinite: INFINITY), and its active duration.
    end: f64,
    total: f64,
}

const PENDING: u8 = 0;
const RUNNING: u8 = 1;
const PAUSED: u8 = 2;
const FINISHED: u8 = 3;

fn state(s: &AnimationState) -> u8 {
    match s {
        AnimationState::Pending => PENDING,
        AnimationState::Running => RUNNING,
        AnimationState::Paused(_) => PAUSED,
        AnimationState::Finished | AnimationState::Canceled => FINISHED,
    }
}

fn snapshot(doc: &BaseDocument) -> Vec<Seen> {
    let sets = doc.sarko_animations().sets.read();
    let mut out = Vec::new();
    for (key, set) in sets.iter() {
        let node = key.node.id() as u64;
        let pseudo = match key.pseudo_element {
            Some(PseudoElement::Before) => "::before",
            Some(PseudoElement::After) => "::after",
            Some(_) => "::other",
            None => "",
        };
        for a in set.animations.iter().filter(|a| a.state != AnimationState::Canceled) {
            let (iter, max) = match a.iteration_state {
                KeyframesIterationState::Finite(c, m) => (c, m),
                KeyframesIterationState::Infinite(c) => (c, f64::INFINITY),
            };
            // started_at is the start of the current iteration.
            let end = a.started_at + a.duration * (max - iter);
            out.push(Seen { node, pseudo, trans: false, name: a.name.to_string(), start: 0.0, state: state(&a.state), iter, dur: a.duration, delay: a.delay, end, total: a.duration * max });
        }
        for t in set.transitions.iter().filter(|t| t.state != AnimationState::Canceled) {
            let name = t.property_animation.property_id().name().into_owned();
            let dur = t.property_animation.duration;
            out.push(Seen { node, pseudo, trans: true, name, start: t.start_time, state: state(&t.state), iter: 0.0, dur, delay: t.delay, end: t.start_time + dur, total: dur });
        }
    }
    out
}

fn same(a: &Seen, b: &Seen) -> bool {
    a.node == b.node && a.pseudo == b.pseudo && a.trans == b.trans && a.name == b.name && a.start == b.start
}

/// One event: (node, type, name, elapsedTime seconds, pseudo).
type Event = (u64, &'static str, String, f64, &'static str);

/// Events implied by moving from `prev` to `cur` at timeline time `now` (s), in spec order per
/// animation.
fn diff(prev: &[Seen], cur: &[Seen], now: f64) -> Vec<Event> {
    let mut out = Vec::new();
    let mut ev = |s: &Seen, ty: &'static str, el: f64| out.push((s.node, ty, s.name.clone(), el, s.pseudo));
    for c in cur {
        // A finished animation that restarts (class re-added) counts as new.
        let p = prev.iter().find(|p| same(p, c)).filter(|p| !(p.state == FINISHED && c.state != FINISHED));
        let started = |s: u8| s == RUNNING || s == FINISHED;
        let lead = (-c.delay).max(0.0);
        // Finished entries stay while their set keeps them (fill: forwards): report once.
        let ended = c.state == FINISHED && p.is_none_or(|p| p.state != FINISHED);
        if c.trans {
            if p.is_none() {
                ev(c, "transitionrun", lead);
            }
            if started(c.state) && p.is_none_or(|p| !started(p.state)) {
                ev(c, "transitionstart", lead);
            }
            if ended {
                ev(c, "transitionend", c.total);
            }
        } else {
            if started(c.state) && p.is_none_or(|p| !started(p.state) && p.state != PAUSED) {
                ev(c, "animationstart", lead);
            }
            if let Some(p) = p {
                if c.iter > p.iter && c.state != FINISHED {
                    ev(c, "animationiteration", c.iter * c.dur);
                }
            }
            if ended {
                ev(c, "animationend", c.total);
            }
        }
    }
    // Gone: Stylo drops finished animations (without fill) and transitions in the same
    // resolve that finishes them, so a vanished one that reached its end time ended.
    // A finished animation that filled (and so stayed listed in getAnimations) left the set.
    for p in prev.iter().filter(|p| p.state == FINISHED && !p.trans && !cur.iter().any(|c| same(p, c))) {
        ev(p, "__sarko_gone", 0.0);
    }
    for p in prev.iter().filter(|p| p.state != FINISHED && !cur.iter().any(|c| same(p, c))) {
        match (p.trans, p.state != PAUSED && now >= p.end - 1e-6) {
            (true, true) => {
                if p.state == PENDING {
                    ev(p, "transitionstart", (-p.delay).max(0.0));
                }
                ev(p, "transitionend", p.total)
            }
            (false, true) => {
                if p.state == PENDING {
                    ev(p, "animationstart", (-p.delay).max(0.0));
                }
                ev(p, "animationend", p.total);
                ev(p, "__sarko_gone", 0.0);
            }
            (true, false) => ev(p, "transitioncancel", 0.0),
            (false, false) => ev(p, "animationcancel", 0.0),
        }
    }
    out
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Op 1162's reply: transitions first, then by node (the sets are a HashMap); a node's
/// animations keep their `animation-name` order. A finished transition is no longer listed.
fn listed(mut all: Vec<Seen>) -> String {
    all.retain(|s| !(s.trans && s.state == FINISHED) && !s.name.starts_with("__sarko_wa"));
    all.sort_by_key(|s| (!s.trans, s.node));
    let items: Vec<String> = all.iter().map(|s| format!("[{},{},\"{}\",\"{}\"]", s.node, s.trans, escape(&s.name), s.pseudo)).collect();
    format!("[{}]", items.join(","))
}

fn json(events: &[Event]) -> String {
    let mut s = String::from("[");
    for (i, (node, ty, name, el, pseudo)) in events.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let name = escape(name);
        s += &format!("[{node},\"{ty}\",\"{name}\",{el},\"{pseudo}\"]");
    }
    s.push(']');
    s
}

/// After a resolve: diff animation state, hand events and the timeline time to page JS, and
/// report whether another frame is needed. Must run inside the tab's arena.
pub fn after_frame(p: *mut Root) -> bool {
    // SAFETY: `p` is the live root of the arena we are running in (caller holds it).
    let r = unsafe { &mut *p };
    let doc: &BaseDocument = &r.doc;
    let needs = doc.sarko_needs_frames();
    let empty = doc.sarko_animations().sets.read().is_empty();
    if empty && r.anim.seen.is_empty() {
        return needs;
    }
    let cur = snapshot(doc);
    let events = diff(&r.anim.seen, &cur, timeline_ms(doc) / 1000.0);
    r.anim.seen = cur;
    // Page JS only when there are events: an engine entry per animated frame was ~1 ms of an
    // idle page's frame (Wikipedia's pulsating dot, 60 entries a second); anim.js reads the
    // time live between them.
    if r.js.has_ctx() && !events.is_empty() {
        let ctx = r.js.ctx as *mut js::Context;
        let t = timeline_ms(&r.doc);
        let s = json(&events);
        if crate::arena::outside(|| std::env::var_os("SARKO_ANIM_DEBUG").is_some()) {
            crate::arena::outside(|| log::info!(target: "anim", "anim {t:.0} ms: {s}"));
        }
        js::call(ctx, "__sarko_anim", t, Some(&s));
    }
    needs
}

// ---------------------------------------------------------------------------------------
// Web Animations (anim/effect.js, anim/waapi.js): page JS runs the timing model; Stylo
// interpolates and composites. Each animation's keyframes are an @keyframes rule in a
// document sheet no DOM node owns, and each target element carries sampler declarations
// (a paused `animation` whose delay encodes the effect's iteration progress) at Stylo's
// SMIL override level, so nothing shows up in the page's DOM or style attributes.

/// Ops 1160-1169 (animations; registry in CLAUDE.md).
pub fn native(p: *mut Root, op: i32, a: &[js::Arg]) -> js::Ret {
    // SAFETY: `p` is the live root of the arena the op runs in (jsdom::native contract).
    let doc = &mut unsafe { &mut *p }.doc;
    let none = js::Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        // (css): replace the @keyframes sheet of all live Web Animations.
        1160 => doc.sarko_set_anim_sheet(arg(0).str()),
        // (node, declarations): set or clear ("") an element's sampler declarations.
        1161 => {
            if let Some(n) = crate::jsdom::id_of(arg(0)).filter(|&n| doc.get_node(n).is_some()) {
                doc.sarko_set_anim_decls(n, arg(1).str());
            }
        }
        // (): getAnimations(). Flush style, then list the CSS animations and transitions as
        // [[node id, is transition, name, pseudo], ...]: no frame may have run since they started.
        1162 => {
            crate::webstd::fresh_style(doc);
            return js::Ret::Str(listed(snapshot(doc)));
        }
        _ => return js::Ret::Throw(format!("unknown native op {op}")),
    }
    js::Ret::Undef
}

// ---------------------------------------------------------------------------------------
// prefers-reduced-motion

/// Set the process-wide preference and re-evaluate media queries in every live tab.
pub fn set_reduced_motion(app: &mut App, on: bool) {
    if blitz_dom::SARKO_REDUCED_MOTION.swap(on, Relaxed) == on {
        return;
    }
    for t in &app.tabs {
        if let (Some(a), Some(r)) = (t.arena(), t.root()) {
            a.enter(|| r.doc.sarko_refresh_media());
        }
    }
    app.content_dirty = true;
}

/// Initial preference: `SARKO_REDUCED_MOTION=0|1`, else Windows' "Show animations" setting.
pub fn init_reduced_motion() {
    let on = match std::env::var("SARKO_REDUCED_MOTION").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => !os_animations_enabled(),
    };
    blitz_dom::SARKO_REDUCED_MOTION.store(on, Relaxed);
}

#[cfg(windows)]
fn os_animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
    let mut on: i32 = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to the pointer.
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut on as *mut i32 as *mut _, 0) };
    ok == 0 || on != 0
}

#[cfg(not(windows))]
fn os_animations_enabled() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(trans: bool, state: u8, iter: f64) -> Seen {
        Seen { node: 5, pseudo: "", trans, name: "x".into(), start: 0.0, state, iter, dur: 1.0, delay: 0.0, end: 1.0, total: 1.0 }
    }

    fn diff2(p: &[Seen], c: &[Seen]) -> Vec<Event> {
        diff(p, c, 0.5)
    }

    fn types(e: Vec<Event>) -> Vec<&'static str> {
        e.into_iter().map(|e| e.1).collect()
    }

    #[test]
    fn animation_events() {
        assert_eq!(types(diff2(&[], &[s(false, PENDING, 0.0)])), Vec::<&str>::new());
        assert_eq!(types(diff2(&[s(false, PENDING, 0.0)], &[s(false, RUNNING, 0.0)])), ["animationstart"]);
        assert_eq!(types(diff2(&[s(false, RUNNING, 0.0)], &[s(false, RUNNING, 1.0)])), ["animationiteration"]);
        assert_eq!(types(diff2(&[s(false, RUNNING, 1.0)], &[s(false, FINISHED, 1.0)])), ["animationend"]);
        assert_eq!(types(diff2(&[s(false, FINISHED, 1.0)], &[s(false, FINISHED, 1.0)])), Vec::<&str>::new());
        assert_eq!(types(diff2(&[s(false, RUNNING, 0.0)], &[])), ["animationcancel"]);
        assert_eq!(types(diff2(&[], &[s(false, FINISHED, 1.0)])), ["animationstart", "animationend"]);
        assert_eq!(types(diff2(&[s(false, RUNNING, 0.0)], &[s(false, PAUSED, 0.0)])), Vec::<&str>::new());
        assert_eq!(types(diff2(&[s(false, PAUSED, 0.0)], &[s(false, RUNNING, 0.0)])), Vec::<&str>::new());
    }

    #[test]
    fn transition_events() {
        assert_eq!(types(diff2(&[], &[s(true, PENDING, 0.0)])), ["transitionrun"]);
        assert_eq!(types(diff2(&[], &[s(true, RUNNING, 0.0)])), ["transitionrun", "transitionstart"]);
        assert_eq!(types(diff2(&[s(true, RUNNING, 0.0)], &[s(true, FINISHED, 0.0)])), ["transitionend"]);
        assert_eq!(types(diff2(&[s(true, RUNNING, 0.0)], &[])), ["transitioncancel"]);
        assert_eq!(types(diff2(&[s(true, FINISHED, 0.0)], &[])), Vec::<&str>::new());
        // Dropped by Stylo at its end time: ended, not canceled.
        assert_eq!(types(diff(&[s(true, RUNNING, 0.0)], &[], 1.0)), ["transitionend"]);
        assert_eq!(types(diff(&[s(false, RUNNING, 0.0)], &[], 1.0)), ["animationend", "__sarko_gone"]);
        assert_eq!(types(diff(&[s(false, FINISHED, 0.0)], &[], 1.0)), ["__sarko_gone"]);
        assert_eq!(types(diff(&[s(false, PAUSED, 0.0)], &[], 1.0)), ["animationcancel"]);
    }
}
