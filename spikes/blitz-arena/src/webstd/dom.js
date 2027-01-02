// Web-standard DOM surface for page JS (webstd stream, tasks/web-standards.md). Evaluated
// after platform.js: window self-references and named access, CSSOM (CSSStyleDeclaration,
// getComputedStyle from Stylo, document.styleSheets), CSSOM View geometry from Blitz layout,
// MutationObserver (pointer),
// requestIdleCallback.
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
  def(W, 'isSecureContext', { get: () => /^(https:|file:)/.test(document.baseURI) || /^http:\/\/(localhost|127\.0\.0\.1)(:|\/)/.test(document.baseURI) });
  def(W, 'origin', { get: () => location.origin, set(v) { def(W, 'origin', { value: v, writable: true }); } });
  if (!W.name) W.name = '';

  // GlobalEventHandlers: on<event> properties exist (null) on window, document and elements,
  // so feature tests such as `'onsubmit' in window` (jQuery) see them. Touch handlers are
  // left out on purpose: their presence means "touch device" to most scripts.
  const handlers = ('abort auxclick beforeinput beforetoggle blur cancel canplay canplaythrough change click close contextmenu copy cuechange cut dblclick drag dragend dragenter dragleave dragover dragstart drop ' +
    'durationchange emptied ended error focus focusin focusout formdata input invalid keydown keypress keyup load loadeddata loadedmetadata loadstart mousedown mouseenter mouseleave mousemove mouseout ' +
    'mouseover mouseup paste pause play playing pointercancel pointerdown pointerenter pointerleave pointermove pointerout pointerover pointerup progress ratechange reset resize scroll scrollend ' +
    'securitypolicyviolation seeked seeking select selectionchange selectstart slotchange stalled submit suspend timeupdate toggle volumechange waiting wheel animationstart animationend ' +
    'animationiteration animationcancel webkitanimationstart webkitanimationiteration webkitanimationend webkittransitionend transitionstart transitionend transitionrun transitioncancel gotpointercapture lostpointercapture beforematch command contextlost contextrestored').split(' ');
  const winOnly = 'afterprint beforeprint beforeunload hashchange languagechange message messageerror offline online pagehide pageshow popstate rejectionhandled storage unhandledrejection unload pagereveal pageswap'.split(' ');
  // Accessors that register the handler as a listener (prelude.js defineHandlers).
  const defineHandlers = W.__sarko_handlers; // later boot scripts use it too; conform-last.js deletes it
  for (const o of [W.HTMLElement, W.SVGElement, W.MathMLElement].filter(Boolean).map((C) => C.prototype).concat(Object.getPrototypeOf(document))) defineHandlers(o, handlers.filter((h) => !('on' + h in o)));
  defineHandlers(W, handlers.concat(winOnly).filter((h) => !('on' + h in W)));
  // Document-only handler (Page Visibility).
  if (!('onvisibilitychange' in document)) defineHandlers(Object.getPrototypeOf(document), ['visibilitychange']);
  if (!('onreadystatechange' in document)) defineHandlers(Object.getPrototypeOf(document), ['readystatechange']);
  // HTML "window-reflecting body element event handler set": body.onload etc. are the window's.
  // `inert`: elements another document's createElement made (platform.js inertDocument).
  const inert = W.__sarko_inert;
  const windowless = (el) => inert.has(el) || el.ownerDocument !== document || N(50, el.__sarko_id);
  for (const C of [W.HTMLBodyElement, W.HTMLFrameSetElement]) if (C) for (const h of ['blur', 'error', 'focus', 'load', 'resize', 'scroll'].concat(winOnly)) def(C.prototype, 'on' + h, { get() { return windowless(this) ? null : W['on' + h]; }, set(v) { if (!windowless(this)) W['on' + h] = v; }, enumerable: true });

  // Named access on the window (HTML 7.2.2.3): an element id resolves as a global when no
  // real property has that name. A proxy between Window.prototype and EventTarget.prototype,
  // where the spec puts the WindowProperties object.
  const WP = Object.getPrototypeOf(W);
  const below = Object.getPrototypeOf(WP);
  // Every property miss on the window lands here (feature tests such as `'GPU' in window`
  // too; zone.js probes `__zone_symbol__ON_PROPERTY<type>` per event), so the named elements
  // (embed, form, img, object with a name) are listed once, until one enters, leaves or is
  // renamed (op 921, blitz-dom sarko_named_gen): other tree changes keep the map. The id
  // lookup is a native hash lookup and stays live. The list is one type-selector query, which
  // the tag index answers; a query per missed name walked the whole page (2 ms each on Reddit,
  // whose bot checks probe 40 names).
  // Nothing here may call a builtin the page can replace (Map and Set methods,
  // querySelectorAll, Array.prototype.find, Reflect.get, the localName getter): a page hook
  // that reads a global would re-enter this lookup and recurse until the stack overflows,
  // which browsers' native named access never does (Cloudflare's challenge hooks such
  // methods). Natives are captured at boot and the map is a null-prototype object.
  const { apply, get: rget } = Reflect, qsa = EP.querySelectorAll, getAttribute = EP.getAttribute, doc = document;
  let namedGen = -1, byName = null;
  const named = (k) => {
    if (typeof k !== 'string' || !k || k in below) return null;
    const id = N(OP.byId, k);
    if (id !== undefined && id !== null && id >= 0) return wrap(id);
    const gen = N(921);
    if (gen !== namedGen) {
      const list = apply(qsa, doc, ['embed,form,img,object']), map = Object.create(null);
      for (let i = 0; i < list.length; i++) {
        const n = apply(getAttribute, list[i], ['name']);
        if (n && !(n in map)) map[n] = list[i];
      }
      byName = map;
      namedGen = gen;
    }
    const el = byName[k];
    return el === undefined ? null : el;
  };
  try {
    // The proxy's target is the WindowProperties object itself (inheriting EventTarget.prototype),
    // so EventTarget.prototype stays on the window's chain (Hyperion walks it on Instagram).
    Object.setPrototypeOf(WP, new Proxy(Object.create(below), {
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
      #media; #matches;
      constructor(type, init) {
        super(type, init);
        this.#media = init && init.media !== undefined ? String(init.media) : '';
        this.#matches = !!(init && init.matches);
      }
      get media() { return this.#media; }
      get matches() { return this.#matches; }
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
  // Interface objects without a constructor: the instances are made with Object.create.
  const illegal = () => { throw new TypeError('Illegal constructor'); };
  class CSSStyleDeclaration {
    constructor() { illegal(); }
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
    [Symbol.iterator]() { return this.__b.items()[Symbol.iterator](); }
  }
  const isIndex = (k) => typeof k === 'string' && /^\d+$/.test(k);
  // CSSOM's CSSStyleProperties attributes (style.backgroundColor, style['background-color']):
  // real accessors on the prototype, each defined the first time its name is used. A proxy
  // under that prototype sees only those first uses and indices, so a declaration is an
  // ordinary object and later reads and writes are plain accessor calls.
  class CSSStyleProperties extends CSSStyleDeclaration {
    get cssFloat() { return this.getPropertyValue('float'); }
    set cssFloat(v) { this.setProperty('float', v); }
  }
  // @font-face and @page descriptors, which @supports does not know as properties.
  const DESCRIPTORS = new Set(['src', 'font-display', 'unicode-range', 'size', 'size-adjust', 'ascent-override', 'descent-override', 'line-gap-override']);
  const defineProperty = (k) => {
    if (k.startsWith('_') || k.startsWith('--')) return false;
    const prop = kebab(k);
    if (!DESCRIPTORS.has(prop) && !N(SUPPORTS, prop, 'initial')) return false;
    Object.defineProperty(CSSStyleProperties.prototype, k, {
      get() { return this.__b.get(prop); },
      set(v) {
        const b = this.__b;
        if (b.ro) fail("Failed to set the '" + k + "' property on 'CSSStyleDeclaration': " + RO, 'NoModificationAllowedError');
        v = v === null ? '' : String(v);
        if (v === '' || v.trim() === '') this.removeProperty(prop); else b.set(prop, v, false);
      },
      enumerable: true, configurable: true,
    });
    return true;
  };
  Object.setPrototypeOf(CSSStyleProperties.prototype, new Proxy(Object.create(CSSStyleDeclaration.prototype), {
    get(t, k, recv) {
      if (typeof k !== 'string' || k in t) return Reflect.get(t, k, recv);
      if (isIndex(k)) { const n = Number(k); return n < recv.length ? recv.item(n) : undefined; }
      return defineProperty(k) ? recv[k] : undefined;
    },
    set(t, k, v, recv) {
      if (typeof k === 'string' && !(k in t) && defineProperty(k)) { recv[k] = v; return true; }
      return Reflect.set(t, k, v, recv);
    },
    // ponytail: the trap has no receiver, so every index is "in" (Array.prototype methods on a
    // declaration stop at its length); an exact answer needs a native indexed getter.
    has(t, k) { return k in t || (typeof k === 'string' && (isIndex(k) || defineProperty(k))); },
  }));
  const declaration = (b, proto = CSSStyleProperties.prototype) => Object.create(proto, { __b: { value: b } });
  // `@page` rules: the margin descriptors.
  // ponytail: no `size`, `page-orientation`, `marks`, `bleed` (Stylo parses them for Gecko only).
  class CSSPageDescriptors extends CSSStyleDeclaration {}
  for (const side of ['', 'Top', 'Right', 'Bottom', 'Left']) {
    const prop = kebabOf('margin' + side);
    for (const k of new Set(['margin' + side, prop])) {
      Object.defineProperty(CSSPageDescriptors.prototype, k, { get() { return this.getPropertyValue(prop); }, set(v) { this.setProperty(prop, v); }, enumerable: true, configurable: true });
    }
  }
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
        // goes native while nothing observes the element's attributes and setAttribute is ours
        // (no page override): the element's parsed block is changed and serialized once, and the
        // attribute set skips the reparse (op 924: new text, false unchanged, null invalid).
        if (hit !== undefined || PD.fastSetAttr === undefined || EP.setAttribute !== PD.fastSetAttr || !(el.__sarko_id >= 0) || PD.attrWatched(el.__sarko_id, 1)) { write(t, hit !== undefined ? hit : D(3, t, k, v, i)); return; }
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
  // with ':' means the element (0); ::before / ::after (also one-colon) are theirs (1, 2),
  // OWN the next ones (3...);
  // other valid pseudo-elements report the element's style (ponytail: no style of their
  // own yet); invalid ones an empty declaration (-1).
  const PSEUDOS = /^::(marker|placeholder|selection|first-line|first-letter|backdrop|file-selector-button|details-content|picker-icon|checkmark|target-text|spelling-error|grammar-error|search-text|scroll-marker|scroll-marker-group|column|picker\(select\)|highlight\([a-z_-][\w-]*\)|view-transition(-(group|image-pair|old|new)\([a-z_-][\w-]*\))?)$/;
  const OWN = ['::marker', '::first-line', '::first-letter', '::selection', '::placeholder', '::backdrop'];
  const pseudoArg = (pseudo) => {
    const ps = pseudo == null ? '' : String(pseudo).toLowerCase();
    if (ps[0] !== ':') return 0;
    if (/^::?before$/.test(ps)) return 1;
    if (/^::?after$/.test(ps)) return 2;
    const own = OWN.indexOf(ps.replace(/^::?(?=first-l)/, '::'));
    return own >= 0 ? own + 3 : PSEUDOS.test(ps) ? 0 : -1;
  };
  W.getComputedStyle = function (el, pseudo) {
    if (!el || el.__sarko_id === undefined) throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
    // An element of another document (a same-origin frame) is known to its own window only.
    const view = el.ownerDocument && el.ownerDocument.defaultView;
    if (view && view !== W && view.getComputedStyle !== W.getComputedStyle) return view.getComputedStyle(el, pseudo);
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
    constructor() { illegal(); }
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
  const styleOf = (rule, proto) => rule.__style || (rule.__style = declaration({
    rule,
    css: () => S(5, ownerOf(rule), pathOf(rule)) || '',
    items: () => split(S(6, ownerOf(rule), pathOf(rule))),
    get: (k) => split(S(7, ownerOf(rule), pathOf(rule), k))[0] || '',
    prio: (k) => split(S(7, ownerOf(rule), pathOf(rule), k))[1] === 'important',
    set: (k, v, imp) => { S(8, ownerOf(rule), pathOf(rule), k, v, imp ? 1 : 0); changed(rule.__sheet); },
    remove: (k) => { S(9, ownerOf(rule), pathOf(rule), k); changed(rule.__sheet); },
    setCss: (v) => { S(11, ownerOf(rule), pathOf(rule), v); changed(rule.__sheet); },
  }, proto));
  const withStyle = (C) => def(C.prototype, 'style', { get() { return styleOf(this); }, set(v) { this.style.cssText = String(v); } });
  // A container's (sheet's or grouping rule's) live CSSRuleList.
  class CSSRuleList {
    constructor() { illegal(); }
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
  const changed = (sheet) => { if (sheet._owners) sheet._sync(); }; // constructed: re-text adopters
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
    changed(sheet);
    return i;
  };
  const deleteFrom = (c, sheet, path, index) => {
    const list = c.__rules();
    index = Number(index) >>> 0;
    check(S(4, sheet.__el.__sarko_id, path, index));
    list.splice(index, 1);
    changed(sheet);
  };
  class CSSGroupingRule extends CSSRule {
    __rules() { return containerRules(this, this.__sheet, this, pathOf(this)); }
    get cssRules() { return this.__cr || (this.__cr = ruleList(this)); }
    insertRule(rule, index) { need(1, arguments, 'insertRule', 'CSSGroupingRule'); return insertInto(this, this.__sheet, this, pathOf(this), rule, index); }
    deleteRule(index) { need(1, arguments, 'deleteRule', 'CSSGroupingRule'); deleteFrom(this, this.__sheet, pathOf(this), index); }
  }
  // Invalid selectors are ignored (CSSOM selectorText setter).
  const selectorText = { get: at('selectorText'), set(v) { S(10, ownerOf(this), pathOf(this), String(v)); changed(this.__sheet); } };
  class CSSStyleRule extends CSSGroupingRule {}
  def(CSSStyleRule.prototype, 'selectorText', selectorText);
  withStyle(CSSStyleRule);
  class CSSConditionRule extends CSSGroupingRule { get conditionText() { return this.__info.attrs.conditionText ?? ''; } }
  class CSSMediaRule extends CSSConditionRule { get media() { return mediaList(this.conditionText); } }
  class CSSSupportsRule extends CSSConditionRule {}
  class CSSContainerRule extends CSSConditionRule {
    get conditions() { return Object.freeze((this.__info.attrs.conditions ?? '').split('\n').map((c) => { const [name, query] = c.split('\t'); return { name, query }; })); }
    get containerName() { const c = this.conditions; return c.length === 1 ? c[0].name : ''; }
    get containerQuery() { const c = this.conditions; return c.length === 1 ? c[0].query : ''; }
  }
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
  def(CSSPageRule.prototype, 'style', { get() { return styleOf(this, CSSPageDescriptors.prototype); }, set(v) { this.style.cssText = String(v); } });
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
  // A <style> in a document without a window (createHTMLDocument, DOMParser): parsed when asked
  // for, for the CSSOM only (Closure's sanitizers read rules this way).
  const inertText = new WeakMap();
  const inertSheet = (el) => {
    if (el.localName !== 'style' || el.getRootNode().nodeType !== 9) return null;
    const t = el.textContent;
    if (inertText.get(el) !== t) { S(14, el.__sarko_id, ''); inertText.set(el, t); }
    return sheetOf(el);
  };
  const isLink = (s) => s.__el && s.__el.localName === 'link';
  const P = PlatformSheet.prototype, SP = W.StyleSheet.prototype;
  const crossOrigin = (s) => { try { return isLink(s) && new URL(s.__el.href, location.href).origin !== location.origin; } catch (e) { return true; } };
  const ownRules = (s) => { if (crossOrigin(s)) fail("Failed to read the 'cssRules' property from 'CSSStyleSheet': Cannot access rules", 'SecurityError'); };
  // A constructed sheet (platform.js, it has `_owners`) keeps its rules in the inert sheet of
  // a detached <style>, made on first use, so its rules are the same objects as any sheet's.
  const constructed = (s) => s._owners !== undefined;
  const newStyle = document.createElement.bind(document, 'style');
  const parse = (s) => { s.__el.textContent = s._text; S(14, s.__el.__sarko_id, ''); };
  const made = (s) => {
    if (!constructed(s) || s.__el) return s;
    Object.defineProperties(s, { __el: { value: newStyle() }, __list: { value: null, writable: true }, __reparsed: { value: 0, writable: true }, __gen: { value: () => s.__reparsed } });
    parse(s);
    return s;
  };
  P.__rules = function () { return containerRules(made(this), this, null, ''); };
  // The text a constructed sheet's adopters get.
  P.__flat = function () {
    const id = made(this).__el.__sarko_id, out = [];
    for (let i = 0, n = S(1, id, ''); i < n; i++) out.push(split(S(2, id, String(i)))[2]);
    return out.join('\n');
  };
  def(P, 'cssRules', { get() { made(this); ownRules(this); return this.__cr || (this.__cr = ruleList(this)); } });
  def(P, 'rules', { get() { return this.cssRules; } });
  // The attributes a <style> or <link> gives its sheet; a constructed one has none.
  const ownerEl = (s) => (constructed(s) ? null : s.__el);
  def(SP, 'href', { get() { return isLink(this) ? this.__el.href || null : null; } });
  def(SP, 'media', { get() { const el = ownerEl(this); return mediaList(el ? el.getAttribute('media') : this.__media); } });
  def(SP, 'title', { get() { const el = ownerEl(this); return el ? el.getAttribute('title') : null; } });
  def(SP, 'type', { get() { return 'text/css'; } });
  def(P, 'ownerRule', { get() { return null; } });
  def(SP, 'parentStyleSheet', { get() { return null; } });
  def(SP, 'ownerNode', { get() { return ownerEl(this) || null; } });
  def(SP, 'disabled', { get() { const el = ownerEl(this); return el ? !!S(12, el.__sarko_id, '') : !!this.__dis; }, set(v) { const el = ownerEl(this); if (el) S(13, el.__sarko_id, '', v ? 1 : 0); else if (this.__dis !== !!v) { this.__dis = !!v; this._sync(); } } });
  const need =(n, args, method, iface) => { if (args.length < n) throw new TypeError("Failed to execute '" + method + "' on '" + iface + "': " + n + ' argument required, but only ' + args.length + ' present.'); };
  P.insertRule = function (rule, index) {
    need(1, arguments, 'insertRule', 'CSSStyleSheet');
    made(this); ownRules(this);
    return insertInto(this, this, null, '', rule, index);
  };
  P.deleteRule = function (index) {
    need(1, arguments, 'deleteRule', 'CSSStyleSheet');
    made(this); ownRules(this);
    deleteFrom(this, this, '', index);
  };
  P.replaceSync = function (text) {
    need(1, arguments, 'replaceSync', 'CSSStyleSheet');
    if (!constructed(this)) fail("Failed to execute 'replaceSync' on 'CSSStyleSheet': Can't call replaceSync on non-constructed CSSStyleSheets.", 'NotAllowedError');
    this._text = String(text);
    if (this.__el) { this.__reparsed++; parse(this); }
    this._sync();
  };
  P.replace = async function replace(text) {
    need(1, arguments, 'replace', 'CSSStyleSheet');
    this.replaceSync(text);
    return this;
  };
  P.addRule = function (sel, body, index) {
    this.insertRule(String(sel) + ' { ' + String(body) + ' }', index === undefined ? this.__rules().length : index);
    return -1;
  };
  P.removeRule = function (index) { this.deleteRule(index === undefined ? 0 : index); };
  class StyleSheetList {
    constructor() { illegal(); }
    get length() { return this.__l().length; }
    item(i) { const l = this.__l(); i = Number(i) >>> 0; return i < l.length ? l[i] : null; }
  }
  const sheetList = Object.create(StyleSheetList.prototype);
  sheetList.__l = () => (N(SHEET, 0, 0, '') || []).map((id) => sheetOf(wrap(id)));
  const sheetListLive = liveList(sheetList, (t) => t.__l());
  def(document, 'styleSheets', { get() { return sheetListLive; } });
  for (const C of [globalThis.HTMLStyleElement, globalThis.HTMLLinkElement, globalThis.SVGStyleElement]) if (C) def(C.prototype, 'sheet', { get() { return this.isConnected ? (hasSheet(this) ? sheetOf(this) : null) : inertSheet(this); } });
  // <style>.disabled is its sheet's flag (<link> reflects its attribute, bindings/reflect.js).
  if (W.HTMLStyleElement) def(W.HTMLStyleElement.prototype, 'disabled', { get() { return !!this.sheet?.disabled; }, set(v) { const s = this.sheet; if (s) s.disabled = !!v; }, enumerable: true });
  Object.assign(W, { CSSStyleDeclaration, CSSStyleProperties, CSSPageDescriptors, CSSRule, CSSGroupingRule, CSSConditionRule, CSSRuleList, MediaList, StyleSheetList }, RULE_CLASSES);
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
  // CSS Custom Highlight API: the objects, so code that registers highlights runs.
  // ponytail: nothing is painted for them; wire CSS.highlights into blitz-paint to show them.
  if (!W.Highlight) {
    W.Highlight = class Highlight extends Set { constructor(...ranges) { super(); this.priority = 0; this.type = 'highlight'; for (const r of ranges) this.add(r); } };
    W.CSS.highlights = new Map();
  }

  // ------------------------------------------------------------------ CSSOM View geometry
  const HP = W.HTMLElement.prototype; // offset* are HTMLElement members, client* and scroll* Element's
  const vp = (k) => N(OP.viewport, k); // not W.innerWidth: the page may have replaced it
  const G = (el) => N(OP.geom, el.__sarko_id) || [];
  const isRoot = (el) => el === document.documentElement;
  const isBody = (el) => el === document.body;
  def(HP, 'offsetLeft', { enumerable: true, get() { return Math.round(G(this)[0] || 0); } });
  def(HP, 'offsetTop', { enumerable: true, get() { return Math.round(G(this)[1] || 0); } });
  def(HP, 'offsetWidth', { enumerable: true, get() { return Math.round(G(this)[2] || 0); } });
  def(HP, 'offsetHeight', { enumerable: true, get() { return Math.round(G(this)[3] || 0); } });
  def(HP, 'offsetParent', { enumerable: true, get() { if (isRoot(this) || isBody(this)) return null; const p = G(this)[4]; return p >= 0 ? wrap(p) : null; } });
  // client* are 0 for an inline box (op 52 reports none for it).
  def(EP, 'clientLeft',{ get() { return Math.round(G(this)[5] || 0); } });
  def(EP, 'clientTop', { get() { return Math.round(G(this)[6] || 0); } });
  def(EP, 'clientWidth', { get() { return isRoot(this) ? vp(0) : Math.round(G(this)[7] || 0); } });
  def(EP, 'clientHeight', { get() { return isRoot(this) ? vp(1) : Math.round(G(this)[8] || 0); } });
  def(EP, 'scrollWidth', { get() { return Math.round(G(this)[9] || 0); } });
  def(EP, 'scrollHeight', { get() { return Math.round(G(this)[10] || 0); } });
  // Scrolling (CSSOM View): native op `scroll` (node or -1 = viewport, x, y, by); NaN keeps
  // the current offset. https://drafts.csswg.org/cssom-view/#dom-window-scroll
  const fin = (v) => { v = Number(v); return Number.isFinite(v) ? v : 0; };
  const BEHAVIOR = ['auto', 'instant', 'smooth']; // the native ops' numbering
  const behaviorOf = (o) => {
    if (o == null || o.behavior === undefined) return 0;
    const i = BEHAVIOR.indexOf(String(o.behavior));
    if (i < 0) throw new TypeError("Failed to read the 'behavior' property from 'ScrollOptions': The provided value '" + o.behavior + "' is not a valid enum value of type ScrollBehavior.");
    return i;
  };
  const scrollArgs = (args, by, iface, method) => {
    if (args.length >= 2) return [fin(args[0]), fin(args[1]), 0];
    const o = args[0];
    if (o !== undefined && o !== null && typeof o !== 'object' && typeof o !== 'function') throw new TypeError("Failed to execute '" + method + "' on '" + iface + "': The provided value is not of type 'ScrollToOptions'.");
    const behavior = behaviorOf(o);
    const pick = (k) => (o == null || o[k] === undefined ? (by ? 0 : NaN) : fin(o[k]));
    return [pick('left'), pick('top'), behavior];
  };
  // Scroll promises: a smooth scroll settles when the native side reports it ended.
  const scrolling = new Set();
  const settled = (ids) => (ids && ids.length
    ? new Promise((resolve) => scrolling.add({ left: new Set(ids), interrupted: false, resolve }))
    : Promise.resolve({ interrupted: false }));
  globalThis.__sarko_scroll_done = (id, interrupted) => {
    for (const s of scrolling) {
      if (!s.left.delete(id)) continue;
      if (interrupted) s.interrupted = true;
      if (!s.left.size) { scrolling.delete(s); s.resolve({ interrupted: s.interrupted }); }
    }
  };
  // WebIDL: an operation that returns a promise rejects for bad arguments, it does not throw.
  const rejecting = (f) => function (...a) { try { return f.apply(this, a); } catch (e) { return Promise.reject(e); } };
  const scrollWin = (by, method) => rejecting(function (...a) { const [x, y, b] = scrollArgs(a, by, 'Window', method); return settled(N(OP.scroll, -1, x, y, by ? 1 : 0, b)); });
  const scrollEl = (by, method) => rejecting(function (...a) {
    const [x, y, b] = scrollArgs(a, by, 'Element', method);
    const viewport = isRoot(this) || (isBody(this) && document.compatMode === 'BackCompat');
    return settled(N(OP.scroll, viewport ? -1 : this.__sarko_id, x, y, by ? 1 : 0, b));
  });
  W.scroll = scrollWin(false, 'scroll'); W.scrollTo = scrollWin(false, 'scrollTo'); W.scrollBy = scrollWin(true, 'scrollBy');
  // window.focus()/blur(): one top-level window per tab, always the focused one, so the
  // focusing steps change nothing (https://html.spec.whatwg.org/#dom-window-focus).
  if (typeof W.focus !== 'function') { W.focus = function focus() {}; W.blur = function blur() {}; }
  EP.scroll = scrollEl(false, 'scroll'); EP.scrollTo = scrollEl(false, 'scrollTo'); EP.scrollBy = scrollEl(true, 'scrollBy');
  // https://drafts.csswg.org/cssom-view/#dom-element-scrollintoview (native op 67)
  const ALIGN = ['start', 'center', 'end', 'nearest'];
  EP.scrollIntoView = function scrollIntoView(arg = true) {
    let block = arg === false ? 2 : 0, inline = 3, behavior = 0;
    if (arg !== null && typeof arg === 'object') {
      behavior = behaviorOf(arg);
      const read = (k, d) => {
        if (arg[k] === undefined) return d;
        const i = ALIGN.indexOf(String(arg[k]));
        if (i < 0) throw new TypeError("Failed to execute 'scrollIntoView' on 'Element': The provided value '" + arg[k] + "' is not a valid enum value of type ScrollLogicalPosition.");
        return i;
      };
      block = read('block', 0); inline = read('inline', 3);
    }
    return settled(N(67, this.__sarko_id, block, inline, behavior));
  };
  // scrollTop / scrollLeft: the root (and <body> in quirks mode) reflect the viewport.
  const viewportEl = (el) => isRoot(el) || (isBody(el) && document.compatMode === 'BackCompat');
  def(EP, 'scrollLeft', { get() { return viewportEl(this) ? vp(3) : isBody(this) ? 0 : G(this)[11] || 0; }, set(v) { if (viewportEl(this)) N(OP.scroll, -1, fin(v), NaN, 0); else if (!isBody(this)) N(OP.scroll, this.__sarko_id, fin(v), NaN, 0); } });
  def(EP, 'scrollTop', { get() { return viewportEl(this) ? vp(2) : isBody(this) ? 0 : G(this)[12] || 0; }, set(v) { if (viewportEl(this)) N(OP.scroll, -1, NaN, fin(v), 0); else if (!isBody(this)) N(OP.scroll, this.__sarko_id, NaN, fin(v), 0); } });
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
  const rectOf = (el) => { const r = N(OP.rect, el.__sarko_id); return new DOMRect(r[0], r[1], r[2], r[3]); };
  // One rect per box fragment (an inline box has one per line).
  const fragmentsOf = (el) => { const r = N(OP.rect, el.__sarko_id, 1), l = []; for (let i = 0; i < r.length; i += 4) l.push(new DOMRect(r[i], r[i + 1], r[i + 2], r[i + 3])); return l; };
  EP.getBoundingClientRect = function () { return rectOf(this); };
  // CSSOM View: every box has a rect, an empty inline included (jQuery's :visible relies on it).
  // ponytail: a zero-size box is told from no box by checkVisibility (ancestor walk).
  EP.getClientRects = function () { let l = fragmentsOf(this); const r = l[0]; if (l.length < 2 && !(r.width || r.height || (this.localName !== 'option' && this.localName !== 'optgroup' && this.checkVisibility()))) l = []; l.item = (i) => l[i] || null; return l; };
  // https://drafts.fxtf.org/geometry/#DOMPoint: (x, y, z, w) with defaults 0, 0, 0, 1.
  class DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) { this.x = +x; this.y = +y; this.z = +z; this.w = +w; }
    static fromPoint(p) { p = p || {}; return new this(p.x ?? 0, p.y ?? 0, p.z ?? 0, p.w ?? 1); }
    toJSON() { return { x: this.x, y: this.y, z: this.z, w: this.w }; }
    // 2D matrices only, as DOMMatrix (web/canvas.js).
    matrixTransform(init = {}) {
      const differ = (x, y) => init[x] !== undefined && init[y] !== undefined && init[x] !== init[y] && !Object.is(init[x], init[y]);
      if (['a m11', 'b m12', 'c m21', 'd m22', 'e m41', 'f m42'].some((p) => differ(...p.split(' '))) || (init.is2D === true && (init.m33 ?? 1) !== 1)) throw new TypeError('Inconsistent DOMMatrixInit.');
      const { a, b, c, d, e, f } = new DOMMatrix(init);
      return new DOMPoint(a * this.x + c * this.y + e * this.w, b * this.x + d * this.y + f * this.w, this.z, this.w);
    }
  }
  class DOMPoint extends DOMPointReadOnly {}
  Object.assign(W, { DOMRect, DOMRectReadOnly, DOMPoint, DOMPointReadOnly });

  // https://drafts.fxtf.org/geometry/#DOMQuad
  class DOMQuad {
    #p;
    constructor(p1, p2, p3, p4) { this.#p = [p1, p2, p3, p4].map((p) => DOMPoint.fromPoint(p)); }
    get p1() { return this.#p[0]; }
    get p2() { return this.#p[1]; }
    get p3() { return this.#p[2]; }
    get p4() { return this.#p[3]; }
    static fromRect(r) {
      const { x = 0, y = 0, width = 0, height = 0 } = r || {};
      return new DOMQuad({ x, y }, { x: x + width, y }, { x: x + width, y: y + height }, { x, y: y + height });
    }
    static fromQuad(q) { q = q || {}; return new DOMQuad(q.p1, q.p2, q.p3, q.p4); }
    getBounds() {
      const xs = this.#p.map((p) => p.x), ys = this.#p.map((p) => p.y), x = Math.min(...xs), y = Math.min(...ys);
      return new DOMRect(x, y, Math.max(...xs) - x, Math.max(...ys) - y);
    }
    toJSON() { return { p1: this.p1, p2: this.p2, p3: this.p3, p4: this.p4 }; }
  }
  Object.defineProperty(DOMQuad.prototype, Symbol.toStringTag, { value: 'DOMQuad', configurable: true });
  Object.defineProperty(W, 'DOMQuad', { value: DOMQuad, writable: true, configurable: true });

  // https://drafts.csswg.org/cssom-view/#the-geometryutils-interface (elements and the document).
  // ponytail: quads are the axis-aligned boxes of the layout rects, so a rotated or skewed box
  // reports its bounds; real corners need the accumulated transform from the layout side.
  const boxRects = (node, box = 'border') => {
    if (node && node.nodeType === 9) { const e = node.documentElement; return [new DOMRect(0, 0, e.clientWidth, e.clientHeight)]; }
    if (!node || node.nodeType !== 1) return [];
    const rects = Array.from(node.getClientRects());
    if (box === 'border' || !rects.length) return rects;
    const s = W.getComputedStyle(node), px = (k) => parseFloat(s[k]) || 0;
    const edge = (side) => (box === 'margin' ? -px('margin' + side)
      : px('border' + side + 'Width') + (box === 'content' ? px('padding' + side) : 0));
    const top = edge('Top'), bottom = edge('Bottom'), left = edge('Left'), right = edge('Right');
    return rects.map((r, i) => {
      const l = i ? 0 : left, rt = i === rects.length - 1 ? right : 0; // inline fragments: outer edges only
      return new DOMRect(r.x + l, r.y + top, r.width - l - rt, r.height - top - bottom);
    });
  };
  const originOf = (node, box) => {
    const r = boxRects(node, box)[0];
    if (!r) throw new W.DOMException('The node has no box.', 'NotFoundError');
    return r;
  };
  const converter = (to, from, options) => {
    const a = originOf(from, options && options.fromBox), b = originOf(to, options && options.toBox);
    const dx = a.x - b.x, dy = a.y - b.y;
    return (p) => { p = p || {}; return new DOMPoint((p.x || 0) + dx, (p.y || 0) + dy, p.z || 0, p.w ?? 1); };
  };
  const geometry = {
    getBoxQuads(options) {
      const rects = boxRects(this, options && options.box);
      const rel = options && options.relativeTo;
      const o = rel && rects.length ? originOf(rel) : { x: 0, y: 0 };
      return rects.map((r) => DOMQuad.fromRect({ x: r.x - o.x, y: r.y - o.y, width: r.width, height: r.height }));
    },
    convertPointFromNode(point, from, options) { return converter(this, from, options)(point); },
    convertRectFromNode(rect, from, options) {
      const q = DOMQuad.fromRect(rect), f = converter(this, from, options);
      return new DOMQuad(f(q.p1), f(q.p2), f(q.p3), f(q.p4));
    },
    convertQuadFromNode(quad, from, options) {
      const f = converter(this, from, options);
      return new DOMQuad(f(quad.p1), f(quad.p2), f(quad.p3), f(quad.p4));
    },
  };
  for (const P of [EP, W.Document.prototype]) {
    for (const k in geometry) Object.defineProperty(P, k, { value: geometry[k], writable: true, enumerable: true, configurable: true });
  }

  // IntersectionObserver / ResizeObserver: webstd/observers.js (observers stream).
  // MutationObserver: platform.js (webcomponents stream; shadow roots, characterData for Shady DOM).

  // URL, URLSearchParams: webstd/url.js (shared with workers).

  // TextEncoder / TextDecoder: webstd/encoding.js (shared with workers).

  // crypto: webstd/crypto.js (shared with workers).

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
