// Web platform breadth (src/web/) of a page: storage, cookies, object URLs, canvas 2D, Workers.
// Evaluated after platform.js as the body of function (N, OP, C, NET): N = native dispatcher,
// OP = op table (src/web/mod.rs), C = structured clone codec, NET = web/net.js (WebSocket,
// EventSource, IndexedDB: shared with workers).
'use strict';
const { handlers, Emitter, mkEvent, tagged } = NET(N, OP, C, {
  trust: (ev) => { ev.isTrusted = true; },
  report: (e) => console.error(String(e) + (e && e.stack ? '\n' + e.stack : '')),
  base: () => document.baseURI || location.href,
});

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

// ---------------------------------------------------------------------------- blobs, object URLs
const blobUrls = new Map();
const latin1 = (b) => { let s = ''; for (let i = 0; i < b.length; i += 8192) s += String.fromCharCode.apply(null, b.subarray(i, i + 8192)); return s; };
if (globalThis.URL) {
  const U = globalThis.URL;
  // Other objects (MediaSource: media.js, evaluated earlier) keep their own URL scheme; this
  // replaced media.js's version, so MSE players (YouTube) never got sourceopen.
  const prevCreate = U.createObjectURL, prevRevoke = U.revokeObjectURL;
  U.createObjectURL = (b) => {
    if (prevCreate && typeof Blob !== 'undefined' && !(b instanceof Blob)) return prevCreate.call(U, b);
    // File API 8.3.2: the realm's origin ('null' in a sandboxed frame) and a UUID.
    const u = 'blob:' + N(OP.realmOrigin) + '/' + crypto.randomUUID(); blobUrls.set(u, b);
    if (b && b._b) N(OP.blobPut, u, b.type, latin1(b._b)); // the engine loads it (img, fetch, XHR)
    return u;
  };
  U.revokeObjectURL = (u) => { if (blobUrls.delete(String(u))) N(OP.blobDrop, String(u)); else if (prevRevoke) prevRevoke.call(U, u); };
}

// ---------------------------------------------------------------------------- canvas 2D
// Lazily built interfaces get their WebIDL @@toStringTag when they are made (conform-last.js
// tags the ones that exist at boot).
let canvasMod = null;
const canvasApi = () => canvasMod || (canvasMod = tagged(new Function('N', 'OP', 'C', N(OP.module, 'canvas'))(N, OP, C), ['CanvasRenderingContext2D', 'ImageData', 'CanvasGradient', 'CanvasPattern', 'TextMetrics', 'Path2D']));
if (globalThis.HTMLCanvasElement) {
  const P = globalThis.HTMLCanvasElement.prototype;
  P.getContext = function (kind) { const k = String(kind).toLowerCase(); return k === '2d' ? canvasApi().context(this) : null; };
  P.toDataURL = function (type = undefined) { return canvasApi().dataUrl(this, type); };
  P.toBlob = function (cb, type) { const url = this.toDataURL(type); setTimeout(() => cb(new Blob([url.slice(url.indexOf(',') + 1)], { type: 'image/png' })), 0); };
  P.transferControlToOffscreen = undefined;
  for (const k of ['width', 'height']) {
    Object.defineProperty(P, k, {
      get() { const v = parseInt(this.getAttribute(k), 10); return v >= 0 ? v : k === 'width' ? 300 : 150; },
      set(v) { this.setAttribute(k, String(Math.max(0, v | 0))); if (canvasMod) canvasMod.resized(this); },
      configurable: true,
    });
  }
}
Object.defineProperty(globalThis, 'Path2D', { get: () => canvasApi().Path2D, set(v) { Object.defineProperty(globalThis, 'Path2D', { value: v, writable: true, configurable: true }); }, configurable: true });
for (const n of ['CanvasRenderingContext2D', 'ImageData', 'CanvasGradient', 'CanvasPattern', 'TextMetrics', 'DOMMatrix']) {
  if (globalThis[n]) continue;
  Object.defineProperty(globalThis, n, { get: () => canvasApi()[n], set(v) { Object.defineProperty(globalThis, n, { value: v, writable: true, configurable: true }); }, configurable: true });
}
globalThis.createImageBitmap = globalThis.createImageBitmap || ((src) => Promise.resolve(src));

// ---------------------------------------------------------------------------- Workers
const workers = new Map();
class Worker extends Emitter {
  constructor(url, opts) {
    super();
    this.onmessage = this.onerror = this.onmessageerror = null;
    if (!arguments.length) throw new TypeError("Failed to construct 'Worker': 1 argument required, but only 0 present.");
    let u = String(url); // once: it may be the page's code
    try { u = new URL(u, document.baseURI).href; } catch (e) { throw new DOMException("Failed to construct 'Worker': '" + u + "' is not a valid URL.", 'SyntaxError'); }
    const name = opts && opts.name !== undefined ? String(opts.name) : ''; // WorkerOptions.name
    const code = u.startsWith('data:') ? decodeData(u) : undefined; // blob: URLs: the engine has the bytes
    this._id = N(OP.workerNew, u, code, name, isSecureContext ? 1 : 0);
    workers.set(this._id, this);
    const id = this._id;
    Object.defineProperty(this, '_link', { value: C.link((s) => N(OP.workerPost, id, s), 'p') });
  }
  postMessage(data, transfer) {
    const ports = C.transferList(transfer).filter((x) => x instanceof MessagePort);
    N(OP.workerPost, this._id, C.ser(ports.length ? { d: data, ports: this._link.out(ports) } : { d: data }));
  }
  terminate() { workers.delete(this._id); N(OP.workerEnd, this._id); }
}
function decodeData(u) {
  const i = u.indexOf(',');
  const meta = u.slice(5, i), body = u.slice(i + 1);
  return /;base64$/i.test(meta) ? atob(body) : decodeURIComponent(body);
}
globalThis.Worker = Worker;
// A worker's message: { d } with transferred port ids, or { p, d } for a port the page holds;
// a trusted MessageEvent (origin '' and source null, as HTML fires it).
handlers['worker:msg'] = (id, data) => {
  const w = workers.get(id);
  if (!w) return;
  const m = C.de(data);
  if (m.p !== undefined) return w._link.deliver(m.p, m.d);
  const ev = new MessageEvent('message', { data: m.d, ports: w._link.in(m.ports) });
  ev.isTrusted = true;
  w.dispatchEvent(ev);
};
handlers['worker:err'] = (id, msg) => { const w = workers.get(id); if (w) w.dispatchEvent(mkEvent('error', { message: msg, error: new Error(msg) })); };
