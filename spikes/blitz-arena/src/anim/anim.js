(function () {
  // CSS animation/transition events, document.timeline, getAnimations() and element.animate()
  // (Web Animations basics). Rust (anim.rs) calls __sarko_anim(timeline ms, events json) after
  // every frame in which the document has animations. element.animate() compiles its keyframes
  // into an @keyframes rule plus an entry in the element's inline `animation` list, so Stylo
  // interpolates, ticks and hibernates it exactly like a CSS animation; every play/pause/seek
  // re-issues the entry under a fresh name with a delay that encodes the current time.
  if (globalThis.__sarko_anim) return;
  let now = 0; // document timeline time (ms) at the last frame

  let grabbed = null;
  window.addEventListener('__sarko_agrab', (e) => { grabbed = e.target; });
  const node = (id) => { grabbed = null; globalThis.__sarko_event(id, '__sarko_agrab'); return grabbed; };

  const timeline = { get currentTime() { return now; } };
  try { Object.defineProperty(document, 'timeline', { configurable: true, get: () => timeline }); } catch (e) {}
  globalThis.DocumentTimeline = Object.hasOwn(globalThis, 'DocumentTimeline') ? globalThis.DocumentTimeline : function DocumentTimeline() { return timeline; };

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
  const animEvent = (type, a, extra) => Object.assign(new Event(type), { currentTime: a.currentTime, timelineTime: now }, extra || {});

  // CSS animations and transitions seen through events, per element (for getAnimations()).
  const css = new Map(); // node id -> Map(key -> CSSAnimation | CSSTransition)
  class CSSAnim extends Emitter {
    constructor(el, trans, name, pseudo) {
      super();
      this.effect = { target: el, pseudoElement: pseudo || null, getTiming: () => ({}), getComputedTiming: () => ({}) };
      if (trans) this.transitionProperty = name; else this.animationName = name;
      this.playState = 'running';
      this.timeline = timeline;
      this.startTime = now;
      this.finished = new Promise((res) => { this._done = res; });
      this.finished.catch(() => {});
      this.ready = Promise.resolve(this);
    }
    get currentTime() { return now - this.startTime; }
    pause() {} play() {} cancel() {} finish() {} reverse() {} persist() {} commitStyles() {}
  }
  const CSSAnimation = (globalThis.CSSAnimation = Object.hasOwn(globalThis, 'CSSAnimation') ? globalThis.CSSAnimation : class CSSAnimation extends CSSAnim {});
  const CSSTransition = (globalThis.CSSTransition = Object.hasOwn(globalThis, 'CSSTransition') ? globalThis.CSSTransition : class CSSTransition extends CSSAnim {});

  function onCss(id, el, type, name, pseudo) {
    const trans = type.startsWith('transition');
    const key = (trans ? 't:' : 'a:') + pseudo + ':' + name;
    let m = css.get(id);
    if (type === 'animationstart' || type === 'transitionrun') {
      if (!m) css.set(id, (m = new Map()));
      m.set(key, new (trans ? CSSTransition : CSSAnimation)(el, trans, name, pseudo));
    } else if (m && m.has(key)) {
      // Finished animations stay listed while they fill (until Stylo drops them: __sarko_gone).
      const a = m.get(key);
      const ended = type.endsWith('end');
      if (ended) { a.playState = 'finished'; a._done(a); }
      if (type.endsWith('cancel')) a.playState = 'idle';
      if (!ended || trans) { m.delete(key); if (!m.size) css.delete(id); }
    }
  }

  // ---- element.animate() ------------------------------------------------------------
  let seq = 0;
  let sheet = null;
  const kebab = (p) => (p === 'cssFloat' ? 'float' : p.startsWith('--') ? p : p.replace(/[A-Z]/g, (c) => '-' + c.toLowerCase()));
  const META = new Set(['offset', 'easing', 'composite']);

  // Keyframes (array or property-indexed form) -> [{ offset, easing, props: [[css name, value]] }]
  function normalize(kf) {
    if (!kf) return [];
    let list;
    if (Array.isArray(kf)) {
      list = kf.map((f) => ({ offset: f.offset == null ? null : +f.offset, easing: f.easing, props: Object.keys(f).filter((k) => !META.has(k)).map((k) => [kebab(k), String(f[k])]) }));
    } else {
      const at = new Map();
      for (const k of Object.keys(kf).filter((k) => !META.has(k))) {
        const vs = Array.isArray(kf[k]) ? kf[k] : [kf[k]];
        vs.forEach((v, i) => {
          const off = vs.length === 1 ? 1 : i / (vs.length - 1);
          if (!at.has(off)) at.set(off, { offset: off, easing: typeof kf.easing === 'string' ? kf.easing : undefined, props: [] });
          at.get(off).props.push([kebab(k), String(v)]);
        });
      }
      list = [...at.values()].sort((a, b) => a.offset - b.offset);
    }
    // Missing offsets: first 0, last 1 (a lone keyframe is the end state), the rest spread evenly.
    if (list.length === 1 && list[0].offset == null) list[0].offset = 1;
    if (list.length > 1) {
      if (list[0].offset == null) list[0].offset = 0;
      if (list[list.length - 1].offset == null) list[list.length - 1].offset = 1;
    }
    for (let i = 1; i < list.length; i++) {
      if (list[i].offset != null) continue;
      let j = i;
      while (list[j].offset == null) j++;
      const a = list[i - 1].offset, b = list[j].offset;
      for (let k = i; k < j; k++) list[k].offset = a + ((b - a) * (k - i + 1)) / (j - i + 1);
    }
    return list;
  }

  function timing(o) {
    if (typeof o === 'number' || o == null) o = { duration: o || 0 };
    const d = o.duration === 'auto' ? 0 : +o.duration || 0;
    return { duration: d, delay: +o.delay || 0, endDelay: +o.endDelay || 0, iterations: o.iterations == null ? 1 : +o.iterations, direction: o.direction || 'normal', fill: o.fill || 'auto', easing: o.easing || 'linear', iterationStart: 0 };
  }

  const FLIP = { normal: 'reverse', reverse: 'normal', alternate: 'alternate-reverse', 'alternate-reverse': 'alternate' };

  function rule(name, frames) {
    return '@keyframes ' + name + ' {' + frames.map((f) => ' ' + +(f.offset * 100).toFixed(4) + '% {' + f.props.map(([k, v]) => k + ':' + v + ';').join('') + (f.easing ? 'animation-timing-function:' + f.easing + ';' : '') + '}').join('') + ' }';
  }

  function writeList(el) {
    const list = (el.__sarko_wa || []).filter((a) => a._name);
    el.style.setProperty('animation', list.map((a) => a._css).join(', '));
  }

  class Animation extends Emitter {
    constructor(effect, tl) {
      super();
      this.effect = effect || null;
      if (effect) effect._anim = this;
      this.timeline = tl || timeline;
      this.id = '';
      this.onfinish = this.oncancel = this.onremove = null;
      this.replaceState = 'active';
      this._state = 'idle';
      this._t0 = null; // timeline time the current run started at (null: pending first frame)
      this._c0 = 0; // position along the current playback direction at _t0
      this._rev = false;
      this._name = null;
      this._promise();
    }
    _promise() {
      this.finished = new Promise((res, rej) => { this._res = res; this._rej = rej; });
      this.finished.catch(() => {});
      this.ready = Promise.resolve(this);
    }
    get _end() { const t = this.effect._t; return Math.max(0, t.delay + t.duration * t.iterations + t.endDelay); }
    get playState() { return this._state; }
    get pending() { return this._state === 'running' && this._t0 === null; }
    get playbackRate() { return this._rev ? -1 : 1; }
    set playbackRate(v) { if ((v < 0) !== this._rev) this.reverse(); }
    get startTime() { return this._state === 'running' && this._t0 !== null ? this._t0 - this._c0 : null; }
    get _pos() {
      const c = this._state === 'running' && this._t0 !== null ? this._c0 + (now - this._t0) : this._c0;
      return Math.min(Math.max(c, 0), this._end);
    }
    get currentTime() { return this._state === 'idle' ? null : this._rev ? this._end - this._pos : this._pos; }
    set currentTime(v) { v = Math.min(Math.max(+v || 0, 0), this._end); this._c0 = this._rev ? this._end - v : v; this._t0 = null; if (this._state === 'idle' || this._state === 'finished') this._state = 'paused'; this._apply(); }
    // (Re)issue the CSS animation for the current state.
    _apply() {
      const el = this.effect && this.effect.target;
      if (!el || !el.style) return;
      const t = this.effect._t;
      if (!el.__sarko_wa) el.__sarko_wa = [];
      if (!el.__sarko_wa.includes(this)) el.__sarko_wa.push(this);
      if (this._state === 'idle') {
        this._name = null;
      } else {
        const total = t.duration * t.iterations;
        if (total <= 0 || !t.duration) {
          // Stylo ignores zero-duration animations: finish here.
          this._name = null;
          if (this._state === 'running') Promise.resolve().then(() => this._finished());
        } else {
          this._name = '__sarko_wa' + ++seq;
          if (!sheet) { sheet = document.createElement('style'); (document.head || document.documentElement).appendChild(sheet); }
          this._rule = rule(this._name, this.effect._kf);
          live.add(this);
          sheet.textContent = allRules();
          const iters = t.iterations === Infinity ? 'infinite' : t.iterations;
          const fill = t.fill === 'auto' ? 'none' : t.fill;
          const dir = this._rev ? FLIP[t.direction] || 'reverse' : t.direction;
          const at = this._c0;
          const play = this._state === 'running' ? 'running' : 'paused';
          this._css = this._name + ' ' + t.duration + 'ms ' + t.easing + ' ' + (t.delay - at) + 'ms ' + iters + ' ' + dir + ' ' + fill + ' ' + play;
        }
      }
      writeList(el);
    }
    _finished() {
      if (this._state !== 'running') return;
      this._c0 = this._end;
      this._t0 = null;
      this._state = 'finished';
      if (this.effect._t.fill === 'none' || this.effect._t.fill === 'auto') { this._name = null; writeList(this.effect.target); sheet.textContent = allRules(); }
      this._res(this);
      this.dispatchEvent(animEvent('finish', this));
    }
    play() {
      if (this._state === 'running') return;
      if (this._state === 'finished' || this._state === 'idle') { this._c0 = 0; if (this._state === 'finished') this._promise(); }
      this._state = 'running';
      this._t0 = null;
      this._apply();
    }
    pause() {
      if (this._state === 'paused') return;
      this._c0 = this._state === 'idle' ? 0 : this._pos;
      this._t0 = null;
      this._state = 'paused';
      this._apply();
    }
    cancel() {
      if (this._state === 'idle') return;
      this._state = 'idle';
      this._t0 = null;
      this._c0 = 0;
      this._apply();
      sheet && (sheet.textContent = allRules());
      const err = new Error('Animation was canceled'); err.name = 'AbortError';
      this._rej(err);
      this._promise();
      this.dispatchEvent(animEvent('cancel', this));
    }
    finish() { this._c0 = this._end; this._t0 = null; this._state = 'running'; this._apply(); }
    reverse() { const p = this._state === 'idle' ? this._end : this._pos; this._rev = !this._rev; this._c0 = this._end - p; this._t0 = null; if (this._state !== 'running') this._promise(); this._state = 'running'; this._apply(); }
    updatePlaybackRate(v) { this.playbackRate = v; }
    persist() { this.replaceState = 'persisted'; }
    commitStyles() {
      const el = this.effect.target, kf = this.effect._kf;
      const last = this._rev ? kf[0] : kf[kf.length - 1];
      if (last) for (const [k, v] of last.props) el.style.setProperty(k, v);
    }
  }
  function allRules() {
    const out = [];
    for (const a of live) if (a._name) out.push(a._rule);
    return out.join('\n');
  }
  const live = new Set();

  class KeyframeEffect {
    constructor(target, kf, opts) {
      this.target = target;
      this._kf = normalize(kf);
      this._t = timing(opts);
      this.pseudoElement = (opts && opts.pseudoElement) || null;
    }
    getKeyframes() { return this._kf.map((f) => Object.assign({ offset: f.offset, computedOffset: f.offset, easing: f.easing || 'linear', composite: 'auto' }, Object.fromEntries(f.props.map(([k, v]) => [k.replace(/-([a-z])/g, (_, c) => c.toUpperCase()), v])))); }
    setKeyframes(kf) { this._kf = normalize(kf); }
    getTiming() { return Object.assign({}, this._t); }
    updateTiming(t) { Object.assign(this._t, timing(Object.assign({}, this._t, t))); }
    getComputedTiming() {
      const t = this._t, a = this._anim;
      const local = a ? a.currentTime : null;
      const active = t.duration * t.iterations;
      const into = local == null ? 0 : Math.min(Math.max(local - t.delay, 0), active);
      const iter = t.duration ? Math.min(Math.floor(into / t.duration), Math.max(t.iterations - 1, 0)) : 0;
      return Object.assign({}, t, { activeDuration: active, endTime: t.delay + active + t.endDelay, localTime: local, currentIteration: local == null ? null : iter, progress: local == null || !t.duration ? null : (into - iter * t.duration) / t.duration });
    }
  }

  globalThis.Animation = Animation;
  globalThis.KeyframeEffect = KeyframeEffect;

  const EP = (globalThis.Element || Object.getPrototypeOf(document.documentElement).constructor).prototype;
  EP.animate = function (kf, opts) {
    const a = new Animation(new KeyframeEffect(this, kf, opts));
    if (opts && opts.id) a.id = String(opts.id);
    a.play();
    return a;
  };
  const waOf = (el) => (el.__sarko_wa || []).filter((a) => a._state === 'running' || a._state === 'paused' || (a._state === 'finished' && a._name));
  const cssOf = (el) => [...(css.get(el.__sarko_id) || new Map()).values()];
  EP.getAnimations = function (o) {
    const out = [...cssOf(this), ...waOf(this)];
    if (o && o.subtree) for (const d of this.querySelectorAll('*')) out.push(...cssOf(d), ...waOf(d));
    return out;
  };
  document.getAnimations = () => { const out = []; for (const m of css.values()) out.push(...m.values()); for (const a of live) if (a.effect && a.effect.target) out.push(...waOf(a.effect.target).filter((x) => x === a)); return out; };

  const byName = (el, name) => (el.__sarko_wa || []).find((a) => a._name === name);

  // Called by Rust after each frame with animations: timeline time (ms) and events
  // [[node id, type, name, elapsed s, pseudo], ...].
  globalThis.__sarko_anim = (t, json) => {
    now = t;
    for (const a of live) {
      if (a._state === 'running' && a._t0 === null && a._name) a._t0 = now;
      if (!a._name && (a._state === 'idle' || a._state === 'finished')) live.delete(a);
    }
    if (!json) return 0;
    for (const [id, type, name, elapsed, pseudo] of JSON.parse(json)) {
      const el = node(id);
      if (!el) continue;
      if (name.startsWith('__sarko_wa')) {
        const a = byName(el, name);
        if (a && type === 'animationend') a._finished();
        continue;
      }
      onCss(id, el, type, name, pseudo);
      if (type === '__sarko_gone') continue;
      const trans = type.startsWith('transition');
      const ev = new (trans ? globalThis.TransitionEvent : globalThis.AnimationEvent)(type, { bubbles: true });
      Object.assign(ev, trans ? { propertyName: name } : { animationName: name }, { elapsedTime: elapsed, pseudoElement: pseudo, isTrusted: true });
      try { el.dispatchEvent(ev); } catch (e) { console.error(String(e)); }
    }
    return 0;
  };
})();
