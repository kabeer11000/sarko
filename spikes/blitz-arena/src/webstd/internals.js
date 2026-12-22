// ElementInternals and CustomStateSet for autonomous custom elements, form-associated custom
// element state (value, validity, form owner, labels) and ARIA default semantics.
// https://html.spec.whatwg.org/multipage/custom-elements.html#element-internals
// https://html.spec.whatwg.org/multipage/custom-elements.html#customstateset
// Evaluated after webstd/shadow.js. ponytail: form-associated elements are not yet part of
// form submission, reset, or the forms stream's disabled/fieldset logic (formResetCallback,
// formDisabledCallback, FormData entries); :state() does not match in CSS.
(function () {
  const W = globalThis;
  const { N, wrap } = W.__sarko_webstd;
  const KEY = {};
  const S = new WeakMap(); // ElementInternals / CustomStateSet -> internal slots
  const attached = new WeakSet(); // elements with internals
  const slot = (o) => { const s = S.get(o); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const notFace = (what) => new DOMException("Failed to execute '" + what + "' on 'ElementInternals': The target element is not a form-associated custom element.", 'NotSupportedError');

  // CustomStateSet: a setlike of strings.
  class CustomStateSet {
    constructor(k) { if (k !== KEY) throw new TypeError('Illegal constructor'); S.set(this, new Set()); }
    get size() { return slot(this).size; }
    add(v) { slot(this).add(String(v)); return this; }
    delete(v) { return slot(this).delete(String(v)); }
    has(v) { return slot(this).has(String(v)); }
    clear() { slot(this).clear(); }
    forEach(cb, thisArg) { for (const v of slot(this)) cb.call(thisArg, v, v, this); }
    values() { return slot(this).values(); }
    keys() { return slot(this).values(); }
    entries() { return slot(this).entries(); }
    [Symbol.iterator]() { return slot(this).values(); }
  }
  Object.defineProperty(CustomStateSet.prototype, Symbol.toStringTag, { value: 'CustomStateSet', configurable: true });

  const flagNames = ['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort', 'rangeUnderflow', 'rangeOverflow', 'stepMismatch', 'badInput', 'customError'];
  class ValidityState {
    constructor(k, s) { if (k !== KEY) throw new TypeError('Illegal constructor'); S.set(this, s); }
    get valid() { const f = slot(this).flags; return !flagNames.some((k) => f[k]); }
  }
  for (const k of flagNames) Object.defineProperty(ValidityState.prototype, k, { get() { return !!slot(this).flags[k]; }, enumerable: true, configurable: true });
  if (!W.ValidityState) W.ValidityState = ValidityState;

  const faceOf = (el) => { const C = W.customElements.get(el.localName); return !!(C && C.__face); };
  const face = (i, what) => { const s = slot(i); if (!faceOf(s.el)) throw notFace(what); return s; };
  class ElementInternals {
    constructor(k, el) {
      if (k !== KEY) throw new TypeError('Illegal constructor');
      S.set(this, { el, states: new CustomStateSet(KEY), flags: {}, message: '', anchor: null, value: null, state: null, aria: Object.create(null) });
    }
    get shadowRoot() {
      // The host's shadow root, even closed, if it is available to element internals (attached
      // while the element was custom or being constructed, or declaratively).
      const r = wrap(N(46, slot(this).el.__sarko_id, 1));
      return r && N(903, r.__sarko_id) & 64 ? r : null;
    }
    get states() { return slot(this).states; }
    // Form-associated custom elements.
    get form() {
      const el = face(this, 'form').el;
      const id = el.getAttribute('form');
      if (id !== null) { const f = el.isConnected ? document.getElementById(id) : null; return f && f.localName === 'form' ? f : null; }
      return el.closest('form');
    }
    setFormValue(value, state) { const s = face(this, 'setFormValue'); s.value = value; s.state = arguments.length > 1 ? state : value; }
    setValidity(flags, message, anchor) {
      const s = face(this, 'setValidity');
      const f = flags === undefined || flags === null ? {} : flags;
      const set = {};
      for (const k of flagNames) set[k] = !!f[k];
      const invalid = flagNames.some((k) => set[k]);
      if (invalid && (message === undefined || String(message) === '')) throw new TypeError("Failed to execute 'setValidity' on 'ElementInternals': The second argument should not be empty if one or more flags in the first argument are true.");
      if (anchor !== undefined && anchor !== null) {
        if (!(anchor instanceof W.HTMLElement)) throw new TypeError("Failed to execute 'setValidity' on 'ElementInternals': Failed to convert value to 'HTMLElement'.");
        // The anchor must be a shadow-including inclusive descendant of the element.
        let ok = false;
        for (let n = anchor; n; n = n.parentNode || n.host) if (n === s.el) { ok = true; break; }
        if (!ok) throw new DOMException("Failed to execute 'setValidity' on 'ElementInternals': The validation anchor is not a shadow-including descendant of the element.", 'NotFoundError');
      }
      s.flags = set;
      s.message = invalid ? String(message).replace(/\r\n?/g, '\n') : '';
      s.anchor = anchor || null;
    }
    get willValidate() {
      const el = face(this, 'willValidate').el;
      // Disabled: its own attribute, or a disabled fieldset ancestor (outside its first legend).
      if (el.hasAttribute('readonly') || el.hasAttribute('disabled')) return false;
      for (let p = el.parentElement, c = el; p; c = p, p = p.parentElement) {
        if (p.localName === 'fieldset' && p.hasAttribute('disabled') && !(c.localName === 'legend' && c === p.querySelector(':scope > legend'))) return false;
      }
      for (let p = el.parentElement; p; p = p.parentElement) if (p.localName === 'datalist') return false;
      return true;
    }
    get validity() { const s = face(this, 'validity'); return s.validity || (s.validity = new ValidityState(KEY, s)); }
    get validationMessage() { const s = face(this, 'validationMessage'); return s.message; }
    checkValidity() {
      const s = face(this, 'checkValidity');
      if (!this.willValidate || !flagNames.some((k) => s.flags[k])) return true;
      s.el.dispatchEvent(new W.Event('invalid', { cancelable: true }));
      return false;
    }
    reportValidity() { face(this, 'reportValidity'); return this.checkValidity(); }
    get labels() {
      const el = face(this, 'labels').el;
      const out = [];
      for (const l of document.querySelectorAll('label')) {
        const f = l.getAttribute('for');
        if (f !== null ? el.id === f && el.isConnected : l.contains(el) && !l.querySelector('input,button,select,textarea,meter,output,progress') && l !== el) out.push(l);
      }
      return out;
    }
  }
  // ARIA default semantics (ARIAMixin on ElementInternals): reflected into nothing, stored.
  const aria = ['role', 'ariaAtomic', 'ariaAutoComplete', 'ariaBrailleLabel', 'ariaBrailleRoleDescription', 'ariaBusy', 'ariaChecked', 'ariaColCount', 'ariaColIndex', 'ariaColIndexText', 'ariaColSpan',
    'ariaCurrent', 'ariaDescription', 'ariaDisabled', 'ariaExpanded', 'ariaHasPopup', 'ariaHidden', 'ariaInvalid', 'ariaKeyShortcuts', 'ariaLabel', 'ariaLevel', 'ariaLive', 'ariaModal',
    'ariaMultiLine', 'ariaMultiSelectable', 'ariaOrientation', 'ariaPlaceholder', 'ariaPosInSet', 'ariaPressed', 'ariaReadOnly', 'ariaRelevant', 'ariaRequired', 'ariaRoleDescription',
    'ariaRowCount', 'ariaRowIndex', 'ariaRowIndexText', 'ariaRowSpan', 'ariaSelected', 'ariaSetSize', 'ariaSort', 'ariaValueMax', 'ariaValueMin', 'ariaValueNow', 'ariaValueText'];
  for (const k of aria) {
    Object.defineProperty(ElementInternals.prototype, k, {
      get() { const v = slot(this).aria[k]; return v === undefined ? null : v; },
      set(v) { slot(this).aria[k] = v === null || v === undefined ? null : String(v); },
      enumerable: true, configurable: true,
    });
  }
  for (const k of ['ariaActiveDescendantElement']) {
    Object.defineProperty(ElementInternals.prototype, k, {
      get() { const v = slot(this).aria[k]; return v === undefined ? null : v; },
      set(v) { if (v !== null && v !== undefined && !(v instanceof W.Element)) throw new TypeError('Failed to set the \'' + k + '\' property: Failed to convert value to \'Element\'.'); slot(this).aria[k] = v || null; },
      enumerable: true, configurable: true,
    });
  }
  for (const k of ['ariaControlsElements', 'ariaDescribedByElements', 'ariaDetailsElements', 'ariaErrorMessageElements', 'ariaFlowToElements', 'ariaLabelledByElements', 'ariaOwnsElements']) {
    Object.defineProperty(ElementInternals.prototype, k, {
      get() { const v = slot(this).aria[k]; return v ? v.slice() : null; },
      set(v) { slot(this).aria[k] = v === null || v === undefined ? null : Array.from(v); },
      enumerable: true, configurable: true,
    });
  }
  Object.defineProperty(ElementInternals.prototype, Symbol.toStringTag, { value: 'ElementInternals', configurable: true });
  W.ElementInternals = ElementInternals;
  W.CustomStateSet = CustomStateSet;

  // HTMLElement.attachInternals(): autonomous custom elements, once, while precustomized
  // (constructor/upgrade) or custom, unless the definition disables internals.
  Object.defineProperty(W.HTMLElement.prototype, 'attachInternals', {
    value: function attachInternals() {
      const fail = (m) => new DOMException("Failed to execute 'attachInternals' on 'HTMLElement': " + m, 'NotSupportedError');
      if (this.__is) throw fail('Unable to attach ElementInternals to a customized built-in element.');
      const C = this.namespaceURI === 'http://www.w3.org/1999/xhtml' ? W.customElements.get(this.localName) : undefined;
      if (!C) throw fail('Unable to attach ElementInternals to non-custom elements.');
      if (C.__noInternals) throw fail('ElementInternals is disabled by disabledFeature static field.');
      if (attached.has(this)) throw fail('ElementInternals for the specified element was already attached.');
      if (this.__ce !== 'custom' && this.__ce !== 'pending') throw fail('The attachInternals() function cannot be called prior to the execution of the custom element constructor.');
      attached.add(this);
      return new ElementInternals(KEY, this);
    },
    writable: true, enumerable: true, configurable: true,
  });
})();
