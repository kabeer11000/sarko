// Shadow DOM API surface over shadow/html.rs (ops 900-919): attachShadow with its init flags,
// ShadowRoot attributes, getHTML / setHTMLUnsafe (declarative shadow roots) and the HTML
// fragment serialization behind innerHTML/outerHTML. Evaluated after platform.js.
// https://dom.spec.whatwg.org/#dom-element-attachshadow
// https://html.spec.whatwg.org/multipage/dynamic-markup-insertion.html#dom-element-gethtml
(function () {
  const W = globalThis;
  const { N, D, wrap } = W.__sarko_webstd;
  const hooks = W.__sarko_webstd.hooks;
  const EP = W.Element.prototype, SRP = W.ShadowRoot.prototype;
  const CLOSED = 1, DELEGATES = 2, CLONABLE = 4, SERIALIZABLE = 8, MANUAL = 32, AVAIL = 64;
  const flags = (r) => N(903, r.__sarko_id);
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
    // DOM attach a shadow root: available to element internals when the host is custom or being constructed.
    const avail = this.__ce === 'custom' || this.__ce === 'pending' ? AVAIL : 0;
    const r = N(902, this.__sarko_id, f | avail);
    if (typeof r === 'string') throw new DOMException(what + ': This element does not support attachShadow.', r);
    return wrap(r);
  });
  getter(EP, 'shadowRoot', function () {
    const r = wrap(N(46, this.__sarko_id, 1));
    return r && !(flags(r) & CLOSED) ? r : null;
  });

  // delegatesFocus: what focus() on the host focuses instead. undefined: the host does not
  // delegate; null: nothing to do (focus is already inside, or nothing there can take it).
  const FOCUSABLE = 'a[href], area[href], button, input:not([type=hidden]), select, textarea, summary, iframe, [tabindex], [contenteditable]:not([contenteditable=false])';
  globalThis.__sarko_delegate = (host) => {
    const root = host.nodeType === 1 ? wrap(N(46, host.__sarko_id, 1)) : null;
    if (!root || !(flags(root) & DELEGATES)) return undefined;
    if (root.activeElement) return null;
    // Flat tree order: a slot stands for what is assigned to it.
    const find = (node) => {
      for (const c of node.localName === 'slot' && node.assignedNodes().length ? node.assignedNodes() : node.childNodes) {
        if (c.nodeType !== 1) continue;
        const inner = globalThis.__sarko_delegate(c);
        if (inner === undefined && c.matches(FOCUSABLE) && !c.matches(':disabled')) return c;
        const found = inner || find(c);
        if (found) return found;
      }
      return null;
    };
    return find(root);
  };

  getter(SRP, 'mode', function () { return flags(this) & CLOSED ? 'closed' : 'open'; });
  getter(SRP, 'delegatesFocus', function () { return !!(flags(this) & DELEGATES); });
  getter(SRP, 'clonable', function () { return !!(flags(this) & CLONABLE); });
  getter(SRP, 'serializable', function () { return !!(flags(this) & SERIALIZABLE); });
  getter(SRP, 'slotAssignment', function () { return flags(this) & MANUAL ? 'manual' : 'named'; });

  // getHTML(options): GetHTMLOptions { serializableShadowRoots = false, shadowRoots = [] }.
  function getHTML(options = undefined) {
    const o = dict(options, "Failed to execute 'getHTML'");
    const ser = !!o.serializableShadowRoots;
    let roots = [];
    if (o.shadowRoots !== undefined) {
      if (o.shadowRoots === null || typeof o.shadowRoots !== 'object' || typeof o.shadowRoots[Symbol.iterator] !== 'function') throw new TypeError("Failed to execute 'getHTML': The provided value cannot be converted to a sequence.");
      roots = Array.from(o.shadowRoots, (r) => {
        if (!(r instanceof W.ShadowRoot)) throw new TypeError("Failed to execute 'getHTML': Failed to convert value to 'ShadowRoot'.");
        return r.__sarko_id;
      });
    }
    return N(900, this.__sarko_id, ser ? 2 : 0, roots.join(','));
  }
  method(EP, 'getHTML', getHTML);
  method(SRP, 'getHTML', getHTML);

  // setHTMLUnsafe: innerHTML (same reactions and observers) with declarative shadow roots.
  // wpt-html: options.runScripts (whatwg/html#12495) leaves the parsed scripts runnable (op 1196).
  function setHTMLUnsafe(html, options) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'setHTMLUnsafe': 1 argument required, but only 0 present.");
    html = String(html);
    const run = options != null && !!options.runScripts;
    N(901, 1);
    N(1196, run ? 1 : 0);
    try { this.innerHTML = html; } finally { N(901, 0); N(1196, 0); }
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

  // Document.parseHTMLUnsafe(html): a whole document parsed natively (scripting disabled,
  // declarative shadow roots) into a new inert document.
  Object.defineProperty(W.Document, 'parseHTMLUnsafe', {
    value: function parseHTMLUnsafe(html) {
      return hooks.asDocument(hooks.inertDocument('', N(911, String(html), 0)), 'text/html');
    },
    writable: true,
    configurable: true,
  });

  Object.defineProperty(W, '__sarko_as_document', { set(f) { hooks.asDocument = f; }, configurable: true }); // webstd/selection.js sets and deletes it
  // https://html.spec.whatwg.org/multipage/dynamic-markup-insertion.html#dom-domparser-parsefromstring
  // ponytail: XML that is not well-formed gives what the parser could read, not <parsererror>.
  const PARSES = ['text/html', 'text/xml', 'application/xml', 'application/xhtml+xml', 'image/svg+xml'];
  W.DOMParser = class DOMParser {
    parseFromString(string, type) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'parseFromString' on 'DOMParser': 2 arguments required, but only " + arguments.length + ' present.');
      type = String(type);
      if (!PARSES.includes(type)) throw new TypeError("Failed to execute 'parseFromString' on 'DOMParser': The provided value '" + type + "' is not a valid enum value of type SupportedType.");
      return hooks.asDocument(hooks.inertDocument('', N(911, String(string), type === 'text/html' ? 1 : 2)), type, document.URL);
    }
  };

  // Event path across shadow boundaries (shadow/slots.rs): items, retargeted targets,
  // closed-tree flags; prelude.js dispatch runs it.
  D.path = (id, ev) => {
    const rt = ev && ev.relatedTarget;
    const rid = rt && typeof rt === 'object' && '__sarko_id' in rt ? rt.__sarko_id : -1;
    const v = N(906, id, ev && ev.composed ? 1 : 0, rid);
    const n = v[0];
    if (n === -2) return { ids: [], targets: [], flags: [], after: wrap(id), rels: null };
    if (v.length === n + 1) return v.slice(1);
    const obj = (x) => (x < 0 ? null : wrap(x));
    return {
      ids: v.slice(1, n + 1), targets: v.slice(n + 1, 2 * n + 1), flags: v.slice(2 * n + 1, 3 * n + 1), after: obj(v[3 * n + 1]),
      rels: rid >= 0 ? v.slice(3 * n + 2, 4 * n + 2).map(obj) : null, afterRel: obj(v[4 * n + 2]),
    };
  };
  // https://dom.spec.whatwg.org/#dom-event-composedpath (closed trees hidden from outside).
  method(W.Event.prototype, 'composedPath', function composedPath() {
    const path = this.__path, fl = this.__pflags;
    if (!path || !this.__dispatching) return [];
    if (!fl) return path.slice();
    const cur = this.currentTarget, out = [cur];
    let curIndex = 0, level = 0;
    for (let i = path.length - 1; i >= 0; i--) {
      if (fl[i] & 1) level++;
      if (path[i] === cur) { curIndex = i; break; }
      if (fl[i] & 2) level--;
    }
    let hidden = level, max = level;
    for (let i = curIndex - 1; i >= 0; i--) {
      if (fl[i] & 1) hidden++;
      if (hidden <= max) out.unshift(path[i]);
      if (fl[i] & 2) { hidden--; if (hidden < max) max = hidden; }
    }
    hidden = max = level;
    for (let i = curIndex + 1; i < path.length; i++) {
      if (fl[i] & 2) hidden++;
      if (hidden <= max) out.push(path[i]);
      if (fl[i] & 1) { hidden--; if (hidden < max) max = hidden; }
    }
    return out;
  });

  // Slots: assigned nodes (native distribution), the imperative API, slotchange.
  const SP = W.HTMLSlotElement && W.HTMLSlotElement.prototype;
  if (SP) {
    const slottable = (n) => n.nodeType === 1 || n.nodeType === 3;
    const inShadow = (n) => n.getRootNode() instanceof W.ShadowRoot;
    const flat = (slot, out) => {
      let list = N(907, slot.__sarko_id).map(wrap);
      if (!list.length) list = Array.from(slot.childNodes).filter(slottable);
      for (const n of list) {
        if (n instanceof W.HTMLSlotElement && inShadow(n)) flat(n, out);
        else out.push(n);
      }
      return out;
    };
    method(SP, 'assignedNodes', function assignedNodes(options) {
      const o = dict(options, "Failed to execute 'assignedNodes'");
      if (!o.flatten) return N(907, this.__sarko_id).map(wrap);
      return inShadow(this) ? flat(this, []) : [];
    });
    method(SP, 'assignedElements', function assignedElements(options) { return this.assignedNodes(options).filter((n) => n.nodeType === 1); });
    method(SP, 'assign', function assign(...nodes) {
      for (const n of nodes) if (!n || (n.nodeType !== 1 && n.nodeType !== 3)) throw new TypeError("Failed to execute 'assign' on 'HTMLSlotElement': parameter is not of type 'Element' or 'Text'.");
      N(908, this.__sarko_id, nodes.map((n) => n.__sarko_id).join(','));
    });
    getter(SP, 'name', function () { return this.getAttribute('name') || ''; });
    const nameDesc = Object.getOwnPropertyDescriptor(SP, 'name');
    Object.defineProperty(SP, 'name', { get: nameDesc.get, set(v) { this.setAttribute('name', String(v)); }, enumerable: true, configurable: true });
  }
  const assignedSlot = { get() { return wrap(N(909, this.__sarko_id, 1)); }, enumerable: true, configurable: true };
  Object.defineProperty(EP, 'assignedSlot', assignedSlot);
  if (W.Text) Object.defineProperty(W.Text.prototype, 'assignedSlot', assignedSlot);
  // Called by the engine after an op changed some slot's assigned nodes (shadow/slots.rs).
  Object.defineProperty(W, '__sarko_slotchange', {
    value: () => queueMicrotask(() => {
      for (const id of N(910)) { const s = wrap(id); if (s) s.dispatchEvent(new W.Event('slotchange', { bubbles: true })); }
    }),
    configurable: true,
  });

  // outerHTML: the node itself, serialized natively (logical tree, spec escaping).
  const outer = Object.getOwnPropertyDescriptor(EP, 'outerHTML');
  Object.defineProperty(EP, 'outerHTML', {
    get() { return N(900, this.__sarko_id, 1, ''); },
    set: outer && outer.set,
    enumerable: true,
    configurable: true,
  });
  // adoptedStyleSheets of shadow roots: a sheet's text is registered once (op 912) and each
  // root names it (op 913, shadow/html.rs) instead of holding its own <style> copy, which cost
  // ~2 ms and ~200 KB per root for a 100 KB sheet (tests/adopted-bench.html) and was a child
  // the root's innerHTML removed. document.adoptedStyleSheets keeps platform.js's <style>.
  // ponytail: assignment only, as before; ObservableArray push/splice when a site needs it.
  const CSS = W.CSSStyleSheet.prototype;
  const key = (sheet) => (sheet.__sarko_key ??= N(912, sheet._css));
  const adopt = (r) => N(913, r.__sarko_id, (r.__adopted || []).map(key).join(','));
  const sync = CSS._sync;
  CSS._sync = function () {
    this.__sarko_key = undefined;
    sync.call(this);
    for (const r of this.__sarko_roots || []) adopt(r);
  };
  Object.defineProperty(SRP, 'adoptedStyleSheets', {
    get() { return this.__adopted || []; },
    set(list) {
      for (const sheet of this.__adopted || []) sheet.__sarko_roots && sheet.__sarko_roots.delete(this);
      this.__adopted = Array.from(list || []);
      for (const sheet of this.__adopted) (sheet.__sarko_roots ??= new Set()).add(this);
      adopt(this);
    },
    enumerable: true,
    configurable: true,
  });
})();
