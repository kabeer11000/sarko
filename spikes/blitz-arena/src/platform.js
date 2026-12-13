// Web platform APIs layered on prelude.js. Everything lives in the tab's JS heap (arena).
(function () {
  // fetch / XMLHttpRequest over native op 40; responses arrive via __sarko_fetch_done.
  const pending = new Map();
  const native = globalThis.__sarko_native;
  delete globalThis.__sarko_native;

  class Headers {
    constructor(init) {
      this.m = new Map();
      if (init) for (const [k, v] of init instanceof Headers ? init.m : Array.isArray(init) ? init : Object.entries(init)) this.m.set(String(k).toLowerCase(), String(v));
    }
    get(k) { const v = this.m.get(String(k).toLowerCase()); return v === undefined ? null : v; }
    set(k, v) { this.m.set(String(k).toLowerCase(), String(v)); }
    append(k, v) { this.set(k, v); }
    has(k) { return this.m.has(String(k).toLowerCase()); }
    delete(k) { this.m.delete(String(k).toLowerCase()); }
    forEach(fn) { this.m.forEach((v, k) => fn(v, k, this)); }
    entries() { return this.m.entries(); }
    [Symbol.iterator]() { return this.m.entries(); }
  }

  class Response {
    constructor(body, init) {
      this._body = body == null ? '' : String(body);
      this.status = (init && init.status) || 200;
      this.ok = this.status >= 200 && this.status < 300;
      this.statusText = '';
      this.headers = new Headers(init && init.headers);
      this.url = (init && init.url) || '';
      this.bodyUsed = false;
    }
    text() { this.bodyUsed = true; return Promise.resolve(this._body); }
    json() { return this.text().then(JSON.parse); }
    arrayBuffer() { return this.text().then((t) => new TextEncoder().encode(t).buffer); }
    blob() { return this.text().then((t) => new Blob([t])); }
    clone() { return new Response(this._body, { status: this.status, headers: this.headers, url: this.url }); }
  }

  function startFetch(url, method, body, headers) {
    // forms.js encodes FormData / URLSearchParams / Blob / ArrayBuffer bodies: [text, binary?, content type].
    const enc = globalThis.__sarko_body ? globalThis.__sarko_body(body) : [body == null ? '' : String(body), 0, ''];
    const h = new Headers(headers);
    if (enc[2] && !h.has('content-type')) h.set('content-type', enc[2]);
    let hs = '';
    h.forEach((v, k) => { hs += k + ':' + String(v).replace(/[\r\n]/g, ' ') + '\n'; });
    const id = native(40, String(url), method || 'GET', enc[0], hs, enc[1]);
    return new Promise((resolve, reject) => pending.set(id, { resolve, reject, url: String(url) }));
  }

  globalThis.__sarko_fetch_done = (id, payload) => {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    const a = payload.indexOf('\n');
    const b = payload.indexOf('\n', a + 1);
    const status = Number(payload.slice(0, a));
    const ct = payload.slice(a + 1, b);
    const body = payload.slice(b + 1);
    if (status === 0) p.reject(new TypeError('Failed to fetch: ' + body));
    else p.resolve({ status, ct, body, url: p.url });
  };

  globalThis.fetch = function (input, init) {
    const url = typeof input === 'string' ? input : input && input.url ? input.url : String(input);
    const method = (init && init.method) || (input && input.method) || 'GET';
    const headers = (init && init.headers) || (input && typeof input === 'object' && input.headers) || undefined;
    const body = init && init.body !== undefined ? init.body : input && typeof input === 'object' ? input.body : undefined;
    return startFetch(url, method, body, headers).then(
      (r) => new Response(r.body, { status: r.status, headers: { 'content-type': r.ct }, url: r.url })
    );
  };
  globalThis.Headers = Headers;
  globalThis.Response = Response;
  globalThis.Request = class Request {
    constructor(url, init) { this.url = String(url && url.url ? url.url : url); this.method = (init && init.method) || 'GET'; this.headers = new Headers(init && init.headers); this.body = init && init.body !== undefined ? init.body : null; }
  };

  class XMLHttpRequest {
    constructor() { this.readyState = 0; this.status = 0; this.responseText = ''; this.response = ''; this.responseType = ''; this._h = {}; this.onload = null; this.onerror = null; this.onreadystatechange = null; this._l = {}; }
    open(method, url) { this._m = method; this._u = url; this.readyState = 1; }
    setRequestHeader(k, v) { this._h[k] = v; }
    getResponseHeader(k) { return String(k).toLowerCase() === 'content-type' ? this._ct || null : null; }
    getAllResponseHeaders() { return this._ct ? 'content-type: ' + this._ct + '\r\n' : ''; }
    addEventListener(t, fn) { (this._l[t] = this._l[t] || []).push(fn); }
    removeEventListener(t, fn) { const l = this._l[t]; if (l) { const i = l.indexOf(fn); if (i >= 0) l.splice(i, 1); } }
    _emit(t) {
      const ev = { type: t, target: this };
      if (typeof this['on' + t] === 'function') this['on' + t](ev);
      for (const fn of this._l[t] || []) fn.call(this, ev);
    }
    send(body) {
      startFetch(this._u, this._m, body, this._h).then(
        (r) => {
          this.status = r.status; this._ct = r.ct; this.responseText = r.body;
          this.response = this.responseType === 'json' ? (() => { try { return JSON.parse(r.body); } catch (e) { return null; } })() : r.body;
          this.readyState = 4; this._emit('readystatechange'); this._emit('load'); this._emit('loadend');
        },
        () => { this.readyState = 4; this._emit('readystatechange'); this._emit('error'); this._emit('loadend'); }
      );
    }
    abort() {}
  }
  XMLHttpRequest.DONE = 4;
  globalThis.XMLHttpRequest = XMLHttpRequest;
})();

(function () {
  // Observers: report everything as visible/unchanged so lazy-loading and resize logic proceed.
  class IntersectionObserver {
    constructor(cb, opts) { this.cb = cb; this.opts = opts; this.targets = new Set(); }
    observe(el) {
      this.targets.add(el);
      setTimeout(() => {
        if (!this.targets.has(el)) return;
        const r = el.getBoundingClientRect ? el.getBoundingClientRect() : { x: 0, y: 0, width: 0, height: 0 };
        this.cb([{ target: el, isIntersecting: true, intersectionRatio: 1, boundingClientRect: r, intersectionRect: r, rootBounds: null, time: Date.now() }], this);
      }, 0);
    }
    unobserve(el) { this.targets.delete(el); }
    disconnect() { this.targets.clear(); }
    takeRecords() { return []; }
  }
  class ResizeObserver {
    constructor(cb) { this.cb = cb; }
    observe(el) { setTimeout(() => { const r = el.getBoundingClientRect(); this.cb([{ target: el, contentRect: r, borderBoxSize: [{ inlineSize: r.width, blockSize: r.height }], contentBoxSize: [{ inlineSize: r.width, blockSize: r.height }] }], this); }, 0); }
    unobserve() {}
    disconnect() {}
  }
  class MutationObserver {
    constructor(cb) { this.cb = cb; }
    observe() {}
    disconnect() {}
    takeRecords() { return []; }
  }
  Object.assign(globalThis, { IntersectionObserver, ResizeObserver, MutationObserver, PerformanceObserver: class { observe() {} disconnect() {} } });
})();

(function () {
  // Encoding, URL, base64, crypto.
  if (!globalThis.TextEncoder) {
    globalThis.TextEncoder = class TextEncoder {
      get encoding() { return 'utf-8'; }
      encode(s) {
        s = String(s == null ? '' : s);
        const out = [];
        for (let i = 0; i < s.length; i++) {
          let c = s.charCodeAt(i);
          if (c >= 0xd800 && c < 0xdc00 && i + 1 < s.length) { const d = s.charCodeAt(i + 1); if (d >= 0xdc00 && d < 0xe000) { c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00); i++; } }
          if (c < 0x80) out.push(c);
          else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
          else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
          else out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
        }
        return new Uint8Array(out);
      }
    };
  }
  if (!globalThis.TextDecoder) {
    globalThis.TextDecoder = class TextDecoder {
      constructor(label) { this.encoding = label || 'utf-8'; }
      decode(buf) {
        if (!buf) return '';
        const b = buf instanceof Uint8Array ? buf : new Uint8Array(buf.buffer || buf);
        let s = '';
        for (let i = 0; i < b.length;) {
          const c = b[i++];
          let cp = c;
          if (c >= 0xf0) { cp = ((c & 7) << 18) | ((b[i++] & 63) << 12) | ((b[i++] & 63) << 6) | (b[i++] & 63); }
          else if (c >= 0xe0) { cp = ((c & 15) << 12) | ((b[i++] & 63) << 6) | (b[i++] & 63); }
          else if (c >= 0xc0) { cp = ((c & 31) << 6) | (b[i++] & 63); }
          s += String.fromCodePoint(cp);
        }
        return s;
      }
    };
  }
  const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  globalThis.btoa = globalThis.btoa || ((s) => {
    s = String(s); let out = '';
    for (let i = 0; i < s.length; i += 3) {
      const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + (i + 1 < s.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < s.length ? B64[n & 63] : '=');
    }
    return out;
  });
  globalThis.atob = globalThis.atob || ((s) => {
    s = String(s).replace(/[^A-Za-z0-9+/]/g, ''); let out = '';
    for (let i = 0; i < s.length; i += 4) {
      const n = (B64.indexOf(s[i]) << 18) | (B64.indexOf(s[i + 1]) << 12) | ((B64.indexOf(s[i + 2]) & 63) << 6) | (B64.indexOf(s[i + 3]) & 63);
      out += String.fromCharCode((n >> 16) & 255);
      if (s[i + 2] !== undefined) out += String.fromCharCode((n >> 8) & 255);
      if (s[i + 3] !== undefined) out += String.fromCharCode(n & 255);
    }
    return out;
  });
  if (!globalThis.URLSearchParams) {
    globalThis.URLSearchParams = class URLSearchParams {
      constructor(init) {
        this.p = [];
        if (typeof init === 'string') {
          for (const part of init.replace(/^\?/, '').split('&')) if (part) { const [k, v = ''] = part.split('='); this.p.push([decodeURIComponent(k.replace(/\+/g, ' ')), decodeURIComponent(v.replace(/\+/g, ' '))]); }
        } else if (init) for (const [k, v] of Object.entries(init)) this.p.push([k, String(v)]);
      }
      get(k) { const e = this.p.find((x) => x[0] === k); return e ? e[1] : null; }
      getAll(k) { return this.p.filter((x) => x[0] === k).map((x) => x[1]); }
      set(k, v) { this.delete(k); this.p.push([k, String(v)]); }
      append(k, v) { this.p.push([k, String(v)]); }
      has(k) { return this.p.some((x) => x[0] === k); }
      delete(k) { this.p = this.p.filter((x) => x[0] !== k); }
      forEach(fn) { this.p.forEach(([k, v]) => fn(v, k, this)); }
      toString() { return this.p.map(([k, v]) => encodeURIComponent(k) + '=' + encodeURIComponent(v)).join('&'); }
      [Symbol.iterator]() { return this.p.map((x) => x.slice())[Symbol.iterator](); }
      entries() { return this[Symbol.iterator](); }
      keys() { return this.p.map((x) => x[0])[Symbol.iterator](); }
      values() { return this.p.map((x) => x[1])[Symbol.iterator](); }
      sort() { this.p.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); }
      get size() { return this.p.length; }
    };
  }
  if (!globalThis.URL) {
    globalThis.URL = class URL {
      constructor(url, base) {
        url = String(url);
        if (base !== undefined && !/^[a-z][a-z0-9+.-]*:/i.test(url)) {
          const b = new URL(base);
          if (url.startsWith('//')) url = b.protocol + url;
          else if (url.startsWith('/')) url = b.origin + url;
          else if (url.startsWith('?')) url = b.origin + b.pathname + url;
          else if (url.startsWith('#')) url = b.origin + b.pathname + b.search + url;
          else url = b.origin + b.pathname.replace(/[^/]*$/, '') + url;
        }
        const m = /^([a-z][a-z0-9+.-]*:)(?:\/\/([^/?#:]*)(?::(\d+))?)?([^?#]*)(\?[^#]*)?(#.*)?$/i.exec(url);
        if (!m) throw new TypeError('Invalid URL: ' + url);
        this.protocol = m[1].toLowerCase(); this.hostname = m[2] || ''; this.port = m[3] || '';
        this.pathname = m[4] || '/'; this.search = m[5] || ''; this.hash = m[6] || '';
        this.searchParams = new URLSearchParams(this.search);
      }
      get host() { return this.hostname + (this.port ? ':' + this.port : ''); }
      get origin() { return this.protocol + '//' + this.host; }
      get href() { const q = this.searchParams.toString(); return this.origin + this.pathname + (q ? '?' + q : '') + this.hash; }
      toString() { return this.href; }
      toJSON() { return this.href; }
      static createObjectURL() { return 'blob:sarko'; }
      static revokeObjectURL() {}
    };
  }
  globalThis.Blob = globalThis.Blob || class Blob { constructor(parts) { this._t = (parts || []).join(''); this.size = this._t.length; } text() { return Promise.resolve(this._t); } };
  globalThis.crypto = globalThis.crypto || {
    getRandomValues(a) { for (let i = 0; i < a.length; i++) a[i] = Math.floor(Math.random() * 4294967296); return a; },
    randomUUID() { return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (c) => { const r = Math.random() * 16 | 0; return (c === 'x' ? r : (r & 3) | 8).toString(16); }); },
  };
  globalThis.structuredClone = globalThis.structuredClone || ((v) => JSON.parse(JSON.stringify(v)));
  globalThis.CSS = globalThis.CSS || { supports: () => true, escape: (s) => String(s).replace(/[^a-zA-Z0-9_-]/g, (c) => '\\' + c) };
  globalThis.requestIdleCallback = globalThis.requestIdleCallback || ((fn) => setTimeout(() => fn({ didTimeout: false, timeRemaining: () => 10 }), 1));
  globalThis.cancelIdleCallback = globalThis.cancelIdleCallback || clearTimeout;
})();

(function () {
  // DOM node classes, custom elements and shadow DOM over the Blitz ops (jsdom.rs):
  // 41 custom-element candidates in a subtree, 42 createComment, 43 clone, 44 template
  // contents, 45 attachShadow, 46 host/shadow-root link, 47 isConnected, 48 tree navigation,
  // 49 composed event path, 50 inert (inside template contents).
  const { D, N, OP, wrap, wrappers, idOf } = globalThis.__sarko_dom;
  delete globalThis.__sarko_dom;
  const Node = globalThis.Node, Element = globalThis.Element, Text = globalThis.Text;
  const report = (e) => console.error(String(e) + (e && e.stack ? '\n' + e.stack : ''));

  const consts = { ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4, PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11,
    DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16 };
  Object.assign(Node, consts);
  Object.assign(Node.prototype, consts);

  const nav = (n, w) => wrap(N(48, n.__id, w));
  Object.defineProperties(Node.prototype, {
    firstChild: { get() { return nav(this, 2); }, configurable: true },
    lastChild: { get() { return nav(this, 3); }, configurable: true },
    nextSibling: { get() { return nav(this, 0); }, configurable: true },
    previousSibling: { get() { return nav(this, 1); }, configurable: true },
    isConnected: { get() { return !!N(47, this.__id); }, configurable: true },
  });
  Node.prototype.getRootNode = function (opts) {
    let n = this;
    for (;;) {
      const p = n.parentNode;
      if (p) { n = p; continue; }
      if (opts && opts.composed && n instanceof ShadowRoot) { n = n.host; continue; }
      return n;
    }
  };
  Node.prototype.isSameNode = function (o) { return this === o; };
  Node.prototype.isEqualNode = function (o) { return !!o && this.nodeType === o.nodeType && (this.nodeType === 1 ? this.outerHTML === o.outerHTML : this.textContent === o.textContent); };
  Node.prototype.compareDocumentPosition = function (o) {
    if (o === this) return 0;
    if (this.contains(o)) return 20;
    if (o.contains(this)) return 10;
    const path = (n) => { const p = []; for (; n; n = n.parentNode) p.unshift(n); return p; };
    const a = path(this), b = path(o);
    if (a[0] !== b[0]) return 1 | 32;
    let i = 0;
    while (a[i] === b[i]) i++;
    for (let s = a[i]; s; s = s.nextSibling) if (s === b[i]) return 4;
    return 2;
  };
  Node.prototype.normalize = function () {};
  Element.prototype.hasAttributes = function () { return this.getAttributeNames().length > 0; };
  Element.prototype.getAttributeNS = function (_, k) { return this.getAttribute(k); };
  Element.prototype.setAttributeNS = function (_, k, v) { this.setAttribute(String(k).replace(/^.*:/, ''), v); };
  Element.prototype.removeAttributeNS = function (_, k) { this.removeAttribute(k); };
  Element.prototype.hasAttributeNS = function (_, k) { return this.hasAttribute(k); };
  Element.prototype.replaceWith = function (...ns) { const p = this.parentNode; if (!p) return; const nx = this.nextSibling; this.remove(); for (const n of ns) p.insertBefore(typeof n === 'string' ? document.createTextNode(n) : n, nx); };
  Element.prototype.animate = function () { return { finished: Promise.resolve(), cancel() {}, finish() {}, play() {}, pause() {}, addEventListener() {}, onfinish: null }; };
  Element.prototype.getAnimations = function () { return []; };
  Element.prototype.getClientRects = function () { return [this.getBoundingClientRect()]; };
  Element.prototype.scrollTo = Element.prototype.scroll = Element.prototype.scrollBy = function () {};
  Element.prototype.setPointerCapture = Element.prototype.releasePointerCapture = function () {};
  Element.prototype.checkVisibility = function () { return true; };
  Object.defineProperty(Element.prototype, 'outerHTML', {
    get() { const t = this.localName; const at = this.getAttributeNames().map((k) => ' ' + k + '="' + String(this.getAttribute(k)).replace(/&/g, '&amp;').replace(/"/g, '&quot;') + '"').join(''); return '<' + t + at + '>' + this.innerHTML + '</' + t + '>'; },
    set(v) { const p = this.parentNode; if (!p) return; const t = document.createElement('template'); t.innerHTML = v; p.insertBefore(t.content, this); this.remove(); },
    configurable: true,
  });
  for (const k of ['scrollTop', 'scrollLeft']) Object.defineProperty(Element.prototype, k, { get() { return 0; }, set() {}, configurable: true });
  for (const [k, i] of [['offsetTop', 1], ['offsetLeft', 0]]) Object.defineProperty(Element.prototype, k, { get() { return this.getBoundingClientRect()[i ? 'top' : 'left']; }, configurable: true });
  for (const k of ['scrollWidth', 'clientWidth']) Object.defineProperty(Element.prototype, k, { get() { return this.getBoundingClientRect().width; }, configurable: true });
  for (const k of ['scrollHeight', 'clientHeight']) Object.defineProperty(Element.prototype, k, { get() { return this.getBoundingClientRect().height; }, configurable: true });
  Object.defineProperty(Element.prototype, 'offsetParent', { get() { return this.parentElement; }, configurable: true });

  class CharacterData extends Node {
    get length() { return this.data.length; }
    appendData(s) { this.data += s; }
    get wholeText() { return this.data; }
  }
  Object.setPrototypeOf(Text.prototype, CharacterData.prototype);
  class Comment extends CharacterData { get nodeName() { return '#comment'; } }
  class CDATASection extends Text {}
  class ProcessingInstruction extends CharacterData {}
  class DocumentType extends Node {}
  class Attr extends Node {}
  Object.assign(globalThis, { CDATASection, ProcessingInstruction, DocumentType, Attr });

  class DocumentFragment extends Node {
    get nodeType() { return 11; }
    get nodeName() { return '#document-fragment'; }
    getElementById(id) { return this.querySelector('#' + CSS.escape(String(id))); }
  }
  for (const k of ['children', 'childElementCount', 'firstElementChild', 'lastElementChild', 'querySelector', 'querySelectorAll', 'append', 'prepend', 'replaceChildren', 'getElementsByTagName', 'getElementsByClassName', 'innerHTML']) {
    Object.defineProperty(DocumentFragment.prototype, k, Object.getOwnPropertyDescriptor(Element.prototype, k));
  }
  class ShadowRoot extends DocumentFragment {
    get host() { return wrap(N(46, this.__id, 0)); }
    get mode() { return this.__mode || 'open'; }
    get activeElement() { return null; }
    get delegatesFocus() { return false; }
    get slotAssignment() { return 'named'; }
    elementFromPoint() { return null; }
  }

  function Document() { throw new TypeError('Illegal constructor'); }
  Document.prototype = Object.create(Element.prototype, { constructor: { value: Document, writable: true, configurable: true } });
  Object.setPrototypeOf(document, Document.prototype);

  // --- Custom elements -------------------------------------------------------------------
  const registry = new Map(); // name -> constructor
  const names = new Map(); // constructor -> name
  const waiting = new Map(); // name -> [resolve]
  let upgrading = null;
  const call = (el, cb, ...args) => {
    const f = el[cb];
    if (typeof f === 'function') { try { f.apply(el, args); } catch (e) { report(e); } }
  };

  class HTMLElement extends Element {
    constructor() {
      if (upgrading) {
        const el = upgrading;
        upgrading = null;
        Object.setPrototypeOf(el, new.target.prototype);
        return el;
      }
      const name = names.get(new.target);
      if (!name) throw new TypeError('Illegal constructor');
      const el = Object.create(new.target.prototype);
      el.__id = N(OP.create, name);
      el.__ce = 'custom';
      wrappers.set(el.__id, el);
      return el;
    }
  }

  function upgrade(el, C) {
    if (el.__ce) return;
    el.__ce = 'pending';
    upgrading = el;
    try {
      new C();
      el.__ce = 'custom';
    } catch (e) {
      el.__ce = 'failed';
      report(e);
    } finally {
      upgrading = null;
    }
    if (el.__ce !== 'custom') return;
    const obs = C.__observed;
    if (obs && typeof el.attributeChangedCallback === 'function') {
      for (const a of obs) { const v = el.getAttribute(a); if (v !== null) call(el, 'attributeChangedCallback', a, null, v); }
    }
    if (el.isConnected) call(el, 'connectedCallback');
  }

  // Wrapper classes per tag.
  const tagClass = Object.create(null);
  const def = (name, tags, C) => {
    C = C || class extends HTMLElement {};
    Object.defineProperty(C, 'name', { value: name });
    globalThis[name] = C;
    for (const t of tags) tagClass[t] = C;
    return C;
  };
  const simple = { HTMLDivElement: ['div'], HTMLSpanElement: ['span'], HTMLAnchorElement: ['a'], HTMLImageElement: ['img'], HTMLInputElement: ['input'], HTMLButtonElement: ['button'],
    HTMLFormElement: ['form'], HTMLScriptElement: ['script'], HTMLStyleElement: ['style'], HTMLLinkElement: ['link'], HTMLIFrameElement: ['iframe'], HTMLCanvasElement: ['canvas'],
    HTMLSelectElement: ['select'], HTMLOptionElement: ['option'], HTMLTextAreaElement: ['textarea'], HTMLUListElement: ['ul'], HTMLOListElement: ['ol'], HTMLLIElement: ['li'],
    HTMLParagraphElement: ['p'], HTMLHeadingElement: ['h1', 'h2', 'h3', 'h4', 'h5', 'h6'], HTMLBodyElement: ['body'], HTMLHeadElement: ['head'], HTMLHtmlElement: ['html'],
    HTMLMetaElement: ['meta'], HTMLTableElement: ['table'], HTMLTableRowElement: ['tr'], HTMLTableCellElement: ['td', 'th'], HTMLLabelElement: ['label'], HTMLPreElement: ['pre'],
    HTMLBRElement: ['br'], HTMLHRElement: ['hr'], HTMLDialogElement: ['dialog'], HTMLPictureElement: ['picture'], HTMLSourceElement: ['source'], HTMLTitleElement: ['title'],
    HTMLUnknownElement: [], HTMLFieldSetElement: ['fieldset'], HTMLDetailsElement: ['details'], HTMLProgressElement: ['progress'], HTMLObjectElement: ['object'], HTMLEmbedElement: ['embed'] };
  for (const [n, tags] of Object.entries(simple)) def(n, tags);
  const Media = def('HTMLMediaElement', [], class extends HTMLElement {
    play() { return Promise.resolve(); } pause() {} load() {} canPlayType() { return ''; }
    get paused() { return true; } get duration() { return NaN; } get currentTime() { return 0; } set currentTime(v) {}
    get volume() { return 1; } set volume(v) {} get muted() { return this.hasAttribute('muted'); } set muted(v) {}
    get readyState() { return 0; } get buffered() { return { length: 0, start() { return 0; }, end() { return 0; } }; }
  });
  def('HTMLVideoElement', ['video'], class extends Media {});
  def('HTMLAudioElement', ['audio'], class extends Media {});
  def('HTMLTemplateElement', ['template'], class extends HTMLElement { get content() { return wrap(N(44, this.__id)); } });
  def('HTMLSlotElement', ['slot'], class extends HTMLElement {
    get name() { return this.getAttribute('name') || ''; }
    assignedNodes(opts) {
      const root = this.getRootNode();
      const host = root instanceof ShadowRoot ? root.host : null;
      if (!host) return [];
      const name = this.name;
      const out = host.childNodes.filter((n) => (n.nodeType === 1 ? n.getAttribute('slot') || '' : n.nodeType === 3 ? '' : null) === name);
      return opts && opts.flatten ? out.flatMap((n) => (n instanceof globalThis.HTMLSlotElement ? n.assignedNodes(opts) : [n])) : out;
    }
    assignedElements(opts) { return this.assignedNodes(opts).filter((n) => n.nodeType === 1); }
    assign() {}
  });
  class SVGElement extends Element {}
  globalThis.SVGElement = SVGElement;
  globalThis.SVGSVGElement = class SVGSVGElement extends SVGElement { createSVGPoint() { return { x: 0, y: 0, matrixTransform() { return this; } }; } };
  globalThis.SVGGraphicsElement = SVGElement;
  for (const t of ['path', 'g', 'circle', 'rect', 'use', 'defs', 'symbol', 'polygon', 'line', 'polyline', 'ellipse', 'text', 'tspan', 'clippath', 'lineargradient', 'radialgradient', 'stop', 'mask', 'filter', 'image', 'foreignobject']) tagClass[t] = SVGElement;
  tagClass.svg = globalThis.SVGSVGElement;

  let autoUpgrade = true;
  D.make = (id, t) => {
    let o;
    if (t === 1) {
      const tag = N(OP.tag, id);
      const C = tag === 'sarko-fragment' || tag === '#document-fragment' ? DocumentFragment : tag === 'sarko-shadow-root' ? ShadowRoot : tagClass[tag] || HTMLElement;
      o = Object.create(C.prototype);
      o.__id = id;
      wrappers.set(id, o);
      if (autoUpgrade && registry.size && tag.includes('-') && registry.has(tag) && !N(50, id)) upgrade(o, registry.get(tag));
      return o;
    }
    o = Object.create((t === 3 ? Text : t === 8 ? Comment : Node).prototype);
    o.__id = id;
    wrappers.set(id, o);
    return o;
  };
  D.path = (id) => N(49, id);

  // Upgrade (and if connected, connect) every custom element in a subtree.
  function react(rootId, connected, force) {
    if (!registry.size || (!force && N(50, rootId))) return;
    for (const id of N(41, rootId, 0)) {
      let el = wrappers.get(id);
      if (!el) { autoUpgrade = false; try { el = wrap(id); } finally { autoUpgrade = true; } }
      if (!el.__ce) { const C = registry.get(N(OP.tag, id)); if (C) upgrade(el, C); }
      else if (connected && el.__ce === 'custom') call(el, 'connectedCallback');
    }
  }
  function customIn(id) {
    if (!registry.size) return [];
    const out = [];
    for (const x of N(41, id, 1)) { const el = wrappers.get(x); if (el && el.__ce === 'custom') out.push(el); }
    return out;
  }

  const NP = Node.prototype;
  const origInsert = NP.insertBefore, origRemoveChild = NP.removeChild, origClone = NP.cloneNode;
  NP.insertBefore = function (c, r) {
    if (!registry.size) return origInsert.call(this, c, r);
    const nodes = c instanceof DocumentFragment ? c.childNodes : [c];
    const gone = nodes.flatMap((n) => customIn(n.__id));
    const out = origInsert.call(this, c, r);
    for (const el of gone) call(el, 'disconnectedCallback');
    const connected = this.isConnected;
    for (const n of nodes) react(n.__id, connected);
    return out;
  };
  NP.appendChild = function (c) {
    if (!c || c.__id === undefined) throw new TypeError("Failed to execute 'appendChild': parameter is not a Node");
    if (c === this || (c.contains && c.contains(this))) throw new Error('HierarchyRequestError');
    return this.insertBefore(c, null);
  };
  NP.removeChild = function (c) {
    const gone = customIn(c.__id);
    origRemoveChild.call(this, c);
    for (const el of gone) call(el, 'disconnectedCallback');
    return c;
  };
  NP.remove = function () { const p = this.parentNode; if (p) p.removeChild(this); };
  NP.cloneNode = function (deep) {
    if (this.nodeType === 9) return this;
    const c = wrap(N(43, this.__id, deep ? 1 : 0));
    if (c) react(c.__id, false, true);
    return c;
  };
  void origClone;
  for (const [proto, key] of [[Element.prototype, 'innerHTML'], [NP, 'textContent']]) {
    const d = Object.getOwnPropertyDescriptor(proto, key);
    Object.defineProperty(proto, key, {
      get: d.get,
      set(v) {
        if (!registry.size || this.nodeType === 3 || this.nodeType === 8) return d.set.call(this, v);
        const gone = this.childNodes.flatMap((n) => customIn(n.__id));
        d.set.call(this, v);
        for (const el of gone) call(el, 'disconnectedCallback');
        const connected = this.isConnected;
        for (const n of this.childNodes) react(n.__id, connected);
      },
      configurable: true,
    });
  }
  Object.defineProperty(DocumentFragment.prototype, 'innerHTML', Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML'));
  const EP = Element.prototype, origSet = EP.setAttribute, origRemoveAttr = EP.removeAttribute;
  EP.setAttribute = function (k, v) {
    const obs = this.__ce === 'custom' && this.constructor.__observed;
    k = String(k).toLowerCase();
    if (!obs || !obs.has(k)) return origSet.call(this, k, v);
    const old = this.getAttribute(k);
    origSet.call(this, k, v);
    call(this, 'attributeChangedCallback', k, old, String(v));
  };
  EP.removeAttribute = function (k) {
    const obs = this.__ce === 'custom' && this.constructor.__observed;
    k = String(k).toLowerCase();
    if (!obs || !obs.has(k)) return origRemoveAttr.call(this, k);
    const old = this.getAttribute(k);
    if (old === null) return;
    origRemoveAttr.call(this, k);
    call(this, 'attributeChangedCallback', k, old, null);
  };

  globalThis.customElements = {
    define(name, C) {
      name = String(name);
      if (registry.has(name)) throw new Error("Failed to execute 'define': the name \"" + name + '" has already been used');
      if (names.has(C)) throw new Error("Failed to execute 'define': this constructor has already been used");
      let obs = [];
      try { obs = C.observedAttributes || []; } catch (e) { report(e); }
      Object.defineProperty(C, '__observed', { value: new Set(Array.from(obs, (a) => String(a).toLowerCase())), configurable: true });
      registry.set(name, C);
      names.set(C, name);
      for (const id of N(41, 0, 0, name)) {
        const el = wrappers.get(id);
        if (!el) wrap(id);
        else if (!el.__ce) upgrade(el, C);
      }
      const w = waiting.get(name);
      if (w) { waiting.delete(name); for (const f of w) f(C); }
    },
    get(name) { return registry.get(String(name)); },
    getName(C) { return names.get(C) || null; },
    whenDefined(name) {
      name = String(name);
      if (registry.has(name)) return Promise.resolve(registry.get(name));
      return new Promise((res) => { const l = waiting.get(name) || []; l.push(res); waiting.set(name, l); });
    },
    upgrade(root) { if (root) react(root.__id, false, true); },
  };
  globalThis.CustomElementRegistry = function CustomElementRegistry() {};

  EP.attachShadow = function (init) {
    const r = wrap(N(45, this.__id));
    r.__mode = (init && init.mode) || 'open';
    return r;
  };
  Object.defineProperty(EP, 'shadowRoot', { get() { const r = wrap(N(46, this.__id, 1)); return r && r.__mode !== 'closed' ? r : null; }, configurable: true });
  Object.defineProperty(EP, 'assignedSlot', { get() { const p = this.parentNode; const r = p && p.shadowRoot; if (!r) return null; const name = this.getAttribute('slot') || ''; return r.querySelectorAll('slot').find((s) => (s.getAttribute('name') || '') === name) || null; }, configurable: true });

  document.createElement = (t) => wrap(N(OP.create, String(t)));
  document.createElementNS = (ns, t) => wrap(N(OP.create, String(t), ns == null ? '' : String(ns)));
  document.createComment = (t) => wrap(N(42, t == null ? '' : String(t)));
  document.importNode = (n, deep) => n.cloneNode(deep);
  document.adoptNode = (n) => { if (n.parentNode) n.remove(); return n; };
  document.createRange = () => ({
    setStart() {}, setEnd() {}, setStartBefore() {}, setEndAfter() {}, selectNode() {}, selectNodeContents() {}, collapse() {}, deleteContents() {},
    getBoundingClientRect: () => ({ x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 }), getClientRects: () => [],
    createContextualFragment(html) { const t = document.createElement('template'); t.innerHTML = html; return t.content; },
  });

  // Inert documents (DOMImplementation): nodes live under a '#document-fragment' root, which
  // makes them inert (op 50), so custom elements in them are not upgraded.
  const noUpgrade = (f) => (...a) => { autoUpgrade = false; try { return f(...a); } finally { autoUpgrade = true; } };
  function inertDocument(title) {
    const root = document.createElement('#document-fragment');
    const html = document.createElement('html'), head = document.createElement('head'), body = document.createElement('body');
    root.appendChild(html);
    html.appendChild(head);
    html.appendChild(body);
    const q = (f) => (...a) => root[f](...a);
    return { nodeType: 9, nodeName: '#document', documentElement: html, head, body, title: title || '', defaultView: null, readyState: 'complete',
      createElement: noUpgrade(document.createElement), createElementNS: noUpgrade(document.createElementNS), createTextNode: document.createTextNode, createComment: document.createComment,
      createDocumentFragment: document.createDocumentFragment, importNode: noUpgrade((n, d) => wrap(N(43, n.__id, d ? 1 : 0))), adoptNode: document.adoptNode,
      createTreeWalker: document.createTreeWalker, createRange: document.createRange, querySelector: q('querySelector'), querySelectorAll: q('querySelectorAll'),
      getElementById: (id) => root.querySelector('#' + CSS.escape(String(id))), getElementsByTagName: q('getElementsByTagName'), addEventListener() {}, removeEventListener() {} };
  }
  document.implementation = { createHTMLDocument: inertDocument, createDocument: () => inertDocument(''), createDocumentType: () => null, hasFeature: () => true };

  EP.attachInternals = function () {
    const el = this;
    return { setFormValue() {}, setValidity() {}, checkValidity: () => true, reportValidity: () => true, states: new Set(), form: null, labels: [], willValidate: false,
      validity: { valid: true }, validationMessage: '', get shadowRoot() { return el.shadowRoot; } };
  };
  globalThis.ElementInternals = globalThis.ElementInternals || function ElementInternals() {};

  // --- TreeWalker / NodeIterator ---------------------------------------------------------
  const NodeFilter = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1, SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_CDATA_SECTION: 8,
    SHOW_PROCESSING_INSTRUCTION: 64, SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512, SHOW_DOCUMENT_FRAGMENT: 1024 };
  class TreeWalker {
    constructor(root, what, filter) { this.root = root; this.whatToShow = what === undefined || what === null ? 0xffffffff : what >>> 0; this.filter = filter || null; this.currentNode = root; }
    _ok(n) {
      if (!(this.whatToShow & (1 << (n.nodeType - 1)))) return 3;
      const f = this.filter;
      if (!f) return 1;
      return typeof f === 'function' ? f(n) : f.acceptNode(n);
    }
    nextNode() {
      let node = this.currentNode, result = 1;
      for (;;) {
        while (result !== 2) {
          const c = node.firstChild;
          if (!c) break;
          node = c;
          result = this._ok(node);
          if (result === 1) return (this.currentNode = node);
        }
        let sib = null;
        for (let t = node; t; t = t.parentNode) {
          if (t === this.root) return null;
          sib = t.nextSibling;
          if (sib) break;
        }
        if (!sib) return null;
        node = sib;
        result = this._ok(node);
        if (result === 1) return (this.currentNode = node);
      }
    }
    previousNode() {
      let node = this.currentNode;
      while (node !== this.root) {
        let sib = node.previousSibling;
        while (sib) {
          node = sib;
          let r = this._ok(node);
          while (r !== 2 && node.lastChild) { node = node.lastChild; r = this._ok(node); }
          if (r === 1) return (this.currentNode = node);
          sib = node.previousSibling;
        }
        if (node === this.root || !node.parentNode) return null;
        node = node.parentNode;
        if (this._ok(node) === 1) return (this.currentNode = node);
      }
      return null;
    }
    parentNode() {
      for (let n = this.currentNode; n && n !== this.root; ) { n = n.parentNode; if (n && this._ok(n) === 1) return (this.currentNode = n); }
      return null;
    }
    firstChild() { for (let n = this.currentNode.firstChild; n; n = n.nextSibling) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
    lastChild() { for (let n = this.currentNode.lastChild; n; n = n.previousSibling) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
    nextSibling() { for (let n = this.currentNode.nextSibling; n; n = n.nextSibling) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
    previousSibling() { for (let n = this.currentNode.previousSibling; n; n = n.previousSibling) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
  }
  document.createTreeWalker = (root, what, filter) => new TreeWalker(root, what, filter);
  document.createNodeIterator = (root, what, filter) => {
    const w = new TreeWalker(root, what, filter);
    let first = true;
    return {
      root,
      nextNode() { if (first) { first = false; if (w._ok(root) === 1) return root; } return w.nextNode(); },
      previousNode() { return w.previousNode(); },
      detach() {},
    };
  };

  class DOMException extends Error {
    constructor(message, name) { super(message); this.name = name || 'Error'; }
  }
  Object.assign(globalThis, { HTMLElement, CharacterData, Comment, DocumentFragment, ShadowRoot, Document, HTMLDocument: Document, NodeFilter, TreeWalker, DOMException: globalThis.DOMException || DOMException });
})();

(function () {
  // Small constructors many sites assume exist.
  if (!globalThis.MessageChannel) {
    class MessagePort {
      constructor() { this.onmessage = null; this.other = null; this._l = []; }
      postMessage(data) { const o = this.other; setTimeout(() => { const ev = { data, target: o }; if (o.onmessage) o.onmessage(ev); for (const f of o._l) f(ev); }, 0); }
      addEventListener(t, f) { if (t === 'message') this._l.push(f); }
      removeEventListener(t, f) { this._l = this._l.filter((x) => x !== f); }
      start() {}
      close() {}
    }
    globalThis.MessageChannel = class MessageChannel {
      constructor() { this.port1 = new MessagePort(); this.port2 = new MessagePort(); this.port1.other = this.port2; this.port2.other = this.port1; }
    };
    globalThis.MessagePort = MessagePort;
  }
  globalThis.postMessage = globalThis.postMessage || function (data) {
    setTimeout(() => globalThis.dispatchEvent && globalThis.dispatchEvent(Object.assign(new Event('message'), { data, source: globalThis, origin: location.origin })), 0);
  };
  globalThis.Image = globalThis.Image || function Image(w, h) {
    const el = document.createElement('img');
    if (w) el.setAttribute('width', w);
    if (h) el.setAttribute('height', h);
    return el;
  };
  globalThis.Audio = globalThis.Audio || function Audio() { return document.createElement('audio'); };
  globalThis.Option = globalThis.Option || function Option(text, value) { const o = document.createElement('option'); o.textContent = text || ''; if (value !== undefined) o.setAttribute('value', value); return o; };
  globalThis.Worker = globalThis.Worker || class Worker { constructor() { this.onmessage = null; } postMessage() {} terminate() {} addEventListener() {} };
  globalThis.BroadcastChannel = globalThis.BroadcastChannel || class BroadcastChannel { postMessage() {} close() {} addEventListener() {} };
  class AbortSignal {
    constructor() { this.aborted = false; this.reason = undefined; this.onabort = null; this._l = []; }
    addEventListener(t, f) { if (t === 'abort') this._l.push(f); }
    removeEventListener(t, f) { this._l = this._l.filter((x) => x !== f); }
    throwIfAborted() { if (this.aborted) throw this.reason; }
    _abort(reason) {
      if (this.aborted) return;
      this.aborted = true;
      this.reason = reason === undefined ? new Error('AbortError') : reason;
      const ev = { type: 'abort', target: this };
      if (typeof this.onabort === 'function') this.onabort(ev);
      for (const f of this._l.slice()) { try { typeof f === 'function' ? f.call(this, ev) : f.handleEvent(ev); } catch (e) { console.error(String(e)); } }
    }
    static abort(reason) { const s = new AbortSignal(); s._abort(reason); return s; }
    static timeout(ms) { const s = new AbortSignal(); setTimeout(() => s._abort(new Error('TimeoutError')), ms); return s; }
    static any(list) { const s = new AbortSignal(); for (const x of list) { if (x.aborted) { s._abort(x.reason); break; } x.addEventListener('abort', () => s._abort(x.reason)); } return s; }
  }
  globalThis.AbortSignal = AbortSignal;
  globalThis.AbortController = class AbortController { constructor() { this.signal = new AbortSignal(); } abort(reason) { this.signal._abort(reason); } };
  globalThis.EventTarget = globalThis.EventTarget || class EventTarget { constructor() { this._l = {}; } addEventListener(t, f) { (this._l[t] = this._l[t] || []).push(f); } removeEventListener(t, f) { this._l[t] = (this._l[t] || []).filter((x) => x !== f); } dispatchEvent(e) { for (const f of this._l[e.type] || []) f.call(this, e); return true; } };
})();

(function () {
  // Legacy event constructors and a no-op canvas, as polyfills (web-animations, Polymer) probe them.
  const E = globalThis.Event.prototype;
  E.initEvent = function (type, bubbles, cancelable) { this.type = type; this.bubbles = !!bubbles; this.cancelable = cancelable !== false; };
  E.composedPath = function () { const p = []; for (let n = this.target; n; n = n.parentNode || n.host) p.push(n); if (p.length && p[p.length - 1] === document) p.push(window); return p; };
  globalThis.CustomEvent.prototype.initCustomEvent = function (type, bubbles, cancelable, detail) { this.initEvent(type, bubbles, cancelable); this.detail = detail; };
  for (const n of ['UIEvent', 'MouseEvent', 'KeyboardEvent', 'FocusEvent', 'PointerEvent', 'TouchEvent', 'WheelEvent', 'InputEvent', 'ErrorEvent', 'PopStateEvent', 'HashChangeEvent', 'MessageEvent', 'ProgressEvent', 'AnimationEvent', 'TransitionEvent', 'PageTransitionEvent', 'StorageEvent']) {
    if (!globalThis[n]) globalThis[n] = class extends globalThis.Event { constructor(type, init) { super(type, init); if (init) for (const k in init) if (!(k in this)) this[k] = init[k]; } };
  }
  document.createEvent = (t) => (/custom/i.test(String(t)) ? new CustomEvent('') : new Event(''));
  const noop = () => {};
  const ctx2d = () => new Proxy({ canvas: null, measureText: (s) => ({ width: String(s).length * 7 }), getImageData: (x, y, w, h) => ({ width: w, height: h, data: new Uint8ClampedArray(Math.max(0, w * h * 4)) }), createLinearGradient: () => ({ addColorStop: noop }), createRadialGradient: () => ({ addColorStop: noop }), createPattern: () => ({}), getLineDash: () => [], isPointInPath: () => false, getTransform: () => ({ a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 }) },
    { get: (o, k) => (k in o ? o[k] : typeof k === 'string' ? noop : undefined), set: (o, k, v) => { o[k] = v; return true; } });
  if (globalThis.HTMLCanvasElement) {
    const C = globalThis.HTMLCanvasElement.prototype;
    C.getContext = function (kind) { if (String(kind) !== '2d') return null; const c = ctx2d(); c.canvas = this; return c; };
    C.toDataURL = () => 'data:,';
    C.toBlob = (cb) => setTimeout(() => cb(null), 0);
    for (const k of ['width', 'height']) Object.defineProperty(C, k, { get() { return Number(this.getAttribute(k)) || (k === 'width' ? 300 : 150); }, set(v) { this.setAttribute(k, v); }, configurable: true });
  }
})();

(function () {
  // performance timeline, CSSStyleSheet (constructable, not adoptable), DOMParser.
  const perf = globalThis.performance;
  const entries = [];
  perf.timeOrigin = Date.now() - perf.now();
  perf.mark = (name, opts) => { const e = { name, entryType: 'mark', startTime: perf.now(), duration: 0, detail: opts && opts.detail }; entries.push(e); return e; };
  perf.measure = (name, a, b) => { const t = (x) => (typeof x === 'string' ? (entries.find((e) => e.name === x) || { startTime: 0 }).startTime : perf.now()); const s = typeof a === 'string' ? t(a) : 0; const e = { name, entryType: 'measure', startTime: s, duration: (b ? t(b) : perf.now()) - s }; entries.push(e); return e; };
  perf.getEntries = () => entries.slice();
  perf.getEntriesByName = (n, ty) => entries.filter((e) => e.name === n && (!ty || e.entryType === ty));
  perf.getEntriesByType = (ty) => entries.filter((e) => e.entryType === ty);
  perf.clearMarks = perf.clearMeasures = perf.clearResourceTimings = (n) => { for (let i = entries.length - 1; i >= 0; i--) if (!n || entries[i].name === n) entries.splice(i, 1); };
  perf.setResourceTimingBufferSize = () => {};
  perf.toJSON = () => ({});
  perf.navigation = perf.navigation || { type: 0 };
  perf.memory = perf.memory || { usedJSHeapSize: 0, totalJSHeapSize: 0, jsHeapSizeLimit: 0 };

  // Constructable sheets cannot be adopted (no adoptedStyleSheets), so constructing one
  // throws: callers (GitHub, Lit) then fall back to <style> elements, which do apply.
  class CSSStyleSheet {
    constructor() { throw new TypeError('constructable stylesheets are not supported'); }
    replaceSync(t) { this._text = String(t); }
    replace(t) { this.replaceSync(t); return Promise.resolve(this); }
    insertRule(r, i) { this.cssRules.splice(i || 0, 0, { cssText: String(r) }); return i || 0; }
    deleteRule(i) { this.cssRules.splice(i, 1); }
  }
  globalThis.CSSStyleSheet = globalThis.CSSStyleSheet || CSSStyleSheet;
  globalThis.StyleSheet = globalThis.StyleSheet || CSSStyleSheet;
  globalThis.CSSRule = globalThis.CSSRule || class CSSRule {};

  globalThis.DOMParser = globalThis.DOMParser || class DOMParser {
    parseFromString(s) {
      const t = document.createElement('template');
      t.innerHTML = String(s);
      const f = t.content;
      return { body: f, head: f, documentElement: f, title: '', querySelector: (q) => f.querySelector(q), querySelectorAll: (q) => f.querySelectorAll(q), getElementById: (id) => f.getElementById(id), getElementsByTagName: (n) => f.getElementsByTagName(n) };
    }
  };
  globalThis.XMLSerializer = globalThis.XMLSerializer || class XMLSerializer { serializeToString(n) { return n.outerHTML || n.textContent || ''; } };
})();

(function () {
  // Window/EventTarget shape, Range, reportError, reflected attributes.
  const ET = globalThis.EventTarget;
  try { Object.setPrototypeOf(globalThis.Node.prototype, ET.prototype); } catch (e) {}
  function Window() { throw new TypeError('Illegal constructor'); }
  Window.prototype = Object.create(ET.prototype, { constructor: { value: Window, writable: true, configurable: true } });
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent']) Window.prototype[k] = globalThis[k];
  try { Object.setPrototypeOf(globalThis, Window.prototype); } catch (e) {}
  globalThis.Window = Window;

  class Range {
    constructor() { this.collapsed = true; this.startContainer = this.endContainer = this.commonAncestorContainer = document; this.startOffset = this.endOffset = 0; }
    setStart(n, o) { this.startContainer = n; this.startOffset = o; }
    setEnd(n, o) { this.endContainer = n; this.endOffset = o; }
    setStartBefore(n) { this.startContainer = n; } setStartAfter(n) { this.startContainer = n; } setEndBefore(n) { this.endContainer = n; } setEndAfter(n) { this.endContainer = n; }
    selectNode(n) { this.startContainer = this.endContainer = n; } selectNodeContents(n) { this.selectNode(n); }
    collapse() {} deleteContents() {} detach() {} cloneRange() { return new Range(); } toString() { return ''; }
    insertNode(n) { const c = this.startContainer; if (c && c.insertBefore) c.insertBefore(n, c.childNodes[this.startOffset] || null); }
    surroundContents(n) { this.insertNode(n); }
    extractContents() { return document.createDocumentFragment(); } cloneContents() { return document.createDocumentFragment(); }
    getBoundingClientRect() { return { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 }; }
    getClientRects() { return []; }
    createContextualFragment(html) { const t = document.createElement('template'); t.innerHTML = html; return t.content; }
    compareBoundaryPoints() { return 0; }
  }
  globalThis.Range = Range;
  globalThis.StaticRange = Range;
  document.createRange = () => new Range();
  globalThis.getSelection = document.getSelection = () => ({ rangeCount: 0, isCollapsed: true, type: 'None', anchorNode: null, focusNode: null, getRangeAt: () => new Range(), removeAllRanges() {}, addRange() {}, collapse() {}, toString: () => '', containsNode: () => false });
  globalThis.Selection = globalThis.Selection || function Selection() {};

  globalThis.reportError = globalThis.reportError || ((e) => {
    console.error(e);
    try { const ev = new Event('error'); ev.error = e; ev.message = String(e && e.message || e); dispatchEvent(ev); } catch (x) {}
  });

  // Reflected string/boolean attributes.
  const EP = globalThis.Element.prototype;
  const str = { type: 'type', name: 'name', placeholder: 'placeholder', alt: 'alt', rel: 'rel', target: 'target', lang: 'lang', dir: 'dir', htmlFor: 'for', action: 'action', method: 'method',
    content: 'content', charset: 'charset', crossOrigin: 'crossorigin', referrerPolicy: 'referrerpolicy', download: 'download', integrity: 'integrity', media: 'media', role: 'role', slot: 'slot',
    srcset: 'srcset', sizes: 'sizes', poster: 'poster', autocomplete: 'autocomplete', inputMode: 'inputmode', enterKeyHint: 'enterkeyhint', loading: 'loading', decoding: 'decoding', accept: 'accept',
    pattern: 'pattern', min: 'min', max: 'max', step: 'step', label: 'label', cite: 'cite', dateTime: 'datetime', nonce: 'nonce', as: 'as', hreflang: 'hreflang', translate: 'translate', draggable: 'draggable', contentEditable: 'contenteditable', accessKey: 'accesskey' };
  for (const [p, a] of Object.entries(str)) {
    const d = Object.getOwnPropertyDescriptor(EP, p);
    if (d && d.set) continue;
    Object.defineProperty(EP, p, { get() { return d && d.get ? d.get.call(this) : this.getAttribute(a) || ''; }, set(v) { this.setAttribute(a, v); }, configurable: true });
  }
  for (const p of ['async', 'defer', 'required', 'readOnly', 'multiple', 'selected', 'autofocus', 'noValidate', 'open', 'controls', 'autoplay', 'loop', 'playsInline', 'inert', 'noModule', 'reversed', 'formNoValidate', 'allowFullscreen', 'isMap', 'indeterminate', 'defaultChecked']) {
    if (Object.getOwnPropertyDescriptor(EP, p)) continue;
    const a = p.toLowerCase();
    Object.defineProperty(EP, p, { get() { return this.hasAttribute(a); }, set(v) { this.toggleAttribute(a, !!v); }, configurable: true });
  }
  for (const p of ['tabIndex', 'width', 'height', 'maxLength', 'minLength', 'size', 'rows', 'cols', 'colSpan', 'rowSpan', 'start', 'span']) {
    if (Object.getOwnPropertyDescriptor(EP, p)) continue;
    const a = p.toLowerCase();
    Object.defineProperty(EP, p, { get() { const v = parseInt(this.getAttribute(a), 10); return isNaN(v) ? (a === 'tabindex' ? -1 : 0) : v; }, set(v) { this.setAttribute(a, v); }, configurable: true });
  }
  const ro = ['name', 'type'];
  for (const p of ro) { const d = Object.getOwnPropertyDescriptor(EP, p); if (d && !d.set) Object.defineProperty(EP, p, { get: d.get, set(v) { this.setAttribute(p, v); }, configurable: true }); }
})();
