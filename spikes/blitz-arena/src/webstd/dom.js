// Web-standard DOM surface for page JS (webstd stream, tasks/web-standards.md). Evaluated
// after platform.js: window self-references and named access, CSSOM (CSSStyleDeclaration,
// getComputedStyle from Stylo, document.styleSheets), CSSOM View geometry from Blitz layout,
// IntersectionObserver / ResizeObserver / MutationObserver, URL / URLSearchParams (WHATWG,
// via the url crate), TextEncoder / TextDecoder, crypto, requestIdleCallback.
(function () {
  const { N, OP, wrap, report } = globalThis.__sarko_webstd;
  delete globalThis.__sarko_webstd;
  const W = globalThis;
  const EP = Element.prototype, NP = Node.prototype;
  const def = (o, k, d) => Object.defineProperty(o, k, Object.assign({ configurable: true }, d));
  const fail = (msg, name) => { throw new DOMException(msg, name); };

  // ------------------------------------------------------------------ window self-references
  // A top-level browsing context: parent, top, frames and self are the window itself.
  for (const k of ['self', 'frames', 'parent', 'top']) def(W, k, { get: () => W, set(v) { def(W, k, { value: v, writable: true }); }, enumerable: true });
  def(W, 'frameElement', { get: () => null });
  def(W, 'length', { get: () => document.querySelectorAll('iframe,frame').length, set(v) { def(W, 'length', { value: v, writable: true }); } });
  def(W, 'closed', { get: () => false });
  def(W, 'isSecureContext', { get: () => /^(https:|file:)/.test(location.href) || /^http:\/\/(localhost|127\.0\.0\.1)(:|\/)/.test(location.href) });
  def(W, 'origin', { get: () => location.origin, set(v) { def(W, 'origin', { value: v, writable: true }); } });
  if (!W.name) W.name = '';

  // GlobalEventHandlers: on<event> properties exist (null) on window, document and elements,
  // so feature tests such as `'onsubmit' in window` (jQuery) see them. Touch handlers are
  // left out on purpose: their presence means "touch device" to most scripts.
  const handlers = ('abort auxclick beforeinput beforetoggle blur cancel canplay canplaythrough change click close contextmenu copy cuechange cut dblclick drag dragend dragenter dragleave dragover dragstart drop ' +
    'durationchange emptied ended error focus focusin focusout formdata input invalid keydown keypress keyup load loadeddata loadedmetadata loadstart mousedown mouseenter mouseleave mousemove mouseout ' +
    'mouseover mouseup paste pause play playing pointercancel pointerdown pointerenter pointerleave pointermove pointerout pointerover pointerup progress ratechange reset resize scroll scrollend ' +
    'securitypolicyviolation seeked seeking select selectionchange selectstart slotchange stalled submit suspend timeupdate toggle volumechange waiting wheel animationstart animationend ' +
    'animationiteration animationcancel transitionstart transitionend transitionrun transitioncancel gotpointercapture lostpointercapture').split(' ');
  const winOnly = 'afterprint beforeprint beforeunload hashchange languagechange message messageerror offline online pagehide pageshow popstate rejectionhandled storage unhandledrejection unload'.split(' ');
  for (const h of handlers) for (const o of [EP, Object.getPrototypeOf(document)]) if (!('on' + h in o)) o['on' + h] = null;
  for (const h of handlers.concat(winOnly)) if (!('on' + h in W)) W['on' + h] = null;

  // Named access on the window (HTML 7.2.2.3): an element id resolves as a global when no
  // real property has that name. A proxy between Window.prototype and EventTarget.prototype,
  // where the spec puts the WindowProperties object.
  const WP = Object.getPrototypeOf(W);
  const below = Object.getPrototypeOf(WP);
  const named = (k) => {
    if (typeof k !== 'string' || !k || k in below) return null;
    const id = N(OP.byId, k);
    if (id !== undefined && id !== null && id >= 0) return wrap(id);
    const byName = document.querySelector('embed[name="' + k.replace(/["\\]/g, '\\$&') + '"],form[name="' + k.replace(/["\\]/g, '\\$&') + '"],img[name="' + k.replace(/["\\]/g, '\\$&') + '"],object[name="' + k.replace(/["\\]/g, '\\$&') + '"]');
    return byName;
  };
  try {
    Object.setPrototypeOf(WP, new Proxy(below, {
      get(t, k, recv) { if (k in t) return Reflect.get(t, k, recv); const el = named(k); return el === null ? undefined : el; },
      has(t, k) { return k in t || named(k) !== null; },
    }));
  } catch (e) { report(e); }

  // ------------------------------------------------------------------ CSSOM: declarations
  const kebab = (p) => (p.startsWith('--') ? p : p.replace(/^(webkit|moz|ms)(?=[A-Z])/, '-$1').replace(/[A-Z]/g, (c) => '-' + c.toLowerCase()));
  const camel = (p) => p.replace(/^-(webkit|moz|ms)-/, (m, v) => v + '-').replace(/-([a-z])/g, (m, c) => c.toUpperCase());
  const decls = (text) => {
    const out = [];
    for (const part of String(text || '').split(/;(?![^(]*\))/)) {
      const i = part.indexOf(':');
      if (i < 0) continue;
      const k = part.slice(0, i).trim(), v = part.slice(i + 1).trim();
      if (!k || !v) continue;
      const imp = /!\s*important$/i.test(v);
      out.push([k.startsWith('--') ? k : k.toLowerCase(), imp ? v.replace(/\s*!\s*important$/i, '') : v, imp ? 'important' : '']);
    }
    return out;
  };
  const ser = (list) => list.map(([k, v, p]) => k + ': ' + v + (p ? ' !important' : '') + ';').join(' ');
  // One class for inline styles (backed by the style attribute), rule styles (backed by a
  // CSSStyleRule) and computed styles (read-only, from Stylo).
  class CSSStyleDeclaration {
    get cssText() { return this.__computed ? '' : ser(this.__get()); }
    set cssText(v) { if (this.__computed) fail('Read-only', 'NoModificationAllowedError'); this.__set(decls(v)); }
    get length() { return this.__computed ? 0 : this.__get().length; }
    item(i) { const l = this.__get(); return l[i] ? l[i][0] : ''; }
    getPropertyValue(k) {
      k = String(k).trim();
      if (this.__computed) return N(OP.computed, this.__computed.__id, k);
      const e = this.__get().filter((x) => x[0] === (k.startsWith('--') ? k : k.toLowerCase())).pop();
      return e ? e[1] : '';
    }
    getPropertyPriority(k) { const e = this.__get().filter((x) => x[0] === String(k).toLowerCase()).pop(); return e ? e[2] : ''; }
    setProperty(k, v, prio) {
      if (this.__computed) fail("Failed to execute 'setProperty' on 'CSSStyleDeclaration': These styles are computed, and therefore read-only.", 'NoModificationAllowedError');
      k = String(k).trim(); if (!k.startsWith('--')) k = k.toLowerCase();
      v = v == null ? '' : String(v).trim();
      const l = this.__get().filter((x) => x[0] !== k);
      if (v !== '') l.push([k, v, String(prio || '').toLowerCase() === 'important' ? 'important' : '']);
      this.__set(l);
    }
    removeProperty(k) { const old = this.getPropertyValue(k); this.setProperty(k, ''); return old; }
    get parentRule() { return this.__rule || null; }
    get cssFloat() { return this.getPropertyValue('float'); }
    set cssFloat(v) { this.setProperty('float', v); }
    [Symbol.iterator]() { return this.__get().map((x) => x[0])[Symbol.iterator](); }
  }
  // Property access by name (style.backgroundColor, style['background-color']) via a proxy.
  const styleProxy = (target) => new Proxy(target, {
    get(t, k, recv) {
      if (typeof k !== 'string' || k in t) return Reflect.get(t, k, recv);
      if (/^\d+$/.test(k)) return t.item(Number(k));
      return t.getPropertyValue(kebab(k));
    },
    set(t, k, v) {
      if (typeof k !== 'string' || k in t || k.startsWith('__')) { t[k] = v; return true; }
      t.setProperty(kebab(k), v);
      return true;
    },
    has(t, k) { return k in t || (typeof k === 'string' && t.getPropertyValue(kebab(k)) !== ''); },
  });
  const inline = new WeakMap();
  def(EP, 'style', {
    get() {
      let s = inline.get(this);
      if (!s) {
        const el = this, d = Object.create(CSSStyleDeclaration.prototype);
        d.__get = () => decls(el.getAttribute('style'));
        d.__set = (l) => { const t = ser(l); if (t || el.hasAttribute('style')) el.setAttribute('style', t); };
        inline.set(this, (s = styleProxy(d)));
      }
      return s;
    },
    set(v) { this.setAttribute('style', String(v)); },
  });
  W.getComputedStyle = function (el, pseudo) {
    if (!el || el.__id === undefined) throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
    const d = Object.create(CSSStyleDeclaration.prototype);
    d.__computed = el;
    d.__get = () => [];
    void pseudo; // ponytail: pseudo-elements report the element's own style
    return styleProxy(d);
  };

  // ------------------------------------------------------------------ CSSOM: style sheets
  // Top-level rules of a sheet's text; nested groups (@media) keep their text as one rule.
  function splitRules(css) {
    const out = [];
    let depth = 0, start = 0, q = null;
    css = String(css).replace(/\/\*[\s\S]*?\*\//g, '');
    for (let i = 0; i < css.length; i++) {
      const c = css[i];
      if (q) { if (c === '\\') i++; else if (c === q) q = null; continue; }
      if (c === '"' || c === "'") q = c;
      else if (c === '{') depth++;
      else if (c === '}') { depth--; if (depth === 0) { out.push(css.slice(start, i + 1).trim()); start = i + 1; } }
      else if (c === ';' && depth === 0) { const r = css.slice(start, i + 1).trim(); if (r.startsWith('@')) out.push(r); start = i + 1; }
    }
    return out.filter(Boolean);
  }
  const STYLE_RULE = 1, IMPORT_RULE = 3, MEDIA_RULE = 4, FONT_FACE_RULE = 5, KEYFRAMES_RULE = 7, SUPPORTS_RULE = 12;
  class CSSRule {
    get cssText() { return this.__text; }
    get parentStyleSheet() { return this.__sheet || null; }
    get parentRule() { return null; }
  }
  Object.assign(CSSRule, { STYLE_RULE, CHARSET_RULE: 2, IMPORT_RULE, MEDIA_RULE, FONT_FACE_RULE, PAGE_RULE: 6, KEYFRAMES_RULE, KEYFRAME_RULE: 8, NAMESPACE_RULE: 10, SUPPORTS_RULE });
  class CSSStyleRule extends CSSRule {
    get type() { return STYLE_RULE; }
    get selectorText() { return this.__text.slice(0, this.__text.indexOf('{')).trim(); }
    get style() {
      if (!this.__style) {
        const r = this, d = Object.create(CSSStyleDeclaration.prototype);
        d.__rule = r;
        d.__get = () => decls(r.__text.slice(r.__text.indexOf('{') + 1, r.__text.lastIndexOf('}')));
        d.__set = (l) => { r.__text = r.selectorText + ' { ' + ser(l) + ' }'; if (r.__sheet) r.__sheet.__sync(); };
        this.__style = styleProxy(d);
      }
      return this.__style;
    }
  }
  class CSSGroupingRule extends CSSRule {
    get cssRules() { return ruleList(splitRules(this.__text.slice(this.__text.indexOf('{') + 1, this.__text.lastIndexOf('}'))).map((t) => makeRule(t, null))); }
    insertRule() { fail('Not supported on nested rules', 'NotSupportedError'); }
    deleteRule() { fail('Not supported on nested rules', 'NotSupportedError'); }
  }
  class CSSConditionRule extends CSSGroupingRule { get conditionText() { return this.__text.slice(this.__text.indexOf(' ') + 1, this.__text.indexOf('{')).trim(); } }
  class CSSMediaRule extends CSSConditionRule { get type() { return MEDIA_RULE; } get media() { return mediaList(this.conditionText); } }
  class CSSSupportsRule extends CSSConditionRule { get type() { return SUPPORTS_RULE; } }
  class CSSImportRule extends CSSRule { get type() { return IMPORT_RULE; } get href() { const m = /url\(\s*['"]?([^'")]+)|['"]([^'"]+)/.exec(this.__text); return m ? m[1] || m[2] : ''; } get styleSheet() { return null; } }
  class CSSFontFaceRule extends CSSRule { get type() { return FONT_FACE_RULE; } }
  class CSSKeyframesRule extends CSSRule { get type() { return KEYFRAMES_RULE; } get name() { return (/@[\w-]*keyframes\s+([^\s{]+)/.exec(this.__text) || [])[1] || ''; } }
  function makeRule(text, sheet) {
    const t = text.trimStart().toLowerCase();
    const C = !t.startsWith('@') ? CSSStyleRule : t.startsWith('@media') ? CSSMediaRule : t.startsWith('@supports') ? CSSSupportsRule : t.startsWith('@import') ? CSSImportRule
      : t.startsWith('@font-face') ? CSSFontFaceRule : /^@[\w-]*keyframes/.test(t) ? CSSKeyframesRule : /\{/.test(t) ? CSSGroupingRule : CSSRule;
    const r = Object.create(C.prototype);
    r.__text = text;
    r.__sheet = sheet;
    return r;
  }
  const ruleList = (arr) => { arr.item = (i) => arr[i] || null; Object.setPrototypeOf(arr, CSSRuleList.prototype); return arr; };
  class CSSRuleList extends Array { item(i) { return this[i] || null; } }
  function mediaList(text) {
    const l = String(text || '').split(',').map((s) => s.trim()).filter(Boolean);
    Object.setPrototypeOf(l, MediaList.prototype);
    return l;
  }
  class MediaList extends Array {
    get mediaText() { return this.join(', '); }
    item(i) { return this[i] || null; }
    appendMedium(m) { if (!this.includes(m)) this.push(m); }
    deleteMedium(m) { const i = this.indexOf(m); if (i >= 0) this.splice(i, 1); }
    toString() { return this.mediaText; }
  }
  // Sheets of <style> and <link rel=stylesheet>, cached per element. A <style> sheet's
  // rules are its text; changing them rewrites the text (Blitz re-parses it). A <link>
  // sheet's rules are not available to script (as for a cross-origin sheet).
  const sheets = new WeakMap();
  const PlatformSheet = globalThis.CSSStyleSheet;
  function sheetOf(el) {
    let s = sheets.get(el);
    if (!s) {
      s = Object.create(PlatformSheet.prototype);
      Object.defineProperties(s, {
        ownerNode: { value: el }, __el: { value: el }, __rules: { value: null, writable: true }, __text: { value: null, writable: true },
      });
      sheets.set(el, s);
    }
    return s;
  }
  const isLink = (s) => s.__el && s.__el.localName === 'link';
  const ownRules = (s) => {
    if (isLink(s)) fail("Failed to read the 'cssRules' property from 'CSSStyleSheet': Cannot access rules", 'SecurityError');
    const text = s.__el.textContent;
    if (s.__text !== text) { s.__text = text; s.__rules = splitRules(text).map((t) => makeRule(t, s)); }
    return s.__rules;
  };
  const P = PlatformSheet.prototype;
  // Constructed sheets (platform.js) keep their own rule array.
  def(P, 'cssRules', { get() { return this.__el ? ruleList(ownRules(this).slice()) : this.__cr || (this.__cr = []); }, set(v) { this.__cr = v; } });
  def(P, 'rules', { get() { return this.cssRules; } });
  def(P, 'href', { get() { if (!this.__el || !isLink(this)) return null; return this.__el.href || null; } });
  def(P, 'media', { get() { return mediaList(this.__el ? this.__el.getAttribute('media') : ''); } });
  def(P, 'title', { get() { return this.__el ? this.__el.getAttribute('title') : null; } });
  def(P, 'type', { get() { return 'text/css'; } });
  def(P, 'ownerRule', { get() { return null; } });
  def(P, 'parentStyleSheet', { get() { return null; } });
  def(P, 'ownerNode', { get() { return null; } });
  const origInsert = P.insertRule, origDelete = P.deleteRule;
  P.__sync = function () { if (this.__el) { const t = this.__rules.map((r) => r.__text).join('\n'); this.__text = t; this.__el.textContent = t; } };
  P.insertRule = function (rule, index) {
    if (!this.__el) return origInsert.call(this, rule, index);
    const rules = ownRules(this);
    index = index === undefined ? 0 : Number(index);
    if (index < 0 || index > rules.length) fail('The index provided (' + index + ') is larger than the maximum index (' + rules.length + ').', 'IndexSizeError');
    const parsed = splitRules(rule);
    if (parsed.length !== 1) fail("Failed to parse the rule '" + rule + "'.", 'SyntaxError');
    rules.splice(index, 0, makeRule(parsed[0], this));
    this.__sync();
    return index;
  };
  P.deleteRule = function (index) {
    if (!this.__el) return origDelete.call(this, index);
    const rules = ownRules(this);
    if (index < 0 || index >= rules.length) fail('The index provided (' + index + ') is outside the range.', 'IndexSizeError');
    rules.splice(index, 1);
    this.__sync();
  };
  class StyleSheetList extends Array { item(i) { return this[i] || null; } }
  def(document, 'styleSheets', {
    get() {
      const l = document.querySelectorAll('style,link[rel~="stylesheet" i]').filter((n) => n.localName === 'style' || /(^|\s)stylesheet(\s|$)/i.test(n.getAttribute('rel') || '')).map(sheetOf);
      Object.setPrototypeOf(l, StyleSheetList.prototype);
      return l;
    },
  });
  for (const C of [globalThis.HTMLStyleElement, globalThis.HTMLLinkElement]) if (C) def(C.prototype, 'sheet', { get() { return this.localName === 'link' && !/stylesheet/i.test(this.getAttribute('rel') || '') ? null : this.isConnected ? sheetOf(this) : null; } });
  Object.assign(W, { CSSStyleDeclaration, CSSRule, CSSStyleRule, CSSGroupingRule, CSSConditionRule, CSSMediaRule, CSSSupportsRule, CSSImportRule, CSSFontFaceRule, CSSKeyframesRule, CSSRuleList, MediaList, StyleSheetList });
  W.CSSKeyframeRule = W.CSSKeyframeRule || class CSSKeyframeRule extends CSSRule {};
  W.CSSPageRule = W.CSSPageRule || class CSSPageRule extends CSSRule {};
  W.CSSNamespaceRule = W.CSSNamespaceRule || class CSSNamespaceRule extends CSSRule {};
  // CSS.escape (CSSOM 2.1), CSS.supports through the engine's parser via a probe element.
  const escape = (s) => {
    s = String(s);
    let out = '';
    for (let i = 0; i < s.length; i++) {
      const c = s.charCodeAt(i);
      if (c === 0) out += '\uFFFD';
      else if ((c >= 1 && c <= 31) || c === 127 || (i === 0 && c >= 48 && c <= 57) || (i === 1 && c >= 48 && c <= 57 && s.charCodeAt(0) === 45)) out += '\\' + c.toString(16) + ' ';
      else if (i === 0 && c === 45 && s.length === 1) out += '\\-';
      else if (c >= 128 || c === 45 || c === 95 || (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122)) out += s[i];
      else out += '\\' + s[i];
    }
    return out;
  };
  W.CSS = Object.assign(W.CSS || {}, { escape, supports: W.CSS && W.CSS.supports ? W.CSS.supports : () => true });

  // ------------------------------------------------------------------ CSSOM View geometry
  const G = (el) => N(OP.geom, el.__id) || [];
  const isRoot = (el) => el === document.documentElement;
  const isBody = (el) => el === document.body;
  def(EP, 'offsetLeft', { get() { return Math.round(G(this)[0] || 0); } });
  def(EP, 'offsetTop', { get() { return Math.round(G(this)[1] || 0); } });
  def(EP, 'offsetWidth', { get() { return Math.round(G(this)[2] || 0); } });
  def(EP, 'offsetHeight', { get() { return Math.round(G(this)[3] || 0); } });
  def(EP, 'offsetParent', { get() { if (isRoot(this) || isBody(this)) return null; const p = G(this)[4]; return p >= 0 ? wrap(p) : null; } });
  def(EP, 'clientLeft', { get() { return Math.round(G(this)[5] || 0); } });
  def(EP, 'clientTop', { get() { return Math.round(G(this)[6] || 0); } });
  def(EP, 'clientWidth', { get() { return isRoot(this) ? W.innerWidth : Math.round(G(this)[7] || 0); } });
  def(EP, 'clientHeight', { get() { return isRoot(this) ? W.innerHeight : Math.round(G(this)[8] || 0); } });
  def(EP, 'scrollWidth', { get() { return Math.round(G(this)[9] || 0); } });
  def(EP, 'scrollHeight', { get() { return Math.round(G(this)[10] || 0); } });
  def(EP, 'scrollLeft', { get() { return isRoot(this) || isBody(this) ? W.scrollX : G(this)[11] || 0; }, set(v) { if (isRoot(this) || isBody(this)) W.scrollTo(Number(v) || 0, W.scrollY); } });
  def(EP, 'scrollTop', { get() { return isRoot(this) || isBody(this) ? W.scrollY : G(this)[12] || 0; }, set(v) { if (isRoot(this) || isBody(this)) W.scrollTo(W.scrollX, Number(v) || 0); } });
  def(W, 'scrollX', { get: () => 0 });
  def(W, 'pageXOffset', { get: () => 0 });
  class DOMRectReadOnly {
    constructor(x, y, w, h) { this.x = +x || 0; this.y = +y || 0; this.width = +w || 0; this.height = +h || 0; }
    get left() { return Math.min(this.x, this.x + this.width); }
    get top() { return Math.min(this.y, this.y + this.height); }
    get right() { return Math.max(this.x, this.x + this.width); }
    get bottom() { return Math.max(this.y, this.y + this.height); }
    toJSON() { return { x: this.x, y: this.y, width: this.width, height: this.height, top: this.top, right: this.right, bottom: this.bottom, left: this.left }; }
    static fromRect(r) { return new this(r && r.x, r && r.y, r && r.width, r && r.height); }
  }
  class DOMRect extends DOMRectReadOnly {}
  const rectOf = (el) => { const [x, y, w, h] = N(OP.rect, el.__id); return new DOMRect(x, y, w, h); };
  EP.getBoundingClientRect = function () { return rectOf(this); };
  EP.getClientRects = function () { const r = rectOf(this); const l = r.width || r.height ? [r] : []; l.item = (i) => l[i] || null; return l; };
  Object.assign(W, { DOMRect, DOMRectReadOnly });

  // ------------------------------------------------------------------ observers
  // Checked by the engine after DOM or scroll changes, right before paint
  // (jsdom.rs run_frame -> __sarko_observe). Returns 1 while any target is observed.
  const ios = new Set(), ros = new Set();
  const visibleRect = (el) => (el && el.isConnected ? el.getBoundingClientRect() : null);
  const margin = (m, w, h) => {
    const p = String(m || '0px').trim().split(/\s+/).map((v, i) => (v.endsWith('%') ? (parseFloat(v) / 100) * (i % 2 ? w : h) : parseFloat(v) || 0));
    const [t, r = t, b = t, l = r] = p;
    return { t, r, b, l };
  };
  class IntersectionObserverEntry { constructor(o) { Object.assign(this, o); } }
  class IntersectionObserver {
    constructor(cb, opts) {
      if (typeof cb !== 'function') throw new TypeError("Failed to construct 'IntersectionObserver': The callback provided as parameter 1 is not a function.");
      opts = opts || {};
      let th = opts.threshold === undefined ? [0] : Array.isArray(opts.threshold) ? opts.threshold.slice() : [opts.threshold];
      th = th.map(Number);
      if (th.some((t) => !(t >= 0 && t <= 1))) throw new RangeError('Threshold values must be numbers between 0 and 1');
      th.sort((a, b) => a - b);
      Object.defineProperties(this, { root: { value: opts.root || null, enumerable: true }, rootMargin: { value: opts.rootMargin || '0px 0px 0px 0px', enumerable: true }, thresholds: { value: Object.freeze(th), enumerable: true } });
      this.__cb = cb; this.__t = new Map(); this.__q = [];
    }
    observe(el) { if (!this.__t.has(el)) { this.__t.set(el, { idx: -1, hit: null }); ios.add(this); N(OP.observe); } }
    unobserve(el) { this.__t.delete(el); if (!this.__t.size) ios.delete(this); }
    disconnect() { this.__t.clear(); ios.delete(this); }
    takeRecords() { const q = this.__q; this.__q = []; return q; }
    __check(now) {
      const vw = W.innerWidth, vh = W.innerHeight;
      const rr = this.root && this.root.getBoundingClientRect ? this.root.getBoundingClientRect() : new DOMRect(0, 0, vw, vh);
      const m = margin(this.rootMargin, rr.width, rr.height);
      const rb = new DOMRect(rr.left - m.l, rr.top - m.t, rr.width + m.l + m.r, rr.height + m.t + m.b);
      for (const [el, st] of this.__t) {
        const r = visibleRect(el) || new DOMRect(0, 0, 0, 0);
        const x0 = Math.max(r.left, rb.left), y0 = Math.max(r.top, rb.top), x1 = Math.min(r.right, rb.right), y1 = Math.min(r.bottom, rb.bottom);
        const hit = !!el.isConnected && x1 >= x0 && y1 >= y0 && (!this.root || this.root.contains(el));
        const ir = hit ? new DOMRect(x0, y0, x1 - x0, y1 - y0) : new DOMRect(0, 0, 0, 0);
        const area = r.width * r.height;
        const ratio = hit ? (area > 0 ? (ir.width * ir.height) / area : 1) : 0;
        let idx = 0;
        while (idx < this.thresholds.length && this.thresholds[idx] <= ratio) idx++;
        if (!hit) idx = 0;
        if (idx !== st.idx || hit !== st.hit) {
          st.idx = idx; st.hit = hit;
          this.__q.push(new IntersectionObserverEntry({ time: now, rootBounds: this.root ? rr : rb, boundingClientRect: r, intersectionRect: ir, isIntersecting: hit, intersectionRatio: ratio, target: el, isVisible: false }));
        }
      }
    }
  }
  const sizeOf = (el) => {
    const g = G(el);
    const bw = g[2] || 0, bh = g[3] || 0;
    const cw = Math.max(0, (g[7] || 0) - (g[13] || 0) - (g[15] || 0)), ch = Math.max(0, (g[8] || 0) - (g[14] || 0) - (g[16] || 0));
    return { bw, bh, cw, ch, px: g[13] || 0, py: g[14] || 0 };
  };
  class ResizeObserverEntry { constructor(o) { Object.assign(this, o); } }
  class ResizeObserver {
    constructor(cb) {
      if (typeof cb !== 'function') throw new TypeError("Failed to construct 'ResizeObserver': The callback provided as parameter 1 is not a function.");
      this.__cb = cb; this.__t = new Map();
    }
    observe(el, opts) { this.__t.set(el, { box: (opts && opts.box) || 'content-box', last: null }); ros.add(this); N(OP.observe); }
    unobserve(el) { this.__t.delete(el); if (!this.__t.size) ros.delete(this); }
    disconnect() { this.__t.clear(); ros.delete(this); }
    __check() {
      const out = [];
      for (const [el, st] of this.__t) {
        const s = el.isConnected ? sizeOf(el) : { bw: 0, bh: 0, cw: 0, ch: 0, px: 0, py: 0 };
        const key = st.box === 'border-box' ? s.bw + 'x' + s.bh : s.cw + 'x' + s.ch;
        if (key === st.last) continue;
        st.last = key;
        const size = (i, b) => Object.freeze([{ inlineSize: i, blockSize: b }]);
        out.push(new ResizeObserverEntry({ target: el, contentRect: new DOMRectReadOnly(s.px, s.py, s.cw, s.ch), contentBoxSize: size(s.cw, s.ch), borderBoxSize: size(s.bw, s.bh), devicePixelContentBoxSize: size(s.cw, s.ch) }));
      }
      return out;
    }
  }
  W.__sarko_observe = () => {
    const now = W.performance.now();
    for (const o of [...ios]) {
      o.__check(now);
      if (o.__q.length) { const q = o.takeRecords(); try { o.__cb.call(o, q, o); } catch (e) { report(e); } }
    }
    for (const o of [...ros]) {
      const entries = o.__check();
      if (entries.length) { try { o.__cb.call(o, entries, o); } catch (e) { report(e); } }
    }
    return ios.size || ros.size ? 1 : 0;
  };
  Object.assign(W, { IntersectionObserver, IntersectionObserverEntry, ResizeObserver, ResizeObserverEntry });

  // MutationObserver over the DOM methods page script calls (the parser's own insertions
  // before load are not reported, which is what the spec observes anyway: scripts attach
  // observers after the nodes they watch exist).
  const mos = new Set();
  let moQueued = false;
  class MutationRecord { constructor(o) { Object.assign(this, { type: '', target: null, addedNodes: [], removedNodes: [], previousSibling: null, nextSibling: null, attributeName: null, attributeNamespace: null, oldValue: null }, o); } }
  class MutationObserver {
    constructor(cb) {
      if (typeof cb !== 'function') throw new TypeError("Failed to construct 'MutationObserver': The callback provided as parameter 1 is not a function.");
      this.__cb = cb; this.__t = new Map(); this.__q = [];
    }
    observe(target, o) {
      if (!target || target.__id === undefined) throw new TypeError("Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'.");
      o = Object.assign({}, o);
      if (o.attributeOldValue !== undefined || o.attributeFilter !== undefined) o.attributes = o.attributes === undefined ? true : o.attributes;
      if (o.characterDataOldValue !== undefined) o.characterData = o.characterData === undefined ? true : o.characterData;
      if (!o.childList && !o.attributes && !o.characterData) throw new TypeError("Failed to execute 'observe' on 'MutationObserver': The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.");
      this.__t.set(target, o);
      mos.add(this);
    }
    disconnect() { this.__t.clear(); this.__q = []; mos.delete(this); }
    takeRecords() { const q = this.__q; this.__q = []; return q; }
  }
  function notify(type, target, rec, attr, old) {
    if (!mos.size) return;
    for (const mo of mos) {
      let hit = null;
      for (const [node, o] of mo.__t) {
        if (node !== target && !(o.subtree && node.contains(target))) continue;
        if (type === 'childList' && !o.childList) continue;
        if (type === 'attributes' && (!o.attributes || (o.attributeFilter && !o.attributeFilter.includes(attr)))) continue;
        if (type === 'characterData' && !o.characterData) continue;
        hit = o;
        break;
      }
      if (!hit) continue;
      const keepOld = type === 'attributes' ? hit.attributeOldValue : type === 'characterData' ? hit.characterDataOldValue : false;
      mo.__q.push(new MutationRecord(Object.assign({ type, target, attributeName: attr || null, oldValue: keepOld ? old : null }, rec)));
      if (!moQueued) {
        moQueued = true;
        queueMicrotask(() => {
          moQueued = false;
          for (const m of [...mos]) { const q = m.takeRecords(); if (q.length) { try { m.__cb.call(m, q, m); } catch (e) { report(e); } } }
        });
      }
    }
  }
  const origIns = NP.insertBefore, origRem = NP.removeChild;
  NP.insertBefore = function (c, r) {
    if (!mos.size) return origIns.call(this, c, r);
    const added = c && c.nodeType === 11 ? c.childNodes : [c];
    const from = c && c.parentNode;
    if (from && c.nodeType !== 11) notify('childList', from, { removedNodes: [c], previousSibling: c.previousSibling, nextSibling: c.nextSibling });
    const prev = r ? r.previousSibling : this.lastChild;
    const out = origIns.call(this, c, r);
    if (added.length) notify('childList', this, { addedNodes: added, previousSibling: prev, nextSibling: r || null });
    return out;
  };
  NP.removeChild = function (c) {
    if (!mos.size) return origRem.call(this, c);
    const prev = c.previousSibling, next = c.nextSibling;
    const out = origRem.call(this, c);
    notify('childList', this, { removedNodes: [c], previousSibling: prev, nextSibling: next });
    return out;
  };
  const origSet = EP.setAttribute, origRemA = EP.removeAttribute;
  EP.setAttribute = function (k, v) {
    if (!mos.size) return origSet.call(this, k, v);
    const old = this.getAttribute(k);
    const out = origSet.call(this, k, v);
    notify('attributes', this, {}, String(k).toLowerCase(), old);
    return out;
  };
  EP.removeAttribute = function (k) {
    if (!mos.size) return origRemA.call(this, k);
    const old = this.getAttribute(k);
    const out = origRemA.call(this, k);
    if (old !== null) notify('attributes', this, {}, String(k).toLowerCase(), old);
    return out;
  };
  for (const [proto, key] of [[EP, 'innerHTML'], [NP, 'textContent']]) {
    const d = Object.getOwnPropertyDescriptor(proto, key);
    def(proto, key, {
      get: d.get,
      set(v) {
        if (!mos.size || this.nodeType === 3 || this.nodeType === 8) {
          const old = mos.size ? this.data : null;
          d.set.call(this, v);
          if (mos.size) notify('characterData', this, {}, null, old);
          return;
        }
        const removed = this.childNodes;
        d.set.call(this, v);
        notify('childList', this, { removedNodes: removed, addedNodes: this.childNodes });
      },
    });
  }
  for (const k of ['data', 'nodeValue']) {
    const d = Object.getOwnPropertyDescriptor(NP, k);
    if (d && d.set) def(NP, k, { get: d.get, set(v) { if (this.nodeType === 3 || this.nodeType === 8) this.textContent = v; else d.set.call(this, v); } });
  }
  Object.assign(W, { MutationObserver, MutationRecord, WebKitMutationObserver: MutationObserver });

  // ------------------------------------------------------------------ URL, URLSearchParams
  const PARTS = ['href', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin'];
  const parse = (input, base) => {
    const s = base === undefined ? N(OP.urlParse, String(input)) : N(OP.urlParse, String(input), String(base));
    return s === null || s === undefined ? null : s.split('\x1f');
  };
  // application/x-www-form-urlencoded (URL standard 5).
  const formDecode = (s) => { try { return decodeURIComponent(s.replace(/\+/g, ' ')); } catch (e) { return unescape(s.replace(/\+/g, ' ')); } };
  const formEncode = (s) => encodeURIComponent(String(s).replace(/\r?\n|\r/g, '\r\n')).replace(/%20/g, '+').replace(/[!'()~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
  const lone = (s) => String(s).replace(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(^|[^\uD800-\uDBFF])[\uDC00-\uDFFF]/g, (m) => m.replace(/[\uD800-\uDFFF]/, '\uFFFD'));
  class URLSearchParams {
    constructor(init) {
      Object.defineProperty(this, '__l', { value: [], writable: true });
      Object.defineProperty(this, '__url', { value: null, writable: true });
      if (init === undefined || init === null) return;
      if (typeof init === 'object' || typeof init === 'function') {
        if (typeof init[Symbol.iterator] === 'function') {
          for (const pair of init) {
            const p = Array.from(pair);
            if (p.length !== 2) throw new TypeError("Failed to construct 'URLSearchParams': Sequence initializer must only contain pair elements");
            this.__l.push([lone(p[0]), lone(p[1])]);
          }
        } else for (const k of Object.keys(init)) this.__l.push([lone(k), lone(init[k])]);
      } else this.__parse(String(init).replace(/^\?/, ''));
    }
    __parse(s) { this.__l = s.split('&').filter(Boolean).map((part) => { const i = part.indexOf('='); return i < 0 ? [formDecode(part), ''] : [formDecode(part.slice(0, i)), formDecode(part.slice(i + 1))]; }); }
    __update() { if (this.__url) this.__url.__apply(N(OP.urlSet, this.__url.href, 'search', this.toString())); }
    get size() { return this.__l.length; }
    append(k, v) { this.__l.push([lone(k), lone(v)]); this.__update(); }
    delete(k, v) { k = lone(k); this.__l = this.__l.filter((x) => !(x[0] === k && (v === undefined || x[1] === lone(v)))); this.__update(); }
    get(k) { k = lone(k); const e = this.__l.find((x) => x[0] === k); return e ? e[1] : null; }
    getAll(k) { k = lone(k); return this.__l.filter((x) => x[0] === k).map((x) => x[1]); }
    has(k, v) { k = lone(k); return this.__l.some((x) => x[0] === k && (v === undefined || x[1] === lone(v))); }
    set(k, v) {
      k = lone(k); v = lone(v);
      const i = this.__l.findIndex((x) => x[0] === k);
      if (i < 0) this.__l.push([k, v]);
      else { this.__l[i] = [k, v]; this.__l = this.__l.filter((x, j) => j <= i || x[0] !== k); }
      this.__update();
    }
    sort() {
      const cmp = (a, b) => { for (let i = 0; i < Math.min(a.length, b.length); i++) { const d = a.charCodeAt(i) - b.charCodeAt(i); if (d) return d; } return a.length - b.length; };
      this.__l = this.__l.map((x, i) => [x, i]).sort((a, b) => cmp(a[0][0], b[0][0]) || a[1] - b[1]).map((x) => x[0]);
      this.__update();
    }
    forEach(fn, self) { for (const [k, v] of this.__l.slice()) fn.call(self, v, k, this); }
    keys() { return this.__l.map((x) => x[0])[Symbol.iterator](); }
    values() { return this.__l.map((x) => x[1])[Symbol.iterator](); }
    entries() { return this.__l.map((x) => [x[0], x[1]])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
    toString() { return this.__l.map(([k, v]) => formEncode(k) + '=' + formEncode(v)).join('&'); }
    get [Symbol.toStringTag]() { return 'URLSearchParams'; }
  }
  class URL {
    constructor(url, base) {
      if (arguments.length === 0) throw new TypeError("Failed to construct 'URL': 1 argument required, but only 0 present.");
      const p = parse(lone(url), base === undefined ? undefined : lone(base));
      if (!p) throw new TypeError("Failed to construct 'URL': Invalid URL");
      Object.defineProperty(this, '__p', { value: p, writable: true });
      const sp = new URLSearchParams(p[8]);
      sp.__url = this;
      Object.defineProperty(this, '__sp', { value: sp });
    }
    __apply(p) { if (p) { this.__p = p; } }
    get searchParams() { return this.__sp; }
    toString() { return this.href; }
    toJSON() { return this.href; }
    static canParse(url, base) { return parse(url, base) !== null; }
    static parse(url, base) { try { return new URL(url, base); } catch (e) { return null; } }
  }
  PARTS.forEach((k, i) => {
    def(URL.prototype, k, {
      get() { return this.__p[i]; },
      set: k === 'origin' ? undefined : function (v) {
        if (k === 'href') {
          const p = parse(lone(v));
          if (!p) throw new TypeError("Failed to set the 'href' property on 'URL': Invalid URL");
          this.__p = p;
        } else this.__apply(N(OP.urlSet, this.__p[0], k, lone(v)));
        if (k === 'href' || k === 'search') this.__sp.__parse(this.__p[8].replace(/^\?/, ''));
      },
      enumerable: true,
    });
  });
  // URL.createObjectURL / revokeObjectURL: web.js (it keeps the Blob for workers).
  W.URL = URL;
  W.webkitURL = URL;
  W.URLSearchParams = URLSearchParams;

  // ------------------------------------------------------------------ encoding
  const LABELS = { 'utf-8': ['unicode-1-1-utf-8', 'unicode11utf8', 'unicode20utf8', 'utf-8', 'utf8', 'x-unicode20utf8'], 'utf-16le': ['csunicode', 'iso-10646-ucs-2', 'ucs-2', 'unicode', 'unicodefeff', 'utf-16', 'utf-16le'],
    'utf-16be': ['unicodefffe', 'utf-16be'], 'windows-1252': ['ansi_x3.4-1968', 'ascii', 'cp1252', 'cp819', 'csisolatin1', 'ibm819', 'iso-8859-1', 'iso-ir-100', 'iso8859-1', 'iso88591', 'iso_8859-1', 'iso_8859-1:1987', 'l1', 'latin1', 'us-ascii', 'windows-1252', 'x-cp1252'] };
  const encodingOf = (label) => { label = String(label).trim().toLowerCase(); for (const [k, v] of Object.entries(LABELS)) if (v.includes(label)) return k; return null; };
  const W1252 = [0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039, 0x152, 0x8d, 0x17d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x2dc, 0x2122, 0x161, 0x203a, 0x153, 0x9d, 0x17e, 0x178];
  const bytesOf = (b) => (b === undefined ? new Uint8Array(0) : b instanceof ArrayBuffer ? new Uint8Array(b) : ArrayBuffer.isView(b) ? new Uint8Array(b.buffer, b.byteOffset, b.byteLength) : (() => { throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'."); })());
  function utf8Encode(s) {
    s = String(s);
    const out = new Uint8Array(s.length * 3);
    let n = 0;
    for (let i = 0; i < s.length; i++) {
      let c = s.charCodeAt(i);
      if (c >= 0xd800 && c <= 0xdfff) {
        const d = s.charCodeAt(i + 1);
        if (c < 0xdc00 && d >= 0xdc00 && d <= 0xdfff) { c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00); i++; } else c = 0xfffd;
      }
      if (c < 0x80) out[n++] = c;
      else if (c < 0x800) { out[n++] = 0xc0 | (c >> 6); out[n++] = 0x80 | (c & 63); }
      else if (c < 0x10000) { out[n++] = 0xe0 | (c >> 12); out[n++] = 0x80 | ((c >> 6) & 63); out[n++] = 0x80 | (c & 63); }
      else { out[n++] = 0xf0 | (c >> 18); out[n++] = 0x80 | ((c >> 12) & 63); out[n++] = 0x80 | ((c >> 6) & 63); out[n++] = 0x80 | (c & 63); }
    }
    return out.slice(0, n);
  }
  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(s) { return utf8Encode(s === undefined ? '' : s); }
    encodeInto(s, dest) {
      s = String(s);
      let read = 0, written = 0;
      for (let i = 0; i < s.length; i++) {
        const pair = s.charCodeAt(i) >= 0xd800 && s.charCodeAt(i) < 0xdc00 && s.charCodeAt(i + 1) >= 0xdc00 && s.charCodeAt(i + 1) <= 0xdfff;
        const b = utf8Encode(pair ? s.slice(i, i + 2) : s[i]);
        if (written + b.length > dest.length) break;
        dest.set(b, written);
        written += b.length;
        read += pair ? 2 : 1;
        if (pair) i++;
      }
      return { read, written };
    }
  }
  // UTF-8 decoder with the WHATWG error handling (maximal subparts become U+FFFD).
  function utf8Decode(b, st, fatal, flush) {
    let s = '';
    let i = 0;
    const bytes = st.pending.length ? Uint8Array.from([...st.pending, ...b]) : b;
    st.pending = [];
    const bad = () => { if (fatal) throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid for encoding utf-8"); s += '\uFFFD'; };
    while (i < bytes.length) {
      const c = bytes[i];
      if (c < 0x80) { s += String.fromCharCode(c); i++; continue; }
      let need = 0, cp = 0, lo = 0x80, hi = 0xbf;
      if (c >= 0xc2 && c <= 0xdf) { need = 1; cp = c & 0x1f; }
      else if (c >= 0xe0 && c <= 0xef) { need = 2; cp = c & 0xf; if (c === 0xe0) lo = 0xa0; if (c === 0xed) hi = 0x9f; }
      else if (c >= 0xf0 && c <= 0xf4) { need = 3; cp = c & 7; if (c === 0xf0) lo = 0x90; if (c === 0xf4) hi = 0x8f; }
      else { bad(); i++; continue; }
      let j = 1;
      for (; j <= need; j++) {
        if (i + j >= bytes.length) break;
        const d = bytes[i + j];
        if (d < (j === 1 ? lo : 0x80) || d > (j === 1 ? hi : 0xbf)) break;
        cp = (cp << 6) | (d & 63);
      }
      if (j > need) { s += String.fromCodePoint(cp); i += need + 1; continue; }
      if (i + j >= bytes.length && !flush) { st.pending = Array.from(bytes.subarray(i)); break; }
      bad();
      i += j;
    }
    return s;
  }
  class TextDecoder {
    constructor(label, opts) {
      const enc = encodingOf(label === undefined ? 'utf-8' : label);
      if (!enc) throw new RangeError("Failed to construct 'TextDecoder': The encoding label provided ('" + label + "') is invalid.");
      Object.defineProperty(this, '__s', { value: { enc, fatal: !!(opts && opts.fatal), ignoreBOM: !!(opts && opts.ignoreBOM), pending: [], bomSeen: false } });
    }
    get encoding() { return this.__s.enc; }
    get fatal() { return this.__s.fatal; }
    get ignoreBOM() { return this.__s.ignoreBOM; }
    decode(buf, opts) {
      const st = this.__s, stream = !!(opts && opts.stream);
      let b = bytesOf(buf);
      let out = '';
      if (st.enc === 'utf-8') out = utf8Decode(b, st, st.fatal, !stream);
      else if (st.enc === 'windows-1252') { for (const c of b) out += String.fromCharCode(c >= 0x80 && c < 0xa0 ? W1252[c - 0x80] : c); }
      else {
        const be = st.enc === 'utf-16be';
        if (st.pending.length) { b = Uint8Array.from([...st.pending, ...b]); st.pending = []; }
        const n = b.length & ~1;
        out = st.hi || '';
        st.hi = '';
        for (let i = 0; i < n; i += 2) out += String.fromCharCode(be ? (b[i] << 8) | b[i + 1] : b[i] | (b[i + 1] << 8));
        // A high surrogate at the end of a streamed chunk waits for its pair.
        if (stream && /[\uD800-\uDBFF]$/.test(out)) { st.hi = out.slice(-1); out = out.slice(0, -1); }
        if (n < b.length) { if (stream) st.pending = [b[n]]; else { if (st.fatal) throw new TypeError('The encoded data was not valid for encoding ' + st.enc); out += '\uFFFD'; } }
        if (st.fatal && out !== lone(out)) throw new TypeError('The encoded data was not valid for encoding ' + st.enc);
        out = lone(out);
      }
      if (!st.bomSeen && out.length) { st.bomSeen = true; if (!st.ignoreBOM && out.charCodeAt(0) === 0xfeff) out = out.slice(1); }
      if (!stream) { st.bomSeen = false; st.pending = []; st.hi = ''; }
      return out;
    }
  }
  Object.assign(W, { TextEncoder, TextDecoder });

  // ------------------------------------------------------------------ crypto
  const latin = (u8) => { let s = ''; for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192)); return s; };
  const unlatin = (s) => { const u = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i); return u; };
  const intArray = (a) => a instanceof Int8Array || a instanceof Uint8Array || a instanceof Uint8ClampedArray || a instanceof Int16Array || a instanceof Uint16Array || a instanceof Int32Array || a instanceof Uint32Array || (typeof BigInt64Array === 'function' && (a instanceof BigInt64Array || a instanceof BigUint64Array));
  class SubtleCrypto {
    digest(alg, data) {
      try {
        const name = typeof alg === 'string' ? alg : alg && alg.name;
        const bytes = data instanceof ArrayBuffer ? new Uint8Array(data) : ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : null;
        if (!bytes) throw new TypeError("Failed to execute 'digest' on 'SubtleCrypto': parameter 2 is not of type 'ArrayBuffer or ArrayBufferView'.");
        let out;
        try { out = N(OP.digest, String(name), latin(bytes)); } catch (e) { throw new DOMException('Unrecognized name.', 'NotSupportedError'); }
        return Promise.resolve(unlatin(out).buffer);
      } catch (e) { return Promise.reject(e); }
    }
  }
  for (const k of ['encrypt', 'decrypt', 'sign', 'verify', 'generateKey', 'deriveKey', 'deriveBits', 'importKey', 'exportKey', 'wrapKey', 'unwrapKey']) {
    SubtleCrypto.prototype[k] = function () { return Promise.reject(new DOMException('SubtleCrypto.' + k + ' is not supported', 'NotSupportedError')); };
  }
  class Crypto {
    getRandomValues(a) {
      if (!intArray(a)) throw new DOMException("Failed to execute 'getRandomValues' on 'Crypto': The provided ArrayBufferView is of type '" + (a && a.constructor && a.constructor.name) + "', which is not an integer array type.", 'TypeMismatchError');
      if (a.byteLength > 65536) throw new DOMException("Failed to execute 'getRandomValues' on 'Crypto': The ArrayBufferView's byte length (" + a.byteLength + ') exceeds the number of bytes of entropy available via this API (65536).', 'QuotaExceededError');
      new Uint8Array(a.buffer, a.byteOffset, a.byteLength).set(unlatin(N(OP.random, a.byteLength)));
      return a;
    }
    randomUUID() {
      const b = this.getRandomValues(new Uint8Array(16));
      b[6] = (b[6] & 0x0f) | 0x40; b[8] = (b[8] & 0x3f) | 0x80;
      const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
      return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20);
    }
  }
  const subtle = new SubtleCrypto();
  def(Crypto.prototype, 'subtle', { get: () => subtle });
  const crypto = new Crypto();
  def(W, 'crypto', { get: () => crypto, enumerable: true });
  Object.assign(W, { Crypto, SubtleCrypto, CryptoKey: W.CryptoKey || class CryptoKey {} });

  // ------------------------------------------------------------------ idle callbacks
  // An idle period of up to 50 ms after the tasks due now (HTML 8.1.7.4 shape).
  let nextIdle = 1;
  const idle = new Map();
  W.requestIdleCallback = (fn, opts) => {
    if (typeof fn !== 'function') throw new TypeError("Failed to execute 'requestIdleCallback' on 'Window': The callback provided as parameter 1 is not a function.");
    const id = nextIdle++;
    const timeout = opts && opts.timeout > 0 ? Number(opts.timeout) : 0;
    const start = W.performance.now();
    const run = () => {
      if (!idle.has(id)) return;
      idle.delete(id);
      const t0 = W.performance.now();
      try { fn({ didTimeout: timeout > 0 && t0 - start >= timeout, timeRemaining: () => Math.max(0, 50 - (W.performance.now() - t0)) }); } catch (e) { report(e); }
    };
    idle.set(id, setTimeout(run, 1));
    return id;
  };
  W.cancelIdleCallback = (id) => { const t = idle.get(id); if (t !== undefined) { clearTimeout(t); idle.delete(id); } };
  W.IdleDeadline = W.IdleDeadline || class IdleDeadline {};
})();
