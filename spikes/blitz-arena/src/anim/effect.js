// Web Animations: easing functions, effect timing and keyframe effects (animations stream).
// https://drafts.csswg.org/web-animations-1/ (timing model section 4, keyframe effects
// section 5, programming interface section 6); https://drafts.csswg.org/css-easing-1/.
// Animation, timelines and the frame update are in waapi.js, which takes the internals this
// file leaves in globalThis.__sarko_wa (and deletes it). Effect values are not computed here:
// Stylo interpolates and composites them (anim/mod.rs ops 1160/1161), fed with the
// transformed progress this timing model computes. CSS names are used inside, IDL names
// (camelCase, cssFloat, cssOffset) at the API.
(function () {
  'use strict';
  const W = globalThis;
  const S = new WeakMap(); // effect -> internal slots
  const KEY = {}; // constructor token: AnimationEffect is abstract
  const slot = (o) => { const s = S.get(o); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const named = (name, f) => (Object.defineProperty(f, 'name', { value: name }), f);

  // ------------------------------------------------------------------ easing
  // https://drafts.csswg.org/css-easing-1/#cubic-bezier-easing-functions
  function cubicBezier(x1, y1, x2, y2) {
    const bx = (t) => 3 * x1 * t * (1 - t) * (1 - t) + 3 * x2 * t * t * (1 - t) + t * t * t;
    const by = (t) => 3 * y1 * t * (1 - t) * (1 - t) + 3 * y2 * t * t * (1 - t) + t * t * t;
    const dx = (t) => 3 * x1 * (1 - t) * (1 - t) + 6 * (x2 - x1) * t * (1 - t) + 3 * (1 - x2) * t * t;
    const solve = (x) => {
      let t = x;
      for (let i = 0; i < 8; i++) {
        const e = bx(t) - x, d = dx(t);
        if (Math.abs(e) < 1e-9) return t;
        if (Math.abs(d) < 1e-9) break;
        t -= e / d;
      }
      let lo = 0, hi = 1;
      t = x;
      for (let i = 0; i < 60 && lo < hi; i++) {
        const e = bx(t);
        if (Math.abs(e - x) < 1e-9) return t;
        if (x > e) lo = t; else hi = t;
        t = (lo + hi) / 2;
      }
      return t;
    };
    return (x) => {
      // Outside [0, 1]: extend linearly along the tangent at the nearest end point.
      if (x < 0) {
        const g = x1 > 0 ? y1 / x1 : !y1 && x2 > 0 ? y2 / x2 : 0;
        return g * x;
      }
      if (x > 1) {
        const g = x2 < 1 ? (y2 - 1) / (x2 - 1) : x2 === 1 && x1 < 1 ? (y1 - 1) / (x1 - 1) : 0;
        return 1 + g * (x - 1);
      }
      return by(solve(x));
    };
  }

  // https://drafts.csswg.org/css-easing-1/#step-easing-algo
  function stepsFn(n, pos) {
    const jumps = pos === 'jump-both' ? n + 1 : pos === 'jump-none' ? n - 1 : n;
    return (x, before) => {
      let step = Math.floor(x * n);
      if (pos === 'jump-start' || pos === 'start' || pos === 'jump-both') step++;
      if (before && (x * n) % 1 === 0) step--;
      if (x >= 0 && step < 0) step = 0;
      if (x <= 1 && step > jumps) step = jumps;
      return step / jumps;
    };
  }

  // https://drafts.csswg.org/css-easing-2/#linear-easing-function-output
  function linearFn(args) {
    const pts = [];
    for (const part of args) {
      const m = part.trim().split(/\s+/);
      const out = parseFloat(m[0]);
      const ins = m.slice(1).map((p) => parseFloat(p) / 100);
      if (!ins.length) pts.push([out, null]);
      for (const i of ins) pts.push([out, i]);
    }
    if (pts[0][1] === null) pts[0][1] = 0;
    if (pts[pts.length - 1][1] === null) pts[pts.length - 1][1] = Math.max(1, ...pts.map((p) => p[1] ?? 0));
    for (let i = 1; i < pts.length; i++) if (pts[i][1] !== null) pts[i][1] = Math.max(pts[i][1], pts.slice(0, i).reduce((m, p) => (p[1] === null ? m : Math.max(m, p[1])), 0));
    for (let i = 1; i < pts.length; i++) {
      if (pts[i][1] !== null) continue;
      let j = i;
      while (pts[j][1] === null) j++;
      const a = pts[i - 1][1], b = pts[j][1];
      for (let k = i; k < j; k++) pts[k][1] = a + ((b - a) * (k - i + 1)) / (j - i + 1);
    }
    return (x) => {
      let i = pts.length - 2;
      for (let k = 0; k < pts.length - 1; k++) if (x < pts[k + 1][1] || (k === pts.length - 2)) { i = k; break; }
      if (x < pts[0][1]) i = 0;
      const [o1, i1] = pts[i], [o2, i2] = pts[i + 1];
      if (i2 === i1) return o2;
      return o1 + ((o2 - o1) * (x - i1)) / (i2 - i1);
    };
  }

  const KEYWORDS = { linear: [0, 0, 1, 1], ease: [0.25, 0.1, 0.25, 1], 'ease-in': [0.42, 0, 1, 1], 'ease-out': [0, 0, 0.58, 1], 'ease-in-out': [0.42, 0, 0.58, 1] };
  const linear = (x) => x;
  // A CSS <easing-function> parsed by Stylo (serialized through a probe declaration), then
  // compiled. Throws TypeError for anything else (lists, CSS-wide keywords, var()).
  let probe = null;
  const probeStyle = () => (probe || (probe = W.document.createElement('div'))).style;
  const easings = new Map();
  function parseEasing(text) {
    text = String(text);
    const hit = easings.get(text);
    if (hit) return hit;
    const st = probeStyle();
    st.removeProperty('animation-timing-function');
    st.setProperty('animation-timing-function', text);
    const s = st.getPropertyValue('animation-timing-function');
    st.removeProperty('animation-timing-function');
    let depth = 0, comma = false;
    for (const c of s) { if (c === '(') depth++; else if (c === ')') depth--; else if (c === ',' && !depth) comma = true; }
    if (!s || comma || /^(initial|inherit|unset|revert|revert-layer|default)$/i.test(s) || /var\(|env\(|attr\(/i.test(s)) {
      throw new TypeError(`'${text}' is not a valid value for easing`);
    }
    let fn;
    const m = /^([a-z-]+)\((.*)\)$/.exec(s);
    if (KEYWORDS[s]) fn = s === 'linear' ? linear : cubicBezier(...KEYWORDS[s]);
    else if (s === 'step-start') fn = stepsFn(1, 'start');
    else if (s === 'step-end') fn = stepsFn(1, 'end');
    else if (m && m[1] === 'cubic-bezier') fn = cubicBezier(...m[2].split(',').map(Number));
    else if (m && m[1] === 'steps') { const [n, p] = m[2].split(',').map((x) => x.trim()); fn = stepsFn(+n, p || 'end'); }
    else if (m && m[1] === 'linear') fn = linearFn(m[2].split(','));
    else throw new TypeError(`'${text}' is not a valid value for easing`);
    const r = { text: s, fn };
    if (easings.size > 200) easings.clear();
    easings.set(text, r);
    return r;
  }

  // ------------------------------------------------------------------ timing
  const FILLS = ['none', 'forwards', 'backwards', 'both', 'auto'];
  const DIRS = ['normal', 'reverse', 'alternate', 'alternate-reverse'];
  const enumOf = (v, list, what) => {
    const s = String(v);
    if (!list.includes(s)) throw new TypeError(`The provided value '${s}' is not a valid enum value of type ${what}.`);
    return s;
  };
  const finite = (v, what) => {
    const n = Number(v);
    if (!Number.isFinite(n)) throw new TypeError(`The provided double value for ${what} is non-finite.`);
    return n;
  };
  const defaultTiming = () => ({ delay: 0, endDelay: 0, fill: 'auto', iterationStart: 0, iterations: 1, duration: 'auto', direction: 'normal', easing: 'linear', ease: linear });

  // OptionalEffectTiming (dictionary members in lexicographic order, as WebIDL reads them),
  // validated as in https://drafts.csswg.org/web-animations-1/#update-the-timing-properties-of-an-animation-effect
  function readTiming(o) {
    if (o === undefined || o === null) return {};
    if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError('The provided value is not of type \'OptionalEffectTiming\'.');
    const t = {};
    let v;
    if ((v = o.delay) !== undefined) t.delay = finite(v, 'delay');
    if ((v = o.direction) !== undefined) t.direction = enumOf(v, DIRS, 'PlaybackDirection');
    if ((v = o.duration) !== undefined) {
      if (typeof v === 'string' || (typeof v === 'object' && v !== null && typeof v[Symbol.toPrimitive] !== 'function' && !(v instanceof Number))) {
        if (String(v) !== 'auto') throw new TypeError(`Invalid duration '${v}'`);
        t.duration = 'auto';
      } else {
        const n = Number(v);
        if (Number.isNaN(n) || n < 0) throw new TypeError(`Invalid duration '${v}'`);
        t.duration = n;
      }
    }
    if ((v = o.easing) !== undefined) t.easing = parseEasing(v);
    if ((v = o.endDelay) !== undefined) t.endDelay = finite(v, 'endDelay');
    if ((v = o.fill) !== undefined) t.fill = enumOf(v, FILLS, 'FillMode');
    if ((v = o.iterationStart) !== undefined) {
      t.iterationStart = finite(v, 'iterationStart');
      if (t.iterationStart < 0) throw new TypeError('iterationStart must be non-negative');
    }
    if ((v = o.iterations) !== undefined) {
      t.iterations = Number(v);
      if (Number.isNaN(t.iterations) || t.iterations < 0) throw new TypeError(`Invalid iterations '${v}'`);
    }
    return t;
  }
  function applyTiming(dst, t) {
    for (const k of Object.keys(t)) {
      if (k === 'easing') { dst.easing = t.easing.text; dst.ease = t.easing.fn; } else dst[k] = t[k];
    }
  }
  // (unrestricted double or EffectTiming) options: a number is the duration.
  function timingFrom(options) {
    const t = defaultTiming();
    if (typeof options === 'number' || options instanceof Number) {
      const n = Number(options);
      if (Number.isNaN(n) || n < 0) throw new TypeError(`Invalid duration '${options}'`);
      t.duration = n;
    } else applyTiming(t, readTiming(options));
    return t;
  }

  // Section 4.5, the timing model of one effect at its animation's current time.
  // https://drafts.csswg.org/web-animations-1/#calculating-the-active-duration and onwards.
  function computeTiming(s) {
    const t = s.timing;
    const iterDur = t.duration === 'auto' ? 0 : t.duration;
    const active = iterDur === 0 || t.iterations === 0 ? 0 : iterDur * t.iterations;
    const end = Math.max(t.delay + active + t.endDelay, 0);
    const anim = s.anim;
    const local = anim ? anim._currentTime() : null;
    const out = { iterDur, active, end, local, phase: 'idle', activeTime: null, overall: null, simple: null, iteration: null, directed: null, progress: null, forwards: true };
    if (local === null) return out;
    // https://drafts.csswg.org/web-animations-1/#animation-effect-phases-and-states
    const backwards = anim && anim._effectiveRate() < 0;
    const beforeActive = Math.max(Math.min(t.delay, end), 0);
    const activeAfter = Math.max(Math.min(t.delay + active, end), 0);
    if (local < beforeActive || (backwards && local === beforeActive)) out.phase = 'before';
    else if (local > activeAfter || (!backwards && local === activeAfter)) out.phase = 'after';
    else out.phase = 'active';
    // https://drafts.csswg.org/web-animations-1/#calculating-the-active-time
    const fill = t.fill === 'auto' ? 'none' : t.fill;
    if (out.phase === 'before') out.activeTime = fill === 'backwards' || fill === 'both' ? Math.max(local - t.delay, 0) : null;
    else if (out.phase === 'active') out.activeTime = local - t.delay;
    else out.activeTime = fill === 'forwards' || fill === 'both' ? Math.max(Math.min(local - t.delay, active), 0) : null;
    if (out.activeTime === null) return out;
    // https://drafts.csswg.org/web-animations-1/#calculating-the-overall-progress
    if (iterDur === 0) out.overall = out.phase === 'before' ? t.iterationStart : t.iterationStart + t.iterations;
    else out.overall = t.iterationStart + out.activeTime / iterDur;
    // Simple iteration progress.
    let simple = out.overall === Infinity ? t.iterationStart % 1 : out.overall % 1;
    if (simple === 0 && (out.phase === 'active' || out.phase === 'after') && out.activeTime === active && t.iterations !== 0) simple = 1;
    out.simple = simple;
    // Current iteration.
    if (out.phase === 'after' && t.iterations === Infinity) out.iteration = Infinity;
    else if (simple === 1) out.iteration = Math.floor(out.overall) - 1;
    else out.iteration = Math.floor(out.overall);
    // https://drafts.csswg.org/web-animations-1/#calculating-the-directed-progress
    let fwd = t.direction === 'normal';
    if (t.direction === 'alternate' || t.direction === 'alternate-reverse') {
      let d = out.iteration;
      if (t.direction === 'alternate-reverse') d += 1;
      fwd = d === Infinity || d % 2 === 0;
    }
    out.forwards = fwd;
    out.directed = fwd ? simple : 1 - simple;
    // https://drafts.csswg.org/web-animations-1/#calculating-the-transformed-progress
    const before = (out.phase === 'before' && fwd) || (out.phase === 'after' && !fwd);
    out.progress = t.ease(out.directed, before);
    return out;
  }

  // ------------------------------------------------------------------ keyframes
  // Animatable properties: known to Stylo (accepts 'initial') and not in the list of
  // properties whose animation type is "not animatable".
  const NOT_ANIMATABLE = /^(animation(-.*)?|transition(-.*)?|contain|direction|text-combine-upright|text-orientation|unicode-bidi|will-change|writing-mode|container(-.*)?|scroll-timeline(-.*)?|view-timeline(-.*)?|timeline-scope|display)$/;
  const known = new Map();
  // IDL attribute name -> CSS property name (null: not an animatable property).
  function cssName(idl) {
    if (idl.startsWith('--')) return idl;
    if (known.has(idl)) return known.get(idl);
    let css = null;
    if (idl === 'cssFloat') css = 'float';
    else if (idl === 'cssOffset') css = 'offset';
    else if (!/[-_]/.test(idl) && idl !== 'float' && idl !== 'offset' && /^[a-z]/.test(idl)) css = idl.replace(/^webkit(?=[A-Z])/, '-webkit').replace(/[A-Z]/g, (c) => '-' + c.toLowerCase());
    if (css && (NOT_ANIMATABLE.test(css) || !W.CSS.supports(css, 'initial'))) css = null;
    known.set(idl, css);
    return css;
  }
  const idlName = (css) => (css.startsWith('--') ? css : css === 'float' ? 'cssFloat' : css === 'offset' ? 'cssOffset' : css.replace(/^-webkit-/, 'webkit-').replace(/-([a-z])/g, (_, c) => c.toUpperCase()));

  // Serialize a value as Stylo parses it ('' when it is invalid for the property).
  function serialize(css, value) {
    const st = probeStyle();
    st.removeProperty(css);
    st.setProperty(css, value);
    const s = st.getPropertyValue(css);
    st.removeProperty(css);
    return s;
  }

  const COMPOSITES = ['replace', 'add', 'accumulate'];
  const COMPOSITES_AUTO = ['replace', 'add', 'accumulate', 'auto'];
  const isObj = (v) => (typeof v === 'object' && v !== null) || typeof v === 'function';
  const toStr = (v) => { if (typeof v === 'symbol') throw new TypeError('Cannot convert a Symbol value to a string'); return String(v); };
  const seq = (v, f) => { const out = []; for (const x of v) out.push(f(x)); return out; };
  const iterable = (v) => isObj(v) && v[Symbol.iterator] !== undefined && v[Symbol.iterator] !== null;
  const nullableDouble = (v) => (v === null || v === undefined ? null : finite(v, 'offset'));

  // The animation properties of a keyframe-like object, sorted by code point
  // ([[property name, CSS name]]).
  function animProps(o) {
    const out = [];
    for (const k of Object.keys(o)) {
      const css = cssName(k);
      if (css) out.push([k, css]);
    }
    return out.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  }

  // https://drafts.csswg.org/web-animations-1/#processing-a-keyframes-argument
  // Returns [{ offset, easing: {text, fn}, composite, props: Map(css -> value) }].
  function processKeyframes(input) {
    if (input === null || input === undefined) return [];
    if (!isObj(input)) throw new TypeError('Keyframes argument is not an object.');
    let frames;
    if (iterable(input)) {
      // Keyframe sequence: each item is a keyframe-like object.
      frames = [];
      for (const kf of input) {
        if (kf !== null && kf !== undefined && !isObj(kf)) throw new TypeError('Element of keyframes is not an object.');
        const o = kf || {};
        const composite = o.composite === undefined ? 'auto' : enumOf(o.composite, COMPOSITES_AUTO, 'CompositeOperationOrAuto');
        const easing = o.easing === undefined ? 'linear' : toStr(o.easing);
        const offset = nullableDouble(o.offset);
        const props = new Map();
        for (const [k, css] of animProps(o)) props.set(css, toStr(o[k]));
        frames.push({ offset, easing, composite, props });
      }
    } else {
      // Property-indexed keyframes.
      const comp = input.composite === undefined ? [] : iterable(input.composite) && typeof input.composite !== 'string'
        ? seq(input.composite, (c) => enumOf(c, COMPOSITES_AUTO, 'CompositeOperationOrAuto'))
        : enumOf(input.composite, COMPOSITES_AUTO, 'CompositeOperationOrAuto');
      const eas = input.easing === undefined ? [] : iterable(input.easing) && typeof input.easing !== 'string' ? seq(input.easing, toStr) : toStr(input.easing);
      const off = input.offset === undefined ? [] : iterable(input.offset) ? seq(input.offset, nullableDouble) : nullableDouble(input.offset);
      const at = new Map(); // computed offset -> frame
      for (const [k, css] of animProps(input)) {
        const raw = input[k];
        const values = iterable(raw) && typeof raw !== 'string' ? seq(raw, toStr) : [toStr(raw)];
        values.forEach((v, i) => {
          const o = values.length === 1 ? 1 : i / (values.length - 1);
          if (!at.has(o)) at.set(o, { offset: null, easing: 'linear', composite: 'auto', props: new Map(), computed: o });
          at.get(o).props.set(css, v);
        });
      }
      frames = [...at.values()].sort((a, b) => a.computed - b.computed);
      if (Array.isArray(off)) off.slice(0, frames.length).forEach((o, i) => { frames[i].offset = o; });
      else if (frames.length) frames[0].offset = off;
      const cycle = (list, key) => {
        if (!Array.isArray(list)) { frames.forEach((f) => { f[key] = list; }); return; }
        if (!list.length) return;
        frames.forEach((f, i) => { f[key] = list[i % list.length]; });
      };
      // Every easing given is validated, also ones no frame uses.
      if (Array.isArray(eas)) eas.forEach(parseEasing); else parseEasing(eas);
      cycle(eas, 'easing');
      cycle(comp, 'composite');
      for (const f of frames) delete f.computed;
    }
    // Offsets: in [0, 1] and loosely sorted.
    let prev = -Infinity;
    for (const f of frames) {
      if (f.offset === null) continue;
      if (f.offset < 0 || f.offset > 1) throw new TypeError('Offsets must be null or in the range [0,1].');
      if (f.offset < prev) throw new TypeError('Offsets must be monotonically non-decreasing.');
      prev = f.offset;
    }
    for (const f of frames) {
      f.easing = parseEasing(f.easing);
      // Values Stylo rejects are dropped; the rest serialized ("rgb(1,2,3)" -> "rgb(1, 2, 3)").
      for (const [css, v] of [...f.props]) {
        const s = serialize(css, v);
        if (s) f.props.set(css, s); else f.props.delete(css);
      }
    }
    return frames;
  }

  // https://drafts.csswg.org/web-animations-1/#compute-missing-keyframe-offsets
  function computedOffsets(frames) {
    const c = frames.map((f) => f.offset);
    if (c.length > 1 && c[0] === null) c[0] = 0;
    if (c.length && c[c.length - 1] === null) c[c.length - 1] = 1;
    for (let i = 1; i < c.length; i++) {
      if (c[i] !== null) continue;
      let j = i;
      while (c[j] === null) j++;
      const a = c[i - 1], b = c[j];
      for (let k = i; k < j; k++) c[k] = a + ((b - a) * (k - i + 1)) / (j - i + 1);
    }
    return c;
  }

  // ------------------------------------------------------------------ interfaces
  class AnimationEffect {
    constructor(token) {
      if (token !== KEY) throw new TypeError('Illegal constructor');
    }
    getTiming() {
      const t = slot(this).timing;
      return { delay: t.delay, direction: t.direction, duration: t.duration, easing: t.easing, endDelay: t.endDelay, fill: t.fill, iterationStart: t.iterationStart, iterations: t.iterations };
    }
    getComputedTiming() {
      const s = slot(this);
      const t = s.timing, c = computeTiming(s);
      return {
        delay: t.delay, direction: t.direction, duration: c.iterDur, easing: t.easing, endDelay: t.endDelay,
        fill: t.fill === 'auto' ? 'none' : t.fill, iterationStart: t.iterationStart, iterations: t.iterations,
        activeDuration: c.active, endTime: c.end, localTime: c.local, progress: c.progress, currentIteration: c.iteration, startTime: 0,
      };
    }
    updateTiming(timing = undefined) {
      const s = slot(this);
      applyTiming(s.timing, readTiming(timing));
      if (s.anim) s.anim._timingChanged();
    }
  }

  const PSEUDO = /^::?(before|after|marker|first-line|first-letter|placeholder|selection|backdrop)$|^::[a-z-]+(\(.*\))?$/i;
  function pseudoArg(v) {
    if (v === null || v === undefined) return null;
    const s = String(v);
    if (!s.startsWith(':') || !PSEUDO.test(s)) throw new DOMException(`'${s}' is not a valid pseudo-element.`, 'SyntaxError');
    return /^:(before|after|first-line|first-letter)$/i.test(s) ? ':' + s.toLowerCase() : s;
  }
  const elementArg = (v, what) => {
    if (v === null || v === undefined) return null;
    if (!(v instanceof W.Element)) throw new TypeError(`Failed to execute '${what}': parameter 1 is not of type 'Element'.`);
    return v;
  };

  // Timing hierarchy (Web Animations 2): there are no group effects, so an effect never has
  // a parent or siblings and before/after/replace/remove do nothing ("if effect has no
  // parent group, return").
  Object.assign(AnimationEffect.prototype, { before() {}, after() {}, replace() {}, remove() {} });
  for (const k of ['parent', 'previousSibling', 'nextSibling']) {
    Object.defineProperty(AnimationEffect.prototype, k, { get: named('get ' + k, function () { slot(this); return null; }), enumerable: true, configurable: true });
  }

  class KeyframeEffect extends AnimationEffect {
    constructor(target, keyframes, options) {
      super(KEY);
      if (arguments.length < 1) throw new TypeError("Failed to construct 'KeyframeEffect': 1 argument required, but only 0 present.");
      const src = target instanceof KeyframeEffect && arguments.length === 1 ? slot(target) : null;
      if (src) {
        // https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-keyframeeffect-source
        S.set(this, { target: src.target, pseudo: src.pseudo, frames: src.frames, composite: src.composite, iterationComposite: src.iterationComposite, timing: Object.assign({}, src.timing), anim: null, gen: 0 });
        return;
      }
      if (arguments.length < 2) throw new TypeError("Failed to construct 'KeyframeEffect': 2 arguments required, but only 1 present.");
      const el = elementArg(target, 'KeyframeEffect');
      // Option conversion (WebIDL dictionary order) happens before keyframes are processed.
      const o = typeof options === 'object' && options !== null ? options : null;
      const timing = timingFrom(options);
      const composite = o && o.composite !== undefined ? enumOf(o.composite, COMPOSITES, 'CompositeOperation') : 'replace';
      const iterationComposite = o && o.iterationComposite !== undefined ? enumOf(o.iterationComposite, ['replace', 'accumulate'], 'IterationCompositeOperation') : 'replace';
      const pseudo = o ? pseudoArg(o.pseudoElement) : null;
      S.set(this, { target: el, pseudo, frames: processKeyframes(keyframes), composite, iterationComposite, timing, anim: null, gen: 0 });
    }
    get target() { return slot(this).target; }
    set target(v) {
      const s = slot(this), el = elementArg(v, 'target');
      if (el === s.target) return;
      const old = s.target;
      s.target = el;
      if (s.anim) s.anim._targetChanged(old);
    }
    get pseudoElement() { return slot(this).pseudo; }
    set pseudoElement(v) {
      const s = slot(this);
      s.pseudo = pseudoArg(v);
      if (s.anim) s.anim._targetChanged(s.target);
    }
    get composite() { return slot(this).composite; }
    set composite(v) {
      const s = slot(this);
      s.composite = enumOf(v, COMPOSITES, 'CompositeOperation');
      s.gen++;
      if (s.anim) s.anim._keyframesChanged();
    }
    get iterationComposite() { return slot(this).iterationComposite; }
    set iterationComposite(v) {
      const s = slot(this);
      s.iterationComposite = enumOf(v, ['replace', 'accumulate'], 'IterationCompositeOperation');
    }
    getKeyframes() {
      const s = slot(this);
      const c = computedOffsets(s.frames);
      return s.frames.map((f, i) => {
        const o = { offset: f.offset, computedOffset: c[i], easing: f.easing.text, composite: f.composite };
        for (const [css, v] of f.props) o[idlName(css)] = v;
        return o;
      });
    }
    setKeyframes(keyframes) {
      const s = slot(this);
      if (arguments.length < 1) throw new TypeError("Failed to execute 'setKeyframes' on 'KeyframeEffect': 1 argument required, but only 0 present.");
      s.frames = processKeyframes(keyframes);
      s.gen++;
      if (s.anim) s.anim._keyframesChanged();
    }
  }

  // WebIDL shapes: operations and attributes enumerable, interface objects not.
  for (const C of [AnimationEffect, KeyframeEffect]) {
    for (const k of Object.getOwnPropertyNames(C.prototype)) if (k !== 'constructor') Object.defineProperty(C.prototype, k, { enumerable: true });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
    Object.defineProperty(W, C.name, { value: C, writable: true, enumerable: false, configurable: true });
  }
  Object.defineProperty(KeyframeEffect, 'length', { value: 1 });
  Object.defineProperty(AnimationEffect, 'length', { value: 0 });

  // The @keyframes rule of an effect's keyframes, named `name`. Keyframe composite and
  // easing go into each keyframe; offsets are the computed ones. Several keyframes at one
  // offset: CSS keeps the last declaration of a property, so only the first (offset 0) or
  // last (offset 1) of them should win; the inner ones only bound the interval, which
  // CSS cannot express (ponytail: duplicate inner offsets collapse to the last one).
  function keyframesRule(s, name) {
    const c = computedOffsets(s.frames);
    let body = '';
    s.frames.forEach((f, i) => {
      const pct = +(c[i] * 100).toFixed(6);
      let d = '';
      for (const [css, v] of f.props) d += css + ':' + v + ';';
      if (f.easing.text !== 'linear') d += 'animation-timing-function:' + f.easing.text + ';';
      const comp = f.composite === 'auto' ? s.composite : f.composite;
      if (comp !== 'replace') d += 'animation-composition:' + comp + ';';
      body += ' ' + pct + '% {' + d + '}';
    });
    return '@keyframes ' + name + ' {' + body + ' }';
  }

  W.__sarko_wa = { S, slot, KEY, named, parseEasing, timingFrom, readTiming, applyTiming, computeTiming, keyframesRule, KeyframeEffect, AnimationEffect, enumOf, finite, elementArg };
})();
