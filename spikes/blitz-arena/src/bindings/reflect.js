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
  const int = (s) => { const m = /^[\t\n\f\r ]*([+-]?\d+)/.exec(s); return m ? Number(m[1]) : null; };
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
          set [n](v) { if (d.isNullable && v === null) del(this, a); else set(this, a, String(v)); },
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
  const define = (P, name, d) => {
    if (d.customGetter) return;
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
    for (const [name, d] of Object.entries(attrs)) if (!handled(P, name)) define(P, name, d);
  }
  // Attributes newer than the generated table.
  const priority = { type: 'enum', keywords: ['high', 'low', 'auto'], defaultVal: 'auto', invalidVal: 'auto', domAttrName: 'fetchpriority' };
  for (const tag of ['img', 'link', 'script']) if (!handled(classOf(tag).prototype, 'fetchPriority')) define(classOf(tag).prototype, 'fetchPriority', priority);
  for (const [name, d] of Object.entries(R.global)) define(HE.prototype, name, name === 'tabIndex' ? Object.assign({}, d, { defaultVal: -1 }) : d);
  // tabIndex default: 0 for elements that are focusable by default.
  for (const tag of ['a', 'area', 'button', 'input', 'select', 'textarea', 'iframe', 'object']) {
    const P = classOf(tag).prototype;
    if (!Object.prototype.hasOwnProperty.call(P, 'tabIndex')) define(P, 'tabIndex', { type: 'long', defaultVal: 0, domAttrName: 'tabindex' });
  }
  // ARIA reflection (ARIAMixin on Element): nullable DOMString, attribute aria-*.
  const aria = ['ActiveDescendant', 'Atomic', 'AutoComplete', 'BrailleLabel', 'BrailleRoleDescription', 'Busy', 'Checked', 'ColCount', 'ColIndex', 'ColIndexText', 'ColSpan',
    'Current', 'Description', 'Disabled', 'Expanded', 'HasPopup', 'Hidden', 'Invalid', 'KeyShortcuts', 'Label', 'Level', 'Live', 'Modal', 'MultiLine', 'MultiSelectable',
    'Orientation', 'Placeholder', 'PosInSet', 'Pressed', 'ReadOnly', 'Relevant', 'Required', 'RoleDescription', 'RowCount', 'RowIndex', 'RowIndexText', 'RowSpan', 'Selected',
    'SetSize', 'Sort', 'ValueMax', 'ValueMin', 'ValueNow', 'ValueText'];
  const nullable = (a, n) => Object.assign(Object.getOwnPropertyDescriptor({ get [n]() { return get(this, a); }, set [n](v) { if (v === null) del(this, a); else set(this, a, String(v)); } }, n), { enumerable: true });
  for (const k of aria) if (k !== 'ActiveDescendant' && !(('aria' + k) in EP)) Object.defineProperty(EP, 'aria' + k, nullable('aria-' + k.toLowerCase(), 'aria' + k));
  if (!('role' in EP)) Object.defineProperty(EP, 'role', nullable('role', 'role'));
})();
