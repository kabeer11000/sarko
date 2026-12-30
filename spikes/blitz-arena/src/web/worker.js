// Worker global scope (body of function (N, OP, C, WID, HREF, UA, NAME, SECURE, SHARED, OPAQUE, NET, MSG),
// evaluated in a fresh JS context of the tab arena; src/web/worker.rs). No DOM; the event model and
// the global's prototype chain come from web/worker_events.js, fetch/XHR/Blob/Performance from the
// page's webstd scripts, WebSocket/EventSource/IndexedDB from web/net.js (NET), ports,
// BroadcastChannel and nested workers from webstd/messaging.js (MSG). The page's event loop
// delivers messages through __sarko_mail, timers through __sarko_wtimer, fetch responses through
// fetch.js's __sarko_fetch_*.
'use strict';
const g = globalThis;
const wev = g.__sarko_wev;
// Boot internals (webstd/*.js, worker_events.js, evaluated before this file) stay private.
for (const k of ['__sarko_streams', '__sarko_wev', '__sarko_dom', '__sarko_blob']) delete g[k];
const own = (k, v) => Object.defineProperty(g, k, { value: v, writable: true, enumerable: true, configurable: true });
const illegal = function () { throw new TypeError('Illegal constructor'); };
const SERVICE = g.__sarko_service === true;
delete g.__sarko_service;
const need = (got, n, what) => { if (got < n) throw new TypeError("Failed to execute '" + what + "': " + n + ' argument required, but only ' + got + ' present.'); };
// "Report an exception" (HTML 8.1.4.6): a cancelable ErrorEvent at the global; when no handler
// cancels it, it goes on to the Worker object that made this one (a shared worker's stays here).
let reporting = false;
const uncaught = (info, error = null) => {
  if (!reporting) {
    reporting = true;
    try { if (!wev.fire(g, new ErrorEvent('error', { ...info, error, cancelable: true }))) return; } finally { reporting = false; }
  }
  if (SHARED) N(1, 3, '[worker] ' + info.message + ' (' + info.filename + ':' + info.lineno + ')');
  else N(OP.workerUp, WID, C.pack(info).s, '', undefined, 1);
};
const report = (e) => {
  // An error no JS frame is on the stack of, before the script ran: it (or its module graph)
  // does not parse or link. The engine then fires `error` at the Worker and ends this one.
  if (e instanceof Error && e.stack === '' && N(OP.workerUp, WID, '', '', undefined, 2)) return;
  const o = e !== null && typeof e === 'object' ? e : {};
  uncaught({ message: 'Uncaught ' + String(e), filename: String(o.fileName || HREF), lineno: o.lineNumber || 0, colno: o.columnNumber || 0 }, e);
};
g.__sarko_uncaught = report; // uncaught in a script or task: js_sm report(), which logged it
wev.onReport(report);
const net = NET(N, OP, C, { trust: wev.trust, report, base: () => HREF, opaque: OPAQUE });
const fmt = (a) => a.map((x) => (typeof x === 'string' ? x : (() => { try { return JSON.stringify(x); } catch (e) { return String(x); } })())).join(' ');
g.console = { log: (...a) => N(1, 0, '[worker] ' + fmt(a)), info: (...a) => N(1, 0, '[worker] ' + fmt(a)), debug() {}, warn: (...a) => N(1, 1, '[worker] ' + fmt(a)), error: (...a) => N(1, 2, '[worker] ' + fmt(a)), trace() {}, group() {}, groupEnd() {}, time() {}, timeEnd() {} };
Object.defineProperty(g, 'self', { get: { self() { return g; } }.self, set(v) { own('self', v); }, enumerable: true, configurable: true });
own('close', function close() { N(OP.workerEnd, WID); });
own('importScripts', function importScripts(...urls) {
  if (N(OP.workerImport, WID, '') === null) throw new TypeError("Failed to execute 'importScripts': Module scripts don't support importScripts().");
  const all = urls.map((u) => { try { return new URL(String(u), HREF).href; } catch (e) { throw new DOMException("Failed to execute 'importScripts': The URL '" + u + "' is invalid.", 'SyntaxError'); } });
  for (const u of all) {
    let failed; // undefined: it ran
    // What another origin's script throws stays its own (worker.rs, "muted errors").
    try { failed = N(OP.workerImport, WID, u); } catch (e) { if (!(e instanceof Error) || e.message !== 'sarko:muted') throw e; failed = "The script at '" + u + "' failed to load."; }
    if (failed) throw new DOMException("Failed to execute 'importScripts': " + failed, 'NetworkError');
  }
});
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
  net.caches(g.isSecureContext && !OPAQUE);
}
// WorkerNavigator (HTML 8.9.1): the same values as the window's navigator (jsdom.rs
// navigator_globals); no webdriver, which only Navigator has.
{
  const langs = Object.freeze((g.__sarko_langs || ['en-US']).slice());
  function WorkerNavigator() { throw new TypeError('Illegal constructor'); }
  const values = { userAgent: UA, appVersion: String(UA).replace(/^Mozilla\//, ''), appName: 'Netscape', appCodeName: 'Mozilla', product: 'Gecko',
    platform: g.__sarko_platform, language: langs[0], languages: langs, hardwareConcurrency: g.__sarko_cores || 4, onLine: true };
  if (g.isSecureContext && g.__sarko_memory) values.deviceMemory = g.__sarko_memory; // [SecureContext]
  if (g.isSecureContext && g.__sarko_uadata) { // webstd/uadata.js, [SecureContext]
    values.userAgentData = g.__sarko_uadata.data;
    Object.defineProperty(g, 'NavigatorUAData', { value: g.__sarko_uadata.NavigatorUAData, writable: true, configurable: true });
  }
  delete g.__sarko_uadata;
  for (const k in values) Object.defineProperty(WorkerNavigator.prototype, k, { get: { [k]() { return values[k]; } }[k], enumerable: true, configurable: true });
  Object.defineProperty(WorkerNavigator.prototype, Symbol.toStringTag, { value: 'WorkerNavigator', configurable: true });
  g.WorkerNavigator = WorkerNavigator;
  const nav = Object.create(WorkerNavigator.prototype);
  Object.defineProperty(g, 'navigator', { get: { navigator() { return nav; } }.navigator, enumerable: true, configurable: true });
  for (const k of ['__sarko_ua', '__sarko_langs', '__sarko_cores', '__sarko_memory', '__sarko_platform']) delete g[k];
}
// The clone, ports, BroadcastChannel, Worker (nested workers) and this worker's own messages:
// trusted MessageEvents with origin '' and source null.
{
  const on = (proto, ...types) => types.forEach((t) => wev.onAttr(proto, t));
  const define = (k, value) => Object.defineProperty(g, k, { value, writable: true, configurable: true });
  const M = MSG(N, OP, C, { task: (f) => task(f), fire: wev.fire, on, own: define, uncaught, base: () => HREF });
  // A service worker's global is finished by web/sw_global.js.
  if (SERVICE) Object.defineProperty(g, '__sarko_sw_deps', { value: { N, OP, C, wev, uncaught, report, href: HREF }, configurable: true });
  else if (SHARED) M.mail.connect = (id, m) => wev.fire(g, new MessageEvent('connect', { data: '', source: m.ports[0], ports: m.ports }));
  else {
    M.mail.message = (id, m) => M.deliver(g, m);
    own('postMessage', function postMessage(message, transfer = undefined) {
      need(arguments.length, 1, 'postMessage');
      M.send(M.transferable(transfer), message, (s, ids, bytes) => N(OP.workerUp, WID, s, ids, bytes));
    });
  }
}
// base64 (not built into the JS engines).
const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
g.btoa = (s) => {
  s = String(s);
  let out = '';
  for (let i = 0; i < s.length; i += 3) {
    const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
    if (a > 255 || b > 255 || c > 255) throw new DOMException("Failed to execute 'btoa': The string contains characters outside of the Latin1 range.", 'InvalidCharacterError');
    const n = (a << 16) | ((b || 0) << 8) | (c || 0);
    out += B64[n >> 18] + B64[(n >> 12) & 63] + (i + 1 < s.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < s.length ? B64[n & 63] : '=');
  }
  return out;
};
g.atob = (s) => {
  s = String(s).replace(/[\t\n\f\r ]/g, '');
  if (s.length % 4 === 0) s = s.replace(/==?$/, '');
  if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) throw new DOMException("Failed to execute 'atob': The string is not correctly encoded.", 'InvalidCharacterError');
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
g.queueMicrotask = (fn) => {
  if (typeof fn !== 'function') throw new TypeError("Failed to execute 'queueMicrotask': The callback provided as parameter 1 is not a function.");
  Promise.resolve().then(() => { try { fn(); } catch (e) { report(e); } }); // an error event, not an unhandledrejection
};

g.__sarko_wtimer = (id) => {
  const t = timers.get(id);
  if (!t) return;
  if (!t.repeat) timers.delete(id);
  else if (++t.level === 6) N(OP.workerTimer, WID, id, 4, 2); // an interval nests in itself: clamped from now on
  nesting = t.level;
  try { typeof t.fn === 'function' ? t.fn(...t.args) : (0, eval)(String(t.fn)); } catch (e) { report(e); } finally { nesting = 0; }
};
