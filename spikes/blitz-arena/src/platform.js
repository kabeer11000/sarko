// Web platform APIs layered on prelude.js. Everything lives in the tab's JS heap (arena).
// Fetch, Response, Request and XMLHttpRequest: webstd/fetch.js.
(function () {
  // base64 (https://html.spec.whatwg.org/#atob) on SpiderMonkey's native Uint8Array base64
  // (sites decode megabytes of it); the JS loops only where that is missing.
  const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  const native64 = typeof Uint8Array.fromBase64 === 'function' && typeof Uint8Array.prototype.toBase64 === 'function';
  const badChar = () => new DOMException("The string to be decoded is not correctly encoded.", 'InvalidCharacterError');
  const latin1 = (u8) => { let out = ''; for (let i = 0; i < u8.length; i += 8192) out += String.fromCharCode.apply(null, u8.subarray(i, i + 8192)); return out; };
  globalThis.btoa = globalThis.btoa || ((s) => {
    s = String(s);
    const u8 = new Uint8Array(s.length);
    for (let i = 0; i < s.length; i++) { const c = s.charCodeAt(i); if (c > 255) throw new DOMException("The string to be encoded contains characters outside of the Latin1 range.", 'InvalidCharacterError'); u8[i] = c; }
    if (native64) return u8.toBase64();
    let out = '';
    for (let i = 0; i < u8.length; i += 3) {
      const n = (u8[i] << 16) | ((u8[i + 1] || 0) << 8) | (u8[i + 2] || 0);
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + (i + 1 < u8.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < u8.length ? B64[n & 63] : '=');
    }
    return out;
  });
  globalThis.atob = globalThis.atob || ((s) => {
    s = String(s);
    // What it refuses (missing or odd padding, bad characters) is judged below.
    if (native64) try { return latin1(Uint8Array.fromBase64(s)); } catch (e) {}
    s = s.replace(/[\t\n\f\r ]/g, '');
    if (s.length % 4 === 0) s = s.replace(/==?$/, '');
    if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) throw badChar();
    if (native64) return latin1(Uint8Array.fromBase64(s));
    let out = '';
    for (let i = 0; i < s.length; i += 4) {
      const n = (B64.indexOf(s[i]) << 18) | (B64.indexOf(s[i + 1]) << 12) | ((B64.indexOf(s[i + 2]) & 63) << 6) | (B64.indexOf(s[i + 3]) & 63);
      out += String.fromCharCode((n >> 16) & 255);
      if (s[i + 2] !== undefined) out += String.fromCharCode((n >> 8) & 255);
      if (s[i + 3] !== undefined) out += String.fromCharCode(n & 255);
    }
    return out;
  });
  // Blob: webstd/blob.js.
  globalThis.CSS = globalThis.CSS || { supports: () => true };
})();

(function () {
  // DOM node classes, custom elements and shadow DOM over the Blitz ops (jsdom.rs):
  // 41 custom-element candidates in a subtree, 42 createComment, 43 clone, 44 template
  // contents, 45 attachShadow, 46 host/shadow-root link, 47 isConnected, 48 tree navigation,
  // 49 composed event path, 50 inert (inside template contents).
  const { D, N, OP, B, dropHandler, wrap, idOf, hooks, ClassList } = globalThis.__sarko_dom;
  delete globalThis.__sarko_dom;
  // A child frame's window.frameElement is this document's element, wrapped by this realm.
  Object.defineProperty(globalThis, '__sarko_wrap', { value: wrap });
  // The focused element (Blitz's focus, op 1172 in input/focus.rs) retargeted to `root`, for
  // DocumentOrShadowRoot.activeElement; null while blur/focusout run (the input shim, bridge.rs,
  // counts them): the focus has already left, as in Chromium.
  let blurring = 0;
  const activeIn = (root) => {
    const id = blurring ? 0 : N(1172);
    for (let n = id > 0 ? wrap(id) : null; n;) { const r = n.getRootNode(); if (r === root) return n; n = r && r.host; }
    return null;
  };
  const focused = () => { const id = N(1172); return id > 0 ? wrap(id) : null; };
  Object.defineProperty(globalThis, '__sarko_focus', { value: { activeIn, focused, blur: (d) => { blurring += d; } } });
  const Node = globalThis.Node, Element = globalThis.Element, Text = globalThis.Text;
  // HTML "report an exception"; 3 = js.rs UNCAUGHT (local log), not the page's console.error.
  const report = (e) => { if (globalThis.__sarko_uncaught(e)) N(OP.log, 3, String(e) + (e && e.stack ? '\n' + e.stack : '')); };
  globalThis.reportError = globalThis.reportError || function reportError(e) {
    if (!arguments.length) throw new TypeError("Failed to execute 'reportError': 1 argument required, but only 0 present.");
    report(e);
  };

  const consts = { ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4, PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11,
    ENTITY_REFERENCE_NODE: 5, ENTITY_NODE: 6, NOTATION_NODE: 12, DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32,
    DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16 };
  Object.assign(Node, consts);
  Object.assign(Node.prototype, consts);

  // Tree navigation is native (src/bindings, logical tree through shadow roots).
  Object.defineProperties(Node.prototype, {
    isConnected: { get() { return !!N(47, this.__sarko_id); }, configurable: true },
  });
  Node.prototype.getRootNode = function (opts = undefined) {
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
  // https://dom.spec.whatwg.org/#interface-namednodemap: a snapshot, one per access.
  const mapOf = new WeakMap(); // map -> [element, count]
  class NamedNodeMap {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return mapOf.get(this)[1]; }
    item(index) { return this[index >>> 0] || null; }
    getNamedItem(name) { const el = mapOf.get(this)[0]; return el.getAttributeNode(String(name)); }
    getNamedItemNS(ns, local) { return this.getNamedItem(local); }
    setNamedItem(attr) { return mapOf.get(this)[0].setAttributeNode(attr); }
    setNamedItemNS(attr) { return mapOf.get(this)[0].setAttributeNode(attr); }
    removeNamedItem(name) {
      const a = this.getNamedItem(name);
      if (!a) throw new DOMException("No attribute named '" + name + "'.", 'NotFoundError');
      mapOf.get(this)[0].removeAttributeNode(a);
      return a;
    }
    removeNamedItemNS(ns, local) { return this.removeNamedItem(local); }
  }
  Object.defineProperty(NamedNodeMap.prototype, Symbol.iterator, { value: Array.prototype[Symbol.iterator], writable: true, configurable: true });
  globalThis.NamedNodeMap = NamedNodeMap;
  Object.defineProperty(Element.prototype, 'attributes', {
    get() {
      const map = Object.create(NamedNodeMap.prototype), names = this.getAttributeNames();
      mapOf.set(map, [this, names.length]);
      for (let i = 0; i < names.length; i++) {
        const a = attrNode(this, names[i]);
        map[i] = a;
        if (!(a.name in map)) Object.defineProperty(map, a.name, { value: a, configurable: true }); // named access (jQuery 1.x)
      }
      return map;
    },
    configurable: true,
  });
  // https://dom.spec.whatwg.org/#dom-element-setattributens (native op 930). A name without a
  // namespace or capitals is the plain member's, with its observers and reactions.
  const nsArg = (ns) => (ns == null ? '' : String(ns));
  const nsOp = (el, mode, ns, local, v, prefix) => N(930, el.__sarko_id, mode, ns, local, v, prefix);
  const plain = (ns, local) => !ns && !/[A-Z:]/.test(local);
  // https://dom.spec.whatwg.org/#valid-attribute-local-name and #validate-and-extract
  const ATTR_NAME = /^[^\0\t\n\f\r />=]+$/;
  const extractAttr = (ns, name) => {
    const colon = name.indexOf(':'), prefix = colon < 0 ? '' : name.slice(0, colon), local = name.slice(colon + 1);
    if ((colon >= 0 && !/^[^\0\t\n\f\r />]+$/.test(prefix)) || !ATTR_NAME.test(local)) throw new DOMException("'" + name + "' is not a valid qualified name.", 'InvalidCharacterError');
    const xmlns = prefix === 'xmlns' || name === 'xmlns';
    if ((prefix && !ns) || (prefix === 'xml' && ns !== 'http://www.w3.org/XML/1998/namespace') || xmlns !== (ns === 'http://www.w3.org/2000/xmlns/')) throw new DOMException("'" + name + "' does not fit the namespace '" + ns + "'.", 'NamespaceError');
    return { prefix, local };
  };
  Element.prototype.getAttributeNS = function (ns, k) { return nsOp(this, 0, nsArg(ns), String(k)) ?? null; };
  Element.prototype.hasAttributeNS = function (ns, k) { return nsOp(this, 0, nsArg(ns), String(k)) !== undefined; };
  Element.prototype.setAttributeNS = function (ns, qname, v) {
    if (arguments.length < 3) throw new TypeError("Failed to execute 'setAttributeNS' on 'Element': 3 arguments required.");
    ns = nsArg(ns); qname = String(qname); v = String(v);
    const { prefix, local } = extractAttr(ns, qname);
    if (plain(ns, local)) return void this.setAttribute(local, v);
    const old = nsOp(this, 0, ns, local) ?? null;
    nsOp(this, 1, ns, local, v, prefix);
    hooks.attrNS?.(this, ns, local, old, v);
  };
  Element.prototype.removeAttributeNS = function (ns, k) {
    ns = nsArg(ns); k = String(k);
    const old = nsOp(this, 0, ns, k);
    if (old === undefined) return;
    if (plain(ns, k)) return void this.removeAttribute(k);
    nsOp(this, 2, ns, k);
    hooks.attrNS?.(this, ns, k, old, null);
  };
  Element.prototype.animate = function () { return { finished: Promise.resolve(), cancel() {}, finish() {}, play() {}, pause() {}, addEventListener() {}, onfinish: null }; };
  Element.prototype.getAnimations = function () { return []; };
  Element.prototype.getClientRects = function () { return [this.getBoundingClientRect()]; };
  Element.prototype.scrollTo = Element.prototype.scroll = Element.prototype.scrollBy = function () {};
  // Pointer capture (Pointer Events 3), native: Blitz retargets the pointer's events to the
  // element and fires gotpointercapture / lostpointercapture (op pointerCapture).
  const capture = (el, id, mode) => {
    const r = N(OP.pointerCapture, el.__sarko_id, Number(id), mode);
    if (r === -1) throw new DOMException("Failed to execute 'setPointerCapture': No active pointer with the given id is found.", 'NotFoundError');
    if (r === -2) throw new DOMException("Failed to execute 'setPointerCapture': The element is not connected.", 'InvalidStateError');
    return r === 1;
  };
  Element.prototype.setPointerCapture = function (id) { capture(this, id, 0); };
  Element.prototype.releasePointerCapture = function (id) { capture(this, id, 1); };
  Element.prototype.hasPointerCapture = function (id) { return capture(this, id, 2); };
  // CSSOM View. ponytail: content-visibility:auto boxes off screen count as visible.
  Element.prototype.checkVisibility = function (options = undefined) {
    const o = options || {};
    if (!this.isConnected) return false;
    for (let el = this, p; el; el = p) {
      const s = getComputedStyle(el);
      // (list box options are drawn by their select and have no computed display of their own)
      const listed = el.localName === 'option' || el.localName === 'optgroup';
      if ((s.display === 'none' && (!listed || el.hidden || el.style.display === 'none')) || (el === this && s.display === 'contents')) return false;
      if (el === this && (o.checkVisibilityCSS || o.visibilityProperty) && s.visibility !== 'visible') return false;
      if ((o.checkOpacity || o.opacityProperty) && Number(s.opacity) === 0) return false;
      if (el !== this && el !== document.documentElement && s.contentVisibility === 'hidden') return false;
      p = el.assignedSlot || el.parentElement || (el.parentNode && el.parentNode.host) || null;
      if (!el.assignedSlot && el.parentElement) {
        if (p.shadowRoot) return false; // a light child no slot takes
        if (p.localName === 'details' && !p.open && el !== p.querySelector(':scope > summary')) return false;
      }
    }
    return true;
  };
  Object.defineProperty(Element.prototype, 'outerHTML', {
    get() { const t = this.localName; const at = this.getAttributeNames().map((k) => ' ' + k + '="' + String(this.getAttribute(k)).replace(/&/g, '&amp;').replace(/"/g, '&quot;') + '"').join(''); return '<' + t + at + '>' + this.innerHTML + '</' + t + '>'; },
    set(v) { const p = this.parentNode; if (!p) return; const t = document.createElement('template'); t.innerHTML = v; p.insertBefore(t.content, this); this.remove(); },
    configurable: true,
  });
  for (const k of ['scrollTop', 'scrollLeft']) Object.defineProperty(Element.prototype, k, { get() { return 0; }, set() {}, configurable: true });
  for (const k of ['scrollWidth', 'clientWidth']) Object.defineProperty(Element.prototype, k, { get() { return this.getBoundingClientRect().width; }, configurable: true });
  for (const k of ['scrollHeight', 'clientHeight']) Object.defineProperty(Element.prototype, k, { get() { return this.getBoundingClientRect().height; }, configurable: true });

  const need = (a, n, m) => { if (a.length < n) throw new TypeError("Failed to execute '" + m + "' on 'CharacterData': " + n + " arguments required, but only " + a.length + " present."); };
  class CharacterData extends Node {
    get length() { return this.data.length; }
    appendData(s) { this.data += s; }
    // https://dom.spec.whatwg.org/#concept-cd-replace (offsets in UTF-16 code units).
    substringData(o, c) { need(arguments, 2, "substringData"); const d = this.data; o >>>= 0; c >>>= 0; if (o > d.length) throw new DOMException("The offset is larger than the data length.", "IndexSizeError"); return d.substring(o, o + c); }
    replaceData(o, c, s) { need(arguments, 3, "replaceData"); const d = this.data; o >>>= 0; c >>>= 0; if (o > d.length) throw new DOMException("The offset is larger than the data length.", "IndexSizeError"); this.data = d.slice(0, o) + String(s) + d.slice(o + c); }
    insertData(o, s) { need(arguments, 2, "insertData"); this.replaceData(o, 0, s); }
    deleteData(o, c) { need(arguments, 2, "deleteData"); this.replaceData(o, c, ""); }
    get wholeText() { return this.data; }
  }
  Object.setPrototypeOf(Text.prototype, CharacterData.prototype);
  class Comment extends CharacterData { constructor(...a) { return document.createComment(a[0] === undefined ? '' : a[0]); } }
  class CDATASection extends Text {}
  // A processing instruction is a comment node natively with a target (nodeType 7, nodeName =
  // target). Its attributes are the pseudo-attributes of its data, parsed when asked
  // (https://dom.spec.whatwg.org/#interface-processinginstruction, XML Name and Char).
  const NAME_START = ':A-Z_a-z\\xC0-\\xD6\\xD8-\\xF6\\xF8-\\u02FF\\u0370-\\u037D\\u037F-\\u1FFF\\u200C\\u200D\\u2070-\\u218F\\u2C00-\\u2FEF\\u3001-\\uD7FF\\uF900-\\uFDCF\\uFDF0-\\uFFFD\\u{10000}-\\u{EFFFF}';
  const XML_NAME = '[' + NAME_START + '][' + NAME_START + '\\-.0-9\\xB7\\u0300-\\u036F\\u203F\\u2040]*';
  const NAME_RE = new RegExp('^' + XML_NAME + '$', 'u');
  const NOT_CHAR = /[^\t\n\r -\uD7FF\uE000-\uFFFD\u{10000}-\u{10FFFF}]/u;
  const PSEUDO = new RegExp('[ \\t\\r\\n]*(' + XML_NAME + ')[ \\t\\r\\n]*=[ \\t\\r\\n]*(?:"([^"<]*)"|\'([^\'<]*)\')', 'uy');
  const REFS = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };
  // null: a malformed reference.
  const unref = (v) => {
    let bad = false;
    const out = v.replace(/&(?:#([0-9]+);|#x([0-9a-fA-F]+);|(amp|lt|gt|quot|apos);|)/g, (m, d, h, n) => {
      if (n) return REFS[n];
      const c = d ? parseInt(d, 10) : h ? parseInt(h, 16) : NaN;
      if (!(c <= 0x10FFFF) || NOT_CHAR.test(String.fromCodePoint(c))) { bad = true; return ''; }
      return String.fromCodePoint(c);
    });
    return bad ? null : out;
  };
  const pseudo = (data) => {
    const out = new Map();
    let at = 0;
    while (!/^[ \t\r\n]*$/.test(data.slice(at))) {
      // Attributes are separated by white space.
      if (at && !/^[ \t\r\n]/.test(data.slice(at))) return new Map();
      PSEUDO.lastIndex = at;
      const m = PSEUDO.exec(data);
      if (!m || out.has(m[1])) return new Map();
      const v = unref(m[2] ?? m[3]);
      if (v === null) return new Map();
      out.set(m[1], v);
      at = PSEUDO.lastIndex;
    }
    return out;
  };
  const ESC = { '&': '&amp;', '"': '&quot;', '<': '&lt;', '>': '&gt;' };
  const write = (pi, attrs) => { pi.data = Array.from(attrs, ([n, v]) => n + '="' + v.replace(/[&"<>]/g, (c) => ESC[c]) + '"').join(' '); };
  const piName = (n) => { if (!NAME_RE.test(n)) throw new DOMException("'" + n + "' is not a valid attribute name.", 'InvalidCharacterError'); };
  class ProcessingInstruction extends CharacterData {
    get target() { return this.nodeName; }
    hasAttributes() { return pseudo(this.data).size > 0; }
    getAttributeNames() { return Array.from(pseudo(this.data).keys()); }
    getAttribute(name) { return pseudo(this.data).get(String(name)) ?? null; }
    hasAttribute(name) { return pseudo(this.data).has(String(name)); }
    setAttribute(name, value) {
      name = String(name); value = String(value);
      piName(name);
      if (NOT_CHAR.test(value)) throw new DOMException('The value is not valid.', 'InvalidCharacterError');
      write(this, pseudo(this.data).set(name, value));
    }
    removeAttribute(name) { const a = pseudo(this.data); if (a.delete(String(name))) write(this, a); }
    toggleAttribute(name, force) {
      name = String(name);
      piName(name);
      const a = pseudo(this.data);
      if (a.has(name)) {
        if (force !== undefined && force) return true;
        a.delete(name);
        write(this, a);
        return false;
      }
      if (force !== undefined && !force) return false;
      write(this, a.set(name, ''));
      return true;
    }
  }
  class DocumentType extends Node {
    // __dt: [name, publicId, systemId] (webstd/selection.js createDocumentType).
    get name() { return this.__dt[0]; }
    get publicId() { return this.__dt[1]; }
    get systemId() { return this.__dt[2]; }
  }
  // Attr (https://dom.spec.whatwg.org/#interface-attr): one object per element and name (cached,
  // so getAttributeNode and attributes[i] are the same node); its value reads and writes the
  // owner element's attribute. createAttribute / removed attributes keep their own value.
  // __n is the qualified name; __ns { ns, prefix, local } of one no element holds.
  const attrParts = (a) => {
    const s = a.__el && N(930, a.__el.__sarko_id, 3, '', a.__n);
    if (!s) return a.__ns || { ns: null, prefix: null, local: a.__n };
    const [ns, prefix, local] = s.split('\x1f');
    return { ns: ns || null, prefix: prefix || null, local };
  };
  class Attr extends Node {
    get nodeType() { return 2; }
    get name() { return this.__n; }
    get localName() { return attrParts(this).local; }
    get nodeName() { return this.__n; }
    get namespaceURI() { return attrParts(this).ns; }
    get prefix() { return attrParts(this).prefix; }
    get specified() { return true; }
    get ownerElement() { return this.__el || null; }
    get value() { const el = this.__el; return el ? el.getAttribute(this.__n) ?? '' : this.__v; }
    set value(v) { if (this.__el) this.__el.setAttribute(this.__n, v); else this.__v = String(v); }
    get nodeValue() { return this.value; }
    set nodeValue(v) { this.value = v; }
    get textContent() { return this.value; }
    set textContent(v) { this.value = v; }
    get childNodes() { return []; }
    hasChildNodes() { return false; }
    cloneNode() { const a = makeAttr(this.__n, null, this.value); a.__ns = attrParts(this); return a; }
  }
  const attrNodes = new WeakMap(); // element -> Map(name -> Attr)
  function makeAttr(name, el, v) {
    const a = Object.create(Attr.prototype);
    Object.defineProperties(a, { __n: { value: name }, __el: { value: el, writable: true }, __v: { value: v, writable: true }, __ns: { value: null, writable: true } });
    return a;
  }
  function attrNode(el, name) {
    let m = attrNodes.get(el);
    if (!m) attrNodes.set(el, (m = new Map()));
    let a = m.get(name);
    if (!a || a.__el !== el) m.set(name, (a = makeAttr(name, el, '')));
    return a;
  }
  // The node leaves its element, keeping the value it had.
  function detachAttr(el, name) {
    const m = attrNodes.get(el), a = m && m.get(name);
    if (a) { a.__v = el.getAttribute(name) ?? a.__v; a.__ns = attrParts(a); a.__el = null; m.delete(name); }
    return a;
  }
  const attrName = (el, n) => { n = String(n); return el.namespaceURI === 'http://www.w3.org/1999/xhtml' || el.namespaceURI === undefined ? n.toLowerCase() : n; };
  Element.prototype.getAttributeNode = function (name) { const n = attrName(this, name); return this.hasAttribute(n) ? attrNode(this, n) : null; };
  Element.prototype.getAttributeNodeNS = function (ns, local) { const n = N(930, this.__sarko_id, 4, ns == null ? '' : String(ns), String(local)); return n === undefined ? null : attrNode(this, n); };
  Element.prototype.setAttributeNode = function (attr) {
    if (!(attr instanceof Attr)) throw new TypeError("Failed to execute 'setAttributeNode' on 'Element': parameter 1 is not of type 'Attr'.");
    if (attr.__el && attr.__el !== this) throw new DOMException("Failed to execute 'setAttributeNode' on 'Element': The node provided is an attribute node that is already an attribute of another Element; attribute nodes must be explicitly cloned.", 'InUseAttributeError');
    if (attr.__el === this) return attr;
    // The attribute it replaces is the one with its namespace and local name.
    const p = attrParts(attr), ns = p.ns || '';
    const q = N(930, this.__sarko_id, 4, ns, p.local);
    let old = null;
    if (q !== undefined) {
      const value = N(930, this.__sarko_id, 0, ns, p.local);
      old = attrNode(this, q);
      old.__ns = attrParts(old); old.__v = value; old.__el = null;
      attrNodes.get(this).delete(q);
    }
    if (p.ns) this.setAttributeNS(p.ns, attr.__n, attr.__v); else this.setAttribute(attr.__n, attr.__v);
    attr.__el = this;
    let m = attrNodes.get(this);
    if (!m) attrNodes.set(this, (m = new Map()));
    m.set(attr.__n, attr);
    return old;
  };
  Element.prototype.setAttributeNodeNS = Element.prototype.setAttributeNode;
  Element.prototype.removeAttributeNode = function (attr) {
    if (!(attr instanceof Attr) || attr.__el !== this) throw new DOMException("Failed to execute 'removeAttributeNode' on 'Element': The attribute provided is owned by another element.", 'NotFoundError');
    detachAttr(this, attr.__n);
    this.removeAttribute(attr.__n);
    return attr;
  };
  // https://dom.spec.whatwg.org/#locate-a-namespace and #locate-a-namespace-prefix, over the
  // element's namespace/prefix and its xmlns / xmlns:p attributes.
  const XML_NS = 'http://www.w3.org/XML/1998/namespace', XMLNS_NS = 'http://www.w3.org/2000/xmlns/';
  const prefixOf = (el) => { const q = el.tagName && el.namespaceURI !== 'http://www.w3.org/1999/xhtml' ? String(el.tagName) : ''; const i = q.indexOf(':'); return i > 0 ? q.slice(0, i) : (el.prefix ?? null); };
  const upElement = (n) => (n.nodeType === 1 ? n : n.nodeType === 9 ? n.documentElement : n.nodeType === 2 ? n.ownerElement : n.nodeType === 10 || n.nodeType === 11 ? null : n.parentElement);
  function locateNs(n, prefix) {
    for (let el = upElement(n); el; el = el.parentElement) {
      if (prefix === 'xml') return XML_NS;
      if (prefix === 'xmlns') return XMLNS_NS;
      if (el.namespaceURI != null && prefixOf(el) === prefix) return el.namespaceURI;
      const a = el.getAttribute(prefix === null ? 'xmlns' : 'xmlns:' + prefix);
      if (a !== null) return a === '' ? null : a;
    }
    return null;
  }
  function locatePrefix(n, ns) {
    for (let el = upElement(n); el; el = el.parentElement) {
      const p = prefixOf(el);
      if (el.namespaceURI === ns && p !== null) return p;
      for (const name of el.getAttributeNames()) if (name.startsWith('xmlns:') && el.getAttribute(name) === ns) return name.slice(6);
    }
    return null;
  }
  Node.prototype.lookupNamespaceURI = function (prefix) { prefix = prefix === null || prefix === undefined || prefix === '' ? null : String(prefix); return locateNs(this, prefix); };
  Node.prototype.isDefaultNamespace = function (ns) { ns = ns === null || ns === undefined || ns === '' ? null : String(ns); return locateNs(this, null) === ns; };
  Node.prototype.lookupPrefix = function (ns) { if (ns === null || ns === undefined || ns === '') return null; return locatePrefix(this, String(ns)); };
  Object.assign(globalThis, { CDATASection, ProcessingInstruction, DocumentType, Attr });

  class DocumentFragment extends Node {
    constructor() { return document.createDocumentFragment(); }
    get nodeType() { return 11; }
    get nodeName() { return '#document-fragment'; }
    getElementById(id) { id = String(id); return id ? this.querySelector('#' + CSS.escape(id)) : null; }
  }
  // --- ChildNode / ParentNode mixins (https://dom.spec.whatwg.org/#interface-childnode) ---
  // "Convert nodes into a node": strings become Text nodes; several nodes go in a fragment.
  const isNode = (n) => n !== null && typeof n === 'object' && n.__sarko_id !== undefined;
  const intoNode = (nodes) => {
    const ns = nodes.map((n) => (isNode(n) ? n : document.createTextNode(String(n))));
    if (ns.length === 1) return ns[0];
    const f = document.createDocumentFragment();
    for (const n of ns) f.appendChild(n);
    return f;
  };
  const ChildNode = {
    before(...nodes) {
      const parent = this.parentNode;
      if (!parent) return;
      let prev = this.previousSibling;
      while (prev && nodes.includes(prev)) prev = prev.previousSibling;
      const node = intoNode(nodes);
      parent.insertBefore(node, prev ? prev.nextSibling : parent.firstChild);
    },
    after(...nodes) {
      const parent = this.parentNode;
      if (!parent) return;
      let next = this.nextSibling;
      while (next && nodes.includes(next)) next = next.nextSibling;
      parent.insertBefore(intoNode(nodes), next);
    },
    replaceWith(...nodes) {
      const parent = this.parentNode;
      if (!parent) return;
      let next = this.nextSibling;
      while (next && nodes.includes(next)) next = next.nextSibling;
      const node = intoNode(nodes);
      if (this.parentNode === parent) parent.replaceChild(node, this);
      else parent.insertBefore(node, next);
    },
    remove() { const p = this.parentNode; if (p) p.removeChild(this); },
  };
  const ParentNode = {
    prepend(...nodes) { this.insertBefore(intoNode(nodes), this.firstChild); },
    append(...nodes) { this.appendChild(intoNode(nodes)); },
    replaceChildren(...nodes) {
      const node = intoNode(nodes);
      // textContent = '' is the native replace-all: one MutationRecord for all removals
      // (the document's textContent setter is a no-op, so it removes child by child).
      if (this.nodeType === 9) while (this.firstChild) this.removeChild(this.firstChild);
      else this.textContent = '';
      if (node.nodeType !== 11 || node.firstChild) this.appendChild(node);
    },
  };
  const mixin = (P, M) => { for (const [k, f] of Object.entries(M)) Object.defineProperty(P, k, { value: f, writable: true, enumerable: true, configurable: true }); };
  for (const P of [Element.prototype, CharacterData.prototype, DocumentType.prototype]) mixin(P, ChildNode);
  mixin(Element.prototype, ParentNode); // the document and fragments too (copied below)

  const HTML_NS = 'http://www.w3.org/1999/xhtml';
  // NodeList / HTMLCollection: snapshot Arrays with these prototypes (native results get them
  // through B.setListProtos). Not constructible from script.
  const listItem = function (i) { const v = this[Number(i) >>> 0]; return v === undefined ? null : v; };
  class NodeList extends Array {}
  class HTMLCollection extends Array {}
  for (const C of [NodeList, HTMLCollection]) {
    Object.defineProperty(C, Symbol.species, { get: () => Array, configurable: true });
    Object.defineProperty(C.prototype, 'item', { value: listItem, writable: true, enumerable: true, configurable: true });
  }
  Object.defineProperty(HTMLCollection.prototype, 'namedItem', { value(name) { name = String(name); if (!name) return null; for (const e of this) if (e.id === name || (e.namespaceURI === 'http://www.w3.org/1999/xhtml' && e.getAttribute('name') === name)) return e; return null; }, writable: true, enumerable: true, configurable: true });
  Object.assign(globalThis, { NodeList, HTMLCollection });
  B.setListProtos(NodeList.prototype, HTMLCollection.prototype);
  // Live childNodes / children ([SameObject] live lists, DOM 4.2.10): one Array per node, kept
  // and refilled in place when the node's child list changes (blitz-dom records nodes flagged
  // by op 925; jsdom.rs flush_kids calls __sarko_kids after each DOM op), so a captured list
  // follows the tree (`for (f = div.childNodes; f.length;) frag.appendChild(f[0])`) and reads
  // stay native Array reads. Keyed by reflector: a collected reflector takes its lists along.
  const KIDS = new WeakMap();
  const rawKids = Object.getOwnPropertyDescriptor(Node.prototype, 'childNodes').get;
  const rawEls = Object.getOwnPropertyDescriptor(Element.prototype, 'children').get;
  const kidList = (node, i, raw) => {
    let e = KIDS.get(node);
    if (!e) { e = [null, null]; KIDS.set(node, e); N(925, node.__sarko_id); }
    return e[i] || (e[i] = raw.call(node));
  };
  const refill = (a, raw, node) => {
    if (!a) return;
    const s = raw.call(node);
    a.length = s.length;
    for (let i = 0; i < s.length; i++) a[i] = s[i];
  };
  Object.defineProperty(Node.prototype, 'childNodes', { get() { return kidList(this, 0, rawKids); }, enumerable: true, configurable: true });
  Object.defineProperty(Element.prototype, 'children', { get() { return kidList(this, 1, rawEls); }, enumerable: true, configurable: true });
  // 0: no list left for this node (jsdom.rs stops recording it).
  Object.defineProperty(globalThis, '__sarko_kids', { value(id) { const n = wrap(id), e = KIDS.get(n); if (!e) return 0; refill(e[0], rawKids, n); refill(e[1], rawEls, n); return 1; }, configurable: true });
  // A live HTMLCollection (https://dom.spec.whatwg.org/#concept-collection): `query` recomputes
  // its items when the tree changed since the last read (op 920: the tree change counter), and
  // the collection's named properties follow. The collection is a script Proxy (its handler
  // lives in the arena): indices are answered by the traps and never defined, so making one
  // costs nothing per element (jQuery makes one before every list re-render); names (id, and
  // name for HTML elements) are own non-enumerable values on the target.
  const LIVE = new WeakMap(); // by proxy (methods' `this`) and by target (the traps)
  const items = (s) => {
    const gen = N(920);
    if (s.gen === gen) return s.items;
    s.gen = gen;
    const c = s.c;
    s.items = Array.from(s.query());
    for (const k of s.names) delete c[k];
    s.names = [];
    for (const e of (s.named && s.items.length ? s.named() : s.items)) for (const k of [e.id, e.namespaceURI === HTML_NS ? e.getAttribute('name') : null]) {
      // (an array index is never a name, even past the end)
      if (k && !(k in c) && !(String(k >>> 0) === k && k !== '4294967295')) { Object.defineProperty(c, k, { value: s.group ? s.group(k) : e, configurable: true }); s.names.push(k); }
    }
    return s.items;
  };
  // A property key that is an array index, as a number; -1 for any other key.
  const index = (k) => { if (typeof k !== 'string') return -1; const i = k >>> 0; return '' + i === k && i !== 4294967295 ? i : -1; };
  // The collection behind a target, its items and named properties brought up to date.
  const fresh = (t) => { const s = LIVE.get(t); items(s); return s; };
  // https://webidl.spec.whatwg.org/#es-legacy-platform-objects
  const traps = {
    // (the length getter brings the items up to date itself)
    get(t, k, r) { const i = index(k); if (i >= 0) return fresh(t).items[i]; if (k !== 'length') fresh(t); return Reflect.get(t, k, r); },
    has(t, k) { const i = index(k), s = fresh(t); return i >= 0 ? i < s.items.length : Reflect.has(t, k); },
    getOwnPropertyDescriptor(t, k) {
      const i = index(k), s = fresh(t);
      if (i < 0) return Reflect.getOwnPropertyDescriptor(t, k);
      return i < s.items.length ? { value: s.items[i], writable: false, enumerable: true, configurable: true } : undefined;
    },
    ownKeys(t) { return Array.from(fresh(t).items, (_, i) => String(i)).concat(Reflect.ownKeys(t)); },
    defineProperty(t, k, d) { return index(k) < 0 && Reflect.defineProperty(t, k, d); },
    deleteProperty(t, k) { const i = index(k), s = fresh(t); return i >= 0 ? i >= s.items.length : !s.names.includes(k) && Reflect.deleteProperty(t, k); },
    preventExtensions: () => false,
  };
  Object.defineProperty(HTMLCollection.prototype, 'length', { get() { const s = LIVE.get(this); return s ? items(s).length : 0; }, configurable: true });
  const collection = (query, proto = HTMLCollection.prototype, group, named) => {
    const c = Object.create(proto), p = new Proxy(c, traps);
    const s = { c, query, gen: -1, items: [], names: [], group, named };
    LIVE.set(c, s);
    LIVE.set(p, s);
    items(s);
    return p;
  };
  Object.defineProperty(globalThis, '__sarko_collection', { value: collection, configurable: true });
  Object.defineProperty(globalThis, '__sarko_length', { value: (c) => { const s = LIVE.get(c); return s ? items(s).length : 0; }, configurable: true });

  // HTMLFormControlsCollection, RadioNodeList, HTMLOptionsCollection and the named / indexed
  // getters of <form> and <select> (HTML 4.10.3, 2.6.2).
  class HTMLFormControlsCollection extends HTMLCollection {}
  class HTMLOptionsCollection extends HTMLCollection {}
  class RadioNodeList extends NodeList {
    get value() { const r = Array.prototype.find.call(this, (e) => e.localName === 'input' && e.type === 'radio' && e.checked); return r ? r.getAttribute('value') ?? 'on' : ''; }
    set value(v) { v = String(v); const r = Array.prototype.find.call(this, (e) => e.localName === 'input' && e.type === 'radio' && (e.getAttribute('value') ?? 'on') === v); if (r) r.checked = true; }
  }
  for (const C of [HTMLFormControlsCollection, HTMLOptionsCollection, RadioNodeList]) Object.defineProperty(globalThis, C.name, { value: C, writable: true, configurable: true });
  const radioList = (items) => { const l = new RadioNodeList(); for (let i = 0; i < items.length; i++) l[i] = items[i]; return l; };
  const byName = (list, n) => Array.prototype.filter.call(list, (e) => e.id === n || e.getAttribute('name') === n);
  const oneOrList = (hits) => hits.length > 1 ? radioList(hits) : hits[0] || null;
  Object.defineProperty(HTMLFormControlsCollection.prototype, 'namedItem', { value(n) { n = String(n); return n ? oneOrList(byName(this, n)) : null; }, writable: true, enumerable: true, configurable: true });
  const cache = new WeakMap();
  const once = (node, make) => cache.get(node) || (cache.set(node, make()), cache.get(node));
  const LISTED = 'input,button,select,textarea,fieldset,output,object';
  const controls = (form) => once(form, () => {
    const query = () => (form.isConnected ? form.getRootNode() : form).querySelectorAll(LISTED).filter((e) => e.form === form && !(e.localName === 'input' && e.type === 'image'));
    const c = collection(query, HTMLFormControlsCollection.prototype, (k) => oneOrList(byName(query(), k)));
    return c;
  });
  // A prototype link below HTMLElement.prototype that answers property names nothing else has.
  const exotic = (C, look) => {
    if (!C) return;
    Object.setPrototypeOf(C.prototype, new Proxy(Object.create(Object.getPrototypeOf(C.prototype)), {
      get(t, k, r) { if (typeof k !== 'string' || k in t) return Reflect.get(t, k, r); const v = look(r, k); return v === null ? undefined : v; },
    }));
  };
  // Called once the element classes exist.
  const formCollections = () => {
  const Form = globalThis.HTMLFormElement, Select = globalThis.HTMLSelectElement;
  const own = (C, k, d) => C && Object.defineProperty(C.prototype, k, Object.assign({ configurable: true, enumerable: true }, d));
  own(Form, 'elements', { get() { const c = controls(this); c.length; return c; } }); // reading length refreshes the named properties
  exotic(Form, (form, k) => {
    if (form === Form.prototype || form.__sarko_id === undefined) return null;
    const list = controls(form);
    if (String(k >>> 0) === k) return list[k] ?? null;
    return oneOrList(byName(list, k)) || oneOrList(byName(form.querySelectorAll('img'), k));
  });
  // [SameObject] and live, as select.options (https://html.spec.whatwg.org/#dom-select-selectedoptions).
  const chosen = new WeakMap();
  Object.defineProperty(globalThis.HTMLSelectElement.prototype, 'selectedOptions', {
    get() {
      let c = chosen.get(this);
      // One native call for the whole list: `option.selected` walks the select each time.
      if (!c) chosen.set(this, (c = collection(() => { const on = this.__sarko_chosen(); return Array.from(this.querySelectorAll('option')).filter((o) => on.has(o.__sarko_id)); })));
      return c;
    },
    configurable: true,
  });
  const options = (select) => once(select, () => {
    const c = collection(() => select.querySelectorAll('option'), HTMLOptionsCollection.prototype);
    Object.defineProperties(c, {
      selectedIndex: { get: () => select.selectedIndex, set: (v) => { select.selectedIndex = v; }, configurable: true },
      add: { value: (o, before) => select.add(o, before), writable: true, configurable: true },
      remove: { value: (i) => { const o = select.querySelectorAll('option')[i]; if (o) o.remove(); }, writable: true, configurable: true },
      length: {
        get: () => select.querySelectorAll('option').length,
        set: (n) => {
          const list = select.querySelectorAll('option');
          n = Number(n) >>> 0;
          if (n > 100000) return;
          for (let i = list.length - 1; i >= n; i--) list[i].remove();
          for (let i = list.length; i < n; i++) select.appendChild(document.createElement('option'));
        },
        configurable: true,
      },
    });
    return c;
  });
  own(Select, 'options', { get() { const c = options(this); c.length; return c; } });
  // label.form / legend.form / option.form: the form of the control, fieldset or select.
  const via = (C, find) => own(C, 'form', { get() { const e = find(this); return (e && e.form) || null; } });
  via(globalThis.HTMLLabelElement, (l) => l.control);
  via(globalThis.HTMLLegendElement, (l) => (l.parentNode && l.parentNode.localName === 'fieldset' ? l.parentNode : null));
  via(globalThis.HTMLOptionElement, (o) => o.closest('select'));
  exotic(Select, (select, k) => (String(k >>> 0) === k && select.__sarko_id !== undefined ? select.querySelectorAll('option')[k] ?? null : null));
  };

  // https://dom.spec.whatwg.org/#concept-getelementsbytagname: a qualified name, never a selector.
  // The qualified name (prefix:localName): nodeName uppercases it for HTML elements, localName keeps the case.
  const asciiLower = (s) => s.replace(/[A-Z]+/g, (m) => m.toLowerCase());
  const qualified = (e) => { const n = e.nodeName, l = e.localName; return e.namespaceURI === HTML_NS ? asciiLower(n.slice(0, n.length - l.length)) + l : n; };
  Element.prototype.getElementsByTagName = function (qn) {
    qn = String(qn);
    // A plain name matches like a type selector (native, fast); anything else (prefixes,
    // characters the selector parser rejects) is matched by name.
    // (lowercase only: a type selector is case-insensitive for HTML elements, but other
    // namespaces match the qualified name exactly).
    // (a type selector also matches prefixed elements; the qualified name does not).
    if (/^[a-z][a-z0-9-]*$/.test(qn)) return collection(() => this.querySelectorAll(qn).filter((e) => e.prefix === null), undefined, undefined, () => this.querySelectorAll(qn + '[id],' + qn + '[name]').filter((e) => e.prefix === null));
    if (qn === '*') return collection(() => this.querySelectorAll('*'), undefined, undefined, () => this.querySelectorAll('[id],[name]'));
    const lower = asciiLower(qn);
    return collection(() => this.querySelectorAll('*').filter((e) => (e.namespaceURI === HTML_NS ? qualified(e) === lower : qualified(e) === qn)));
  };
  Element.prototype.getElementsByClassName = function (names) {
    const want = String(names).split(/[\t\n\f\r ]+/).filter(Boolean);
    if (!want.length) return collection(() => []);
    if (want.every((w) => /^-?[A-Za-z_][A-Za-z0-9_-]*$/.test(w))) { const sel = want.map((w) => '.' + w).join(''); return collection(() => this.querySelectorAll(sel), undefined, undefined, () => this.querySelectorAll(sel + '[id],' + sel + '[name]')); }
    return collection(() => this.querySelectorAll('*').filter((e) => { const c = e.classList; return want.every((w) => c.contains(w)); }));
  };
  for (const k of ['children', 'childElementCount', 'firstElementChild', 'lastElementChild', 'querySelector', 'querySelectorAll', 'append', 'prepend', 'replaceChildren', 'getElementsByTagName', 'getElementsByClassName', 'innerHTML']) {
    Object.defineProperty(DocumentFragment.prototype, k, Object.getOwnPropertyDescriptor(Element.prototype, k));
  }
  class ShadowRoot extends DocumentFragment {
    get host() { return wrap(N(46, this.__sarko_id, 0)); }
    get mode() { return this.__mode || 'open'; }
    get activeElement() { return activeIn(this); }
    get delegatesFocus() { return false; }
    get slotAssignment() { return 'named'; }
  }

  // CSSOM View hit testing, native (op fromPoint; Blitz's element_from_point semantics).
  document.elementFromPoint = (x, y) => { const l = N(OP.fromPoint, Number(x), Number(y), 0); return l.length ? wrap(l[0]) : null; };
  document.elementsFromPoint = (x, y) => N(OP.fromPoint, Number(x), Number(y), 1).map(wrap);
  // Both are retargeted against the document or shadow root asked
  // (https://drafts.csswg.org/cssom-view/#dom-document-elementfrompoint,
  // https://dom.spec.whatwg.org/#retarget). A hit on a shadow root itself, or on a slot showing
  // assigned text, was on text whose parent is the host.
  const retarget = (n, context) => {
    if (n instanceof ShadowRoot) n = n.host;
    else if (n.localName === 'slot' && n.getRootNode() instanceof ShadowRoot && n.assignedNodes().length) n = n.getRootNode().host;
    const around = new Set();
    for (let c = context; c; c = c.parentNode || c.host) around.add(c);
    for (let root = n.getRootNode(); root instanceof ShadowRoot && !around.has(root); root = n.getRootNode()) n = root.host;
    return n;
  };
  const elementFromPoint = document.elementFromPoint;
  const elementsFromPoint = document.elementsFromPoint;
  document.elementFromPoint = (x, y) => { const n = elementFromPoint(x, y); return n && retarget(n, document); };
  document.elementsFromPoint = (x, y) => [...new Set(elementsFromPoint(x, y).map((n) => retarget(n, document)))];
  ShadowRoot.prototype.elementFromPoint = function elementFromPoint_(x, y) { const n = elementFromPoint(x, y); return n && retarget(n, this); };
  ShadowRoot.prototype.elementsFromPoint = function elementsFromPoint_(x, y) { return [...new Set(elementsFromPoint(x, y).map((n) => retarget(n, this)))]; };
  // CSSOM View caretPositionFromPoint (op 1107: the text boundary point under x, y) and
  // WebKit's caretRangeFromPoint, which editors use to place the caret on a click.
  // ponytail: points inside shadow trees resolve to the light-tree text only (no shadowRoots
  // option).
  class CaretPosition {
    constructor() { throw new TypeError('Illegal constructor'); }
    get offsetNode() { return this.__n; }
    get offset() { return this.__o; }
    getClientRect() { const r = document.createRange(); r.setStart(this.__n, this.__o); return r.getBoundingClientRect(); }
  }
  const caretAt = (x, y) => { const l = N(1107, Number(x), Number(y)); return l.length ? [wrap(l[0]), l[1]] : null; };
  document.caretPositionFromPoint = (x, y) => {
    const c = caretAt(x, y);
    if (!c) return null;
    const p = Object.create(CaretPosition.prototype);
    Object.defineProperties(p, { __n: { value: c[0] }, __o: { value: c[1] } });
    return p;
  };
  document.caretRangeFromPoint = (x, y) => {
    const c = caretAt(x, y);
    if (!c) return null;
    const r = document.createRange();
    r.setStart(c[0], c[1]);
    r.collapse(true);
    return r;
  };
  globalThis.CaretPosition = CaretPosition;

  // https://dom.spec.whatwg.org/#dom-document-createprocessinginstruction
  document.createProcessingInstruction = function (target, data) {
    if (arguments.length < 2) throw new TypeError("Failed to execute 'createProcessingInstruction' on 'Document': 2 arguments required, but only " + arguments.length + " present.");
    target = String(target); data = String(data);
    if (!NAME_RE.test(target) || data.includes("?>")) throw new DOMException("The target or data is not valid.", "InvalidCharacterError");
    return wrap(N(42, data, target));
  };
  // https://dom.spec.whatwg.org/#concept-getelementsbytagnamens: "*" matches any namespace/name.
  Element.prototype.getElementsByTagNameNS = function (ns, local) {
    ns = ns === null || ns === undefined || ns === "" ? null : String(ns); local = String(local);
    return collection(() => this.querySelectorAll("*").filter((e) => (local === "*" || e.localName === local) && (ns === "*" || e.namespaceURI === ns)));
  };

  // Document is a Node, not an Element (DOM 4.5): it shares only the ParentNode members and the
  // getElementsBy* queries with Element. (Its own members are own properties of `document`.)
  function Document() {
    if (!new.target) throw new TypeError('Illegal constructor');
    return document.implementation.createDocument(null, null, null);
  }
  Document.prototype = Object.create(Node.prototype, { constructor: { value: Document, writable: true, configurable: true } });
  for (const k of ['children', 'childElementCount', 'firstElementChild', 'lastElementChild', 'querySelector', 'querySelectorAll', 'append', 'prepend', 'replaceChildren', 'getElementsByTagName', 'getElementsByTagNameNS', 'getElementsByClassName']) {
    Object.defineProperty(Document.prototype, k, Object.getOwnPropertyDescriptor(Element.prototype, k));
  }
  Object.setPrototypeOf(document, Document.prototype);
  // Attr factories (Attr: near the other node classes above).
  Document.prototype.createAttribute = function (name) {
    name = String(name);
    if (!ATTR_NAME.test(name)) throw new DOMException(`Failed to execute 'createAttribute' on 'Document': The localName provided ('${name}') contains an invalid character.`, 'InvalidCharacterError');
    return makeAttr(this.contentType === 'text/html' || this.contentType === undefined ? name.toLowerCase() : name, null, '');
  };
  Document.prototype.createAttributeNS = function (ns, qname) {
    ns = nsArg(ns); qname = String(qname);
    const { prefix, local } = extractAttr(ns, qname);
    const a = makeAttr(qname, null, '');
    a.__ns = { ns: ns || null, prefix: prefix || null, local };
    return a;
  };

  // --- Custom elements -------------------------------------------------------------------
  const registry = new Map(); // name -> constructor
  const local = new Map(); // customized built-ins: name -> the local name it extends
  let pendingIs = null; // the is value of the element being created (createElement, clone)
  // The definition for an element: autonomous by local name, customized built-in by is value.
  const defFor = (tag, isv) => {
    if (tag.includes('-')) { const C = registry.get(tag); return C && !local.has(tag) ? C : undefined; }
    return isv && local.get(isv) === tag ? registry.get(isv) : undefined;
  };
  const isOf = (el, id) => (el && el.__is) || (local.size ? N(OP.getAttr, id, 'is') : null) || null;
  const names = new Map(); // constructor -> name
  // Customized built-ins whose is value has no attribute (createElement(t, {is}), the
  // constructor, clones): node ids, which op 41's candidate walk (hyphen or is attribute)
  // cannot see. Ids of dropped nodes stay until reused; candidates() checks __is again.
  const isNoAttr = new Set();
  const noAttr = (id) => { isNoAttr.add(id); B.reactive(); }; // the natives cannot see them either
  // Op 41 plus those elements, in tree order: custom element candidates in the composed
  // subtree of rootId (none when `connected` and the root is not connected).
  const candidates = (rootId, connected) => {
    if (!isNoAttr.size && !B.hasCustom(rootId)) return [];
    const ids = N(41, rootId, connected ? 1 : 0);
    if (!isNoAttr.size || (connected && !ids.length && !N(47, rootId))) return ids;
    const seen = new Set(ids);
    let extra = false;
    for (const id of isNoAttr) {
      const el = B.cached(id);
      if (!el || !el.__is || seen.has(id)) continue;
      let p = el;
      while (p && p.__sarko_id !== rootId) p = p.parentNode || (p instanceof ShadowRoot ? p.host : null);
      if (p) { ids.push(id); extra = true; }
    }
    if (!extra) return ids;
    const node = (id) => { const el = B.cached(id); if (el) return el; autoUpgrade = false; try { return wrap(id); } finally { autoUpgrade = true; } };
    return ids.sort((a, b) => (a === b ? 0 : node(a).compareDocumentPosition(node(b)) & 4 ? -1 : 1));
  };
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
        if (new.target.__observed?.size || el.constructor.__observed?.size) B.reactive(el.__sarko_id);
        return el;
      }
      const name = names.get(new.target);
      if (!name) throw new TypeError('Illegal constructor');
      const el = B.reflect(N(OP.create, local.get(name) || name), new.target.prototype);
      if (local.has(name)) { el.__is = name; noAttr(el.__sarko_id); }
      if (new.target.__observed?.size || el.constructor.__observed?.size) B.reactive(el.__sarko_id);
      el.__ce = 'custom';
      N(OP.defined, el.__sarko_id, 1);
      return el;
    }
  }

  // HTMLElement members (prelude.js defines them on its Element class, before this one exists).
  for (const k of ['innerText', 'outerText']) {
    Object.defineProperty(HTMLElement.prototype, k, { ...Object.getOwnPropertyDescriptor(Element.prototype, k), enumerable: true });
    delete Element.prototype[k];
  }

  function upgrade(el, C) {
    if (el.__ce || el.namespaceURI !== 'http://www.w3.org/1999/xhtml') return; // custom elements are HTML elements
    // HTML "upgrade an element" step 5: a definition that disables shadow cannot take a host.
    if (C.__noShadow && N(46, el.__sarko_id, 1) >= 0) { el.__ce = 'failed'; report(new DOMException('Cannot upgrade a shadow host to a custom element that disables shadow.', 'NotSupportedError')); return; }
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
    N(OP.defined, el.__sarko_id, 1); // :defined (native element state)
    const obs = C.__observed;
    if (obs && typeof el.attributeChangedCallback === 'function') {
      for (const a of obs) { const v = el.getAttribute(a); if (v !== null) call(el, 'attributeChangedCallback', a, null, v, null); }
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
    HTMLParagraphElement: ['p'], HTMLHeadingElement: ['h1', 'h2', 'h3', 'h4', 'h5', 'h6'], HTMLBodyElement: ['body'], HTMLFrameSetElement: ['frameset'], HTMLHeadElement: ['head'], HTMLHtmlElement: ['html'],
    HTMLMetaElement: ['meta'], HTMLTableElement: ['table'], HTMLTableRowElement: ['tr'], HTMLTableCellElement: ['td', 'th'], HTMLLabelElement: ['label'], HTMLPreElement: ['pre', 'listing', 'xmp'],
    HTMLBRElement: ['br'], HTMLHRElement: ['hr'], HTMLDialogElement: ['dialog'], HTMLPictureElement: ['picture'], HTMLSourceElement: ['source'], HTMLTitleElement: ['title'],
    HTMLUnknownElement: [], HTMLFieldSetElement: ['fieldset'], HTMLDetailsElement: ['details'], HTMLProgressElement: ['progress'], HTMLObjectElement: ['object'], HTMLEmbedElement: ['embed'], HTMLBaseElement: ['base'], HTMLMeterElement: ['meter'], HTMLLegendElement: ['legend'], HTMLOutputElement: ['output'] };
  for (const [n, tags] of Object.entries(simple)) def(n, tags);
  // The tag -> interface map for bindings/reflect.js (adds the interfaces it lacks).
  formCollections();
  Object.defineProperty(globalThis, '__sarko_tagClass', { value: tagClass, configurable: true });
  const Media = def('HTMLMediaElement', [], class extends HTMLElement {
    play() { return Promise.resolve(); } pause() {} load() {} canPlayType() { return ''; }
    get paused() { return true; } get duration() { return NaN; } get currentTime() { return 0; } set currentTime(v) {}
    get volume() { return 1; } set volume(v) {} get muted() { return this.hasAttribute('muted'); } set muted(v) {}
    get readyState() { return 0; } get buffered() { return { length: 0, start() { return 0; }, end() { return 0; } }; }
  });
  def('HTMLVideoElement', ['video'], class extends Media {});
  def('HTMLAudioElement', ['audio'], class extends Media {});
  def('HTMLTemplateElement', ['template'], class extends HTMLElement { get content() { return wrap(N(44, this.__sarko_id)); } });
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
  // Legacy alias (https://dom.spec.whatwg.org/#dom-element-webkitmatchesselector), the same function.
  Object.defineProperty(Element.prototype, "webkitMatchesSelector", { value: Element.prototype.matches, writable: true, enumerable: true, configurable: true });
  globalThis.SVGSVGElement = class SVGSVGElement extends SVGElement {};
  // SVG 2 geometry interfaces: SVGGraphicsElement > SVGGeometryElement > basic shapes.
  // https://svgwg.org/svg2-draft/types.html#InterfaceSVGGeometryElement; path measurement is
  // native (op svgGeometry, webstd/svg.rs).
  class SVGGraphicsElement extends SVGElement {}
  const noPath = () => new DOMException("The element's path is empty or cannot be measured.", 'InvalidStateError');
  class SVGGeometryElement extends SVGGraphicsElement {
    getTotalLength() { const v = N(OP.svgGeometry, this.__sarko_id, 0, 0); if (v === null) throw noPath(); return v; }
    getPointAtLength(distance) {
      const d = Number(distance);
      if (!Number.isFinite(d)) throw new TypeError("Failed to execute 'getPointAtLength': The provided float value is non-finite.");
      const p = N(OP.svgGeometry, this.__sarko_id, 1, d);
      if (p === null) throw noPath();
      return new DOMPoint(p[0], p[1]);
    }
  }
  globalThis.SVGGraphicsElement = SVGGraphicsElement;
  globalThis.SVGGeometryElement = SVGGeometryElement;
  // Every SVG 2 element interface (https://svgwg.org/svg2-draft/idlindex.html, filter effects,
  // SMIL animation), as [interface, parent, tags]. Chosen by namespace in D.make (svgClass):
  // SVG <a>, <script>, <style> and <title> are not their HTML namesakes. Members beyond the
  // inherited ones come later per interface; until then pages see the right names and chain.
  const svgClass = Object.create(null);
  const svgDef = (name, Parent, tags) => {
    const C = globalThis[name] || { [name]: class extends Parent {} }[name];
    globalThis[name] = C;
    // The tag op may hand back camelCase SVG names lowercased (clipPath -> clippath): both.
    for (const t of tags) svgClass[t] = svgClass[t.toLowerCase()] = C;
    return C;
  };
  // SVGSVGElement was defined above, before SVGGraphicsElement existed: re-parent it.
  svgDef('SVGSVGElement', SVGGraphicsElement, ['svg']);
  Object.setPrototypeOf(globalThis.SVGSVGElement, SVGGraphicsElement);
  Object.setPrototypeOf(globalThis.SVGSVGElement.prototype, SVGGraphicsElement.prototype);
  for (const [name, tag] of [['SVGPathElement', 'path'], ['SVGRectElement', 'rect'], ['SVGCircleElement', 'circle'], ['SVGEllipseElement', 'ellipse'], ['SVGLineElement', 'line'], ['SVGPolylineElement', 'polyline'], ['SVGPolygonElement', 'polygon']]) svgDef(name, SVGGeometryElement, [tag]);
  for (const [name, tag] of [['SVGGElement', 'g'], ['SVGDefsElement', 'defs'], ['SVGUseElement', 'use'], ['SVGAElement', 'a'], ['SVGSwitchElement', 'switch'], ['SVGImageElement', 'image'], ['SVGForeignObjectElement', 'foreignObject']]) svgDef(name, SVGGraphicsElement, [tag]);
  const TextContent = svgDef('SVGTextContentElement', SVGGraphicsElement, []);
  const TextPositioning = svgDef('SVGTextPositioningElement', TextContent, []);
  svgDef('SVGTextElement', TextPositioning, ['text']);
  svgDef('SVGTSpanElement', TextPositioning, ['tspan']);
  svgDef('SVGTextPathElement', TextContent, ['textPath']);
  const Gradient = svgDef('SVGGradientElement', SVGElement, []);
  svgDef('SVGLinearGradientElement', Gradient, ['linearGradient']);
  svgDef('SVGRadialGradientElement', Gradient, ['radialGradient']);
  const Animation = svgDef('SVGAnimationElement', SVGElement, []);
  for (const [name, tag] of [['SVGAnimateElement', 'animate'], ['SVGSetElement', 'set'], ['SVGAnimateMotionElement', 'animateMotion'], ['SVGAnimateTransformElement', 'animateTransform']]) svgDef(name, Animation, [tag]);
  for (const [name, tag] of [['SVGSymbolElement', 'symbol'], ['SVGClipPathElement', 'clipPath'], ['SVGMaskElement', 'mask'], ['SVGPatternElement', 'pattern'], ['SVGMarkerElement', 'marker'], ['SVGStopElement', 'stop'], ['SVGFilterElement', 'filter'], ['SVGTitleElement', 'title'], ['SVGDescElement', 'desc'], ['SVGMetadataElement', 'metadata'], ['SVGStyleElement', 'style'], ['SVGScriptElement', 'script'], ['SVGViewElement', 'view'], ['SVGMPathElement', 'mpath']]) svgDef(name, SVGElement, [tag]);
  // Filter primitives: SVGFE<Name>Element for <fe<Name>>.
  for (const fe of ['Blend', 'ColorMatrix', 'ComponentTransfer', 'Composite', 'ConvolveMatrix', 'DiffuseLighting', 'DisplacementMap', 'DistantLight', 'DropShadow', 'Flood', 'FuncA', 'FuncB', 'FuncG', 'FuncR', 'GaussianBlur', 'Image', 'Merge', 'MergeNode', 'Morphology', 'Offset', 'PointLight', 'SpecularLighting', 'SpotLight', 'Tile', 'Turbulence']) svgDef(`SVGFE${fe}Element`, SVGElement, [`fe${fe}`]);
  const SVG_NS = 'http://www.w3.org/2000/svg';

  let autoUpgrade = true;
  let creating = false; // document.createElement in progress: upgrade at creation
  // HTML elements whose interface is HTMLElement itself (other unlisted names are unknown).
  const PLAIN = new Set(('abbr acronym address article aside b basefont bdi bdo big center cite code dd dfn dt em figcaption figure footer header hgroup i kbd main mark nav nobr noembed noframes noscript plaintext rb rp rt rtc ruby s samp search section small strike strong sub summary sup tt u var wbr').split(' '));
  D.make = (id, t) => {
    let o;
    if (t === 1) {
      const tag = N(OP.tag, id);
      // The namespace (op 63) is asked only for tags SVG has or HTML lacks: SVG elements get
      // their interface, unknown SVG ones SVGElement.
      // ponytail: MathML and other namespaces stay HTMLElement (style, dataset) until MathMLElement exists.
      let C = tag === 'sarko-fragment' || tag === '#document-fragment' ? DocumentFragment : tag === 'sarko-shadow-root' ? ShadowRoot : tagClass[tag];
      if (C === undefined || svgClass[tag] !== undefined) { const ns = N(63, id); C = ns === SVG_NS ? svgClass[tag] || SVGElement : C || (ns === 'http://www.w3.org/1999/xhtml' ? (PLAIN.has(tag) || /^[a-z][^A-Z]*-[^A-Z]*$/.test(tag) ? HTMLElement : globalThis.HTMLUnknownElement) : ns === 'http://www.w3.org/1998/Math/MathML' ? HTMLElement : Element); }
      o = B.reflect(id, C.prototype);
      if (pendingIs !== null) { o.__is = pendingIs; pendingIs = null; noAttr(id); N(OP.defined, id, 0); } // an is value: undefined until upgraded
      // Upgrade when first seen only if created now (createElement) or connected; detached
      // trees and template contents stay undefined until connected (see react()).
      if (autoUpgrade && registry.size && (tag.includes('-') || local.size) && (creating || N(47, id))) { const D2 = defFor(tag, tag.includes('-') ? null : isOf(o, id)); if (D2) upgrade(o, D2); }
      return o;
    }
    return B.reflect(id, (t === 3 ? Text : t === 8 ? Comment : t === 7 ? ProcessingInstruction : Node).prototype);
  };
  D.path = (id) => N(49, id);

  // Upgrade (and if connected, connect) every custom element in the subtrees of `ids`.
  // Insertion upgrades (and connects) custom elements only when the tree is connected (DOM
  // insertion steps); a detached tree or fragment keeps them undefined. `force`: clones and
  // imports into this document, which upgrade at creation (HTML create-an-element).
  // Polymer parses templates in detached fragments of the content's document: upgrading there
  // ran attributeChangedCallback on raw "[[binding]]" attributes (YouTube).
  // Each element's reaction is chosen before any callback runs (DOM "insert" enqueues them all
  // first): a callback that reaches a later element of the tree must not upgrade it early, which
  // connected it a second time when its own turn came.
  function react(ids, connected, force) {
    if (!registry.size || (!force && !connected)) return;
    const work = [];
    for (const root of ids) {
      for (const id of candidates(root, false)) {
        let el = B.cached(id);
        if (!el) { autoUpgrade = false; try { el = wrap(id); } finally { autoUpgrade = true; } }
        if (!el.__ce || (connected && el.__ce === 'custom')) work.push(id, el, el.__ce);
      }
    }
    for (let i = 0; i < work.length; i += 3) {
      const id = work[i], el = work[i + 1];
      if (work[i + 2]) call(el, 'connectedCallback');
      else { const tag = N(OP.tag, id); const C = defFor(tag, tag.includes('-') ? null : isOf(el, id)); if (C) upgrade(el, C); }
    }
  }
  function customIn(id) {
    if (!registry.size) return [];
    const out = [];
    for (const x of candidates(id, true)) { const el = B.cached(x); if (el && el.__ce === 'custom') out.push(el); }
    return out;
  }

  // The hook table (tasks/bindings.md "Hook points"): one entry per [CEReactions] entry point
  // that custom elements or MutationObserver hook. `chain` is the hooked member: the custom
  // element and MutationObserver wrappers (hooks.wrap, in that order) over `base`, which runs the
  // operation (natives: B.raw, one call without the hook check). The generated natives
  // (src/bindings) stay on the prototype and run `chain` themselves when a reaction or a record
  // depends on the change (bindings/hooks.rs `needs`). Boot JS members have none of that: `fast`
  // checks the flag, and sync() puts `fast` or `chain` on the prototype unless the page replaced
  // it. The table, the flag and the hooks live in the JS heap and the realm's RealmDom (tab
  // arena), so they survive hibernation.
  const NP = Node.prototype, EP = Element.prototype;
  const table = new Map(); // 'Interface.member' -> entry
  let hookOn = false;
  const current = (e) => { const d = Object.getOwnPropertyDescriptor(e.proto, e.name); return d && (e.set ? d.set : d.value); };
  const install = (e, f) => { if (e.set) Object.defineProperty(e.proto, e.name, { set: f }); else e.proto[e.name] = f; e.live = f; };
  // `base` given: `fast` is a native hook point; else `fast` is boot JS, wrapped to check the flag.
  function hookPoint(key, proto, name, set, base) {
    const e = { proto, name, set, native: !!base, fast: null, chain: null, live: null };
    const own = current(e);
    if (base) e.fast = own;
    else { base = own; e.fast = function (a) { return hookOn ? e.chain.call(this, a) : own.call(this, a); }; }
    e.chain = base;
    install(e, e.fast);
    table.set(key, e);
  }
  hooks.wrap = (key, f) => { const e = table.get(key); e.chain = f(e.chain); if (hookOn && !e.native && current(e) === e.live) install(e, e.chain); };
  hooks.B = B;
  hooks.ceCall = (el, cb, ...args) => call(el, cb, ...args);
  hooks.observers = () => 0; // MutationObserver registrations (set below)
  const chains = () => { const o = {}; for (const [k, e] of table) o[k] = e.chain; return o; };
  // After the last hooks.wrap (end of boot): the natives also need the hooks while unobserved,
  // for nodes of another document (adopted by the insertBefore chain).
  hooks.register = () => B.observe(registry.size > 0, chains());
  hooks.sync = () => {
    const on = registry.size > 0 || hooks.observers() > 0;
    if (registry.size === 1) B.observe(true, chains());
    if (on === hookOn) return;
    hookOn = on;
    for (const e of table.values()) if (!e.native && current(e) === e.live) install(e, on ? e.chain : e.fast);
  };
  const adopt = globalThis.__sarko_adopt; delete globalThis.__sarko_adopt;
  Object.defineProperty(globalThis, '__sarko_hooks', { value: hooks, configurable: true }); // MutationObserver, below
  {
    const ins = NP.insertBefore, rm = NP.removeChild, setA = EP.setAttribute, rmA = EP.removeAttribute;
    const text = Object.getOwnPropertyDescriptor(NP, 'textContent').set;
    // A node of another document is adopted (copied in) first: the natives send it here.
    // Fixed arities on the common path (no spread); the natives check the argument count.
    hookPoint('Node.insertBefore', NP, 'insertBefore', false, function (c, r) { return arguments.length === 2 ? B.raw(ins, this, adopt(c), r) : B.raw(ins, this, adopt(c), ...Array.prototype.slice.call(arguments, 1)); });
    // appendChild runs the insertBefore chain, never a member the page replaced (DOM: append
    // does not call insertBefore; DevTools overrides both and threw).
    hookPoint('Node.appendChild', NP, 'appendChild', false, function (c) { return table.get('Node.insertBefore').chain.call(this, c, null); });
    hookPoint('Node.removeChild', NP, 'removeChild', false, function (c) { return arguments.length === 1 ? B.raw(rm, this, c) : B.raw(rm, this, ...arguments); });
    hookPoint('Node.textContent', NP, 'textContent', true, function (v) { B.raw(text, this, v); });
    // Changes of `on<type>` attributes always come here (hooks.rs `needs`).
    const handlerAttr = (el, k, set) => { if (typeof k === 'string' && /^on/i.test(k)) dropHandler(el, k, set); };
    hookPoint('Element.setAttribute', EP, 'setAttribute', false, function (k, v) { handlerAttr(this, k, true); return arguments.length === 2 ? B.raw(setA, this, k, v) : B.raw(setA, this, ...arguments); });
    D.attrWatched = B.watched;
    D.fastSetAttr = table.get('Element.setAttribute').fast; // webstd/dom.js inline style native path
    hookPoint('Element.removeAttribute', EP, 'removeAttribute', false, function (k) { handlerAttr(this, k, false); return arguments.length === 1 ? B.raw(rmA, this, k) : B.raw(rmA, this, ...arguments); });
    hookPoint('Element.id', EP, 'id', true, function (v) { this.setAttribute('id', v); });
    hookPoint('Element.className', EP, 'className', true, function (v) { this.setAttribute('class', v); });
    hookPoint('Element.innerHTML', EP, 'innerHTML', true); // boot JS (prelude.js)
  }

  let moving = false; // moveBefore in progress: it runs the move reactions itself
  hooks.wrap('Node.insertBefore', (origInsert) => function (c, r) {
    if (!registry.size || moving) return origInsert.call(this, c, r);
    c = adopt(c);
    // Nothing to upgrade, connect or disconnect: skip the walks and arrays below.
    if (!isNoAttr.size && c && !B.hasCustom(c.__sarko_id)) return origInsert.call(this, c, r);
    const nodes = c instanceof DocumentFragment ? Array.from(c.childNodes) : [c]; // (a live list empties on insert)
    const gone = nodes.flatMap((n) => customIn(n.__sarko_id));
    const out = origInsert.call(this, c, r);
    for (const el of gone) call(el, 'disconnectedCallback');
    react(nodes.map((n) => n.__sarko_id), this.isConnected);
    return out;
  });
  hooks.wrap('Node.appendChild', () => function (c) {
    if (!c || c.__sarko_id === undefined) throw new TypeError("Failed to execute 'appendChild' on 'Node': parameter 1 is not of type 'Node'.");
    return table.get('Node.insertBefore').chain.call(this, c, null);
  });
  hooks.wrap('Node.removeChild', (origRemoveChild) => function (c) {
    const gone = registry.size && c ? customIn(c.__sarko_id) : [];
    const out = origRemoveChild.call(this, c);
    for (const el of gone) call(el, 'disconnectedCallback');
    return out;
  });
  NP.remove = function () { const p = this.parentNode; if (p) p.removeChild(this); };
  // https://dom.spec.whatwg.org/#dom-parentnode-movebefore: "move" keeps the node's state, so
  // custom elements get connectedMoveCallback (or disconnected + connected when it is not
  // defined) once, in tree order, instead of the removal and insertion reactions.
  // ponytail: the tree change itself is the native insertion (live ranges and mutation records
  // as for insertBefore); state the native removal steps reset (focus) is not kept yet.
  const moveBefore = function moveBefore(node, child) {
    const fail = (why, name) => new DOMException("Failed to execute 'moveBefore' on '" + (this.nodeType === 9 ? 'Document' : this.nodeType === 11 ? 'DocumentFragment' : 'Element') + "': " + why, name);
    if (arguments.length < 2) throw new TypeError("Failed to execute 'moveBefore': 2 arguments required, but only " + arguments.length + ' present.');
    if (!isNode(node)) throw new TypeError("Failed to execute 'moveBefore': parameter 1 is not of type 'Node'.");
    if (child === undefined) child = null;
    if (child !== null && !isNode(child)) throw new TypeError("Failed to execute 'moveBefore': parameter 2 is not of type 'Node'.");
    const ref = child === node ? node.nextSibling : child;
    if (this.getRootNode({ composed: true }) !== node.getRootNode({ composed: true })) throw fail('The new parent and the node are not in the same tree.', 'HierarchyRequestError');
    for (let p = this; p; p = p.parentNode || (p instanceof ShadowRoot ? p.host : null)) if (p === node) throw fail('The new child element contains the parent.', 'HierarchyRequestError');
    if (child !== null && child.parentNode !== this) throw fail('The node before which the new node is to be moved is not a child of this node.', 'NotFoundError');
    const t = node.nodeType;
    if (t !== 1 && t !== 3 && t !== 4 && t !== 7 && t !== 8) throw fail('The node to be moved is not an Element or CharacterData node.', 'HierarchyRequestError');
    if (this.nodeType === 9) {
      if (t === 3) throw fail("Nodes of type '#text' may not be moved inside nodes of type '#document'.", 'HierarchyRequestError');
      if (t === 1) {
        let bad = this.childNodes.some((c) => c.nodeType === 1) || (child !== null && child.nodeType === 10);
        for (let c = child; c && !bad; c = c.nextSibling) bad = c.nodeType === 10;
        if (bad) throw fail('Only one element and one doctype are allowed on a document.', 'HierarchyRequestError');
      }
    }
    const els = registry.size && this.isConnected ? customIn(node.__sarko_id) : [];
    moving = true;
    try { this.insertBefore(node, ref); } finally { moving = false; }
    for (const el of els) {
      if (typeof el.connectedMoveCallback === 'function') call(el, 'connectedMoveCallback');
      else { call(el, 'disconnectedCallback'); call(el, 'connectedCallback'); }
    }
  };
  for (const P of [EP, DocumentFragment.prototype, Document.prototype]) Object.defineProperty(P, 'moveBefore', { value: moveBefore, writable: true, enumerable: true, configurable: true });
  NP.cloneNode = function (deep = undefined) {
    if (this.nodeType === 9) return this;
    const inert = N(50, this.__sarko_id); // a clone stays in the template contents' inert document
    pendingIs = this.__is || null; // HTML clone: the copy keeps the is value
    const c = wrap(N(43, this.__sarko_id, deep ? 1 : 0));
    pendingIs = null;
    if (c && this.__ind) c.indeterminate = true; // HTML input cloning steps (the root only)
    // A copy of a made document's node (DOMParser, createDocument) stays that document's.
    if (c && inert) { const d = this.ownerDocument; if (d && d !== document && d !== templateDoc) owner.set(c, d); }
    if (c && !inert) {
      // A customized built-in copy has no is attribute to be found by: upgrade it directly.
      if (c.__is && !c.__ce) { const C = defFor(c.localName, c.__is); if (C) upgrade(c, C); }
      react([c.__sarko_id], false, true);
    }
    return c;
  };
  for (const key of ['Element.innerHTML', 'Node.textContent']) {
    hooks.wrap(key, (set) => function (v) {
      // (logical children: a slot's fallback while nodes are assigned to it, too)
      const custom = () => isNoAttr.size > 0 || B.hasCustomBelow(this.__sarko_id);
      if (!registry.size || this.nodeType === 3 || this.nodeType === 7 || this.nodeType === 8) return set.call(this, v);
      const gone = custom() ? this.childNodes.flatMap((n) => customIn(n.__sarko_id)) : [];
      set.call(this, v);
      for (const el of gone) call(el, 'disconnectedCallback');
      if (!custom()) return;
      autoUpgrade = false; // (listing the children would upgrade them: react() does, once)
      let kids;
      try { kids = Array.from(this.childNodes, (n) => n.__sarko_id); } finally { autoUpgrade = true; }
      react(kids, this.isConnected);
    });
  }
  // The same accessor (its fast setter runs the Element.innerHTML chain while observed).
  Object.defineProperty(DocumentFragment.prototype, 'innerHTML', Object.getOwnPropertyDescriptor(EP, 'innerHTML'));
  hooks.wrap('Element.setAttribute', (origSet) => function (k, v) {
    const obs = this.__ce === 'custom' && this.constructor.__observed;
    if (!obs) return origSet.call(this, k, v);
    k = Element.__attrKey(this, k);
    if (!obs.has(k)) return origSet.call(this, k, v);
    const old = this.getAttribute(k);
    origSet.call(this, k, v);
    call(this, 'attributeChangedCallback', k, old, String(v), null);
  });
  hooks.wrap('Element.removeAttribute', (origRemoveAttr) => function (k) {
    const obs = this.__ce === 'custom' && this.constructor.__observed;
    if (!obs) return origRemoveAttr.call(this, k);
    k = Element.__attrKey(this, k);
    if (!obs.has(k)) return origRemoveAttr.call(this, k);
    const old = this.getAttribute(k);
    if (old === null) return;
    origRemoveAttr.call(this, k);
    call(this, 'attributeChangedCallback', k, old, null, null);
  });

  // https://html.spec.whatwg.org/multipage/custom-elements.html#dom-customelementregistry-define
  const ceErr = (msg, name) => new DOMException("Failed to execute 'define' on 'CustomElementRegistry': " + msg, name);
  // Through a proxy: IsConstructor must not read C.prototype (define's getters are observable).
  const isCtor = (C) => { try { Reflect.construct(new Proxy(C, { construct: () => ({}) }), []); return true; } catch (e) { return false; } };
  const seq = (v, what) => {
    if (v === undefined) return [];
    if (v === null || typeof v !== 'object' || typeof v[Symbol.iterator] !== 'function') throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': " + what + ' is not iterable.');
    return Array.from(v, String);
  };
  let defining = false;
  hooks.ceDisablesShadow = (el) => { const C = defFor(el.localName, isOf(el, el.__sarko_id)); return !!(C && C.__noShadow); };
  globalThis.customElements = {
    define(name, C, options) {
      if (typeof C !== 'function' || !isCtor(C)) throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': parameter 2 is not a constructor.");
      name = String(name);
      if (!N(904, name)) throw ceErr('"' + name + '" is not a valid custom element name', 'SyntaxError');
      if (registry.has(name)) throw ceErr('the name "' + name + '" has already been used with this registry', 'NotSupportedError');
      if (names.has(C)) throw ceErr('this constructor has already been used with this registry', 'NotSupportedError');
      const ext = options && options.extends;
      let extend = null;
      if (ext !== undefined && ext !== null) {
        extend = String(ext);
        if (N(904, extend) || document.createElement(extend) instanceof globalThis.HTMLUnknownElement) throw ceErr('"' + ext + '" is not a valid local name to extend', 'NotSupportedError');
      }
      if (defining) throw ceErr('this registry is already defining an element', 'NotSupportedError');
      defining = true;
      let obs = [], disabled = [], formAssociated = false;
      try {
        const proto = C.prototype;
        if (proto === null || (typeof proto !== 'object' && typeof proto !== 'function')) throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': The prototype is not an object.");
        let changed;
        for (const k of ['connectedCallback', 'disconnectedCallback', 'connectedMoveCallback', 'adoptedCallback', 'attributeChangedCallback']) {
          const f = proto[k];
          if (f !== undefined && typeof f !== 'function') throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': The '" + k + "' property on the prototype is not a function.");
          if (k === 'attributeChangedCallback') changed = f;
        }
        if (changed !== undefined) obs = seq(C.observedAttributes, 'observedAttributes');
        disabled = seq(C.disabledFeatures, 'disabledFeatures');
        formAssociated = !!C.formAssociated;
        if (formAssociated) {
          for (const k of ['formAssociatedCallback', 'formResetCallback', 'formDisabledCallback', 'formStateRestoreCallback']) {
            const f = proto[k];
            if (f !== undefined && typeof f !== 'function') throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': The '" + k + "' property on the prototype is not a function.");
          }
        }
      } finally {
        defining = false;
      }
      Object.defineProperty(C, '__observed', { value: new Set(obs), configurable: true });
      Object.defineProperty(C, '__noShadow', { value: disabled.includes('shadow'), configurable: true });
      Object.defineProperty(C, '__noInternals', { value: disabled.includes('internals'), configurable: true });
      Object.defineProperty(C, '__face', { value: formAssociated, configurable: true });
      registry.set(name, C);
      names.set(C, name);
      hooks.sync(); // the realm's first definition: hook points start running reactions
      if (extend) { local.set(name, extend); Object.defineProperty(C, '__local', { value: extend, configurable: true }); }
      for (const id of N(41, 0, 0, extend || name)) {
        const el = B.cached(id);
        if (extend && isOf(el, id) !== name) continue;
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
      if (!N(904, name)) return Promise.reject(new DOMException("Failed to execute 'whenDefined' on 'CustomElementRegistry': \"" + name + '" is not a valid custom element name', 'SyntaxError'));
      if (registry.has(name)) return Promise.resolve(registry.get(name));
      return new Promise((res) => { const l = waiting.get(name) || []; l.push(res); waiting.set(name, l); });
    },
    upgrade(root) { if (root) react([root.__sarko_id], false, true); },
    // The global registry is already that of every node of this document.
    initialize(root) {
      if (!root || root.nodeType === undefined) throw new TypeError("Failed to execute 'initialize' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.");
      if (root.nodeType === 9 || root.ownerDocument !== document) throw new DOMException("Failed to execute 'initialize' on 'CustomElementRegistry': the global registry cannot initialize this root.", 'NotSupportedError');
    },
  };
  // DOM: the registry of a node is the global one in this document, none in any other
  // (createHTMLDocument, template contents). Scoped registries do not exist yet.
  const registryOf = { configurable: true, enumerable: true, get() { return (this.nodeType === 9 ? this : this.ownerDocument) === document ? globalThis.customElements : null; } };
  // The members belong to the interface's prototype; only the global registry exists.
  {
    const Registry = function CustomElementRegistry() { throw new TypeError('Scoped custom element registries are not supported'); };
    const members = Object.getOwnPropertyDescriptors(globalThis.customElements);
    for (const k in members) { members[k].enumerable = true; delete globalThis.customElements[k]; }
    Object.defineProperties(Registry.prototype, members);
    Object.defineProperty(Registry.prototype, Symbol.toStringTag, { value: 'CustomElementRegistry', configurable: true });
    Object.setPrototypeOf(globalThis.customElements, Registry.prototype);
    globalThis.CustomElementRegistry = Registry;
  }
  for (const P of [EP, ShadowRoot.prototype, Document.prototype]) Object.defineProperty(P, 'customElementRegistry', registryOf);

  EP.attachShadow = function (init) {
    const r = wrap(N(45, this.__sarko_id));
    r.__mode = (init && init.mode) || 'open';
    return r;
  };
  Object.defineProperty(EP, 'shadowRoot', { get() { const r = wrap(N(46, this.__sarko_id, 1)); return r && r.__mode !== 'closed' ? r : null; }, configurable: true });
  Object.defineProperty(EP, 'assignedSlot', { get() { const p = this.parentNode; const r = p && p.shadowRoot; if (!r) return null; const name = this.getAttribute('slot') || ''; return r.querySelectorAll('slot').find((s) => (s.getAttribute('name') || '') === name) || null; }, configurable: true });

  const created = (id) => { creating = true; try { return wrap(id); } finally { creating = false; } };
  // ElementCreationOptions { is }: the is value of a customized built-in.
  const isOpt = (o) => (o !== null && typeof o === 'object' && o.is !== undefined ? String(o.is) : null);
  document.createElement = (t, o) => { t = String(t); if (!validName.test(t) && t !== '#document-fragment' && t !== '#fragment') throw new DOMException("Failed to execute 'createElement' on 'Document': The tag name provided ('" + t + "') is not a valid name.", 'InvalidCharacterError'); pendingIs = isOpt(o); try { return created(N(OP.create, t)); } finally { pendingIs = null; } };
  // https://dom.spec.whatwg.org/#validate-and-extract (element names)
  const XMLNS = 'http://www.w3.org/2000/xmlns/';
  const validName = /^(?:[A-Za-z][^\0\t\n\f\r />]*|[:_\u0080-\u{10ffff}][A-Za-z0-9\-.:_\u0080-\u{10ffff}]*)$/u;
  const checkName = (ns, name) => {
    const colon = name.indexOf(':'), prefix = colon < 0 ? null : name.slice(0, colon);
    if ((prefix !== null && !/^[^\0\t\n\f\r />]+$/.test(prefix)) || !validName.test(name.slice(colon + 1))) throw new DOMException("'" + name + "' is not a valid qualified name.", 'InvalidCharacterError');
    const xmlns = prefix === 'xmlns' || name === 'xmlns';
    if ((prefix !== null && !ns) || (prefix === 'xml' && ns !== 'http://www.w3.org/XML/1998/namespace') || xmlns !== (ns === XMLNS)) throw new DOMException("'" + name + "' does not fit the namespace '" + ns + "'.", 'NamespaceError');
  };
  document.createElementNS = (ns, t, o) => { checkName(ns == null ? '' : String(ns), String(t)); pendingIs = ns === 'http://www.w3.org/1999/xhtml' ? isOpt(o) : null; // definitions are HTML-only
    try { return created(N(OP.create, String(t), ns == null ? '' : String(ns))); } finally { pendingIs = null; } };
  document.createComment = (t) => wrap(N(42, t == null ? '' : String(t)));
  // Importing into this document upgrades the copies (template stamping), even from inert contents.
  document.importNode = (n, deep) => { const c = wrap(N(43, n.__sarko_id, deep ? 1 : 0)); if (c) react([c.__sarko_id], false, true); return c; };
  document.adoptNode = (n) => {
    if (n && n.nodeType === 9) throw new DOMException("Failed to execute 'adoptNode' on 'Document': The node provided is a document, which may not be adopted.", 'NotSupportedError');
    if (globalThis.ShadowRoot && n instanceof globalThis.ShadowRoot) throw new DOMException("Failed to execute 'adoptNode' on 'Document': The node provided is a shadow root, which may not be adopted.", 'HierarchyRequestError');
    if (n.parentNode) n.remove();
    // A node adopted here no longer belongs to the document that made it.
    const owner = madeOwner;
    owner.delete(n);
    if (n.querySelectorAll) n.querySelectorAll('*').forEach((e) => owner.delete(e));
    return n;
  };
  document.createRange = () => ({
    setStart() {}, setEnd() {}, setStartBefore() {}, setEndAfter() {}, selectNode() {}, selectNodeContents() {}, collapse() {}, deleteContents() {},
    getBoundingClientRect: () => ({ x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 }), getClientRects: () => [],
    createContextualFragment(html) { const t = document.createElement('template'); t.innerHTML = html; return t.content; },
  });

  // Inert documents (DOMImplementation): nodes live under a '#document-fragment' root, which
  // makes them inert (op 50), so custom elements in them are not upgraded.
  const noUpgrade = (f) => (...a) => { autoUpgrade = false; try { return f(...a); } finally { autoUpgrade = true; } };
  // Elements made by an inert document: their URL queries are UTF-8 (`urlOf` below).
  const inertEls = new WeakSet();
  Object.defineProperty(globalThis, '__sarko_inert', { value: inertEls });
  // (webstd/selection.js dresses the root as the Document; it finds it via documentElement.)
  // `parsed`: [root, quirks] of a whole document parsed natively (Document.parseHTMLUnsafe).
  // Taken at boot: conform-last.js later puts brand checks on Document's members, and the
  // literal below calls them with itself as `this`.
  const own = { createElement: document.createElement, createElementNS: document.createElementNS, createTextNode: document.createTextNode, createComment: document.createComment,
    createProcessingInstruction: document.createProcessingInstruction, createDocumentFragment: document.createDocumentFragment, adoptNode: document.adoptNode,
    createTreeWalker: (r, w, f) => document.createTreeWalker(r, w, f), createRange: () => document.createRange() };
  function inertDocument(title, parsed) {
    const mk = noUpgrade(own.createElement);
    let root, html, head, body;
    if (parsed) {
      N(1197, parsed[0]); // wpt-html: scripting is disabled, its scripts never run (src/html)
      root = wrap(parsed[0]);
      html = root.firstElementChild;
      head = html && html.querySelector(':scope > head');
      body = html && html.querySelector(':scope > body');
    } else {
      root = own.createElement.call(document, '#document-fragment');
      html = own.createElement.call(document, 'html'); head = own.createElement.call(document, 'head'); body = own.createElement.call(document, 'body');
      root.appendChild(html);
      html.appendChild(head);
      html.appendChild(body);
    }
    const q = (f) => (...a) => root[f](...a);
    return { root, nodeType: 9, nodeName: '#document', documentElement: html, head, body, title: title || '', defaultView: null, readyState: 'complete',
      contentType: 'text/html', compatMode: parsed && parsed[1] ? 'BackCompat' : 'CSS1Compat', URL: 'about:blank', documentURI: 'about:blank', location: null, characterSet: 'UTF-8', charset: 'UTF-8', inputEncoding: 'UTF-8',
      createElement(...a) { const e = mk.apply(this, a); inertEls.add(e); return e; }, createElementNS: noUpgrade(own.createElementNS), createTextNode: own.createTextNode, createComment: own.createComment,
      createProcessingInstruction: own.createProcessingInstruction, createDocumentFragment: own.createDocumentFragment, importNode: noUpgrade((n, d) => wrap(N(43, n.__sarko_id, d ? 1 : 0))), adoptNode: own.adoptNode,
      createTreeWalker: own.createTreeWalker, createNodeIterator: (r, w, f) => document.createNodeIterator(r, w, f), createRange: own.createRange, querySelector: q('querySelector'), querySelectorAll: q('querySelectorAll'),
      getElementById: (id) => root.querySelector('#' + CSS.escape(String(id))), getElementsByTagName: q('getElementsByTagName'), addEventListener() {}, removeEventListener() {} };
  }
  hooks.inertDocument = inertDocument; // webstd/shadow.js: Document.parseHTMLUnsafe
  document.implementation = { createHTMLDocument: (t) => inertDocument(t), createDocument: () => inertDocument(''), createDocumentType: () => null, hasFeature: () => true };

  // document.all: an IsHTMLDDA object made by the engine (falsy, typeof "undefined", but not
  // undefined), with the HTMLAllCollection surface over the live document. polymer-resin tests
  // `value !== document.all`; with document.all undefined every undefined binding value was
  // replaced by "zClosurez" (YouTube's search results stayed hidden).
  // ponytail: no indexed access (document.all[0]); item(i) covers it.
  if (typeof globalThis.__sarko_htmldda === 'function') {
    const all = globalThis.__sarko_htmldda();
    const els = () => document.getElementsByTagName('*');
    Object.defineProperties(all, {
      length: { get: () => els().length },
      namedItem: { value: (n) => document.getElementById(String(n)) || document.querySelector('[name="' + CSS.escape(String(n)) + '"]') },
      item: { value: (i) => (typeof i === 'number' ? els()[i] || null : all.namedItem(i)) },
    });
    Object.defineProperty(document, 'all', { value: all, configurable: true, enumerable: true });
  }
  delete globalThis.__sarko_htmldda;

  // Template contents belong to the template's inert document (HTML "appropriate template
  // contents owner document"): elements made through it are never upgraded. Polymer turns
  // <template is="dom-repeat" items="[[...]]"> into t.ownerDocument.createElement('dom-repeat')
  // and copies the binding attributes onto it; with the main document as owner that element
  // was upgraded and decoded "[[...]]" as data (YouTube result lists).
  let templateDoc = null;
  let madeOwner;
  // Nodes made by a made document (webstd/selection.js fills this): their document while they
  // are in no document's tree.
  const owner = new WeakMap();
  madeOwner = owner; // selection.js removes the global; adoptNode still needs the map
  Object.defineProperty(globalThis, '__sarko_owner', { value: owner, configurable: true });
  Object.defineProperty(NP, 'ownerDocument', {
    get() {
      if (this.nodeType === 9) return null;
      const made = owner.get(this);
      if (!made && !N(50, this.__sarko_id)) return document;
      const root = this.getRootNode({ composed: true });
      if (root.nodeType === 9) {
        if (made) owner.set(this, root); // moved: remembered once it leaves again
        return root;
      }
      return made || templateDoc || (templateDoc = inertDocument(''));
    },
    configurable: true,
  });

  // attachInternals / ElementInternals: webstd/internals.js.

  // --- TreeWalker / NodeIterator ---------------------------------------------------------
  // A callback interface's object (WebIDL 3.7.2): a function with read-only constants and no
  // prototype.
  const NodeFilter = { NodeFilter() { throw new TypeError('Illegal constructor'); } }.NodeFilter;
  for (const [k, v] of Object.entries({ FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1, SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_CDATA_SECTION: 8,
    SHOW_ENTITY_REFERENCE: 16, SHOW_ENTITY: 32, SHOW_NOTATION: 2048, SHOW_PROCESSING_INSTRUCTION: 64, SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512, SHOW_DOCUMENT_FRAGMENT: 1024 })) {
    Object.defineProperty(NodeFilter, k, { value: v, enumerable: true });
  }
  const PRIVATE = Symbol();
  class TreeWalker {
    #root; #what; #filter; #current;
    constructor(...a) {
      const [key, root, what, filter] = a;
      if (key !== PRIVATE) throw new TypeError('Illegal constructor');
      this.#root = this.#current = root;
      this.#what = what === undefined ? 0xffffffff : what >>> 0;
      this.#filter = filter || null;
    }
    get root() { return this.#root; }
    get whatToShow() { return this.#what; }
    get filter() { return this.#filter; }
    get currentNode() { return this.#current; }
    set currentNode(n) {
      if (!n || typeof n.nodeType !== 'number') throw new TypeError("Failed to set the 'currentNode' property on 'TreeWalker': the value is not of type 'Node'.");
      this.#current = n;
    }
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
  document.createTreeWalker = (root, what, filter) => new TreeWalker(PRIVATE, root, what, filter);
  // https://dom.spec.whatwg.org/#interface-nodeiterator
  // ponytail: no pre-removing steps, so removing the reference node strands the iterator.
  class NodeIterator {
    #w; #ref; #before = true; #active = false;
    constructor(key, root, what, filter) {
      if (key !== PRIVATE) throw new TypeError('Illegal constructor');
      this.#w = new TreeWalker(PRIVATE, root, what, filter);
      this.#ref = root;
    }
    get root() { return this.#w.root; }
    get referenceNode() { return this.#ref; }
    get pointerBeforeReferenceNode() { return this.#before; }
    get whatToShow() { return this.#w.whatToShow; }
    get filter() { return this.#w.filter; }
    #traverse(forward) {
      if (this.#active) throw new DOMException('The NodeIterator is already being traversed.', 'InvalidStateError');
      const root = this.#w.root;
      let node = this.#ref, before = this.#before;
      for (;;) {
        if (before === forward) before = !forward;
        else if (forward) {
          let next = node.firstChild;
          for (let n = node; !next && n && n !== root; n = n.parentNode) next = n.nextSibling;
          if (!next) return null;
          node = next;
        } else {
          if (node === root) return null;
          let prev = node.previousSibling;
          if (prev) while (prev.lastChild) prev = prev.lastChild;
          else prev = node.parentNode;
          if (!prev) return null;
          node = prev;
        }
        this.#active = true;
        let r;
        try { r = this.#w._ok(node); } finally { this.#active = false; }
        if (r === 1) break;
      }
      this.#ref = node;
      this.#before = before;
      return node;
    }
    nextNode() { return this.#traverse(true); }
    previousNode() { return this.#traverse(false); }
    detach() {}
  }
  document.createNodeIterator = (root, what, filter) => new NodeIterator(PRIVATE, root, what, filter);

  Object.assign(globalThis, { HTMLElement, CharacterData, Comment, DocumentFragment, ShadowRoot, Document, HTMLDocument: Document, NodeFilter, TreeWalker, NodeIterator });

  // NonDocumentTypeChildNode on CharacterData.
  for (const [k, step] of [['previousElementSibling', 'previousSibling'], ['nextElementSibling', 'nextSibling']]) {
    Object.defineProperty(CharacterData.prototype, k, { get() { let n = this[step]; while (n && n.nodeType !== 1) n = n[step]; return n; }, configurable: true });
  }
  // [Unscopable] ChildNode and ParentNode members: `with(el)` and inline handlers skip them.
  const unscopable = (C, names) => Object.defineProperty(C.prototype, Symbol.unscopables, { value: Object.assign(Object.create(null), Object.fromEntries(names.map((n) => [n, true]))), configurable: true });
  const childNames = ['before', 'after', 'replaceWith', 'remove'], parentNames = ['prepend', 'append', 'replaceChildren'];
  unscopable(Element, ['slot', ...childNames, ...parentNames]);
  unscopable(CharacterData, childNames);
  unscopable(globalThis.DocumentType, childNames);
  unscopable(Document, ['fullscreen', ...parentNames]);
  unscopable(DocumentFragment, parentNames);

  // HTMLImageElement state from the native image request (vendor/blitz-dom sarko_image_state).
  // https://html.spec.whatwg.org/multipage/embedded-content.html#dom-img-complete: true with no
  // src/srcset, an empty src, or a request that is completely available or broken.
  // #dom-img-naturalwidth: the natural size when completely available, else 0.
  if (globalThis.HTMLImageElement) {
    const IP = globalThis.HTMLImageElement.prototype;
    const st = (el) => N(OP.imageState, el.__sarko_id);
    // CSSOM View x / y: the layout position of the border edge in the document (transforms
    // ignored), 0 without a box. Scrolled ancestor boxes move it, the viewport's scroll not.
    const pagePos = (el, offset, client, scroll) => {
      if (!el.getClientRects().length) return 0;
      let v = 0;
      for (let e = el; e && e !== document.body; e = e.offsetParent) v += e[offset] + (e === el || e === document.documentElement ? 0 : e[client]);
      for (let p = el.parentElement; p && p !== document.body && p !== document.documentElement; p = p.parentElement) v -= p[scroll];
      return Math.round(v);
    };
    Object.defineProperties(IP, {
      complete: { get() { return st(this)[2] !== 1; }, configurable: true, enumerable: true },
      x: { get() { return pagePos(this, 'offsetLeft', 'clientLeft', 'scrollLeft'); }, configurable: true, enumerable: true },
      y: { get() { return pagePos(this, 'offsetTop', 'clientTop', 'scrollTop'); }, configurable: true, enumerable: true },
      naturalWidth: { get() { return st(this)[0]; }, configurable: true, enumerable: true },
      naturalHeight: { get() { return st(this)[1]; }, configurable: true, enumerable: true },
      // HTML dom-img-width: the rendered content size, else the natural size (else the attribute).
      ...Object.fromEntries(['width', 'height'].map((k) => [k, {
        get() {
          if (this.isConnected) {
            const cs = getComputedStyle(this);
            if (this.offsetWidth || this.offsetHeight) {
              const v = parseFloat(cs[k]);
              if (Number.isFinite(v)) return Math.round(v);
            }
          }
          const a = /^[\t\n\f\r ]*\+?(\d+)/.exec(this.getAttribute(k) || '');
          return a ? Number(a[1]) : st(this)[k === 'width' ? 0 : 1];
        },
        set(v) { v >>>= 0; this.setAttribute(k, v > 2147483647 ? 0 : v); }, configurable: true, enumerable: true,
      }])),
      // The source srcset/sizes/<picture> selected (blitz-dom sarko_srcset.rs).
      currentSrc: { get() { return N(1198, this.__sarko_id); }, configurable: true, enumerable: true },
    });
    // https://html.spec.whatwg.org/#dom-img-decode: resolves once the image is available
    // (decoding is done by then: the native load decodes), EncodingError when it is broken or
    // has no source. Lazy loaders and React image components await it before showing images.
    // A src/srcset change while waiting rejects (the decode was for the old request).
    Object.defineProperty(IP, 'decode', {
      value: function decode() {
        return new Promise((resolve, reject) => {
          const fail = () => reject(new DOMException('The source image cannot be decoded.', 'EncodingError'));
          const src0 = this.getAttribute('src'), set0 = this.getAttribute('srcset');
          const moved = () => this.getAttribute('src') !== src0 || this.getAttribute('srcset') !== set0;
          const settled = () => {
            const s = st(this)[2];
            if (s === 2) return resolve(), true;
            if (s === 3 || (s === 0 && !this.getAttribute('src') && !this.getAttribute('srcset'))) return fail(), true;
            return false;
          };
          if (settled()) return;
          const done = (ok) => { this.removeEventListener('load', onLoad); this.removeEventListener('error', onError); ok && !moved() ? resolve() : fail(); };
          const onLoad = () => done(true), onError = () => done(false);
          this.addEventListener('load', onLoad);
          this.addEventListener('error', onError);
        });
      },
      writable: true, configurable: true, enumerable: true,
    });
  }
  // relList: the DOMTokenList over `rel` (prelude.js ClassList).
  const LINK_REL = ['alternate', 'dns-prefetch', 'icon', 'manifest', 'modulepreload', 'next', 'pingback', 'preconnect', 'prefetch', 'preload', 'search', 'stylesheet'];
  const relLists = new WeakMap();
  for (const c of ['HTMLAnchorElement', 'HTMLAreaElement', 'HTMLLinkElement', 'HTMLFormElement']) {
    if (!globalThis[c]) continue;
    const supported = c === 'HTMLLinkElement' ? LINK_REL : ['noreferrer', 'noopener', 'opener'];
    Object.defineProperty(globalThis[c].prototype, 'relList', {
      get() { if (this.namespaceURI !== 'http://www.w3.org/1999/xhtml') return undefined; let l = relLists.get(this); if (!l) relLists.set(this, (l = new ClassList(this, 'rel', supported))); return l; },
      set(v) { this.setAttribute('rel', String(v)); }, configurable: true, enumerable: true,
    });
  }
  // iframe.sandbox: the same over `sandbox` ([PutForwards=value]). Missing, `f.sandbox = '...'`
  // made a plain property and the frame ran unsandboxed.
  const SANDBOX = ['allow-downloads', 'allow-forms', 'allow-modals', 'allow-orientation-lock', 'allow-pointer-lock', 'allow-popups', 'allow-popups-to-escape-sandbox', 'allow-presentation', 'allow-same-origin', 'allow-scripts', 'allow-top-navigation', 'allow-top-navigation-by-user-activation', 'allow-top-navigation-to-custom-protocols'];
  Object.defineProperty(globalThis.HTMLIFrameElement.prototype, 'sandbox', {
    get() { if (this.namespaceURI !== 'http://www.w3.org/1999/xhtml') return undefined; let l = relLists.get(this); if (!l) relLists.set(this, (l = new ClassList(this, 'sandbox', SANDBOX))); return l; },
    set(v) { this.setAttribute('sandbox', String(v)); }, configurable: true, enumerable: true,
  });
})();

(function () {
  // Small constructors many sites assume exist.
  globalThis.Image = globalThis.Image || function Image(w, h) {
    const el = document.createElement('img');
    if (w) el.setAttribute('width', w);
    if (h) el.setAttribute('height', h);
    return el;
  };
  // https://html.spec.whatwg.org/multipage/media.html#dom-audio
  globalThis.Audio = globalThis.Audio || function Audio(src) {
    if (!new.target) throw new TypeError("Failed to construct 'Audio': Please use the 'new' operator.");
    const a = document.createElement('audio');
    a.setAttribute('preload', 'auto');
    if (src !== undefined) a.setAttribute('src', String(src));
    return a;
  };
  globalThis.Option = globalThis.Option || function Option(text, value, defaultSelected, selected) { const o = document.createElement('option'); o.textContent = text || ''; if (value !== undefined) o.setAttribute('value', value); if (defaultSelected) o.setAttribute('selected', ''); if (defaultSelected || selected) o.selected = !!selected; return o; };
  // Legacy factory functions share their interface's prototype.
  for (const [f, i] of [['Image', 'HTMLImageElement'], ['Audio', 'HTMLAudioElement'], ['Option', 'HTMLOptionElement']]) {
    if (globalThis[i] && globalThis[f].prototype !== globalThis[i].prototype) Object.defineProperty(globalThis[f], 'prototype', { value: globalThis[i].prototype });
  }
  globalThis.Worker = globalThis.Worker || class Worker { constructor() { this.onmessage = null; } postMessage() {} terminate() {} addEventListener() {} };
})();

(function () {
  // A no-op canvas, as polyfills (web-animations, Polymer) probe it.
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
  // CSSStyleSheet (constructable, not adoptable). DOMParser: webstd/shadow.js. Performance: webstd/perf.js.

  // Constructable stylesheets. Adopting one (document or shadow root adoptedStyleSheets)
  // materialises it as a <style> element there, kept in sync on change; inside a shadow
  // tree that <style> is scoped like any other (jsdom.rs scope_css).
  // The top-level rules of a style sheet's text (comments dropped; braces inside strings kept).
  function splitRules(text) {
    const t = String(text).replace(/("(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*')|\/\*[\s\S]*?\*\//g, (m, str) => str || ' ');
    const out = [], re = /"(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*'|[{};]/g;
    let depth = 0, from = 0, m;
    const cut = (to) => { const r = t.slice(from, to).trim(); if (r) out.push(r); from = to; };
    while ((m = re.exec(t))) {
      if (m[0] === '{') depth++;
      else if (m[0] === '}') { if (--depth <= 0) { depth = 0; cut(re.lastIndex); } }
      else if (m[0] === ';' && !depth) cut(re.lastIndex);
    }
    cut(t.length);
    return out;
  }
  // A constructed sheet's rule. Style rules get a live `style` (a detached element's
  // declaration block; writes go back into the sheet's adopters).
  function rule(sheet, text) {
    const open = text.indexOf('{');
    if (open < 0 || text[0] === '@') return { cssText: text };
    const selectorText = text.slice(0, open).trim(), el = document.createElement('div');
    el.setAttribute('style', text.slice(open + 1, text.lastIndexOf('}')));
    const style = new Proxy({}, {
      get(_, k) {
        if (k === 'setProperty' || k === 'removeProperty') return (...a) => { const r = el.style[k](...a); sheet._sync(); return r; };
        const v = el.style[k];
        return typeof v === 'function' ? v.bind(el.style) : v;
      },
      set(_, k, v) { el.style[k] = v; sheet._sync(); return true; },
    });
    return { type: 1, selectorText, style, parentStyleSheet: sheet, get cssText() { return selectorText + ' { ' + el.style.cssText + ' }'; } };
  }
  // CSSOM's base interface; the attributes of both are webstd/dom.js.
  class StyleSheet { constructor() { if (new.target === StyleSheet) throw new TypeError('Illegal constructor'); } }
  class CSSStyleSheet extends StyleSheet {
    // Rule objects are parsed from the text on first cssRules access (most sheets never ask).
    constructor(o = {}) { super(); this._text = ''; this._rules = null; this._owners = new Set(); this.__dis = !!(o && o.disabled); }
    get cssRules() { return this._rules || (this._rules = splitRules(this._text).map((r) => rule(this, r))); }
    get _css() { return this.__dis ? '' : this._rules ? this._rules.map((r) => r.cssText).join('\n') : this._text; }
    _sync() { if (this._owners.size) { const css = this._css; for (const el of this._owners) el.textContent = css; } }
    replaceSync(t) { this._text = String(t); this._rules = null; this._sync(); }
    replace(t) { this.replaceSync(t); return Promise.resolve(this); }
    insertRule(r, i) { i = i || 0; this.cssRules.splice(i, 0, rule(this, String(r))); this._sync(); return i; }
    deleteRule(i) { this.cssRules.splice(i, 1); this._sync(); }
    addRule(sel, body) { return this.insertRule(sel + '{' + body + '}', this.cssRules.length); }
  }
  const adopted = {
    get() { return this.__adopted || []; },
    set(list) {
      const where = this === document ? document.head : this;
      for (const el of this.__adoptedEls || []) { el.remove(); for (const sh of this.__adopted) sh._owners.delete(el); }
      this.__adopted = Array.from(list || []);
      this.__adoptedEls = this.__adopted.map((sheet) => {
        const st = document.createElement('style');
        st.textContent = sheet._css;
        sheet._owners.add(st);
        where.appendChild(st);
        return st;
      });
    },
    configurable: true,
  };
  Object.defineProperty(globalThis.Document.prototype, 'adoptedStyleSheets', adopted);
  Object.defineProperty(globalThis.ShadowRoot.prototype, 'adoptedStyleSheets', adopted);
  globalThis.CSSStyleSheet = globalThis.CSSStyleSheet || CSSStyleSheet;
  globalThis.StyleSheet = globalThis.StyleSheet || StyleSheet;
  globalThis.CSSRule = globalThis.CSSRule || class CSSRule {};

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
  // https://dom.spec.whatwg.org/#interface-staticrange
  class StaticRange {
    #sc; #so; #ec; #eo;
    constructor(init) {
      if (init === undefined || init === null || typeof init !== "object") throw new TypeError("Failed to construct 'StaticRange': 1 argument required, but only 0 present.");
      for (const k of ["startContainer", "startOffset", "endContainer", "endOffset"]) if (init[k] === undefined) throw new TypeError("Failed to construct 'StaticRange': required member " + k + " is undefined.");
      const sc = init.startContainer, ec = init.endContainer;
      for (const n of [sc, ec]) {
        if (!n || n.__sarko_id === undefined) throw new TypeError("Failed to construct 'StaticRange': member is not of type 'Node'.");
        if (n.nodeType === 10 || n.nodeType === 2) throw new DOMException("The container is a DocumentType or Attr.", "InvalidNodeTypeError");
      }
      this.#sc = sc; this.#so = Number(init.startOffset) >>> 0; this.#ec = ec; this.#eo = Number(init.endOffset) >>> 0;
    }
    get startContainer() { return this.#sc; }
    get startOffset() { return this.#so; }
    get endContainer() { return this.#ec; }
    get endOffset() { return this.#eo; }
    get collapsed() { return this.#sc === this.#ec && this.#so === this.#eo; }
  }
  globalThis.StaticRange = StaticRange;
  document.createRange = () => new Range();
  globalThis.getSelection = document.getSelection = () => ({ rangeCount: 0, isCollapsed: true, type: 'None', anchorNode: null, focusNode: null, getRangeAt: () => new Range(), removeAllRanges() {}, addRange() {}, collapse() {}, toString: () => '', containsNode: () => false });
  globalThis.Selection = globalThis.Selection || function Selection() {};

  // HTML "report an exception": a cancelable ErrorEvent at the window (window.onerror, error
  // trackers). False when a handler cancelled it. Uncaught script errors come here from Rust
  // (js_sm report), which has already logged them.
  let reporting = false;
  globalThis.__sarko_uncaught = (e) => {
    // A throwing error listener is only logged.
    if (reporting) return true;
    reporting = true;
    try {
      const ev = new ErrorEvent('error', { message: 'Uncaught ' + String(e), filename: String((e && e.fileName) || location.href), lineno: (e && e.lineNumber) || 0, colno: (e && e.columnNumber) || 0, error: e, cancelable: true });
      ev.isTrusted = true;
      return dispatchEvent(ev);
    } catch (x) { return true; } finally { reporting = false; }
  };

  // Reflected attributes, on the interfaces that have them (a generic Element-level
  // reflection would shadow component properties/methods such as Polymer's async()).
  const S = (attr) => ({ get() { return this.getAttribute(attr) || ''; }, set(v) { this.setAttribute(attr, v); } });
  const B = (attr) => ({ get() { return this.hasAttribute(attr); }, set(v) { this.toggleAttribute(attr, !!v); } });
  const I = (attr, dflt) => ({ get() { const v = parseInt(this.getAttribute(attr), 10); return isNaN(v) ? dflt : v; }, set(v) { this.setAttribute(attr, v); } });
  // HTML 6.8.1 contenteditable: an enumerated attribute (true/""/false/plaintext-only, invalid or
  // missing = inherit). isContentEditable is true for editing hosts and editable elements; sites
  // test it to keep their keyboard shortcuts out of rich-text boxes (Instagram's DM composer).
  const ceState = (e) => {
    const v = e.getAttribute('contenteditable');
    if (v === null) return 'inherit';
    const l = v.toLowerCase();
    return l === '' || l === 'true' ? 'true' : l === 'false' || l === 'plaintext-only' ? l : 'inherit';
  };
  const isCE = (e) => {
    for (let n = e; n && n.nodeType === 1; n = n.parentNode) {
      const st = ceState(n);
      if (st !== 'inherit') return st !== 'false';
    }
    return e.isConnected && document.designMode === 'on';
  };
  const CE = {
    get() { return ceState(this); },
    set(v) {
      const l = String(v).toLowerCase();
      if (l === 'inherit') this.removeAttribute('contenteditable');
      else if (l === 'true' || l === 'false' || l === 'plaintext-only') this.setAttribute('contenteditable', l);
      else throw new DOMException("Failed to set 'contentEditable': '" + v + "' is not one of 'true', 'false', 'plaintext-only' or 'inherit'.", 'SyntaxError');
    },
  };
  const EP = globalThis.Element.prototype;
  const refl = (cls, props) => {
    const C = globalThis[cls];
    if (!C) return;
    for (const [p, d] of Object.entries(props)) if (!Object.getOwnPropertyDescriptor(C.prototype, p)) Object.defineProperty(C.prototype, p, typeof d === 'function' ? { value: d, writable: true, configurable: true } : Object.assign({ configurable: true }, d));
  };
  refl('Element', { slot: S('slot') });
  refl('HTMLElement', { lang: S('lang'), dir: S('dir'), translate: S('translate'), draggable: S('draggable'), contentEditable: CE, isContentEditable: { get() { return isCE(this); } }, accessKey: S('accesskey'), tabIndex: I('tabindex', -1), inert: B('inert'), autofocus: B('autofocus') });
  // HTML nonce: an internal slot. Setting the IDL attribute does not expose it in the content
  // attribute; a later change of the content attribute replaces it.
  const nonces = new WeakMap();
  refl('HTMLElement', { nonce: {
    get() { const at = this.getAttribute('nonce'), s = nonces.get(this); return s && s.at === at ? s.value : at ?? ''; },
    set(v) { nonces.set(this, { at: this.getAttribute('nonce'), value: String(v) }); },
  } });
  // HTML 4.12.1: the script types this UA supports (exact, case-sensitive match).
  if (globalThis.HTMLScriptElement) globalThis.HTMLScriptElement.supports = (type) => type === 'classic' || type === 'module' || type === 'importmap';
  refl('HTMLScriptElement', { async: B('async'), defer: B('defer'), noModule: B('nomodule'), crossOrigin: S('crossorigin'), integrity: S('integrity'), referrerPolicy: S('referrerpolicy'), charset: S('charset'), text: { get() { return this.textContent; }, set(v) { this.textContent = String(v); } } });
  const field = { required: B('required'), readOnly: B('readonly'), multiple: B('multiple'), placeholder: S('placeholder'), pattern: S('pattern'), min: S('min'), max: S('max'), step: S('step'), accept: S('accept'),
    autocomplete: S('autocomplete'), inputMode: S('inputmode'), enterKeyHint: S('enterkeyhint'), maxLength: I('maxlength', -1), minLength: I('minlength', -1), size: I('size', 20), indeterminate: B('indeterminate'),
    defaultChecked: B('checked'), formNoValidate: B('formnovalidate'), alt: S('alt'), form: { get() { return this.closest('form'); } } };
  refl('HTMLInputElement', Object.assign({ alpha: B('alpha'), colorSpace: { get() { return String(this.getAttribute('colorspace')).toLowerCase() === 'display-p3' ? 'display-p3' : 'limited-srgb'; }, set(v) { this.setAttribute('colorspace', v); } } }, field));
  refl('HTMLTextAreaElement', Object.assign({}, field, { rows: I('rows', 2), cols: I('cols', 20) }));
  refl('HTMLSelectElement', { required: B('required'), multiple: B('multiple'), size: I('size', 0) });
  // https://html.spec.whatwg.org/multipage/semantics.html#dom-title-text
  Object.defineProperty(globalThis.HTMLTitleElement.prototype, 'text', {
    get() { return Array.from(this.childNodes).reduce((s, c) => (c.nodeType === 3 ? s + c.data : s), ''); },
    set(v) { this.textContent = v; },
    configurable: true,
  });
  refl('HTMLButtonElement', { formNoValidate: B('formnovalidate') });
  refl('HTMLOptionElement', { selected: B('selected'), label: S('label') });
  refl('HTMLMediaElement', { controls: B('controls'), autoplay: B('autoplay'), loop: B('loop'), preload: S('preload'), crossOrigin: S('crossorigin') });
  refl('HTMLVideoElement', { poster: S('poster'), playsInline: B('playsinline'), width: I('width', 0), height: I('height', 0) });
  refl('HTMLDetailsElement', { open: B('open') });
  refl('HTMLDialogElement', { open: B('open'), show() { this.setAttribute('open', ''); }, showModal() { this.setAttribute('open', ''); }, close() { this.removeAttribute('open'); } });
  refl('HTMLOListElement', { reversed: B('reversed'), start: I('start', 1) });
  refl('HTMLImageElement', { alt: S('alt'), srcset: S('srcset'), sizes: S('sizes'), loading: S('loading'), decoding: S('decoding'), width: I('width', 0), height: I('height', 0), isMap: B('ismap'), crossOrigin: S('crossorigin'), referrerPolicy: S('referrerpolicy'),
  }); // complete / naturalWidth / naturalHeight: native, defined with the element classes above
  // https://html.spec.whatwg.org/multipage/input.html#dom-input-width: image buttons only,
  // the same rules as an image's.
  for (const k of ['width', 'height']) {
    const img = Object.getOwnPropertyDescriptor(globalThis.HTMLImageElement.prototype, k);
    Object.defineProperty(globalThis.HTMLInputElement.prototype, k, {
      get() { return this.type === 'image' ? img.get.call(this) : 0; },
      set: img.set, configurable: true, enumerable: true,
    });
  }
  for (const c of ['HTMLAnchorElement', 'HTMLLinkElement']) refl(c, { rel: S('rel'), target: S('target'), download: S('download'), hreflang: S('hreflang'), media: S('media'), as: S('as'), crossOrigin: S('crossorigin'), referrerPolicy: S('referrerpolicy'), integrity: S('integrity') });
  // URL decomposition on links (resolved against the document URL).
  // The query is encoded in the window document's encoding; other documents (createHTMLDocument) are UTF-8.
  // HTMLHyperlinkElementUtils (HTML 4.6.3): the url is null without an href attribute or when it
  // does not parse against the element's base URL; getters then return "" (protocol ":", href the
  // attribute), setters do nothing. A setter updates the attribute with the new serialization.
  const urlOf = (el) => {
    const h = el.getAttribute('href');
    if (h === null) return null;
    try { return (!globalThis.__sarko_inert.has(el) ? globalThis.__sarko_docurl : (u, b) => new URL(u, b))(h, el.baseURI); } catch (e) { return null; }
  };
  for (const c of ['HTMLAnchorElement', 'HTMLAreaElement']) {
    const props = { href: { get() { const u = urlOf(this); return u ? u.href : this.getAttribute('href') || ''; }, set(v) { this.setAttribute('href', v); } } };
    for (const k of ['protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin']) {
      props[k] = { get() { const u = urlOf(this); return u ? u[k] : k === 'protocol' ? ':' : ''; } };
      if (k !== 'origin') props[k].set = function (v) { const u = urlOf(this); if (u) { u[k] = String(v); this.setAttribute('href', u.href); } };
    }
    if (c === 'HTMLAreaElement' && !globalThis[c]) globalThis[c] = class HTMLAreaElement extends globalThis.HTMLElement {};
    const C = globalThis[c];
    for (const [p, d] of Object.entries(props)) Object.defineProperty(C.prototype, p, Object.assign({ configurable: true }, d));
    // The href stringifier (HTMLHyperlinkElementUtils).
    Object.defineProperty(C.prototype, 'toString', { value: function toString() {
      if (!(this instanceof C)) throw new TypeError('Illegal invocation');
      return this.href;
    }, writable: true, enumerable: true, configurable: true });
  }
  refl('HTMLFormElement', { action: S('action'), method: S('method'), target: S('target'), noValidate: B('novalidate'), elements: { get() { return this.querySelectorAll('input,select,textarea,button'); } }, submit() {}, reset() {}, requestSubmit() {} });
  refl('HTMLLabelElement', { htmlFor: S('for') });
  refl('HTMLTemplateElement', { htmlFor: S('for') });
  refl('HTMLMetaElement', { content: S('content'), charset: S('charset') });
  refl('HTMLIFrameElement', { allow: S('allow'), allowFullscreen: B('allowfullscreen'), loading: S('loading'), width: S('width'), height: S('height'), contentWindow: { get() { return null; } }, contentDocument: { get() { return null; } } });
  // prelude's read-only name/type get setters.
  for (const p of ['name', 'type']) { const d = Object.getOwnPropertyDescriptor(EP, p); if (d && !d.set) Object.defineProperty(EP, p, { get: d.get, set(v) { this.setAttribute(p, v); }, configurable: true }); }

  // EventTarget methods borrowed onto window or nodes (Shady DOM calls them that way).
  const ETP = ET.prototype;
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent']) {
    const own = ETP[k];
    ETP[k] = function (...a) {
      if (this === globalThis || this === undefined) return globalThis[k](...a);
      if (this.__sarko_id !== undefined) return globalThis.Node.prototype[k].apply(this, a);
      return own.apply(this, a);
    };
  }
  Object.defineProperty(document, 'domain', { get: () => location.hostname, set() {}, configurable: true });
  // HTML document collections: HTML elements only, named access (HTMLCollection).
  const collection = globalThis.__sarko_collection;
  delete globalThis.__sarko_collection;
  globalThis.__sarko_webstd.collection = collection; // html/tree.js (table collections)
  const htmlOnly = (l) => l.filter((e) => e.namespaceURI === 'http://www.w3.org/1999/xhtml');
  // [SameObject]: one live collection per attribute.
  for (const [k, sel] of [['scripts', 'script'], ['forms', 'form'], ['images', 'img'], ['links', 'a[href],area[href]'], ['anchors', 'a[name]'], ['embeds', 'embed'], ['plugins', 'embed']]) {
    let c = null;
    Object.defineProperty(document, k, { get: () => c || (c = collection(() => htmlOnly(document.querySelectorAll(sel)))), configurable: true });
  }
  // A live NodeList (HTML elements with that name), recomputed when the tree has changed.
  document.getElementsByName = (n) => {
    const sel = '[name="' + String(n).replace(/"/g, '\\"') + '"]';
    const c = collection(() => htmlOnly(document.querySelectorAll(sel)), LiveNodeList.prototype);
    return c;
  };
  class LiveNodeList extends globalThis.NodeList { get length() { return globalThis.__sarko_length(this); } }
  delete LiveNodeList.prototype.constructor;
  Object.defineProperty(document, 'activeElement', { get: () => globalThis.__sarko_focus.activeIn(document) || document.body || document.documentElement, configurable: true });
  // The fallback base URL (popups.js; not location.href in about:blank and srcdoc).
  const docBase = () => (globalThis.__sarko_docbase ? globalThis.__sarko_docbase() : location.href);
  // URL-valued attributes read back resolved, as in browsers (script.src, img.src, ...).
  Object.defineProperty(EP, 'src', {
    get() { const v = this.getAttribute('src'); if (!v) return ''; try { return new URL(v, docBase()).href; } catch (e) { return v; } },
    set(v) { this.setAttribute('src', v); },
    configurable: true,
  });
  // Document base URL (HTML 2.4.1): the first <base href> in tree order parsed against the
  // fallback base URL (the document URL; inert documents use the window's), else the fallback.
  // The window's document caches it until a <base> comes, goes or changes (op 926) or the location
  // does (pushState): URL resolution asks on every src/href read (YouTube: a walk of 10,000
  // nodes per read after each DOM change).
  let baseGen = NaN, baseHref = '', baseLoc = '';
  const baseKey = globalThis.__sarko_webstd.N.bind(null, 926); // webstd/observers.js deletes the handle later
  const findBase = (doc) => {
    const b = doc && typeof doc.querySelector === 'function' ? doc.querySelector('base[href]') : null;
    if (b) try { return new URL(b.getAttribute('href'), docBase()).href; } catch (e) { /* fallback */ }
    return docBase();
  };
  const baseOf = (doc) => {
    if (doc !== document) return findBase(doc);
    const gen = baseKey(), loc = docBase();
    if (gen !== baseGen || loc !== baseLoc) { baseGen = gen; baseLoc = loc; baseHref = findBase(doc); }
    return baseHref;
  };
  // <base>.href (HTML 4.2.3): resolved against the fallback base URL, not the document base URL.
  Object.defineProperty(globalThis.HTMLBaseElement.prototype, 'href', {
    get() { const v = this.getAttribute('href') || ''; try { return new URL(v, docBase()).href; } catch (e) { return v; } },
    set(v) { this.setAttribute('href', v); },
    configurable: true,
  });
  Object.defineProperty(document, 'baseURI', { get: () => baseOf(document), configurable: true });
  // Document.URL / documentURI: the document's URL.
  for (const k of ['URL', 'documentURI']) if (!(k in document)) Object.defineProperty(document, k, { get: () => location.href, configurable: true });
  // compatMode: Blitz lays every document out in no-quirks mode, so that is the mode it reports.
  // ponytail: contentType is text/html for XHTML documents too (the parser choice is not exposed).
  const DP = Object.getPrototypeOf(document);
  if (!('compatMode' in DP)) Object.defineProperty(DP, 'compatMode', { get: () => 'CSS1Compat', enumerable: true, configurable: true });
  if (!('contentType' in DP)) Object.defineProperty(DP, 'contentType', { get: () => 'text/html', enumerable: true, configurable: true });
  Object.defineProperty(globalThis.Node.prototype, 'baseURI', { get() { return baseOf(this.nodeType === 9 ? this : this.ownerDocument || document); }, configurable: true });
})();


(function () {
  // MutationObserver: records from the DOM entry points JS can use (insert/remove, attribute
  // and text changes), delivered in a microtask. Polyfills rely on it as a microtask queue
  // (Shady DOM flushes slot distribution through a characterData observer).
  const NP = globalThis.Node.prototype, EP = globalThis.Element.prototype;
  const hooks = globalThis.__sarko_hooks; // the hook table (custom elements, above)
  delete globalThis.__sarko_hooks;
  const regs = []; // { mo, target, o }
  // Registrations by observed node: a mutation looks up only its own inclusive ancestors
  // (O(depth)), not every registration (React commits make thousands of mutations).
  const byTarget = new Map();
  hooks.observers = () => regs.length;
  // Tell the natives which records `target` needs (bindings/hooks.rs): attributes 1, childList
  // 2, characterData 4; times 8 with subtree. Ids are per document (0: the document itself), so
  // a mark covers every registration whose target has that id (one in a frame, say).
  const B = hooks.B;
  const maskOf = (rs) => { let m = 0; for (const { o } of rs) { const k = (o.attributes ? 1 : 0) | (o.childList ? 2 : 0) | (o.characterData ? 4 : 0); m |= o.subtree ? k | k << 3 : k; } return m; };
  const mark = (id, more = []) => B.watch(id, maskOf(regs.filter((r) => r.target.__sarko_id === id).concat(more)), maskOf(regs) & 56);
  const wanted = (n, kinds) => regs.length > 0 && B.watched(n.__sarko_id, kinds);
  const NativePromise = Promise;
  const pending = new Set();
  let scheduled = false;
  const transient = new Map(); // removed node -> registrations following it
  const deliver = () => {
    scheduled = false;
    const followed = Array.from(transient.keys());
    transient.clear();
    for (const node of followed) mark(node.__sarko_id);
    for (const mo of Array.from(pending)) {
      pending.delete(mo);
      const recs = mo._q.splice(0);
      if (recs.length) { try { mo._cb.call(mo, recs, mo); } catch (e) { globalThis.reportError(e); } }
    }
  };
  const RECORD = Symbol();
  class MutationRecord {
    #v;
    constructor(...a) {
      if (a[0] !== RECORD) throw new TypeError('Illegal constructor');
      this.#v = a[1];
    }
    get type() { return this.#v.type; }
    get target() { return this.#v.target; }
    get addedNodes() { return this.#v.addedNodes; }
    get removedNodes() { return this.#v.removedNodes; }
    get previousSibling() { return this.#v.previousSibling; }
    get nextSibling() { return this.#v.nextSibling; }
    get attributeName() { return this.#v.attributeName; }
    get attributeNamespace() { return this.#v.attributeNamespace; }
    get oldValue() { return this.#v.oldValue; }
  }
  globalThis.MutationRecord = MutationRecord;
  // DOM "queue a mutation record": every observer interested through the target or (with
  // subtree) an ancestor, shadow hosts included, gets one record.
  function queue(type, target, extra, check) {
    if (!regs.length) return;
    let seen = null, follow = null;
    for (let n = target; n; n = n.parentNode || n.host) {
      const own = byTarget.get(n), trans = transient.get(n);
      if (!own && !trans) continue;
      for (const r of trans ? (own ? own.concat(trans) : trans) : own) {
        const o = r.o;
        if (n !== target && !o.subtree) continue;
        if (o.subtree && extra.removedNodes) (follow || (follow = [])).push(r);
        if (!check(o) || (seen && seen.has(r.mo))) continue;
        (seen || (seen = new Set())).add(r.mo);
        const rec = Object.assign({ type, target, addedNodes: [], removedNodes: [], previousSibling: null, nextSibling: null, attributeName: null, attributeNamespace: null, oldValue: null }, extra);
        if (!((type === 'attributes' && o.attributeOldValue) || (type === 'characterData' && o.characterDataOldValue))) rec.oldValue = null;
        r.mo._q.push(new MutationRecord(RECORD, rec));
        pending.add(r.mo);
      }
    }
    // https://dom.spec.whatwg.org/#concept-node-remove: transient registered observers, until
    // the next delivery.
    if (follow) {
      for (const node of extra.removedNodes) {
        const rs = (transient.get(node) || []).concat(follow);
        transient.set(node, rs);
        mark(node.__sarko_id, rs); // the natives report records only under a marked node
      }
    }
    if ((pending.size || follow) && !scheduled) { scheduled = true; NativePromise.resolve().then(deliver); }
  }
  class MutationObserver {
    constructor(cb) { this._cb = cb; this._q = []; }
    observe(target, o) {
      // (nodeType, not instanceof: a frame's nodes have their own Node)
      if (!target || typeof target !== 'object' || typeof target.nodeType !== 'number') throw new TypeError("Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'.");
      o = Object.assign({}, o);
      if (o.attributeOldValue || o.attributeFilter) o.attributes = o.attributes !== false;
      if (o.characterDataOldValue) o.characterData = o.characterData !== false;
      const r = regs.find((x) => x.mo === this && x.target === target);
      if (r) {
        r.o = o;
        for (const [node, rs] of transient) transient.set(node, rs.filter((x) => x !== r)); // its transients go
      }
      else {
        const nr = { mo: this, target, o };
        regs.push(nr);
        const rs = byTarget.get(target);
        if (rs) rs.push(nr); else byTarget.set(target, [nr]);
      }
      mark(target.__sarko_id);
      hooks.sync();
    }
    // The last disconnect turns the hook points back to their fast members (hooks.sync).
    disconnect() {
      for (let i = regs.length - 1; i >= 0; i--) {
        const r = regs[i];
        if (r.mo !== this) continue;
        regs.splice(i, 1);
        const rs = byTarget.get(r.target);
        const k = rs ? rs.indexOf(r) : -1;
        if (k >= 0) rs.splice(k, 1);
        if (rs && !rs.length) byTarget.delete(r.target);
        mark(r.target.__sarko_id);
      }
      for (const [node, rs] of transient) transient.set(node, rs.filter((r) => r.mo !== this));
      this._q = []; pending.delete(this); hooks.sync();
    }
    takeRecords() { return this._q.splice(0); }
  }
  globalThis.MutationObserver = globalThis.WebKitMutationObserver = MutationObserver;
  // editing (webstd/selection.js): records for the native CharacterData / splitText paths.
  queue.observing = () => regs.length > 0;
  Object.defineProperty(globalThis, '__sarko_mo_queue', { value: queue, configurable: true });

  const child = (o) => o.childList;
  // The wrapper keeps the member's WebIDL length (removeChild/removeAttribute 1, insertBefore/setAttribute 2).
  const wrapMethod = (key, f) => hooks.wrap(key, (orig) => f.length > 2 ? function (a, b) { return f.call(this, orig, a, b); } : function (a, b = undefined) { return f.call(this, orig, a, b); });
  wrapMethod('Node.insertBefore', function (orig, c, ref) {
    if (!wanted(this, 2) && !(c && c.parentNode && wanted(c.parentNode, 2))) return orig.call(this, c, ref);
    const nodes = c && c.nodeType === 11 ? Array.from(c.childNodes) : [c]; // (a live list empties on insert)
    const oldParent = c && c.nodeType !== 11 ? c.parentNode : null;
    const oldNext = oldParent ? c.nextSibling : null, oldPrev = oldParent ? c.previousSibling : null;
    const out = orig.call(this, c, ref);
    if (oldParent) queue('childList', oldParent, { removedNodes: [c], previousSibling: oldPrev, nextSibling: oldNext }, child);
    if (nodes.length) queue('childList', this, { addedNodes: nodes, previousSibling: nodes[0].previousSibling, nextSibling: ref || null }, child);
    return out;
  });
  wrapMethod('Node.removeChild', function (orig, c) {
    // (any kind: a subtree observer of only attributes still follows the removed node)
    if (!wanted(this, 7)) return orig.call(this, c);
    const prev = c.previousSibling, next = c.nextSibling;
    const out = orig.call(this, c);
    queue('childList', this, { removedNodes: [c], previousSibling: prev, nextSibling: next }, child);
    return out;
  });
  const attr = (name) => (o) => o.attributes && (!o.attributeFilter || o.attributeFilter.includes(name));
  // Records and reactions of a namespaced attribute change (setAttributeNS above).
  hooks.attrNS = (el, ns, local, old, v) => {
    // (a filtered observer never gets namespaced attributes)
    if (wanted(el, 1)) queue('attributes', el, { attributeName: local, attributeNamespace: ns || null, oldValue: old }, ns ? (o) => o.attributes && !o.attributeFilter : attr(local));
    if (el.__ce === 'custom' && el.constructor.__observed?.has(local)) hooks.ceCall(el, 'attributeChangedCallback', local, old, v, ns || null);
  };
  wrapMethod('Element.setAttribute', function (orig, k, v) {
    if (!wanted(this, 1)) return orig.call(this, k, v);
    const name = Element.__attrKey(this, k), old = this.getAttribute(name);
    const out = orig.call(this, k, v);
    queue('attributes', this, { attributeName: name, oldValue: old }, attr(name));
    return out;
  });
  wrapMethod('Element.removeAttribute', function (orig, k) {
    if (!wanted(this, 1)) return orig.call(this, k);
    const name = Element.__attrKey(this, k), old = this.getAttribute(name);
    const out = orig.call(this, k);
    if (old !== null) queue('attributes', this, { attributeName: name, oldValue: old }, attr(name));
    return out;
  });
  for (const [proto, key] of [[NP, 'textContent'], [EP, 'innerHTML']]) {
    const get = Object.getOwnPropertyDescriptor(proto, key).get;
    hooks.wrap(key === 'textContent' ? 'Node.textContent' : 'Element.innerHTML', (set) => function (v) {
      if (!wanted(this, 6)) return set.call(this, v);
      const t = this.nodeType;
      if (t === 3 || t === 7 || t === 8) {
        const old = get.call(this);
        set.call(this, v);
        queue('characterData', this, { oldValue: old }, (o) => o.characterData);
        return;
      }
      const removed = Array.from(this.childNodes);
      set.call(this, v);
      queue('childList', this, { removedNodes: removed, addedNodes: Array.from(this.childNodes) }, child);
    });
  }
  hooks.register();
  // `data` exists only on CharacterData: on elements it must stay a plain (own) property, which
  // component frameworks use (Polymer/YouTube renderers' `data`, set before upgrade).
  delete NP.data;
  Object.defineProperty(globalThis.CharacterData.prototype, 'data', {
    get() { return this.textContent; },
    set(v) { this.textContent = v === null ? '' : String(v); }, // [LegacyNullToEmptyString]
    configurable: true,
  });
  for (const key of ['nodeValue']) {
    Object.defineProperty(NP, key, {
      get() { return this.nodeType === 3 || this.nodeType === 7 || this.nodeType === 8 ? this.textContent : null; },
      set(v) { if (this.nodeType === 3 || this.nodeType === 7 || this.nodeType === 8) this.textContent = v; },
      configurable: true,
    });
  }
})();

(function () {
  // prelude.js puts value/checked/disabled/href/src/name/type accessors on every Element. In
  // browsers they live on specific interfaces, so on a not-yet-upgraded custom element an
  // assignment creates an own property that the component picks up when it upgrades. Move them.
  const EP = globalThis.Element.prototype;
  const on = {
    value: ['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLOptionElement', 'HTMLButtonElement', 'HTMLLIElement', 'HTMLProgressElement'],
    checked: ['HTMLInputElement'],
    disabled: ['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLOptionElement', 'HTMLButtonElement', 'HTMLFieldSetElement', 'HTMLLinkElement', 'HTMLStyleElement'],
    href: ['HTMLAnchorElement', 'HTMLAreaElement', 'HTMLLinkElement'],
    src: ['HTMLImageElement', 'HTMLScriptElement', 'HTMLIFrameElement', 'HTMLMediaElement', 'HTMLSourceElement', 'HTMLEmbedElement', 'HTMLInputElement'],
    name: ['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLFormElement', 'HTMLIFrameElement', 'HTMLMetaElement', 'HTMLObjectElement', 'HTMLFieldSetElement'],
    type: ['HTMLInputElement', 'HTMLButtonElement', 'HTMLScriptElement', 'HTMLStyleElement', 'HTMLLinkElement', 'HTMLSourceElement', 'HTMLEmbedElement', 'HTMLObjectElement', 'HTMLOListElement', 'HTMLSelectElement', 'HTMLTextAreaElement'],
  };
  // href and src reflect as URLs (HTML "reflect" a USVString URL attribute): resolved against
  // the base URL, the raw value if it does not parse ("x.css" read back as-is: compat issue 3).
  const asUrl = (p, d) => ({ get() { const v = this.getAttribute(p); if (v === null) return ''; try { return new URL(v, document.baseURI).href; } catch (e) { return v; } }, set: d.set, configurable: true, enumerable: d.enumerable });
  for (const [p, classes] of Object.entries(on)) {
    let d = Object.getOwnPropertyDescriptor(EP, p);
    if (!d) continue;
    if (p === 'href' || p === 'src') d = asUrl(p, d);
    for (const c of classes) {
      const C = globalThis[c];
      if (C && !Object.prototype.hasOwnProperty.call(C.prototype, p)) Object.defineProperty(C.prototype, p, d);
    }
    delete EP[p];
  }
  // SVG reflects these strings as SVGAnimatedString, one object per element and attribute
  // (https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedString). Nothing animates the
  // values yet, so animVal is baseVal.
  const illegal = Symbol('SVGAnimatedString');
  class SVGAnimatedString {
    #el; #name;
    constructor(key, el, name) {
      if (key !== illegal) throw new TypeError('Illegal constructor');
      this.#el = el; this.#name = name;
    }
    // href falls back to the old xlink:href, and writes go to whichever the element has.
    #attr() {
      const n = this.#name;
      return n === 'href' && !this.#el.hasAttribute(n) && this.#el.hasAttribute('xlink:href') ? 'xlink:href' : n;
    }
    get baseVal() { return this.#el.getAttribute(this.#attr()) || ''; }
    set baseVal(v) { this.#el.setAttribute(this.#attr(), String(v)); }
    get animVal() { return this.baseVal; }
    get [Symbol.toStringTag]() { return 'SVGAnimatedString'; }
  }
  Object.defineProperty(globalThis, 'SVGAnimatedString', { value: SVGAnimatedString, writable: true, configurable: true });
  const made = new WeakMap();
  const animated = (P, prop, name) => Object.defineProperty(P.prototype, prop, {
    get() {
      let m = made.get(this);
      if (m === undefined) made.set(this, m = Object.create(null));
      return m[name] || (m[name] = new SVGAnimatedString(illegal, this, name));
    },
    configurable: true, enumerable: true,
  });
  animated(SVGElement, 'className', 'class');
  for (const c of ['A', 'FEImage', 'Filter', 'Gradient', 'Image', 'MPath', 'Pattern', 'Script', 'TextPath', 'Use']) animated(globalThis[`SVG${c}Element`], 'href', 'href');
  animated(globalThis.SVGAElement, 'target', 'target');
})();

(function () {
  // getComputedStyle on nodes without a style (document, text). IntersectionObserver: webstd/observers.js.
  const gcs = globalThis.getComputedStyle;
  const empty = new Proxy({ getPropertyValue: () => '', setProperty() {}, removeProperty: () => '' }, { get: (o, k) => (k in o ? o[k] : '') });
  globalThis.getComputedStyle = (el, pseudo) => (el && el.nodeType === 1 ? gcs(el, pseudo) : empty);
})();

// URL.canParse / URL.parse: webstd/dom.js (GitHub's landing page relies on canParse).

// DOMTokenList (iterable, value, supports): prelude.js ClassList.
