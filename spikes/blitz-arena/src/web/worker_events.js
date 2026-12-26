// The event model of a worker global scope (DOM 2, HTML 10.2): EventTarget, Event,
// CustomEvent, MessageEvent, ErrorEvent, AbortController/AbortSignal, DOMException, and the
// global's prototype chain DedicatedWorkerGlobalScope (or SharedWorkerGlobalScope, when
// web/worker.rs set __sarko_shared) -> WorkerGlobalScope -> EventTarget.
// Evaluated in each worker context before web/worker.js, which takes the UA-side helper
// (__sarko_wev: trust or fire an event, define on<event> attributes, route listener errors)
// and deletes it.
// Plain JS on purpose: no natives, a worker has no tree (no capture/bubble path beyond the
// target).
(function (g) {
  'use strict';
  const need = (got, n, what) => { if (got < n) throw new TypeError("Failed to execute '" + what + "': " + n + ' argument' + (n > 1 ? 's' : '') + ' required, but only ' + got + ' present.'); };
  const illegal = function () { throw new TypeError('Illegal constructor'); };
  const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const expose = (name, C) => Object.defineProperty(g, name, { value: C, writable: true, configurable: true });

  if (typeof g.DOMException !== 'function') {
    const codes = { IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5, NoModificationAllowedError: 7, NotFoundError: 8, NotSupportedError: 9,
      InvalidStateError: 11, SyntaxError: 12, InvalidModificationError: 13, NamespaceError: 14, InvalidAccessError: 15, TypeMismatchError: 17, SecurityError: 18, NetworkError: 19,
      AbortError: 20, URLMismatchError: 21, QuotaExceededError: 22, TimeoutError: 23, InvalidNodeTypeError: 24, DataCloneError: 25 };
    class DOMException extends Error {
      constructor(message, name) { super(message === undefined ? '' : String(message)); Object.defineProperty(this, 'name', { value: name === undefined ? 'Error' : String(name), configurable: true, writable: true }); }
      get code() { return codes[this.name] || 0; }
    }
    tag(DOMException, 'DOMException');
    expose('DOMException', DOMException);
  }

  const trusted = new WeakSet();
  const state = new WeakMap(); // event -> { stop, stopNow, passive, dispatching }
  class Event {
    constructor(type, init) {
      need(arguments.length, 1, 'Event constructor');
      const i = init || {};
      this.type = String(type); this.bubbles = !!i.bubbles; this.cancelable = !!i.cancelable; this.composed = !!i.composed;
      this.defaultPrevented = false; this.target = null; this.currentTarget = null; this.eventPhase = 0;
      this.timeStamp = g.performance ? g.performance.now() : 0;
      state.set(this, { stop: false, stopNow: false, passive: false });
    }
    get isTrusted() { return trusted.has(this); }
    get srcElement() { return this.target; }
    get returnValue() { return !this.defaultPrevented; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get cancelBubble() { return state.get(this).stop; }
    set cancelBubble(v) { if (v) state.get(this).stop = true; }
    preventDefault() { const s = state.get(this); if (this.cancelable && !s.passive) this.defaultPrevented = true; }
    stopPropagation() { state.get(this).stop = true; }
    stopImmediatePropagation() { const s = state.get(this); s.stop = s.stopNow = true; }
    composedPath() { return this.currentTarget ? [this.currentTarget] : []; }
  }
  ['NONE', 'CAPTURING_PHASE', 'AT_TARGET', 'BUBBLING_PHASE'].forEach((k, i) => { Object.defineProperty(Event, k, { value: i, enumerable: true }); Object.defineProperty(Event.prototype, k, { value: i, enumerable: true }); });
  class CustomEvent extends Event {
    constructor(type, init) { need(arguments.length, 1, 'CustomEvent constructor'); super(type, init); this.detail = init && init.detail !== undefined ? init.detail : null; }
  }
  class MessageEvent extends Event {
    constructor(type, init) {
      need(arguments.length, 1, 'MessageEvent constructor'); super(type, init);
      const i = init || {};
      this.data = i.data === undefined ? null : i.data; this.origin = i.origin === undefined ? '' : String(i.origin);
      this.lastEventId = i.lastEventId === undefined ? '' : String(i.lastEventId); this.source = i.source || null; this.ports = Object.freeze(Array.from(i.ports || []));
    }
  }
  class ErrorEvent extends Event {
    constructor(type, init) {
      need(arguments.length, 1, 'ErrorEvent constructor'); super(type, init);
      const i = init || {};
      this.message = i.message === undefined ? '' : String(i.message); this.filename = i.filename === undefined ? '' : String(i.filename);
      this.lineno = i.lineno >>> 0; this.colno = i.colno >>> 0; this.error = i.error;
    }
  }
  // PromiseRejectionEvent: webstd/rejections.js (shared with pages).

  let report = (e) => setTimeout(() => { throw e; }); // replaced by worker.js (reports to the page)
  const lists = new WeakMap(); // target -> Map(type -> [{ fn, capture, once, passive }])
  // A bare call (`addEventListener(...)` in worker code) has no this: WebIDL uses the global.
  class EventTarget {
    addEventListener(type, fn, opts) {
      if (this == null) return EventTarget.prototype.addEventListener.apply(g, arguments);
      need(arguments.length, 2, 'addEventListener');
      if (fn === null || fn === undefined) return;
      const o = typeof opts === 'object' && opts !== null ? opts : { capture: !!opts };
      if (o.signal && o.signal.aborted) return;
      let m = lists.get(this);
      if (!m) lists.set(this, (m = new Map()));
      const l = m.get(String(type)) || [];
      const capture = !!o.capture;
      if (l.some((x) => x.fn === fn && x.capture === capture)) return;
      const entry = { fn, capture, once: !!o.once, passive: !!o.passive, removed: false };
      l.push(entry);
      m.set(String(type), l);
      if (o.signal) o.signal.addEventListener('abort', () => this.removeEventListener(type, fn, { capture }));
    }
    removeEventListener(type, fn, opts) {
      if (this == null) return EventTarget.prototype.removeEventListener.apply(g, arguments);
      need(arguments.length, 2, 'removeEventListener');
      const m = lists.get(this), l = m && m.get(String(type));
      if (!l) return;
      const capture = typeof opts === 'object' && opts !== null ? !!opts.capture : !!opts;
      const i = l.findIndex((x) => x.fn === fn && x.capture === capture);
      if (i >= 0) { l[i].removed = true; l.splice(i, 1); }
    }
    dispatchEvent(ev) {
      if (this == null) return EventTarget.prototype.dispatchEvent.apply(g, arguments);
      need(arguments.length, 1, 'dispatchEvent');
      if (!(ev instanceof Event)) throw new TypeError("Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.");
      const s = state.get(ev);
      if (s.dispatching) throw new DOMException("Failed to execute 'dispatchEvent' on 'EventTarget': The event is already being dispatched.", 'InvalidStateError');
      s.dispatching = true; s.stop = s.stopNow = false;
      ev.target = this; ev.currentTarget = this; ev.eventPhase = 2;
      const m = lists.get(this), l = m && m.get(ev.type);
      if (l) {
        for (const x of l.slice()) {
          if (x.removed) continue;
          if (x.once) this.removeEventListener(ev.type, x.fn, { capture: x.capture });
          s.passive = x.passive;
          try { typeof x.fn === 'function' ? x.fn.call(this, ev) : x.fn.handleEvent(ev); } catch (e) { report(e); }
          s.passive = false;
          if (s.stopNow) break;
        }
      }
      ev.eventPhase = 0; ev.currentTarget = null; s.dispatching = false;
      return !ev.defaultPrevented;
    }
  }
  // on<event> handler IDL attributes: the handler is a listener added when first set. The
  // global's onerror gets (message, filename, lineno, colno, error) for an ErrorEvent and
  // cancels by returning true; every other handler gets the event and cancels with false
  // (HTML 8.1.8.1).
  const handlers = new WeakMap();
  const onAttr = (proto, type) => Object.defineProperty(proto, 'on' + type, {
    get() { const h = handlers.get(this); return (h && h[type] && h[type].fn) || null; },
    set(f) {
      let h = handlers.get(this);
      if (!h) handlers.set(this, (h = {}));
      if (!h[type]) { const slot = { fn: null }; h[type] = slot; this.addEventListener(type, function (ev) { if (typeof slot.fn === 'function') { const special = this === g && type === 'error' && ev instanceof ErrorEvent; const r = special ? slot.fn.call(this, ev.message, ev.filename, ev.lineno, ev.colno, ev.error) : slot.fn.call(this, ev); if (special ? r === true : r === false) ev.preventDefault(); } }); }
      h[type].fn = typeof f === 'function' || (typeof f === 'object' && f) ? f : null; // an object is kept, never called
    },
    enumerable: true, configurable: true,
  });

  class AbortSignal extends EventTarget {
    constructor() { super(); illegal(); }
    static abort(reason) { const s = mkSignal(); abort(s, reason); return s; }
    static timeout(ms) { const s = mkSignal(); setTimeout(() => abort(s, new DOMException('signal timed out', 'TimeoutError')), Number(ms)); return s; }
    get aborted() { return sig.get(this).aborted; }
    get reason() { return sig.get(this).reason; }
    throwIfAborted() { if (this.aborted) throw this.reason; }
  }
  const sig = new WeakMap();
  const mkSignal = () => { const s = Object.create(AbortSignal.prototype); sig.set(s, { aborted: false, reason: undefined }); return s; };
  const abort = (s, reason) => {
    const st = sig.get(s);
    if (st.aborted) return;
    st.aborted = true; st.reason = reason === undefined ? new DOMException('signal is aborted without reason', 'AbortError') : reason;
    const ev = new Event('abort'); trusted.add(ev); s.dispatchEvent(ev);
  };
  onAttr(AbortSignal.prototype, 'abort');
  class AbortController {
    constructor() { this.__s = mkSignal(); Object.defineProperty(this, '__s', { enumerable: false }); }
    get signal() { return this.__s; }
    abort(reason) { abort(this.__s, reason); }
  }

  // The global scope's interfaces: not constructible, the global's prototype chain.
  const WorkerGlobalScope = function WorkerGlobalScope() { illegal(); };
  const shared = !!g.__sarko_shared, name = shared ? 'SharedWorkerGlobalScope' : 'DedicatedWorkerGlobalScope';
  delete g.__sarko_shared;
  const Scope = { [name]: function () { illegal(); } }[name];
  Object.setPrototypeOf(WorkerGlobalScope.prototype, EventTarget.prototype);
  Object.setPrototypeOf(WorkerGlobalScope, EventTarget);
  Object.setPrototypeOf(Scope.prototype, WorkerGlobalScope.prototype);
  Object.setPrototypeOf(Scope, WorkerGlobalScope);
  // [Global] interfaces put their members on the global object itself (WebIDL 3.7.4).
  for (const t of ['error', 'languagechange', 'offline', 'online', 'rejectionhandled', 'unhandledrejection', ...(shared ? ['connect'] : ['message', 'messageerror'])]) onAttr(g, t);

  const classes = { EventTarget, Event, CustomEvent, MessageEvent, ErrorEvent, AbortSignal, AbortController, WorkerGlobalScope, [name]: Scope };
  for (const [name, C] of Object.entries(classes)) { tag(C, name); expose(name, C); }
  Object.setPrototypeOf(g, Scope.prototype);
  Object.defineProperty(g, '__sarko_wev', { value: { trust: (ev) => trusted.add(ev), fire: (t, ev) => { trusted.add(ev); return t.dispatchEvent(ev); }, onAttr, listens: (t) => { const m = lists.get(t); return !!m && Array.from(m.values()).some((l) => l.length > 0); }, onReport: (f) => { report = f; } }, configurable: true });
})(globalThis);
