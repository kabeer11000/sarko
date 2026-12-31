// Event model and messaging for page JS (webstd stream, tasks/web-standards.md). Evaluated
// after src/prelude.js, before platform.js: EventTarget, DOMException, AbortController,
// MessageEvent, UI event interfaces. Messaging itself (ports, BroadcastChannel, structuredClone,
// workers) is webstd/messaging.js, shared with workers.
(function () {
  // EventTarget, DOMException, AbortController, MessageEvent: on the listener machinery of prelude.js (capture/once/passive/signal).
  const { addListener, removeListener, dispatchFlat, task } = globalThis.__sarko_dom;

  const codes = { IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5, NoModificationAllowedError: 7, NotFoundError: 8, NotSupportedError: 9,
    InvalidStateError: 11, SyntaxError: 12, InvalidModificationError: 13, NamespaceError: 14, InvalidAccessError: 15, TypeMismatchError: 17, SecurityError: 18, NetworkError: 19,
    AbortError: 20, URLMismatchError: 21, QuotaExceededError: 22, TimeoutError: 23, InvalidNodeTypeError: 24, DataCloneError: 25 };
  // A function, not `class extends Error`: the prototype chain ends at Error.prototype, but the
  // interface object's is Function.prototype (WebIDL).
  const data = new WeakMap();
  function DOMException(message = '', name = 'Error') {
    if (!new.target) throw new TypeError("Failed to construct 'DOMException': please use the 'new' operator.");
    const e = Reflect.construct(Error, [], new.target); // an Error, for its stack
    data.set(e, [String(name), String(message)]);
    return e;
  }
  const of = (e) => { const d = data.get(e); if (!d) throw new TypeError('Illegal invocation'); return d; };
  Object.defineProperty(DOMException, 'prototype', {
    value: Object.create(Error.prototype, {
      constructor: { value: DOMException, writable: true, configurable: true },
      name: { get() { return of(this)[0]; }, enumerable: true, configurable: true },
      message: { get() { return of(this)[1]; }, enumerable: true, configurable: true },
      code: { get() { return codes[of(this)[0]] || 0; }, enumerable: true, configurable: true },
      [Symbol.toStringTag]: { value: 'DOMException', configurable: true },
    }),
    writable: false,
  });
  const constants = { DOMSTRING_SIZE_ERR: 2, INUSE_ATTRIBUTE_ERR: 10, VALIDATION_ERR: 16 };
  for (const [k, v] of Object.entries(codes)) constants[k.replace(/Error$/, '').replace(/([a-z])([A-Z])/g, '$1_$2').toUpperCase() + '_ERR'] = v;
  for (const [k, v] of Object.entries(constants)) DOMException[k] = DOMException.prototype[k] = v;

  // WebIDL QuotaExceededError: a DOMException with the limit that was hit.
  class QuotaExceededError extends DOMException {
    #quota; #requested;
    constructor(message = '', options = {}) {
      super(message, 'QuotaExceededError');
      const num = (k) => {
        if (options?.[k] === undefined) return null;
        const v = Number(options[k]);
        if (!Number.isFinite(v)) throw new TypeError("Failed to construct 'QuotaExceededError': " + k + ' is not finite.');
        if (v < 0) throw new RangeError("Failed to construct 'QuotaExceededError': " + k + ' is negative.');
        return v;
      };
      this.#quota = num('quota');
      this.#requested = num('requested');
      if (this.#quota !== null && this.#requested !== null && this.#requested < this.#quota) throw new RangeError("Failed to construct 'QuotaExceededError': requested is less than quota.");
    }
    get quota() { return this.#quota; }
    get requested() { return this.#requested; }
  }
  globalThis.QuotaExceededError = QuotaExceededError;

  class EventTarget {
    addEventListener(t, f, o) { addListener(this, String(t), f, o); }
    removeEventListener(t, f, o) { removeListener(this, String(t), f, o); }
    dispatchEvent(ev) {
      if (!(ev instanceof globalThis.Event)) throw new TypeError("Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.");
      return dispatchFlat(this, this, ev);
    }
  }
  const fire = (target, type, props) => {
    const ev = new globalThis.Event(type);
    if (props) Object.assign(ev, props);
    ev.isTrusted = true;
    return target.dispatchEvent(ev);
  };

  const MADE = Symbol();
  class AbortSignal extends EventTarget {
    constructor(...a) { if (a[0] !== MADE) throw new TypeError('Illegal constructor'); super(); Object.defineProperty(this, '__a', { value: { aborted: false, reason: undefined }, writable: true }); }
    get aborted() { return this.__a.aborted; }
    get reason() { return this.__a.reason; }
    throwIfAborted() { if (this.aborted) throw this.reason; }
    _abort(reason) {
      if (this.__a.aborted) return;
      this.__a = { aborted: true, reason: reason === undefined ? new DOMException('signal is aborted without reason', 'AbortError') : reason };
      fire(this, 'abort');
    }
    static abort(...a) { const s = new AbortSignal(MADE); s._abort(a[0]); return s; }
    static timeout(ms) { const s = new AbortSignal(MADE); setTimeout(() => s._abort(new DOMException('signal timed out', 'TimeoutError')), ms); return s; }
    static any(list) {
      const s = new AbortSignal(MADE);
      for (const x of list) if (x.aborted) { s._abort(x.reason); return s; }
      for (const x of list) x.addEventListener('abort', () => s._abort(x.reason), { once: true });
      return s;
    }
  }
  globalThis.__sarko_handlers(AbortSignal.prototype, ['abort']);
  class AbortController {
    #signal = new AbortSignal(MADE);
    get signal() { return this.#signal; }
    abort(...a) { this.#signal._abort(a[0]); }
  }

  class MessageEvent extends globalThis.Event {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      this.data = init.data === undefined ? null : init.data;
      this.origin = init.origin === undefined ? '' : String(init.origin);
      this.lastEventId = init.lastEventId === undefined ? '' : String(init.lastEventId);
      this.source = init.source === undefined ? null : init.source;
      this.ports = Object.freeze(Array.from(init.ports || []));
    }
  }

  Object.assign(globalThis, { DOMException, EventTarget, AbortSignal, AbortController, MessageEvent });
  // For webstd/messaging.js; web.js takes it.
  Object.defineProperty(globalThis, '__sarko_msgenv', { value: { task, dispatchFlat, handlers: globalThis.__sarko_handlers }, configurable: true });
})();

(function () {
  const { N, OP } = globalThis.__sarko_dom; // MouseEvent.pageX: the engine's scroll offset
  // UI event interfaces, legacy init*Event and document.createEvent.
  const E = globalThis.Event.prototype;
  E.initEvent = function (type, bubbles, cancelable) { if (this.__dispatching) return; this.__uninit = false; this.type = String(type); this.bubbles = !!bubbles; this.cancelable = !!cancelable; this.defaultPrevented = false; this.__stop = this.__stopNow = false; };
  globalThis.CustomEvent.prototype.initCustomEvent = function (type, bubbles, cancelable, detail) { if (this.__dispatching) return; this.initEvent(type, bubbles, cancelable); this.detail = detail === undefined ? null : detail; };
  // UI event interfaces with their init-dictionary defaults (UI Events, HTML).
  const mods = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
  const mouse = Object.assign({ screenX: 0, screenY: 0, clientX: 0, clientY: 0, button: 0, buttons: 0, relatedTarget: null, movementX: 0, movementY: 0 }, mods);
  const kinds = [
    ['UIEvent', 'Event', { view: null, detail: 0, which: 0 }],
    ['MouseEvent', 'UIEvent', mouse],
    ['PointerEvent', 'MouseEvent', { pointerId: 0, width: 1, height: 1, pressure: 0, tangentialPressure: 0, tiltX: 0, tiltY: 0, twist: 0, altitudeAngle: Math.PI / 2, azimuthAngle: 0, pointerType: '', isPrimary: false }],
    ['WheelEvent', 'MouseEvent', { deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0 }],
    ['DragEvent', 'MouseEvent', { dataTransfer: null }],
    ['KeyboardEvent', 'UIEvent', Object.assign({ key: '', code: '', location: 0, repeat: false, isComposing: false, charCode: 0, keyCode: 0 }, mods)],
    ['FocusEvent', 'UIEvent', { relatedTarget: null }],
    ['InputEvent', 'UIEvent', { data: null, inputType: '', isComposing: false, dataTransfer: null }],
    ['CompositionEvent', 'UIEvent', { data: '' }],
    ['TextEvent', 'UIEvent', { data: '' }],
    ['TouchEvent', 'UIEvent', Object.assign({ touches: [], targetTouches: [], changedTouches: [] }, mods)],
    ['ErrorEvent', 'Event', { message: '', filename: '', lineno: 0, colno: 0, error: undefined }],
    ['PopStateEvent', 'Event', { state: null }],
    ['HashChangeEvent', 'Event', { oldURL: '', newURL: '' }],
    ['PageTransitionEvent', 'Event', { persisted: false }],
    ['ProgressEvent', 'Event', { lengthComputable: false, loaded: 0, total: 0 }],
    ['AnimationEvent', 'Event', { animationName: '', elapsedTime: 0, pseudoElement: '' }],
    ['TransitionEvent', 'Event', { propertyName: '', elapsedTime: 0, pseudoElement: '' }],
    ['StorageEvent', 'Event', { key: null, oldValue: null, newValue: null, url: '', storageArea: null }],
    ['ClipboardEvent', 'Event', { clipboardData: null }],
    ['PromiseRejectionEvent', 'Event', { promise: null, reason: undefined }],
    ['SubmitEvent', 'Event', { submitter: null }],
    ['FormDataEvent', 'Event', { formData: null }],
    ['BeforeUnloadEvent', 'Event', {}],
    ['SecurityPolicyViolationEvent', 'Event', { documentURI: '', referrer: '', blockedURI: '', violatedDirective: '', effectiveDirective: '', originalPolicy: '', sourceFile: '', sample: '', disposition: 'enforce', statusCode: 0, lineNumber: 0, columnNumber: 0 }],
  ];
  // https://w3c.github.io/pointerevents/#converting-between-tiltx-tilty-and-altitudeangle-azimuthangle
  // A dictionary giving only one of the two forms gets the other computed from it.
  const orient = (f, init) => {
    const tilt = init.tiltX !== undefined || init.tiltY !== undefined, angle = init.altitudeAngle !== undefined || init.azimuthAngle !== undefined;
    const rad = Math.PI / 180;
    if (tilt && !angle) {
      const x = f.tiltX, y = f.tiltY, flat = Math.abs(x) === 90 || Math.abs(y) === 90;
      const a = x === 0 ? (y > 0 ? Math.PI / 2 : y < 0 ? 3 * Math.PI / 2 : 0) : y === 0 ? (x < 0 ? Math.PI : 0) : flat ? 0 : Math.atan2(Math.tan(y * rad), Math.tan(x * rad));
      f.azimuthAngle = a < 0 ? a + 2 * Math.PI : a;
      f.altitudeAngle = flat ? 0 : x === 0 ? Math.PI / 2 - Math.abs(y * rad) : y === 0 ? Math.PI / 2 - Math.abs(x * rad) : Math.atan(1 / Math.hypot(Math.tan(x * rad), Math.tan(y * rad)));
    } else if (angle && !tilt) {
      const az = f.azimuthAngle, alt = f.altitudeAngle;
      let x, y;
      if (alt === 0) {
        // Lying flat: the tilt is 90 degrees towards the side or quadrant it points to.
        const c = Math.cos(az), s = Math.sin(az);
        x = Math.abs(c) < 1e-9 ? 0 : Math.sign(c) * 90;
        y = Math.abs(s) < 1e-9 ? 0 : Math.sign(s) * 90;
      } else {
        x = Math.atan(Math.cos(az) / Math.tan(alt)) / rad;
        y = Math.atan(Math.sin(az) / Math.tan(alt)) / rad;
      }
      f.tiltX = Math.round(x) || 0;
      f.tiltY = Math.round(y) || 0;
    }
  };
  // https://w3c.github.io/input-events/#dom-inputevent-gettargetranges
  const ranges = new WeakMap();
  // EventModifierInit's modifier* members (UI Events): states getModifierState() reports
  // besides the four key flags.
  const MODS = ['AltGraph', 'CapsLock', 'Fn', 'FnLock', 'Hyper', 'NumLock', 'ScrollLock', 'Super', 'Symbol', 'SymbolLock'];
  const extraMods = new WeakMap();
  // IDL attributes are readonly accessors on each prototype; the values live in one hidden record
  // per event, which the engine's own writers (retargeting, init*Event) reach through the symbol.
  const EVF = Symbol.for('sarko.ev');
  for (const [name, base, defs] of kinds) {
    const B = globalThis[base];
    const C = { [name]: class extends B {
      constructor(type, init) {
        super(type, init);
        if (!this[EVF]) Object.defineProperty(this, EVF, { value: {} });
        const f = this[EVF];
        for (const k in defs) f[k] = init && init[k] !== undefined ? init[k] : defs[k];
        if (name === 'PointerEvent' && init) orient(f, init);
        if (name === 'InputEvent') ranges.set(this, init && init.targetRanges ? Array.from(init.targetRanges) : []);
        if (init && (name === 'MouseEvent' || name === 'KeyboardEvent' || name === 'TouchEvent')) {
          const m = MODS.filter((k) => init['modifier' + k]);
          if (m.length) extraMods.set(this, m);
        }
      }
    } }[name];
    // An accessor in a literal, so the getter is named "get <attribute>" as WebIDL asks.
    for (const k in defs) Object.defineProperty(C.prototype, k, Object.getOwnPropertyDescriptor({ get [k]() { return this[EVF][k]; } }, k));
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    globalThis[name] = C;
  }
  // A range is hidden from listeners outside the shadow tree it points into.
  const sees = (from, node) => { const root = node.getRootNode(); for (let n = from; n;) { const r = n.getRootNode(); if (r === root) return true; n = r.host; } return false; };
  Object.defineProperty(globalThis.InputEvent.prototype, 'getTargetRanges', {
    value: function getTargetRanges() {
      const list = ranges.get(this) || [], at = this.currentTarget;
      if (!at) return list.slice();
      const from = at.nodeType ? at : document;
      return list.filter((r) => sees(from, r.startContainer) && sees(from, r.endContainer));
    },
    writable: true, enumerable: true, configurable: true,
  });
  // HTML: BeforeUnloadEvent.returnValue is a DOMString ("" by default) shadowing the boolean
  // Event.returnValue; a non-empty value asks for the unload prompt, like preventDefault().
  const buRV = new WeakMap();
  Object.defineProperty(globalThis.BeforeUnloadEvent.prototype, 'returnValue', {
    get() { return buRV.has(this) ? buRV.get(this) : ''; },
    set(v) { buRV.set(this, String(v)); },
    configurable: true, enumerable: true,
  });
  const ME = globalThis.MouseEvent.prototype, KE = globalThis.KeyboardEvent.prototype;
  for (const P of [ME, KE, globalThis.TouchEvent.prototype]) P.getModifierState = function (k) { if (!this || !this[EVF]) throw new TypeError('Illegal invocation'); k = String(k); return !!({ Control: this.ctrlKey, Shift: this.shiftKey, Alt: this.altKey, Meta: this.metaKey })[k] || (extraMods.get(this) || []).includes(k); };
  // Chromium's legacy attributes. Pages (jQuery's event.which, Closure's wheel handler) read them.
  const legacyGet = (P, map) => { for (const k in map) Object.defineProperty(P, k, { get: map[k], enumerable: true, configurable: true }); };
  const HOVER = /^mouse(move|over|out|enter|leave)$/;
  legacyGet(KE, { which() { const f = this[EVF]; return f.which || (this.type === 'keypress' && f.charCode) || f.keyCode; } });
  legacyGet(ME, {
    which() {
      const f = this[EVF], b = f.buttons;
      return f.which || (this.isTrusted && HOVER.test(this.type) ? (b & 1 ? 1 : b & 4 ? 2 : b & 2 ? 3 : 0) : f.button + 1);
    },
    layerX() { return this.pageX; }, // ponytail: relative to the page, not to the nearest positioned box
    layerY() { return this.pageY; },
    fromElement() { return /(over|enter)$/.test(this.type) ? this.relatedTarget : this.target; },
    toElement() { return /(over|enter)$/.test(this.type) ? this.target : this.relatedTarget; },
  });
  // 120 per 100 px turned, the other way round; a script's event has its deltas unchanged.
  const wheelDelta = (e, d) => (e.isTrusted ? Math.round(d * (e.deltaMode ? -40 : -1.2)) || 0 : d);
  legacyGet(globalThis.WheelEvent.prototype, {
    wheelDeltaX() { return wheelDelta(this, this.deltaX); },
    wheelDeltaY() { return wheelDelta(this, this.deltaY); },
    wheelDelta() { return this.wheelDeltaY || this.wheelDeltaX; },
  });
  Object.defineProperties(ME, {
    pageX: { get() { return this.clientX + N(OP.viewport, 3); }, configurable: true },
    pageY: { get() { return this.clientY + N(OP.viewport, 2); }, configurable: true },
    x: { get() { return this.clientX; }, configurable: true },
    y: { get() { return this.clientY; }, configurable: true },
    offsetX: { get() { const r = this.target && this.target.getBoundingClientRect ? this.target.getBoundingClientRect() : null; return r ? this.clientX - r.left : this.clientX; }, configurable: true },
    offsetY: { get() { const r = this.target && this.target.getBoundingClientRect ? this.target.getBoundingClientRect() : null; return r ? this.clientY - r.top : this.clientY; }, configurable: true },
  });
  ME.initMouseEvent = function (type, bubbles, cancelable, view, detail, sx, sy, cx, cy, ctrl, alt, shift, meta, button, related) {
    if (this.__dispatching) return;
    this.initEvent(type, bubbles, cancelable);
    Object.assign(this[EVF], { view, detail: detail | 0, screenX: sx | 0, screenY: sy | 0, clientX: cx | 0, clientY: cy | 0, ctrlKey: !!ctrl, altKey: !!alt, shiftKey: !!shift, metaKey: !!meta, button: button | 0, relatedTarget: related || null });
  };
  KE.initKeyboardEvent = function (type, bubbles, cancelable, view, key, location, ctrl, alt, shift, meta) {
    if (this.__dispatching) return;
    this.initEvent(type, bubbles, cancelable);
    Object.assign(this[EVF], { view, key: key || '', location: location | 0, ctrlKey: !!ctrl, altKey: !!alt, shiftKey: !!shift, metaKey: !!meta });
  };
  globalThis.UIEvent.prototype.initUIEvent = function (type, bubbles, cancelable, view, detail) { if (this.__dispatching) return; this.initEvent(type, bubbles, cancelable); this[EVF].view = view; this[EVF].detail = detail | 0; };
  for (const P of [globalThis.CompositionEvent.prototype, globalThis.TextEvent.prototype]) {
    const name = P === globalThis.TextEvent.prototype ? 'initTextEvent' : 'initCompositionEvent';
    Object.defineProperty(P, name, { writable: true, enumerable: true, configurable: true, value: { [name](type, bubbles, cancelable, view, data) {
      if (!arguments.length) throw new TypeError("Failed to execute '" + name + "': 1 argument required, but only 0 present.");
      this.initEvent(type, bubbles, cancelable); this[EVF].view = view === undefined ? null : view; this[EVF].data = String(data);
    } }[name] });
  }
  // https://w3c.github.io/uievents/#idl-keyboardevent constants, on the interface and its prototype.
  ['DOM_KEY_LOCATION_STANDARD', 'DOM_KEY_LOCATION_LEFT', 'DOM_KEY_LOCATION_RIGHT', 'DOM_KEY_LOCATION_NUMPAD'].forEach((k, i) => {
    for (const o of [globalThis.KeyboardEvent, KE]) Object.defineProperty(o, k, { value: i, enumerable: true });
  });
  // document.createEvent(interface): legacy names map onto the constructors (DOM 4.5).
  const legacy = { event: 'Event', events: 'Event', htmlevents: 'Event', svgevents: 'Event', customevent: 'CustomEvent', uievent: 'UIEvent', uievents: 'UIEvent', mouseevent: 'MouseEvent', mouseevents: 'MouseEvent',
    keyboardevent: 'KeyboardEvent', focusevent: 'FocusEvent', compositionevent: 'CompositionEvent', dragevent: 'DragEvent', errorevent: 'ErrorEvent', hashchangeevent: 'HashChangeEvent',
    messageevent: 'MessageEvent', storageevent: 'StorageEvent', textevent: 'TextEvent', touchevent: 'TouchEvent', beforeunloadevent: 'BeforeUnloadEvent' };
  document.createEvent = (t) => {
    const C = globalThis[legacy[String(t).toLowerCase()]];
    if (!C) throw new DOMException("The provided event type ('" + t + "') is invalid.", 'NotSupportedError');
    const ev = new C('');
    ev.__uninit = true;
    return ev;
  };
})();

// Handles for webstd/dom.js (evaluated after platform.js, which deletes __sarko_dom).
globalThis.__sarko_webstd = Object.assign({}, globalThis.__sarko_dom);
