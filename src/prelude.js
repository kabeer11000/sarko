// DOM and window APIs over the native dispatcher __n(op, ...args).
// Everything here lives in the JS heap, which lives in the tab arena: listeners, timers
// callbacks and wrapper caches all survive hibernation without any serialization.
(function () {
  const N = globalThis.__n;
  delete globalThis.__n;
  // DOM binding natives (src/bindings/sm.rs): reflect(id, proto) makes the reflector of node
  // id (a native DOM object, Ion-callable members), cached(id) returns it if it exists.
  const B = globalThis.__sarko_b;
  delete globalThis.__sarko_b;
  // WebIDL required arguments, checked inline by the hottest operations below (one compare);
  // conform-last.js puts a checking wrapper in front of the other boot-script operations and
  // leaves the functions registered here alone.
  const argChecked = new WeakSet();
  const argErr = (got, n, op, iface) => { throw new TypeError("Failed to execute '" + op + "' on '" + iface + "': " + n + ' argument' + (n > 1 ? 's' : '') + ' required, but only ' + got + ' present.'); };
  Object.defineProperty(globalThis, '__sarko_argchecked', { value: argChecked, configurable: true });
  const OP = {
    log: 1, byId: 2, qsa: 3, tag: 4, getAttr: 5, setAttr: 6, removeAttr: 7, text: 8, setText: 9,
    setHTML: 10, parent: 11, children: 12, childNodes: 13, create: 14, createText: 15, insert: 16,
    remove: 17, setTimer: 19, clearTimer: 20, nodeType: 21, docNode: 22, title: 23, setTitle: 24,
    location: 25, navigate: 26, setStyle: 27, getStyle: 28, getHTML: 29, defined: 30, matches: 31, viewport: 32,
    attrNames: 34, rect: 35, wantFrame: 60, imageState: 61, svgGeometry: 62, ns: 63, pointerCapture: 64, fromPoint: 65, scroll: 66, geom: 52, computed: 53, urlParse: 54, urlSet: 55, random: 56, digest: 57, observe: 58,
    now: 820, intersect: 821, boxSizes: 822, // observers stream (webstd/observe.rs)
  };

  const listeners = new Map(); // node id or 'window' -> Map(type -> [listener record])
  // Objects (EventTarget instances) keep their own map, so they can be collected.
  const lmap = (key, make) => {
    if (typeof key !== 'object') { let m = listeners.get(key); if (!m && make) listeners.set(key, (m = new Map())); return m; }
    if (!Object.prototype.hasOwnProperty.call(key, '__ls')) { if (!make) return undefined; Object.defineProperty(key, '__ls', { value: new Map() }); }
    return key.__ls;
  };
  const timers = new Map();

  // Hooks an engine-specific layer (platform.js) may set: make(id, nodeType) builds the
  // reflector for a new id (with B.reflect), path(id) gives the event path.
  const D = { make: null, path: null };
  // The reflector of node id; natives call it (B.setMake) for nodes JS has not seen yet.
  function wrap(id) {
    if (id === undefined || id === null || id < 0) return null;
    const o = B.cached(id);
    if (o) return o;
    const t = N(OP.nodeType, id);
    if (D.make && t !== 9) return D.make(id, t);
    return B.reflect(id, (t === 1 ? Element : t === 3 ? Text : Node).prototype);
  }
  B.setMake(wrap);
  // Node ids are per document: a node of another frame's document (another realm) never
  // reaches an op, where its id would name an unrelated node of this document.
  const idOf = (n) => (n && n.__sarko_id !== undefined && n instanceof Node ? n.__sarko_id : -1);
  // https://dom.spec.whatwg.org/#concept-node-adopt for a node of another frame's document:
  // rebuilt here and removed there (blitz documents cannot share nodes).
  // ponytail: a copy, so identity, listeners and expandos stay behind; upgrade path: a native
  // cross-document adopt over both frames' documents (frames/mod.rs).
  const copyIn = (c) => {
    let n;
    switch (c.nodeType) {
      case 1:
        n = document.createElementNS(c.namespaceURI, c.prefix ? c.prefix + ':' + c.localName : c.localName);
        for (const a of c.getAttributeNames()) n.setAttribute(a, c.getAttribute(a));
        break;
      case 3: return document.createTextNode(c.data);
      case 8: return document.createComment(c.data);
      case 10: return document.implementation.createDocumentType(c.name, c.publicId, c.systemId);
      case 11: n = document.createDocumentFragment(); break;
      default: throw new DOMException('The node cannot be adopted.', 'NotSupportedError');
    }
    for (let k = c.firstChild; k; k = k.nextSibling) n.appendChild(copyIn(k));
    return n;
  };
  const adopt = (c) => {
    if (!c || c.__sarko_id === undefined || c instanceof Node) return c;
    const n = copyIn(c);
    if (c.parentNode) c.parentNode.removeChild(c);
    return n;
  };
  Object.defineProperty(globalThis, '__sarko_adopt', { value: adopt, configurable: true });
  const kebab = (p) => p.replace(/[A-Z]/g, (c) => '-' + c.toLowerCase());

  // Listener records per target key (node id, 'window', or any EventTarget object):
  // {fn, capture, once, passive}. Phases follow the DOM spec: capture (window down to the
  // target's parent), target (capture listeners, then the rest), bubble.
  function flags(o) { return typeof o === 'boolean' || o == null ? { capture: !!o } : { capture: !!o.capture, once: !!o.once, passive: o.passive === undefined ? undefined : !!o.passive, signal: o.signal }; }
  const SCROLL_EVENTS = new Set(['touchstart', 'touchmove', 'wheel', 'mousewheel']);
  // A listener that may cancel wheel scrolling was added (never cleared): the browser then
  // scrolls this page on the page's thread only (spikes/blitz-arena/src/offthread.rs).
  let wheelBlocking = false;
  Object.defineProperty(globalThis, '__sarko_wheel_blocking', { value: () => wheelBlocking });
  function addListener(key, type, fn, opts) {
    // Options are read even for a null listener (the usual passive-support detection).
    const f = flags(opts);
    if (typeof fn !== 'function' && !(fn && typeof fn === 'object')) return;
    if (f.signal && f.signal.aborted) return;
    const m = lmap(key, true);
    let l = m.get(type);
    if (!l) m.set(type, (l = []));
    if (l.some((x) => x.fn === fn && x.capture === f.capture)) return;
    // DOM "default passive value": scroll-blocking events on the window, document, <html> and
    // <body> are passive unless the listener says otherwise.
    const passive = f.passive ?? (SCROLL_EVENTS.has(type) && (key === 'window' || key === 0 || (typeof key === 'number' && (key === document.documentElement?.__sarko_id || key === document.body?.__sarko_id))));
    if (!passive && (type === 'wheel' || type === 'mousewheel')) wheelBlocking = true;
    l.push({ fn, capture: f.capture, once: !!f.once, passive, removed: false });
    if (f.signal) f.signal.addEventListener('abort', () => removeListener(key, type, fn, f.capture));
  }
  function removeListener(key, type, fn, opts) {
    const capture = flags(opts).capture;
    const l = lmap(key)?.get(type);
    if (!l) return;
    const i = l.findIndex((x) => x.fn === fn && x.capture === capture);
    if (i >= 0) { l[i].removed = true; l.splice(i, 1); }
  }
  // Uncaught listener exceptions go to reportError (platform.js, so window.onerror sees them).
  const report = (e) => (globalThis.reportError ? globalThis.reportError(e) : console.error(String(e) + (e && e.stack ? '\n' + e.stack : '')));
  // DOM dispatchEvent(): an event in flight, or from createEvent() without init*Event.
  const checkDispatch = (ev) => { if (ev.__dispatching || ev.__uninit) throw new DOMException('The event is already being dispatched or is not initialized.', 'InvalidStateError'); };
  // An event handler's return value: false cancels; window.onerror gets the error's parts and
  // cancels with true.
  function runHandler(target, ev, h) {
    if (typeof h !== 'function') return;
    const winErr = ev.type === 'error' && target === window && ev.message !== undefined;
    const r = winErr ? h.call(target, ev.message, ev.filename, ev.lineno, ev.colno, ev.error) : h.call(target, ev);
    // onbeforeunload returns a DOMString?: any non-null value cancels, and only a real
    // BeforeUnloadEvent.
    if (ev.type === 'beforeunload' && target === window) {
      if (r != null && ev instanceof BeforeUnloadEvent) {
        ev.preventDefault();
        if (ev.returnValue === '') ev.returnValue = String(r);
      }
      return;
    }
    if (winErr ? r === true : r === false) ev.preventDefault();
  }
  // https://html.spec.whatwg.org/multipage/webappapis.html#event-handler-attributes: an event
  // handler IDL attribute adds one listener when first set to non-null and removes it on null,
  // so the handler runs in registration order among the listeners and keeps its place when
  // it changes. webstd/dom.js defines them for window, document and elements.
  const HANDLER = Symbol('event handler');
  // The legacy handler attributes whose event type is not the attribute's name in lower case.
  const WEBKIT_TYPE = { __proto__: null, webkitanimationstart: 'webkitAnimationStart', webkitanimationiteration: 'webkitAnimationIteration', webkitanimationend: 'webkitAnimationEnd', webkittransitionend: 'webkitTransitionEnd' };
  const WEBKIT_NAME = { __proto__: null };
  for (const n in WEBKIT_TYPE) WEBKIT_NAME[WEBKIT_TYPE[n]] = n;
  // Handlers per target, off the object: a property lookup on the target walked the prototype
  // chain on every read of an unset handler, and for window that ends in the named-access
  // proxy (webstd/dom.js), a document query per read.
  const handlerMaps = new WeakMap();
  // The handler of an `on<type>` content attribute as the IDL attribute returns it; the same
  // function until the attribute changes.
  const attrHandlers = new WeakMap();
  function attrHandler(el, key) {
    // An inert document's handlers (op 50) are not compiled.
    const code = typeof el.__sarko_id === 'number' && el.nodeType === 1 && !N(50, el.__sarko_id) ? N(OP.getAttr, el.__sarko_id, key) : null;
    if (typeof code !== 'string') return null;
    let m = attrHandlers.get(el);
    if (!m) attrHandlers.set(el, (m = new Map()));
    let r = m.get(key);
    if (!r || r.code !== code) {
      let fn = null;
      try { fn = new Function('event', code); Object.defineProperty(fn, 'name', { value: key }); } catch (e) { report(e); }
      m.set(key, (r = { code, fn }));
    }
    return r.fn;
  }
  // attrOf: the element whose content attribute was set after the IDL attribute (dropHandler).
  const handlerOf = (r, key) => r.attrOf ? attrHandler(r.attrOf, key) : r.value;
  function defineHandlers(o, names) {
    for (const h of names) {
      const key = 'on' + h;
      // Computed accessor keys name the functions "get onclick" / "set onclick" (WebIDL).
      const acc = Object.getOwnPropertyDescriptor({
        get [key]() { const m = handlerMaps.get(this); const r = m && m.get(h); return r ? handlerOf(r, key) : this !== window && N(922) ? attrHandler(this, key) : null; },
        set [key](v) {
          v = typeof v === 'function' || (v !== null && typeof v === 'object') ? v : null;
          let m = handlerMaps.get(this);
          if (!m) handlerMaps.set(this, (m = new Map()));
          let r = m.get(h);
          if (!r) m.set(h, (r = { value: null, attrOf: null, fn: null }));
          r.value = v;
          r.attrOf = null;
          if (v && !r.fn) {
            r.fn = function (ev) { runHandler(this, ev, handlerOf(r, key)); };
            r.fn[HANDLER] = true;
            this.addEventListener(WEBKIT_TYPE[h] || h, r.fn);
          } else if (!v && r.fn) {
            this.removeEventListener(WEBKIT_TYPE[h] || h, r.fn);
            r.fn = null;
          }
        },
      }, key);
      Object.defineProperty(o, key, { get: acc.get, set: acc.set, enumerable: true, configurable: true });
    }
  }
  // An `on<type>` content attribute of `el` is being set (`set`) or removed: the handler is the
  // attribute's from now on, whatever the IDL attribute was set to; an active one keeps its
  // place among the listeners. Removing an attribute that is not there changes nothing. (bindings/hooks.rs `needs`
  // sends every such change through platform.js's attribute hooks, which call this.)
  function dropHandler(el, name, set) {
    if (!set && typeof N(OP.getAttr, el.__sarko_id, String(name).toLowerCase()) !== 'string') return;
    const h = String(name).slice(2).toLowerCase();
    // The body's handlers for window events are the window's: a body (or frameset) element of
    // this document sets them even while detached.
    const forwards = BODY_FWD.has(h) && (el.localName === 'body' || el.localName === 'frameset') && el.ownerDocument === document;
    if (forwards && set) {
      window['on' + h] = window['on' + h] || (() => {});
      const r = handlerMaps.get(window)?.get(h);
      if (r) r.attrOf = el;
    }
    for (const t of forwards ? [el, window] : [el]) {
      const m = handlerMaps.get(t), r = m && m.get(h);
      if (!r) continue;
      if (set && r.fn) { r.attrOf = el; continue; }
      if (r.fn) t.removeEventListener(h, r.fn);
      m.delete(h);
    }
  }
  Object.defineProperty(globalThis, '__sarko_handlers', { value: defineHandlers, configurable: true });
  // Whether node `id` has any listener (js_sm collect_garbage: a detached image that does
  // keeps its tree until it can no longer be heard).
  Object.defineProperty(globalThis, '__sarko_listens', { value: (id) => (Array.from(listeners.get(id)?.values() ?? []).some((l) => l.length > 0) ? 1 : 0), configurable: true });
  // phase: 1 capture, 2 at target, 3 bubble.
  const BODY_FWD = new Set(['afterprint', 'beforeprint', 'beforeunload', 'blur', 'error', 'focus', 'hashchange', 'languagechange', 'load', 'message', 'messageerror', 'offline', 'online', 'pagehide', 'pageshow', 'popstate', 'rejectionhandled', 'resize', 'scroll', 'storage', 'unhandledrejection', 'unload']);
  // part: which listeners (1 capture only, 3 non-capture only; default by phase). A host
  // reached from its shadow tree is AT_TARGET in both the capture and bubble passes.
  // https://html.spec.whatwg.org/multipage/nav-history-apis.html#dom-window-event
  let windowEvent;
  try { Object.defineProperty(globalThis, 'event', { get: () => windowEvent, set(v) { Object.defineProperty(globalThis, 'event', { value: v, writable: true, configurable: true, enumerable: false }); }, configurable: true, enumerable: false }); } catch (e) {}
  // inline: whether the document has any on* content attribute (op 922, read once per
  // dispatch); without one no node of the path needs its handler attribute looked up.
  // DOM "inner invoke": a trusted event no listener here took goes to listeners of its legacy
  // name (mousewheel: Chromium's, which Google's Closure Library listens for).
  const LEGACY = { __proto__: null, wheel: 'mousewheel', animationstart: 'webkitAnimationStart', animationiteration: 'webkitAnimationIteration', animationend: 'webkitAnimationEnd', transitionend: 'webkitTransitionEnd' };
  function invoke(key, target, ev, phase, part, inline = true) {
    phase = phase || 2;
    const which = part || phase;
    ev.currentTarget = target;
    ev.eventPhase = phase;
    const types = lmap(key), type = ev.type;
    let l = types?.get(type);
    if (types && !(l && l.length) && ev.isTrusted && LEGACY[type] && types.get(LEGACY[type])) l = types.get((ev.type = LEGACY[type]));
    if (l) {
      const run = (rec) => {
        if (rec.removed) return;
        if (rec.once) removeListener(key, ev.type, rec.fn, rec.capture);
        ev.__passive = rec.passive;
        const outer = windowEvent; // HTML: window.event is the event being handled
        windowEvent = ev;
        try {
          const fn = rec.fn;
          if (typeof fn === 'function') fn.call(target, ev);
          else {
            const handle = fn.handleEvent; // one Get per dispatch; not callable is reported
            if (typeof handle !== 'function') throw new TypeError("Failed to handle event: 'handleEvent' is not a function.");
            handle.call(fn, ev);
          }
        } catch (e) { report(e); }
        windowEvent = outer;
        ev.__passive = false;
      };
      const all = l.slice();
      if (which !== 3) for (const rec of all) { if (ev.__stopNow) break; if (rec.capture) run(rec); }
      // At the target, stopPropagation in a capture listener also cancels the bubble ones.
      if (which !== 1 && !(which === 2 && ev.__stop)) for (const rec of all) { if (ev.__stopNow) break; if (!rec.capture) run(rec); }
      ev.type = type;
    }
    if (which === 1 || ev.__stopNow || (which === 2 && ev.__stop)) return;
    // Targets without handler accessors (plain on<type> properties): after the listeners.
    // Not for nodes (numeric keys): their event handlers are the accessors on Element and
    // Document prototypes (webstd/dom.js), which run as listeners, and an expando
    // `el.on<custom>` is no event handler (HTML). The missed property lookup at every node of
    // the path was half of a dispatch of a custom event type.
    const prop = target && typeof key !== 'number' ? target['on' + ev.type] : undefined;
    if (typeof prop === 'function') {
      if (!(l && l.some((x) => x.fn[HANDLER]))) try { runHandler(target, ev, prop); } catch (e) { report(e); }
    } else if ((typeof key === 'number' && inline) || (key === 'window' && BODY_FWD.has(ev.type) && document.body)) {
      // HTML: <body onload=...> (and the other window-reflecting body handlers) target the window.
      // The IDL attribute, once set, replaces the content attribute's handler.
      const set = handlerMaps.get(target);
      const name = WEBKIT_NAME[ev.type] || ev.type;
      const code = typeof key === 'number' && set && set.has(name) ? null : N(930, typeof key === 'number' ? key : document.body.__sarko_id, 0, '', 'on' + name); // (no namespace: an on* attribute of one is not a handler)
      if (code) {
        try { if (new Function('event', code).call(target, ev) === false) ev.preventDefault(); }
        catch (e) { report(e); }
      }
    }
  }

  const perfStart = Date.now();
  class Event {
    constructor(type, init = undefined) {
      if (arguments.length < 1) throw new TypeError("Failed to construct '" + new.target.name + "': 1 argument required, but only 0 present.");
      if (arguments.length === 0) throw new TypeError("Failed to construct 'Event': 1 argument required, but only 0 present.");
      this.type = String(type);
      this.bubbles = !!(init && init.bubbles);
      this.cancelable = !!(init && init.cancelable);
      this.composed = !!(init && init.composed);
      this.defaultPrevented = false;
      this.target = null;
      this.currentTarget = null;
      this.eventPhase = 0;
      this.isTrusted = false;
      this.timeStamp = globalThis.performance.now();
    }
    // Dispatch state, invisible to pages (private fields; the accessors on the prototype are
    // not enumerable). Defining seven own properties per event cost more than the dispatch.
    // `#x in this` keeps objects made with Object.create(Event.prototype) from throwing.
    #stop = false; #stopNow = false; #passive = false; #path = null; #pflags = null; #origin = null; #dispatching = false;
    get __stop() { return #stop in this && this.#stop; }
    set __stop(v) { if (#stop in this) this.#stop = v; }
    get __stopNow() { return #stopNow in this && this.#stopNow; }
    set __stopNow(v) { if (#stopNow in this) this.#stopNow = v; }
    get __passive() { return #passive in this && this.#passive; }
    set __passive(v) { if (#passive in this) this.#passive = v; }
    get __path() { return #path in this ? this.#path : null; }
    set __path(v) { if (#path in this) this.#path = v; }
    get __pflags() { return #pflags in this ? this.#pflags : null; }
    set __pflags(v) { if (#pflags in this) this.#pflags = v; }
    get __origin() { return #origin in this ? this.#origin : null; }
    set __origin(v) { if (#origin in this) this.#origin = v; }
    get __dispatching() { return #dispatching in this && this.#dispatching; }
    set __dispatching(v) { if (#dispatching in this) this.#dispatching = v; }
    preventDefault() { if (this.cancelable && !this.__passive) this.defaultPrevented = true; }
    stopPropagation() { this.__stop = true; }
    stopImmediatePropagation() { this.__stop = true; this.__stopNow = true; }
    get returnValue() { return !this.defaultPrevented; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get cancelBubble() { return this.__stop; }
    set cancelBubble(v) { if (v) this.__stop = true; }
    get srcElement() { return this.target; }
    composedPath() { return this.__path && this.__dispatching ? this.__path.slice() : []; }
  }
  for (const o of [Event, Event.prototype]) Object.assign(o, { NONE: 0, CAPTURING_PHASE: 1, AT_TARGET: 2, BUBBLING_PHASE: 3 });
  class CustomEvent extends Event {
    constructor(type, init = undefined) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'CustomEvent': 1 argument required, but only 0 present.");
      super(type, init); this.detail = init && init.detail !== undefined ? init.detail : null;
    }
  }
  argChecked.add(Event); argChecked.add(CustomEvent); // constructors that check inline

  // Dispatch to a node: path = target and its (composed) ancestors, then window when the
  // path reaches the document.
  // Retargeting writes through UI events' readonly accessors (webstd/events.js).
  const setRelated = (ev, v) => { const f = ev[Symbol.for('sarko.ev')]; if (f && 'relatedTarget' in f) f.relatedTarget = v; else ev.relatedTarget = v; };
  function dispatch(target, ev) {
    checkDispatch(ev);
    ev.__dispatching = true;
    ev.target = target;
    let path = [];
    // Without shadow roots B.path gives the reflectors of the node and its ancestors in one
    // call. D.path (webstd/shadow.js): { ids, targets, flags, after } when shadow roots exist
    // (retargeting, composed), else the ancestor ids.
    let sp = null, objs = idOf(target) >= 0 ? B.path(idOf(target)) : null, keys;
    if (objs) {
      keys = new Array(objs.length);
      for (let i = 0; i < objs.length; i++) path[i] = keys[i] = objs[i].__sarko_id;
    } else {
      if (D.path) { path = D.path(idOf(target), ev); if (!Array.isArray(path)) { sp = path; path = sp.ids; } }
      else for (let id = idOf(target); id >= 0; id = N(OP.parent, id)) path.push(id);
      keys = path.slice();
      objs = path.map(wrap);
    }
    const tgts = sp && sp.targets.map(wrap);
    // DOM "get the parent" of a Document is its Window, except for load events: an element's
    // load (img, script, link, iframe) never reaches window listeners, not even capturing ones.
    // https://dom.spec.whatwg.org/#ref-for-get-the-parent%E2%91%A0 (Document, last step)
    if (path.length && path[path.length - 1] === 0 && ev.type !== 'load') { keys.push('window'); objs.push(window); if (sp) { tgts.push(tgts[tgts.length - 1]); sp.flags.push(0); if (sp.rels) sp.rels.push(sp.rels[sp.rels.length - 1]); } }
    ev.__path = objs;
    ev.__pflags = sp && sp.flags;
    // The target before retargeting: default actions (activation behavior, forms.js) act on it.
    ev.__origin = target;
    const at = (i) => { if (tgts) { ev.target = tgts[i]; if (sp.rels) setRelated(ev, sp.rels[i]); } };
    const own = (i) => sp && i > 0 && sp.flags[i] & 8;
    try {
      const inline = N(922);
      // A node without listeners (and no inline handler attributes in the document) has
      // nothing to run in any phase: skip it (most of a deep path in delegating frameworks).
      const live = (i) => typeof keys[i] !== 'number' || inline || listeners.has(keys[i]);
      for (let i = keys.length - 1; i > 0 && !ev.__stop; i--) { if (!live(i)) continue; at(i); invoke(keys[i], objs[i], ev, own(i) ? 2 : 1, 1); }
      if (!ev.__stop && keys.length && live(0)) { at(0); invoke(keys[0], objs[0], ev, 2, undefined, inline); }
      for (let i = 1; i < keys.length && !ev.__stop; i++) { if (!ev.bubbles && !own(i)) continue; if (!live(i)) continue; at(i); invoke(keys[i], objs[i], ev, own(i) ? 2 : 3, 3, inline); }
    } finally {
      ev.__dispatching = false;
      ev.__stop = ev.__stopNow = false;
      ev.eventPhase = 0;
      ev.currentTarget = null;
      if (sp) { ev.target = sp.after; if (sp.rels) setRelated(ev, sp.afterRel); }
    }
    return !ev.defaultPrevented;
  }
  // Dispatch to a target outside the tree (window, XHR, AbortSignal, MessagePort, ...).
  function dispatchFlat(key, target, ev) {
    checkDispatch(ev);
    ev.__dispatching = true;
    ev.target = target;
    ev.__path = [target];
    try { if (!ev.__stop) invoke(key, target, ev, 2); }
    finally { ev.__dispatching = ev.__stop = ev.__stopNow = false; ev.eventPhase = 0; ev.currentTarget = null; }
    return !ev.defaultPrevented;
  }

  // Node and Element members listed in webidl/dom.webidl are native (src/bindings), installed
  // over these classes by B.install() below (textContent, appendChild, insertBefore,
  // removeChild, id, className, get/set/removeAttribute, ...).
  class Node {
    constructor() { throw new TypeError('Illegal constructor'); }
    get nodeValue() { return this.nodeType === 3 ? this.textContent : null; }
    set nodeValue(v) { if (this.nodeType === 3) this.textContent = v; }
    get data() { return this.textContent; }
    set data(v) { this.textContent = v; }
    get isConnected() { let n = this.__sarko_id; while (n > 0) n = N(OP.parent, n); return n === 0; }
    get ownerDocument() { return document; }
    replaceChild(n, o) { this.insertBefore(n, o); this.removeChild(o); return o; }
    remove() { const p = N(OP.parent, this.__sarko_id); if (p >= 0) N(OP.remove, p, this.__sarko_id); }
    cloneNode(deep) {
      if (this.nodeType === 3) return document.createTextNode(this.textContent);
      const e = document.createElement(this.tagName);
      for (const k of this.getAttributeNames()) e.setAttribute(k, this.getAttribute(k));
      if (deep) e.innerHTML = this.innerHTML;
      return e;
    }
    addEventListener(t, fn, o) { if (arguments.length < 2) argErr(arguments.length, 2, 'addEventListener', 'EventTarget'); addListener(this.__sarko_id, String(t), fn, o); }
    removeEventListener(t, fn, o = undefined) { if (arguments.length < 2) argErr(arguments.length, 2, 'removeEventListener', 'EventTarget'); removeListener(this.__sarko_id, String(t), fn, o); }
    dispatchEvent(ev) { if (arguments.length < 1) argErr(0, 1, 'dispatchEvent', 'EventTarget'); return dispatch(this, ev); }
  }
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent']) argChecked.add(Node.prototype[k]);
  class Text extends Node {
    constructor(...a) { return document.createTextNode(a[0] === undefined ? '' : a[0]); }
  }

  const styleCache = new Map();
  function styleOf(id) {
    let s = styleCache.get(id);
    if (!s) {
      s = new Proxy({}, {
        get(_, p) {
          if (p === 'setProperty') return (k, v) => N(OP.setStyle, id, k, v == null ? '' : String(v));
          if (p === 'getPropertyValue') return (k) => N(OP.getStyle, id, k);
          if (p === 'removeProperty') return (k) => N(OP.setStyle, id, k, '');
          if (p === 'cssText') return N(OP.getAttr, id, 'style') || '';
          if (typeof p !== 'string') return undefined;
          return N(OP.getStyle, id, kebab(p));
        },
        set(_, p, v) {
          if (p === 'cssText') N(OP.setAttr, id, 'style', String(v));
          else N(OP.setStyle, id, kebab(String(p)), v == null ? '' : String(v));
          return true;
        },
      });
      styleCache.set(id, s);
    }
    return s;
  }

  // DOMTokenList over the class attribute. Reads and writes the attribute through
  // Element.prototype, never the element's `className` property: pages may shadow that
  // (Polymer's className property observer calls classList.add, which recursed forever).
  const token = (c) => {
    c = String(c);
    if (c === '') throw new DOMException("The token provided must not be empty.", 'SyntaxError');
    if (/[\t\n\f\r ]/.test(c)) throw new DOMException("The token provided ('" + c + "') contains HTML space characters, which are not valid in tokens.", 'InvalidCharacterError');
    return c;
  };
  const HTML_NS = 'http://www.w3.org/1999/xhtml';
  function DOMStringMap() { throw new TypeError('Illegal constructor'); }
  const datasets = new WeakMap();
  // DOM "get/set/remove an attribute by name": lowercased only for HTML elements (SVG keeps
  // viewBox). Shared with platform.js (custom element and MutationObserver attribute hooks).
  // The ordered set of tokens of a class attribute value.
  const tokens = (v) => {
    if (!v) return [];
    const l = v.split(/[\t\n\f\r ]+/);
    let k = 0;
    for (let i = 0; i < l.length; i++) if (l[i] && l.indexOf(l[i]) === i) l[k++] = l[i];
    l.length = k;
    return l;
  };
  // DOMTokenList contains without building the list (the common read: toggle, contains).
  const hasToken = (v, c) => {
    if (!v || !c) return false;
    for (let i = v.indexOf(c); i >= 0; i = v.indexOf(c, i + 1)) {
      const a = i === 0 ? 32 : v.charCodeAt(i - 1), b = i + c.length === v.length ? 32 : v.charCodeAt(i + c.length);
      if ((a === 32 || a === 9 || a === 10 || a === 12 || a === 13) && (b === 32 || b === 9 || b === 10 || b === 12 || b === 13)) return true;
    }
    return false;
  };
  const classLists = new WeakMap();
  // One-token calls on classList are native (bindings/tokens.rs); it answers undefined when
  // the JS path below must run (custom elements or MutationObservers to notify, a bad token).
  const fast = (list, mode, c, force) => (list.name === 'class' ? B.tokens(list.el, mode, c, force) : undefined);
  class ClassList {
    constructor(el, name = 'class', supported = null) {
      if (!el) throw new TypeError('Illegal constructor');
      this.el = el; this.name = name; this.supported = supported;
    }
    get raw() { return Element.prototype.getAttribute.call(this.el, this.name); }
    put(v) { Element.prototype.setAttribute.call(this.el, this.name, v); }
    get list() { return tokens(this.raw); }
    get length() { return this.list.length; }
    item(i) { return this.list[i] ?? null; }
    contains(c) { c = String(c); const r = fast(this, 0, c); return r === undefined ? hasToken(this.raw, c) : r; }
    add(...cs) {
      if (cs.length === 1 && fast(this, 1, (cs[0] = String(cs[0]))) !== undefined) return;
      cs = cs.map(token);
      const l = this.list; for (const c of cs) if (!l.includes(c)) l.push(c); this.put(l.join(' '));
    }
    remove(...cs) {
      if (cs.length === 1 && fast(this, 2, (cs[0] = String(cs[0]))) !== undefined) return;
      cs = cs.map(token);
      const v = this.raw;
      if (v === null) return; // DOMTokenList update steps: no attribute and an empty set
      this.put(tokens(v).filter((c) => !cs.includes(c)).join(' '));
    }
    toggle(c, force) {
      c = String(c);
      const r = fast(this, 3, c, force === undefined ? undefined : !!force);
      if (r !== undefined) return r;
      c = token(c);
      const has = this.contains(c);
      const want = force === undefined ? !has : !!force;
      if (want && !has) this.add(c); else if (!want && has) this.remove(c);
      return want;
    }
    replace(a, b) { a = token(a); b = token(b); const l = this.list; const i = l.indexOf(a); if (i < 0) return false; l[i] = b; this.put([...new Set(l)].join(' ')); return true; }
    supports(t) { if (!this.supported) throw new TypeError('DOMTokenList has no supported tokens.'); return this.supported.includes(String(t).toLowerCase()); }
    forEach(fn, self) { this.list.forEach(fn, self); }
    toString() { return this.raw || ''; }
    get value() { return this.raw || ''; }
    set value(v) { this.put(String(v)); }
    // DOMTokenList is iterable (YouTube's base module spreads classList).
    [Symbol.iterator]() { return this.list[Symbol.iterator](); }
    values() { return this.list.values(); }
    keys() { return this.list.keys(); }
    entries() { return this.list.entries(); }
  }
  Object.defineProperty(ClassList.prototype, Symbol.toStringTag, { value: 'DOMTokenList', configurable: true });
  Object.defineProperties(ClassList, { name: { value: 'DOMTokenList', configurable: true }, length: { value: 0, configurable: true } });
  // classList[i]. ponytail: getters for the first 64 tokens; more need a native exotic object.
  for (let i = 0; i < 64; i++) Object.defineProperty(ClassList.prototype, i, { get() { return this.list[i]; }, configurable: true });
  // The interface object: pages patch DOMTokenList.prototype (DevTools' dom_extension).
  Object.defineProperty(globalThis, 'DOMTokenList', { configurable: true, writable: true, value: ClassList });

  // https://html.spec.whatwg.org/#rendered-text-fragment (innerText / outerText setters).
  function renderedTextFragment(v) {
    const frag = document.createDocumentFragment();
    String(v === null ? '' : v).split(/\r\n|\r|\n/).forEach((line, i) => {
      if (i) frag.appendChild(document.createElement('br'));
      if (line) frag.appendChild(document.createTextNode(line));
    });
    return frag;
  }

  class Element extends Node {
    get namespaceURI() { return N(OP.ns, this.__sarko_id) || null; }
    toggleAttribute(k, f) { k = String(k); if (!k || /[\t\n\f\r \0/=>]/.test(k)) throw new DOMException("'" + k + "' is not a valid attribute name.", 'InvalidCharacterError'); const h = this.hasAttribute(k); const w = f === undefined ? !h : !!f; w ? this.setAttribute(k, '') : this.removeAttribute(k); return w; }
    getAttributeNames() { const s = N(OP.attrNames, this.__sarko_id); return s ? s.split('\x1f').filter((n) => !n.startsWith('sarko-')) : []; } // shadow/styles.rs's marks
    get attributes() { return this.getAttributeNames().map((name) => ({ name, value: this.getAttribute(name) })); }
    // [SameObject]
    get classList() { let l = classLists.get(this); if (!l) classLists.set(this, (l = new ClassList(this))); return l; }
    set classList(v) { this.setAttribute('class', String(v)); }
    // https://html.spec.whatwg.org/multipage/dom.html#dom-dataset: the same DOMStringMap each
    // time, its names the camel-cased data-* attributes (get, set, delete, in, Object.keys).
    get dataset() {
      let d = datasets.get(this);
      if (d) return d;
      const el = this;
      const attr = (p) => 'data-' + kebab(p);
      const named = (p) => typeof p === 'string' && !/-[a-z]/.test(p) && el.hasAttribute(attr(p));
      d = new Proxy(Object.create(DOMStringMap.prototype), {
        get: (t, p) => (named(p) ? el.getAttribute(attr(p)) : Reflect.get(t, p)),
        set: (t, p, v) => {
          if (typeof p !== 'string') return Reflect.set(t, p, v);
          if (/-[a-z]/.test(p)) throw new DOMException("'" + p + "' is not a valid property name", 'SyntaxError');
          el.setAttribute(attr(p), String(v));
          return true;
        },
        has: (t, p) => named(p) || p in t,
        deleteProperty: (t, p) => { if (named(p)) el.removeAttribute(attr(p)); return true; },
        ownKeys: () => el.getAttributeNames().filter((n) => n.startsWith('data-')).map((n) => n.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())),
        getOwnPropertyDescriptor: (t, p) => (named(p) ? { value: el.getAttribute(attr(p)), writable: true, enumerable: true, configurable: true } : undefined),
      });
      datasets.set(this, d);
      return d;
    }
    get innerHTML() { return N(OP.getHTML, this.__sarko_id); }
    set innerHTML(v) { N(OP.setHTML, this.__sarko_id, v == null ? '' : String(v)); }
    get outerHTML() { const t = this.localName; return '<' + t + '>' + this.innerHTML + '</' + t + '>'; }
    get innerText() { return N(1210, this.__sarko_id); } // rendered text (webstd/inner_text.rs)
    set innerText(v) { this.textContent = ''; this.appendChild(renderedTextFragment(v)); }
    // https://html.spec.whatwg.org/#the-innertext-idl-attribute: outerText reads as innerText.
    get outerText() { return this.namespaceURI === 'http://www.w3.org/1999/xhtml' ? this.innerText : undefined; }
    set outerText(v) {
      // Only HTML elements have it: elsewhere it is an ordinary property.
      if (this.namespaceURI !== 'http://www.w3.org/1999/xhtml') { Object.defineProperty(this, 'outerText', { value: v, writable: true, enumerable: true, configurable: true }); return; }
      const parent = this.parentNode;
      if (!parent) throw new DOMException("Failed to set 'outerText': the element has no parent node.", 'NoModificationAllowedError');
      const frag = renderedTextFragment(v);
      if (!frag.firstChild) frag.appendChild(document.createTextNode(''));
      const prev = this.previousSibling, next = this.nextSibling;
      parent.replaceChild(frag, this);
      // Merge the new text with the text nodes around it (end first, so `prev` stays valid).
      const merge = (node) => { const n = node && node.nextSibling; if (n && node.nodeType === 3 && n.nodeType === 3) { node.data += n.data; parent.removeChild(n); } };
      if (next) merge(next.previousSibling);
      merge(prev);
    }
    get style() { return styleOf(this.__sarko_id); }
    get value() { const t = this.localName; return t === 'textarea' ? this.textContent : this.getAttribute('value') || ''; }
    set value(v) { if (this.localName === 'textarea') this.textContent = String(v); else this.setAttribute('value', v); }
    get checked() { return this.hasAttribute('checked'); }
    set checked(v) { this.toggleAttribute('checked', !!v); }
    get disabled() { return this.hasAttribute('disabled'); }
    set disabled(v) { this.toggleAttribute('disabled', !!v); }
    get hidden() { return this.hasAttribute('hidden'); }
    set hidden(v) { this.toggleAttribute('hidden', !!v); }
    get href() { return this.getAttribute('href') || ''; }
    set href(v) { this.setAttribute('href', v); }
    get src() { return this.getAttribute('src') || ''; }
    set src(v) { this.setAttribute('src', v); }
    get title() { return this.getAttribute('title') || ''; }
    set title(v) { this.setAttribute('title', v); }
    get name() { return this.getAttribute('name') || ''; }
    get type() { return this.getAttribute('type') || ''; }
    getBoundingClientRect() {
      const [x, y, w, h] = N(OP.rect, this.__sarko_id);
      return { x, y, width: w, height: h, left: x, top: y, right: x + w, bottom: y + h };
    }
    focus(options) { const v = options?.focusVisible; N(1170, this.__sarko_id, v === undefined ? -1 : +!!v, +!!options?.preventScroll); } // input/focus.rs: the focusing steps, synchronously
    blur() { N(1171, this.__sarko_id); }
    // HTML click(): nothing on a disabled form control or during its own click.
    click() {
      if (this.__clicking || (/^(BUTTON|INPUT|SELECT|TEXTAREA|FIELDSET)$/.test(this.nodeName) && this.matches(':disabled'))) return;
      const C = globalThis.PointerEvent || globalThis.MouseEvent || Event;
      this.__clicking = true;
      try { this.dispatchEvent(new C('click', { bubbles: true, cancelable: true, composed: true, view: globalThis, pointerId: -1 })); } finally { this.__clicking = false; }
    }
    scrollIntoView() {}
  }

  const document = B.reflect(0, Element.prototype);
  const frameset = () => { const h = document.documentElement; for (let e = h && h.firstChild; e; e = e.nextSibling) if (e.localName === 'frameset') return e; return null; };
  // Configurable: conform-last.js moves them onto Document.prototype (location stays, unforgeable).
  Object.defineProperties(document, {
    documentElement: { get: () => wrap(N(OP.docNode, 3)), configurable: true },
    head: { get: () => wrap(N(OP.docNode, 2)), configurable: true },
    body: { get: () => wrap(N(OP.docNode, 1)) || frameset(), configurable: true },
    title: { get: () => N(OP.title), set: (v) => N(OP.setTitle, String(v)), configurable: true },
    readyState: { get: () => readyState, configurable: true },
    location: { get: () => location },
    cookie: { get: () => '', set: () => {}, configurable: true },
    referrer: { get: () => '', configurable: true },
    defaultView: { get: () => window, configurable: true },
    visibilityState: { get: () => visState, configurable: true },
    hidden: { get: () => visState === 'hidden', configurable: true },
  });
  document.getElementById = { getElementById(id) { if (arguments.length < 1) argErr(0, 1, 'getElementById', 'Document'); return wrap(N(OP.byId, String(id))); } }.getElementById;
  document.createElement = { createElement(t) { if (arguments.length < 1) argErr(0, 1, 'createElement', 'Document'); return wrap(N(OP.create, String(t))); } }.createElement;
  document.createElementNS = (_, t) => wrap(N(OP.create, String(t)));
  document.createTextNode = { createTextNode(t) { if (arguments.length < 1) argErr(0, 1, 'createTextNode', 'Document'); return wrap(N(OP.createText, String(t))); } }.createTextNode;
  for (const k of ['getElementById', 'createElement', 'createTextNode']) argChecked.add(document[k]);
  document.createComment = () => wrap(N(OP.createText, ''));
  document.createDocumentFragment = () => wrap(N(OP.create, '#fragment'));
  document.createEvent = () => new Event('');
  document.hasFocus = () => true;
  let readyState = 'loading';
  let visState = 'visible'; // Page Visibility: set by __sarko_lifecycle('hidden'|'visible')

  const location = {
    get href() { return N(OP.location); },
    set href(v) { N(OP.navigate, String(v)); },
    assign(v) { N(OP.navigate, String(v)); },
    replace(v) { N(OP.navigate, String(v)); },
    reload() { N(OP.navigate, N(OP.location)); },
    toString() { return N(OP.location); },
  };
  for (const part of ['protocol', 'host', 'hostname', 'pathname', 'search', 'hash', 'origin', 'port']) {
    Object.defineProperty(location, part, {
      get() {
        const m = /^([a-z][a-z0-9+.-]*:)(?:\/\/([^/?#:]*)(?::(\d+))?)?([^?#]*)(\?[^#]*)?(#.*)?$/i.exec(N(OP.location)) || [];
        const map = { protocol: m[1], hostname: m[2], port: m[3], pathname: m[4], search: m[5], hash: m[6] };
        if (part === 'host') return (m[2] || '') + (m[3] ? ':' + m[3] : '');
        if (part === 'origin') return (m[1] || '') + '//' + (m[2] || '') + (m[3] ? ':' + m[3] : '');
        return map[part] || '';
      },
      configurable: true, enumerable: true, // forms.js redefines them
    });
  }

  const fmt = (a) => {
    if (typeof a === 'string') return a;
    if (a instanceof Error) return String(a) + (a.stack ? '\n' + a.stack : '');
    try { return JSON.stringify(a); } catch (e) { return String(a); }
  };
  const mkLog = (lvl) => (...a) => N(OP.log, lvl, a.map(fmt).join(' '));
  // https://console.spec.whatwg.org/: a namespace object (empty prototype, toStringTag); labels
  // convert with ToString, so a throwing toString reaches the caller.
  const counts = new Map(), consoleTimers = new Map();
  const elapsed = (label) => `${label}: ${(performance.now() - consoleTimers.get(label)).toFixed(3)} ms`;
  const missing = (what, label) => mkLog(1)(`${what} '${label}' does not exist`);
  const methods = {
    log: mkLog(0), info: mkLog(0), debug: mkLog(0), warn: mkLog(1), error: mkLog(2), trace: mkLog(0),
    table: mkLog(0), dir: mkLog(0), dirxml: mkLog(0), group: mkLog(0), groupCollapsed: mkLog(0),
    groupEnd() {}, clear() {}, timeStamp() {},
    assert(...a) { if (!a[0]) mkLog(2)('Assertion failed', ...a.slice(1)); },
    count(label = 'default') { const l = `${label}`, n = (counts.get(l) || 0) + 1; counts.set(l, n); mkLog(0)(`${l}: ${n}`); },
    countReset(label = 'default') { const l = `${label}`; if (counts.has(l)) counts.set(l, 0); else missing('Count for', l); },
    time(label = 'default') { const l = `${label}`; if (consoleTimers.has(l)) mkLog(1)(`Timer '${l}' already exists`); else consoleTimers.set(l, performance.now()); },
    timeLog(label = 'default', ...a) { const l = `${label}`; if (consoleTimers.has(l)) mkLog(0)(elapsed(l), ...a); else missing('Timer', l); },
    timeEnd(label = 'default') { const l = `${label}`; if (!consoleTimers.has(l)) return missing('Timer', l); mkLog(0)(elapsed(l)); consoleTimers.delete(l); },
  };
  const consoleObject = Object.create(Object.create(Object.prototype));
  for (const [name, value] of Object.entries(methods)) Object.defineProperty(consoleObject, name, { value, writable: true, enumerable: true, configurable: true });
  Object.defineProperty(consoleObject, Symbol.toStringTag, { value: 'console', configurable: true });
  Object.defineProperty(globalThis, 'console', { value: consoleObject, writable: true, enumerable: false, configurable: true });

  // Timers are tasks: Rust (jsdom.rs run_timers) fires due ones in (due, id) order, one
  // task per callback with a microtask checkpoint after each. HTML clamps a timer nested
  // more than 5 levels deep to 4 ms; `level` < 0 marks internal tasks (MessagePort,
  // postMessage), which are never clamped.
  let nesting = 0;
  function schedule(fn, ms, args, interval, level) {
    ms = Math.max(0, Number(ms) || 0);
    if (level === undefined) { level = nesting + 1; if (level > 5 && ms < 4) ms = 4; }
    const id = N(OP.setTimer, ms, interval ? 1 : 0);
    timers.set(id, { fn, args, interval, level });
    return id;
  }
  const clear = (id = undefined) => { id = Number(id); if (timers.delete(id)) N(OP.clearTimer, id); };
  const task = (fn) => schedule(fn, 0, [], false, -1);
  // requestAnimationFrame: callbacks run once per rendered frame of the active tab, before
  // style/layout/paint (engine.rs tick_js -> __sarko_raf), all with the frame's timestamp.
  const rafs = new Map();
  let nextRaf = 1;
  function requestAnimationFrame(fn) {
    if (typeof fn !== 'function') throw new TypeError("Failed to execute 'requestAnimationFrame': The callback provided as parameter 1 is not a function.");
    const id = nextRaf++;
    rafs.set(id, fn);
    if (rafs.size === 1) N(OP.wantFrame);
    return id;
  }

  const storage = () => {
    const m = new Map();
    return {
      getItem: (k) => (m.has(String(k)) ? m.get(String(k)) : null),
      setItem: (k, v) => m.set(String(k), String(v)),
      removeItem: (k) => m.delete(String(k)),
      clear: () => m.clear(),
      key: (i) => [...m.keys()][i] ?? null,
      get length() { return m.size; },
    };
  };

  Object.defineProperty(Element, '__attrKey', { value: (el, k) => (el.namespaceURI === HTML_NS ? String(k).toLowerCase() : String(k)) });
  const window = globalThis;
  const NativePromise = Promise;
  let currentScript = null;
  Object.defineProperty(document, 'currentScript', { get: () => currentScript, configurable: true });
  // document.write during a parser script inserts after that script (written scripts run
  // next, in order: jsdom.rs write_at); later calls append to the body.
  // After document.open() (below) writes collect in `opened` and replace the document's head
  // and body on close() or at the end of the task.
  let opened = null;
  // Moves the written document's head and body in; scripts run as parser-inserted (op 1195).
  const flushOpened = () => {
    if (opened === null) return;
    const html = opened;
    opened = null;
    const root = document.documentElement;
    if (!root) return;
    const tmp = document.createElement('html');
    N(1195, 1);
    try {
      tmp.innerHTML = html;
      for (const tag of ['head', 'body']) {
        const from = tmp.querySelector(tag), to = document[tag];
        if (!from || !to) continue;
        for (const a of from.getAttributeNames()) to.setAttribute(a, from.getAttribute(a));
        while (from.firstChild) to.appendChild(from.firstChild);
      }
      // Markup outside head/body (a fragment written without them) goes to the body.
      if (document.body) while (tmp.firstChild) { const n = tmp.firstChild; if (n.localName === 'head' || n.localName === 'body') tmp.removeChild(n); else document.body.appendChild(n); }
    } finally { N(1195, 0); }
  };
  // https://html.spec.whatwg.org/#dom-document-open: three arguments are window.open; during
  // a parser script it does nothing; otherwise the document is emptied (an empty head and
  // body, html attributes kept) for the writes that follow. Editors (TinyMCE, CKEditor) and ad
  // iframes build their documents this way.
  // ponytail: writes are parsed together on close() / end of task, not incrementally.
  document.open = function (type = undefined, replace = undefined, features = undefined) {
    if (arguments.length >= 3) return window.open(type, replace, features);
    if (currentScript && document.readyState === 'loading') return document;
    const root = document.documentElement;
    if (root) {
      for (const tag of ['head', 'body']) { const el = document[tag]; if (el) { for (const a of el.getAttributeNames()) el.removeAttribute(a); while (el.firstChild) el.removeChild(el.firstChild); } }
    }
    opened = '';
    setTimeout(flushOpened, 0);
    return document;
  };
  document.write = (...parts) => {
    const html = parts.join('');
    if (opened !== null) { opened += html; return; }
    const cs = currentScript, parent = cs && cs.parentNode;
    N(1195, 1); // wpt-html (src/html): written scripts are parser-inserted, not fragment-parsed
    try {
      if (!parent) { if (document.body) document.body.insertAdjacentHTML('beforeend', html); return; }
      // Several writes from one script keep their order: insert before an end marker.
      let end = cs.__writeEnd;
      if (!end || end.parentNode !== parent) { end = document.createComment(''); parent.insertBefore(end, cs.nextSibling); cs.__writeEnd = end; }
      const tmp = document.createElement('div');
      tmp.innerHTML = html;
      while (tmp.firstChild) parent.insertBefore(tmp.firstChild, end);
    } finally { N(1195, 0); }
  };
  document.writeln = (...parts) => document.write(parts.join('') + String.fromCharCode(10));
  // Outside open() the written markup is already in the tree (no input stream to close).
  document.close = () => { flushOpened(); };
  Object.assign(window, {
    window, self: window, parent: window, top: window, frames: window, document, location, Event, CustomEvent, Node, Element, HTMLElement: Element, Text, DOMStringMap,
    setTimeout(fn, ms = undefined, ...a) { if (arguments.length < 1) argErr(0, 1, 'setTimeout', 'Window'); return schedule(fn, ms, a, false); },
    setInterval(fn, ms = undefined, ...a) { if (arguments.length < 1) argErr(0, 1, 'setInterval', 'Window'); return schedule(fn, ms, a, true); },
    clearTimeout: clear, clearInterval: clear,
    requestAnimationFrame,
    cancelAnimationFrame: (id) => { rafs.delete(Number(id)); },
    queueMicrotask: (fn) => {
      if (typeof fn !== 'function') throw new TypeError("Failed to execute 'queueMicrotask': parameter 1 is not of type 'Function'.");
      NativePromise.resolve().then(() => { try { fn(); } catch (e) { globalThis.reportError ? globalThis.reportError(e) : report(e); } });
    },
    addEventListener(t, fn, o) { if (arguments.length < 2) argErr(arguments.length, 2, 'addEventListener', 'EventTarget'); addListener('window', String(t), fn, o); },
    removeEventListener(t, fn, o = undefined) { if (arguments.length < 2) argErr(arguments.length, 2, 'removeEventListener', 'EventTarget'); removeListener('window', String(t), fn, o); },
    dispatchEvent(ev) { if (arguments.length < 1) argErr(0, 1, 'dispatchEvent', 'EventTarget'); return dispatchFlat('window', window, ev); },
    alert: (m = undefined) => N(OP.log, 1, '[alert] ' + m),
    confirm: () => false,
    prompt: () => null,
    getComputedStyle: (el) => el.style,
    matchMedia: (q) => ({ matches: false, media: q, addListener() {}, removeListener() {}, addEventListener() {}, removeEventListener() {} }),
    localStorage: storage(),
    sessionStorage: storage(),
    navigator: { userAgent: 'Mozilla/5.0 (Windows NT 10.0) sarko/0.1', language: 'en-US', languages: ['en-US'], platform: 'Win32', onLine: true, cookieEnabled: false },
    performance: { now: () => Date.now() - perfStart, timing: {} },
    fetch: () => Promise.reject(new TypeError('fetch is not supported yet')),
    scrollTo() {}, scroll() {}, scrollBy() {},
    devicePixelRatio: 1,
    history: { pushState() {}, replaceState() {}, back() {}, forward() {}, length: 1, state: null },
  });
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent', 'setTimeout', 'setInterval']) argChecked.add(window[k]);
  // The native members, over the JS classes above ([CEReactions] ones are hook points:
  // platform.js hook table).
  B.install();
  window.screen = { get width() { return window.innerWidth; }, get height() { return window.innerHeight; } };
  // CSSOM View's [Replaceable] window attributes: own, enumerable accessors of the global
  // whose setter replaces the property. Boot scripts keep the original getter (or call N),
  // so a page's replacement does not change what the engine reports elsewhere.
  const replaceable = (k, op) => Object.defineProperty(window, k, {
    get: () => N(OP.viewport, op),
    set(v) { Object.defineProperty(window, k, { value: v, writable: true, enumerable: true, configurable: true }); },
    enumerable: true, configurable: true,
  });
  // devicePixelRatio: device pixels per CSS pixel (display scale x zoom). Pages size canvas
  // backing stores and pick srcset candidates by it; a fixed 1 made both blurry at 125% and up.
  for (const [k, op] of [['innerWidth', 0], ['innerHeight', 1], ['outerWidth', 0], ['outerHeight', 1], ['devicePixelRatio', 4],
    ['scrollX', 3], ['pageXOffset', 3], ['scrollY', 2], ['pageYOffset', 2]]) replaceable(k, op);

  // hooks: one object shared by every copy of this handle, for boot scripts that plug into each
  // other (webstd/perf.js: frameTime, rt, renderSteps).
  const hooks = {};
  globalThis.__sarko_dom = { D, N, OP, B, dropHandler, wrap, idOf, dispatch, dispatchFlat, invoke, listeners, listens: (key) => { const m = lmap(key, false); return !!m && Array.from(m.values()).some((l) => l.length > 0); }, addListener, removeListener, task, report, hooks, ClassList };
  // Entry points called from Rust.
  // Script execution nests (DOM-inserted scripts run inside a running one): -2 restores the
  // previous currentScript, any other id saves it and sets the node (-1: null, shadow trees).
  const scriptStack = [];
  globalThis.__sarko_current_script = (id) => {
    if (id === -2) { currentScript = scriptStack.length ? scriptStack.pop() : null; return; }
    scriptStack.push(currentScript);
    currentScript = id >= 0 ? wrap(id) : null;
  };
  globalThis.__sarko_node_event = (id, type) => { const t = wrap(id); if (t) dispatch(t, new Event(type)); };
  globalThis.__sarko_fire = (id) => {
    const t = timers.get(id);
    if (!t) return;
    if (!t.interval) timers.delete(id);
    nesting = Math.max(0, t.level);
    try { typeof t.fn === 'function' ? t.fn(...t.args) : (0, eval)(String(t.fn)); }
    catch (e) { globalThis.reportError ? globalThis.reportError(e) : report(e); }
    finally { nesting = 0; }
  };
  // One animation frame; returns 1 if callbacks were requested for the next one.
  // t: wall-clock ms of the rendering opportunity (jsdom.rs run_frame); the frame timestamp is
  // that time on the performance timeline (webstd/perf.js frameTime).
  globalThis.__sarko_raf = (t) => {
    const now = hooks.frameTime ? hooks.frameTime(t) : window.performance.now();
    const due = [...rafs];
    rafs.clear();
    for (const [, fn] of due) {
      try { fn(now); } catch (e) { globalThis.reportError ? globalThis.reportError(e) : report(e); }
    }
    return rafs.size ? 1 : 0;
  };
  // Returns 1 if the default action was prevented.
  globalThis.__sarko_event = (id, type) => { const ev = new Event(type, { bubbles: true, cancelable: true }); ev.isTrusted = true; return dispatch(wrap(id), ev) ? 0 : 1; };
  // Lifecycle: DOMContentLoaded, load, freeze (before hibernate), resume (after revive);
  // pagehide / unload (unloaded), pagehide-persisted / pageshow-persisted (into and out of
  // the back/forward cache, blitz-arena/src/bfcache.rs). bfcheck: what keeps the page out of
  // the bfcache (1 unload listener, 2 open BroadcastChannel).
  globalThis.__sarko_lifecycle = (_, type) => {
    if (type === 'bfcheck') {
      const unload = (lmap('window')?.get('unload')?.length || 0) > 0 || typeof window.onunload === 'function';
      return (unload ? 1 : 0) | (globalThis.__sarko_bc_open && globalThis.__sarko_bc_open() ? 2 : 0);
    }
    // HTML "update the visibility state" (jsdom.rs set_hidden); '-init' sets the state of a
    // document that boots in a hidden tab without an event.
    if (/^(hidden|visible)/.test(type)) {
      const state = type.replace('-init', '');
      if (visState === state) return 0;
      visState = state;
      if (type.endsWith('-init')) return 0;
      const e = new Event('visibilitychange', { bubbles: true });
      e.isTrusted = true;
      dispatch(document, e);
      return 0;
    }
    if (type === 'resize') { // CSSOM View: the window was resized or zoomed (jsdom.rs run_frame)
      const e = new Event('resize');
      e.isTrusted = true;
      dispatchFlat('window', window, e);
      return 0;
    }
    if (/^(pagehide|pageshow|unload)/.test(type)) {
      const e = new Event(type.replace('-persisted', ''));
      if (type !== 'unload') e.persisted = type.endsWith('-persisted');
      e.isTrusted = true;
      dispatchFlat('window', window, e);
      return 0;
    }
    const ready = (s) => { readyState = s; const e = new Event('readystatechange'); e.isTrusted = true; dispatchFlat(0, document, e); };
    const ev = new Event(type, { bubbles: type === 'DOMContentLoaded' });
    ev.isTrusted = true;
    if (type === 'DOMContentLoaded') { ready('interactive'); dispatch(document, ev); return; }
    if (type === 'load') {
      ready('complete');
      // load targets the document but is dispatched at the window only.
      ev.__dispatching = true; ev.target = document; ev.__path = [window];
      try { invoke('window', window, ev); } finally { ev.__dispatching = false; ev.eventPhase = 0; ev.currentTarget = null; }
      const ps = new Event('pageshow'); ps.persisted = false; ps.isTrusted = true;
      dispatchFlat('window', window, ps);
      return;
    }
    dispatchFlat(0, document, ev);
    const w = new Event(type); w.isTrusted = true;
    dispatchFlat('window', window, w);
  };
})();
