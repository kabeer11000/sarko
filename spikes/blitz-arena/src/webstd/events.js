// Event model and messaging for page JS (webstd stream, tasks/web-standards.md). Evaluated
// after src/prelude.js, before platform.js: EventTarget, DOMException, structuredClone,
// AbortController, MessageChannel/postMessage, BroadcastChannel, UI event interfaces.
(function () {
  // EventTarget, DOMException, structuredClone, AbortController, MessageChannel/postMessage,
  // MessageEvent: on the listener machinery of prelude.js (capture/once/passive/signal).
  const { addListener, removeListener, dispatchFlat, task } = globalThis.__sarko_dom;

  const codes = { IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5, NoModificationAllowedError: 7, NotFoundError: 8, NotSupportedError: 9,
    InvalidStateError: 11, SyntaxError: 12, InvalidModificationError: 13, NamespaceError: 14, InvalidAccessError: 15, TypeMismatchError: 17, SecurityError: 18, NetworkError: 19,
    AbortError: 20, URLMismatchError: 21, QuotaExceededError: 22, TimeoutError: 23, InvalidNodeTypeError: 24, DataCloneError: 25 };
  class DOMException extends Error {
    constructor(message, name) {
      super(message === undefined ? '' : String(message));
      Object.defineProperty(this, 'name', { value: name === undefined ? 'Error' : String(name), configurable: true, writable: true });
    }
    get code() { return codes[this.name] || 0; }
  }
  for (const [k, v] of Object.entries(codes)) {
    const c = k.replace(/Error$/, '').replace(/([a-z])([A-Z])/g, '$1_$2').toUpperCase() + '_ERR';
    DOMException[c] = DOMException.prototype[c] = v;
  }
  DOMException.DOMSTRING_SIZE_ERR = 2; DOMException.INUSE_ATTRIBUTE_ERR = 10; DOMException.VALIDATION_ERR = 16;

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

  // Structured clone (HTML): primitives, wrappers, Date, RegExp, ArrayBuffer and views, Map,
  // Set, Error, Blob/File, plain objects and arrays, with cycles. Functions, symbols and DOM
  // nodes throw DataCloneError.
  function structuredClone(value, opts) {
    const transfer = new Set((opts && opts.transfer) || []);
    const seen = new Map();
    const fail = (what) => { throw new DOMException(what + ' could not be cloned.', 'DataCloneError'); };
    function cl(v) {
      const t = typeof v;
      if (v === null || (t !== 'object' && t !== 'function' && t !== 'symbol')) return v;
      if (t === 'function') fail(String(v).slice(0, 40));
      if (t === 'symbol') fail(String(v));
      if (seen.has(v)) return seen.get(v);
      const tag = Object.prototype.toString.call(v).slice(8, -1);
      let out;
      const keep = (o) => { seen.set(v, o); return o; };
      switch (tag) {
        case 'Boolean': case 'Number': case 'String': case 'BigInt': return keep(Object(v.valueOf()));
        case 'Date': return keep(new Date(v.getTime()));
        case 'RegExp': return keep(new RegExp(v.source, v.flags));
        // A transferred buffer moves: the sender's is detached (read a view's bounds first).
        case 'ArrayBuffer': return keep(transfer.has(v) ? v.transfer() : v.slice(0));
        case 'DataView': { const o = v.byteOffset, n = v.byteLength; return keep(new DataView(cl(v.buffer), o, n)); }
        case 'Map': out = keep(new Map()); for (const [a, b] of v) out.set(cl(a), cl(b)); return out;
        case 'Set': out = keep(new Set()); for (const a of v) out.add(cl(a)); return out;
        case 'Error': {
          const C = { EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError }[v.name] || Error;
          out = keep(new C(v.message));
          if (v.stack !== undefined) out.stack = String(v.stack);
          if ('cause' in v) out.cause = cl(v.cause);
          return out;
        }
        case 'Array': out = keep(new Array(v.length)); break;
        case 'Object': out = keep({}); break;
        default:
          if (ArrayBuffer.isView(v)) { const o = v.byteOffset, n = v.length; return keep(new v.constructor(cl(v.buffer), o, n)); }
          if (v instanceof DOMException) return keep(new DOMException(v.message, v.name));
          if (globalThis.Blob && v instanceof globalThis.Blob) return keep(v);
          if (v.__sarko_id !== undefined || tag === 'Promise' || tag === 'WeakMap' || tag === 'WeakSet') fail(tag);
          out = keep({});
      }
      for (const k of Object.keys(v)) out[k] = cl(v[k]);
      return out;
    }
    if (arguments.length === 0) throw new TypeError("Failed to execute 'structuredClone': 1 argument required, but only 0 present.");
    const out = cl(value);
    // Transferred buffers the value does not reach are detached too.
    for (const b of transfer) if (b instanceof ArrayBuffer && !seen.has(b)) b.transfer();
    return out;
  }

  class AbortSignal extends EventTarget {
    constructor() { super(); Object.defineProperty(this, '__a', { value: { aborted: false, reason: undefined }, writable: true }); this.onabort = null; }
    get aborted() { return this.__a.aborted; }
    get reason() { return this.__a.reason; }
    throwIfAborted() { if (this.aborted) throw this.reason; }
    _abort(reason) {
      if (this.__a.aborted) return;
      this.__a = { aborted: true, reason: reason === undefined ? new DOMException('signal is aborted without reason', 'AbortError') : reason };
      fire(this, 'abort');
    }
    static abort(reason) { const s = new AbortSignal(); s._abort(reason); return s; }
    static timeout(ms) { const s = new AbortSignal(); setTimeout(() => s._abort(new DOMException('signal timed out', 'TimeoutError')), ms); return s; }
    static any(list) {
      const s = new AbortSignal();
      for (const x of list) if (x.aborted) { s._abort(x.reason); return s; }
      for (const x of list) x.addEventListener('abort', () => s._abort(x.reason), { once: true });
      return s;
    }
  }
  class AbortController {
    constructor() { Object.defineProperty(this, 'signal', { value: new AbortSignal(), enumerable: true }); }
    abort(reason) { this.signal._abort(reason); }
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

  // Ports deliver each message as its own task; a port starts on start() or when onmessage
  // is set (HTML), messages before that wait in its queue.
  class MessagePort extends EventTarget {
    constructor() {
      super();
      Object.defineProperty(this, '__p', { value: { other: null, queue: [], started: false, closed: false, onmessage: null } });
      this.onmessageerror = null;
    }
    get onmessage() { return this.__p.onmessage; }
    set onmessage(f) { this.__p.onmessage = f; this.start(); }
    postMessage(data, transfer) {
      const p = this.__p, o = p.other;
      const ports = Array.isArray(transfer) ? transfer : (transfer && transfer.transfer) || [];
      // An end whose peer lives in another realm (frames.js): the engine carries the message.
      if (p.send) { if (!p.closed) p.send(data, ports); return; }
      if (p.closed || !o) return;
      const ev = new MessageEvent('message', { data: structuredClone(data, { transfer: ports.filter((x) => !(x instanceof MessagePort)) }), ports: ports.filter((x) => x instanceof MessagePort) });
      o._enqueue(ev);
    }
    _enqueue(ev) {
      this.__p.queue.push(ev);
      if (this.__p.started) this._pump();
    }
    _pump() {
      const p = this.__p;
      if (p.scheduled) return;
      p.scheduled = true;
      task(() => {
        p.scheduled = false;
        const ev = p.queue.shift();
        if (!ev || p.closed) return;
        ev.isTrusted = true;
        this.dispatchEvent(ev);
        if (p.queue.length) this._pump();
      });
    }
    start() { const p = this.__p; if (p.started) return; p.started = true; if (p.queue.length) this._pump(); }
    close() { this.__p.closed = true; this.__p.queue.length = 0; }
  }
  class MessageChannel {
    constructor() {
      const a = new MessagePort(), b = new MessagePort();
      a.__p.other = b; b.__p.other = a;
      Object.defineProperty(this, 'port1', { value: a, enumerable: true });
      Object.defineProperty(this, 'port2', { value: b, enumerable: true });
    }
  }
  function postMessage(data, opts, transfer) {
    if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.");
    const target = String(typeof opts === 'string' ? opts : (opts && opts.targetOrigin !== undefined ? opts.targetOrigin : '/'));
    if (target !== '*' && target !== '/') {
      // Any URL names its origin ("https://site.example/path" matches site.example).
      let origin;
      try { origin = new URL(target).origin; } catch (e) { throw new DOMException("Invalid target origin '" + target + "' in a call to 'postMessage'.", 'SyntaxError'); }
      if (origin !== location.origin) return;
    }
    const list = Array.isArray(transfer) ? transfer : (opts && opts.transfer) || [];
    const ev = new MessageEvent('message', { data: structuredClone(data, { transfer: list }), origin: location.origin, source: globalThis, ports: list.filter((x) => x instanceof MessagePort) });
    ev.isTrusted = true;
    task(() => globalThis.dispatchEvent(ev));
  }
  // BroadcastChannel within this page (cross-tab delivery would need the engine).
  const channels = new Map();
  class BroadcastChannel extends EventTarget {
    constructor(name) { super(); this.name = String(name); this.onmessage = null; this.__closed = false; (channels.get(this.name) || channels.set(this.name, new Set()).get(this.name)).add(this); }
    postMessage(data) {
      if (this.__closed) throw new DOMException('BroadcastChannel is closed.', 'InvalidStateError');
      for (const c of channels.get(this.name)) if (c !== this) { const d = structuredClone(data); task(() => { if (!c.__closed) { const e = new MessageEvent('message', { data: d, origin: location.origin }); e.isTrusted = true; c.dispatchEvent(e); } }); }
    }
    close() { this.__closed = true; channels.get(this.name).delete(this); }
  }
  // Open channels keep a page out of the back/forward cache (bfcache.rs via prelude.js).
  Object.defineProperty(globalThis, '__sarko_bc_open', { value: () => { for (const s of channels.values()) if (s.size) return true; return false; } });

  Object.assign(globalThis, { DOMException, EventTarget, structuredClone, AbortSignal, AbortController, MessageEvent, MessagePort, MessageChannel, postMessage, BroadcastChannel });
})();

(function () {
  // UI event interfaces, legacy init*Event and document.createEvent.
  const E = globalThis.Event.prototype;
  E.initEvent = function (type, bubbles, cancelable) { if (this.__dispatching) return; this.__uninit = false; this.type = String(type); this.bubbles = !!bubbles; this.cancelable = !!cancelable; this.defaultPrevented = false; this.__stop = this.__stopNow = false; };
  globalThis.CustomEvent.prototype.initCustomEvent = function (type, bubbles, cancelable, detail) { this.initEvent(type, bubbles, cancelable); this.detail = detail === undefined ? null : detail; };
  // UI event interfaces with their init-dictionary defaults (UI Events, HTML).
  const mods = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
  const mouse = Object.assign({ screenX: 0, screenY: 0, clientX: 0, clientY: 0, button: 0, buttons: 0, relatedTarget: null, movementX: 0, movementY: 0 }, mods);
  const kinds = [
    ['UIEvent', 'Event', { view: null, detail: 0, which: 0 }],
    ['MouseEvent', 'UIEvent', mouse],
    ['PointerEvent', 'MouseEvent', { pointerId: 0, width: 1, height: 1, pressure: 0, tangentialPressure: 0, tiltX: 0, tiltY: 0, twist: 0, pointerType: '', isPrimary: false }],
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
  ];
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
  Object.defineProperty(globalThis.InputEvent.prototype, 'getTargetRanges', {
    value: function getTargetRanges() { return (ranges.get(this) || []).slice(); },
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
  Object.defineProperties(ME, {
    pageX: { get() { return this.clientX + (window.scrollX || 0); }, configurable: true },
    pageY: { get() { return this.clientY + (window.scrollY || 0); }, configurable: true },
    x: { get() { return this.clientX; }, configurable: true },
    y: { get() { return this.clientY; }, configurable: true },
    offsetX: { get() { const r = this.target && this.target.getBoundingClientRect ? this.target.getBoundingClientRect() : null; return r ? this.clientX - r.left : this.clientX; }, configurable: true },
    offsetY: { get() { const r = this.target && this.target.getBoundingClientRect ? this.target.getBoundingClientRect() : null; return r ? this.clientY - r.top : this.clientY; }, configurable: true },
  });
  ME.initMouseEvent = function (type, bubbles, cancelable, view, detail, sx, sy, cx, cy, ctrl, alt, shift, meta, button, related) {
    this.initEvent(type, bubbles, cancelable);
    Object.assign(this[EVF], { view, detail: detail | 0, screenX: sx | 0, screenY: sy | 0, clientX: cx | 0, clientY: cy | 0, ctrlKey: !!ctrl, altKey: !!alt, shiftKey: !!shift, metaKey: !!meta, button: button | 0, relatedTarget: related || null });
  };
  KE.initKeyboardEvent = function (type, bubbles, cancelable, view, key, location, ctrl, alt, shift, meta) {
    this.initEvent(type, bubbles, cancelable);
    Object.assign(this[EVF], { view, key: key || '', location: location | 0, ctrlKey: !!ctrl, altKey: !!alt, shiftKey: !!shift, metaKey: !!meta });
  };
  globalThis.UIEvent.prototype.initUIEvent = function (type, bubbles, cancelable, view, detail) { this.initEvent(type, bubbles, cancelable); this[EVF].view = view; this[EVF].detail = detail | 0; };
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
