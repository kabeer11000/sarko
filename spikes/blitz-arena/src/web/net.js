// Sockets, EventSource, IndexedDB and object URLs for every realm: pages, frames and workers (body of
// function (N, OP, C, ENV), called by web.js and web/worker.js). N = native dispatcher, OP = op
// table (web/mod.rs), C = structured clone codec, ENV = { trust(ev): mark an event trusted,
// report(e): report a listener's exception, base(): the realm's API base URL,
// opaque: a worker with an opaque origin, which has no storage (web/store.rs refuses it too) }.
// Events from Rust arrive through __sarko_web(id, "kind\npayload") and
// __sarko_web_bytes(id, ArrayBuffer) (a binary WebSocket message).
'use strict';
const handlers = Object.create(null);
const guard = (f) => (...a) => { try { f(...a); } catch (e) { ENV.report(e); } };
globalThis.__sarko_web = (id, s) => { const i = s.indexOf('\n'), h = handlers[s.slice(0, i)]; if (h) guard(h)(id, s.slice(i + 1)); };
globalThis.__sarko_web_bytes = guard((id, buffer) => handlers['ws:bin'](id, buffer));
const own = (name, value) => Object.defineProperty(globalThis, name, { value, writable: true, configurable: true });
const fail = (msg, name) => { throw new DOMException(msg, name); };

// Minimal event target with on<type> properties, listener objects and {once}.
class Emitter {
  constructor() { Object.defineProperty(this, '_l', { value: Object.create(null) }); }
  addEventListener(t, f, o) { if (!f) return; const l = this._l[t] || (this._l[t] = []); if (!l.some((x) => x.f === f)) l.push({ f, once: !!(o && o.once) }); }
  removeEventListener(t, f) { const l = this._l[t]; if (l) this._l[t] = l.filter((x) => x.f !== f || ((x.removed = true), false)); }
  dispatchEvent(ev) {
    try { if (!ev.target) Object.defineProperty(ev, 'target', { value: this, configurable: true }); } catch (e) {}
    try { Object.defineProperty(ev, 'currentTarget', { value: this, configurable: true }); } catch (e) {}
    let threw = false; // IndexedDB aborts the transaction of a listener that threw
    const fire = (f) => { try { typeof f === 'function' ? f.call(this, ev) : f.handleEvent(ev); } catch (e) { threw = true; ENV.report(e); } };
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
    Object.defineProperty(this, '_threw', { value: threw, writable: true, configurable: true });
    return !ev.defaultPrevented;
  }
}
const mkEvent = (type, props) => {
  const C = globalThis.Event;
  const ev = C ? new C(type) : { type };
  if (props) for (const k in props) { try { Object.defineProperty(ev, k, { value: props[k], configurable: true, enumerable: true }); } catch (e) { ev[k] = props[k]; } }
  return ev;
};
Object.setPrototypeOf(Emitter.prototype, EventTarget.prototype); // instanceof EventTarget
const fire = (target, ev) => { ENV.trust(ev); target.dispatchEvent(ev); };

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
// ---------------------------------------------------------------------------- IndexedDB
let idbMod = null;
const idbNames = ['IDBKeyRange', 'IDBDatabase', 'IDBTransaction', 'IDBObjectStore', 'IDBIndex', 'IDBCursor', 'IDBCursorWithValue', 'IDBRecord', 'IDBRequest', 'IDBOpenDBRequest', 'IDBFactory', 'IDBVersionChangeEvent'];
const idbApi = () => idbMod || (idbMod = tagged(new Function('N', 'OP', 'C', 'Emitter', 'mkEvent', 'OPAQUE', N(OP.module, 'idb'))(N, OP, C, Emitter, mkEvent, ENV.opaque), idbNames));
for (const n of ['indexedDB', ...idbNames]) {
  Object.defineProperty(globalThis, n, { get: () => idbApi()[n], set(v) { Object.defineProperty(globalThis, n, { value: v, writable: true, configurable: true }); }, configurable: true, enumerable: n === 'indexedDB' });
}

// ---------------------------------------------------------------------------- Cache API
// [SecureContext]; lazy (web/cache.js). The realm calls `caches` once it knows whether it is one.
const cacheDeps = globalThis.__sarko_cache_deps;
delete globalThis.__sarko_cache_deps;
const caches = (secure) => {
  if (!secure || !cacheDeps || !N(OP.cacheAvail)) return;
  let mod = null;
  const names = ['CacheStorage', 'Cache'];
  const api = () => mod || (mod = tagged(new Function('N', 'OP', 'D', N(OP.module, 'cache'))(N, OP, cacheDeps), names));
  for (const n of ['caches', ...names]) {
    Object.defineProperty(globalThis, n, { get: { [n]() { return api()[n]; } }[n], set(v) { Object.defineProperty(globalThis, n, { value: v, writable: true, configurable: true }); }, configurable: true, enumerable: n === 'caches' });
  }
};

// ---------------------------------------------------------------------------- WebSocket
// https://websockets.spec.whatwg.org/ (the protocol: web/socket.rs)
if (!globalThis.CloseEvent) {
  const f = new WeakMap();
  class CloseEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const i = init || {};
      f.set(this, { wasClean: !!i.wasClean, code: i.code === undefined ? 0 : Number(i.code) & 65535, reason: i.reason === undefined ? '' : String(i.reason) });
    }
    get wasClean() { return f.get(this).wasClean; }
    get code() { return f.get(this).code; }
    get reason() { return f.get(this).reason; }
  }
  own('CloseEvent', tagged({ CloseEvent }, ['CloseEvent']).CloseEvent);
}
const constants = (K, names) => names.forEach((n, i) => { for (const o of [K, K.prototype]) Object.defineProperty(o, n, { value: i, enumerable: true }); });
const sockets = new Map();
class WebSocket extends Emitter {
  constructor(url, protocols) {
    super();
    let u;
    try { u = new URL(String(url), ENV.base()); } catch (e) { fail("Failed to construct 'WebSocket': The URL '" + url + "' is invalid.", 'SyntaxError'); }
    if (u.protocol === 'http:' || u.protocol === 'https:') u = new URL(u.href.replace(/^http/, 'ws'));
    if (u.protocol !== 'ws:' && u.protocol !== 'wss:') fail("Failed to construct 'WebSocket': The URL's scheme must be either 'http', 'https', 'ws', or 'wss'. '" + u.protocol.slice(0, -1) + "' is not allowed.", 'SyntaxError');
    const list = (protocols === undefined ? [] : Array.isArray(protocols) ? protocols : [protocols]).map(String);
    const bad = list.find((p, i) => !/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(p) || list.indexOf(p) !== i);
    if (bad !== undefined) fail("Failed to construct 'WebSocket': The subprotocol '" + bad + "' is invalid.", 'SyntaxError');
    this.url = u.href.replace(/#.*$/, '');
    this.readyState = 0;
    this.protocol = '';
    this.extensions = '';
    this.bufferedAmount = 0;
    this.binaryType = 'blob';
    this.onopen = this.onmessage = this.onerror = this.onclose = null;
    this._id = N(OP.wsOpen, this.url, list.join(', '));
    sockets.set(this._id, this);
  }
  send(data) {
    if (this.readyState === 0) fail("Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.", 'InvalidStateError');
    if (this.readyState !== 1) return;
    N(OP.wsSend, this._id, data instanceof Blob ? data._b : data instanceof ArrayBuffer || ArrayBuffer.isView(data) ? data : String(data));
  }
  close(code = undefined, reason = undefined) {
    if (code !== undefined && code !== 1000 && !(code >= 3000 && code <= 4999)) fail("Failed to execute 'close' on 'WebSocket': The close code must be either 1000, or between 3000 and 4999. " + code + ' is neither.', 'InvalidAccessError');
    reason = reason === undefined ? '' : String(reason);
    if (new TextEncoder().encode(reason).length > 123) fail("Failed to execute 'close' on 'WebSocket': The message must not be greater than 123 bytes.", 'SyntaxError');
    if (this.readyState >= 2) return;
    this.readyState = 2;
    N(OP.wsClose, this._id, code === undefined ? 1005 : code, reason); // 1005: a close frame without a code
  }
}
constants(WebSocket, ['CONNECTING', 'OPEN', 'CLOSING', 'CLOSED']);
own('WebSocket', WebSocket);
const wsMessage = (id, wrap) => { const ws = sockets.get(id); if (ws && ws.readyState === 1) fire(ws, new MessageEvent('message', { data: wrap(ws), origin: new URL(ws.url).origin })); };
handlers['ws:open'] = (id, proto) => { const ws = sockets.get(id); if (!ws || ws.readyState !== 0) return; ws.readyState = 1; ws.protocol = proto; fire(ws, new Event('open')); };
handlers['ws:msg'] = (id, data) => wsMessage(id, () => data);
handlers['ws:bin'] = (id, buffer) => wsMessage(id, (ws) => (ws.binaryType === 'arraybuffer' ? buffer : new Blob([buffer])));
handlers['ws:error'] = (id) => { const ws = sockets.get(id); if (ws) { ws.readyState = 3; fire(ws, new Event('error')); } };
handlers['ws:close'] = (id, s) => {
  const ws = sockets.get(id);
  if (!ws) return;
  sockets.delete(id);
  const [, code, clean, reason] = /^(\d+)\n(\d)\n([^]*)$/.exec(s);
  ws.readyState = 3;
  fire(ws, new CloseEvent('close', { code: Number(code), reason, wasClean: clean === '1' }));
};

// ---------------------------------------------------------------------------- EventSource
const streams = new Map();
class EventSource extends Emitter {
  constructor(url, init) {
    super();
    try { this.url = new URL(String(url), ENV.base()).href; } catch (e) { fail("Failed to construct 'EventSource': Cannot open an EventSource to '" + url + "'. The URL is invalid.", 'SyntaxError'); }
    this.withCredentials = !!(init && init.withCredentials);
    this.readyState = 0;
    this.onopen = this.onmessage = this.onerror = null;
    this._id = N(OP.sseOpen, this.url, this.withCredentials ? 1 : 0);
    streams.set(this._id, this);
  }
  close() { if (this.readyState === 2) return; this.readyState = 2; streams.delete(this._id); N(OP.sseClose, this._id); }
}
constants(EventSource, ['CONNECTING', 'OPEN', 'CLOSED']);
own('EventSource', EventSource);
handlers['sse:open'] = (id) => { const es = streams.get(id); if (es) { es.readyState = 1; fire(es, new Event('open')); } };
handlers['sse:msg'] = (id, s) => {
  const es = streams.get(id);
  if (!es) return;
  const a = s.indexOf('\n'), b = s.indexOf('\n', a + 1);
  fire(es, new MessageEvent(s.slice(0, a), { data: s.slice(b + 1), lastEventId: s.slice(a + 1, b), origin: new URL(es.url).origin }));
};
handlers['sse:error'] = (id, how) => {
  const es = streams.get(id);
  if (!es) return;
  es.readyState = how === 'fatal' ? 2 : 0;
  if (how === 'fatal') streams.delete(id);
  fire(es, new Event('error'));
};

// ---------------------------------------------------------------------------- blobs, object URLs
const blobUrls = new Map();
const latin1 = (b) => { let s = ''; for (let i = 0; i < b.length; i += 8192) s += String.fromCharCode.apply(null, b.subarray(i, i + 8192)); return s; };
{
  const U = globalThis.URL;
  // Other objects (MediaSource: media.js, evaluated earlier) keep their own URL scheme; this
  // replaced media.js's version, so MSE players (YouTube) never got sourceopen.
  const prevCreate = U.createObjectURL, prevRevoke = U.revokeObjectURL;
  U.createObjectURL = (b) => {
    if (prevCreate && !(b instanceof Blob)) return prevCreate.call(U, b);
    // File API 8.3.2: the realm's origin ('null' in a sandboxed frame) and a UUID.
    const u = 'blob:' + N(OP.realmOrigin) + '/' + crypto.randomUUID(); blobUrls.set(u, b);
    if (b && b._b) N(OP.blobPut, u, b.type, latin1(b._b)); // the engine loads it (img, fetch, XHR)
    return u;
  };
  U.revokeObjectURL = (u) => { if (blobUrls.delete(String(u))) N(OP.blobDrop, String(u)); else if (prevRevoke) prevRevoke.call(U, u); };
}

return { handlers, Emitter, mkEvent, tagged, fire, caches };
