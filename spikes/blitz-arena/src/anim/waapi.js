// Web Animations: timelines, Animation, AnimationPlaybackEvent, Element.animate() /
// getAnimations() and the frame update (animations stream).
// https://drafts.csswg.org/web-animations-1/ sections 4.4 (animations), 4.5.x, 6.
// The timing model runs here; effect values come from Stylo: every target element gets
// sampler declarations (a paused `animation` per effect whose delay encodes the effect's
// transformed progress, op 1161) and each effect's keyframes become an @keyframes rule in a
// sheet no DOM node owns (op 1160), see anim/mod.rs. The document timeline is the frame
// clock of requestAnimationFrame; jsdom.rs run_frame calls __sarko_wa_update before the rAF
// callbacks of each frame, so promise reactions run in between, as the spec's microtask
// checkpoint does.
(function () {
  'use strict';
  const W = globalThis;
  const I = W.__sarko_wa;
  delete W.__sarko_wa;
  const N = W.__sarko_anim_native;
  delete W.__sarko_anim_native;
  if (!I || !N || !W.document) return;
  const { slot: effectSlot, KeyframeEffect, AnimationEffect, computeTiming, keyframesRule, enumOf } = I;
  const WANT_FRAME = 60; // prelude OP.wantFrame
  const S = new WeakMap(); // Animation -> slots
  const hooks = {}; // css.js: sync(slots) and push(animation, slots) of a CSS animation (slots.css)
  const slot = (o) => { const s = S.get(o); if (!s) throw new TypeError('Illegal invocation'); if (s.css) hooks.sync(s); return s; };
  const abortError = () => new DOMException('The operation was aborted.', 'AbortError');
  const handled = (p) => { p.catch(() => {}); return p; };

  // ------------------------------------------------------------------ timelines
  // The document timeline's time (ms since the time origin) at the current frame. It
  // changes only at frames (__sarko_wa_update), never within a task.
  let frameTime = W.performance.now();
  // Time spent hibernated (frozen) is taken out, so a revived tab continues where it was.
  let frozenAt = null, offset = 0;
  W.document.addEventListener('freeze', () => { frozenAt = W.performance.now(); });
  W.document.addEventListener('resume', () => { if (frozenAt !== null) offset += W.performance.now() - frozenAt; frozenAt = null; });

  const TL = new WeakMap(); // timeline -> { origin }
  class AnimationTimeline {
    constructor(token) { if (token !== I.KEY) throw new TypeError('Illegal constructor'); }
    get currentTime() { const t = TL.get(this); if (!t) throw new TypeError('Illegal invocation'); return frameTime - offset - t.origin; }
    get duration() { if (!TL.get(this)) throw new TypeError('Illegal invocation'); return null; }
    play(effect = null) { if (!TL.get(this)) throw new TypeError('Illegal invocation'); const a = new Animation(effect, this); a.play(); return a; }
  }
  // https://drafts.csswg.org/web-animations-1/#the-documenttimeline-interface
  class DocumentTimeline extends AnimationTimeline {
    constructor(options) {
      super(I.KEY);
      const o = options === undefined || options === null ? {} : options;
      if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError("Failed to construct 'DocumentTimeline': The provided value is not of type 'DocumentTimelineOptions'.");
      TL.set(this, { origin: o.originTime === undefined ? 0 : I.finite(o.originTime, 'originTime') });
    }
  }
  const docTimeline = new DocumentTimeline();
  const DocProto = W.Document ? W.Document.prototype : Object.getPrototypeOf(W.document);
  const isDoc = (o) => o === W.document || (W.Document && o instanceof W.Document);
  Object.defineProperty(DocProto, 'timeline', { get: I.named('get timeline', function () { if (!isDoc(this)) throw new TypeError('Illegal invocation'); return docTimeline; }), enumerable: true, configurable: true });
  if (Object.getOwnPropertyDescriptor(W.document, 'timeline')) delete W.document.timeline;
  // A timeline time (ms) or null.
  const timeOf = (tl) => (tl && TL.get(tl) ? tl.currentTime : null);

  // ------------------------------------------------------------------ events
  const EV = new WeakMap();
  class AnimationPlaybackEvent extends W.Event {
    constructor(type, init) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'AnimationPlaybackEvent': 1 argument required, but only 0 present.");
      super(type, init);
      const num = (v) => (v === null || v === undefined ? null : Number(v));
      EV.set(this, { currentTime: num(init && init.currentTime), timelineTime: num(init && init.timelineTime) });
    }
    get currentTime() { const e = EV.get(this); if (!e) throw new TypeError('Illegal invocation'); return e.currentTime; }
    get timelineTime() { const e = EV.get(this); if (!e) throw new TypeError('Illegal invocation'); return e.timelineTime; }
  }

  // Pending animation events of the document: [scheduled time, animation, event].
  let pendingEvents = [];
  function queueEvent(a, type, current, scheduled) {
    const s = S.get(a);
    const e = new AnimationPlaybackEvent(type, { currentTime: current, timelineTime: timeOf(s.timeline) });
    e.isTrusted = true;
    if (s.timeline === docTimeline || (s.timeline && TL.get(s.timeline))) {
      pendingEvents.push([scheduled, a, e]);
      wantFrames();
    } else W.setTimeout(() => a.dispatchEvent(e), 0);
  }
  function dispatchEvents() {
    if (!pendingEvents.length) return;
    const list = pendingEvents;
    pendingEvents = [];
    // Unresolved scheduled times first, then by time; stable otherwise.
    list.sort((x, y) => (x[0] === null ? (y[0] === null ? 0 : -1) : y[0] === null ? 1 : x[0] - y[0]));
    for (const [, a, e] of list) {
      try { a.dispatchEvent(e); } catch (err) { W.reportError ? W.reportError(err) : console.error(String(err)); }
    }
  }

  // ------------------------------------------------------------------ Animation
  let seq = 0; // composite order: position in the global animation list
  const all = new Set(); // animations that may need frame updates or rendering
  let framesWanted = false;
  function wantFrames() {
    if (!framesWanted) { framesWanted = true; N(WANT_FRAME); }
  }

  class Animation extends W.EventTarget {
    // https://drafts.csswg.org/web-animations-1/#dom-animation-animation
    constructor(effect = null, timeline = undefined) {
      super();
      if (effect !== null && !(effect instanceof AnimationEffect)) throw new TypeError("Failed to construct 'Animation': parameter 1 is not of type 'AnimationEffect'.");
      if (timeline !== undefined && timeline !== null && !TL.get(timeline)) throw new TypeError("Failed to construct 'Animation': parameter 2 is not of type 'AnimationTimeline'.");
      const s = {
        id: '', effect: null, timeline: timeline === undefined ? docTimeline : timeline,
        startTime: null, holdTime: null, rate: 1, pendingRate: null, task: null, // 'play' | 'pause'
        previousTime: null, ready: null, finished: null, finishedResolved: false, finishQueued: false,
        replaceState: 'active', seq: ++seq, handlers: {}, rendered: null, name: null,
      };
      S.set(this, s);
      s.ready = Promise.resolve(this);
      newFinished(s);
      if (effect) setEffect(this, effect);
      all.add(this);
    }
    get id() { return slot(this).id; }
    set id(v) { slot(this).id = String(v); }
    get effect() { return slot(this).effect; }
    set effect(v) {
      if (v !== null && !(v instanceof AnimationEffect)) throw new TypeError("Failed to set the 'effect' property on 'Animation': The provided value is not of type 'AnimationEffect'.");
      setEffect(this, v);
    }
    get timeline() { return slot(this).timeline; }
    // https://drafts.csswg.org/web-animations-1/#setting-the-timeline
    set timeline(v) {
      if (v !== null && !TL.get(v)) throw new TypeError("Failed to set the 'timeline' property on 'Animation': The provided value is not of type 'AnimationTimeline'.");
      const s = slot(this);
      if (v === s.timeline) return;
      s.timeline = v;
      if (s.startTime !== null) s.holdTime = null;
      updateFinished(this, false, false);
      render(this);
    }
    get startTime() { return slot(this).startTime; }
    set startTime(v) { setStartTime(this, v === null || v === undefined ? null : I.finite(v, 'startTime')); }
    get currentTime() { return currentTime(slot(this)); }
    set currentTime(v) { setCurrentTime(this, v === null || v === undefined ? null : I.finite(v, 'currentTime')); }
    get playbackRate() { return slot(this).rate; }
    // https://drafts.csswg.org/web-animations-1/#setting-the-playback-rate-of-an-animation
    set playbackRate(v) {
      const s = slot(this);
      const rate = I.finite(v, 'playbackRate');
      s.pendingRate = null;
      const previous = currentTime(s);
      s.rate = rate;
      if (previous !== null) setCurrentTime(this, previous);
      else render(this);
    }
    get playState() { return playState(slot(this)); }
    get replaceState() { return slot(this).replaceState; }
    get pending() { return slot(this).task !== null; }
    // Promise attributes reject (not throw) on a wrong `this` (WebIDL).
    get ready() { const s = S.get(this); return s ? s.ready : Promise.reject(new TypeError('Illegal invocation')); }
    get finished() { const s = S.get(this); return s ? s.finished : Promise.reject(new TypeError('Illegal invocation')); }
    get overallProgress() {
      const s = slot(this);
      const t = currentTime(s);
      if (!s.effect || t === null) return null;
      const end = endOf(s);
      if (end === 0) return t < 0 ? 0 : 1;
      if (end === Infinity) return 0;
      return Math.min(Math.max(t / end, 0), 1);
    }
    get onfinish() { return slot(this).handlers.finish || null; }
    set onfinish(f) { setHandler(this, 'finish', f); }
    get oncancel() { return slot(this).handlers.cancel || null; }
    set oncancel(f) { setHandler(this, 'cancel', f); }
    get onremove() { return slot(this).handlers.remove || null; }
    set onremove(f) { setHandler(this, 'remove', f); }

    // https://drafts.csswg.org/web-animations-1/#canceling-an-animation-section
    cancel() {
      const s = slot(this);
      if (playState(s) !== 'idle') {
        resetPendingTasks(this);
        if (!s.finishedResolved) s.finishedReject(abortError());
        newFinished(s);
        const tl = timeOf(s.timeline);
        queueEvent(this, 'cancel', null, tl === null ? null : tl);
      }
      s.holdTime = null;
      s.startTime = null;
      render(this);
    }
    // https://drafts.csswg.org/web-animations-1/#finishing-an-animation-section
    finish() {
      const s = slot(this);
      const rate = effectiveRate(s), end = endOf(s);
      if (rate === 0) throw new DOMException("Cannot finish Animation with a playbackRate of 0.", 'InvalidStateError');
      if (rate > 0 && end === Infinity) throw new DOMException("Cannot finish Animation with an infinite target effect end.", 'InvalidStateError');
      applyPendingRate(s);
      const limit = s.rate > 0 ? end : 0;
      silentlySetCurrentTime(this, limit);
      const tl = timeOf(s.timeline);
      if (s.startTime === null && tl !== null) s.startTime = tl - limit / s.rate;
      if (s.task === 'pause' && s.startTime !== null) { s.holdTime = null; s.task = null; s.readyResolve(this); }
      if (s.task === 'play' && s.startTime !== null) { s.task = null; s.readyResolve(this); }
      updateFinished(this, true, true);
      render(this);
    }
    play() { play(this, true); render(this); }
    // https://drafts.csswg.org/web-animations-1/#pausing-an-animation-section
    pause() {
      const s = slot(this);
      if (s.task === 'pause' || playState(s) === 'paused') return;
      let seek = null;
      if (currentTime(s) === null) {
        if (s.rate >= 0) seek = 0;
        else {
          if (endOf(s) === Infinity) throw new DOMException('Cannot pause an Animation with a negative playback rate and an infinite effect end.', 'InvalidStateError');
          seek = endOf(s);
        }
      }
      if (seek !== null) s.holdTime = seek;
      let hasPendingReady = false;
      if (s.task === 'play') { s.task = null; hasPendingReady = true; }
      if (!hasPendingReady) newReady(s);
      s.task = 'pause';
      wantFrames();
      updateFinished(this, false, false);
      render(this);
    }
    // https://drafts.csswg.org/web-animations-1/#seamlessly-updating-the-playback-rate-of-an-animation
    updatePlaybackRate(rate) {
      const s = slot(this);
      rate = I.finite(rate, 'playbackRate');
      const previous = playState(s);
      s.pendingRate = rate;
      if (s.task !== null) return;
      if (previous === 'idle' || previous === 'paused' || currentTime(s) === null) applyPendingRate(s);
      else if (previous === 'finished') {
        const unconstrained = currentTimeNoHold(s);
        const tl = timeOf(s.timeline);
        s.startTime = rate === 0 ? tl : tl - unconstrained / rate;
        applyPendingRate(s);
        updateFinished(this, false, false);
      } else play(this, false);
      render(this);
    }
    // https://drafts.csswg.org/web-animations-1/#reversing-an-animation-section
    reverse() {
      const s = slot(this);
      if (timeOf(s.timeline) === null) throw new DOMException('Cannot reverse an animation with no active timeline', 'InvalidStateError');
      const original = s.pendingRate;
      s.pendingRate = -effectiveRate(s);
      try { play(this, true); } catch (e) { s.pendingRate = original; throw e; }
      render(this);
    }
    persist() { slot(this).replaceState = 'persisted'; }
    // https://drafts.csswg.org/web-animations-1/#dom-animation-commitstyles
    commitStyles() {
      const s = slot(this);
      const e = s.effect && effectSlot(s.effect);
      if (!e || !e.target) return;
      const el = e.target;
      const STYLED = ['http://www.w3.org/1999/xhtml', 'http://www.w3.org/2000/svg', 'http://www.w3.org/1998/Math/MathML'];
      if (e.pseudo || !el.style || !STYLED.includes(el.namespaceURI)) throw new DOMException('Animation target is not an element that can have a style attribute.', 'NoModificationAllowedError');
      // "Being rendered": connected, and no display:none on it or an ancestor.
      let rendered = el.isConnected;
      for (let n = el; rendered && n && n.nodeType === 1; n = n.parentElement || (n.getRootNode() && n.getRootNode().host)) if (W.getComputedStyle(n).display === 'none') rendered = false;
      if (!rendered) throw new DOMException('Target element is not rendered.', 'InvalidStateError');
      // The values of effects up to and including this one in composite order: render the
      // target without the later ones, read the computed values, restore.
      const props = new Set();
      for (const f of e.frames) for (const k of f.props.keys()) props.add(k);
      renderTarget(el, s.seq, this);
      const cs = W.getComputedStyle(el);
      const values = [...props].map((p) => [p, cs.getPropertyValue(p)]);
      renderTarget(el);
      for (const [p, v] of values) if (v) el.style.setProperty(p, v);
    }

    // Hooks for effect.js (the effect's timing, target or keyframes changed).
    _currentTime() { return currentTime(slot(this)); }
    _effectiveRate() { return effectiveRate(slot(this)); }
    _timingChanged() { updateFinished(this, false, false); render(this); }
    _keyframesChanged() { slot(this).name = null; render(this); }
    _targetChanged(old) { if (old) renderTarget(old); render(this); }
  }
  for (const k of ['_currentTime', '_effectiveRate', '_timingChanged', '_keyframesChanged', '_targetChanged']) Object.defineProperty(Animation.prototype, k, { enumerable: false });

  // What changes a CSS animation is one step for css.js: it reads Stylo's state before and
  // pushes the new one after, not while the state is half changed.
  for (const k of ['effect', 'timeline', 'startTime', 'currentTime', 'playbackRate', 'cancel', 'finish', 'play', 'pause', 'updatePlaybackRate', 'reverse']) {
    const d = Object.getOwnPropertyDescriptor(Animation.prototype, k), part = d.set ? 'set' : 'value', f = d[part];
    d[part] = function (...args) {
      const s = S.get(this);
      return s && s.css ? hooks.change(this, s, () => f.apply(this, args)) : f.apply(this, args);
    };
    Object.defineProperty(d[part], 'name', { value: f.name, configurable: true });
    Object.defineProperty(d[part], 'length', { value: f.length, configurable: true });
    Object.defineProperty(Animation.prototype, k, d);
  }

  function setHandler(a, type, f) {
    const s = slot(a);
    const v = typeof f === 'function' || (typeof f === 'object' && f !== null) ? f : null;
    if (!(type in s.handlers)) a.addEventListener(type, (e) => { const h = s.handlers[type]; if (typeof h === 'function') h.call(a, e); });
    s.handlers[type] = v;
  }

  function newFinished(s) {
    s.finished = handled(new Promise((res, rej) => { s.finishedResolve = res; s.finishedReject = rej; }));
    s.finishedResolved = false;
  }
  function newReady(s) {
    s.ready = handled(new Promise((res, rej) => { s.readyResolve = res; s.readyReject = rej; }));
  }
  const effectiveRate = (s) => (s.pendingRate !== null ? s.pendingRate : s.rate);
  function applyPendingRate(s) {
    if (s.pendingRate === null) return;
    s.rate = s.pendingRate;
    s.pendingRate = null;
  }
  const endOf = (s) => (s.effect ? computeTiming(effectSlot(s.effect)).end : 0);

  // https://drafts.csswg.org/web-animations-1/#the-current-time-of-an-animation
  function currentTime(s) {
    if (s.holdTime !== null) return s.holdTime;
    return currentTimeNoHold(s);
  }
  function currentTimeNoHold(s) {
    const tl = timeOf(s.timeline);
    if (tl === null || s.startTime === null) return null;
    return (tl - s.startTime) * s.rate;
  }

  // https://drafts.csswg.org/web-animations-1/#play-states
  function playState(s) {
    const t = currentTime(s);
    if (t === null && s.startTime === null && s.task === null) return 'idle';
    if (s.task === 'pause' || (s.startTime === null && s.task !== 'play')) return 'paused';
    const rate = effectiveRate(s);
    if (t !== null && ((rate > 0 && t >= endOf(s)) || (rate < 0 && t <= 0))) return 'finished';
    return 'running';
  }

  // https://drafts.csswg.org/web-animations-1/#setting-the-current-time-of-an-animation
  function silentlySetCurrentTime(a, seek) {
    const s = S.get(a);
    if (seek === null) {
      if (currentTime(s) !== null) throw new TypeError('Cannot set the current time of an animation to null.');
      return;
    }
    const tl = timeOf(s.timeline);
    if (s.holdTime !== null || s.startTime === null || tl === null || s.rate === 0) s.holdTime = seek;
    else s.startTime = tl - seek / s.rate;
    if (tl === null) s.startTime = null;
    s.previousTime = null;
  }
  function setCurrentTime(a, seek) {
    const s = S.get(a);
    silentlySetCurrentTime(a, seek);
    if (s.task === 'pause') {
      s.holdTime = seek;
      applyPendingRate(s);
      s.startTime = null;
      s.task = null;
      s.readyResolve(a);
    }
    updateFinished(a, true, false);
    render(a);
  }

  // https://drafts.csswg.org/web-animations-1/#setting-the-start-time-of-an-animation
  function setStartTime(a, t) {
    const s = S.get(a);
    const tl = timeOf(s.timeline);
    if (tl === null && t !== null) s.holdTime = null;
    const previous = currentTime(s);
    applyPendingRate(s);
    s.startTime = t;
    if (t !== null) s.holdTime = s.rate !== 0 ? null : previous;
    else s.holdTime = previous;
    if (s.task !== null) { s.task = null; s.readyResolve(a); }
    updateFinished(a, true, false);
    render(a);
  }

  // https://drafts.csswg.org/web-animations-1/#playing-an-animation-section
  function play(a, autoRewind) {
    const s = S.get(a);
    const abortedPause = s.task === 'pause';
    let hasPendingReady = false;
    let seek = null;
    const rate = effectiveRate(s), t = currentTime(s), end = endOf(s);
    if (rate > 0 && autoRewind && (t === null || t < 0 || t >= end)) seek = 0;
    else if (rate < 0 && autoRewind && (t === null || t <= 0 || t > end)) {
      if (end === Infinity) throw new DOMException('Cannot play reversed Animation with infinite target effect end.', 'InvalidStateError');
      seek = end;
    } else if (rate === 0 && t === null) seek = 0;
    if (seek !== null) { s.startTime = null; s.holdTime = seek; }
    if (s.holdTime !== null) s.startTime = null;
    if (s.task !== null) { s.task = null; hasPendingReady = true; }
    if (s.holdTime === null && seek === null && !abortedPause && s.pendingRate === null) return;
    if (!hasPendingReady) newReady(s);
    s.task = 'play';
    wantFrames();
    updateFinished(a, false, false);
  }

  // https://drafts.csswg.org/web-animations-1/#reset-an-animations-pending-tasks
  function resetPendingTasks(a) {
    const s = S.get(a);
    if (s.task === null) return;
    s.task = null;
    applyPendingRate(s);
    s.readyReject(abortError());
    s.ready = Promise.resolve(a);
  }

  // The pending play / pause task, run at a frame (the animation is ready then).
  function runPendingTask(a, ready) {
    const s = S.get(a);
    if (s.task === 'play') {
      // https://drafts.csswg.org/web-animations-1/#playing-an-animation-section (pending play task)
      if (s.holdTime !== null) {
        applyPendingRate(s);
        s.startTime = s.rate === 0 ? ready : ready - s.holdTime / s.rate;
        if (s.rate !== 0) s.holdTime = null;
      } else if (s.startTime !== null && s.pendingRate !== null) {
        const match = (ready - s.startTime) * s.rate;
        applyPendingRate(s);
        if (s.rate === 0) s.holdTime = match;
        s.startTime = s.rate === 0 ? ready : ready - match / s.rate;
      }
    } else {
      // Pending pause task.
      if (s.startTime !== null && s.holdTime === null) s.holdTime = (ready - s.startTime) * s.rate;
      applyPendingRate(s);
      s.startTime = null;
    }
    s.task = null;
    s.readyResolve(a);
    updateFinished(a, false, false);
  }

  // https://drafts.csswg.org/web-animations-1/#updating-the-finished-state
  function updateFinished(a, didSeek, sync) {
    const s = S.get(a);
    const unconstrained = didSeek ? currentTime(s) : currentTimeNoHold(s);
    if (unconstrained !== null && s.startTime !== null && s.task === null) {
      const end = endOf(s);
      if (s.rate > 0 && unconstrained >= end) {
        s.holdTime = didSeek ? unconstrained : s.previousTime === null ? end : Math.max(s.previousTime, end);
      } else if (s.rate < 0 && unconstrained <= 0) {
        s.holdTime = didSeek ? unconstrained : s.previousTime === null ? 0 : Math.min(s.previousTime, 0);
      } else if (s.rate !== 0 && timeOf(s.timeline) !== null) {
        if (didSeek && s.holdTime !== null) s.startTime = timeOf(s.timeline) - s.holdTime / s.rate;
        s.holdTime = null;
      }
    }
    s.previousTime = currentTime(s);
    const finished = playState(s) === 'finished';
    if (finished && !s.finishedResolved) {
      if (sync) { s.finishQueued = false; finishNotify(a); }
      else if (!s.finishQueued) {
        s.finishQueued = true;
        const p = s.finished;
        queueMicrotask(() => { if (s.finished === p && s.finishQueued) { s.finishQueued = false; finishNotify(a); } });
      }
    }
    if (!finished && s.finishedResolved) newFinished(s);
  }
  // The finish notification steps.
  function finishNotify(a) {
    const s = S.get(a);
    if (playState(s) !== 'finished') return;
    s.finishedResolve(a);
    s.finishedResolved = true;
    const end = endOf(s);
    // Scheduled time: the effect end as an origin-relative time (null if unresolved).
    let at = null;
    if (s.startTime !== null && s.rate !== 0) at = s.startTime + (s.rate > 0 ? end : 0) / s.rate;
    if (s.timeline && TL.get(s.timeline) && at !== null) at += TL.get(s.timeline).origin;
    queueEvent(a, 'finish', currentTime(s), at);
  }

  // https://drafts.csswg.org/web-animations-1/#setting-the-associated-effect
  function setEffect(a, effect) {
    const s = S.get(a);
    const old = s.effect;
    if (old === effect) return;
    const oldTarget = old && effectSlot(old).target;
    if (effect) {
      const es = effectSlot(effect);
      if (es.anim && es.anim !== a) setEffect(es.anim, null);
      es.anim = a;
    }
    if (old) effectSlot(old).anim = null;
    s.effect = effect;
    s.name = null;
    updateFinished(a, false, false);
    if (oldTarget) renderTarget(oldTarget);
    render(a);
  }

  // ------------------------------------------------------------------ rendering (Stylo)
  const byTarget = new Map(); // element -> Set(Animation)
  const rules = new Map(); // Animation -> [name, rule text]
  let sheetDirty = false;
  // Effects in effect (or current) for the target get a sampler entry; transformed
  // progress outside [0, 1] (overshooting easings) is clamped.
  // ponytail: no overshoot, no iterationComposite, no pseudo-element targets; effect
  // composite operations combine with the underlying (base) value, not with lower effects.
  // `commit`: commitStyles() evaluates its own effect as filling both ways, also when removed.
  function entry(a, commit) {
    const s = S.get(a);
    if (!s.effect || (s.replaceState === 'removed' && !commit)) return null;
    const es = effectSlot(s.effect);
    if (!es.target || es.pseudo || !es.frames.length) return null;
    const c = computeTiming(commit ? Object.assign({}, es, { timing: Object.assign({}, es.timing, { fill: 'both' }) }) : es);
    if (c.progress === null) return null;
    if (!s.name || !rules.has(a) || rules.get(a)[0] !== s.name) {
      s.name = '__sarko_wa' + s.seq + '_' + es.gen;
      rules.set(a, [s.name, keyframesRule(es, s.name)]);
      sheetDirty = true;
    }
    return [s.name, Math.min(Math.max(c.progress, 0), 1)];
  }
  // Write the sampler declarations of `el` (only animations before `upTo` in composite
  // order when given: commitStyles).
  function renderTarget(el, upTo, committing) {
    const set = byTarget.get(el);
    const list = set ? [...set].sort((x, y) => S.get(x).seq - S.get(y).seq) : [];
    const names = [], delays = [];
    for (const a of list) {
      if (upTo !== undefined && S.get(a).seq > upTo) continue;
      const e = entry(a, a === committing);
      if (!e) continue;
      names.push(e[0]);
      delays.push(-e[1] * SAMPLER_S + 's');
    }
    if (sheetDirty) {
      sheetDirty = false;
      N(1160, [...rules.values()].map((r) => r[1]).join('\n'));
    }
    const decls = names.length ? 'animation-name:' + names.join(',') + ';animation-duration:' + SAMPLER_S + 's;animation-timing-function:linear;animation-delay:' + delays.join(',') + ';animation-iteration-count:1;animation-direction:normal;animation-fill-mode:forwards;animation-play-state:paused;' : '';
    if (decls === renderedDecls.get(el)) return;
    if (decls) renderedDecls.set(el, decls); else renderedDecls.delete(el);
    if (typeof el.__sarko_id === 'number') N(1161, el.__sarko_id, decls);
  }
  const renderedDecls = new Map();
  // The sampler's duration: long, because Stylo solves keyframe easing curves to a precision
  // relative to the time between keyframes.
  const SAMPLER_S = 1000;
  // Re-render the animation's target after any change of its state.
  function render(a) {
    const s = S.get(a);
    if (s.css && hooks.push(a, s)) return;
    const target = s.effect && effectSlot(s.effect).target;
    if (s.rendered && s.rendered !== target) {
      const old = s.rendered;
      const set = byTarget.get(old);
      if (set) { set.delete(a); if (!set.size) byTarget.delete(old); }
      renderTarget(old);
    }
    s.rendered = target || null;
    if (target) {
      if (!byTarget.has(target)) byTarget.set(target, new Set());
      byTarget.get(target).add(a);
      renderTarget(target);
    }
    if (playState(s) === 'idle' && !s.task) {
      // Nothing to show: drop its keyframes (re-created when it plays again).
      if (rules.delete(a)) sheetDirty = true;
      s.name = null;
      if (target) {
        const set = byTarget.get(target);
        if (set) { set.delete(a); if (!set.size) byTarget.delete(target); }
        s.rendered = null;
        renderTarget(target);
      }
    }
    if (playState(s) === 'running' || s.task) all.add(a);
    wantFrames(); // the next frame updates finished states and removes replaced animations
  }

  // ------------------------------------------------------------------ frame update
  // https://drafts.csswg.org/web-animations-1/#update-animations-and-send-events
  W.__sarko_wa_update = (t) => {
    // The frame's timestamp, as requestAnimationFrame callbacks get it (webstd/perf.js
    // frameTime: wall ms -> the performance timeline, 0.1 ms coarse, never ahead of now()).
    const now = W.performance.now();
    frameTime = t > 0 ? Math.min(Math.max(Math.floor((t - W.performance.timeOrigin) * 10) / 10, 0), now) : now;
    framesWanted = false;
    if (!all.size && !pendingEvents.length && !byTarget.size) return 0;
    const targets = new Set();
    for (const a of [...all]) {
      const s = S.get(a);
      const ready = s.task !== null && timeOf(s.timeline) !== null;
      if (ready) runPendingTask(a, timeOf(s.timeline));
      updateFinished(a, false, false);
      const st = playState(s);
      if (s.css) {
        // Stylo plays it; other rates are seeked every frame.
        if (ready || (s.rate !== 1 && st !== 'idle')) hooks.push(a, s);
        if (st === 'running') framesWanted = true;
        else all.delete(a);
        continue;
      }
      if (s.rendered) targets.add(s.rendered);
      if (st === 'running' || s.task !== null) framesWanted = true;
      else all.delete(a);
      if (st === 'idle') render(a);
    }
    removeReplaced();
    for (const el of targets) renderTarget(el);
    if (framesWanted) N(WANT_FRAME);
    return 0;
  };
  const raf0 = W.__sarko_raf;
  W.__sarko_raf = (t) => {
    dispatchEvents();
    const r = raf0(t);
    return r || framesWanted || pendingEvents.length ? 1 : 0;
  };

  // https://drafts.csswg.org/web-animations-1/#removing-replaced-animations
  // ponytail: target properties compare by CSS name; a shorthand does not replace its
  // longhands (nor the reverse).
  function removeReplaced() {
    for (const [el, set] of byTarget) {
      if (set.size < 2) continue;
      const list = [...set].filter(replaceable).sort((x, y) => S.get(y).seq - S.get(x).seq); // top first
      const covered = new Set();
      for (const a of list) {
        const props = new Set();
        for (const f of effectSlot(S.get(a).effect).frames) for (const k of f.props.keys()) props.add(k);
        const replaced = props.size > 0 && [...props].every((p) => covered.has(p));
        for (const p of props) covered.add(p);
        if (!replaced) continue;
        const s = S.get(a);
        s.replaceState = 'removed';
        renderTarget(el);
        queueEvent(a, 'remove', currentTime(s), timeOf(s.timeline));
      }
    }
  }
  function replaceable(a) {
    const s = S.get(a);
    if (s.replaceState !== 'active' || playState(s) !== 'finished' || s.timeline !== docTimeline || !s.effect) return false;
    const es = effectSlot(s.effect);
    return !!es.target && computeTiming(es).activeTime !== null;
  }

  // ------------------------------------------------------------------ Animatable
  // https://drafts.csswg.org/web-animations-1/#dom-animatable-animate
  function animate(keyframes, options) {
    const effect = new KeyframeEffect(this, keyframes, options);
    const o = typeof options === 'object' && options !== null ? options : null;
    const a = new Animation(effect, o && 'timeline' in o && o.timeline !== undefined ? o.timeline : docTimeline);
    if (o && o.id !== undefined) a.id = o.id;
    a.play();
    return a;
  }
  // Relevant animations (current or in effect), in composite order.
  const relevant = (a) => {
    const s = S.get(a);
    if (!s.effect || s.replaceState === 'removed') return false;
    const c = computeTiming(effectSlot(s.effect));
    if (c.activeTime !== null) return true; // in effect
    const st = playState(s);
    const rate = s.rate;
    return (c.phase === 'active' && st !== 'finished') || (rate > 0 && c.phase === 'before') || (rate < 0 && c.phase === 'after');
  };
  const css = () => (W.__sarko_css_anims ? W.__sarko_css_anims(W.__sarko_anim_node) : []); // css.js: CSS animations/transitions
  function collect(filter) {
    const seen = new Set(all);
    for (const set of byTarget.values()) for (const a of set) seen.add(a);
    const out = [];
    for (const a of seen) {
      if (S.get(a).css) continue; // css()
      const e = S.get(a).effect && effectSlot(S.get(a).effect);
      if (e && e.target && filter(e) && relevant(a)) out.push(a);
    }
    return out.sort((x, y) => S.get(x).seq - S.get(y).seq);
  }
  function getAnimations(options = undefined) {
    const subtree = !!(options && options.subtree);
    const el = this;
    const own = css().filter(([t, a]) => (subtree ? el.contains(t) : t === el && !S.get(a).css.pseudo)).map(([, a]) => a);
    return own.concat(collect((e) => (e.target === el && (!e.pseudo || subtree)) || (subtree && el !== e.target && el.contains(e.target))));
  }
  const EP = W.Element.prototype;
  Object.defineProperty(EP, 'animate', { value: animate, writable: true, enumerable: true, configurable: true });
  Object.defineProperty(EP, 'getAnimations', { value: getAnimations, writable: true, enumerable: true, configurable: true });
  const docAnims = function getAnimations() {
    const root = this;
    const inScope = (t) => t && t.isConnected && t.getRootNode() === root;
    return css().filter(([t]) => inScope(t)).map(([, a]) => a).concat(collect((e) => inScope(e.target)));
  };
  Object.defineProperty(DocProto, 'getAnimations', { value: docAnims, writable: true, enumerable: true, configurable: true });
  if (Object.getOwnPropertyDescriptor(W.document, 'getAnimations')) delete W.document.getAnimations;
  if (W.ShadowRoot) Object.defineProperty(W.ShadowRoot.prototype, 'getAnimations', { value: docAnims, writable: true, enumerable: true, configurable: true });

  // ------------------------------------------------------------------ interface objects
  for (const C of [AnimationTimeline, DocumentTimeline, Animation, AnimationPlaybackEvent]) {
    for (const k of Object.getOwnPropertyNames(C.prototype)) if (k !== 'constructor' && !k.startsWith('_')) Object.defineProperty(C.prototype, k, { enumerable: true });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
    Object.defineProperty(W, C.name, { value: C, writable: true, enumerable: false, configurable: true });
  }
  Object.defineProperty(AnimationPlaybackEvent, 'length', { value: 1 });
  Object.defineProperty(Animation, 'length', { value: 0 });
  Object.defineProperty(DocumentTimeline, 'length', { value: 0 });
  Object.defineProperty(AnimationTimeline, 'length', { value: 0 });
  void enumOf;
  W.__sarko_wa_css = { N, S, slot, hooks, Animation, KeyframeEffect, timeOf, currentTime, playState, endOf, updateFinished, setEffect, render, relevant, wantFrames, all };
})();
