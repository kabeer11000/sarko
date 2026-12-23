// Web-standard DOM surface for page JS (webstd stream, tasks/web-standards.md). Evaluated
// after platform.js: window self-references and named access, CSSOM (CSSStyleDeclaration,
// getComputedStyle from Stylo, document.styleSheets), CSSOM View geometry from Blitz layout,
// MutationObserver (pointer), URL / URLSearchParams (WHATWG,
// via the url crate), TextEncoder / TextDecoder, crypto, requestIdleCallback.
(function () {
  const { N, OP, wrap, report, D: PD } = globalThis.__sarko_webstd; // deleted by webstd/observers.js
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
  // Accessors that register the handler as a listener (prelude.js defineHandlers).
  const defineHandlers = W.__sarko_handlers; // later boot scripts use it too; conform-last.js deletes it
  for (const o of [EP, Object.getPrototypeOf(document)]) defineHandlers(o, handlers.filter((h) => !('on' + h in o)));
  defineHandlers(W, handlers.concat(winOnly).filter((h) => !('on' + h in W)));
  // Document-only handler (Page Visibility).
  if (!('onvisibilitychange' in document)) defineHandlers(Object.getPrototypeOf(document), ['visibilitychange']);
  // HTML "window-reflecting body element event handler set": body.onload etc. are the window's.
  if (W.HTMLBodyElement) for (const h of ['blur', 'error', 'focus', 'load', 'resize', 'scroll'].concat(winOnly)) def(W.HTMLBodyElement.prototype, 'on' + h, { get() { return W['on' + h]; }, set(v) { W['on' + h] = v; }, enumerable: true });

  // Named access on the window (HTML 7.2.2.3): an element id resolves as a global when no
  // real property has that name. A proxy between Window.prototype and EventTarget.prototype,
  // where the spec puts the WindowProperties object.
  const WP = Object.getPrototypeOf(W);
  const below = Object.getPrototypeOf(WP);
  // Every property miss on the window lands here (feature tests such as `'GPU' in window`
  // too; zone.js probes `__zone_symbol__ON_PROPERTY<type>` per event), so the by-name scan is
  // cached per name until a named element (embed, form, img, object with a name) enters,
  // leaves or is renamed (op 921, blitz-dom sarko_named_gen): other tree changes keep it.
  // The id lookup is a native hash lookup and stays live. The scan is one
  // `[name="x"]` query, which takes Stylo's single-attribute path (subtree filter + value test,
  // ~16 us on a 13k-node page), then a tag test: the four-selector list it replaces always ran
  // the full matcher on every element (~1.2 ms per miss, 55% of ES6-Complex-DOM).
  // Nothing here may call a builtin the page can replace (String.prototype.replace, Map and
  // Set methods, querySelectorAll, Array.prototype.find, Reflect.get, the localName getter): a
  // page hook that reads a global would re-enter this lookup and recurse until the stack
  // overflows, which browsers' native named access never does (Cloudflare's challenge hooks
  // such methods). Natives are captured at boot, the caches are null-prototype objects and the
  // escape is a plain index loop.
  const { apply, get: rget } = Reflect, qsa = EP.querySelectorAll, localName = EP.__lookupGetter__('localName'), doc = document;
  const NAMED_TAGS = { __proto__: null, embed: 1, form: 1, img: 1, object: 1 };
  const esc = { __proto__: null, '"': '\\"', '\\': '\\\\', '\n': '\\a ', '\r': '\\d ', '\f': '\\c ' };
  let namedGen = -1, byNameCache = Object.create(null), cached = 0;
  const named = (k) => {
    if (typeof k !== 'string' || !k || k in below) return null;
    const id = N(OP.byId, k);
    if (id !== undefined && id !== null && id >= 0) return wrap(id);
    const gen = N(921);
    if (gen !== namedGen || cached > 1024) { namedGen = gen; byNameCache = Object.create(null); cached = 0; }
    let byName = byNameCache[k];
    if (byName === undefined) {
      // Any string can be a property key (a function's source, for one): escape what a CSS
      // string cannot hold raw, so the lookup never throws.
      let q = '';
      for (let i = 0; i < k.length; i++) q += esc[k[i]] || k[i];
      const list = apply(qsa, doc, ['[name="' + q + '"]']);
      byName = null;
      for (let i = 0; i < list.length; i++) if (NAMED_TAGS[apply(localName, list[i], [])]) { byName = list[i]; break; }
      byNameCache[k] = byName;
      cached++;
    }
    return byName;
  };
  try {
    Object.setPrototypeOf(WP, new Proxy(below, {
      get(t, k, recv) { if (k in t) return rget(t, k, recv); const el = named(k); return el === null ? undefined : el; },
      has(t, k) { return k in t || named(k) !== null; },
    }));
  } catch (e) { report(e); }

  // ------------------------------------------------------------------ matchMedia, screen, UA data
  // window.matchMedia (CSSOM View): the query is evaluated natively by Stylo against the
  // document's device, as @media rules are (webstd/cssom.rs ops 1104/1105). The prelude's stub
  // answered false for every query, so sites that pick their layout from script (breakpoint
  // hooks, hover/pointer checks) served touch and tablet layouts.
  {
    const MQ_MATCH = 1104, MQ_SER = 1105, SCREEN = 1106;
    const S = new WeakMap();
    const slot = (o) => { const s = S.get(o); if (!s) throw new TypeError('Illegal invocation'); return s; };
    const live = new Set(); // WeakRefs of lists, re-evaluated on resize for `change` events
    class MediaQueryListEvent extends W.Event {
      constructor(type, init) {
        super(type, init);
        this.media = init && init.media !== undefined ? String(init.media) : '';
        this.matches = !!(init && init.matches);
      }
    }
    class MediaQueryList extends W.EventTarget {
      constructor() { throw new TypeError('Illegal constructor'); }
      get media() { return slot(this).media; }
      get matches() { return N(MQ_MATCH, slot(this).q); }
      addListener(cb) { if (cb) this.addEventListener('change', cb); }
      removeListener(cb) { if (cb) this.removeEventListener('change', cb); }
    }
    for (const k of ['media', 'matches', 'addListener', 'removeListener']) def(MediaQueryList.prototype, k, { enumerable: true });
    Object.defineProperty(MediaQueryList.prototype, Symbol.toStringTag, { value: 'MediaQueryList', configurable: true });
    if (W.__sarko_handlers) W.__sarko_handlers(MediaQueryList.prototype, ['change']);
    const check = () => {
      for (const ref of live) {
        const m = ref.deref();
        if (!m) { live.delete(ref); continue; }
        const s = S.get(m), now = N(MQ_MATCH, s.q);
        if (now !== s.last) { s.last = now; m.dispatchEvent(new MediaQueryListEvent('change', { media: s.media, matches: now })); }
      }
    };
    W.addEventListener('resize', check, true);
    const matchMedia = function matchMedia(query) {
      if (arguments.length === 0) throw new TypeError("Failed to execute 'matchMedia' on 'Window': 1 argument required, but only 0 present.");
      const q = String(query);
      const m = Object.create(MediaQueryList.prototype);
      S.set(m, { q, media: N(MQ_SER, q), last: N(MQ_MATCH, q) });
      live.add(new WeakRef(m));
      return m;
    };
    Object.defineProperty(W, 'matchMedia', { value: matchMedia, writable: true, enumerable: true, configurable: true });
    for (const C of [MediaQueryList, MediaQueryListEvent]) Object.defineProperty(W, C.name, { value: C, writable: true, configurable: true });

    // window.screen: the monitor (cssom.rs op 1106; the viewport when the embedder reported none).
    // Without a reported monitor every frame of the tab shares the top-level viewport as its screen.
    const view = () => { try { const t = W.top || W; return [t.innerWidth, t.innerHeight]; } catch (e) { return [W.innerWidth, W.innerHeight]; } };
    const dims = () => N(SCREEN) || [...view(), ...view()];
    class ScreenOrientation extends W.EventTarget {
      constructor() { throw new TypeError('Illegal constructor'); }
      get type() { const d = dims(); return d[0] >= d[1] ? 'landscape-primary' : 'portrait-primary'; }
      get angle() { const d = dims(); return d[0] >= d[1] ? 0 : 90; }
      lock() { return Promise.reject(new DOMException('Screen orientation lock is not supported.', 'NotSupportedError')); }
      unlock() {}
    }
    class Screen {
      constructor() { throw new TypeError('Illegal constructor'); }
      get width() { return dims()[0]; }
      get height() { return dims()[1]; }
      get availWidth() { return dims()[2]; }
      get availHeight() { return dims()[3]; }
      get availLeft() { return 0; }
      get availTop() { return 0; }
      get colorDepth() { return 24; }
      get pixelDepth() { return 24; }
      get isExtended() { return false; }
      get orientation() { return orientation; }
    }
    for (const C of [Screen, ScreenOrientation]) {
      for (const k of Object.getOwnPropertyNames(C.prototype)) if (k !== 'constructor') def(C.prototype, k, { enumerable: true });
      Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
      Object.defineProperty(W, C.name, { value: C, writable: true, configurable: true });
    }
    if (W.__sarko_handlers) W.__sarko_handlers(ScreenOrientation.prototype, ['change']);
    const orientation = Object.create(ScreenOrientation.prototype);
    const screen = Object.create(Screen.prototype);
    Object.defineProperty(W, 'screen', { get: () => screen, set() {}, enumerable: true, configurable: true });

    // navigator.userAgentData (UA Client Hints), consistent with the UA string's Chrome version:
    // sites read `mobile` and `platform` from it before falling back to UA sniffing.
    const nav = W.navigator;
    if (nav && !('userAgentData' in nav)) {
      const ver = (/Chrome\/(\d+)/.exec(nav.userAgent) || [, '159'])[1];
      const platform = /Win/.test(nav.platform) ? 'Windows' : /Mac/.test(nav.platform) ? 'macOS' : /Linux/.test(nav.platform) ? 'Linux' : '';
      const brands = Object.freeze([{ brand: 'Chromium', version: ver }, { brand: 'Not)A;Brand', version: '24' }].map(Object.freeze));
      const data = {
        brands, mobile: false, platform,
        getHighEntropyValues(hints) {
          const all = { architecture: 'x86', bitness: '64', model: '', platformVersion: platform === 'Windows' ? '15.0.0' : '', uaFullVersion: ver + '.0.0.0', fullVersionList: brands.map((b) => ({ brand: b.brand, version: b.brand === 'Chromium' ? ver + '.0.0.0' : '24.0.0.0' })), wow64: false, formFactors: ['Desktop'] };
          const out = { brands, mobile: false, platform };
          for (const h of Array.from(hints || [])) if (h in all) out[h] = all[h];
          return Promise.resolve(out);
        },
        toJSON() { return { brands, mobile: false, platform }; },
      };
      // conform.js turns this into an accessor on Navigator.prototype.
      Object.defineProperty(nav, 'userAgentData', { value: data, enumerable: true, configurable: true });
    }
  }

  // ------------------------------------------------------------------ CSSOM: declarations
  // Parsing and serialization are Stylo's (webstd/cssom.rs, ops 1100..=1119); these classes
  // only hold identity and route to the right backend.
  const SEP = '\x1f', DECL = 1100, CNAMES = 1101, SUPPORTS = 1102, SHEET = 1103;
  const kebabOf = (p) => (p.startsWith('--') ? p : p.replace(/^(webkit|moz|ms)(?=[A-Z])/, '-$1').replace(/[A-Z]/g, (c) => '-' + c.toLowerCase()));
  // Style property names repeat (el.style.transform every frame): convert each once.
  const kebabs = new Map();
  const kebab = (p) => { let k = kebabs.get(p); if (k === undefined) { k = kebabOf(p); if (kebabs.size < 4096) kebabs.set(p, k); } return k; };
  // CSSOM: property names other than custom properties are ASCII case-insensitive.
  const pname = (k) => { k = String(k).trim(); return k.startsWith('--') ? k : k.toLowerCase(); };
  const split = (s) => (s ? String(s).split(SEP) : []);
  let computedNames = null;
  const RO = "These styles are computed, and therefore read-only.";
  // One class for inline styles (backed by the style attribute), rule styles (backed by a
  // CSS rule) and computed styles (read-only). `__b` is the backend: css(), items(), get(k),
  // prio(k), set(k, v, important), remove(k), setCss(text), ro, rule.
  class CSSStyleDeclaration {
    get cssText() { return this.__b.css(); }
    set cssText(v) { if (this.__b.ro) fail("Failed to set the 'cssText' property on 'CSSStyleDeclaration': " + RO, 'NoModificationAllowedError'); this.__b.setCss(String(v)); }
    get length() { return this.__b.items().length; }
    item(i) { const l = this.__b.items(); i = Number(i) >>> 0; return i < l.length ? l[i] : ''; }
    getPropertyValue(k) { return this.__b.get(pname(k)); }
    getPropertyPriority(k) { return this.__b.prio(pname(k)) ? 'important' : ''; }
    setProperty(k, v, prio) {
      if (this.__b.ro) fail("Failed to execute 'setProperty' on 'CSSStyleDeclaration': " + RO, 'NoModificationAllowedError');
      k = pname(k);
      v = v === null ? '' : String(v);
      if (v.trim() === '') { this.removeProperty(k); return; }
      prio = prio == null ? '' : String(prio).toLowerCase();
      if (prio !== '' && prio !== 'important') return;
      this.__b.set(k, v, prio === 'important');
    }
    removeProperty(k) {
      if (this.__b.ro) fail("Failed to execute 'removeProperty' on 'CSSStyleDeclaration': " + RO, 'NoModificationAllowedError');
      k = pname(k);
      const old = this.__b.get(k);
      this.__b.remove(k);
      return old;
    }
    get parentRule() { return this.__b.rule || null; }
    get cssFloat() { return this.getPropertyValue('float'); }
    set cssFloat(v) { this.setProperty('float', v); }
    [Symbol.iterator]() { return this.__b.items()[Symbol.iterator](); }
  }
  const isIndex = (k) => typeof k === 'string' && /^\d+$/.test(k);
  // Property access by name (style.backgroundColor, style['background-color']) via a proxy.
  const styleProxy = (target) => new Proxy(target, {
    get(t, k, recv) {
      if (typeof k !== 'string' || k in t) return Reflect.get(t, k, recv);
      if (isIndex(k)) { const n = Number(k); return n < t.length ? t.item(n) : undefined; }
      return t.getPropertyValue(kebab(k));
    },
    set(t, k, v) {
      if (typeof k !== 'string' || k in t || k.startsWith('__')) { t[k] = v; return true; }
      t.setProperty(kebab(k), v);
      return true;
    },
    has(t, k) { return k in t || (typeof k === 'string' && (isIndex(k) ? Number(k) < t.length : t.getPropertyValue(kebab(k)) !== '')); },
  });
  const declaration = (b) => { const d = Object.create(CSSStyleDeclaration.prototype); d.__b = b; return styleProxy(d); };
  // Inline style: the style attribute is the declaration block; every change writes back
  // its serialization (CSSOM "update style attribute").
  // Declaration-block ops are pure functions of their arguments; pages repeat them (the same
  // style written to many elements, read in loops), so the last results are memoized.
  const memo = new Map();
  const D = (cmd, t, k, v, imp) => {
    const key = cmd + SEP + t + SEP + k + SEP + v + SEP + imp;
    let r = memo.get(key);
    if (r === undefined) {
      r = N(DECL, cmd, t, k, v, imp);
      if (memo.size >= 512) memo.clear();
      memo.set(key, r);
    }
    return r;
  };
  const inlineBackend = (el) => {
    const attr = () => el.getAttribute('style') || '';
    const write = (t, r) => { if (r !== null && r !== undefined && r !== t) el.setAttribute('style', r); };
    // Values read from the current attribute text (el.style.x in a loop).
    let text = null;
    const vals = new Map();
    return {
      css: () => D(0, attr()),
      items: () => { const t = attr(); return t ? split(D(5, t)) : []; },
      get: (k) => {
        const t = attr();
        if (t !== text) { text = t; vals.clear(); }
        let v = vals.get(k);
        if (v === undefined) vals.set(k, (v = t ? D(1, t, k) : ''));
        return v;
      },
      prio: (k) => D(2, attr(), k),
      set: (k, v, imp) => {
        const t = attr(), i = imp ? 1 : 0;
        const key = 3 + SEP + t + SEP + k + SEP + v + SEP + i;
        const hit = memo.get(key);
        // A repeated write (same text, property and value) is answered by the memo. A new one
        // goes native while setAttribute is the native fast member (no hooks to run, no page
        // override): the element's parsed block is changed and serialized once, and the
        // attribute set skips the reparse (op 924: new text, false unchanged, null invalid).
        if (hit !== undefined || PD.fastSetAttr === undefined || EP.setAttribute !== PD.fastSetAttr || !(el.__sarko_id >= 0)) { write(t, hit !== undefined ? hit : D(3, t, k, v, i)); return; }
        const r = N(924, el.__sarko_id, k, v, i);
        if (memo.size >= 512) memo.clear();
        memo.set(key, r === false ? t : r);
      },
      remove: (k) => { if (el.hasAttribute('style')) { const t = attr(); const r = D(4, t, k); if (r !== D(0, t)) write(t, r); } },
      setCss: (v) => el.setAttribute('style', D(0, v)),
    };
  };
  const inline = new WeakMap();
  def(EP, 'style', {
    get() {
      let s = inline.get(this);
      if (!s) inline.set(this, (s = declaration(inlineBackend(this))));
      return s;
    },
    set(v) { this.style.cssText = v === null ? '' : String(v); },
  });
  // getComputedStyle: resolved values from Stylo and layout (op 53). pseudoElt not starting
  // with ':' means the element (0); ::before / ::after (also one-colon) are theirs (1, 2);
  // other valid pseudo-elements report the element's style (ponytail: no style of their
  // own yet); invalid ones an empty declaration (-1).
  const PSEUDOS = /^::(marker|placeholder|selection|first-line|first-letter|backdrop|file-selector-button|details-content|picker-icon|checkmark|target-text|spelling-error|grammar-error|search-text|scroll-marker|scroll-marker-group|column|picker\(select\)|highlight\([a-z_-][\w-]*\)|view-transition(-(group|image-pair|old|new)\([a-z_-][\w-]*\))?)$/;
  const pseudoArg = (pseudo) => {
    const ps = pseudo == null ? '' : String(pseudo).toLowerCase();
    if (ps[0] !== ':') return 0;
    if (/^::?before$/.test(ps)) return 1;
    if (/^::?after$/.test(ps)) return 2;
    return /^:(first-line|first-letter)$/.test(ps) || PSEUDOS.test(ps) ? 0 : -1;
  };
  W.getComputedStyle = function (el, pseudo) {
    if (!el || el.__sarko_id === undefined) throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
    const ps = pseudoArg(pseudo);
    return declaration({
      ro: true,
      css: () => '',
      // Every longhand, sorted, vendor-prefixed ones last; none for an element not in the document.
      items: () => (ps < 0 || !el.isConnected ? [] : computedNames || (computedNames = split(N(CNAMES)).sort((a, b) => (a[0] === '-') - (b[0] === '-') || (a < b ? -1 : 1)))),
      get: (k) => (ps < 0 ? '' : N(OP.computed, el.__sarko_id, k, ps)),
      prio: () => false,
    });
  };

  // ------------------------------------------------------------------ CSSOM: style sheets
  // document.styleSheets and their rules are Blitz's Stylo sheets (op 1103), addressed by
  // the owner element and a path of rule indices. Wrappers keep identity: each container
  // (sheet or grouping rule) keeps a list of rule objects, spliced by insertRule/deleteRule
  // and rebuilt when the sheet was reparsed (its text changed) or the native count differs.
  const S = (cmd, owner, path, ...rest) => N(SHEET, cmd, owner, path, ...rest);
  const check = (r) => { if (typeof r === 'string') fail('The operation on the style sheet failed: ' + r + '.', r); return r; };
  const STYLE_RULE = 1, IMPORT_RULE = 3, MEDIA_RULE = 4, FONT_FACE_RULE = 5, PAGE_RULE = 6, KEYFRAMES_RULE = 7, KEYFRAME_RULE = 8, NAMESPACE_RULE = 10, SUPPORTS_RULE = 12;
  const pathOf = (rule) => { const parts = []; for (let r = rule; r; r = r.__parentRule) parts.unshift(r.__container.__list.indexOf(r)); return parts.join('.'); };
  const ownerOf = (rule) => rule.__sheet.__el.__sarko_id;
  const sub = (path, i) => (path === '' ? String(i) : path + '.' + i);
  class CSSRule {
    get __info() {
      const v = split(S(2, ownerOf(this), pathOf(this)));
      const attrs = {};
      for (let i = 5; i + 1 < v.length; i += 2) attrs[v[i]] = v[i + 1];
      return { type: Number(v[1]) || 0, css: v[2] || '', attrs };
    }
    get cssText() { return this.__info.css; }
    set cssText(v) { void v; } // CSSOM: setting cssText does nothing
    get type() { return this.__info.type; }
    get parentStyleSheet() { return this.__sheet || null; }
    get parentRule() { return this.__parentRule || null; }
  }
  const RULE_TYPES = { STYLE_RULE, CHARSET_RULE: 2, IMPORT_RULE, MEDIA_RULE, FONT_FACE_RULE, PAGE_RULE, KEYFRAMES_RULE, KEYFRAME_RULE, MARGIN_RULE: 9, NAMESPACE_RULE, COUNTER_STYLE_RULE: 11, SUPPORTS_RULE, FONT_FEATURE_VALUES_RULE: 14 };
  for (const [k, v] of Object.entries(RULE_TYPES)) for (const o of [CSSRule, CSSRule.prototype]) Object.defineProperty(o, k, { value: v, enumerable: true });
  const at = (name) => function () { return this.__info.attrs[name] ?? ''; };
  // Rules with a declaration block (style, page, keyframe, font-face, ...): `style`.
  const styleOf = (rule) => rule.__style || (rule.__style = declaration({
    rule,
    css: () => S(5, ownerOf(rule), pathOf(rule)) || '',
    items: () => split(S(6, ownerOf(rule), pathOf(rule))),
    get: (k) => split(S(7, ownerOf(rule), pathOf(rule), k))[0] || '',
    prio: (k) => split(S(7, ownerOf(rule), pathOf(rule), k))[1] === 'important',
    set: (k, v, imp) => { S(8, ownerOf(rule), pathOf(rule), k, v, imp ? 1 : 0); },
    remove: (k) => { S(9, ownerOf(rule), pathOf(rule), k); },
    setCss: (v) => { S(11, ownerOf(rule), pathOf(rule), v); },
  }));
  const withStyle = (C) => def(C.prototype, 'style', { get() { return styleOf(this); }, set(v) { this.style.cssText = String(v); } });
  // A container's (sheet's or grouping rule's) live CSSRuleList.
  class CSSRuleList {
    get length() { return this.__c.__rules().length; }
    item(i) { const l = this.__c.__rules(); i = Number(i) >>> 0; return i < l.length ? l[i] : null; }
  }
  const liveList = (target, all) => new Proxy(target, {
    get(t, k, r) {
      if (isIndex(k)) { const l = all(t); return Number(k) < l.length ? l[Number(k)] : undefined; }
      if (k === Symbol.iterator) return () => all(t)[Symbol.iterator]();
      return Reflect.get(t, k, r);
    },
    has(t, k) { return isIndex(k) ? Number(k) < all(t).length : k in t; },
    ownKeys(t) { return [...all(t).keys()].map(String).concat(Reflect.ownKeys(t)); },
    getOwnPropertyDescriptor(t, k) {
      if (isIndex(k)) { const l = all(t); return Number(k) < l.length ? { value: l[Number(k)], enumerable: true, configurable: true, writable: false } : undefined; }
      return Reflect.getOwnPropertyDescriptor(t, k);
    },
  });
  const ruleList = (c) => { const l = Object.create(CSSRuleList.prototype); l.__c = c; return liveList(l, (t) => t.__c.__rules()); };
  const RULE_CLASSES = {};
  const makeRule = (iface, sheet, container, parentRule) => {
    const r = Object.create((RULE_CLASSES[iface] || CSSRule).prototype);
    Object.defineProperties(r, { __sheet: { value: sheet }, __container: { value: container }, __parentRule: { value: parentRule } });
    return r;
  };
  // The rule objects of container `c` (path `path` in `sheet`).
  const containerRules = (c, sheet, parentRule, path) => {
    const owner = sheet.__el.__sarko_id;
    const n = S(1, owner, path);
    if (n === null || n === undefined) return (c.__list = []);
    if (!c.__list || c.__list.length !== n || c.__stamp !== sheet.__gen()) {
      c.__list = [];
      for (let i = 0; i < n; i++) c.__list.push(makeRule(split(S(2, owner, sub(path, i)))[0], sheet, c, parentRule));
      c.__stamp = sheet.__gen();
    }
    return c.__list;
  };
  const insertInto = (c, sheet, parentRule, path, rule, index) => {
    const list = c.__rules();
    index = index === undefined ? 0 : Number(index) >>> 0;
    const i = check(S(3, sheet.__el.__sarko_id, path, String(rule), index));
    list.splice(i, 0, makeRule(split(S(2, sheet.__el.__sarko_id, sub(path, i)))[0], sheet, c, parentRule));
    return i;
  };
  const deleteFrom = (c, sheet, path, index) => {
    const list = c.__rules();
    index = Number(index) >>> 0;
    check(S(4, sheet.__el.__sarko_id, path, index));
    list.splice(index, 1);
  };
  class CSSGroupingRule extends CSSRule {
    __rules() { return containerRules(this, this.__sheet, this, pathOf(this)); }
    get cssRules() { return this.__cr || (this.__cr = ruleList(this)); }
    insertRule(rule, index) { need(1, arguments, 'insertRule', 'CSSGroupingRule'); return insertInto(this, this.__sheet, this, pathOf(this), rule, index); }
    deleteRule(index) { need(1, arguments, 'deleteRule', 'CSSGroupingRule'); deleteFrom(this, this.__sheet, pathOf(this), index); }
  }
  // Invalid selectors are ignored (CSSOM selectorText setter).
  const selectorText = { get: at('selectorText'), set(v) { S(10, ownerOf(this), pathOf(this), String(v)); } };
  class CSSStyleRule extends CSSGroupingRule {}
  def(CSSStyleRule.prototype, 'selectorText', selectorText);
  withStyle(CSSStyleRule);
  class CSSConditionRule extends CSSGroupingRule { get conditionText() { return this.__info.attrs.conditionText ?? ''; } }
  class CSSMediaRule extends CSSConditionRule { get media() { return mediaList(this.conditionText); } }
  class CSSSupportsRule extends CSSConditionRule {}
  class CSSContainerRule extends CSSConditionRule {}
  class CSSImportRule extends CSSRule {
    get href() { return this.__info.attrs.href ?? ''; }
    get media() { return mediaList(this.__info.attrs.media); }
    get styleSheet() { return null; } // ponytail: imported sheets are not exposed yet
    get layerName() { const m = /\blayer(?:\(([^)]*)\))?/.exec(this.cssText); return m ? (m[1] || '').trim() : null; }
    get supportsText() { const m = /\bsupports\((.*)\)/.exec(this.cssText); return m ? m[1] : null; }
  }
  class CSSFontFaceRule extends CSSRule {}
  withStyle(CSSFontFaceRule);
  class CSSPageRule extends CSSGroupingRule {}
  def(CSSPageRule.prototype, 'selectorText', selectorText);
  withStyle(CSSPageRule);
  class CSSMarginRule extends CSSRule { get name() { return this.__info.attrs.name ?? ''; } }
  withStyle(CSSMarginRule);
  class CSSKeyframeRule extends CSSRule { get keyText() { return this.__info.attrs.keyText ?? ''; } set keyText(v) { void v; } }
  withStyle(CSSKeyframeRule);
  const keyNorm = (key) => String(key).split(',').map((s) => { s = s.trim().toLowerCase(); return s === 'from' ? '0%' : s === 'to' ? '100%' : s; }).join(', ');
  class CSSKeyframesRule extends CSSRule {
    __rules() { return containerRules(this, this.__sheet, this, pathOf(this)); }
    get name() { return this.__info.attrs.name ?? ''; }
    get cssRules() { return this.__cr || (this.__cr = ruleList(this)); }
    get length() { return this.__rules().length; }
    appendRule(rule) { try { insertInto(this, this.__sheet, this, pathOf(this), rule, this.__rules().length); } catch (e) { void e; } }
    deleteRule(key) { const k = keyNorm(key); const l = this.__rules(); for (let i = l.length - 1; i >= 0; i--) if (l[i].keyText === k) { deleteFrom(this, this.__sheet, pathOf(this), i); return; } }
    findRule(key) { const k = keyNorm(key); const l = this.__rules(); for (let i = l.length - 1; i >= 0; i--) if (l[i].keyText === k) return l[i]; return null; }
  }
  class CSSNamespaceRule extends CSSRule { get namespaceURI() { return this.__info.attrs.namespaceURI ?? ''; } get prefix() { return this.__info.attrs.prefix ?? ''; } }
  class CSSLayerBlockRule extends CSSGroupingRule { get name() { return this.__info.attrs.name ?? ''; } }
  class CSSLayerStatementRule extends CSSRule { get nameList() { const v = this.__info.attrs.nameList; return Object.freeze(v ? v.split(', ') : []); } }
  class CSSScopeRule extends CSSGroupingRule {}
  class CSSStartingStyleRule extends CSSGroupingRule {}
  class CSSPropertyRule extends CSSRule {
    get name() { return this.__info.attrs.name ?? ''; }
    get syntax() { return this.__info.attrs.syntax ?? ''; }
    get inherits() { return this.__info.attrs.inherits === 'true'; }
    get initialValue() { return this.__info.attrs.initialValue || null; }
  }
  class CSSCounterStyleRule extends CSSRule { get name() { return this.__info.attrs.name ?? ''; } }
  class CSSFontFeatureValuesRule extends CSSRule { get fontFamily() { return this.__info.attrs.fontFamily ?? ''; } }
  class CSSFontPaletteValuesRule extends CSSRule {
    get name() { return this.__info.attrs.name ?? ''; }
    get fontFamily() { return this.__info.attrs.fontFamily ?? ''; }
    get basePalette() { return this.__info.attrs.basePalette ?? ''; }
    get overrideColors() { return this.__info.attrs.overrideColors ?? ''; }
  }
  class CSSNestedDeclarations extends CSSRule {}
  withStyle(CSSNestedDeclarations);
  class CSSPositionTryRule extends CSSRule { get name() { return this.__info.attrs.name ?? ''; } }
  withStyle(CSSPositionTryRule);
  Object.assign(RULE_CLASSES, { CSSStyleRule, CSSMediaRule, CSSSupportsRule, CSSContainerRule, CSSImportRule, CSSFontFaceRule, CSSPageRule, CSSMarginRule, CSSKeyframeRule, CSSKeyframesRule, CSSNamespaceRule, CSSLayerBlockRule, CSSLayerStatementRule, CSSScopeRule, CSSStartingStyleRule, CSSPropertyRule, CSSCounterStyleRule, CSSFontFeatureValuesRule, CSSFontPaletteValuesRule, CSSNestedDeclarations, CSSPositionTryRule });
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
  // Sheets of <style> and <link rel=stylesheet>, cached per element (Blitz parses them).
  const sheets = new WeakMap();
  const PlatformSheet = globalThis.CSSStyleSheet;
  function sheetOf(el) {
    let s = sheets.get(el);
    if (!s) {
      s = Object.create(PlatformSheet.prototype);
      // The owner's text (or href) identifies the parse: when it changes, Blitz reparsed.
      let text = null, gen = 0;
      const g = () => { const t = el.localName === 'style' ? el.textContent : el.getAttribute('href'); if (t !== text) { text = t; gen++; } return gen; };
      Object.defineProperties(s, { __el: { value: el }, __list: { value: null, writable: true }, __gen: { value: g } });
      sheets.set(el, s);
    }
    return s;
  }
  const hasSheet = (el) => el.__sarko_id !== undefined && typeof S(1, el.__sarko_id, '') === 'number';
  const isLink = (s) => s.__el && s.__el.localName === 'link';
  const P = PlatformSheet.prototype;
  const crossOrigin = (s) => { try { return isLink(s) && new URL(s.__el.href, location.href).origin !== location.origin; } catch (e) { return true; } };
  const ownRules = (s) => { if (crossOrigin(s)) fail("Failed to read the 'cssRules' property from 'CSSStyleSheet': Cannot access rules", 'SecurityError'); };
  P.__rules = function () { return containerRules(this, this, null, ''); };
  // Constructed sheets (platform.js) keep their own rule array.
  def(P, 'cssRules', { get() { if (!this.__el) return this.__crs || (this.__crs = []); ownRules(this); return this.__cr || (this.__cr = ruleList(this)); }, set(v) { this.__crs = v; } });
  def(P, 'rules', { get() { return this.cssRules; } });
  def(P, 'href', { get() { if (!this.__el || !isLink(this)) return null; return this.__el.href || null; } });
  def(P, 'media', { get() { return mediaList(this.__el ? this.__el.getAttribute('media') : ''); } });
  def(P, 'title', { get() { return this.__el ? this.__el.getAttribute('title') : null; } });
  def(P, 'type', { get() { return 'text/css'; } });
  def(P, 'ownerRule', { get() { return null; } });
  def(P, 'parentStyleSheet', { get() { return null; } });
  def(P, 'ownerNode', { get() { return this.__el || null; } });
  def(P, 'disabled', { get() { return this.__el ? !!S(12, this.__el.__sarko_id, '') : !!this.__dis; }, set(v) { if (this.__el) S(13, this.__el.__sarko_id, '', '', v ? 1 : 0); else this.__dis = !!v; } });
  const origInsert = P.insertRule, origDelete = P.deleteRule, origAdd = P.addRule;
  const need = (n, args, method, iface) => { if (args.length < n) throw new TypeError("Failed to execute '" + method + "' on '" + iface + "': " + n + ' argument required, but only ' + args.length + ' present.'); };
  P.insertRule = function (rule, index) {
    need(1, arguments, 'insertRule', 'CSSStyleSheet');
    if (!this.__el) return origInsert.call(this, rule, index);
    ownRules(this);
    return insertInto(this, this, null, '', rule, index);
  };
  P.deleteRule = function (index) {
    need(1, arguments, 'deleteRule', 'CSSStyleSheet');
    if (!this.__el) return origDelete.call(this, index);
    ownRules(this);
    deleteFrom(this, this, '', index);
  };
  P.addRule = function (sel, body, index) {
    if (!this.__el) return origAdd.call(this, sel, body, index);
    this.insertRule(String(sel) + ' { ' + String(body) + ' }', index === undefined ? this.__rules().length : index);
    return -1;
  };
  P.removeRule = function (index) { this.deleteRule(index === undefined ? 0 : index); };
  class StyleSheetList {
    get length() { return this.__l().length; }
    item(i) { const l = this.__l(); i = Number(i) >>> 0; return i < l.length ? l[i] : null; }
  }
  const sheetList = Object.create(StyleSheetList.prototype);
  sheetList.__l = () => (N(SHEET, 0, 0, '') || []).map((id) => sheetOf(wrap(id)));
  const sheetListLive = liveList(sheetList, (t) => t.__l());
  def(document, 'styleSheets', { get() { return sheetListLive; } });
  for (const C of [globalThis.HTMLStyleElement, globalThis.HTMLLinkElement]) if (C) def(C.prototype, 'sheet', { get() { return this.isConnected && hasSheet(this) ? sheetOf(this) : null; } });
  Object.assign(W, { CSSStyleDeclaration, CSSRule, CSSGroupingRule, CSSConditionRule, CSSRuleList, MediaList, StyleSheetList }, RULE_CLASSES);
  // CSS.escape (CSSOM 2.1).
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
  // CSS.supports(conditionText) / CSS.supports(property, value): Stylo's @supports parser.
  function supports(a, b) {
    if (arguments.length === 0) throw new TypeError("Failed to execute 'supports' on 'CSS': 1 argument required, but only 0 present.");
    return arguments.length === 1 ? !!N(SUPPORTS, String(a)) : !!N(SUPPORTS, String(a), String(b));
  }
  W.CSS = Object.assign(W.CSS || {}, { escape, supports });

  // ------------------------------------------------------------------ CSSOM View geometry
  const G = (el) => N(OP.geom, el.__sarko_id) || [];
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
  // Scrolling (CSSOM View): native op `scroll` (node or -1 = viewport, x, y, by); NaN keeps
  // the current offset. https://drafts.csswg.org/cssom-view/#dom-window-scroll
  const fin = (v) => { v = Number(v); return Number.isFinite(v) ? v : 0; };
  const scrollArgs = (args, by, iface, method) => {
    if (args.length >= 2) return [fin(args[0]), fin(args[1])];
    const o = args[0];
    if (o !== undefined && o !== null && typeof o !== 'object' && typeof o !== 'function') throw new TypeError("Failed to execute '" + method + "' on '" + iface + "': The provided value is not of type 'ScrollToOptions'.");
    const pick = (k) => (o == null || o[k] === undefined ? (by ? 0 : NaN) : fin(o[k]));
    if (o != null && o.behavior !== undefined && !['auto', 'instant', 'smooth'].includes(String(o.behavior))) throw new TypeError("Failed to read the 'behavior' property from 'ScrollOptions': The provided value '" + o.behavior + "' is not a valid enum value of type ScrollBehavior.");
    return [pick('left'), pick('top')];
  };
  const scrollWin = (by, method) => function (...a) { const [x, y] = scrollArgs(a, by, 'Window', method); N(OP.scroll, -1, x, y, by ? 1 : 0); };
  const scrollEl = (by, method) => function (...a) {
    const [x, y] = scrollArgs(a, by, 'Element', method);
    if (isRoot(this) || (isBody(this) && document.compatMode === 'BackCompat')) N(OP.scroll, -1, x, y, by ? 1 : 0);
    else N(OP.scroll, this.__sarko_id, x, y, by ? 1 : 0);
  };
  W.scroll = scrollWin(false, 'scroll'); W.scrollTo = scrollWin(false, 'scrollTo'); W.scrollBy = scrollWin(true, 'scrollBy');
  // window.focus()/blur(): one top-level window per tab, always the focused one, so the
  // focusing steps change nothing (https://html.spec.whatwg.org/#dom-window-focus).
  if (typeof W.focus !== 'function') { W.focus = function focus() {}; W.blur = function blur() {}; }
  EP.scroll = scrollEl(false, 'scroll'); EP.scrollTo = scrollEl(false, 'scrollTo'); EP.scrollBy = scrollEl(true, 'scrollBy');
  // scrollTop / scrollLeft: the root (and <body> in quirks mode) reflect the viewport.
  const viewportEl = (el) => isRoot(el) || (isBody(el) && document.compatMode === 'BackCompat');
  def(EP, 'scrollLeft', { get() { return viewportEl(this) ? W.scrollX : isBody(this) ? 0 : G(this)[11] || 0; }, set(v) { if (viewportEl(this)) N(OP.scroll, -1, fin(v), NaN, 0); else if (!isBody(this)) N(OP.scroll, this.__sarko_id, fin(v), NaN, 0); } });
  def(EP, 'scrollTop', { get() { return viewportEl(this) ? W.scrollY : isBody(this) ? 0 : G(this)[12] || 0; }, set(v) { if (viewportEl(this)) N(OP.scroll, -1, NaN, fin(v), 0); else if (!isBody(this)) N(OP.scroll, this.__sarko_id, NaN, fin(v), 0); } });
  def(W, 'scrollX', { get: () => N(OP.viewport, 3) });
  def(W, 'pageXOffset', { get: () => N(OP.viewport, 3) });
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
  const rectOf = (el) => { const [x, y, w, h] = N(OP.rect, el.__sarko_id); return new DOMRect(x, y, w, h); };
  EP.getBoundingClientRect = function () { return rectOf(this); };
  EP.getClientRects = function () { const r = rectOf(this); const l = r.width || r.height ? [r] : []; l.item = (i) => l[i] || null; return l; };
  // https://drafts.fxtf.org/geometry/#DOMPoint: (x, y, z, w) with defaults 0, 0, 0, 1.
  class DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) { this.x = +x; this.y = +y; this.z = +z; this.w = +w; }
    static fromPoint(p) { p = p || {}; return new this(p.x ?? 0, p.y ?? 0, p.z ?? 0, p.w ?? 1); }
    toJSON() { return { x: this.x, y: this.y, z: this.z, w: this.w }; }
  }
  class DOMPoint extends DOMPointReadOnly {}
  Object.assign(W, { DOMRect, DOMRectReadOnly, DOMPoint, DOMPointReadOnly });

  // IntersectionObserver / ResizeObserver: webstd/observers.js (observers stream).
  // MutationObserver: platform.js (webcomponents stream; shadow roots, characterData for Shady DOM).

  // ------------------------------------------------------------------ URL, URLSearchParams
  const PARTS = ['href', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin'];
  let docEnc = 0; // 1 while __sarko_docurl parses: the query in the document's encoding
  const parse = (input, base) => {
    const s = base === undefined ? N(OP.urlParse, String(input)) : N(OP.urlParse, String(input), String(base), docEnc);
    return s === null || s === undefined ? null : s.split('\x1f');
  };
  // application/x-www-form-urlencoded (URL standard 5).
  // Percent-decode to bytes, then UTF-8 decode without BOM, invalid sequences as U+FFFD.
  const formDecode = (s) => {
    s = s.replace(/\+/g, ' ');
    if (!s.includes('%')) return s;
    const b = new W.TextEncoder().encode(s), out = new Uint8Array(b.length);
    const hex = (c) => (c >= 48 && c <= 57) || (c >= 65 && c <= 70) || (c >= 97 && c <= 102);
    let n = 0;
    for (let i = 0; i < b.length; i++) {
      if (b[i] === 37 && i + 2 < b.length && hex(b[i + 1]) && hex(b[i + 2])) { out[n++] = parseInt(String.fromCharCode(b[i + 1], b[i + 2]), 16); i += 2; } else out[n++] = b[i];
    }
    return new W.TextDecoder('utf-8', { ignoreBOM: true }).decode(out.subarray(0, n));
  };
  const formEncode = (s) => encodeURIComponent(String(s)).replace(/%20/g, '+').replace(/[!'()~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
  const lone = W.__sarko_usv; // USVString conversion (webstd/encoding.js)
  class URLSearchParams {
    constructor(init = undefined) {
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
        } else {
          // record<USVString, USVString>: keys equal after conversion keep the last value.
          for (const k of Object.keys(init)) {
            const key = lone(k), v = lone(init[k]), e = this.__l.find((x) => x[0] === key);
            if (e) e[1] = v; else this.__l.push([key, v]);
          }
        }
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
    // Pair iterators and forEach see the live list by index (WebIDL default iterator).
    forEach(fn, self) { for (let i = 0; i < this.__l.length; i++) fn.call(self, this.__l[i][1], this.__l[i][0], this); }
    *keys() { for (let i = 0; i < this.__l.length; i++) yield this.__l[i][0]; }
    *values() { for (let i = 0; i < this.__l.length; i++) yield this.__l[i][1]; }
    *entries() { for (let i = 0; i < this.__l.length; i++) yield [this.__l[i][0], this.__l[i][1]]; }
    toString() { return this.__l.map(([k, v]) => formEncode(k) + '=' + formEncode(v)).join('&'); }
    get [Symbol.toStringTag]() { return 'URLSearchParams'; }
  }
  class URL {
    constructor(url, base = undefined) {
      if (arguments.length === 0) throw new TypeError("Failed to construct 'URL': 1 argument required, but only 0 present.");
      const p = parse(lone(url), base === undefined ? undefined : lone(base));
      if (!p) throw new TypeError("Failed to construct 'URL': Invalid URL");
      Object.defineProperty(this, '__p', { value: p, writable: true });
      const sp = new URLSearchParams(p[8]);
      sp.__url = this;
      Object.defineProperty(this, '__sp', { value: sp });
    }
    __apply(p) { if (p) { this.__p = p.split('\x1f'); } } // op urlSet returns parts like urlParse
    get searchParams() { if (!this || !this.__sp) throw new TypeError('Illegal invocation'); return this.__sp; }
    toString() { if (!this || !this.__p) throw new TypeError('Illegal invocation'); return this.href; }
    toJSON() { if (!this || !this.__p) throw new TypeError('Illegal invocation'); return this.href; }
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
  // WebIDL shape (url/idlharness): operations and attributes are enumerable, accessors are
  // named "get x" / "set x", missing required arguments throw a TypeError, and interface
  // objects are non-enumerable globals.
  const idl = (o, iface, req) => {
    for (const k of Object.getOwnPropertyNames(o)) {
      if (['constructor', 'prototype', 'length', 'name'].includes(k) || k.startsWith('__')) continue;
      const d = Object.getOwnPropertyDescriptor(o, k);
      if (d.get) Object.defineProperty(d.get, 'name', { value: 'get ' + k });
      if (d.set) Object.defineProperty(d.set, 'name', { value: 'set ' + k });
      const f = d.value, n = req[k] || 0;
      if (typeof f === 'function' && n) {
        d.value = { [k](...a) { if (a.length < n) throw new TypeError("Failed to execute '" + k + "' on '" + iface + "': " + n + ' argument(s) required, but only ' + a.length + ' present.'); return f.apply(this, a); } }[k];
        Object.defineProperty(d.value, 'length', { value: n });
      }
      d.enumerable = true;
      Object.defineProperty(o, k, d);
    }
  };
  idl(URL, 'URL', { parse: 1, canParse: 1 });
  idl(URL.prototype, 'URL', {});
  idl(URLSearchParams.prototype, 'URLSearchParams', { append: 2, delete: 1, get: 1, getAll: 1, has: 1, set: 2, forEach: 1 });
  Object.defineProperty(URLSearchParams.prototype, Symbol.iterator, { value: URLSearchParams.prototype.entries, writable: true, configurable: true });
  def(W, 'URL', { value: URL, writable: true });
  // HTML "encoding-parse a URL" (<a>/<area> URL decomposition): webstd/encoding.rs op 54.
  Object.defineProperty(W, '__sarko_docurl', { value: (input, base) => { docEnc = 1; try { return new URL(input, base); } finally { docEnc = 0; } } });
  def(W, 'webkitURL', { value: URL, writable: true });
  def(W, 'URLSearchParams', { value: URLSearchParams, writable: true });

  // TextEncoder / TextDecoder: webstd/encoding.js (shared with workers).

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
