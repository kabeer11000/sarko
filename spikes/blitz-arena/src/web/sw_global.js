// ServiceWorkerGlobalScope (src/sw), after worker.js in a worker of a hidden host arena. The
// engine sends events through __sarko_sw; commands go back with op swWorker.
(() => {
  'use strict';
  const g = globalThis;
  const { N, OP, C, wev, href } = g.__sarko_sw_deps;
  delete g.__sarko_sw_deps;
  const send = (cmd) => N(OP.swWorker, JSON.stringify(cmd));
  const P = __sarkoPorts(send, C);
  const calls = new Map();
  let nextCall = 1;
  const call = (cmd) => new Promise((resolve, reject) => { const rid = nextCall++; calls.set(rid, { resolve, reject }); send({ ...cmd, rid }); });
  // Not exposed in service workers.
  for (const k of ['close', 'postMessage', 'XMLHttpRequest', 'XMLHttpRequestEventTarget', 'XMLHttpRequestUpload', 'Worker', 'SharedWorker', 'EventSource', 'WebSocket', 'FileReaderSync']) delete g[k];
  delete g.URL.createObjectURL;
  delete g.URL.revokeObjectURL;

  const KEY = Symbol();
  const expose = (K) => { Object.defineProperty(K.prototype, Symbol.toStringTag, { value: K.name, configurable: true }); Object.defineProperty(g, K.name, { value: K, writable: true, configurable: true }); };
  const getters = (K, names) => { for (const n of names) Object.defineProperty(K.prototype, n, { get() { return this['_' + n]; }, enumerable: true, configurable: true }); };
  const attrs = (proto, types) => types.forEach((t) => wev.onAttr(proto, t));

  // Events whose lifetime waitUntil() extends.
  const extended = new WeakMap();
  class ExtendableEvent extends Event {
    constructor(type, init = undefined) { super(type, init); extended.set(this, { waits: [] }); }
    waitUntil(p) {
      if (!this.isTrusted) throw new DOMException('The event is not dispatched by the browser.', 'InvalidStateError');
      extended.get(this).waits.push(Promise.resolve(p));
    }
  }
  // Settles when every promise given to waitUntil(), including later ones, has: all fulfilled?
  const settled = (ev) => {
    const { waits } = extended.get(ev);
    const step = (n, ok) => Promise.allSettled(waits.slice(n)).then((r) => {
      const all = ok && r.every((x) => x.status === 'fulfilled');
      return waits.length > n + r.length ? step(n + r.length, all) : all;
    });
    return step(0, true);
  };
  const responded = new WeakMap();
  class FetchEvent extends ExtendableEvent {
    constructor(type, init) {
      if (!init || !init.request) throw new TypeError("Failed to construct 'FetchEvent': required member request is undefined.");
      super(type, init);
      this._request = init.request;
      this._clientId = init.clientId || '';
      this._resultingClientId = init.resultingClientId || '';
      this._replacesClientId = init.replacesClientId || '';
      this._handled = init.handled || new Promise(() => {});
      this._preloadResponse = Promise.resolve(undefined);
    }
    respondWith(r) {
      if (responded.has(this)) throw new DOMException('respondWith() was already called.', 'InvalidStateError');
      if (!this.isTrusted) throw new DOMException('The event is not dispatched by the browser.', 'InvalidStateError');
      this.stopImmediatePropagation();
      const p = Promise.resolve(r);
      responded.set(this, p);
      this.waitUntil(p.catch(() => {}));
    }
  }
  getters(FetchEvent, ['request', 'clientId', 'resultingClientId', 'replacesClientId', 'handled', 'preloadResponse']);
  class ExtendableMessageEvent extends ExtendableEvent {
    constructor(type, init = {}) {
      super(type, init);
      this._data = init.data === undefined ? null : init.data;
      this._origin = init.origin || '';
      this._lastEventId = init.lastEventId || '';
      this._source = init.source || null;
      this._ports = Object.freeze([...(init.ports || [])]);
    }
  }
  getters(ExtendableMessageEvent, ['data', 'origin', 'lastEventId', 'source', 'ports']);

  class Client {
    constructor(key, c) { if (key !== KEY) throw new TypeError('Illegal constructor'); this._id = c.id; this._url = c.url; this._type = 'window'; this._frameType = c.nested ? 'nested' : 'top-level'; }
    postMessage(message, options = undefined) {
      if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'Client': 1 argument required.");
      send({ t: 'post', client: this._id, ...P.pack(message, options) });
    }
  }
  getters(Client, ['url', 'id', 'type', 'frameType']);
  class WindowClient extends Client {}
  // ponytail: every client is a document; focus, visibility and navigate() are not offered.
  const client = (c) => (c.url === undefined ? new Client(KEY, c) : new WindowClient(KEY, c));
  class Clients {
    constructor(key) { if (key !== KEY) throw new TypeError('Illegal constructor'); }
    matchAll(options = undefined) {
      const o = options || {}, type = o.type === undefined ? 'window' : String(o.type);
      if (!['window', 'worker', 'sharedworker', 'all'].includes(type)) return Promise.reject(new TypeError('Invalid client type'));
      return call({ t: 'matchAll', uncontrolled: !!o.includeUncontrolled }).then((list) => Object.freeze(type === 'window' || type === 'all' ? list.map(client) : []));
    }
    get(id) { return this.matchAll({ includeUncontrolled: true }).then((list) => list.find((c) => c.id === String(id))); }
    claim() { return call({ t: 'claim' }).then(() => undefined); }
  }

  class ServiceWorker extends EventTarget {
    constructor(key, v) { if (key !== KEY) throw new TypeError('Illegal constructor'); super(); this._id = v.id; this._scriptURL = v.url; this._state = v.state; }
    postMessage(message, options = undefined) { send({ t: 'post', to: this._id, ...P.pack(message, options) }); }
  }
  getters(ServiceWorker, ['scriptURL', 'state']);
  const workers = new Map();
  const worker = (v) => {
    if (!v) return null;
    let w = workers.get(v.id);
    if (!w) workers.set(v.id, (w = new ServiceWorker(KEY, v)));
    return w;
  };
  const state = (w, value) => { if (w && w._state !== value) { w._state = value; wev.fire(w, new Event('statechange')); } };
  class ServiceWorkerRegistration extends EventTarget {
    constructor(key) { if (key !== KEY) throw new TypeError('Illegal constructor'); super(); this._scope = new URL('./', href).href; this._installing = this._waiting = this._active = null; this._updateViaCache = 'imports'; }
    update() { return Promise.resolve(this); }
    unregister() { return Promise.reject(new DOMException('Unregistering from the worker is not supported.', 'NotSupportedError')); }
  }
  getters(ServiceWorkerRegistration, ['scope', 'installing', 'waiting', 'active', 'updateViaCache']);
  const registration = new ServiceWorkerRegistration(KEY);
  const self_ = new ServiceWorker(KEY, { id: 0, url: href, state: 'parsed' });

  class ServiceWorkerGlobalScope extends g.WorkerGlobalScope {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  for (const K of [ExtendableEvent, FetchEvent, ExtendableMessageEvent, Client, WindowClient, Clients, ServiceWorker, ServiceWorkerRegistration, ServiceWorkerGlobalScope]) expose(K);
  Object.setPrototypeOf(g, ServiceWorkerGlobalScope.prototype);
  const value = (name, v) => Object.defineProperty(g, name, { get: () => v, enumerable: true, configurable: true });
  value('registration', registration);
  value('serviceWorker', self_);
  value('clients', new Clients(KEY));
  g.skipWaiting = function skipWaiting() { return call({ t: 'skipWaiting' }).then(() => undefined); };
  attrs(ServiceWorkerGlobalScope.prototype, ['install', 'activate', 'fetch', 'message', 'messageerror']);

  // Whether a fetch listener was added: without one, no request waits for this worker.
  let fetchListener = false;
  const add = g.addEventListener;
  g.addEventListener = function addEventListener(type, fn, o) { if (type === 'fetch' && fn) fetchListener = true; return add.call(this === undefined ? g : this, type, fn, o); };

  // The script has not run yet: an error before the first event means it cannot.
  let failed = false, first = true;
  add.call(g, 'error', (e) => { if (first) failed = true; console.warn('service worker: ' + e.message + ' (' + e.filename + ':' + e.lineno + ')'); });

  const fire = (ev) => { wev.trust(ev); g.dispatchEvent(ev); return ev; };
  const lifecycle = (type, done) => { const ev = fire(new ExtendableEvent(type)); return settled(ev).then(done); };

  const bytes = (s) => P.bytesOf(s);
  const request = (m) => {
    const init = { method: m.method, headers: m.headers, credentials: m.credentials, mode: m.mode === 'navigate' ? 'same-origin' : m.mode };
    if (m.body !== null && m.method !== 'GET' && m.method !== 'HEAD') init.body = bytes(m.body);
    if (m.mode === 'no-cors' && !['GET', 'HEAD', 'POST'].includes(m.method)) init.mode = 'cors';
    const r = new Request(m.url, init);
    const show = (name, v) => Object.defineProperty(r, name, { get: () => v, enumerable: true, configurable: true });
    if (m.mode === 'navigate') show('mode', 'navigate');
    show('destination', m.destination);
    if (m.referrer) show('referrer', m.referrer);
    return r;
  };
  const respond = async (ev, p) => {
    const answer = (cmd) => send({ t: 'respond', ev, ...cmd });
    try {
      const r = await p;
      if (!(r instanceof Response)) throw new TypeError('respondWith() was not given a Response');
      if (r.type !== 'opaque' && r.type !== 'opaqueredirect' && r.type !== 'error' && r.bodyUsed) throw new TypeError('The Response body is already used');
      const body = r.body === null ? '' : P.latin1(new Uint8Array(await r.arrayBuffer()));
      answer({ kind: 'response', status: r.status, type: r.type, url: r.url, redirected: r.redirected, headers: [...r.headers], body });
    } catch (e) {
      console.warn('respondWith failed: ' + e);
      answer({ kind: 'error' });
    }
  };

  const on = {
    install() {
      first = false;
      send({ t: 'evaluated', ok: !failed });
      if (failed) return;
      state(self_, 'installing');
      lifecycle('install', (ok) => { send({ t: 'installed', ok, fetch: fetchListener || typeof g.onfetch === 'function' }); });
    },
    activate() {
      first = false;
      state(self_, 'activating');
      lifecycle('activate', () => send({ t: 'activated' }));
    },
    fetch(m) {
      first = false;
      let handled, failedHandled;
      const done = new Promise((ok, no) => { handled = ok; failedHandled = no; });
      done.catch(() => {});
      let ev;
      try {
        ev = new FetchEvent('fetch', { request: request(m), clientId: m.client || '', cancelable: true, handled: done });
      } catch (e) {
        return send({ t: 'respond', ev: m.ev, kind: 'fallback' });
      }
      fire(ev);
      const p = responded.get(ev);
      if (p) { handled(); respond(m.ev, p); return; }
      if (ev.defaultPrevented) { failedHandled(new TypeError('canceled')); send({ t: 'respond', ev: m.ev, kind: 'error' }); return; }
      handled();
      send({ t: 'respond', ev: m.ev, kind: 'fallback' });
    },
    message(m) {
      first = false;
      const { data, ports } = P.unpack(m);
      const s = m.source;
      const source = !s ? null : s.state !== undefined ? worker(s) : client(s);
      fire(new ExtendableMessageEvent('message', { data, ports, origin: location.origin, source }));
    },
    reg(m) {
      const r = m.reg;
      for (const k of ['installing', 'waiting', 'active']) registration['_' + k] = worker(r[k]);
      for (const k of ['installing', 'waiting', 'active']) if (r[k]) state(registration['_' + k], r[k].state);
      for (const id of m.redundant) state(workers.get(id), 'redundant');
      if (m.found) wev.fire(registration, new Event('updatefound'));
    },
    reply(m) {
      const c = calls.get(m.rid);
      if (!c) return;
      calls.delete(m.rid);
      if (m.ok) c.resolve(m.value); else c.reject(new DOMException(m.value.slice(m.value.indexOf(': ') + 2), m.value.slice(0, m.value.indexOf(':'))));
    },
    port(m) { P.deliver(m); },
  };
  Object.defineProperty(g, '__sarko_sw', { value: (_, text) => { const m = JSON.parse(text); if (on[m.t]) on[m.t](m); }, configurable: true });
})();
