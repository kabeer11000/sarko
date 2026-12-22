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

function post(id, data, opts) {
  const target = typeof opts === 'string' ? opts : (opts && opts.targetOrigin) || '/';
  N(OP.post, id, C.ser(data), String(target));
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
  const send = (d, t) => post(id, d, t);
  const p = new Proxy(g, {
    get(t, k) {
      if (k === 'postMessage') return send;
      const v = Reflect.get(t, k);
      if (v === t) return p; // window.window / self / frames stay the proxy
      return WINDOW_KEYS.has(k) ? asView(v) : v;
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
    postMessage: { value: (d, t) => post(id, d, t) },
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
// window[i] / frames[i]: the child frames. Non-enumerable index getters on the global.
// ponytail: indices 0..31; a page with more direct child frames needs a larger table.
for (let i = 0; i < 32; i++) def(W, String(i), { enumerable: false, get: () => view(N(OP.children, me.id)[i]) || undefined });
def(W, 'length', { get: () => N(OP.children, me.id).length });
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
W.__sarko_frames_msg = (from, s) => {
  const i = s.indexOf('\n');
  let data;
  try { data = C.de(s.slice(i + 1)); } catch (e) { data = null; }
  const ev = new MessageEvent('message', { data, origin: s.slice(0, i), source: view(from) });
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
