// Web platform breadth (src/web/) of a page: storage, cookies, object URLs, canvas 2D, Workers.
// Evaluated after platform.js as the body of function (N, OP, C, NET, MSG): N = native
// dispatcher, OP = op table (src/web/mod.rs), C = structured clone codec, NET = web/net.js
// (WebSocket, EventSource, IndexedDB) and MSG = webstd/messaging.js (ports, BroadcastChannel,
// Worker, SharedWorker), both shared with workers.
'use strict';
const { tagged, caches: installCaches } = NET(N, OP, C, {
  trust: (ev) => { ev.isTrusted = true; },
  report: globalThis.reportError,
  base: () => document.baseURI || location.href,
});

installCaches(isSecureContext);
if (globalThis.__sarko_sw_client) {
  const install = globalThis.__sarko_sw_client;
  delete globalThis.__sarko_sw_client;
  install(N, OP, C);
}

// ---------------------------------------------------------------------------- storage
// The Storage interface (HTML 12.2.1): operations on Storage.prototype, each instance a legacy
// platform object whose items are its named properties (WebIDL: named getter/setter/deleter, no
// [LegacyOverrideBuiltIns], so prototype members win on read; every string-keyed write is
// setItem). `backends`: instance -> { get, set, remove, clear, keys }.
const backends = new WeakMap();
const backend = (o) => { const b = backends.get(o); if (!b) throw new TypeError('Illegal invocation'); return b; };
function Storage() { throw new TypeError('Illegal constructor'); }
Object.defineProperties(Storage.prototype, {
  length: { get() { return backend(this).keys().length; }, enumerable: true, configurable: true },
  key: { value: function key(i) { const ks = backend(this).keys(); i = Number(i) >>> 0; return i < ks.length ? ks[i] : null; }, writable: true, enumerable: true, configurable: true },
  getItem: { value: function getItem(k) { return backend(this).get(String(k)) ?? null; }, writable: true, enumerable: true, configurable: true },
  setItem: { value: function setItem(k, v) { backend(this).set(String(k), String(v)); }, writable: true, enumerable: true, configurable: true },
  removeItem: { value: function removeItem(k) { backend(this).remove(String(k)); }, writable: true, enumerable: true, configurable: true },
  clear: { value: function clear() { backend(this).clear(); }, writable: true, enumerable: true, configurable: true },
  [Symbol.toStringTag]: { value: 'Storage', configurable: true },
});
function makeStorage(get, set, remove, clear, keys) {
  const named = (t, k) => typeof k === 'string' && !(k in t) && get(k) != null;
  const p = new Proxy(Object.create(Storage.prototype), {
    get: (t, k, r) => (named(t, k) ? get(k) : Reflect.get(t, k, r)),
    set: (t, k, v, r) => { if (typeof k !== 'string') return Reflect.set(t, k, v, r); set(k, String(v)); return true; },
    has: (t, k) => k in t || (typeof k === 'string' && get(k) != null),
    deleteProperty: (t, k) => { if (typeof k === 'string' && get(k) != null) remove(k); else delete t[k]; return true; },
    defineProperty: (t, k, d) => { if (typeof k !== 'string') return Reflect.defineProperty(t, k, d); if (!('value' in d)) return false; set(k, String(d.value)); return true; },
    ownKeys: (t) => [...keys(), ...Reflect.ownKeys(t)],
    getOwnPropertyDescriptor: (t, k) => (typeof k === 'string' && get(k) != null ? { value: get(k), writable: true, enumerable: true, configurable: true } : Reflect.getOwnPropertyDescriptor(t, k)),
  });
  backends.set(p, { get, set, remove, clear, keys });
  return p;
}
const lsKeys = () => { const s = N(OP.lsKeys); return s ? s.split('\u0001') : []; };
const local = makeStorage((k) => N(OP.lsGet, k), (k, v) => {
  try { N(OP.lsSet, k, v); } catch (e) { const err = new Error(String(e.message || e)); err.name = 'QuotaExceededError'; err.code = 22; throw err; }
}, (k) => N(OP.lsRemove, k), () => N(OP.lsClear), lsKeys);
// sessionStorage: per tab, in the JS heap (so it hibernates with the page).
// ponytail: not carried across navigations of the tab.
const sess = new Map();
const session = makeStorage((k) => (sess.has(k) ? sess.get(k) : null), (k, v) => { sess.set(k, v); }, (k) => { sess.delete(k); }, () => sess.clear(), () => [...sess.keys()]);
for (const [name, val] of [['localStorage', local], ['sessionStorage', session]]) {
  try { Object.defineProperty(globalThis, name, { get: () => val, configurable: true }); } catch (e) { globalThis[name] = val; }
}
Object.defineProperty(globalThis, 'Storage', { value: Storage, writable: true, configurable: true });

// ---------------------------------------------------------------------------- cookies
try {
  Object.defineProperty(document, 'cookie', { get: () => N(OP.cookieGet), set: (v) => N(OP.cookieSet, String(v)), configurable: true });
} catch (e) {
  console.warn('document.cookie is not configurable; HTTP cookies still work');
}
if (globalThis.navigator) { try { navigator.cookieEnabled = true; } catch (e) {} }

// ---------------------------------------------------------------------------- canvas 2D
// Lazily built interfaces get their WebIDL @@toStringTag when they are made (conform-last.js
// tags the ones that exist at boot).
let canvasMod = null;
const canvasApi = () => canvasMod || (canvasMod = tagged(new Function('N', 'OP', 'C', N(OP.module, 'canvas'))(N, OP, C), ['CanvasRenderingContext2D', 'ImageData', 'CanvasGradient', 'CanvasPattern', 'TextMetrics', 'Path2D']));
if (globalThis.HTMLCanvasElement) {
  const P = globalThis.HTMLCanvasElement.prototype;
  P.getContext = function (kind) { const k = String(kind).toLowerCase(); return k === '2d' ? canvasApi().context(this) : null; };
  P.toDataURL = function (type = undefined) { return canvasApi().dataUrl(this, type); };
  P.toBlob = function (cb, type) { const url = canvasApi().dataUrl(this, type, 'toBlob'); setTimeout(() => cb(new Blob([url.slice(url.indexOf(',') + 1)], { type: 'image/png' })), 0); };
  P.transferControlToOffscreen = undefined;
  // Reflected unsigned long with a default (HTML's rules for parsing non-negative integers).
  for (const [k, dflt] of [['width', 300], ['height', 150]]) {
    Object.defineProperty(P, k, {
      get() { const m = /^[\t\n\f\r ]*(?:\+|-(?=0+(?!\d)))?(\d+)/.exec(this.getAttribute(k) ?? ''); const v = m ? Number(m[1]) : dflt; return v <= 2147483647 ? v : dflt; },
      set(v) { v >>>= 0; this.setAttribute(k, String(v > 2147483647 ? dflt : v)); if (canvasMod) canvasMod.resized(this); },
      configurable: true, enumerable: true,
    });
  }
}
Object.defineProperty(globalThis, 'Path2D', { get: () => canvasApi().Path2D, set(v) { Object.defineProperty(globalThis, 'Path2D', { value: v, writable: true, configurable: true }); }, configurable: true });
for (const n of ['CanvasRenderingContext2D', 'ImageData', 'CanvasGradient', 'CanvasPattern', 'TextMetrics', 'DOMMatrix']) {
  if (globalThis[n]) continue;
  Object.defineProperty(globalThis, n, { get: () => canvasApi()[n], set(v) { Object.defineProperty(globalThis, n, { value: v, writable: true, configurable: true }); }, configurable: true });
}
globalThis.createImageBitmap = globalThis.createImageBitmap || ((src) => Promise.resolve(src));

// ---------------------------------------------------------------------------- Web Audio
{
  const names = ('BaseAudioContext AudioContext OfflineAudioContext OfflineAudioCompletionEvent AudioBuffer AudioNode AudioParam AudioDestinationNode AudioListener ' +
    'AudioScheduledSourceNode OscillatorNode PeriodicWave AudioBufferSourceNode ConstantSourceNode GainNode DelayNode BiquadFilterNode IIRFilterNode ' +
    'WaveShaperNode StereoPannerNode PannerNode ConvolverNode ChannelSplitterNode ChannelMergerNode DynamicsCompressorNode AnalyserNode').split(' ');
  let audio = null;
  const api = () => audio || (audio = tagged(new Function('N', N(OP.module, 'webaudio'))(N), names));
  for (const n of names) {
    Object.defineProperty(globalThis, n, { get: () => api()[n], set(v) { Object.defineProperty(globalThis, n, { value: v, writable: true, configurable: true }); }, configurable: true });
  }
}

// ---------------------------------------------------------------------------- SVG text measures
// SVGTextContentElement (SVG 2 11.5) over the canvas text shaper: advance widths in the
// element's font. ponytail: no dx/dy, textLength or per-character positions; tspans count
// with their own font. getBBox and the per-glyph methods are not here.
{
  const runs = (el) => {
    const out = [], ws = getComputedStyle(el).whiteSpace, keep = /pre/.test(ws) || el.getAttribute('xml:space') === 'preserve';
    const walk = (n) => { for (let c = n.firstChild; c; c = c.nextSibling) { if (c.nodeType === 3) out.push([n, keep ? c.data : c.data.replace(/[\t\n\r ]+/g, ' ')]); else if (c.nodeType === 1) walk(c); } };
    walk(el);
    if (!keep && out.length) { // leading, trailing and doubled spaces do not count
      let space = true;
      for (const r of out) { if (space && r[1][0] === ' ') r[1] = r[1].slice(1); if (r[1]) space = r[1].endsWith(' '); }
      if (space) for (let i = out.length - 1; i >= 0; i--) if (out[i][1]) { out[i][1] = out[i][1].replace(/ $/, ''); break; }
    }
    return out;
  };
  const width = (el, text) => {
    if (!text) return 0;
    const cs = getComputedStyle(el), px = (v) => parseFloat(v) || 0;
    return N(OP.measureText, `${cs.fontStyle} ${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`, text, 'start', 'alphabetic', cs.direction)[0] + px(cs.letterSpacing) * text.length + px(cs.wordSpacing) * (text.split(' ').length - 1);
  };
  const P = SVGTextContentElement.prototype;
  const ops = {
    getNumberOfChars() { return runs(this).reduce((n, r) => n + r[1].length, 0); },
    getComputedTextLength() { return runs(this).reduce((n, r) => n + width(...r), 0); },
    getSubStringLength(charnum, nchars) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'getSubStringLength' on 'SVGTextContentElement': 2 arguments required, but only " + arguments.length + ' present.');
      let from = charnum >>> 0, left = nchars >>> 0, sum = 0;
      const all = runs(this);
      if (from >= all.reduce((n, r) => n + r[1].length, 0)) throw new DOMException("Failed to execute 'getSubStringLength' on 'SVGTextContentElement': The charnum provided is out of range.", 'IndexSizeError');
      for (const [el, text] of all) { const part = text.slice(from, from + left); sum += width(el, part); left -= part.length; from = Math.max(0, from - text.length); }
      return sum;
    },
  };
  for (const k in ops) Object.defineProperty(P, k, { value: ops[k], writable: true, enumerable: true, configurable: true });
}

// ---------------------------------------------------------------------------- messaging, Workers
{
  const { task, dispatchFlat, handlers } = globalThis.__sarko_msgenv;
  delete globalThis.__sarko_msgenv;
  const fire = (target, ev) => { ev.isTrusted = true; return dispatchFlat(target === globalThis ? 'window' : target, target, ev); };
  const on = (proto, ...types) => handlers(proto, types); // on<type> attributes (prelude.js)
  const uncaught = (info) => {
    if (fire(globalThis, new ErrorEvent('error', { ...info, error: null, cancelable: true }))) N(1, 3, info.message + ' (' + info.filename + ':' + info.lineno + ')'); // 3 = js.rs UNCAUGHT
  };
  const own = (k, value) => Object.defineProperty(globalThis, k, { value, writable: true, configurable: true });
  const M = MSG(N, OP, C, { task, fire, on, own, uncaught, base: () => document.baseURI, window: globalThis });
  // Open channels keep a page out of the back/forward cache (bfcache.rs via prelude.js).
  Object.defineProperty(globalThis, '__sarko_bc_open', { value: () => M.channels.size > 0 });
  Object.defineProperty(globalThis, '__sarko_msg', { value: { ...M, fire }, configurable: true }); // frames.js takes it
}
