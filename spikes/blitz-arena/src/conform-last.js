// The last boot script (jsdom::ensure_ctx), once every interface exists: WebIDL shapes that
// pages and attestation scripts check on all of them (tasks/youtube.md): @@toStringTag,
// built-in Function.prototype.toString, operation and accessor names and lengths, members on
// prototypes, enumerability on the global, hidden plumbing.
(function () {
  'use strict';
  const g = globalThis;
  const hide = (o, k) => { try { const d = Object.getOwnPropertyDescriptor(o, k); if (d && d.configurable) Object.defineProperty(o, k, { ...d, enumerable: false }); } catch (e) {} };
  // Every interface prototype carries its name as @@toStringTag (WebIDL 3.7.3), so
  // Object.prototype.toString gives "[object HTMLDivElement]", "[object MouseEvent]",
  // "[object WebGLRenderingContext]", ... ECMAScript constructors keep their own behaviour.
  const ecma = /^(Object|Function|Array|Number|Boolean|String|Symbol|BigInt|Date|RegExp|Promise|Proxy|Map|Set|WeakMap|WeakSet|WeakRef|FinalizationRegistry|ArrayBuffer|SharedArrayBuffer|DataView|Iterator|AsyncIterator|DisposableStack|AsyncDisposableStack|\w*Error|\w*Array)$/;
  const tag = (k, C) => {
    if (!/^[A-Z]/.test(k) || ecma.test(k) || typeof C !== 'function' || !C.prototype || C.name !== k && k !== 'HTMLDocument') return;
    if (!Object.prototype.hasOwnProperty.call(C.prototype, Symbol.toStringTag)) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: k, configurable: true });
  };

  delete g.__sarko_handlers; // boot-only helper (prelude.js defineHandlers)

  // Platform functions are built-ins: Function.prototype.toString returns NativeFunction
  // syntax for them, exactly as SpiderMonkey prints its own built-ins (Math.max):
  // "function name() {\n    [native code]\n}", accessors without their "get "/"set " prefix.
  // A platform function is one a boot script defined, in any realm of this tab (the engine
  // knows each function's script; code boot scripts compile for the page, e.g. event handler
  // attributes, is page code).
  const isPlatform = g.__sarko_platform_fn;
  delete g.__sarko_platform_fn;
  const fts = Function.prototype.toString;
  const toString = { toString() {
    if (typeof this !== 'function' || !isPlatform(this)) return fts.call(this);
    const n = String(this.name).replace(/^(bound |get |set )/, '');
    return (n ? 'function ' + n : 'function') + '() {\n    [native code]\n}';
  } }.toString;
  Object.defineProperty(Function.prototype, 'toString', { value: toString, writable: true, configurable: true, enumerable: false });

  // WebIDL names: an operation's function is named after it, an attribute's accessors
  // "get <name>" / "set <name>". Boot scripts define many as arrows or computed methods; name
  // the ones on the objects pages inspect (a function already installed under its own name, an
  // alias, keeps it). No page code has run yet, so every function found here is a boot script's
  // or an engine built-in (named already); asking isPlatform would compile each lazy function.
  const named = (o, f, n, k) => {
    if (typeof f !== 'function' || f.name === n || /^[A-Z]/.test(f.name || n) && Object.prototype.hasOwnProperty.call(f, 'prototype')) return;
    if (k && f.name && o[f.name] === f) return;
    try { Object.defineProperty(f, 'name', { value: n, configurable: true }); } catch (e) {}
  };
  const nameAll = (o) => {
    if (!o) return;
    for (const k of Object.getOwnPropertyNames(o)) {
      const d = Object.getOwnPropertyDescriptor(o, k);
      if ('value' in d) { if (k !== 'constructor') named(o, d.value, k, true); }
      else { named(o, d.get, 'get ' + k); named(o, d.set, 'set ' + k); }
    }
  };
  // document's members live on Document.prototype (WebIDL 3.7.5); only the [LegacyUnforgeable]
  // location stays an own property.
  const doc = g.document, DP = g.Document && g.Document.prototype;
  if (doc && DP) {
    for (const k of Object.getOwnPropertyNames(doc)) {
      const d = Object.getOwnPropertyDescriptor(doc, k);
      if (k === 'location' || !d.configurable || Object.prototype.hasOwnProperty.call(DP, k)) continue;
      try { delete doc[k]; Object.defineProperty(DP, k, { ...d, enumerable: true, configurable: true }); } catch (e) { console.log('conform-last: ' + k + ': ' + e); }
    }
  }
  // The global: EventTarget's methods come from its prototype chain; interface objects and
  // namespaces are not enumerable, its own attributes and operations are (WebIDL 3.7, 3.7.6).
  const WP = g.Window && g.Window.prototype;
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent']) {
    const d = Object.getOwnPropertyDescriptor(g, k);
    if (WP && d && d.configurable && Object.getPrototypeOf(g) === WP) { delete g[k]; Object.defineProperty(WP, k, { ...d, enumerable: true }); }
  }
  // WebIDL lengths (the shortest overload's required arguments), generated from the spec IDL
  // (bindings/generated/idl-lengths.js); boot scripts often declare other parameter lists.
  const lengths = g.__sarko_idl_lengths || {}, promised = g.__sarko_idl_promised || {};
  delete g.__sarko_idl_lengths;
  delete g.__sarko_idl_promised;
  const ctors = g.__sarko_idl_ctors || {};
  delete g.__sarko_idl_ctors;
  const setLen = (f, n) => { if (typeof f === 'function' && n !== undefined && f.length !== n) try { Object.defineProperty(f, 'length', { value: n, configurable: true }); } catch (e) {} };
  const has = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
  // Interface prototypes (the global is done in its own pass: a lookup of a name it lacks runs
  // its resolve hooks).
  // WebIDL overload resolution: a call with fewer arguments than the shortest overload
  // requires throws a TypeError before the operation runs (Cloudflare's challenge calls
  // open(), sendBeacon(), createElement(), ... bare and expects that). Boot scripts declare
  // their own parameter lists and run with whatever arrives, so each operation with required
  // arguments gets this check in front of it.
  // ponytail: a JS frame per call (~50-100 ns) on the boot-script operations; moving those
  // into the generated bindings removes it.
  // An operation returning a Promise rejects instead (WebIDL: its exceptions become rejections).
  // Operations that check inline (prelude.js argChecked: the hottest ones) are left alone.
  const apply = Reflect.apply, reject = Promise.reject.bind(Promise), checked = g.__sarko_argchecked || new WeakSet();
  delete g.__sarko_argchecked;
  const required = (o, k, d, n, iface) => {
    const f = d.value;
    // Natives (the generated bindings) check their arguments themselves (bindings/sm.rs need).
    if (!(n > 0) || typeof f !== 'function' || !d.configurable || checked.has(f) || /\[native code\]\s*\}$/.test(fts.call(f))) return f;
    const async = (promised[iface] || []).includes(k);
    const w = { [k]() {
      if (arguments.length < n) {
        const e = new TypeError("Failed to execute '" + k + "' on '" + iface + "': " + n + ' argument' + (n > 1 ? 's' : '') + ' required, but only ' + arguments.length + ' present.');
        if (async) return reject(e);
        throw e;
      }
      return apply(f, this, arguments);
    } }[k];
    Object.defineProperty(w, 'length', { value: n, configurable: true });
    checked.add(w);
    try { Object.defineProperty(o, k, { ...d, value: w }); } catch (e) { return f; }
    return w;
  };
  const len = (o, ops, iface) => { for (const k in ops) { const d = Object.getOwnPropertyDescriptor(o, k); if (d) setLen(required(o, k, d, ops[k], iface), ops[k]); } };

  // One pass over the global (it has ~700 properties): @@toStringTag, enumerability, names,
  // Window lengths. Engine plumbing (__sarko_*, __n) stays reachable for the host but hidden.
  const ecmaGlobal = /^(globalThis|NaN|Infinity|undefined|eval|uneval|isFinite|isNaN|parseFloat|parseInt|decodeURI|decodeURIComponent|encodeURI|encodeURIComponent|escape|unescape|console|Math|JSON|Reflect|Atomics|Intl|WebAssembly|CSS|Temporal)$/;
  const winLen = lengths.Window || {};
  for (const k of Object.getOwnPropertyNames(g)) {
    if (k.startsWith('__')) { hide(g, k); continue; }
    const d = Object.getOwnPropertyDescriptor(g, k);
    tag(k, d.value);
    if ('value' in d) { named(g, d.value, k, true); if (has(winLen, k) && !/^[A-Z]/.test(k)) setLen(required(g, k, d, winLen[k], 'Window'), winLen[k]); }
    else { named(g, d.get, 'get ' + k); named(g, d.set, 'set ' + k); }
    const enumerable = !(/^[A-Z]/.test(k) && typeof d.value === 'function') && !ecmaGlobal.test(k);
    if (d.configurable && d.enumerable !== enumerable) try { Object.defineProperty(g, k, { ...d, enumerable }); } catch (e) { console.log('conform-last: ' + k + ': ' + e); }
  }
  if (g.Document) Object.defineProperty(g.Document.prototype, Symbol.toStringTag, { value: 'HTMLDocument', configurable: true });
  nameAll(g.history); nameAll(g.location);
  for (const n of Object.keys(lengths)) {
    if (n === 'Window') continue;
    // Lazily built APIs (canvas, WebGL, ...) stay unbuilt: a getter is skipped, not called.
    const d = Object.getOwnPropertyDescriptor(g, n), C = d && d.value;
    if (typeof C === 'function') { nameAll(C.prototype); nameAll(C); len(C.prototype, lengths[n], n); }
  }
  // Constructors (WebIDL overload resolution, as for operations): an interface object a boot
  // script made is replaced by a function that checks the count and constructs the original
  // with the caller's new.target, sharing its prototype object (so instances the boot scripts
  // create themselves stay instanceof the new binding, and page subclasses work). Statics are
  // copied; the interface objects' own prototype chain is rebuilt over the replacements.
  const construct = Reflect.construct, replaced = new Map();
  for (const n of Object.keys(ctors)) {
    const d = Object.getOwnPropertyDescriptor(g, n), C = d && d.value, need = ctors[n];
    if (typeof C === 'function' && checked.has(C)) { setLen(C, need); continue; }
    if (typeof C !== 'function' || !C.prototype || !d.configurable || /\[native code\]\s*\}$/.test(fts.call(C))) continue;
    const W = { [n]: function (...args) {
      if (new.target === undefined) throw new TypeError("Failed to construct '" + n + "': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
      if (args.length < need) throw new TypeError("Failed to construct '" + n + "': " + need + ' argument' + (need > 1 ? 's' : '') + ' required, but only ' + args.length + ' present.');
      return construct(C, args, new.target);
    } }[n];
    for (const k of Reflect.ownKeys(C)) if (k !== 'length' && k !== 'name' && k !== 'arguments' && k !== 'caller') try { Object.defineProperty(W, k, Object.getOwnPropertyDescriptor(C, k)); } catch (e) {}
    Object.defineProperty(W, 'length', { value: need, configurable: true });
    try { Object.defineProperty(C.prototype, 'constructor', { value: W, writable: true, configurable: true, enumerable: false }); } catch (e) {}
    Object.defineProperty(g, n, { ...d, value: W });
    replaced.set(C, W);
  }
  for (const [C, W] of replaced) { const P = Object.getPrototypeOf(C); Object.setPrototypeOf(W, replaced.get(P) || P); }
  for (const C of [...new Set(Object.getOwnPropertyNames(g).map((k) => { const v = Object.getOwnPropertyDescriptor(g, k).value; return typeof v === 'function' ? v : null; }))]) {
    if (C && !replaced.has(C) && replaced.has(Object.getPrototypeOf(C))) try { Object.setPrototypeOf(C, replaced.get(Object.getPrototypeOf(C))); } catch (e) {}
  }

  // Operations boot scripts put on the singletons themselves (and EventTarget's, moved onto
  // Window.prototype above) get the same argument checks.
  if (WP) len(WP, lengths.EventTarget, 'EventTarget');
  for (const [o, n] of [[g.history, 'History'], [g.navigator, 'Navigator'], [g.customElements, 'CustomElementRegistry'], [g.document, 'Document']]) if (o) len(o, lengths[n], n);
})();
