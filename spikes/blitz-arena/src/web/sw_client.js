// navigator.serviceWorker (SARKO_SW=1, src/sw): ServiceWorkerContainer, ServiceWorker and
// ServiceWorkerRegistration of a secure document. web.js calls it with the native dispatcher.
// The engine answers through __sarko_sw.
globalThis.__sarko_sw_client = (N, OP, C) => {
  'use strict';
  const hello = isSecureContext ? N(OP.swClient, 'hello') : null;
  if (hello === null) return;
  const send = (cmd) => N(OP.swClient, JSON.stringify(cmd));
  const P = __sarkoPorts(send, C);
  const calls = new Map();
  let nextCall = 1;
  const call = (cmd) => new Promise((resolve, reject) => { const rid = nextCall++; calls.set(rid, { resolve, reject }); send({ ...cmd, rid }); });
  const domError = (s) => {
    const i = s.indexOf(': '), name = s.slice(0, i), message = s.slice(i + 2);
    return name === 'TypeError' ? new TypeError(message) : new DOMException(message, name);
  };
  const KEY = Symbol();
  const getters = (K, names) => { for (const n of names) Object.defineProperty(K.prototype, n, { get() { return this['_' + n]; }, enumerable: true, configurable: true }); };
  const handlers = (K, types) => {
    for (const type of types) {
      const fns = new WeakMap();
      Object.defineProperty(K.prototype, 'on' + type, {
        get() { const h = fns.get(this); return h ? h.fn : null; },
        set(fn) {
          let h = fns.get(this);
          if (!h) { h = { fn: null }; fns.set(this, h); this.addEventListener(type, (e) => { if (h.fn && h.fn.call(this, e) === false) e.preventDefault(); }); }
          h.fn = typeof fn === 'function' ? fn : null;
          if (type === 'message') start();
        },
        enumerable: true, configurable: true,
      });
    }
  };
  const tag = (K) => { Object.defineProperty(K.prototype, Symbol.toStringTag, { value: K.name, configurable: true }); Object.defineProperty(globalThis, K.name, { value: K, writable: true, configurable: true }); };
  const fire = (target, ev) => target.dispatchEvent(ev);

  class ServiceWorker extends EventTarget {
    constructor(key, v) { if (key !== KEY) throw new TypeError('Illegal constructor'); super(); this._id = v.id; this._scriptURL = v.url; this._state = v.state; }
    postMessage(message, options = undefined) {
      if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'ServiceWorker': 1 argument required.");
      send({ t: 'post', to: this._id, ...P.pack(message, options) });
    }
  }
  getters(ServiceWorker, ['scriptURL', 'state']);
  handlers(ServiceWorker, ['statechange', 'error']);
  const workers = new Map();
  const worker = (v) => {
    if (!v) return null;
    let w = workers.get(v.id);
    if (!w) workers.set(v.id, (w = new ServiceWorker(KEY, v)));
    return w;
  };
  const state = (w, value) => { if (w._state !== value) { w._state = value; fire(w, new Event('statechange')); } };

  class ServiceWorkerRegistration extends EventTarget {
    constructor(key, scope) { if (key !== KEY) throw new TypeError('Illegal constructor'); super(); this._scope = scope; this._installing = this._waiting = this._active = null; this._updateViaCache = 'imports'; }
    update() { return call({ t: 'update', scope: this._scope }).then(() => this); }
    unregister() { return call({ t: 'unregister', scope: this._scope }); }
  }
  getters(ServiceWorkerRegistration, ['scope', 'installing', 'waiting', 'active', 'updateViaCache']);
  handlers(ServiceWorkerRegistration, ['updatefound']);
  const registrations = new Map();
  // Bring the objects up to a snapshot, firing statechange in order.
  const apply = (snap, redundant = []) => {
    let r = registrations.get(snap.scope);
    if (!r) registrations.set(snap.scope, (r = new ServiceWorkerRegistration(KEY, snap.scope)));
    const next = ['installing', 'waiting', 'active'].map((k) => [k, worker(snap[k])]);
    for (const [k, w] of next) r['_' + k] = w;
    for (const [k, w] of next) if (w) state(w, snap[k].state);
    for (const id of redundant) { const w = workers.get(id); if (w) state(w, 'redundant'); }
    if (!snap.installing && !snap.waiting && !snap.active) registrations.delete(snap.scope);
    return r;
  };

  let controller = null, ready = null, started = false;
  const held = [];
  const start = () => {
    if (started) return;
    started = true;
    for (const m of held.splice(0)) setTimeout(() => dispatch(m), 0);
  };
  class ServiceWorkerContainer extends EventTarget {
    constructor(key) { if (key !== KEY) throw new TypeError('Illegal constructor'); super(); }
    get controller() { return controller; }
    get ready() { return ready || (ready = call({ t: 'ready' }).then((snap) => apply(snap))); }
    register(scriptURL, options = undefined) {
      if (!arguments.length) return Promise.reject(new TypeError("Failed to execute 'register': 1 argument required."));
      const o = options || {};
      let script, scope;
      try {
        script = new URL(String(scriptURL), document.baseURI).href;
        if (o.scope !== undefined) scope = new URL(String(o.scope), document.baseURI).href;
      } catch (e) { return Promise.reject(new TypeError("Failed to register a ServiceWorker: invalid URL")); }
      const type = o.type === undefined ? 'classic' : String(o.type);
      const via = o.updateViaCache === undefined ? 'imports' : String(o.updateViaCache);
      if (!['classic', 'module'].includes(type) || !['imports', 'all', 'none'].includes(via)) return Promise.reject(new TypeError('Failed to register a ServiceWorker: invalid option'));
      return call({ t: 'register', script, scope, type }).then((snap) => { const r = apply(snap); r._updateViaCache = via; return r; });
    }
    getRegistration(clientURL = '') {
      let url;
      try { url = new URL(String(clientURL), document.baseURI).href; } catch (e) { return Promise.reject(new TypeError('Invalid URL')); }
      return call({ t: 'get', url }).then((snap) => (snap ? apply(snap) : undefined));
    }
    getRegistrations() { return call({ t: 'getAll' }).then((list) => Object.freeze(list.map((s) => apply(s)))); }
    startMessages() { start(); }
  }
  handlers(ServiceWorkerContainer, ['controllerchange', 'message', 'messageerror']);
  for (const K of [ServiceWorker, ServiceWorkerRegistration, ServiceWorkerContainer]) tag(K);
  const container = new ServiceWorkerContainer(KEY);
  const info = JSON.parse(hello);
  controller = worker(info.controller);
  // Never on Object.prototype, should navigator be a plain object.
  const proto = Object.getPrototypeOf(navigator);
  Object.defineProperty(proto === Object.prototype ? navigator : proto, 'serviceWorker', { get() { return container; }, enumerable: true, configurable: true });
  // Messages wait until the document has loaded, or asks for them (startMessages, onmessage).
  if (document.readyState === 'complete') setTimeout(start, 0);
  else addEventListener('DOMContentLoaded', () => setTimeout(start, 0));

  const dispatch = (m) => {
    const { data, ports } = P.unpack(m);
    fire(container, new MessageEvent('message', { data, ports, origin: location.origin, source: worker(m.source) }));
  };
  const on = {
    reply(m) {
      const c = calls.get(m.rid);
      if (!c) return;
      calls.delete(m.rid);
      if (m.ok) c.resolve(m.value); else c.reject(domError(m.value));
    },
    reg(m) {
      const r = apply(m.reg, m.redundant);
      if (m.found) fire(r, new Event('updatefound'));
    },
    controller(m) { controller = worker(m.sw); fire(container, new Event('controllerchange')); },
    message(m) { if (started) dispatch(m); else held.push(m); },
    port(m) { P.deliver(m); },
  };
  Object.defineProperty(globalThis, '__sarko_sw', { value: (_, text) => { const m = JSON.parse(text); if (on[m.t]) on[m.t](m); }, configurable: true });
};
