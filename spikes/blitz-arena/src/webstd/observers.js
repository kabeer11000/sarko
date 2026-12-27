// IntersectionObserver and ResizeObserver (observers stream, tasks/observers.md), run in the
// HTML "update the rendering" steps: jsdom.rs run_frame calls __sarko_observe(frame time)
// after the animation frame callbacks, while something is observed (op 58 arms it) and only
// when the DOM, layout or scroll position changed. Geometry is native (webstd/observe.rs,
// ops 821/822). Evaluated after webstd/perf.js, which provides the frame clock.
// https://w3c.github.io/IntersectionObserver/  https://drafts.csswg.org/resize-observer/
(function () {
  const W = globalThis;
  const dom = W.__sarko_webstd.hooks;
  const { N, OP, report, task } = W.__sarko_webstd;
  delete W.__sarko_webstd;
  const S = new WeakMap(); // object -> internal slots
  const slot = (o) => { const s = S.get(o); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const KEY = {};
  // WebIDL shapes: attributes are enumerable getters named "get x", operations enumerable.
  const attrs = (C, names, get) => {
    for (const k of names) {
      const g = function () { return get(slot(this), k, this); };
      Object.defineProperty(g, 'name', { value: 'get ' + k });
      Object.defineProperty(C.prototype, k, { get: g, enumerable: true, configurable: true });
    }
  };
  const ops = (C) => { for (const k of Object.getOwnPropertyNames(C.prototype)) if (k !== 'constructor') { const d = Object.getOwnPropertyDescriptor(C.prototype, k); if (d.value) Object.defineProperty(C.prototype, k, { enumerable: true }); } };
  // CSSOM View document.scrollingElement: the root element (standards mode), body in quirks mode.
  if (!('scrollingElement' in W.Document.prototype)) Object.defineProperty(W.Document.prototype, 'scrollingElement', { get() { return this.compatMode === 'BackCompat' ? this.body : this.documentElement; }, enumerable: true, configurable: true });
  const isEl = (x) => x !== null && typeof x === 'object' && x.nodeType === 1 && '__sarko_id' in x;
  const rect = (a, i) => new W.DOMRectReadOnly(a[i], a[i + 1], a[i + 2], a[i + 3]);
  const empty = () => new W.DOMRectReadOnly(0, 0, 0, 0);

  // ------------------------------------------------------------------ IntersectionObserver
  // "parse a margin" (rootMargin / scrollMargin): 1-4 absolute lengths or percentages.
  const ABS = { px: 1, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, in: 96, pt: 4 / 3, pc: 16 };
  function parseMargin(v, what) {
    const toks = String(v).trim() === '' ? ['0px'] : String(v).trim().split(/\s+/);
    const bad = () => { throw new DOMException(`Failed to construct 'IntersectionObserver': ${what} must be specified in pixels or percent.`, 'SyntaxError'); };
    if (toks.length > 4) bad();
    const out = toks.map((t) => {
      const m = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(%|[a-z]+)$/i.exec(t);
      if (!m) bad();
      const n = Number(m[1]), u = m[2].toLowerCase();
      if (u === '%') return [n, '%'];
      if (!(u in ABS)) bad();
      // Other absolute units convert to whole pixels (as Blink and Gecko serialize them).
      return [u === 'px' ? n : Math.trunc(n * ABS[u]), 'px'];
    });
    const [t, r = t, b = t, l = r] = out;
    return [t, r, b, l];
  }
  const fmtMargin = (m) => m.map(([n, u]) => n + u).join(' ');
  // Margins applied to a rect (percentages of its width for left/right, height for top/bottom).
  const applyMargin = (r, m) => {
    const v = (i) => (m[i][1] === '%' ? (m[i][0] / 100) * (i % 2 ? r[2] : r[3]) : m[i][0]);
    return [r[0] - v(3), r[1] - v(0), r[2] + v(1) + v(3), r[3] + v(0) + v(2)];
  };
  const inter = (a, b) => {
    const x0 = Math.max(a[0], b[0]), y0 = Math.max(a[1], b[1]);
    const x1 = Math.min(a[0] + a[2], b[0] + b[2]), y1 = Math.min(a[1] + a[3], b[1] + b[3]);
    return x1 >= x0 && y1 >= y0 ? [x0, y0, x1 - x0, y1 - y0] : null;
  };

  const ios = new Set(); // observers with targets: the document's IntersectionObservers
  let ioTaskQueued = false;
  class IntersectionObserverEntry {
    constructor(init) {
      if (init === undefined || init === null || typeof init !== 'object') throw new TypeError("Failed to construct 'IntersectionObserverEntry': 1 argument required.");
      const r = (x) => (x == null ? null : x instanceof W.DOMRectReadOnly ? x : W.DOMRectReadOnly.fromRect(x));
      S.set(this, { time: Number(init.time) || 0, rootBounds: r(init.rootBounds), boundingClientRect: r(init.boundingClientRect) || empty(), intersectionRect: r(init.intersectionRect) || empty(),
        isIntersecting: !!init.isIntersecting, isVisible: !!init.isVisible, intersectionRatio: Number(init.intersectionRatio) || 0, target: init.target });
    }
  }
  attrs(IntersectionObserverEntry, ['time', 'rootBounds', 'boundingClientRect', 'intersectionRect', 'isIntersecting', 'isVisible', 'intersectionRatio', 'target'], (s, k) => s[k]);

  class IntersectionObserver {
    constructor(callback, options) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'IntersectionObserver': The callback provided as parameter 1 is not a function.");
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError("Failed to construct 'IntersectionObserver': The provided value is not of type 'IntersectionObserverInit'.");
      const o = options || {};
      // Dictionary members in lexicographic order (WebIDL).
      const delay = o.delay === undefined ? 0 : Number(o.delay);
      const root = o.root === undefined ? null : o.root;
      if (root !== null && !isEl(root) && !(root instanceof W.Document)) throw new TypeError("Failed to construct 'IntersectionObserver': The provided value is not of type '(Document or Element)'.");
      const rootMargin = parseMargin(o.rootMargin === undefined ? '0px' : o.rootMargin, 'rootMargin');
      const scrollMargin = parseMargin(o.scrollMargin === undefined ? '0px' : o.scrollMargin, 'scrollMargin');
      let th = o.threshold === undefined ? [0] : (typeof o.threshold === 'object' && o.threshold !== null ? Array.from(o.threshold) : [o.threshold]);
      th = th.map(Number);
      if (th.some((t) => !Number.isFinite(t))) throw new TypeError("Failed to construct 'IntersectionObserver': The provided double value is non-finite.");
      for (const t of th) if (!(t >= 0 && t <= 1)) throw new RangeError("Failed to construct 'IntersectionObserver': Threshold values must be numbers between 0 and 1");
      if (!th.length) th = [0];
      th.sort((a, b) => a - b);
      const trackVisibility = !!o.trackVisibility;
      if (trackVisibility && !(delay >= 100)) throw new DOMException("Failed to construct 'IntersectionObserver': To enable the 'trackVisibility' option, you must also use a 'delay' option with a value of at least 100.", 'NotSupportedError');
      S.set(this, { callback, root, rootMargin, scrollMargin, sm: scrollMargin.every(([n]) => n === 0) ? '' : fmtMargin(scrollMargin),
        thresholds: Object.freeze(th), delay: Number.isFinite(delay) ? delay : 0, trackVisibility, targets: new Map(), queue: [] });
    }
    observe(target) {
      const s = slot(this);
      if (!isEl(target)) throw new TypeError("Failed to execute 'observe' on 'IntersectionObserver': parameter 1 is not of type 'Element'.");
      if (s.targets.has(target)) return;
      s.targets.set(target, { prevIndex: -1, prevHit: false, last: -Infinity });
      ios.add(this);
      N(OP.observe);
    }
    unobserve(target) {
      const s = slot(this);
      if (!isEl(target)) throw new TypeError("Failed to execute 'unobserve' on 'IntersectionObserver': parameter 1 is not of type 'Element'.");
      s.targets.delete(target);
      if (!s.targets.size) ios.delete(this);
    }
    disconnect() { const s = slot(this); s.targets.clear(); ios.delete(this); }
    takeRecords() { const s = slot(this); const q = s.queue; s.queue = []; return q; }
  }
  ops(IntersectionObserver);
  attrs(IntersectionObserver, ['root', 'rootMargin', 'scrollMargin', 'thresholds', 'delay', 'trackVisibility'], (s, k) => (k === 'rootMargin' || k === 'scrollMargin' ? fmtMargin(s[k]) : s[k]));

  // "run the update intersection observations steps" for one observer.
  function updateIO(o, time) {
    const s = S.get(o);
    const root = s.root;
    const rootId = root && root.nodeType === 1 ? root.__sarko_id : -1;
    for (const [target, reg] of s.targets) {
      if (time - reg.last < s.delay) continue;
      reg.last = time;
      let hit = false, ratio = 0, idx = 0, tr = null, ir = null;
      // Explicit roots must be connected, in the target's document and an ancestor in the
      // containing block chain (checked natively, flag 2).
      const g = target.isConnected && (!root || (root.nodeType === 9 ? root === target.ownerDocument : root.isConnected && root.ownerDocument === target.ownerDocument)) ? N(OP.intersect, target.__sarko_id, rootId, s.sm) : null;
      let rb = g ? applyMargin([g[5], g[6], g[7], g[8]], s.rootMargin) : null;
      if (!rb) {
        const vw = N(OP.viewport, 0), vh = N(OP.viewport, 1);
        rb = root && root.nodeType === 1 ? null : applyMargin([0, 0, vw, vh], s.rootMargin);
      }
      if (g && g[0] & 1 && g[0] & 2) {
        tr = [g[1], g[2], g[3], g[4]];
        const clip = g[0] & 4 ? [g[9], g[10], g[11], g[12]] : null;
        const r = clip && inter(clip, rb);
        if (r) {
          hit = true;
          ir = r;
          const area = tr[2] * tr[3];
          ratio = area > 0 ? Math.min(1, (r[2] * r[3]) / area) : 1;
          idx = 0;
          while (idx < s.thresholds.length && s.thresholds[idx] <= ratio) idx++;
          // Below the first threshold the target does not count as intersecting (Blink, Gecko, WPT).
          if (idx === 0) hit = false;
        }
      }
      if (idx !== reg.prevIndex || hit !== reg.prevHit) {
        reg.prevIndex = idx; reg.prevHit = hit;
        const e = Object.create(IntersectionObserverEntry.prototype);
        S.set(e, { time, rootBounds: rb ? rect(rb, 0) : null, boundingClientRect: tr ? rect(tr, 0) : empty(), intersectionRect: ir ? rect(ir, 0) : empty(),
          isIntersecting: hit, isVisible: false, intersectionRatio: ratio, target });
        s.queue.push(e);
        // "queue an intersection observer task"
        if (!ioTaskQueued) { ioTaskQueued = true; task(notifyIO); }
      }
    }
  }
  function notifyIO() {
    ioTaskQueued = false;
    for (const o of [...ios]) {
      const s = S.get(o);
      if (!s.queue.length) continue;
      const q = s.queue; s.queue = [];
      try { s.callback.call(o, q, o); } catch (e) { W.reportError ? W.reportError(e) : report(e); }
    }
  }

  // ------------------------------------------------------------------ ResizeObserver
  const ros = new Set();
  const BOXES = ['border-box', 'content-box', 'device-pixel-content-box'];
  class ResizeObserverSize {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  attrs(ResizeObserverSize, ['inlineSize', 'blockSize'], (s, k) => s[k]);
  const size = (i, b) => { const z = Object.create(ResizeObserverSize.prototype); S.set(z, { inlineSize: i, blockSize: b }); return Object.freeze([z]); };
  class ResizeObserverEntry {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  attrs(ResizeObserverEntry, ['target', 'contentRect', 'borderBoxSize', 'contentBoxSize', 'devicePixelContentBoxSize'], (s, k) => s[k]);
  // Box sizes of a target: [kind, cw, ch, bw, bh, padding left, padding top, vertical].
  const measure = (el) => (el.isConnected ? N(OP.boxSizes, el.__sarko_id) : [1, 0, 0, 0, 0, 0, 0, 0]);
  // "calculate box size" of one observed box: [inline, block].
  const boxOf = (m, box) => {
    const dpr = W.devicePixelRatio || 1;
    const [w, h] = box === 'border-box' ? [m[3], m[4]] : box === 'content-box' ? [m[1], m[2]] : [Math.round(m[1] * dpr), Math.round(m[2] * dpr)];
    return m[7] ? [h, w] : [w, h];
  };
  // Depth in the flat tree (shadow-including).
  const depthOf = (el) => { let d = 0; for (let n = el; n; n = n.parentNode || n.host) d++; return d; };

  class ResizeObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'ResizeObserver': The callback provided as parameter 1 is not a function.");
      S.set(this, { callback, targets: new Map(), active: [], skipped: false });
    }
    observe(target, options) {
      const s = slot(this);
      if (!isEl(target)) throw new TypeError("Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.");
      const box = options == null || options.box === undefined ? 'content-box' : String(options.box);
      if (!BOXES.includes(box)) throw new TypeError(`Failed to execute 'observe' on 'ResizeObserver': The provided value '${box}' is not a valid enum value of type ResizeObserverBoxOptions.`);
      s.targets.delete(target);
      // lastReportedSizes starts as -1 x -1: the first observation always fires, even at 0x0.
      s.targets.set(target, { box, last: [-1, -1] });
      ros.add(this);
      N(OP.observe);
    }
    unobserve(target) {
      const s = slot(this);
      if (!isEl(target)) throw new TypeError("Failed to execute 'unobserve' on 'ResizeObserver': parameter 1 is not of type 'Element'.");
      s.targets.delete(target);
      if (!s.targets.size) ros.delete(this);
    }
    disconnect() { const s = slot(this); s.targets.clear(); s.active = []; ros.delete(this); }
  }
  ops(ResizeObserver);

  // "gather active resize observations at depth"; returns [has active, has skipped].
  function gather(depth) {
    let active = false, skipped = false;
    for (const o of ros) {
      const s = S.get(o);
      s.active = [];
      for (const [el, ob] of s.targets) {
        const m = measure(el);
        const cur = boxOf(m, ob.box);
        if (cur[0] === ob.last[0] && cur[1] === ob.last[1]) continue;
        if (depthOf(el) > depth) { s.active.push([el, ob, m]); active = true; } else skipped = true;
      }
    }
    return [active, skipped];
  }
  // "broadcast active resize observations"; returns the shallowest depth delivered.
  function broadcast() {
    let shallowest = Infinity;
    for (const o of [...ros]) {
      const s = S.get(o);
      if (!s.active.length) continue;
      const entries = s.active.map(([el, ob, m]) => {
        const e = Object.create(ResizeObserverEntry.prototype);
        const dpr = W.devicePixelRatio || 1;
        const v = m[7];
        S.set(e, { target: el, contentRect: new W.DOMRectReadOnly(m[5], m[6], m[1], m[2]),
          borderBoxSize: size(...(v ? [m[4], m[3]] : [m[3], m[4]])), contentBoxSize: size(...(v ? [m[2], m[1]] : [m[1], m[2]])),
          devicePixelContentBoxSize: size(...(v ? [Math.round(m[2] * dpr), Math.round(m[1] * dpr)] : [Math.round(m[1] * dpr), Math.round(m[2] * dpr)])) });
        ob.last = boxOf(m, ob.box);
        shallowest = Math.min(shallowest, depthOf(el));
        return e;
      });
      s.active = [];
      try { s.callback.call(o, entries, o); } catch (e) { W.reportError ? W.reportError(e) : report(e); }
    }
    return shallowest;
  }
  function runRO() {
    let depth = 0;
    let [active, skipped] = gather(depth);
    while (active) {
      depth = broadcast();
      [active, skipped] = gather(depth);
    }
    if (skipped) {
      // "deliver resize loop error notification"
      const ev = new W.ErrorEvent('error', { message: 'ResizeObserver loop completed with undelivered notifications.', cancelable: true });
      ev.isTrusted = true;
      W.dispatchEvent(ev);
    }
  }

  // Rendering steps other streams add (perf.js: paint timing). A step returns true while it
  // still wants rendering opportunities.
  const steps = dom.renderSteps || (dom.renderSteps = []);
  W.__sarko_observe = (t) => {
    const time = dom.frameTime ? dom.frameTime(t) : W.performance.now();
    if (ros.size) runRO();
    for (const o of [...ios]) updateIO(o, time);
    for (let i = steps.length - 1; i >= 0; i--) if (!steps[i](time)) steps.splice(i, 1);
    return ios.size || ros.size || steps.length ? 1 : 0;
  };
  Object.defineProperty(IntersectionObserver, 'length', { value: 1 });
  Object.defineProperty(ResizeObserver.prototype.observe, 'length', { value: 1 });
  for (const C of [IntersectionObserver, IntersectionObserverEntry, ResizeObserver, ResizeObserverEntry, ResizeObserverSize]) {
    Object.defineProperty(W, C.name, { value: C, writable: true, enumerable: false, configurable: true });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
  }
})();
