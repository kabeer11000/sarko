// Web platform breadth (src/web/): storage, cookies, canvas 2D, IndexedDB, WebSocket,
// EventSource, Workers. Evaluated after platform.js as the body of function (N, OP, C):
// N = native dispatcher, OP = op table (src/web/mod.rs), C = structured clone codec.
// Events from Rust arrive through __sarko_web(id, "kind\npayload").
'use strict';
const handlers = Object.create(null);
globalThis.__sarko_web = (id, s) => {
  const i = s.indexOf('\n');
  const h = handlers[s.slice(0, i)];
  if (h) {
    try { h(id, s.slice(i + 1)); }
    catch (e) { console.error(String(e) + (e && e.stack ? '\n' + e.stack : '')); }
  }
};

// Minimal event target with on<type> properties, listener objects and {once}.
class Emitter {
  constructor() { Object.defineProperty(this, '_l', { value: Object.create(null) }); }
  addEventListener(t, f, o) { if (!f) return; const l = this._l[t] || (this._l[t] = []); if (!l.some((x) => x.f === f)) l.push({ f, once: !!(o && o.once) }); }
  removeEventListener(t, f) { const l = this._l[t]; if (l) this._l[t] = l.filter((x) => x.f !== f || ((x.removed = true), false)); }
  dispatchEvent(ev) {
    try { if (!ev.target) Object.defineProperty(ev, 'target', { value: this, configurable: true }); } catch (e) {}
    try { Object.defineProperty(ev, 'currentTarget', { value: this, configurable: true }); } catch (e) {}
    const fire = (f) => { try { typeof f === 'function' ? f.call(this, ev) : f.handleEvent(ev); } catch (e) { console.error(String(e) + (e && e.stack ? '\n' + e.stack : '')); } };
    // DOM "inner invoke": the listeners as they were when dispatch began; one removed meanwhile
    // is skipped, one added meanwhile waits for the next event.
    const list = (this._l[ev.type] || []).slice();
    const on = this['on' + ev.type];
    if (typeof on === 'function') fire(on);
    for (const x of list) {
      if (x.removed) continue;
      if (x.once) this.removeEventListener(ev.type, x.f);
      fire(x.f);
    }
    return !ev.defaultPrevented;
  }
}
const mkEvent = (type, props) => {
  const C = globalThis.Event;
  const ev = C ? new C(type) : { type };
  if (props) for (const k in props) { try { Object.defineProperty(ev, k, { value: props[k], configurable: true, enumerable: true }); } catch (e) { ev[k] = props[k]; } }
  return ev;
};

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
  // Keep the Blob behind each URL so Workers can start from blob: URLs.
  // Other objects (MediaSource: media.js, evaluated earlier) keep their own URL scheme; this
  // replaced media.js's version, so MSE players (YouTube) never got sourceopen.
  const prevCreate = U.createObjectURL, prevRevoke = U.revokeObjectURL;
  U.createObjectURL = (b) => {
    if (prevCreate && typeof Blob !== 'undefined' && !(b instanceof Blob)) return prevCreate.call(U, b);
    const u = 'blob:' + (location.origin || 'null') + '/' + crypto.randomUUID(); blobUrls.set(u, b); // File API 8.3.2: a UUID
    if (b && b._b) N(OP.blobPut, u, b.type, latin1(b._b)); // the engine loads it (img, fetch, XHR)
    return u;
  };
  U.revokeObjectURL = (u) => { if (blobUrls.delete(String(u))) N(OP.blobDrop, String(u)); else if (prevRevoke) prevRevoke.call(U, u); };
}
const blobText = (b) => (b && b._t !== undefined ? String(b._t) : b && typeof b.text === 'string' ? b.text : '');

// ---------------------------------------------------------------------------- canvas 2D
// Lazily built interfaces get their WebIDL @@toStringTag when they are made (conform-last.js
// tags the ones that exist at boot).
// WebIDL shape of interfaces built lazily, after conform-last.js's boot pass (js_sm/conform.rs):
// Symbol.toStringTag, and enumerable attributes and operations (WebIDL 3.7.6).
const tagged = (obj, names) => {
  for (const n of names) {
    const K = obj && obj[n];
    if (typeof K !== 'function' || !K.prototype) continue;
    const P = K.prototype;
    if (!Object.prototype.hasOwnProperty.call(P, Symbol.toStringTag)) Object.defineProperty(P, Symbol.toStringTag, { value: n, configurable: true });
    for (const k of Object.getOwnPropertyNames(P)) {
      const d = Object.getOwnPropertyDescriptor(P, k);
      if (k !== 'constructor' && !k.startsWith('_') && !d.enumerable && d.configurable) Object.defineProperty(P, k, { ...d, enumerable: true });
    }
  }
  return obj;
};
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

// ---------------------------------------------------------------------------- IndexedDB
let idbMod = null;
const idbNames = ['IDBKeyRange', 'IDBDatabase', 'IDBTransaction', 'IDBObjectStore', 'IDBIndex', 'IDBCursor', 'IDBCursorWithValue', 'IDBRecord', 'IDBRequest', 'IDBOpenDBRequest', 'IDBFactory', 'IDBVersionChangeEvent'];
const idbApi = () => idbMod || (idbMod = tagged(new Function('N', 'OP', 'C', 'Emitter', 'mkEvent', N(OP.module, 'idb'))(N, OP, C, Emitter, mkEvent), idbNames));
for (const n of ['indexedDB', ...idbNames]) {
  Object.defineProperty(globalThis, n, { get: () => idbApi()[n], set(v) { Object.defineProperty(globalThis, n, { value: v, writable: true, configurable: true }); }, configurable: true, enumerable: n === 'indexedDB' });
}

// ---------------------------------------------------------------------------- WebSocket
const sockets = new Map();
class WebSocket extends Emitter {
  constructor(url, protocols) {
    super();
    let u = String(url);
    if (/^https?:/i.test(u)) u = u.replace(/^http/i, 'ws');
    if (!/^wss?:\/\//i.test(u) && !/^\//.test(u)) { const e = new Error("Failed to construct 'WebSocket': The URL '" + u + "' is invalid."); e.name = 'SyntaxError'; throw e; }
    if (/^\//.test(u)) u = location.href.replace(/^http/, 'ws').replace(/^(wss?:\/\/[^/]+).*$/, '$1') + u;
    this.url = u;
    this.readyState = 0;
    this.protocol = '';
    this.extensions = '';
    this.bufferedAmount = 0;
    this.binaryType = 'blob';
    this.onopen = this.onmessage = this.onerror = this.onclose = null;
    const list = protocols === undefined ? [] : Array.isArray(protocols) ? protocols : [protocols];
    this._id = N(OP.wsOpen, u, list.map(String).join(', '));
    sockets.set(this._id, this);
  }
  send(data) {
    if (this.readyState === 0) { const e = new Error('Still in CONNECTING state.'); e.name = 'InvalidStateError'; throw e; }
    if (this.readyState !== 1) return;
    if (typeof data === 'string') N(OP.wsSend, this._id, 0, data);
    else if (data instanceof ArrayBuffer) N(OP.wsSend, this._id, 1, C.bin(new Uint8Array(data)));
    else if (ArrayBuffer.isView(data)) N(OP.wsSend, this._id, 1, C.bin(new Uint8Array(data.buffer, data.byteOffset, data.byteLength)));
    else if (data && data._t !== undefined) N(OP.wsSend, this._id, 1, unescape(encodeURIComponent(blobText(data))));
    else N(OP.wsSend, this._id, 0, String(data));
  }
  close(code = undefined, reason = undefined) {
    if (this.readyState >= 2) return;
    this.readyState = 2;
    N(OP.wsClose, this._id, code === undefined ? 1000 : code, reason === undefined ? '' : String(reason));
  }
}
Object.assign(WebSocket, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 });
Object.assign(WebSocket.prototype, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 });
globalThis.WebSocket = WebSocket;
handlers['ws:open'] = (id, proto) => { const ws = sockets.get(id); if (!ws) return; ws.readyState = 1; ws.protocol = proto; ws.dispatchEvent(mkEvent('open')); };
handlers['ws:msg'] = (id, data) => { const ws = sockets.get(id); if (ws && ws.readyState === 1) ws.dispatchEvent(mkEvent('message', { data, origin: new URL(ws.url).origin })); };
handlers['ws:bin'] = (id, data) => {
  const ws = sockets.get(id);
  if (!ws || ws.readyState !== 1) return;
  const u8 = C.unbin(data);
  const payload = ws.binaryType === 'arraybuffer' ? u8.buffer : new Blob([new TextDecoder().decode(u8)]);
  if (payload && ws.binaryType !== 'arraybuffer') payload._bytes = u8;
  ws.dispatchEvent(mkEvent('message', { data: payload, origin: new URL(ws.url).origin }));
};
handlers['ws:error'] = (id) => { const ws = sockets.get(id); if (ws) ws.dispatchEvent(mkEvent('error')); };
handlers['ws:close'] = (id, s) => {
  const ws = sockets.get(id);
  if (!ws) return;
  sockets.delete(id);
  const [code, reason, clean] = s.split('\n');
  ws.readyState = 3;
  ws.dispatchEvent(mkEvent('close', { code: Number(code), reason: reason || '', wasClean: clean === '1' }));
};

// ---------------------------------------------------------------------------- EventSource
const streams = new Map();
class EventSource extends Emitter {
  constructor(url, init) {
    super();
    this.url = new URL(String(url), location.href).href;
    this.withCredentials = !!(init && init.withCredentials);
    this.readyState = 0;
    this.onopen = this.onmessage = this.onerror = null;
    this._id = N(OP.sseOpen, this.url);
    streams.set(this._id, this);
  }
  close() { if (this.readyState === 2) return; this.readyState = 2; streams.delete(this._id); N(OP.sseClose, this._id); }
}
Object.assign(EventSource, { CONNECTING: 0, OPEN: 1, CLOSED: 2 });
globalThis.EventSource = EventSource;
handlers['sse:open'] = (id) => { const es = streams.get(id); if (es) { es.readyState = 1; es.dispatchEvent(mkEvent('open')); } };
handlers['sse:msg'] = (id, s) => {
  const es = streams.get(id);
  if (!es) return;
  const a = s.indexOf('\n'), b = s.indexOf('\n', a + 1);
  es.dispatchEvent(mkEvent(s.slice(0, a), { data: s.slice(b + 1), lastEventId: s.slice(a + 1, b), origin: new URL(es.url).origin }));
};
handlers['sse:error'] = (id, how) => {
  const es = streams.get(id);
  if (!es) return;
  es.readyState = how === 'fatal' ? 2 : 0;
  if (how === 'fatal') streams.delete(id);
  es.dispatchEvent(mkEvent('error'));
};

// ---------------------------------------------------------------------------- Workers
const workers = new Map();
class Worker extends Emitter {
  constructor(url, opts) {
    super();
    this.onmessage = this.onerror = this.onmessageerror = null;
    const u = String(url);
    const blob = blobUrls.get(u);
    const name = opts && opts.name !== undefined ? String(opts.name) : ''; // WorkerOptions.name
    const code = u.startsWith('data:') ? decodeData(u) : blob ? blobText(blob) : undefined;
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
// ponytail: SharedWorker runs as a dedicated worker per page (no cross-tab sharing).
globalThis.SharedWorker = Object.hasOwn(globalThis, 'SharedWorker') ? globalThis.SharedWorker : class SharedWorker extends Emitter {
  constructor(url) { super(); const w = new Worker(url); this.port = { postMessage: (d) => w.postMessage(d), start() {}, close() {}, addEventListener: (t, f) => w.addEventListener(t, f), removeEventListener: (t, f) => w.removeEventListener(t, f), set onmessage(f) { w.onmessage = f; }, get onmessage() { return w.onmessage; } }; }
};

