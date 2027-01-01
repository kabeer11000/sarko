// Performance APIs (observers stream, tasks/observers.md), evaluated after webstd/dom.js:
// High Resolution Time (timeOrigin, now, toJSON), Performance Timeline (getEntries*,
// PerformanceObserver), User Timing L3 (mark/measure with detail), Resource Timing (fetch/XHR
// via the fetch.js hook `dom.rt`, page subresources via __sarko_resource from the engine),
// Navigation Timing L2 plus the legacy performance.timing / navigation, and Paint Timing
// (first-paint / first-contentful-paint, marked in the rendering steps).
// The clock is wall time (op 820, sub-ms) so a tab revived in another process keeps one
// timeline; now() is coarsened to 0.1 ms (HR Time "coarsen time", not cross-origin isolated)
// and never goes backwards. All state is in this realm's heap (the tab arena).
// Workers evaluate it too (web/worker.rs hands over __sarko_perf): there it has no navigation
// or paint timing and no legacy timing/navigation objects (those are [Exposed=Window]).
// https://w3c.github.io/hr-time/ https://w3c.github.io/performance-timeline/
// https://w3c.github.io/user-timing/ https://w3c.github.io/resource-timing/
// https://w3c.github.io/navigation-timing/ https://w3c.github.io/paint-timing/
(function () {
  const W = globalThis;
  const win = !!W.__sarko_webstd;
  const H = W.__sarko_webstd || W.__sarko_perf;
  delete W.__sarko_perf;
  const dom = H.hooks;
  const N = H.N;
  const OP = win ? H.OP : { now: 820 }; // prelude.js OP.now (webstd/observe.rs)
  const report = win ? H.report : (e) => console.error(String(e));
  const task = win ? H.task : (f) => setTimeout(f, 0);
  const S = new WeakMap(); // object -> internal slots
  const slot = (o) => { const s = S.get(o); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const KEY = {};
  const illegal = () => { throw new TypeError('Illegal constructor'); };
  const getter = (k, f) => { Object.defineProperty(f, 'name', { value: 'get ' + k }); return f; };
  // WebIDL shapes: attributes are enumerable getters named "get x" reading the slots,
  // operations are enumerable.
  const attrs = (C, names, get) => {
    for (const k of names) Object.defineProperty(C.prototype, k, { get: getter(k, function () { return get ? get(slot(this), k, this) : slot(this)[k]; }), enumerable: true, configurable: true });
  };
  const ops = (C) => {
    for (const k of Object.getOwnPropertyNames(C.prototype)) if (k !== 'constructor' && typeof Object.getOwnPropertyDescriptor(C.prototype, k).value === 'function') Object.defineProperty(C.prototype, k, { enumerable: true });
  };
  const dbl = (v, what) => { const n = Number(v); if (!Number.isFinite(n)) throw new TypeError(`Failed to execute '${what}': The provided double value is non-finite.`); return n; };

  // ------------------------------------------------------------------ clock
  const wall = () => N(OP.now);
  const GATE = win && N(1121, '') === true; // asked once per document
  // The engine's navigation timing ([navigation start, response start, response end, body
  // bytes, status], wall ms; jsdom.rs ensure_ctx): the time origin is the navigation start.
  const navInit = W.__sarko_nav;
  delete W.__sarko_nav;
  let origin = navInit ? navInit[0] : wall();
  const coarse = (t) => Math.floor(t * 10) / 10;
  let last = 0;
  const now = () => { const t = coarse(wall() - origin); if (t > last) last = t; return last; };
  // The frame timestamp of a rendering opportunity at wall time `t` (jsdom.rs run_frame).
  dom.frameTime = (t) => (t > 0 ? Math.min(Math.max(coarse(t - origin), 0), now()) : now());

  // ------------------------------------------------------------------ entries
  class PerformanceEntry {
    constructor(k, s) { if (k !== KEY) illegal(); S.set(this, s); }
    toJSON() {
      const s = slot(this);
      const o = {};
      for (const k of s.json || BASE) o[k] = this[k];
      return o;
    }
  }
  const BASE = ['name', 'entryType', 'startTime', 'duration'];
  attrs(PerformanceEntry, BASE);
  ops(PerformanceEntry);
  const entry = (C, s) => { const e = Object.create(C.prototype); S.set(e, s); return e; };

  // Performance Timeline: buffers by entry type ("performance entry buffer map").
  const LIMIT = { mark: Infinity, measure: Infinity, navigation: 1, paint: 2, 'largest-contentful-paint': 150, longtask: 200 };
  const buffers = { mark: [], measure: [], navigation: [], paint: [], resource: [] };
  const quiet = { 'largest-contentful-paint': [], longtask: [] }; // seen by observers only, not performance.getEntries*()
  const droppedCount = { mark: 0, measure: 0, navigation: 0, paint: 0, resource: 0, 'largest-contentful-paint': 0, longtask: 0 };
  const SUPPORTED = Object.freeze(win ? ['largest-contentful-paint', 'longtask', 'mark', 'measure', 'navigation', 'paint', 'resource'] : ['mark', 'measure', 'resource']);
  const byTime = (a, b) => S.get(a).startTime - S.get(b).startTime;
  const filter = (list, name, type) => list.filter((e) => { const s = S.get(e); return (name === undefined || s.name === name) && (type === undefined || s.entryType === type); }).sort(byTime);
  const allEntries = () => [].concat(...Object.values(buffers));

  // PerformanceObserver registrations, in registration order.
  const registered = [];
  let poTaskQueued = false;
  function queuePOTask() {
    if (poTaskQueued) return;
    poTaskQueued = true;
    task(() => {
      poTaskQueued = false;
      for (const po of registered.slice()) {
        const s = S.get(po);
        if (!s.buffer.length) continue;
        const entries = s.buffer;
        s.buffer = [];
        const list = entry(PerformanceObserverEntryList, { entries });
        let dropped = null;
        if (s.requiresDropped) {
          dropped = 0;
          for (const o of s.options) for (const t of o.entryTypes || [o.type]) dropped += droppedCount[t] || 0;
          s.requiresDropped = false;
        }
        try { s.callback.call(po, list, po, dropped === null ? {} : { droppedEntriesCount: dropped }); } catch (e) { W.reportError ? W.reportError(e) : report(e); }
      }
    });
  }
  // "queue a PerformanceEntry"; addToBuffer is false for resource entries (their own buffer).
  function queueEntry(e, addToBuffer = true) {
    const type = S.get(e).entryType;
    for (const po of registered) {
      const s = S.get(po);
      if (s.options.some((o) => (o.entryTypes ? o.entryTypes.includes(type) : o.type === type))) s.buffer.push(e);
    }
    if (addToBuffer) {
      const list = buffers[type] || quiet[type];
      if (list.length < LIMIT[type]) list.push(e);
      else droppedCount[type]++;
    }
    queuePOTask();
  }

  class PerformanceObserverEntryList {
    constructor() { illegal(); }
    getEntries() { return filter(slot(this).entries); }
    getEntriesByType(type) { if (!arguments.length) throw new TypeError("Failed to execute 'getEntriesByType': 1 argument required."); return filter(slot(this).entries, undefined, String(type)); }
    getEntriesByName(name, type) { if (!arguments.length) throw new TypeError("Failed to execute 'getEntriesByName': 1 argument required."); return filter(slot(this).entries, String(name), type === undefined ? undefined : String(type)); }
  }
  ops(PerformanceObserverEntryList);

  class PerformanceObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.");
      S.set(this, { callback, buffer: [], options: [], kind: undefined, requiresDropped: false });
    }
    observe(options) {
      const s = slot(this);
      const o = options == null ? {} : options;
      if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': The provided value is not of type 'PerformanceObserverInit'.");
      // Dictionary members (lexicographic): buffered, durationThreshold, entryTypes, type.
      const buffered = o.buffered === undefined ? undefined : !!o.buffered;
      if (o.entryTypes !== undefined && (typeof o.entryTypes !== 'object' || o.entryTypes === null || typeof o.entryTypes[Symbol.iterator] !== 'function')) throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': The provided value cannot be converted to a sequence.");
      const entryTypes = o.entryTypes === undefined ? undefined : Array.from(o.entryTypes, String);
      const type = o.type === undefined ? undefined : String(o.type);
      if (entryTypes === undefined && type === undefined) throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must include either entryTypes or type arguments.");
      if (entryTypes !== undefined && (type !== undefined || buffered !== undefined)) throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must not include both entryTypes and type arguments.");
      if (s.kind === undefined) s.kind = entryTypes !== undefined ? 'multiple' : 'single';
      if (s.kind === 'single' && entryTypes !== undefined) throw new DOMException("Failed to execute 'observe' on 'PerformanceObserver': This PerformanceObserver has performed observe({type:...}, therefore it cannot perform observe({entryTypes:...})", 'InvalidModificationError');
      if (s.kind === 'multiple' && type !== undefined) throw new DOMException("Failed to execute 'observe' on 'PerformanceObserver': This observer has performed observe({entryTypes:...}, therefore it cannot perform observe({type:...})", 'InvalidModificationError');
      s.requiresDropped = true;
      if (s.kind === 'multiple') {
        const types = entryTypes.filter((t) => SUPPORTED.includes(t));
        if (!types.length) { console.warn('PerformanceObserver: no supported entryTypes'); return; }
        if (types.includes('largest-contentful-paint')) lookForLargest();
        s.options = [{ entryTypes: types }];
        if (!registered.includes(this)) registered.push(this);
        return;
      }
      if (!SUPPORTED.includes(type)) { console.warn(`PerformanceObserver: entry type '${type}' is not supported`); return; }
      if (type === 'largest-contentful-paint') lookForLargest();
      const i = s.options.findIndex((x) => x.type === type);
      if (i >= 0) s.options[i] = { type, buffered }; else s.options.push({ type, buffered });
      if (!registered.includes(this)) registered.push(this);
      if (buffered) {
        for (const e of filter(buffers[type] || quiet[type], undefined, type)) s.buffer.push(e);
        queuePOTask();
      }
    }
    disconnect() {
      const s = slot(this);
      const i = registered.indexOf(this);
      if (i >= 0) registered.splice(i, 1);
      s.buffer = [];
      s.options = [];
    }
    takeRecords() { const s = slot(this); const l = s.buffer; s.buffer = []; return l; }
    static get supportedEntryTypes() { return SUPPORTED; }
  }
  ops(PerformanceObserver);
  Object.defineProperty(PerformanceObserver, 'supportedEntryTypes', { get: getter('supportedEntryTypes', () => SUPPORTED), enumerable: true, configurable: true });

  // ------------------------------------------------------------------ navigation timing
  // Times relative to timeOrigin; 0 = not happened yet. The document's own fetch happened
  // before this realm existed: until the engine reports it (__sarko_nav_timing), its phases
  // collapse onto fetchStart = 0.
  const nav = {
    name: String(W.location && W.location.href || ''), entryType: 'navigation', startTime: 0, initiatorType: 'navigation', deliveryType: '', nextHopProtocol: 'http/1.1',
    workerStart: 0, redirectStart: 0, redirectEnd: 0, fetchStart: 0, domainLookupStart: 0, domainLookupEnd: 0, connectStart: 0, connectEnd: 0, secureConnectionStart: 0,
    requestStart: 0, firstInterimResponseStart: 0, finalResponseHeadersStart: 0, responseStart: 0, responseEnd: 0, transferSize: 0, encodedBodySize: 0, decodedBodySize: 0,
    responseStatus: 200, renderBlockingStatus: 'non-blocking', contentType: 'text/html', unloadEventStart: 0, unloadEventEnd: 0, domInteractive: 0, domContentLoadedEventStart: 0,
    domContentLoadedEventEnd: 0, domComplete: 0, loadEventStart: 0, loadEventEnd: 0, type: 'navigate', redirectCount: 0, criticalCHRestart: 0, notRestoredReasons: null,
  };
  if (navInit) {
    nav.responseStart = nav.finalResponseHeadersStart = coarse(navInit[1] - origin);
    nav.responseEnd = coarse(navInit[2] - origin);
    nav.encodedBodySize = nav.decodedBodySize = navInit[3];
    nav.transferSize = navInit[3] + 300;
    nav.responseStatus = navInit[4];
  }
  // Engine hook: the document request's real timings (ms relative to timeOrigin, names as above).
  if (win) W.__sarko_nav_timing = (_, json) => {
    try {
      const { origin: o, ...rest } = JSON.parse(json);
      if (o) { origin = o; last = 0; } // set up before this navigation began (preboot.rs)
      Object.assign(nav, rest);
    } catch (e) {}
  };
  // DOMContentLoaded and load bracket the engine's lifecycle calls (prelude.js).
  const lifecycle = W.__sarko_lifecycle;
  if (win) W.__sarko_lifecycle = (x, type) => {
    if (type === 'DOMContentLoaded') { nav.domInteractive = nav.domContentLoadedEventStart = now(); lifecycle(x, type); nav.domContentLoadedEventEnd = now(); return; }
    if (type === 'load') {
      nav.domComplete = nav.loadEventStart = Math.max(now(), nav.domContentLoadedEventEnd);
      lifecycle(x, type);
      nav.loadEventEnd = now();
      // The navigation entry is queued for observers once the load event is over (it is in the
      // buffer from the start).
      queueEntry(navEntry, false);
      return;
    }
    return lifecycle(x, type);
  };

  // ------------------------------------------------------------------ resource timing
  const RT_ATTRS = ['initiatorType', 'deliveryType', 'nextHopProtocol', 'workerStart', 'redirectStart', 'redirectEnd', 'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart',
    'connectEnd', 'secureConnectionStart', 'requestStart', 'firstInterimResponseStart', 'finalResponseHeadersStart', 'responseStart', 'responseEnd', 'transferSize', 'encodedBodySize',
    'decodedBodySize', 'responseStatus', 'renderBlockingStatus', 'contentType', 'contentEncoding', 'workerRouterEvaluationStart', 'workerCacheLookupStart',
    'workerMatchedRouterSource', 'workerFinalRouterSource'];
  // Members no fetch here ever sets (no service workers, no content-encoding report).
  const UNSET = { contentEncoding: '', workerRouterEvaluationStart: 0, workerCacheLookupStart: 0, workerMatchedRouterSource: '', workerFinalRouterSource: '', confidence: null };
  class PerformanceResourceTiming extends PerformanceEntry {
    constructor() { illegal(); }
    get serverTiming() { slot(this); return Object.freeze([]); }
  }
  attrs(PerformanceResourceTiming, RT_ATTRS, (s, k) => (k in s ? s[k] : UNSET[k]));
  Object.defineProperty(PerformanceResourceTiming.prototype, 'serverTiming', { enumerable: true });
  const NT_ATTRS = ['unloadEventStart', 'unloadEventEnd', 'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd', 'type',
    'redirectCount', 'criticalCHRestart', 'notRestoredReasons', 'confidence'];
  class PerformanceNavigationTiming extends PerformanceResourceTiming {}
  attrs(PerformanceNavigationTiming, NT_ATTRS, (s, k) => (k in s ? s[k] : UNSET[k]));
  // The navigation entry is live: duration follows loadEventEnd.
  Object.defineProperty(PerformanceEntry.prototype, 'duration', { get: getter('duration', function () { const s = slot(this); return s === nav ? nav.loadEventEnd : s.duration; }), enumerable: true, configurable: true });
  nav.json = BASE.concat(RT_ATTRS, NT_ATTRS);
  const navEntry = entry(PerformanceNavigationTiming, nav);
  if (win) buffers.navigation.push(navEntry);

  // Resource buffer (Resource Timing "add a PerformanceResourceTiming entry"), with the
  // secondary buffer and the resourcetimingbufferfull event.
  let rtLimit = 250, secondary = [], fullPending = false;
  const canAdd = () => buffers.resource.length < rtLimit;
  function addResource(e) {
    queueEntry(e, false);
    if (canAdd()) { buffers.resource.push(e); return; }
    if (!fullPending) { fullPending = true; task(fireBufferFull); }
    secondary.push(e);
  }
  function fireBufferFull() {
    while (secondary.length) {
      const before = secondary.length;
      if (!canAdd()) { const ev = new W.Event('resourcetimingbufferfull'); ev.isTrusted = true; perf.dispatchEvent(ev); }
      while (secondary.length && canAdd()) buffers.resource.push(secondary.shift());
      if (before <= secondary.length) { droppedCount.resource += secondary.length; secondary = []; break; }
    }
    fullPending = false;
  }
  // A resource fetch's timing record: rt(url, initiator) at the start, then head(status,
  // contentType), size(bytes) per body chunk and end() (fetch.js; __sarko_resource for the engine's).
  dom.rt = (url, initiatorType, start) => {
    if (/^(data|blob):/.test(url)) return null; // as below, without parsing megabytes
    let name;
    try { name = new W.URL(url, W.location.href).href; } catch (e) { name = String(url); }
    if (/^(data|blob|about|javascript):/i.test(name)) return null; // not fetched over the network: no entry
    const t = start === undefined ? now() : start;
    const s = { name, entryType: 'resource', startTime: t, duration: 0, initiatorType, deliveryType: '', nextHopProtocol: 'http/1.1', workerStart: 0, redirectStart: 0, redirectEnd: 0,
      fetchStart: t, domainLookupStart: t, domainLookupEnd: t, connectStart: t, connectEnd: t, secureConnectionStart: 0, requestStart: t, firstInterimResponseStart: 0,
      finalResponseHeadersStart: 0, responseStart: 0, responseEnd: 0, transferSize: 0, encodedBodySize: 0, decodedBodySize: 0, responseStatus: 0, renderBlockingStatus: 'non-blocking', contentType: '' };
    s.json = BASE.concat(RT_ATTRS);
    let done = false;
    return {
      head(status, ct, at) { s.finalResponseHeadersStart = s.responseStart = at === undefined ? now() : at; s.responseStatus = status | 0; s.contentType = String(ct || '').split(';')[0].trim().toLowerCase(); },
      size(n) { s.encodedBodySize += n; s.decodedBodySize += n; },
      end(at) {
        if (done) return;
        done = true;
        s.responseEnd = at === undefined ? now() : at;
        if (!s.responseStart) s.responseStart = s.responseEnd;
        s.duration = s.responseEnd - s.startTime;
        s.transferSize = s.encodedBodySize ? s.encodedBodySize + 300 : 0;
        addResource(entry(PerformanceResourceTiming, s));
      },
    };
  };
  // Engine hook for page subresources (webstd/observe.rs resource): one call when the
  // response is complete. json: { name, initiatorType, start, responseStart, responseEnd (wall
  // ms), status, contentType, size }.
  if (win) W.__sarko_resource = (_, json) => {
    let d;
    try { d = JSON.parse(json); } catch (e) { return; }
    const rel = (t) => Math.min(Math.max(coarse(t - origin), 0), now());
    const r = dom.rt(d.name, d.initiatorType || 'other', rel(d.start));
    if (!r) return;
    r.head(d.status, d.contentType, rel(d.responseStart));
    r.size(d.size || 0);
    r.end(rel(d.responseEnd));
  };

  // ------------------------------------------------------------------ user timing
  const TIMING = ['navigationStart', 'unloadEventStart', 'unloadEventEnd', 'redirectStart', 'redirectEnd', 'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd',
    'secureConnectionStart', 'requestStart', 'responseStart', 'responseEnd', 'domLoading', 'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd', 'domComplete',
    'loadEventStart', 'loadEventEnd'];
  // Relative time of a legacy PerformanceTiming attribute; null = not happened (0 there).
  const NET = new Set(['fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'requestStart', 'responseStart', 'responseEnd']);
  const legacyRel = (k) => (k === 'navigationStart' ? 0 : k === 'domLoading' ? nav.responseStart : NET.has(k) ? nav[k] : nav[k] || null);
  const clone = (d) => (d === undefined ? null : W.structuredClone(d));
  class PerformanceMark extends PerformanceEntry {
    constructor(markName, markOptions) {
      if (!arguments.length) throw new TypeError("Failed to construct 'PerformanceMark': 1 argument required, but only 0 present.");
      const name = String(markName);
      if (markOptions != null && typeof markOptions !== 'object' && typeof markOptions !== 'function') throw new TypeError("Failed to construct 'PerformanceMark': The provided value is not of type 'PerformanceMarkOptions'.");
      const o = markOptions || {};
      const rawDetail = o.detail;
      const st = o.startTime;
      if (TIMING.includes(name)) throw new DOMException(`Failed to construct 'PerformanceMark': '${name}' is part of the PerformanceTiming interface, and cannot be used as a mark name.`, 'SyntaxError');
      let startTime;
      if (st !== undefined) {
        startTime = dbl(st, 'PerformanceMark');
        if (startTime < 0) throw new TypeError("Failed to construct 'PerformanceMark': 'startTime' cannot be negative.");
      } else startTime = now();
      super(KEY, { name, entryType: 'mark', startTime, duration: 0, detail: clone(rawDetail) });
      if (GATE) N(1121, name); // profiler gate (src/prof.rs SARKO_PROF_GATE)
    }
  }
  attrs(PerformanceMark, ['detail']);
  class PerformanceMeasure extends PerformanceEntry {
    constructor() { illegal(); }
  }
  attrs(PerformanceMeasure, ['detail']);
  // "convert a mark to a timestamp"
  function markTime(m, what) {
    if (typeof m === 'number') {
      if (m < 0) throw new TypeError(`Failed to execute '${what}': '${m}' cannot be negative.`);
      return m;
    }
    const name = String(m);
    if (TIMING.includes(name)) {
      const v = timing[name];
      if (!v) throw new DOMException(`Failed to execute '${what}' on 'Performance': '${name}' is empty: either the event hasn't happened yet, or it would provide cross-origin timing information.`, 'InvalidAccessError');
      return v - timing.navigationStart;
    }
    for (let i = buffers.mark.length - 1; i >= 0; i--) { const s = S.get(buffers.mark[i]); if (s.name === name) return s.startTime; }
    throw new DOMException(`Failed to execute '${what}' on 'Performance': The mark '${name}' does not exist.`, 'SyntaxError');
  }
  // (DOMString or DOMHighResTimeStamp) union conversion.
  const strOrNum = (v) => (typeof v === 'number' ? v : String(v));

  // ------------------------------------------------------------------ legacy timing objects
  class PerformanceTiming { constructor() { illegal(); } toJSON() { slot(this); const o = {}; for (const k of TIMING) o[k] = this[k]; return o; } }
  attrs(PerformanceTiming, TIMING, (s, k) => { const v = legacyRel(k); return v === null ? 0 : Math.floor(origin + v); });
  ops(PerformanceTiming);
  class PerformanceNavigation { constructor() { illegal(); } toJSON() { slot(this); return { type: this.type, redirectCount: this.redirectCount }; } }
  attrs(PerformanceNavigation, ['type', 'redirectCount'], (s, k) => (k === 'type' ? ({ navigate: 0, reload: 1, back_forward: 2 }[nav.type] ?? 255) : nav.redirectCount));
  ops(PerformanceNavigation);
  for (const [k, v] of [['TYPE_NAVIGATE', 0], ['TYPE_RELOAD', 1], ['TYPE_BACK_FORWARD', 2], ['TYPE_RESERVED', 255]]) {
    Object.defineProperty(PerformanceNavigation, k, { value: v, enumerable: true });
    Object.defineProperty(PerformanceNavigation.prototype, k, { value: v, enumerable: true });
  }
  const timing = entry(PerformanceTiming, {});
  const navigation = entry(PerformanceNavigation, {});

  // ------------------------------------------------------------------ paint timing
  class PerformancePaintTiming extends PerformanceEntry { constructor() { illegal(); } }
  // PaintTimingMixin: paintTime is the rendering update's time, presentationTime is not exposed.
  attrs(PerformancePaintTiming, ['paintTime', 'presentationTime'], (s, k) => (k === 'paintTime' ? s.startTime : null));
  // What the next frame paints (Paint Timing): 2 something contentful (visible text, a loaded
  // image or background image, SVG, canvas, video, a form control), 1 only non-contentful
  // pixels (a background colour or border), 0 nothing. Visible = laid out with an area and no
  // hidden / transparent ancestor.
  // ponytail: a DOM walk with computed styles on every changed frame until first-contentful-
  // paint; a paint-list query from the renderer would be exact and cheaper.
  const SKIP = new Set(['SCRIPT', 'STYLE', 'TITLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'META', 'LINK']);
  const REPLACED = new Set(['IMG', 'SVG', 'CANVAS', 'VIDEO', 'INPUT', 'TEXTAREA', 'SELECT', 'BUTTON']);
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    if (!(r.width > 0 && r.height > 0)) return false;
    for (let e = el; e && e.nodeType === 1; e = e.parentNode) {
      const cs = W.getComputedStyle(e);
      if (cs.visibility === 'hidden' || cs.opacity === '0') return false;
    }
    return true;
  };
  const clear = (v) => !v || v === 'transparent' || /rgba\(.*,\s*0\)$/.test(v);
  function painted(n) {
    let level = 0;
    for (let c = n.firstChild; c; c = c.nextSibling) {
      if (c.nodeType === 3) { if (c.data.trim() && visible(n)) return 2; continue; }
      if (c.nodeType !== 1) continue;
      const tag = c.tagName.toUpperCase();
      if (SKIP.has(tag)) continue;
      const cs = W.getComputedStyle(c);
      if (cs.display === 'none') continue;
      if (REPLACED.has(tag)) {
        if ((tag !== 'IMG' || (c.complete && c.naturalWidth > 0) || /\.svg(\?|$)/i.test(c.src || '')) && visible(c)) return 2;
        continue;
      }
      if (cs.backgroundImage && cs.backgroundImage !== 'none' && visible(c)) return 2;
      if (!level && (!clear(cs.backgroundColor) || parseFloat(cs.borderTopWidth) > 0) && visible(c)) level = 1;
      const sub = painted(c);
      if (sub === 2) return 2;
      level = Math.max(level, sub);
    }
    return level;
  }
  const paint = (name, t) => queueEntry(entry(PerformancePaintTiming, { name, entryType: 'paint', startTime: t, duration: 0, json: BASE.concat(['paintTime', 'presentationTime']) }));
  // "mark paint timing", a rendering step until first-contentful-paint is reported.
  let fp = false;
  if (win) (dom.renderSteps || (dom.renderSteps = [])).push((t) => {
    const root = W.document && W.document.documentElement;
    if (!root) return true;
    let level = painted(root);
    if (level < 2) for (const e of [root, W.document.body]) if (e && W.getComputedStyle(e).backgroundImage !== 'none' && e.getBoundingClientRect().width > 0) level = 2;
    if (level && !fp) { fp = true; paint('first-paint', t); }
    if (level < 2) return true;
    paint('first-contentful-paint', t);
    return false;
  });
  if (win) N(OP.observe);

  // ------------------------------------------------------------------ largest contentful paint
  // https://w3c.github.io/largest-contentful-paint/. The candidates (loaded images, elements
  // with text, by their area in the viewport) are only looked for once a page observes the type,
  // then after changed frames until the first input or scroll.
  // ponytail: a content walk per look, spaced to 5% of the time; what was painted before the
  // page asked is reported with first-contentful-paint's time, later content with its frame's.
  class LargestContentfulPaint extends PerformanceEntry { constructor() { illegal(); } }
  attrs(LargestContentfulPaint, ['renderTime', 'loadTime', 'size', 'id', 'url', 'element'], (s, k) => (k === 'element' && !(s.element && s.element.isConnected) ? null : s[k]));
  let looking = null; // { size of the last candidate, when the next look may be, a look is set, over }
  function lookForLargest() {
    if (looking) return;
    looking = { size: 0, next: 0, timer: false, over: false };
    const over = () => { looking.over = true; };
    for (const t of ['keydown', 'pointerdown', 'scroll']) W.addEventListener(t, over, { capture: true, once: true, passive: true });
    const first = buffers.paint.find((e) => e.name === 'first-contentful-paint');
    if (first) setTimeout(() => look(first.startTime), 0);
    dom.renderSteps.push((t) => { if (!looking.over) look(t); return !looking.over; });
    N(OP.observe); // the engine stopped asking for steps once none was left
  }
  function look(t) {
    if (looking.over || !W.document.body) return;
    const t0 = now();
    if (t0 < looking.next) {
      if (!looking.timer) { looking.timer = true; setTimeout(() => { looking.timer = false; look(t); }, looking.next - t0 + 1); }
      return;
    }
    const vw = N(OP.viewport, 0), vh = N(OP.viewport, 1);
    let best = null;
    const see = (el, url) => {
      const r = el.getBoundingClientRect(), w = Math.min(r.right, vw) - Math.max(r.left, 0), h = Math.min(r.bottom, vh) - Math.max(r.top, 0);
      if (!(w > 0 && h > 0)) return;
      let size = w * h;
      if (url) {
        if (size >= vw * vh) return; // a background, not content
        size *= Math.min(1, (el.naturalWidth * el.naturalHeight) / (r.width * r.height)); // enlarged
      }
      size = Math.round(size);
      if (size > (best ? best.size : looking.size) && visible(el)) best = { el, url, size };
    };
    for (const i of W.document.images) if (i.complete && i.naturalWidth > 0) see(i, i.currentSrc || i.src);
    const texts = W.document.createTreeWalker(W.document.body, 4); // NodeFilter.SHOW_TEXT
    for (let n, last = null; (n = texts.nextNode());) {
      const el = n.parentNode;
      if (el === last || el.nodeType !== 1 || SKIP.has(el.tagName.toUpperCase()) || !n.data.trim()) continue;
      see((last = el), '');
    }
    looking.next = now() + 20 * (now() - t0);
    if (!best) return;
    looking.size = best.size;
    const loaded = best.url && buffers.resource.find((e) => e.name === best.url);
    queueEntry(entry(LargestContentfulPaint, { name: '', entryType: 'largest-contentful-paint', startTime: t, duration: 0, renderTime: t, loadTime: loaded ? loaded.responseEnd : 0,
      size: best.size, id: best.el.id, url: best.url, element: best.el, json: BASE.concat(['renderTime', 'loadTime', 'size', 'id', 'url']) }));
  }

  // ------------------------------------------------------------------ long tasks
  // https://w3c.github.io/longtasks/: an engine entry of 50 ms or more in this realm (js_sm
  // with_cx). ponytail: layout and paint are not part of it, and another realm's are not reported.
  class PerformanceLongTaskTiming extends PerformanceEntry { constructor() { illegal(); } }
  attrs(PerformanceLongTaskTiming, ['attribution']);
  class TaskAttributionTiming extends PerformanceEntry { constructor() { illegal(); } }
  attrs(TaskAttributionTiming, ['containerType', 'containerSrc', 'containerId', 'containerName']);
  if (win) Object.defineProperty(W, '__sarko_longtask', { value: (ms) => {
    const cause = entry(TaskAttributionTiming, { name: 'unknown', entryType: 'taskattribution', startTime: 0, duration: 0, containerType: 'window', containerSrc: '', containerId: '', containerName: '' });
    queueEntry(entry(PerformanceLongTaskTiming, { name: 'self', entryType: 'longtask', startTime: Math.max(0, now() - ms), duration: Math.round(ms), attribution: Object.freeze([cause]), json: BASE.concat('attribution') }));
  } });

  // ------------------------------------------------------------------ Performance
  const ET = W.EventTarget;
  class Performance extends ET {
    constructor() { illegal(); super(); }
    now() { slot(this); return now(); }
    get timeOrigin() { slot(this); return origin; }
    get timing() { slot(this); return timing; }
    get navigation() { slot(this); return navigation; }
    get onresourcetimingbufferfull() { return slot(this).onfull; }
    set onresourcetimingbufferfull(v) { slot(this).onfull = typeof v === 'function' || (typeof v === 'object' && v !== null) ? v : null; }
    toJSON() { slot(this); return { timeOrigin: origin, timing, navigation }; }
    getEntries() { slot(this); return allEntries().sort(byTime); }
    getEntriesByType(type) { slot(this); if (!arguments.length) throw new TypeError("Failed to execute 'getEntriesByType' on 'Performance': 1 argument required, but only 0 present."); type = String(type); return buffers[type] && SUPPORTED.includes(type) ? filter(buffers[type]) : []; }
    getEntriesByName(name, type) {
      slot(this);
      if (!arguments.length) throw new TypeError("Failed to execute 'getEntriesByName' on 'Performance': 1 argument required, but only 0 present.");
      name = String(name);
      if (type === undefined) return filter(allEntries(), name);
      type = String(type);
      return buffers[type] && SUPPORTED.includes(type) ? filter(buffers[type], name) : [];
    }
    mark(markName, markOptions) {
      slot(this);
      if (!arguments.length) throw new TypeError("Failed to execute 'mark' on 'Performance': 1 argument required, but only 0 present.");
      const m = new PerformanceMark(markName, markOptions);
      queueEntry(m);
      return m;
    }
    clearMarks(markName) { slot(this); buffers.mark = markName === undefined ? [] : buffers.mark.filter((e) => S.get(e).name !== String(markName)); }
    measure(measureName, startOrMeasureOptions, endMark) {
      slot(this);
      if (!arguments.length) throw new TypeError("Failed to execute 'measure' on 'Performance': 1 argument required, but only 0 present.");
      const name = String(measureName);
      const what = 'measure';
      // The union: an object (or undefined/null) is a PerformanceMeasureOptions dictionary.
      const isDict = startOrMeasureOptions == null || typeof startOrMeasureOptions === 'object' || typeof startOrMeasureOptions === 'function';
      let o = null;
      if (isDict && startOrMeasureOptions != null) {
        const x = startOrMeasureOptions;
        const detail = x.detail, duration = x.duration === undefined ? undefined : dbl(x.duration, what), end = x.end === undefined ? undefined : strOrNum(x.end), start = x.start === undefined ? undefined : strOrNum(x.start);
        o = { detail, duration, end, start };
      }
      // Positional start and end marks are DOMStrings (a number names a mark).
      const startArg = isDict ? undefined : String(startOrMeasureOptions);
      const endArg = endMark === undefined ? undefined : String(endMark);
      const has = (k) => o && o[k] !== undefined;
      if (o && (has('start') || has('end') || has('duration') || has('detail'))) {
        if (endArg !== undefined) throw new TypeError("Failed to execute 'measure' on 'Performance': If a non-empty PerformanceMeasureOptions object was passed, |end_mark| must not be passed.");
        if (!has('start') && !has('end')) throw new TypeError("Failed to execute 'measure' on 'Performance': If a non-empty PerformanceMeasureOptions object was passed, at least one of its 'start' or 'end' properties must be present.");
        if (has('start') && has('duration') && has('end')) throw new TypeError("Failed to execute 'measure' on 'Performance': If a non-empty PerformanceMeasureOptions object was passed, it must not have all of its 'start', 'duration', and 'end' properties defined");
      }
      let end;
      if (endArg !== undefined) end = markTime(endArg, what);
      else if (has('end')) end = markTime(o.end, what);
      else if (has('start') && has('duration')) end = markTime(o.start, what) + o.duration;
      else end = now();
      let start;
      if (has('start')) start = markTime(o.start, what);
      else if (has('duration') && has('end')) start = markTime(o.end, what) - o.duration;
      else if (startArg !== undefined) start = markTime(startArg, what);
      else start = 0;
      const m = entry(PerformanceMeasure, { name, entryType: 'measure', startTime: start, duration: end - start, detail: has('detail') ? clone(o.detail) : null });
      queueEntry(m);
      return m;
    }
    clearMeasures(measureName) { slot(this); buffers.measure = measureName === undefined ? [] : buffers.measure.filter((e) => S.get(e).name !== String(measureName)); }
    clearResourceTimings() { slot(this); buffers.resource = []; }
    setResourceTimingBufferSize(maxSize) {
      slot(this);
      if (!arguments.length) throw new TypeError("Failed to execute 'setResourceTimingBufferSize' on 'Performance': 1 argument required, but only 0 present.");
      const n = Number(maxSize);
      rtLimit = Number.isFinite(n) ? Math.max(0, Math.min(4294967295, Math.trunc(n)) >>> 0) : 0;
    }
  }
  ops(Performance);
  for (const k of ['timeOrigin', 'timing', 'navigation', 'onresourcetimingbufferfull']) Object.defineProperty(Performance.prototype, k, { enumerable: true });
  if (!win) {
    delete Performance.prototype.timing;
    delete Performance.prototype.navigation;
    Object.defineProperty(Performance.prototype, 'toJSON', { value: function toJSON() { slot(this); return { timeOrigin: origin }; }, writable: true, enumerable: true, configurable: true });
  }
  const perf = Object.create(Performance.prototype);
  S.set(perf, { onfull: null });
  // onresourcetimingbufferfull runs from prelude.js invoke (it reads target['on' + type]).
  // Non-standard members pages still read (Chrome).
  Object.defineProperty(perf, 'memory', { value: { usedJSHeapSize: 0, totalJSHeapSize: 0, jsHeapSizeLimit: 0 }, configurable: true, writable: true });

  Object.defineProperty(W, 'performance', { get: getter('performance', function () { if (this !== W && this != null) throw new TypeError('Illegal invocation'); return perf; }), set(v) { if (this !== W && this != null) throw new TypeError('Illegal invocation'); Object.defineProperty(W, 'performance', { value: v, writable: true, configurable: true, enumerable: true }); }, enumerable: true, configurable: true });
  Object.defineProperty(Object.getOwnPropertyDescriptor(W, 'performance').set, 'name', { value: 'set performance' });
  // HTML: this engine never sets up cross-origin isolation (hr-time coarsening depends on it).
  if (!('crossOriginIsolated' in W)) Object.defineProperty(W, 'crossOriginIsolated', { get: getter('crossOriginIsolated', () => false), enumerable: true, configurable: true });
  // Operations with an own toJSON ([Default] toJSON on the interface).
  for (const C of [PerformanceResourceTiming, PerformanceNavigationTiming, PerformancePaintTiming]) Object.defineProperty(C.prototype, 'toJSON', { value: function toJSON() { return PerformanceEntry.prototype.toJSON.call(this); }, writable: true, enumerable: true, configurable: true });
  // WebIDL lengths: required arguments only.
  const len = (f, n) => Object.defineProperty(f, 'length', { value: n });
  len(PerformanceEntry, 0); len(PerformanceMark, 1); len(PerformanceObserver.prototype.observe, 0);
  for (const C of [Performance, PerformanceObserverEntryList]) len(C.prototype.getEntriesByName, 1);
  len(Performance.prototype.mark, 1); len(Performance.prototype.measure, 1); len(Performance.prototype.clearMarks, 0); len(Performance.prototype.clearMeasures, 0);
  for (const C of [Performance, PerformanceEntry, PerformanceMark, PerformanceMeasure, PerformanceObserver, PerformanceObserverEntryList, PerformanceResourceTiming].concat(win ? [
    PerformanceNavigationTiming, PerformanceTiming, PerformanceNavigation, PerformancePaintTiming] : [])) {
    Object.defineProperty(W, C.name, { value: C, writable: true, enumerable: false, configurable: true });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
  }
})();
