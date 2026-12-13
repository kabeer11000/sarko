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
    attrNames: 34, rect: 35,
  };

  const wrappers = new Map();
  const listeners = new Map(); // node id or 'window' -> Map(type -> [fn])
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

  function addListener(key, type, fn) {
    if (typeof fn !== 'function' && !(fn && typeof fn.handleEvent === 'function')) return;
    let m = listeners.get(key);
    if (!m) listeners.set(key, (m = new Map()));
    let l = m.get(type);
    if (!l) m.set(type, (l = []));
    if (!l.includes(fn)) l.push(fn);
  }
  function removeListener(key, type, fn) {
    const l = listeners.get(key)?.get(type);
    if (l) { const i = l.indexOf(fn); if (i >= 0) l.splice(i, 1); }
  }
  function invoke(key, target, ev) {
    const l = listeners.get(key)?.get(ev.type);
    ev.currentTarget = target;
    if (l) for (const fn of l.slice()) {
      try { typeof fn === 'function' ? fn.call(target, ev) : fn.handleEvent(ev); }
      catch (e) { console.error(String(e) + (e && e.stack ? '\n' + e.stack : '')); }
      if (ev.__stopNow) return;
    }
    const prop = target && target['on' + ev.type];
    if (typeof prop === 'function') {
      try { if (prop.call(target, ev) === false) ev.preventDefault(); }
      catch (e) { console.error(String(e)); }
    } else if (typeof key === 'number') {
      const code = N(OP.getAttr, key, 'on' + ev.type);
      if (code) {
        try { if (new Function('event', code).call(target, ev) === false) ev.preventDefault(); }
        catch (e) { console.error(String(e)); }
      }
    }
  }

  class Event {
    constructor(type, init) {
      this.type = type;
      this.bubbles = !!(init && init.bubbles);
      this.cancelable = true;
      this.defaultPrevented = false;
      this.target = null;
      this.currentTarget = null;
      this.timeStamp = Date.now();
      this.__stop = false;
    }
    preventDefault() { this.defaultPrevented = true; }
    stopPropagation() { this.__stop = true; }
    stopImmediatePropagation() { this.__stop = true; this.__stopNow = true; }
  }
  class CustomEvent extends Event {
    constructor(type, init) { super(type, init); this.detail = init ? init.detail : null; }
  }

  function dispatch(target, ev) {
    ev.target = target;
    let path = [];
    if (D.path) path = D.path(idOf(target));
    else for (let id = idOf(target); id >= 0; id = N(OP.parent, id)) path.push(id);
    for (const id of path) {
      invoke(id, wrap(id), ev);
      if (ev.__stop || !ev.bubbles) break;
    }
    if (ev.bubbles && !ev.__stop && path.length && path[path.length - 1] === 0) invoke('window', window, ev);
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
    addEventListener(t, fn) { addListener(this.__id, t, fn); }
    removeEventListener(t, fn) { removeListener(this.__id, t, fn); }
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

  class ClassList {
    constructor(el) { this.el = el; }
    get list() { return (this.el.className || '').split(/\s+/).filter(Boolean); }
    get length() { return this.list.length; }
    item(i) { return this.list[i] || null; }
    contains(c) { return this.list.includes(c); }
    add(...cs) { const l = this.list; for (const c of cs) if (!l.includes(c)) l.push(c); this.el.className = l.join(' '); }
    remove(...cs) { this.el.className = this.list.filter((c) => !cs.includes(c)).join(' '); }
    toggle(c, force) {
      const has = this.contains(c);
      const want = force === undefined ? !has : !!force;
      if (want && !has) this.add(c); else if (!want && has) this.remove(c);
      return want;
    }
    replace(a, b) { if (!this.contains(a)) return false; this.remove(a); this.add(b); return true; }
    forEach(fn) { this.list.forEach(fn); }
    toString() { return this.el.className; }
    get value() { return this.el.className; }
    // DOMTokenList is iterable (YouTube's base module spreads classList).
    [Symbol.iterator]() { return this.list[Symbol.iterator](); }
    values() { return this.list.values(); }
    keys() { return this.list.keys(); }
    entries() { return this.list.entries(); }
  }

  class Element extends Node {
    get tagName() { return N(OP.tag, this.__id).toUpperCase(); }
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
    get dataset() {
      const el = this;
      return new Proxy({}, {
        get: (_, p) => typeof p === 'string' ? el.getAttribute('data-' + kebab(p)) ?? undefined : undefined,
        set: (_, p, v) => { el.setAttribute('data-' + kebab(String(p)), v); return true; },
      });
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
    click() { this.dispatchEvent(new Event('click', { bubbles: true })); }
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

  function schedule(fn, ms, args, interval) {
    const id = N(OP.setTimer, Math.max(0, Number(ms) || 0), interval ? 1 : 0);
    timers.set(id, { fn, args, interval });
    return id;
  }
  const clear = (id) => { if (timers.delete(id)) N(OP.clearTimer, id); };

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
  const perfStart = Date.now();
  Object.assign(window, {
    window, self: window, parent: window, top: window, frames: window, document, location, Event, CustomEvent, Node, Element, HTMLElement: Element, Text,
    setTimeout: (fn, ms, ...a) => schedule(fn, ms, a, false),
    setInterval: (fn, ms, ...a) => schedule(fn, ms, a, true),
    clearTimeout: clear, clearInterval: clear,
    requestAnimationFrame: (fn) => schedule(() => fn(Date.now()), 16, [], false),
    cancelAnimationFrame: clear,
    queueMicrotask: (fn) => NativePromise.resolve().then(fn),
    addEventListener: (t, fn) => addListener('window', t, fn),
    removeEventListener: (t, fn) => removeListener('window', t, fn),
    dispatchEvent: (ev) => { ev.target = window; invoke('window', window, ev); return !ev.defaultPrevented; },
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

  globalThis.__sarko_dom = { D, N, OP, wrap, wrappers, idOf, dispatch, invoke, listeners };
  // Entry points called from Rust.
  globalThis.__sarko_current_script = (id) => { currentScript = id >= 0 ? wrap(id) : null; };
  globalThis.__sarko_node_event = (id, type) => { const t = wrap(id); if (t) dispatch(t, new Event(type)); };
  globalThis.__sarko_fire = (id) => {
    const t = timers.get(id);
    if (!t) return;
    if (!t.interval) timers.delete(id);
    try { typeof t.fn === 'function' ? t.fn(...t.args) : (0, eval)(String(t.fn)); }
    catch (e) { console.error(String(e) + (e && e.stack ? '\n' + e.stack : '')); }
  };
  // Returns 1 if the default action was prevented.
  globalThis.__sarko_event = (id, type) => (dispatch(wrap(id), new Event(type, { bubbles: true })) ? 0 : 1);
  // Lifecycle: DOMContentLoaded, load, freeze (before hibernate), resume (after revive).
  globalThis.__sarko_lifecycle = (_, type) => {
    if (type === 'DOMContentLoaded') readyState = 'interactive';
    if (type === 'load') readyState = 'complete';
    const ev = new Event(type, { bubbles: false });
    ev.target = document;
    invoke(0, document, ev);
    invoke('window', window, ev);
  };
})();
