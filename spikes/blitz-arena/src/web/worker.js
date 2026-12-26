// Worker global scope (body of function (N, OP, C, WID, HREF, UA, NAME, SECURE, NET), evaluated
// in a fresh JS context of the tab arena; src/web/worker.rs). No DOM; the event model and the
// global's prototype chain come from web/worker_events.js, fetch/XHR/Blob/Performance from the
// page's webstd scripts, WebSocket/EventSource/IndexedDB from web/net.js (NET, shared too). Messages and timers are delivered by the page's event loop through
// __sarko_wmsg / __sarko_wtimer; fetch responses through fetch.js's __sarko_fetch_*.
'use strict';
const g = globalThis;
const wev = g.__sarko_wev;
// Boot internals (webstd/*.js, worker_events.js, evaluated before this file) stay private.
for (const k of ['__sarko_streams', '__sarko_wev', '__sarko_dom', '__sarko_blob']) delete g[k];
const own = (k, v) => Object.defineProperty(g, k, { value: v, writable: true, enumerable: true, configurable: true });
const illegal = function () { throw new TypeError('Illegal constructor'); };
const need = (got, n, what) => { if (got < n) throw new TypeError("Failed to execute '" + what + "': " + n + ' argument required, but only ' + got + ' present.'); };
// An uncaught error fires a cancelable ErrorEvent at the global; when no handler cancels it,
// it goes on to the Worker object in the page (HTML 10.2.4 "report an exception").
let reporting = false;
const report = (e) => {
  const msg = String(e && e.message !== undefined ? e.message : e);
  if (!reporting) {
    reporting = true;
    try { if (!wev.fire(g, new ErrorEvent('error', { message: msg, error: e, filename: HREF, cancelable: true }))) return; } finally { reporting = false; }
  }
  N(OP.workerUp, WID, msg + (e && e.stack ? '\n' + e.stack : ''), 1);
};
wev.onReport(report);
NET(N, OP, C, { trust: wev.trust, report, base: () => HREF, opaque: HREF.startsWith('data:') });
const fmt = (a) => a.map((x) => (typeof x === 'string' ? x : (() => { try { return JSON.stringify(x); } catch (e) { return String(x); } })())).join(' ');
g.console = { log: (...a) => N(1, 0, '[worker] ' + fmt(a)), info: (...a) => N(1, 0, '[worker] ' + fmt(a)), debug() {}, warn: (...a) => N(1, 1, '[worker] ' + fmt(a)), error: (...a) => N(1, 2, '[worker] ' + fmt(a)), trace() {}, group() {}, groupEnd() {}, time() {}, timeEnd() {} };
// MessagePorts transferred to or from the page (web/clone.js link).
const link = C.link((s) => N(OP.workerUp, WID, s), 'w');
Object.defineProperty(g, 'self', { get: { self() { return g; } }.self, set(v) { own('self', v); }, enumerable: true, configurable: true });
own('postMessage', function postMessage(message, transfer) {
  need(arguments.length, 1, 'postMessage');
  const ports = C.transferList(transfer).filter((x) => x instanceof MessagePort);
  N(OP.workerUp, WID, C.ser(ports.length ? { d: message, ports: link.out(ports) } : { d: message }));
});
own('close', function close() { N(OP.workerEnd, WID); });
own('importScripts', function importScripts(...urls) { for (const u of urls) N(OP.workerImport, WID, String(u)); });
own('reportError', function reportError(e) { need(arguments.length, 1, 'reportError'); report(e); });
own('name', NAME);
own('crossOriginIsolated', false);
// WorkerLocation (HTML 10.3.2): the worker's URL; a blob: worker's origin is the page's.
{
  const u = new URL(HREF);
  function WorkerLocation() { illegal(); }
  for (const k of ['href', 'origin', 'protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash']) {
    const v = u[k];
    Object.defineProperty(WorkerLocation.prototype, k, { get: { [k]() { return v; } }[k], enumerable: true, configurable: true });
  }
  Object.defineProperty(WorkerLocation.prototype, 'toString', { value: function toString() { return u.href; }, writable: true, enumerable: true, configurable: true });
  Object.defineProperty(WorkerLocation.prototype, Symbol.toStringTag, { value: 'WorkerLocation', configurable: true });
  Object.defineProperty(g, 'WorkerLocation', { value: WorkerLocation, writable: true, configurable: true });
  const loc = Object.create(WorkerLocation.prototype);
  Object.defineProperty(g, 'location', { get: { location() { return loc; } }.location, enumerable: true, configurable: true });
  own('origin', u.origin);
  // HTML "secure context" for workers: the creating document must be one, and the worker's URL
  // potentially trustworthy (blob: and data: workers take the creator's answer).
  own('isSecureContext', SECURE && (/^(blob|data|file):/.test(u.protocol) || /^https:/.test(u.origin) || /^http:\/\/(localhost|127\.0\.0\.1)(:\d+)?$/.test(u.origin)));
}
// WorkerNavigator (HTML 8.9.1): the same values as the window's navigator (jsdom.rs
// navigator_globals); no webdriver, which only Navigator has.
{
  const langs = Object.freeze((g.__sarko_langs || ['en-US']).slice());
  function WorkerNavigator() { throw new TypeError('Illegal constructor'); }
  const values = { userAgent: UA, appVersion: String(UA).replace(/^Mozilla\//, ''), appName: 'Netscape', appCodeName: 'Mozilla', product: 'Gecko',
    platform: g.__sarko_platform, language: langs[0], languages: langs, hardwareConcurrency: g.__sarko_cores || 4, onLine: true };
  if (g.isSecureContext && g.__sarko_memory) values.deviceMemory = g.__sarko_memory; // [SecureContext]
  for (const k in values) Object.defineProperty(WorkerNavigator.prototype, k, { get: { [k]() { return values[k]; } }[k], enumerable: true, configurable: true });
  Object.defineProperty(WorkerNavigator.prototype, Symbol.toStringTag, { value: 'WorkerNavigator', configurable: true });
  g.WorkerNavigator = WorkerNavigator;
  const nav = Object.create(WorkerNavigator.prototype);
  Object.defineProperty(g, 'navigator', { get: { navigator() { return nav; } }.navigator, enumerable: true, configurable: true });
  for (const k of ['__sarko_ua', '__sarko_langs', '__sarko_cores', '__sarko_memory', '__sarko_platform']) delete g[k];
}
g.structuredClone = (v) => C.clone(v);
// MessageChannel / MessagePort (HTML 9.4): each message is its own task; a port delivers once
// started (start() or setting onmessage), earlier messages wait in its queue.
const portState = new WeakMap();
class MessagePort extends EventTarget {
  constructor() { super(); illegal(); }
  postMessage(message, transfer) {
    need(arguments.length, 1, 'postMessage');
    const s = portState.get(this), o = s.other;
    const ports = C.transferList(transfer).filter((x) => x instanceof MessagePort);
    if (s.closed || !o) return;
    const os = portState.get(o);
    os.queue.push(new MessageEvent('message', { data: C.clone(message), ports }));
    pump(o, os);
  }
  start() { const s = portState.get(this); if (!s.started) { s.started = true; pump(this, s); } }
  close() { const s = portState.get(this); s.closed = true; s.queue.length = 0; }
}
const pump = (port, s) => {
  if (!s.started || s.scheduled || !s.queue.length) return;
  s.scheduled = true;
  task(() => { s.scheduled = false; const ev = s.queue.shift(); if (ev && !s.closed) wev.fire(port, ev); pump(port, s); });
};
wev.onAttr(MessagePort.prototype, 'message');
wev.onAttr(MessagePort.prototype, 'messageerror');
{
  const d = Object.getOwnPropertyDescriptor(MessagePort.prototype, 'onmessage');
  Object.defineProperty(MessagePort.prototype, 'onmessage', Object.assign({}, d, { set: { onmessage(f) { d.set.call(this, f); this.start(); } }.onmessage }));
}
const mkPort = () => { const p = Object.create(MessagePort.prototype); portState.set(p, { other: null, queue: [], started: false, closed: false, scheduled: false }); return p; };
class MessageChannel {
  constructor() {
    const a = mkPort(), b = mkPort();
    portState.get(a).other = b; portState.get(b).other = a;
    Object.defineProperty(this, 'port1', { value: a, enumerable: true });
    Object.defineProperty(this, 'port2', { value: b, enumerable: true });
  }
}
for (const [n, Cl] of [['MessagePort', MessagePort], ['MessageChannel', MessageChannel]]) {
  Object.defineProperty(Cl.prototype, Symbol.toStringTag, { value: n, configurable: true });
  Object.defineProperty(g, n, { value: Cl, writable: true, configurable: true });
}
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

const timers = new Map();
let nextTimer = 1, nesting = 0;
// HTML timer initialization: nested more than 5 levels deep, at least 4 ms. `level` 0 marks
// internal tasks (MessagePort), never clamped. As in prelude.js.
const schedule = (fn, ms, args, repeat, level = nesting + 1) => {
  ms = Math.max(0, +ms || 0);
  if (level > 5 && ms < 4) ms = 4;
  const id = nextTimer++;
  timers.set(id, { fn, args, repeat, level });
  N(OP.workerTimer, WID, id, ms, repeat ? 1 : 0);
  return id;
};
const task = (fn) => schedule(fn, 0, [], false, 0);
const clear = (id) => { if (timers.delete(id)) N(OP.workerTimer, WID, id, -1, 0); };
g.setTimeout = (fn, ms, ...a) => schedule(fn, ms, a, false);
g.setInterval = (fn, ms, ...a) => schedule(fn, ms, a, true);
g.clearTimeout = g.clearInterval = clear;
g.queueMicrotask = (fn) => Promise.resolve().then(fn);

g.__sarko_wtimer = (id) => {
  const t = timers.get(id);
  if (!t) return;
  if (!t.repeat) timers.delete(id);
  else if (++t.level === 6) N(OP.workerTimer, WID, id, 4, 2); // an interval nests in itself: clamped from now on
  nesting = t.level;
  try { typeof t.fn === 'function' ? t.fn(...t.args) : (0, eval)(String(t.fn)); } catch (e) { report(e); } finally { nesting = 0; }
};
// A message from the page: { d } with transferred port ids, or { p, d } for a port it holds.
// A trusted MessageEvent, origin '' and source null as HTML's worker "message" steps set them
// (worker scripts check these before acting on a message).
g.__sarko_wmsg = (_, s) => {
  let m;
  try { m = C.de(s); } catch (e) { wev.fire(g, new MessageEvent('messageerror')); return; }
  if (m.p !== undefined) return link.deliver(m.p, m.d);
  wev.fire(g, new MessageEvent('message', { data: m.d, ports: link.in(m.ports) }));
};
