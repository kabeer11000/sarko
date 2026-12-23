// iframes (src/frames/mod.rs): window relations (parent, top, frames, length, frameElement,
// name), iframe.contentWindow / contentDocument, cross-origin WindowProxy stubs and
// postMessage between the frames of a tab. Runs in every realm, the top document's included.
// N: native op dispatcher, OP: frames op numbers, C: structured clone over JSON (web/clone.js).
const W = globalThis;
const me = JSON.parse(N(OP.info)); // id, parent, origin, sandbox: fixed for this document
const views = new Map(); // frame id -> { target, view } as this realm sees that window
// Every window object (global or stub) carries its frame id, so a window handed over from
// another realm maps to this realm's view of it (window identity across realms).
Object.defineProperty(W, '__sarko_frame_id', { value: me.id });
const asView = (v) => {
  const fid = v !== null && typeof v === 'object' ? v.__sarko_frame_id : undefined;
  return typeof fid === 'number' ? view(fid) : v;
};
const WINDOW_KEYS = new Set(['parent', 'top', 'opener', 'window', 'self', 'frames']);

const securityError = (what) => new DOMException('Blocked a frame with origin "' + me.origin + '" from accessing a cross-origin frame (' + what + ').', 'SecurityError');

// postMessage(message, targetOrigin, transfer) / postMessage(message, { targetOrigin, transfer }).
// The message argument is required (WebIDL): postMessage() throws, it does not post undefined.
const needArg = (n) => { if (n < 1) throw new TypeError("Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present."); };
function post(id, data, opts, transfer) {
  const dict = opts !== null && typeof opts === 'object';
  const target = dict ? opts.targetOrigin || '/' : opts === undefined ? '/' : String(opts);
  const s = C.ser(data);
  ship(dict ? opts.transfer : transfer, (ids) => N(OP.post, id, s, target, ids));
}

// MessagePorts whose peer lives in another realm: both ends send through the engine by port id
// (frames/mod.rs Port). `held`: id -> this realm's port object for that end.
// ponytail: held ports are never released; a GC-aware table if a page churns channels.
const held = new Map();
function remote(port, id) {
  const p = port.__p;
  p.other = null;
  p.id = id;
  p.send = (data, transfer) => { const s = C.ser(data); ship(transfer, (ids) => N(OP.portPost, id, s, ids, 0)); };
  held.set(id, port);
  return port;
}
// Transfer the MessagePorts of `transfer` out of this realm: `send(ids)` posts the message that
// carries them; each moved port is detached here and the messages already queued on it follow it.
// A port entangled within this realm gets an engine id pair first; its peer stays here and now
// sends through the engine.
function ship(transfer, send) {
  const list = Array.isArray(transfer) ? transfer.filter((x) => x instanceof MessagePort) : [];
  if (new Set(list).size !== list.length) throw new DOMException('Duplicate MessagePort in the transfer list.', 'DataCloneError');
  const moved = list.map((port) => {
    const p = port.__p;
    if (p.closed) throw new DOMException('A MessagePort could not be cloned because it was detached or closed.', 'DataCloneError');
    let id = p.id;
    if (id === undefined) {
      const pair = N(OP.portPair);
      if (p.other) remote(p.other, pair[0]);
      id = pair[1];
    } else held.delete(id);
    const queued = p.queue.splice(0);
    p.closed = true;
    p.send = null;
    p.other = null;
    return [id, queued];
  });
  send(moved.map((m) => m[0]).join(','));
  for (const [id, queued] of moved) {
    for (const ev of queued) ship(ev.ports.slice(), (ids) => N(OP.portPost, id, C.ser(ev.data), ids, 1));
  }
}

// The window of frame `id` as this realm sees it: itself, a same-origin frame's global behind a
// proxy made here (so postMessage records this realm as the sender), or a cross-origin stub.
// Cached per id so identity holds (e.source === iframe.contentWindow); renewed when the frame
// navigated to another document.
function view(id) {
  if (id === null || id === undefined || id < 0) return null;
  if (id === me.id) return W;
  const g = N(OP.window, id);
  if (g === null || g === undefined) return null;
  const c = views.get(id);
  if (c && c.target === g) return c.view;
  const v = g === 0 ? stub(id) : same(id, g);
  views.set(id, { target: g, view: v });
  return v;
}

function same(id, g) {
  const send = (...a) => { needArg(a.length); return post(id, ...a); };
  const p = new Proxy(g, {
    get(t, k) {
      if (k === 'postMessage') return send;
      const v = Reflect.get(t, k);
      if (v === t) return p; // window.window / self / frames stay the proxy
      // Windows (relations, named child frames) as this realm sees them.
      return WINDOW_KEYS.has(k) || (v !== null && typeof v === 'object' && typeof v.__sarko_frame_id === 'number') ? asView(v) : v;
    },
    set: (t, k, v) => Reflect.set(t, k, v),
  });
  return p;
}

function stub(id) {
  const nav = (u, replace) => { N(OP.navigate, id, String(u), replace ? 1 : 0); };
  const loc = Object.create(null);
  Object.defineProperty(loc, 'href', { get() { throw securityError('location.href'); }, set: (u) => nav(u, false) });
  loc.replace = (u) => nav(u, true);
  loc.assign = (u) => nav(u, false);
  const s = Object.create(null);
  let p;
  Object.defineProperties(s, {
    __sarko_frame_id: { value: id },
    postMessage: { value: (...a) => { needArg(a.length); return post(id, ...a); } },
    window: { get: () => p }, self: { get: () => p }, frames: { get: () => p },
    location: { get: () => loc, set: (u) => nav(u, false) },
    parent: { get: () => view(N(OP.rel, id, 0)) || p },
    top: { get: () => view(N(OP.rel, id, 1)) || p },
    opener: { value: null },
    closed: { get: () => !N(OP.exists, id) },
    length: { get: () => N(OP.children, id).length },
    focus: { value() {} }, blur: { value() {} }, close: { value() {} },
  });
  p = new Proxy(s, {
    get(t, k) {
      if (typeof k === 'string' && /^\d+$/.test(k)) return view(N(OP.children, id)[+k]) || undefined;
      if (k in t) return t[k];
      if (typeof k === 'symbol' || k === 'then') return undefined; // promise resolution, inspection
      const c = k ? N(OP.byName, k, id) : -1; // child frames by name stay reachable (HTML 7.2.3.3)
      if (c >= 0) return view(c);
      throw securityError(k);
    },
    set(t, k, v) {
      if (k === 'location') { nav(v, false); return true; }
      throw securityError(String(k));
    },
    has: (t, k) => k in t,
  });
  return p;
}

const def = (o, k, d) => Object.defineProperty(o, k, Object.assign({ configurable: true, enumerable: true }, d));
def(W, 'parent', { get: () => (me.parent < 0 ? W : view(me.parent)) });
def(W, 'top', { get: () => (me.id === 0 ? W : view(0)) });
def(W, 'frames', { get: () => W }); // window.frames === window, as in browsers
def(W, 'length', { get: () => N(OP.children, me.id).length });
// window[i] / frames[i] (the child frames, HTML 7.2.2.2) and named access (HTML 7.2.2.3): a
// child frame's name resolves on the window ahead of element ids and names (webstd/dom.js's
// proxy, one step down the chain), but after real properties. Both live on this proxy in the
// prototype chain, so the global itself carries no index properties.
// ponytail: window[i] is not an own property of the global (getOwnPropertyDescriptor(window, '0')
// is undefined); a WindowProxy-level indexed getter would need an exotic global object.
{
  const { get: rget, has: rhas } = Reflect; // the page may replace Reflect's methods
  const WP = Object.getPrototypeOf(W), below = Object.getPrototypeOf(WP), real = W.EventTarget.prototype;
  const INDEX = /^(0|[1-9]\d*)$/;
  const child = (k) => (typeof k === 'string' && k !== '' && !(k in real) ? N(OP.byName, k, me.id) : -1);
  const nth = (k) => N(OP.children, me.id)[+k];
  Object.setPrototypeOf(WP, new Proxy(below, {
    get(t, k, r) {
      if (typeof k === 'string' && INDEX.test(k)) { const v = view(nth(k)); return v || rget(t, k, r); }
      const id = child(k); return id >= 0 ? view(id) : rget(t, k, r);
    },
    has(t, k) { return (typeof k === 'string' && INDEX.test(k) && nth(k) !== undefined) || child(k) >= 0 || rhas(t, k); },
  }));
}
def(W, 'name', { get: () => JSON.parse(N(OP.info)).name, set: (v) => { N(OP.setName, String(v)); } });
def(W, 'frameElement', {
  get() {
    const node = N(OP.frameElement);
    if (node < 0) return null;
    // The iframe element belongs to the parent document: wrapped by the parent's realm.
    const pw = view(me.parent);
    return pw && pw.__sarko_wrap ? pw.__sarko_wrap(node) : null;
  },
});
// window.postMessage to itself stays webstd's local task (setImmediate polyfills post to
// themselves constantly); only posts to other frames go through the engine.

// A message posted to this document (frames/mod.rs deliver): "origin\ndata".
// "origin\nport\nport ids\ndata": port 0 = to this window, else to the port end with that id.
W.__sarko_frames_msg = (from, s) => {
  const i = s.indexOf('\n'), j = s.indexOf('\n', i + 1), k = s.indexOf('\n', j + 1);
  const port = +s.slice(i + 1, j), ids = s.slice(j + 1, k), raw = s.slice(k + 1);
  const target = port ? held.get(port) : W;
  // The end moved on to another realm while this message was queued: forward it there.
  if (!target) { N(OP.portPost, port, raw, ids, 2); return; }
  let data;
  try { data = C.de(raw); } catch (e) { data = null; }
  const ports = ids ? ids.split(',').map((x) => remote(new MessagePort(), +x)) : [];
  if (port) { target._enqueue(new MessageEvent('message', { data, ports })); return; }
  const ev = new MessageEvent('message', { data, origin: s.slice(0, i), source: view(from), ports });
  ev.isTrusted = true;
  W.dispatchEvent(ev);
};

// iframe.contentWindow / contentDocument (an about:blank document is made for an iframe that
// has none yet, as browsers do on insertion).
const IF = W.HTMLIFrameElement && W.HTMLIFrameElement.prototype;
if (IF) {
  const frameId = (el) => (el.isConnected ? N(OP.frameOf, el.__sarko_id) : -1);
  def(IF, 'contentWindow', { enumerable: false, get() { return view(frameId(this)); } });
  def(IF, 'contentDocument', {
    enumerable: false,
    get() {
      const id = frameId(this);
      if (id < 0 || N(OP.window, id) === 0) return null; // cross-origin
      const w = view(id);
      return w ? w.document : null;
    },
  });
}
