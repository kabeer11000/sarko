// DOM and window APIs over the native dispatcher __n(op, ...args).
// Everything here lives in the JS heap, which lives in the tab arena: listeners, timers
// callbacks and wrapper caches all survive hibernation without any serialization.
(function () {
  const N = globalThis.__n;
  delete globalThis.__n;
  const OP = {
    log: 1, byId: 2, qsa: 3, tag: 4, getAttr: 5, setAttr: 6, removeAttr: 7, text: 8, setText: 9,
    setHTML: 10, parent: 11, children: 12, childNodes: 13, create: 14, createText: 15, insert: 16,
    remove: 17, setTimer: 19, clearTimer: 20, nodeType: 21, docNode: 22, title: 23, setTitle: 24,
    location: 25, navigate: 26, setStyle: 27, getStyle: 28, getHTML: 29, matches: 31, viewport: 32,
    attrNames: 34, rect: 35, wantFrame: 60, imageState: 61, svgGeometry: 62, ns: 63, pointerCapture: 64, fromPoint: 65, scroll: 66, geom: 52, computed: 53, urlParse: 54, urlSet: 55, random: 56, digest: 57, observe: 58,
    now: 820, intersect: 821, boxSizes: 822, // observers stream (webstd/observe.rs)
  };

  const wrappers = new Map();
  const listeners = new Map(); // node id or 'window' -> Map(type -> [listener record])
  // Objects (EventTarget instances) keep their own map, so they can be collected.
  const lmap = (key, make) => {
    if (typeof key !== 'object') { let m = listeners.get(key); if (!m && make) listeners.set(key, (m = new Map())); return m; }
    if (!Object.prototype.hasOwnProperty.call(key, '__ls')) { if (!make) return undefined; Object.defineProperty(key, '__ls', { value: new Map() }); }
    return key.__ls;
  };
  const timers = new Map();

  // Hooks an engine-specific layer (platform.js) may set: make(id, nodeType) builds the
  // wrapper for a new id (and must register it in `wrappers`), path(id) gives the event path.
  const D = { make: null, path: null };
  function wrap(id) {
    if (id === undefined || id === null || id < 0) return null;
    let o = wrappers.get(id);
    if (!o) {
      const t = N(OP.nodeType, id);
      if (D.make && t !== 9) return D.make(id, t);
      o = t === 9 ? document : t === 1 ? new Element(id) : t === 3 ? new Text(id) : new Node(id);
      wrappers.set(id, o);
    }
    return o;
  }
  const idOf = (n) => (n && n.__id !== undefined ? n.__id : -1);
  const kebab = (p) => p.replace(/[A-Z]/g, (c) => '-' + c.toLowerCase());

  // Listener records per target key (node id, 'window', or any EventTarget object):
  // {fn, capture, once, passive}. Phases follow the DOM spec: capture (window down to the
  // target's parent), target (capture listeners, then the rest), bubble.
  function flags(o) { return typeof o === 'boolean' || o == null ? { capture: !!o } : { capture: !!o.capture, once: !!o.once, passive: !!o.passive, signal: o.signal }; }
  function addListener(key, type, fn, opts) {
    if (typeof fn !== 'function' && !(fn && typeof fn === 'object')) return;
    const f = flags(opts);
    if (f.signal && f.signal.aborted) return;
    const m = lmap(key, true);
    let l = m.get(type);
    if (!l) m.set(type, (l = []));
    if (l.some((x) => x.fn === fn && x.capture === f.capture)) return;
    l.push({ fn, capture: f.capture, once: !!f.once, passive: !!f.passive, removed: false });
    if (f.signal) f.signal.addEventListener('abort', () => removeListener(key, type, fn, f.capture));
  }
  function removeListener(key, type, fn, opts) {
    const capture = flags(opts).capture;
    const l = lmap(key)?.get(type);
    if (!l) return;
    const i = l.findIndex((x) => x.fn === fn && x.capture === capture);
    if (i >= 0) { l[i].removed = true; l.splice(i, 1); }
  }
  const report = (e) => console.error(String(e) + (e && e.stack ? '\n' + e.stack : ''));
  // phase: 1 capture, 2 at target, 3 bubble.
  const BODY_FWD = new Set(['afterprint', 'beforeprint', 'beforeunload', 'blur', 'error', 'focus', 'hashchange', 'languagechange', 'load', 'message', 'messageerror', 'offline', 'online', 'pagehide', 'pageshow', 'popstate', 'rejectionhandled', 'resize', 'scroll', 'storage', 'unhandledrejection', 'unload']);
  function invoke(key, target, ev, phase) {
    phase = phase || 2;
    ev.currentTarget = target;
    ev.eventPhase = phase;
    const l = lmap(key)?.get(ev.type);
    if (l) {
      const run = (rec) => {
        if (rec.removed) return;
        if (rec.once) removeListener(key, ev.type, rec.fn, rec.capture);
        ev.__passive = rec.passive;
        try {
          const fn = rec.fn;
          if (typeof fn === 'function') fn.call(target, ev);
          else if (typeof fn.handleEvent === 'function') fn.handleEvent(ev);
        } catch (e) { report(e); }
        ev.__passive = false;
      };
      const all = l.slice();
      if (phase !== 3) for (const rec of all) { if (ev.__stopNow) return; if (rec.capture) run(rec); }
      if (phase !== 1) for (const rec of all) { if (ev.__stopNow) return; if (!rec.capture) run(rec); }
    }
    if (phase === 1 || ev.__stopNow) return;
    const prop = target && target['on' + ev.type];
    if (typeof prop === 'function') {
      try {
        const winErr = ev.type === 'error' && target === window && ev.message !== undefined;
        const r = winErr ? prop.call(target, ev.message, ev.filename, ev.lineno, ev.colno, ev.error) : prop.call(target, ev);
        if (winErr ? r === true : r === false) ev.preventDefault();
      } catch (e) { report(e); }
    } else if (typeof key === 'number' || (key === 'window' && BODY_FWD.has(ev.type) && document.body)) {
      // HTML: <body onload=...> (and the other window-reflecting body handlers) target the window.
      const code = N(OP.getAttr, typeof key === 'number' ? key : document.body.__id, 'on' + ev.type);
      if (code) {
        try { if (new Function('event', code).call(target, ev) === false) ev.preventDefault(); }
        catch (e) { report(e); }
      }
    }
  }

  const perfStart = Date.now();
  class Event {
    constructor(type, init) {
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
      for (const k of ['__stop', '__stopNow', '__passive', '__path', '__dispatching']) Object.defineProperty(this, k, { value: k === '__path' ? null : false, writable: true });
    }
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
    constructor(type, init) { super(type, init); this.detail = init && init.detail !== undefined ? init.detail : null; }
  }

  // Dispatch to a node: path = target and its (composed) ancestors, then window when the
  // path reaches the document.
  function dispatch(target, ev) {
    if (ev.__dispatching) throw new Error('InvalidStateError: the event is already being dispatched');
    ev.__dispatching = true;
    ev.target = target;
    ev.__stop = ev.__stopNow = false;
    let path = [];
    if (D.path) path = D.path(idOf(target));
    else for (let id = idOf(target); id >= 0; id = N(OP.parent, id)) path.push(id);
    const keys = path.slice();
    const objs = path.map(wrap);
    // DOM "get the parent" of a Document is its Window, except for load events: an element's
    // load (img, script, link, iframe) never reaches window listeners, not even capturing ones.
    // https://dom.spec.whatwg.org/#ref-for-get-the-parent%E2%91%A0 (Document, last step)
    if (path.length && path[path.length - 1] === 0 && ev.type !== 'load') { keys.push('window'); objs.push(window); }
    ev.__path = objs;
    try {
      for (let i = keys.length - 1; i > 0 && !ev.__stop; i--) invoke(keys[i], objs[i], ev, 1);
      if (!ev.__stop && keys.length) invoke(keys[0], objs[0], ev, 2);
      if (ev.bubbles) for (let i = 1; i < keys.length && !ev.__stop; i++) invoke(keys[i], objs[i], ev, 3);
    } finally {
      ev.__dispatching = false;
      ev.eventPhase = 0;
      ev.currentTarget = null;
    }
    return !ev.defaultPrevented;
  }
  // Dispatch to a target outside the tree (window, XHR, AbortSignal, MessagePort, ...).
  function dispatchFlat(key, target, ev) {
    if (ev.__dispatching) throw new Error('InvalidStateError: the event is already being dispatched');
    ev.__dispatching = true;
    ev.target = target;
    ev.__stop = ev.__stopNow = false;
    ev.__path = [target];
    try { invoke(key, target, ev, 2); }
    finally { ev.__dispatching = false; ev.eventPhase = 0; ev.currentTarget = null; }
    return !ev.defaultPrevented;
  }

  class Node {
    constructor(id) { this.__id = id; }
    get nodeType() { return N(OP.nodeType, this.__id); }
    get parentNode() { return wrap(N(OP.parent, this.__id)); }
    get parentElement() { const p = this.parentNode; return p && p.nodeType === 1 ? p : null; }
    get childNodes() { return N(OP.childNodes, this.__id).map(wrap); }
    get firstChild() { return this.childNodes[0] || null; }
    get lastChild() { const c = this.childNodes; return c[c.length - 1] || null; }
    get nextSibling() { const p = this.parentNode; if (!p) return null; const c = p.childNodes; return c[c.indexOf(this) + 1] || null; }
    get previousSibling() { const p = this.parentNode; if (!p) return null; const c = p.childNodes; return c[c.indexOf(this) - 1] || null; }
    get textContent() { return N(OP.text, this.__id); }
    set textContent(v) { N(OP.setText, this.__id, v == null ? '' : String(v)); }
    get nodeValue() { return this.nodeType === 3 ? this.textContent : null; }
    set nodeValue(v) { if (this.nodeType === 3) this.textContent = v; }
    get data() { return this.textContent; }
    set data(v) { this.textContent = v; }
    get isConnected() { let n = this.__id; while (n > 0) n = N(OP.parent, n); return n === 0; }
    get ownerDocument() { return document; }
    hasChildNodes() { return this.childNodes.length > 0; }
    appendChild(c) { if (!N(OP.insert, this.__id, idOf(c), -1)) throw new Error('HierarchyRequestError'); return c; }
    insertBefore(c, r) { N(OP.insert, this.__id, idOf(c), r ? idOf(r) : -1); return c; }
    replaceChild(n, o) { this.insertBefore(n, o); this.removeChild(o); return o; }
    removeChild(c) { N(OP.remove, this.__id, idOf(c)); return c; }
    remove() { const p = N(OP.parent, this.__id); if (p >= 0) N(OP.remove, p, this.__id); }
    contains(o) { for (let id = idOf(o); id >= 0; id = N(OP.parent, id)) if (id === this.__id) return true; return false; }
    cloneNode(deep) {
      if (this.nodeType === 3) return document.createTextNode(this.textContent);
      const e = document.createElement(this.tagName);
      for (const k of this.getAttributeNames()) e.setAttribute(k, this.getAttribute(k));
      if (deep) e.innerHTML = this.innerHTML;
      return e;
    }
    addEventListener(t, fn, o) { addListener(this.__id, String(t), fn, o); }
    removeEventListener(t, fn, o) { removeListener(this.__id, String(t), fn, o); }
    dispatchEvent(ev) { return dispatch(this, ev); }
  }
  class Text extends Node {
    get nodeName() { return '#text'; }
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
  const EPget = (el) => Element.prototype.getAttribute.call(el, 'class');
  const EPset = (el, v) => Element.prototype.setAttribute.call(el, 'class', v);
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
  class ClassList {
    constructor(el) { this.el = el; }
    get list() { return [...new Set((EPget(this.el) || '').split(/[\t\n\f\r ]+/).filter(Boolean))]; }
    get length() { return this.list.length; }
    item(i) { return this.list[i] ?? null; }
    contains(c) { return this.list.includes(String(c)); }
    add(...cs) { cs = cs.map(token); const l = this.list; for (const c of cs) if (!l.includes(c)) l.push(c); EPset(this.el, l.join(' ')); }
    remove(...cs) { cs = cs.map(token); EPset(this.el, this.list.filter((c) => !cs.includes(c)).join(' ')); }
    toggle(c, force) {
      c = token(c);
      const has = this.contains(c);
      const want = force === undefined ? !has : !!force;
      if (want && !has) this.add(c); else if (!want && has) this.remove(c);
      return want;
    }
    replace(a, b) { a = token(a); b = token(b); const l = this.list; const i = l.indexOf(a); if (i < 0) return false; l[i] = b; EPset(this.el, [...new Set(l)].join(' ')); return true; }
    supports() { return true; }
    forEach(fn, self) { this.list.forEach(fn, self); }
    toString() { return EPget(this.el) || ''; }
    get value() { return EPget(this.el) || ''; }
    set value(v) { EPset(this.el, String(v)); }
    // DOMTokenList is iterable (YouTube's base module spreads classList).
    [Symbol.iterator]() { return this.list[Symbol.iterator](); }
    values() { return this.list.values(); }
    keys() { return this.list.keys(); }
    entries() { return this.list.entries(); }
  }

  class Element extends Node {
    // https://dom.spec.whatwg.org/#dom-element-tagname: uppercased only for HTML elements.
    get namespaceURI() { return N(OP.ns, this.__id) || null; }
    get tagName() { const t = N(OP.tag, this.__id); return this.namespaceURI === HTML_NS ? t.toUpperCase() : t; }
    get nodeName() { return this.tagName; }
    get localName() { return N(OP.tag, this.__id); }
    getAttribute(k) { const v = N(OP.getAttr, this.__id, String(k)); return v === undefined ? null : v; }
    setAttribute(k, v) { N(OP.setAttr, this.__id, String(k), String(v)); }
    removeAttribute(k) { N(OP.removeAttr, this.__id, String(k)); }
    hasAttribute(k) { return this.getAttribute(k) !== null; }
    toggleAttribute(k, f) { const h = this.hasAttribute(k); const w = f === undefined ? !h : !!f; w ? this.setAttribute(k, '') : this.removeAttribute(k); return w; }
    getAttributeNames() { const s = N(OP.attrNames, this.__id); return s ? s.split('\x1f') : []; }
    get attributes() { return this.getAttributeNames().map((name) => ({ name, value: this.getAttribute(name) })); }
    get id() { return this.getAttribute('id') || ''; }
    set id(v) { this.setAttribute('id', v); }
    get className() { return this.getAttribute('class') || ''; }
    set className(v) { this.setAttribute('class', v); }
    get classList() { return new ClassList(this); }
    // https://html.spec.whatwg.org/multipage/dom.html#dom-dataset: the same DOMStringMap each
    // time, its names the camel-cased data-* attributes (get, set, delete, in, Object.keys).
    get dataset() {
      let d = datasets.get(this);
      if (d) return d;
      const el = this;
      const attr = (p) => 'data-' + kebab(p);
      d = new Proxy(Object.create(DOMStringMap.prototype), {
        get: (t, p) => (typeof p === 'string' && el.hasAttribute(attr(p)) ? el.getAttribute(attr(p)) : Reflect.get(t, p)),
        set: (t, p, v) => {
          if (typeof p !== 'string') return Reflect.set(t, p, v);
          if (/-[a-z]/.test(p)) throw new DOMException("'" + p + "' is not a valid property name", 'SyntaxError');
          el.setAttribute(attr(p), String(v));
          return true;
        },
        has: (t, p) => (typeof p === 'string' && el.hasAttribute(attr(p))) || p in t,
        deleteProperty: (t, p) => { if (typeof p === 'string') el.removeAttribute(attr(p)); return true; },
        ownKeys: () => el.getAttributeNames().filter((n) => n.startsWith('data-')).map((n) => n.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())),
        getOwnPropertyDescriptor: (t, p) => (typeof p === 'string' && el.hasAttribute(attr(p)) ? { value: el.getAttribute(attr(p)), writable: true, enumerable: true, configurable: true } : undefined),
      });
      datasets.set(this, d);
      return d;
    }
    get children() { return N(OP.children, this.__id).map(wrap); }
    get childElementCount() { return N(OP.children, this.__id).length; }
    get firstElementChild() { return this.children[0] || null; }
    get lastElementChild() { const c = this.children; return c[c.length - 1] || null; }
    get nextElementSibling() { const p = this.parentNode; if (!p) return null; const c = p.children; return c[c.indexOf(this) + 1] || null; }
    get previousElementSibling() { const p = this.parentNode; if (!p) return null; const c = p.children; return c[c.indexOf(this) - 1] || null; }
    get innerHTML() { return N(OP.getHTML, this.__id); }
    set innerHTML(v) { N(OP.setHTML, this.__id, v == null ? '' : String(v)); }
    get outerHTML() { const t = this.localName; return '<' + t + '>' + this.innerHTML + '</' + t + '>'; }
    get innerText() { return this.textContent; }
    set innerText(v) { this.textContent = v; }
    get style() { return styleOf(this.__id); }
    get value() { const t = this.localName; return t === 'textarea' ? this.textContent : this.getAttribute('value') || ''; }
    set value(v) { if (this.localName === 'textarea') this.textContent = v; else this.setAttribute('value', v); }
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
    querySelector(s) { const l = N(OP.qsa, this.__id, String(s)); return l.length ? wrap(l[0]) : null; }
    querySelectorAll(s) { return N(OP.qsa, this.__id, String(s)).map(wrap); }
    getElementsByTagName(t) { return this.querySelectorAll(t); }
    getElementsByClassName(c) { return this.querySelectorAll(String(c).trim().split(/\s+/).map((x) => '.' + x).join('')); }
    matches(s) { return !!N(OP.matches, this.__id, String(s)); }
    closest(s) { for (let e = this; e && e.nodeType === 1; e = e.parentNode) if (e.matches(s)) return e; return null; }
    append(...ns) { for (const n of ns) this.appendChild(typeof n === 'string' ? document.createTextNode(n) : n); }
    prepend(...ns) { const f = this.firstChild; for (const n of ns) this.insertBefore(typeof n === 'string' ? document.createTextNode(n) : n, f); }
    replaceChildren(...ns) { this.textContent = ''; this.append(...ns); }
    before(...ns) { const p = this.parentNode; if (p) for (const n of ns) p.insertBefore(typeof n === 'string' ? document.createTextNode(n) : n, this); }
    after(...ns) { const p = this.parentNode; const nx = this.nextSibling; if (p) for (const n of ns) p.insertBefore(typeof n === 'string' ? document.createTextNode(n) : n, nx); }
    insertAdjacentHTML(pos, html) {
      const tmp = document.createElement('div');
      tmp.innerHTML = html;
      const nodes = tmp.childNodes;
      if (pos === 'beforeend') nodes.forEach((n) => this.appendChild(n));
      else if (pos === 'afterbegin') { const f = this.firstChild; nodes.forEach((n) => this.insertBefore(n, f)); }
      else if (pos === 'beforebegin') this.before(...nodes);
      else if (pos === 'afterend') this.after(...nodes);
    }
    getBoundingClientRect() {
      const [x, y, w, h] = N(OP.rect, this.__id);
      return { x, y, width: w, height: h, left: x, top: y, right: x + w, bottom: y + h };
    }
    get offsetWidth() { return this.getBoundingClientRect().width; }
    get offsetHeight() { return this.getBoundingClientRect().height; }
    get clientWidth() { return this.offsetWidth; }
    get clientHeight() { return this.offsetHeight; }
    focus() {}
    blur() {}
    click() { this.dispatchEvent(new Event('click', { bubbles: true, cancelable: true, composed: true })); }
    scrollIntoView() {}
  }

  const document = Object.create(Element.prototype);
  document.__id = 0;
  Object.defineProperties(document, {
    nodeType: { get: () => 9 },
    nodeName: { get: () => '#document' },
    documentElement: { get: () => wrap(N(OP.docNode, 3)) },
    head: { get: () => wrap(N(OP.docNode, 2)) },
    body: { get: () => wrap(N(OP.docNode, 1)) },
    title: { get: () => N(OP.title), set: (v) => N(OP.setTitle, String(v)) },
    readyState: { get: () => readyState },
    location: { get: () => location },
    cookie: { get: () => '', set: () => {}, configurable: true },
    referrer: { get: () => '' },
    defaultView: { get: () => window },
    visibilityState: { get: () => 'visible' },
    hidden: { get: () => false },
  });
  document.getElementById = (id) => wrap(N(OP.byId, String(id)));
  document.createElement = (t) => wrap(N(OP.create, String(t)));
  document.createElementNS = (_, t) => wrap(N(OP.create, String(t)));
  document.createTextNode = (t) => wrap(N(OP.createText, String(t)));
  document.createComment = () => wrap(N(OP.createText, ''));
  document.createDocumentFragment = () => wrap(N(OP.create, '#fragment'));
  document.createEvent = () => new Event('');
  document.hasFocus = () => true;
  wrappers.set(0, document);
  let readyState = 'loading';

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
    });
  }

  const fmt = (a) => {
    if (typeof a === 'string') return a;
    if (a instanceof Error) return String(a) + (a.stack ? '\n' + a.stack : '');
    try { return JSON.stringify(a); } catch (e) { return String(a); }
  };
  const mkLog = (lvl) => (...a) => N(OP.log, lvl, a.map(fmt).join(' '));
  globalThis.console = { log: mkLog(0), info: mkLog(0), debug: mkLog(0), warn: mkLog(1), error: mkLog(2), trace: mkLog(0), table: mkLog(0), group() {}, groupEnd() {}, time() {}, timeEnd() {}, assert(c, ...a) { if (!c) mkLog(2)(...a); } };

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
  const clear = (id) => { id = Number(id); if (timers.delete(id)) N(OP.clearTimer, id); };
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
  Object.defineProperty(document, 'currentScript', { get: () => currentScript });
  // document.write during a parser script inserts after that script (written scripts run
  // next, in order: jsdom.rs write_at); later calls append to the body.
  // ponytail: no document.open() reset after load; add if a site needs it.
  document.write = (...parts) => {
    const html = parts.join('');
    const cs = currentScript, parent = cs && cs.parentNode;
    if (!parent) { if (document.body) document.body.insertAdjacentHTML('beforeend', html); return; }
    // Several writes from one script keep their order: insert before an end marker.
    let end = cs.__writeEnd;
    if (!end || end.parentNode !== parent) { end = document.createComment(''); parent.insertBefore(end, cs.nextSibling); cs.__writeEnd = end; }
    const tmp = document.createElement('div');
    tmp.innerHTML = html;
    while (tmp.firstChild) parent.insertBefore(tmp.firstChild, end);
  };
  document.writeln = (...parts) => document.write(parts.join('') + String.fromCharCode(10));
  Object.assign(window, {
    window, self: window, parent: window, top: window, frames: window, document, location, Event, CustomEvent, Node, Element, HTMLElement: Element, Text, DOMStringMap,
    setTimeout: (fn, ms, ...a) => schedule(fn, ms, a, false),
    setInterval: (fn, ms, ...a) => schedule(fn, ms, a, true),
    clearTimeout: clear, clearInterval: clear,
    requestAnimationFrame,
    cancelAnimationFrame: (id) => { rafs.delete(Number(id)); },
    queueMicrotask: (fn) => {
      if (typeof fn !== 'function') throw new TypeError("Failed to execute 'queueMicrotask': parameter 1 is not of type 'Function'.");
      NativePromise.resolve().then(() => { try { fn(); } catch (e) { globalThis.reportError ? globalThis.reportError(e) : report(e); } });
    },
    addEventListener: (t, fn, o) => addListener('window', String(t), fn, o),
    removeEventListener: (t, fn, o) => removeListener('window', String(t), fn, o),
    dispatchEvent: (ev) => dispatchFlat('window', window, ev),
    alert: (m) => N(OP.log, 1, '[alert] ' + m),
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
  for (const p of ['innerWidth', 'innerHeight', 'outerWidth', 'outerHeight']) {
    Object.defineProperty(window, p, { get: () => N(OP.viewport, p.endsWith('Width') ? 0 : 1) });
  }
  window.screen = { get width() { return window.innerWidth; }, get height() { return window.innerHeight; } };
  Object.defineProperty(window, 'scrollY', { get: () => N(OP.viewport, 2) });
  Object.defineProperty(window, 'pageYOffset', { get: () => N(OP.viewport, 2) });

  // hooks: one object shared by every copy of this handle, for boot scripts that plug into each
  // other (webstd/perf.js: frameTime, rt, renderSteps).
  const hooks = {};
  globalThis.__sarko_dom = { D, N, OP, wrap, wrappers, idOf, dispatch, dispatchFlat, invoke, listeners, addListener, removeListener, task, report, hooks };
  // Entry points called from Rust.
  globalThis.__sarko_current_script = (id) => { currentScript = id >= 0 ? wrap(id) : null; };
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
