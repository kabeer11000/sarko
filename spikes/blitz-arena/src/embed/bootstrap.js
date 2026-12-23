// sarko embedding bootstrap (see hooks.rs). Runs in every page's JS context right after
// prelude.js / platform.js and before any page script. Called as
// (this function)(nonce, allowed, ua, settings): `nonce` tags messages for the host on the
// console channel, `allowed` = this page may use the preload + IPC bridge (trusted view or
// local origin), `ua` = User-Agent override or null, `settings` = {confirm, prompt,
// languages} (dialog answers and navigator.languages, from the host's policy).
function (nonce, allowed, ua, settings) {
  const G = globalThis;
  // The prelude's native console sink, captured before page code can replace console.log.
  const sink = console.log;
  const stringify = JSON.stringify;
  const indirectEval = eval;
  const send = (kind, payload) => sink('\u0001' + nonce + kind + stringify(payload));
  const errText = (e) => (e && e.stack ? String(e) + '\n' + e.stack : String(e));
  const fmt = (a) => {
    if (typeof a === 'string') return a;
    if (a instanceof Error) return String(a);
    try { return stringify(a); } catch (e) { return String(a); }
  };
  // console.error is a console message; the host reports uncaught exceptions as page errors.
  console.error = (...a) => send('c', [2, a.map(fmt).join(' ')]);

  // Requests to the host that the page awaits (ipc invoke, permissions): id -> {resolve, reject}.
  const waiting = new Map();
  let nextId = 1;
  const ask = (kind, payload) => new Promise((resolve, reject) => {
    const id = nextId++;
    waiting.set(id, { resolve, reject });
    send(kind, [id, ...payload]);
  });

  // executeJavaScript: completion value of `code`, awaited if it is a promise.
  const reply = (id, v) => {
    let j;
    try { j = stringify(v); } catch (e) { j = undefined; }
    send('r', [id, true, j === undefined ? 'null' : j]);
  };
  const exec = (id, code, awaitPromise) => {
    let v;
    try { v = indirectEval(code); } catch (e) { return send('r', [id, false, errText(e)]); }
    if (awaitPromise && v && typeof v.then === 'function') v.then((x) => reply(id, x), (e) => send('r', [id, false, errText(e)]));
    else reply(id, v);
  };

  // IPC bridge (Electron ipcRenderer shape: listeners get (event, ...args)).
  const listeners = new Map();
  const ipc = {
    send(channel, ...args) { send('i', [String(channel), args]); },
    invoke(channel, ...args) { return ask('v', [String(channel), args]); },
    on(channel, fn) {
      if (!listeners.has(channel)) listeners.set(channel, []);
      listeners.get(channel).push(fn);
      return ipc;
    },
    once(channel, fn) {
      const w = (...a) => { ipc.removeListener(channel, w); fn(...a); };
      return ipc.on(channel, w);
    },
    removeListener(channel, fn) {
      const l = listeners.get(channel);
      const i = l ? l.indexOf(fn) : -1;
      if (i >= 0) l.splice(i, 1);
      return ipc;
    },
    removeAllListeners(channel) {
      if (channel === undefined) listeners.clear(); else listeners.delete(channel);
      return ipc;
    },
  };
  ipc.addListener = ipc.on;
  ipc.off = ipc.removeListener;
  // No isolated world: exposeInMainWorld assigns into the page's global (see hooks::allowed).
  const contextBridge = { exposeInMainWorld(key, api) { G[key] = api; } };
  const electron = { ipcRenderer: ipc, contextBridge, webFrame: { setZoomFactor() {}, getZoomFactor: () => 1 } };
  const require = (m) => {
    if (m === 'electron') return electron;
    throw new Error("require('" + m + "') is not available in sarko preloads");
  };
  if (allowed) Object.defineProperty(G, 'sarko', { value: Object.freeze({ ipc, electron }), enumerable: false });

  // Permission-gated APIs: the embedder decides (permission_request / permission_decision).
  const permission = (name) => ask('p', [name]);
  class Notification {
    constructor(title, opts = {}) {
      this.title = String(title);
      this.body = String(opts.body || '');
      if (Notification.permission === 'granted') send('n', [this.title, this.body, opts.icon || null, opts.tag || null]);
    }
    close() {}
    addEventListener() {}
    removeEventListener() {}
    static requestPermission(cb) {
      return permission('notifications').then((r) => {
        Notification.permission = r.granted ? 'granted' : 'denied';
        if (cb) cb(Notification.permission);
        return Notification.permission;
      });
    }
  }
  Notification.permission = 'default';
  G.Notification = Notification;
  const nav = G.navigator || (G.navigator = {});
  nav.geolocation = {
    getCurrentPosition(ok, err) {
      permission('geolocation').then((r) => {
        if (r.granted && r.data && typeof r.data.latitude === 'number') {
          if (ok) ok({ coords: { accuracy: 100, altitude: null, altitudeAccuracy: null, heading: null, speed: null, ...r.data }, timestamp: Date.now() });
        } else if (err) err({ code: r.granted ? 2 : 1, message: r.granted ? 'position unavailable' : 'permission denied' });
      });
    },
    watchPosition(ok, err) { this.getCurrentPosition(ok, err); return 1; },
    clearWatch() {},
  };
  const mediaError = (granted) => {
    const e = new Error(granted ? 'media capture is not supported' : 'Permission denied');
    e.name = granted ? 'NotSupportedError' : 'NotAllowedError';
    return e;
  };
  nav.mediaDevices = {
    getUserMedia: (c) => permission(c && c.video ? 'camera' : 'microphone').then((r) => { throw mediaError(r.granted); }),
    enumerateDevices: () => Promise.resolve([]),
  };
  nav.permissions = { query: (d) => Promise.resolve({ name: d && d.name, state: 'prompt', onchange: null, addEventListener() {}, removeEventListener() {} }) };
  if (ua) {
    try { Object.defineProperty(nav, 'userAgent', { get: () => ua, configurable: true }); } catch (e) {}
  }

  // Dialogs never block the page: the host's policy answers them (set_policy confirm /
  // prompt) and a subscribed embedder hears about them ('dialog' events).
  let cfg = settings || {};
  G.alert = (m = undefined) => { send('d', ['alert', String(m === undefined ? '' : m)]); };
  G.confirm = (m) => { send('d', ['confirm', String(m === undefined ? '' : m)]); return !!cfg.confirm; };
  G.prompt = (m, d) => { send('d', ['prompt', String(m === undefined ? '' : m)]); return cfg.prompt == null ? null : String(cfg.prompt); };
  const lang0 = nav.language, langs0 = nav.languages;
  try {
    Object.defineProperty(nav, 'languages', { get: () => (cfg.languages ? Object.freeze(cfg.languages.slice()) : langs0), configurable: true });
    Object.defineProperty(nav, 'language', { get: () => (cfg.languages ? cfg.languages[0] : lang0), configurable: true });
  } catch (e) {}

  // window.open: the embedder decides (navigation_requested); there is no window object to return.
  G.open = (url = undefined, target = undefined, features = undefined) => {
    let u = url === undefined ? 'about:blank' : String(url);
    try { u = new URL(u, location.href).href; } catch (e) {}
    send('o', [u, String(target || ''), String(features || '')]);
    return null;
  };

  // Host -> page entry point (not enumerable; harmless if the page calls it itself).
  Object.defineProperty(G, '__sarko_embed', {
    enumerable: false,
    value: (kind, a) => {
      switch (kind) {
        case 'x': return exec(a[0], a[1], a[2]);
        case 'ipc':
          for (const fn of (listeners.get(a[0]) || []).slice()) {
            try { fn({ channel: a[0], sender: null }, ...a[1]); } catch (e) { console.error(errText(e)); }
          }
          return;
        case 'settle': {
          const w = waiting.get(a[0]);
          if (!w) return;
          waiting.delete(a[0]);
          if (a[1]) w.resolve(a[2]); else w.reject(new Error(String(a[2])));
          return;
        }
        case 'require': return allowed ? require : undefined;
        case 'settings': cfg = a || {}; return;
        case 'beforeunload': {
          const ev = new BeforeUnloadEvent('beforeunload', { cancelable: true });
          G.dispatchEvent(ev);
          return ev.defaultPrevented || ev.returnValue !== '';
        }
      }
    },
  });
}
