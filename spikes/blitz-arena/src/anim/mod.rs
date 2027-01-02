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
use style::animation::{Animation, AnimationState, KeyframesIterationState, SarkoControl, SarkoScript, Transition};
use style::properties::longhands::{animation_direction::single_value::SpecifiedValue as Direction, animation_fill_mode::single_value::SpecifiedValue as Fill};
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

/// Before a frame's resolve: record animations and transitions that a forced style flush created since the
/// last frame, so one that this resolve finishes and drops still gets its events.
pub fn note(r: &mut Root) {
    if r.doc.sarko_animations().sets.read().is_empty() || r.anim.stamp == Some(stamp(&r.doc)) {
        return;
    }
    let mut new: Vec<Seen> = snapshot(&r.doc).into_iter().filter(|s| find(&r.anim.seen, s).is_none()).collect();
    if !new.is_empty() {
        new.iter_mut().for_each(|s| (s.phase, s.fresh) = (BEFORE, true));
        r.anim.stamp = None;
        r.anim.seen.append(&mut new);
        r.anim.seen.sort_by_key(|s| s.node);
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
    /// What `seen` was made from (`stamp`): most frames change no phase, and a page may keep
    /// thousands of finished animations. None: `seen` has changed since.
    stamp: Option<u64>,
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
    /// BEFORE, ACTIVE or AFTER.
    phase: u8,
    paused: bool,
    /// Script decides its time (`control`).
    held: bool,
    /// Script canceled it since the last frame.
    canceled: bool,
    /// Started since the last frame: no event sent yet (`note`).
    fresh: bool,
    iter: f64,
    /// Seconds into the active interval, which (unless paused) began at timeline time `zero`.
    active: f64,
    zero: f64,
    /// Seconds: duration (one iteration) and delay.
    dur: f64,
    delay: f64,
    /// Timeline time (s) at which it ends (infinite: INFINITY), and its active duration.
    end: f64,
    total: f64,
}

const BEFORE: u8 = 0;
const ACTIVE: u8 = 1;
const AFTER: u8 = 2;

/// The phase of an animation whose (last) iteration ends at progress `end`.
fn phase(s: &AnimationState, end: f64) -> u8 {
    match *s {
        AnimationState::Pending => BEFORE,
        AnimationState::Paused(p) if p < 0.0 => BEFORE,
        AnimationState::Paused(p) if p >= end => AFTER,
        AnimationState::Running | AnimationState::Paused(_) => ACTIVE,
        AnimationState::Finished | AnimationState::Canceled => AFTER,
    }
}

/// The state as css.js reads it (op 1164).
fn state(s: &AnimationState) -> u8 {
    match s {
        AnimationState::Pending => 0,
        AnimationState::Running => 1,
        AnimationState::Paused(_) => 2,
        AnimationState::Finished | AnimationState::Canceled => 3,
    }
}

fn pseudo_name(pseudo: &Option<PseudoElement>) -> &'static str {
    match pseudo {
        Some(PseudoElement::Before) => "::before",
        Some(PseudoElement::After) => "::after",
        Some(_) => "::other",
        None => "",
    }
}

/// A hash of all in `snapshot` that makes events, in any order of the sets.
fn stamp(doc: &BaseDocument) -> u64 {
    let mut sum = 0u64;
    let mut add = |parts: [u64; 4]| sum = sum.wrapping_add(parts.iter().fold(0, |h: u64, p| (h.rotate_left(5) ^ p).wrapping_mul(0x517c_c1b7_2722_0a95)));
    for (key, set) in doc.sarko_animations().sets.read().iter() {
        let node = key.node.id() as u64 ^ (pseudo_name(&key.pseudo_element).len() as u64) << 60;
        for a in &set.animations {
            let (KeyframesIterationState::Finite(iter, _) | KeyframesIterationState::Infinite(iter)) = a.iteration_state;
            add([node, a.name.get_hash() as u64, iter.to_bits(), (phase(&a.state, 1.0) | state(&a.state) << 2 | (a.sarko_script as u8) << 4) as u64]);
        }
        for t in &set.transitions {
            add([node, t.start_time.to_bits(), t.property_animation.duration.to_bits(), (phase(&t.state, 1.0) | state(&t.state) << 2) as u64 | 1 << 32]);
        }
    }
    sum
}

/// The animations and transitions of the page, by node id (`find`).
fn snapshot(doc: &BaseDocument) -> Vec<Seen> {
    let sets = doc.sarko_animations().sets.read();
    let now = doc.sarko_animation_time();
    let paused = |s: &AnimationState| matches!(s, AnimationState::Paused(_));
    let mut out = Vec::new();
    for (key, set) in sets.iter() {
        let node = key.node.id() as u64;
        let pseudo = pseudo_name(&key.pseudo_element);
        for a in set.animations.iter().filter(|a| a.state != AnimationState::Canceled && a.sarko_script != SarkoScript::Canceled) {
            let (iter, max) = match a.iteration_state {
                KeyframesIterationState::Finite(c, m) => (c, m),
                KeyframesIterationState::Infinite(c) => (c, f64::INFINITY),
            };
            // started_at is the start of the current iteration.
            let end = a.started_at + a.duration * (max - iter);
            out.push(Seen { node, pseudo, trans: false, name: a.name.to_string(), start: 0.0, phase: phase(&a.state, if max - iter > 1.0 { f64::INFINITY } else { max - iter }), paused: paused(&a.state), held: a.sarko_script != SarkoScript::None, canceled: false, fresh: false, iter, active: a.sarko_local_time(now) - a.delay, zero: now - a.sarko_local_time(now) + a.delay, dur: a.duration, delay: a.delay, end, total: a.duration * max });
        }
        for t in set.transitions.iter().filter(|t| t.state != AnimationState::Canceled) {
            let name = t.property_animation.property_id().name().into_owned();
            let dur = t.property_animation.duration;
            out.push(Seen { node, pseudo, trans: true, name, start: t.start_time, phase: phase(&t.state, 1.0), paused: paused(&t.state), held: false, canceled: false, fresh: false, iter: 0.0, active: t.sarko_local_time(now) - t.delay, zero: t.start_time, dur, delay: t.delay, end: t.start_time + dur, total: dur });
        }
    }
    out.sort_by_key(|s| (s.node, ["", "::before", "::after"].iter().position(|p| *p == s.pseudo)));
    out
}

/// The entry of `list` (sorted by node: a page may keep thousands of finished animations) for
/// the same animation as `s`.
fn find<'a>(list: &'a [Seen], s: &Seen) -> Option<&'a Seen> {
    list[list.partition_point(|p| p.node < s.node)..].iter().take_while(|p| p.node == s.node).find(|p| same(p, s))
}

fn same(a: &Seen, b: &Seen) -> bool {
    a.node == b.node && a.pseudo == b.pseudo && a.trans == b.trans && a.name == b.name && a.start == b.start
}

/// One event: (node, type, name, elapsedTime seconds, pseudo).
type Event = (u64, &'static str, String, f64, &'static str);

/// Events implied by moving from `prev` to `cur` at timeline time `now` (s): the phase tables of
/// css-animations-2 and css-transitions-2. The ones of animations that went come first.
/// ponytail: not sorted by scheduled event time, only by animation.
fn diff(prev: &[Seen], cur: &[Seen], now: f64) -> Vec<Event> {
    let mut out = Vec::new();
    let mut ev = |s: &Seen, ty: [&'static str; 2], el: f64| out.push((s.node, ty[!s.trans as usize], s.name.clone(), el, s.pseudo));
    const START: [&str; 2] = ["transitionstart", "animationstart"];
    const END: [&str; 2] = ["transitionend", "animationend"];
    let lead = |s: &Seen| (-s.delay).clamp(0.0, s.total.max(0.0)) + 0.0; // not -0
    for p in prev.iter().filter(|p| p.canceled || find(cur, p).is_none()) {
        if p.trans && p.fresh {
            ev(p, ["transitionrun"; 2], lead(p));
        }
        if p.phase == AFTER {
            if !p.trans {
                ev(p, ["__sarko_gone"; 2], 0.0);
            }
        } else if p.trans && !p.canceled && !p.paused && now >= p.end - 1e-6 {
            // Stylo drops a transition in the resolve that finishes it.
            if p.phase == BEFORE {
                ev(p, START, lead(p));
            }
            ev(p, END, p.total);
        } else {
            let active = if p.phase == BEFORE || p.paused || p.canceled { p.active } else { now - p.zero };
            ev(p, ["transitioncancel", "animationcancel"], active.clamp(0.0, p.total.max(0.0)));
        }
    }
    for c in cur {
        // One that had ended and runs again without script is another one (class re-added).
        let p = find(prev, c).filter(|p| !p.canceled && !(p.phase == AFTER && c.phase != AFTER && !c.held));
        if p.is_none_or(|p| p.fresh) && c.trans {
            ev(c, ["transitionrun"; 2], lead(c));
        }
        match (p.map_or(BEFORE, |p| p.phase), c.phase) {
            (BEFORE, ACTIVE) => ev(c, START, lead(c)),
            (BEFORE, AFTER) => {
                ev(c, START, lead(c));
                ev(c, END, c.total);
            }
            (ACTIVE, BEFORE) => ev(c, END, lead(c)),
            (ACTIVE, AFTER) => ev(c, END, c.total),
            (AFTER, ACTIVE) => ev(c, START, c.total),
            (AFTER, BEFORE) => {
                ev(c, START, c.total);
                ev(c, END, lead(c));
            }
            (ACTIVE, ACTIVE) if !c.trans => {
                let from = p.map_or(c.iter, |p| p.iter);
                if from != c.iter {
                    ev(c, ["animationiteration"; 2], if from > c.iter { c.iter + 1.0 } else { c.iter } * c.dur);
                }
            }
            _ => {}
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
    all.retain(|s| !(s.trans && s.phase == AFTER) && !s.name.starts_with("__sarko_wa"));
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
    let stamp = stamp(doc);
    if r.anim.stamp == Some(stamp) {
        return needs;
    }
    let mut cur = snapshot(doc);
    // The whole page is parsed, shown and animated while its first scripts load. A browser has
    // not reached the elements after them yet: no CSS animation event is sent before a script
    // could listen for it.
    let mut held = Vec::new();
    let waits = crate::jsdom::parser_waits(r);
    if waits {
        cur.retain(|s| s.trans);
        held = r.anim.seen.extract_if(.., |s| !s.trans).collect();
    }
    let events = diff(&r.anim.seen, &cur, timeline_ms(doc) / 1000.0);
    r.anim.seen = cur;
    r.anim.stamp = (!waits).then_some(stamp);
    if !held.is_empty() {
        r.anim.seen.append(&mut held);
        r.anim.seen.sort_by_key(|s| s.node);
    }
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
        1163 => control(unsafe { &mut *p }, a),
        1164 => {
            let doc = &mut unsafe { &mut *p }.doc;
            crate::webstd::fresh_style(doc);
            return js::Ret::Str(timing(doc, a));
        }
        _ => return js::Ret::Throw(format!("unknown native op {op}")),
    }
    js::Ret::Undef
}

/// The animation named by the first arguments of ops 1163 and 1164: (node id, is transition,
/// name, pseudo), as op 1162 lists it.
struct Named<'a> {
    node: u64,
    trans: bool,
    name: &'a str,
    pseudo: &'a str,
}

impl<'a> Named<'a> {
    fn of(a: &'a [js::Arg]) -> Option<Self> {
        let [node, trans, name, pseudo, ..] = a else { return None };
        Some(Named { node: node.num() as u64, trans: trans.num() != 0.0, name: name.str(), pseudo: pseudo.str() })
    }

    fn transition(&self, t: &Transition) -> bool {
        self.trans && t.state != AnimationState::Canceled && t.property_animation.property_id().name() == self.name
    }

    fn animation(&self, a: &Animation) -> bool {
        !self.trans && a.state != AnimationState::Canceled && *a.name == *self.name
    }
}

/// Op 1163 (named animation, verb, local time in ms): script cancels (0), pauses (1) or plays (2)
/// a CSS animation or transition from a time (css.js).
fn control(r: &mut Root, a: &[js::Arg]) {
    let Some(named) = Named::of(a) else { return };
    let num = |i: usize| a.get(i).map_or(0.0, |v| v.num());
    let local = num(5) / 1000.0;
    let verb = match num(4) as u8 {
        0 => SarkoControl::Cancel,
        1 => SarkoControl::Pause(local),
        _ => SarkoControl::Play(local),
    };
    let (mut start, mut canceled) = (None, None);
    r.doc.sarko_edit_animations(blitz_dom::NodeId::from_u64(named.node), |key, set, now| {
        if pseudo_name(&key.pseudo_element) != named.pseudo {
            return false;
        }
        if let Some(t) = set.transitions.iter_mut().find(|t| named.transition(t)) {
            canceled = matches!(verb, SarkoControl::Cancel).then(|| t.sarko_local_time(now) - t.delay);
            t.sarko_control(verb, now);
            start = Some(t.start_time);
        } else if let Some(a) = set.animations.iter_mut().find(|a| named.animation(a)) {
            canceled = matches!(verb, SarkoControl::Cancel).then(|| a.sarko_local_time(now) - a.delay);
            a.sarko_control(verb, now);
        } else {
            return false;
        }
        true
    });
    r.anim.stamp = None;
    let seen = |s: &&mut Seen| s.trans == named.trans && s.node == named.node && s.pseudo == named.pseudo && s.name == named.name && !s.canceled;
    for s in r.anim.seen.iter_mut().filter(seen) {
        if let Some(active) = canceled {
            (s.canceled, s.active) = (true, active);
        } else if let Some(start) = start.filter(|_| s.phase != AFTER) {
            s.start = start; // moved, it would be another transition to `diff`
        }
    }
}

/// Op 1164 (named animation): its timing and state for css.js (`read`), "" when there is none.
fn timing(doc: &BaseDocument, a: &[js::Arg]) -> String {
    let Some(named) = Named::of(a) else { return String::new() };
    let now = doc.sarko_animation_time();
    let sets = doc.sarko_animations().sets.read();
    for (key, set) in sets.iter().filter(|(key, _)| key.node.id() as u64 == named.node && pseudo_name(&key.pseudo_element) == named.pseudo) {
        if let Some(t) = set.transitions.iter().find(|t| named.transition(t)) {
            let (local, dur) = (t.sarko_local_time(now), t.property_animation.duration);
            return format!("[{},{},{},{},1,\"normal\",\"backwards\"]", local * 1e3, state(&t.state), dur * 1e3, t.delay * 1e3);
        }
        let Some(a) = set.animations.iter().find(|a| named.animation(a) && a.sarko_script != SarkoScript::Canceled) else { continue };
        let iterations = match a.iteration_state {
            KeyframesIterationState::Finite(_, max) => max.to_string(),
            KeyframesIterationState::Infinite(_) => "null".into(),
        };
        let direction = match a.direction {
            Direction::Normal => "normal",
            Direction::Reverse => "reverse",
            Direction::Alternate => "alternate",
            Direction::AlternateReverse => "alternate-reverse",
        };
        let fill = match a.fill_mode {
            Fill::None => "none",
            Fill::Forwards => "forwards",
            Fill::Backwards => "backwards",
            Fill::Both => "both",
        };
        return format!("[{},{},{},{},{iterations},\"{direction}\",\"{fill}\"]", a.sarko_local_time(now) * 1e3, state(&a.state), a.duration * 1e3, a.delay * 1e3);
    }
    String::new()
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

    fn s(trans: bool, phase: u8, iter: f64) -> Seen {
        let active = if phase == ACTIVE { 0.25 } else { 0.0 };
        Seen { node: 5, pseudo: "", trans, name: "x".into(), start: 0.0, phase, paused: false, held: false, canceled: false, fresh: false, iter, active, zero: 0.25, dur: 1.0, delay: 0.0, end: 2.0, total: 2.0 }
    }

    fn held(phase: u8, iter: f64) -> Seen {
        Seen { held: true, paused: true, ..s(false, phase, iter) }
    }

    /// "type elapsed" of each event.
    fn events(p: &[Seen], c: &[Seen], now: f64) -> Vec<String> {
        diff(p, c, now).into_iter().map(|e| format!("{} {}", e.1, e.3)).collect()
    }

    const NONE: [&str; 0] = [];

    #[test]
    fn animation_events() {
        let a = |phase, iter| [s(false, phase, iter)];
        assert_eq!(events(&[], &a(BEFORE, 0.0), 0.5), NONE);
        assert_eq!(events(&a(BEFORE, 0.0), &a(ACTIVE, 0.0), 0.5), ["animationstart 0"]);
        assert_eq!(events(&a(ACTIVE, 0.0), &a(ACTIVE, 1.0), 0.5), ["animationiteration 1"]);
        assert_eq!(events(&a(ACTIVE, 1.0), &a(AFTER, 1.0), 0.5), ["animationend 2"]);
        assert_eq!(events(&a(AFTER, 1.0), &a(AFTER, 1.0), 0.5), NONE);
        assert_eq!(events(&[], &a(AFTER, 1.0), 0.5), ["animationstart 0", "animationend 2"]);
        assert_eq!(events(&a(ACTIVE, 0.0), &[], 0.5), ["animationcancel 0.25"]);
        assert_eq!(events(&a(AFTER, 0.0), &[], 9.0), ["__sarko_gone 0"]);
        // The class that names it was re-added.
        assert_eq!(events(&a(AFTER, 1.0), &a(ACTIVE, 0.0), 0.5), ["animationstart 0"]);
    }

    #[test]
    fn script_controlled_events() {
        assert_eq!(events(&[held(AFTER, 1.0)], &[held(ACTIVE, 0.0)], 0.5), ["animationstart 2"]);
        assert_eq!(events(&[held(AFTER, 1.0)], &[held(BEFORE, 0.0)], 0.5), ["animationstart 2", "animationend 0"]);
        assert_eq!(events(&[held(ACTIVE, 1.0)], &[held(BEFORE, 0.0)], 0.5), ["animationend 0"]);
        assert_eq!(events(&[held(ACTIVE, 1.0)], &[held(ACTIVE, 0.0)], 0.5), ["animationiteration 1"]);
        // Canceled and played again between two frames.
        let canceled = Seen { canceled: true, ..held(ACTIVE, 0.0) };
        assert_eq!(events(&[canceled], &[held(ACTIVE, 0.0)], 0.5), ["animationcancel 0.25", "animationstart 0"]);
    }

    #[test]
    fn transition_events() {
        let t = |phase| [s(true, phase, 0.0)];
        assert_eq!(events(&[], &t(BEFORE), 0.5), ["transitionrun 0"]);
        assert_eq!(events(&[], &t(ACTIVE), 0.5), ["transitionrun 0", "transitionstart 0"]);
        assert_eq!(events(&t(ACTIVE), &t(AFTER), 0.5), ["transitionend 2"]);
        assert_eq!(events(&t(ACTIVE), &[], 0.5), ["transitioncancel 0.25"]);
        assert_eq!(events(&t(AFTER), &[], 0.5), NONE);
        // Dropped by Stylo at its end time: ended, not canceled.
        assert_eq!(events(&t(ACTIVE), &[], 2.0), ["transitionend 2"]);
        // Started by a style flush, over before the first frame.
        let fresh = [Seen { fresh: true, ..s(true, BEFORE, 0.0) }];
        assert_eq!(events(&fresh, &t(ACTIVE), 0.5), ["transitionrun 0", "transitionstart 0"]);
        assert_eq!(events(&fresh, &[], 2.0), ["transitionrun 0", "transitionstart 0", "transitionend 2"]);
    }
}