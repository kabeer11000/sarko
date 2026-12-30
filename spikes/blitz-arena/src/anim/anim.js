(function () {
  // CSS animation/transition events and the CSSAnimation / CSSTransition objects that
  // getAnimations() lists. Rust (anim/mod.rs) calls __sarko_anim(timeline ms, events json)
  // after each frame whose animations fired events. Web Animations (Animation,
  // KeyframeEffect, element.animate(), document.timeline) are anim/effect.js and waapi.js.
  if (globalThis.__sarko_anim) return;
  let now = 0; // document timeline time (ms) at the last frame

  let grabbed = null;
  window.addEventListener('__sarko_agrab', (e) => { grabbed = e.target; });
  const node = (id) => { grabbed = null; globalThis.__sarko_event(id, '__sarko_agrab'); return grabbed; };


  class Emitter {
    constructor() { this._l = {}; }
    addEventListener(t, f) { (this._l[t] = this._l[t] || []).push(f); }
    removeEventListener(t, f) { this._l[t] = (this._l[t] || []).filter((x) => x !== f); }
    dispatchEvent(e) {
      try { e.target = e.currentTarget = this; } catch (x) {}
      const h = this['on' + e.type];
      if (typeof h === 'function') h.call(this, e);
      for (const f of (this._l[e.type] || []).slice()) typeof f === 'function' ? f.call(this, e) : f.handleEvent(e);
      return true;
    }
  }

  const N = globalThis.__sarko_anim_native; // anim/waapi.js deletes the global

  // CSS animations and transitions, per element (for getAnimations()): made by the first of
  // getAnimations() and the start event.
  const css = new Map(); // node id -> Map(key -> CSSAnimation | CSSTransition)
  class CSSAnim extends Emitter {
    constructor(el, trans, name, pseudo) {
      super();
      this.effect = { target: el, pseudoElement: pseudo || null, getTiming: () => ({}), getComputedTiming: () => ({}) };
      if (trans) this.transitionProperty = name; else this.animationName = name;
      this.playState = 'running';
      this.timeline = document.timeline;
      this.startTime = now;
      this.finished = new Promise((res) => { this._done = res; });
      this.finished.catch(() => {});
      this.ready = Promise.resolve(this);
    }
    // Live: Rust calls __sarko_anim only for frames with events, so `now` is that frame's
    // time; the timeline shares performance.now()'s origin (anim/mod.rs timeline_ms).
    get currentTime() { return Math.max(now, performance.now()) - this.startTime; }
    pause() {} play() {} cancel() {} finish() {} reverse() {} persist() {} commitStyles() {}
  }
  const CSSAnimation = (globalThis.CSSAnimation = globalThis.CSSAnimation || class CSSAnimation extends CSSAnim {});
  const CSSTransition = (globalThis.CSSTransition = globalThis.CSSTransition || class CSSTransition extends CSSAnim {});

  const keyOf = (trans, name, pseudo) => (trans ? 't:' : 'a:') + pseudo + ':' + name;
  function add(id, el, trans, name, pseudo) {
    let m = css.get(id);
    if (!m) css.set(id, (m = new Map()));
    const a = new (trans ? CSSTransition : CSSAnimation)(el, trans, name, pseudo);
    m.set(keyOf(trans, name, pseudo), a);
    return a;
  }

  function onCss(id, el, type, name, pseudo) {
    const trans = type.startsWith('transition');
    const key = keyOf(trans, name, pseudo);
    let m = css.get(id);
    if (type === 'animationstart' || type === 'transitionrun') {
      // Keep the object getAnimations() already handed out before this first event.
      const a = m && m.get(key);
      if (a && a._early) { a._early = false; a.startTime = now; }
      else add(id, el, trans, name, pseudo);
    } else if (m && m.has(key)) {
      // Finished animations stay listed while they fill (until Stylo drops them: __sarko_gone).
      const a = m.get(key);
      const ended = type.endsWith('end');
      if (ended) { a.playState = 'finished'; a._done(a); }
      if (type.endsWith('cancel')) a.playState = 'idle';
      // Not transitionstart or animationiteration: it is still the same running object.
      if (type === '__sarko_gone' || type.endsWith('cancel') || (ended && trans)) { m.delete(key); if (!m.size) css.delete(id); }
    }
  }

  // CSS animations and transitions as [element, CSSAnimation | CSSTransition] for
  // getAnimations() (anim/waapi.js, which owns Web Animations and document.timeline).
  // The list is Stylo's after a style flush, so it needs no frame to have run.
  globalThis.__sarko_css_anims = () => {
    const out = [];
    for (const [id, trans, name, pseudo] of JSON.parse(N(1162))) {
      const m = css.get(id);
      let a = m && m.get(keyOf(trans, name, pseudo));
      if (!a) {
        const el = node(id);
        if (!el) continue;
        a = add(id, el, trans, name, pseudo);
        a._early = true;
        a.startTime = performance.now();
      }
      out.push([a.effect.target, a]);
    }
    return out;
  };

  // Called by Rust after each frame whose animations fired events: timeline time (ms) and
  // the events [[node id, type, name, elapsed s, pseudo], ...].
  globalThis.__sarko_anim = (t, json) => {
    now = t;
    if (!json) return 0;
    for (const [id, type, name, elapsed, pseudo] of JSON.parse(json)) {
      if (name.startsWith('__sarko_wa')) continue; // Web Animations samplers (anim/waapi.js)
      const el = node(id);
      if (!el) continue;
      onCss(id, el, type, name, pseudo);
      if (type === '__sarko_gone') continue;
      const trans = type.startsWith('transition');
      const ev = new (trans ? globalThis.TransitionEvent : globalThis.AnimationEvent)(type, Object.assign(trans ? { bubbles: true, propertyName: name } : { bubbles: true, animationName: name }, { elapsedTime: elapsed, pseudoElement: pseudo }));
      ev.isTrusted = true;
      try { el.dispatchEvent(ev); } catch (e) { console.error(String(e)); }
    }
    return 0;
  };
})();
