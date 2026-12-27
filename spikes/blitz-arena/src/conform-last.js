// The last boot script (jsdom::ensure_ctx), once every interface exists: WebIDL shapes that
// pages and attestation scripts check on all of them (tasks/youtube.md): @@toStringTag,
// built-in Function.prototype.toString, operation and accessor names and lengths, members on
// prototypes, enumerability on the global, hidden plumbing.
(function () {
  'use strict';
  const g = globalThis;
  // Names, @@toStringTag (WebIDL 3.7.3: "[object HTMLDivElement]") and the global's
  // enumerability are set natively (js_sm/conform.rs, the same rules): __sarko_conform(o)
  // names o's operations and accessors, __sarko_conform(globalThis, true) does the global.
  const conform = g.__sarko_conform;
  delete g.__sarko_conform;
  const isNative = g.__sarko_is_native; // what toString prints as [native code]
  delete g.__sarko_is_native;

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
  // "get <name>" / "set <name>". Boot scripts define many as arrows or computed methods;
  // `conform` names the ones on the objects pages inspect (an alias keeps its own name).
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
  // (bindings/generated/idl-lengths.js). Boot scripts declare them at definition (optional
  // parameters as `x = undefined`); --jstest checks every operation against the table, so no
  // per-document pass reads or redefines `length` (that delazified each function). Here the
  // table only drives the argument checks below.
  const lengths = g.__sarko_idl_lengths || {}, promised = g.__sarko_idl_promised || {};
  delete g.__sarko_idl_lengths;
  delete g.__sarko_idl_promised;
  const ctors = g.__sarko_idl_ctors || {};
  delete g.__sarko_idl_ctors;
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
    if (!(n > 0) || typeof f !== 'function' || !d.configurable || checked.has(f) || isNative(f)) return f;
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
  const len = (o, ops, iface) => { for (const k in ops) { const d = Object.getOwnPropertyDescriptor(o, k); if (d) required(o, k, d, ops[k], iface); } };

  // One pass over the global (it has ~700 properties): @@toStringTag, enumerability, names.
  // Engine plumbing (__sarko_*, __n) stays reachable for the host but hidden. Then Window's
  // operation lengths.
  conform(g, true);
  const winLen = lengths.Window || {};
  for (const k in winLen) {
    const d = !/^[A-Z]/.test(k) && Object.getOwnPropertyDescriptor(g, k);
    if (d && 'value' in d) required(g, k, d, winLen[k], 'Window');
  }
  if (g.Document) Object.defineProperty(g.Document.prototype, Symbol.toStringTag, { value: 'HTMLDocument', configurable: true });
  if (g.History) conform(g.History.prototype);
  if (g.location) conform(g.location);
  for (const n of Object.keys(lengths)) {
    if (n === 'Window') continue;
    // Lazily built APIs (canvas, WebGL, ...) stay unbuilt: a getter is skipped, not called.
    const d = Object.getOwnPropertyDescriptor(g, n), C = d && d.value;
    if (typeof C === 'function') { conform(C.prototype); conform(C); len(C.prototype, lengths[n], n); }
  }
  // Constructors (WebIDL overload resolution, as for operations): an interface object a boot
  // script made is replaced by a function that checks the count and constructs the original
  // with the caller's new.target, sharing its prototype object (so instances the boot scripts
  // create themselves stay instanceof the new binding, and page subclasses work). Statics are
  // copied; the interface objects' own prototype chain is rebuilt over the replacements.
  const construct = Reflect.construct, replaced = new Map();
  for (const n of Object.keys(ctors)) {
    const d = Object.getOwnPropertyDescriptor(g, n), C = d && d.value, need = ctors[n];
    if (typeof C === 'function' && checked.has(C)) continue;
    if (typeof C !== 'function' || !C.prototype || !d.configurable || isNative(C)) continue;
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
  for (const [o, n] of [[g.location, 'Location'], [g.navigator, 'Navigator'], [g.customElements, 'CustomElementRegistry'], [g.document, 'Document']]) if (o) len(o, lengths[n], n);
  // Location is [LegacyUnforgeable] (WebIDL 3.7.6): nothing redefines it or its members.
  const L = g.location;
  if (L) {
    for (const k of Reflect.ownKeys(L)) Object.defineProperty(L, k, 'value' in Object.getOwnPropertyDescriptor(L, k) ? { writable: false, configurable: false } : { configurable: false });
    Object.defineProperty(g, 'location', { enumerable: true, configurable: false });
  }
})();
