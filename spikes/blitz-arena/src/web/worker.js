// Worker global scope (body of function (N, OP, C, WID, HREF), evaluated in a fresh QuickJS
// context of the tab arena; src/web/worker.rs). No DOM. Messages and timers are delivered
// by the page's event loop through __sarko_wmsg / __sarko_wtimer / __sarko_wfetch.
'use strict';
const g = globalThis;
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
g.navigator = { userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) sarko/0.1', hardwareConcurrency: 1, language: 'en-US', onLine: true };
g.structuredClone = (v) => C.clone(v);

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
g.__sarko_wmsg = (_, s) => {
  const ev = { type: 'message', data: C.de(s), target: g, currentTarget: g, ports: [] };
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
