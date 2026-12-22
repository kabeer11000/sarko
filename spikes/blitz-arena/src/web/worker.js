// Worker global scope (body of function (N, OP, C, WID, HREF), evaluated in a fresh JS
// context of the tab arena; src/web/worker.rs). No DOM. Messages and timers are delivered
// by the page's event loop through __sarko_wmsg / __sarko_wtimer / __sarko_wfetch.
'use strict';
const g = globalThis;
// WHATWG Streams internals (webstd/streams*.js, evaluated before this file) stay private.
delete g.__sarko_streams;
const report = (e) => N(OP.workerUp, WID, String(e && e.message ? e.message : e) + (e && e.stack ? '\n' + e.stack : ''), 1);
const fmt = (a) => a.map((x) => (typeof x === 'string' ? x : (() => { try { return JSON.stringify(x); } catch (e) { return String(x); } })())).join(' ');
g.console = { log: (...a) => N(1, 0, '[worker] ' + fmt(a)), info: (...a) => N(1, 0, '[worker] ' + fmt(a)), debug() {}, warn: (...a) => N(1, 1, '[worker] ' + fmt(a)), error: (...a) => N(1, 2, '[worker] ' + fmt(a)), trace() {}, group() {}, groupEnd() {}, time() {}, timeEnd() {} };
const listeners = { message: [], error: [] };
g.self = g;
g.onmessage = null;
g.addEventListener = (t, f) => { (listeners[t] || (listeners[t] = [])).push(f); };
g.removeEventListener = (t, f) => { if (listeners[t]) listeners[t] = listeners[t].filter((x) => x !== f); };
g.postMessage = (data) => N(OP.workerUp, WID, C.ser(data));
g.close = () => N(OP.workerEnd, WID);
g.importScripts = (...urls) => { for (const u of urls) (0, eval)(N(OP.workerImport, WID, String(u))); };
g.location = { href: HREF, toString: () => HREF, origin: HREF.replace(/^(\w+:\/\/[^/]+).*$/, '$1') };
// WorkerNavigator (HTML 8.9.1): the same values as the window's navigator (jsdom.rs
// navigator_globals); no webdriver, which only Navigator has.
{
  const langs = Object.freeze((g.__sarko_langs || ['en-US']).slice());
  function WorkerNavigator() { throw new TypeError('Illegal constructor'); }
  const values = { userAgent: UA, appVersion: String(UA).replace(/^Mozilla\//, ''), appName: 'Netscape', appCodeName: 'Mozilla', product: 'Gecko',
    platform: g.__sarko_platform, language: langs[0], languages: langs, hardwareConcurrency: g.__sarko_cores || 4, onLine: true };
  for (const k in values) Object.defineProperty(WorkerNavigator.prototype, k, { get: { [k]() { return values[k]; } }[k], enumerable: true, configurable: true });
  Object.defineProperty(WorkerNavigator.prototype, Symbol.toStringTag, { value: 'WorkerNavigator', configurable: true });
  g.WorkerNavigator = WorkerNavigator;
  const nav = Object.create(WorkerNavigator.prototype);
  Object.defineProperty(g, 'navigator', { get: { navigator() { return nav; } }.navigator, enumerable: true, configurable: true });
  for (const k of ['__sarko_ua', '__sarko_langs', '__sarko_cores', '__sarko_platform']) delete g[k];
}
Object.defineProperty(g, Symbol.toStringTag, { value: 'DedicatedWorkerGlobalScope', configurable: true });
g.structuredClone = (v) => C.clone(v);
// MessageChannel inside the worker (scheduling libraries post to themselves through one).
// ponytail: ports stay within this worker; transferring a port to the page is not supported.
class MessagePort {
  constructor() { this.onmessage = null; this.__l = []; this.__other = null; }
  postMessage(data) { const o = this.__other; if (!o) return; const v = C.clone(data); g.setTimeout(() => o.__deliver(v), 0); }
  __deliver(data) { const ev = { type: 'message', data, target: this, currentTarget: this, ports: [] }; if (typeof this.onmessage === 'function') this.onmessage(ev); for (const f of this.__l) f.call(this, ev); }
  addEventListener(t, f) { if (t === 'message' && typeof f === 'function') this.__l.push(f); }
  removeEventListener(t, f) { this.__l = this.__l.filter((x) => x !== f); }
  start() {}
  close() { if (this.__other) this.__other.__other = null; this.__other = null; }
}
g.MessagePort = MessagePort;
g.MessageChannel = class MessageChannel { constructor() { this.port1 = new MessagePort(); this.port2 = new MessagePort(); this.port1.__other = this.port2; this.port2.__other = this.port1; } };
// base64 (not built into the JS engines).
const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
g.btoa = (s) => {
  s = String(s);
  let out = '';
  for (let i = 0; i < s.length; i += 3) {
    const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
    if (a > 255 || b > 255 || c > 255) throw new Error('InvalidCharacterError: btoa: characters outside Latin1');
    const n = (a << 16) | ((b || 0) << 8) | (c || 0);
    out += B64[n >> 18] + B64[(n >> 12) & 63] + (i + 1 < s.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < s.length ? B64[n & 63] : '=');
  }
  return out;
};
g.atob = (s) => {
  s = String(s).replace(/[\t\n\f\r ]/g, '');
  if (s.length % 4 === 0) s = s.replace(/==?$/, '');
  if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) throw new Error('InvalidCharacterError: atob: not base64');
  let out = '', bits = 0, n = 0;
  for (const ch of s) { n = (n << 6) | B64.indexOf(ch); bits += 6; if (bits >= 8) { bits -= 8; out += String.fromCharCode((n >> bits) & 255); } }
  return out;
};
const timeOrigin = Date.now();
// performance in workers (reCAPTCHA's worker reads performance.now()).
g.performance = { timeOrigin, now: () => Date.now() - timeOrigin, mark() {}, measure() {}, getEntriesByName: () => [], getEntriesByType: () => [], clearMarks() {}, clearMeasures() {} };

const timers = new Map();
let nextTimer = 1;
const schedule = (fn, ms, args, repeat) => { const id = nextTimer++; timers.set(id, { fn, args, repeat }); N(OP.workerTimer, WID, id, Math.max(0, +ms || 0), repeat ? 1 : 0); return id; };
const clear = (id) => { if (timers.delete(id)) N(OP.workerTimer, WID, id, -1, 0); };
g.setTimeout = (fn, ms, ...a) => schedule(fn, ms, a, false);
g.setInterval = (fn, ms, ...a) => schedule(fn, ms, a, true);
g.clearTimeout = g.clearInterval = clear;
g.queueMicrotask = (fn) => Promise.resolve().then(fn);

g.__sarko_wtimer = (id) => {
  const t = timers.get(id);
  if (!t) return;
  if (!t.repeat) timers.delete(id);
  try { typeof t.fn === 'function' ? t.fn(...t.args) : (0, eval)(String(t.fn)); } catch (e) { report(e); }
};
// A message from the page: a trusted MessageEvent, origin '' and source null as HTML's worker
// "message" steps set them (worker scripts check these before acting on a message).
class MessageEvent {
  constructor(type, init) { const i = init || {}; this.type = String(type); this.data = i.data === undefined ? null : i.data; this.origin = i.origin || ''; this.lastEventId = ''; this.source = null; this.ports = Object.freeze([]); this.target = this.currentTarget = null; this.timeStamp = g.performance.now(); }
  get isTrusted() { return trusted.has(this); }
  get [Symbol.toStringTag]() { return 'MessageEvent'; }
}
const trusted = new WeakSet();
g.MessageEvent = MessageEvent;
g.__sarko_wmsg = (_, s) => {
  const ev = new MessageEvent('message', { data: C.de(s) });
  ev.target = ev.currentTarget = g;
  trusted.add(ev);
  try { if (typeof g.onmessage === 'function') g.onmessage(ev); for (const f of listeners.message.slice()) typeof f === 'function' ? f(ev) : f.handleEvent(ev); } catch (e) { report(e); }
};

// fetch over op workerFetch; text bodies only.
const pending = new Map();
g.__sarko_wfetch = (id, s) => {
  const p = pending.get(id);
  if (!p) return;
  pending.delete(id);
  const a = s.indexOf('\n'), b = s.indexOf('\n', a + 1);
  const status = +s.slice(0, a), body = s.slice(b + 1), ct = s.slice(a + 1, b);
  if (!status) return p.reject(new TypeError('Failed to fetch: ' + body));
  p.resolve({ ok: status >= 200 && status < 300, status, url: p.url, headers: { get: (k) => (String(k).toLowerCase() === 'content-type' ? ct : null) }, text: () => Promise.resolve(body), json: () => Promise.resolve(JSON.parse(body)), arrayBuffer: () => Promise.resolve(C.unbin(unescape(encodeURIComponent(body))).buffer) });
};
g.fetch = (input, init) => {
  const url = typeof input === 'string' ? input : String(input && input.url ? input.url : input);
  const id = N(OP.workerFetch, WID, url, (init && init.method) || 'GET', init && init.body != null ? String(init.body) : '');
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject, url }));
};
