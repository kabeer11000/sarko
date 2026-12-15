// Shadow DOM API surface over shadow/html.rs (ops 900-919): attachShadow with its init flags,
// ShadowRoot attributes, getHTML / setHTMLUnsafe (declarative shadow roots) and the HTML
// fragment serialization behind innerHTML/outerHTML. Evaluated after platform.js.
// https://dom.spec.whatwg.org/#dom-element-attachshadow
// https://html.spec.whatwg.org/multipage/dynamic-markup-insertion.html#dom-element-gethtml
(function () {
  const W = globalThis;
  const { N, wrap } = W.__sarko_webstd;
  const hooks = W.__sarko_webstd.hooks;
  const EP = W.Element.prototype, SRP = W.ShadowRoot.prototype;
  const CLOSED = 1, DELEGATES = 2, CLONABLE = 4, SERIALIZABLE = 8, MANUAL = 32;
  const flags = (r) => N(903, r.__id);
  const dict = (v, what) => {
    if (v === undefined || v === null) return {};
    if (typeof v !== 'object' && typeof v !== 'function') throw new TypeError(what + ': parameter is not an object.');
    return v;
  };
  const method = (proto, name, f) => Object.defineProperty(proto, name, { value: f, writable: true, enumerable: true, configurable: true });
  const getter = (proto, name, get) => Object.defineProperty(proto, name, { get, enumerable: true, configurable: true });

  method(EP, 'attachShadow', function attachShadow(init) {
    const what = "Failed to execute 'attachShadow' on 'Element'";
    if (init === undefined || init === null || typeof init !== 'object') throw new TypeError(what + ': 1 argument required, and it must be a ShadowRootInit dictionary.');
    const clonable = !!init.clonable, delegatesFocus = !!init.delegatesFocus;
    const mode = String(init.mode);
    const serializable = !!init.serializable;
    const sa = init.slotAssignment === undefined ? 'named' : String(init.slotAssignment);
    if (mode !== 'open' && mode !== 'closed') throw new TypeError(what + ": The provided value '" + mode + "' is not a valid enum value of type ShadowRootMode.");
    if (sa !== 'named' && sa !== 'manual') throw new TypeError(what + ": The provided value '" + sa + "' is not a valid enum value of type SlotAssignmentMode.");
    // Custom element definitions that disable shadow (custom elements code sets the hook).
    if (hooks.ceDisablesShadow && hooks.ceDisablesShadow(this)) throw new DOMException(what + ': This element does not support attachShadow.', 'NotSupportedError');
    const f = (mode === 'closed' ? CLOSED : 0) | (delegatesFocus ? DELEGATES : 0) | (clonable ? CLONABLE : 0) | (serializable ? SERIALIZABLE : 0) | (sa === 'manual' ? MANUAL : 0);
    const r = N(902, this.__id, f);
    if (typeof r === 'string') throw new DOMException(what + ': This element does not support attachShadow.', r);
    return wrap(r);
  });
  getter(EP, 'shadowRoot', function () {
    const r = wrap(N(46, this.__id, 1));
    return r && !(flags(r) & CLOSED) ? r : null;
  });

  getter(SRP, 'mode', function () { return flags(this) & CLOSED ? 'closed' : 'open'; });
  getter(SRP, 'delegatesFocus', function () { return !!(flags(this) & DELEGATES); });
  getter(SRP, 'clonable', function () { return !!(flags(this) & CLONABLE); });
  getter(SRP, 'serializable', function () { return !!(flags(this) & SERIALIZABLE); });
  getter(SRP, 'slotAssignment', function () { return flags(this) & MANUAL ? 'manual' : 'named'; });

  // getHTML(options): GetHTMLOptions { serializableShadowRoots = false, shadowRoots = [] }.
  function getHTML(options) {
    const o = dict(options, "Failed to execute 'getHTML'");
    const ser = !!o.serializableShadowRoots;
    let roots = [];
    if (o.shadowRoots !== undefined) {
      if (o.shadowRoots === null || typeof o.shadowRoots !== 'object' || typeof o.shadowRoots[Symbol.iterator] !== 'function') throw new TypeError("Failed to execute 'getHTML': The provided value cannot be converted to a sequence.");
      roots = Array.from(o.shadowRoots, (r) => {
        if (!(r instanceof W.ShadowRoot)) throw new TypeError("Failed to execute 'getHTML': Failed to convert value to 'ShadowRoot'.");
        return r.__id;
      });
    }
    return N(900, this.__id, ser ? 2 : 0, roots.join(','));
  }
  method(EP, 'getHTML', getHTML);
  method(SRP, 'getHTML', getHTML);

  // setHTMLUnsafe: innerHTML (same reactions and observers) with declarative shadow roots.
  function setHTMLUnsafe(html) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'setHTMLUnsafe': 1 argument required, but only 0 present.");
    N(901, 1);
    try { this.innerHTML = String(html); } finally { N(901, 0); }
  }
  method(EP, 'setHTMLUnsafe', setHTMLUnsafe);
  method(SRP, 'setHTMLUnsafe', setHTMLUnsafe);

  // HTMLTemplateElement declarative shadow root attributes (reflected).
  const TP = W.HTMLTemplateElement && W.HTMLTemplateElement.prototype;
  if (TP) {
    const enumAttr = (prop, attr, values, missing) => getter(TP, prop, function () {
      const v = this.getAttribute(attr);
      const k = v === null ? -1 : values.indexOf(v.toLowerCase());
      return k < 0 ? missing : values[k];
    });
    const setters = (prop, attr, bool) => {
      const d = Object.getOwnPropertyDescriptor(TP, prop) || {};
      Object.defineProperty(TP, prop, { get: d.get, set(v) { if (bool) this.toggleAttribute(attr, !!v); else this.setAttribute(attr, String(v)); }, enumerable: true, configurable: true });
    };
    enumAttr('shadowRootMode', 'shadowrootmode', ['open', 'closed'], '');
    setters('shadowRootMode', 'shadowrootmode', false);
    enumAttr('shadowRootSlotAssignment', 'shadowrootslotassignment', ['named', 'manual'], 'named');
    setters('shadowRootSlotAssignment', 'shadowrootslotassignment', false);
    for (const [prop, attr] of [['shadowRootDelegatesFocus', 'shadowrootdelegatesfocus'], ['shadowRootClonable', 'shadowrootclonable'], ['shadowRootSerializable', 'shadowrootserializable']]) {
      getter(TP, prop, function () { return this.hasAttribute(attr); });
      setters(prop, attr, true);
    }
    getter(TP, 'shadowRootCustomElementRegistry', function () { return this.getAttribute('shadowrootcustomelementregistry') || ''; });
    setters('shadowRootCustomElementRegistry', 'shadowrootcustomelementregistry', false);
  }

  // Document.parseHTMLUnsafe(html): a new document with declarative shadow roots.
  // ponytail: parsed into the body of an inert createHTMLDocument document (head content
  // lands in the body); a real Document object per parse would fix it.
  Object.defineProperty(W.Document, 'parseHTMLUnsafe', {
    value: function parseHTMLUnsafe(html) {
      const d = document.implementation.createHTMLDocument('');
      setHTMLUnsafe.call(d.body, String(html));
      return d;
    },
    writable: true,
    configurable: true,
  });

  // outerHTML: the node itself, serialized natively (logical tree, spec escaping).
  const outer = Object.getOwnPropertyDescriptor(EP, 'outerHTML');
  Object.defineProperty(EP, 'outerHTML', {
    get() { return N(900, this.__id, 1, ''); },
    set: outer && outer.set,
    enumerable: true,
    configurable: true,
  });
})();
