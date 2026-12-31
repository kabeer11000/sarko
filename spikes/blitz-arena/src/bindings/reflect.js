// HTML reflected IDL attributes (https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes)
// and ARIA reflection (https://w3c.github.io/aria/#ARIAMixin), from the generated table
// (bindings/generated/reflect-data.js, tools/webidl-gen). Boot script, after every other one:
// accessors that boot JS already defines on an element interface (forms.js value/type, media
// src, ...) keep priority; the generic ones from prelude/platform are replaced.
(function () {
  const R = globalThis.__sarko_reflect, T = globalThis.__sarko_tagClass;
  delete globalThis.__sarko_reflect;
  delete globalThis.__sarko_tagClass;
  if (!R || !T) return;
  const EP = globalThis.Element.prototype, HE = globalThis.HTMLElement;
  const get = (el, a) => EP.getAttribute.call(el, a);
  const set = (el, a, v) => EP.setAttribute.call(el, a, v);
  const del = (el, a) => EP.removeAttribute.call(el, a);
  const ws = /^[\t\n\f\r ]*/;
  // https://html.spec.whatwg.org/#rules-for-parsing-integers
  const int = (s) => { const m = /^[\t\n\f\r ]*([+-]?\d+)/.exec(s); return m ? Number(m[1]) + 0 : null; }; // + 0: no -0
  const nonNeg = (s) => { const v = int(s); return v === null || v < 0 ? null : v; };
  // https://html.spec.whatwg.org/#rules-for-parsing-floating-point-number-values
  const float = (s) => { const m = /^(-?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?)/.exec(String(s).replace(ws, '')); if (!m) return null; const v = Number(m[1]); return Number.isFinite(v) ? (Object.is(v, -0) ? 0 : v) : null; };
  const MAX = 2147483647;
  const sizeError = () => new DOMException('The value provided is out of range.', 'IndexSizeError');
  const lower = (s) => s.replace(/[A-Z]/g, (c) => c.toLowerCase());

  // The accessor pair for one reflected attribute: d = { type, keywords, defaultVal, ... }.
  // Accessors are made with computed keys so they are named "get <n>" / "set <n>" (WebIDL).
  function accessor(d, a, n) {
    const t = d.type, dv = d.defaultVal;
    switch (t) {
      case 'string': return { get [n]() { const v = get(this, a); return v === null ? '' : v; }, set [n](v) { set(this, a, d.treatNullAsEmptyString && v === null ? '' : String(v)); } };
      case 'url': return {
        get [n]() { const v = get(this, a); if (v === null) return ''; try { return new URL(v, this.baseURI).href; } catch (e) { return v; } },
        set [n](v) { set(this, a, String(v)); },
      };
      case 'boolean': return { get [n]() { return get(this, a) !== null; }, set [n](v) { if (v) set(this, a, ''); else del(this, a); } };
      case 'enum': {
        const kw = d.keywords || [], canon = d.nonCanon || {};
        const missing = dv === undefined ? '' : dv, invalid = d.invalidVal === undefined ? missing : d.invalidVal;
        return {
          get [n]() {
            const v = get(this, a);
            if (v === null) return missing;
            const l = lower(v);
            let r = invalid;
            for (const k of kw) if (lower(k) === l) { r = k; break; }
            return Object.prototype.hasOwnProperty.call(canon, r) ? canon[r] : r;
          },
          set [n](v) { if (d.isNullable && (v === null || v === undefined)) del(this, a); else set(this, a, String(v)); },
        };
      }
      case 'long': case 'limited long': {
        const limited = t === 'limited long', def = dv === undefined || dv === null ? (limited ? -1 : 0) : dv;
        return {
          get [n]() { const v = int(get(this, a)); return v === null || v > MAX || v < -MAX - 1 || (limited && v < 0) ? def : v; },
          set [n](v) { v = Number(v) | 0; if (limited && v < 0) throw sizeError(); set(this, a, String(v)); },
        };
      }
      case 'unsigned long': case 'limited unsigned long': case 'limited unsigned long with fallback': case 'clamped unsigned long': {
        const positive = t.startsWith('limited'), def = dv === undefined || dv === null ? (positive ? 1 : 0) : dv;
        return {
          get [n]() {
            let v = nonNeg(get(this, a));
            if (t === 'clamped unsigned long') return v === null ? def : Math.min(Math.max(v, d.min), d.max);
            if (v === null || v > MAX || (positive && v === 0)) return def;
            return v;
          },
          set [n](v) {
            v = Number(v) >>> 0;
            if (positive && v === 0) { if (t === 'limited unsigned long') throw sizeError(); v = def; }
            if (v > MAX) v = def;
            set(this, a, String(v));
          },
        };
      }
      case 'double': case 'limited double': {
        const def = dv === undefined || dv === null ? 0 : dv, limited = t === 'limited double';
        return {
          get [n]() { const v = float(get(this, a)); return v === null || (limited && v <= 0) ? def : v; },
          set [n](v) { v = Number(v); if (!Number.isFinite(v)) throw new TypeError("The provided double value is non-finite."); if (limited && v <= 0) return; set(this, a, String(v)); },
        };
      }
      default: return null; // tokenlists: not reflected generically yet
    }
  }
  // Own accessors of boot JS between P and HTMLElement.prototype win (custom getters).
  const handled = (P, name) => { for (let p = P; p && p !== HE.prototype; p = Object.getPrototypeOf(p)) if (Object.prototype.hasOwnProperty.call(p, name)) return true; return false; };
  // Simple accessors of boot JS that the table does better (enumerated values, ranges, defaults).
  const better = new Set(['as', 'cols', 'crossOrigin', 'decoding', 'formEnctype', 'formMethod', 'maxLength', 'minLength', 'poster', 'preload', 'referrerPolicy', 'rows', 'size', 'start']);
  const betterOn = { form: ['autocomplete'], li: ['value'], object: ['type'], video: ['width', 'height'] };
  const define = (P, name, d) => {
    if (d.customGetter || name === 'nonce') return; // nonce: a slot (platform.js), not reflected
    const o = accessor(d, d.domAttrName || name.toLowerCase(), name);
    const acc = o && Object.getOwnPropertyDescriptor(o, name);
    if (acc) Object.defineProperty(P, name, { get: acc.get, set: acc.set, enumerable: true, configurable: true });
  };
  // Element interfaces: the existing class of the tag, else a new one (HTMLQuoteElement, ...).
  const classes = new Map();
  const classOf = (tag) => {
    const name = R.iface[tag];
    if (!name) return HE;
    let C = T[tag];
    if (!C || C === HE || C.name !== name) {
      C = classes.get(name) || globalThis[name];
      if (!C || typeof C !== 'function') {
        C = { [name]: class extends HE {} }[name];
        Object.defineProperty(globalThis, name, { value: C, writable: true, configurable: true });
      }
      T[tag] = C;
    }
    classes.set(name, C);
    return C;
  };
  for (const [tag, attrs] of Object.entries(R.tags)) {
    const P = classOf(tag).prototype;
    for (const [name, d] of Object.entries(attrs)) {
      if (name === 'preload') d.defaultVal = 'metadata'; // the table lists the values allowed
      if (better.has(name) || (betterOn[tag] || []).includes(name) || !handled(P, name)) define(P, name, d);
    }
  }
  // A frameset's handlers for window events are the window's, as a body's (webstd/dom.js).
  const BP = globalThis.HTMLBodyElement.prototype, FP = classOf('frameset').prototype;
  for (const k of Object.getOwnPropertyNames(BP)) if (k.startsWith('on')) Object.defineProperty(FP, k, Object.getOwnPropertyDescriptor(BP, k));
  // https://html.spec.whatwg.org/#dom-fe-autocomplete: the normalized tokens, or "" if they are not valid.
  const NORMAL = new Set('name honorific-prefix given-name additional-name family-name honorific-suffix nickname username new-password current-password one-time-code organization-title organization street-address address-line1 address-line2 address-line3 address-level4 address-level3 address-level2 address-level1 country country-name postal-code cc-name cc-given-name cc-additional-name cc-family-name cc-number cc-exp cc-exp-month cc-exp-year cc-csc cc-type transaction-currency transaction-amount language bday bday-day bday-month bday-year sex url photo'.split(' '));
  const CONTACT = new Set('tel tel-country-code tel-national tel-area-code tel-local tel-local-prefix tel-local-suffix tel-extension email impp'.split(' '));
  const autofill = (el) => {
    const t = lower(get(el, 'autocomplete') || '').split(/[\t\n\f\r ]+/).filter(Boolean);
    const last = t[t.length - 1];
    if (last === 'on' || last === 'off') return t.length > 1 || (el.localName === 'input' && el.type === 'hidden') ? '' : last;
    let i = t.length - 1;
    if (last === 'webauthn' && i-- === 0) return last;
    if (i < 0 || !(NORMAL.has(t[i]) || CONTACT.has(t[i]))) return '';
    if (CONTACT.has(t[i--]) && /^(home|work|mobile|fax|pager)$/.test(t[i])) i--;
    if (/^(shipping|billing)$/.test(t[i])) i--;
    if (i >= 0 && t[i].startsWith('section-')) i--;
    return i < 0 ? t.join(' ') : '';
  };
  for (const tag of ['input', 'select', 'textarea']) Object.defineProperty(classOf(tag).prototype, 'autocomplete', { get() { return autofill(this); }, set(v) { set(this, 'autocomplete', String(v)); }, enumerable: true, configurable: true });
  // https://html.spec.whatwg.org/#dom-writingsuggestions: inherited.
  Object.defineProperty(HE.prototype, 'writingSuggestions', {
    get() { for (let e = this; e && e.nodeType === 1; e = e.parentNode) { const v = get(e, 'writingsuggestions'); if (v !== null) return lower(v) === 'false' ? 'false' : 'true'; } return 'true'; },
    set(v) { set(this, 'writingsuggestions', String(v)); }, enumerable: true, configurable: true });
  // The document's URL when missing or empty (HTML 4.10.18.6).
  for (const tag of ['button', 'input']) {
    const P = classOf(tag).prototype, set = Object.getOwnPropertyDescriptor(P, 'formAction').set;
    Object.defineProperty(P, 'formAction', { get() { const v = get(this, 'formaction'); if (!v) return this.ownerDocument.URL; try { return new URL(v, this.baseURI).href; } catch (e) { return v; } }, set, enumerable: true, configurable: true });
  }
  // Document colours reflect the body's (HTML 16.3.4).
  for (const [name, a] of Object.entries({ fgColor: 'text', linkColor: 'link', vlinkColor: 'vlink', alinkColor: 'alink', bgColor: 'bgcolor' })) {
    const body = (doc) => { const b = doc.body; return b && b.localName === 'body' ? b : null; };
    Object.defineProperty(globalThis.Document.prototype, name, Object.assign(Object.getOwnPropertyDescriptor({
      get [name]() { const b = body(this); return (b && get(b, a)) || ''; },
      set [name](v) { const b = body(this); if (b) set(b, a, v === null ? '' : String(v)); },
    }, name), { enumerable: true, configurable: true }));
  }
  // Attributes newer than the generated table.
  const priority = { type: 'enum', keywords: ['high', 'low', 'auto'], defaultVal: 'auto', invalidVal: 'auto', domAttrName: 'fetchpriority' };
  for (const tag of ['img', 'link', 'script']) if (!handled(classOf(tag).prototype, 'fetchPriority')) define(classOf(tag).prototype, 'fetchPriority', priority);
  for (const [name, d] of Object.entries(R.global)) define(HE.prototype, name, name === 'tabIndex' ? Object.assign({}, d, { defaultVal: -1 }) : d);
  // tabIndex default: 0 for elements that are focusable by default.
  for (const tag of ['a', 'area', 'button', 'input', 'select', 'textarea', 'iframe', 'frame', 'object']) {
    const P = classOf(tag).prototype;
    if (!Object.prototype.hasOwnProperty.call(P, 'tabIndex')) define(P, 'tabIndex', { type: 'long', defaultVal: 0, domAttrName: 'tabindex' });
  }
  // HTMLOrSVGElement: SVG elements have it too.
  for (const [name, defaultVal] of [['SVGElement', -1], ['SVGAElement', 0]]) {
    const C = globalThis[name];
    if (C && !Object.prototype.hasOwnProperty.call(C.prototype, 'tabIndex')) define(C.prototype, 'tabIndex', { type: 'long', defaultVal, domAttrName: 'tabindex' });
  }
  // ARIA reflection (ARIAMixin on Element): nullable DOMString, attribute aria-*.
  const aria = ['ActiveDescendant', 'Atomic', 'AutoComplete', 'BrailleLabel', 'BrailleRoleDescription', 'Busy', 'Checked', 'ColCount', 'ColIndex', 'ColIndexText', 'ColSpan',
    'Current', 'Description', 'Disabled', 'Expanded', 'HasPopup', 'Hidden', 'Invalid', 'KeyShortcuts', 'Label', 'Level', 'Live', 'Modal', 'MultiLine', 'MultiSelectable',
    'Orientation', 'Placeholder', 'PosInSet', 'Pressed', 'ReadOnly', 'Relevant', 'Required', 'RoleDescription', 'RowCount', 'RowIndex', 'RowIndexText', 'RowSpan', 'Selected',
    'SetSize', 'Sort', 'ValueMax', 'ValueMin', 'ValueNow', 'ValueText'];
  const nullable = (a, n) => Object.assign(Object.getOwnPropertyDescriptor({ get [n]() { return get(this, a); }, set [n](v) { if (v === null || v === undefined) del(this, a); else set(this, a, String(v)); } }, n), { enumerable: true });
  for (const k of aria) if (k !== 'ActiveDescendant' && !(('aria' + k) in EP)) Object.defineProperty(EP, 'aria' + k, nullable('aria-' + k.toLowerCase(), 'aria' + k));
  if (!('role' in EP)) Object.defineProperty(EP, 'role', nullable('role', 'role'));
  // Element references (HTML "reflecting content attributes in IDL", ARIAMixin): a set element
  // is kept beside the then empty attribute; else the attribute's ids are looked up.
  const refs = new WeakMap(); // element -> { name: element | element[] } set by script
  const lists = new WeakMap(); // element -> { name: last array returned } (same object if equal)
  const reachable = (el, t) => { for (let r = el.getRootNode(); r; r = r.host && r.host.getRootNode()) if (r.contains(t)) return true; return false; };
  const byId = (el, id) => { const r = el.getRootNode(); return r.getElementById ? r.getElementById(id) : null; };
  const element = (v, n) => { if (!(v instanceof globalThis.Element)) throw new TypeError("Failed to set the '" + n + "' property on 'Element': Failed to convert value to 'Element'."); return v; };
  for (const [suffix, many] of [['ActiveDescendant', false], ['Controls', true], ['DescribedBy', true], ['Details', true], ['ErrorMessage', true], ['FlowTo', true], ['LabelledBy', true], ['Owns', true]]) {
    const n = 'aria' + suffix + (many ? 'Elements' : 'Element'), a = 'aria-' + suffix.toLowerCase();
    if (n in EP) continue;
    Object.defineProperty(EP, n, {
      get() {
        const at = this.getAttribute(a), set = at === '' ? refs.get(this)?.[n] : undefined;
        if (!many) return set !== undefined ? (reachable(this, set) ? set : null) : at === null ? null : byId(this, at);
        if (set === undefined && at === null) return null;
        const now = set !== undefined ? set.filter((t) => reachable(this, t)) : at.split(/[\t\n\f\r ]+/).filter(Boolean).map((id) => byId(this, id)).filter(Boolean);
        let m = lists.get(this); if (!m) lists.set(this, (m = {}));
        const last = m[n];
        return last && last.length === now.length && last.every((t, i) => t === now[i]) ? last : (m[n] = Object.freeze(now));
      },
      set(v) {
        let m = refs.get(this); if (!m) refs.set(this, (m = {}));
        if (v === null || v === undefined) { delete m[n]; del(this, a); return; }
        m[n] = many ? Array.from(v, (t) => element(t, n)) : element(v, n);
        set(this, a, '');
      },
      enumerable: true, configurable: true,
    });
  }
  // DOMTokenList attributes whose element interfaces only exist here (the rest: platform.js).
  for (const [P, name, ns] of [[classOf('area').prototype, 'relList', 'http://www.w3.org/1999/xhtml'], [classOf('link').prototype, 'sizes', 'http://www.w3.org/1999/xhtml'],
    [classOf('output').prototype, 'htmlFor', 'http://www.w3.org/1999/xhtml'], [globalThis.SVGAElement && globalThis.SVGAElement.prototype, 'relList', 'http://www.w3.org/2000/svg']]) {
    if (!P) continue;
    const attr = name === 'relList' ? 'rel' : name === 'htmlFor' ? 'for' : name, lists = new WeakMap();
    Object.defineProperty(P, name, {
      get() { if (this.namespaceURI !== ns) return undefined; let l = lists.get(this); if (!l) lists.set(this, (l = new globalThis.DOMTokenList(this, attr, name === 'relList' ? ['noreferrer', 'noopener', 'opener'] : null))); return l; },
      set(v) { set(this, attr, String(v)); }, configurable: true, enumerable: true,
    });
  }
})();
