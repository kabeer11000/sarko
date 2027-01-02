// CSSAnimation and CSSTransition (css-animations-2, css-transitions-2): what getAnimations()
// lists for the animations the style engine runs. They are Animation objects with the timing
// model of waapi.js. Until page script touches one, Stylo's state is the truth and every read
// copies it (`sync`); from then on the object is, and each change of it is pushed to Stylo
// (`push`, op 1163), which goes on computing the values.
// ponytail: a changed effect (updateTiming, setKeyframes) is not pushed; a transition has no
// keyframes, and Stylo drops it when it ends, so script cannot play an ended one again.
(function () {
  'use strict';
  const W = globalThis;
  const H = W.__sarko_wa_css;
  delete W.__sarko_wa_css;
  if (!H) return;
  const { N, S, Animation, KeyframeEffect, timeOf, currentTime, playState, endOf, updateFinished, setEffect, render, relevant, wantFrames, all } = H;
  const KEY = {};
  const [PAUSED, CANCEL, PAUSE, PLAY] = [2, 0, 1, 2]; // state of op 1164; verbs of op 1163

  class CSSAnimation extends Animation {
    constructor(key) { if (key !== KEY) throw new TypeError('Illegal constructor'); super(); }
    get animationName() { return H.slot(this).label; }
  }
  class CSSTransition extends Animation {
    constructor(key) { if (key !== KEY) throw new TypeError('Illegal constructor'); super(); }
    get transitionProperty() { return H.slot(this).label; }
  }
  for (const [C, k] of [[CSSAnimation, 'animationName'], [CSSTransition, 'transitionProperty']]) {
    Object.defineProperty(C.prototype, k, { enumerable: true });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
    Object.defineProperty(W, C.name, { value: C, writable: true, enumerable: false, configurable: true });
  }

  // The last @keyframes rule of that name, as keyframes for a KeyframeEffect.
  function keyframes(name) {
    let found = null;
    const scan = (rules) => {
      for (const r of rules) {
        if (r.type === 7 && r.name === name) found = r;
        else if (r.cssRules && r.type !== 7 && r.type !== 1) scan(r.cssRules);
      }
    };
    for (const sheet of W.document.styleSheets) try { scan(sheet.cssRules); } catch (e) { /* another origin's */ }
    if (!found) return null;
    const out = [];
    for (const r of found.cssRules) {
      for (const at of r.keyText.split(',')) {
        const f = { offset: parseFloat(at) / 100 };
        for (const p of r.style) {
          const v = r.style.getPropertyValue(p);
          if (p === 'animation-timing-function') f.easing = v;
          else if (p === 'animation-composition') f.composite = v;
          else f[p.startsWith('--') ? p : p === 'float' ? 'cssFloat' : p.replace(/^-webkit-/, 'webkit-').replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = v;
        }
        out.push(f);
      }
    }
    return out.sort((x, y) => x.offset - y.offset);
  }

  // Stylo's state of the animation: [local ms, state, duration ms, delay ms, iterations or null
  // (infinite), direction, fill], or null when it has none.
  const read = (c) => JSON.parse(N(1164, c.id, c.trans, c.name, c.pseudo) || 'null');
  function adopt(s, info) {
    const tl = timeOf(s.timeline), t = info[0];
    if (info[1] === PAUSED) { s.startTime = null; s.holdTime = t; }
    else { s.startTime = tl - t; s.holdTime = t >= endOf(s) ? endOf(s) : null; }
  }
  H.hooks.sync = (s) => {
    const c = s.css;
    if (c.held || c.busy) return;
    c.busy = true; // the timing model reads the current time through here
    const info = read(c);
    if (info) adopt(s, info);
    else if (currentTime(s) < endOf(s)) s.startTime = s.holdTime = null; // the style dropped it
    c.busy = false;
  };
  H.hooks.change = (a, s, f) => {
    const c = s.css;
    if (c.busy) return f();
    H.hooks.sync(s);
    c.busy = true;
    try { f(); } finally { c.busy = false; }
    render(a); // pushes; a call that threw changed nothing
  };
  // True: done here, the sampler (waapi.js) is not for it.
  H.hooks.push = (a, s) => {
    const c = s.css;
    if (c.busy) return true;
    const set = (verb, t) => N(1163, c.id, c.trans, c.name, c.pseudo, verb, t);
    if (s.effect !== c.effect) { // from here on the sampler plays it
      set(CANCEL, 0); forget(c.id, keyOf(c.trans, c.name, c.pseudo)); s.css = null;
      return false;
    }
    c.held = true;
    const st = playState(s), end = endOf(s);
    let t = currentTime(s);
    if (t !== null && Math.abs(t - end) < 1e-3) t = end; // finish() sets a start time, which rounds
    if (t === null) set(CANCEL, 0);
    else if (s.task === null && ((st === 'running' && s.rate === 1) || (st === 'finished' && s.rate > 0))) set(PLAY, t);
    // Played backwards to its start it is before its active time, where only a backwards fill shows.
    else set(PAUSE, st === 'finished' ? t - 1e-3 : t);
    if (st === 'running' || s.task) all.add(a);
    wantFrames();
    return true;
  };

  const live = new Map(); // node id -> Map(key -> object)
  const keyOf = (trans, name, pseudo) => (trans ? 't:' : 'a:') + pseudo + ':' + name;
  function forget(id, key) {
    const m = live.get(id);
    if (m && m.delete(key) && !m.size) live.delete(id);
  }
  function make(el, id, trans, name, pseudo) {
    const info = read({ id, trans, name, pseudo });
    if (!info) return null;
    const options = { duration: info[2], delay: info[3], iterations: info[4] === null ? Infinity : info[4], direction: info[5], fill: info[6], pseudoElement: pseudo || null };
    let effect;
    try { effect = new KeyframeEffect(el, trans ? null : keyframes(name), options); } catch (e) { effect = new KeyframeEffect(el, null, options); }
    const a = new (trans ? CSSTransition : CSSAnimation)(KEY), s = S.get(a);
    s.css = { id, trans, name, pseudo, effect, held: false, busy: true };
    s.label = name;
    setEffect(a, effect);
    adopt(s, info);
    updateFinished(a, false, false);
    s.css.busy = false;
    all.delete(a); // Stylo runs it: no frames of ours
    if (!live.has(id)) live.set(id, new Map());
    live.get(id).set(keyOf(trans, name, pseudo), a);
    return a;
  }

  // For getAnimations(): [element, object] pairs. `node`: the element of a node id.
  // Op 1162 flushes style, so an animation is listed before its first frame.
  W.__sarko_css_anims = (node) => {
    const out = [];
    for (const [id, trans, name, pseudo] of JSON.parse(N(1162))) {
      const m = live.get(id);
      let a = m && m.get(keyOf(trans, name, pseudo));
      if (!a || a.playState === 'idle') {
        const el = node(id);
        a = el && make(el, id, trans, name, pseudo);
      }
      if (a && relevant(a)) out.push([S.get(a).css.effect.target, a]);
    }
    return out;
  };

  // Each animation event Rust found (anim.js), before it is dispatched. Objects are made by
  // getAnimations() only, so most pages have none.
  W.__sarko_css_event = (id, type, name, pseudo) => {
    const trans = type.startsWith('transition'), key = keyOf(trans, name, pseudo);
    const m = live.get(id), a = m && m.get(key);
    if (!a) return;
    const s = S.get(a), c = s.css;
    if (!c) return;
    c.busy = true;
    if (type === 'animationstart' || type === 'transitionrun') {
      if (playState(s) === 'idle') forget(id, key); // the style started it anew
    } else if (type.endsWith('end')) {
      // Stylo's clock is not the timeline's to the millisecond: it ended now.
      if (playState(s) === 'running' && !s.task && s.rate === 1) { s.startTime = timeOf(s.timeline) - endOf(s); s.holdTime = null; }
      updateFinished(a, false, false);
      if (trans) forget(id, key);
    } else if (type.endsWith('cancel') || type === '__sarko_gone') {
      if (!c.held || playState(s) !== 'idle') {
        forget(id, key);
        if (type.endsWith('cancel')) Animation.prototype.cancel.call(a);
        s.css = null;
      } // else script's own cancel(): play() may follow
    }
    c.busy = false;
  };
})();
