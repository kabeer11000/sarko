// The last boot script (jsdom::ensure_ctx), once every interface exists: WebIDL shapes that
// pages and attestation scripts check on all of them (tasks/youtube.md): @@toStringTag,
// built-in Function.prototype.toString, operation and accessor names, hidden plumbing.
(function () {
  'use strict';
  const g = globalThis;
  const hide = (o, k) => { try { const d = Object.getOwnPropertyDescriptor(o, k); if (d && d.configurable) Object.defineProperty(o, k, { ...d, enumerable: false }); } catch (e) {} };
  // Every interface prototype carries its name as @@toStringTag (WebIDL 3.7.3), so
  // Object.prototype.toString gives "[object HTMLDivElement]", "[object MouseEvent]",
  // "[object WebGLRenderingContext]", ... ECMAScript constructors keep their own behaviour.
  const ecma = /^(Object|Function|Array|Number|Boolean|String|Symbol|BigInt|Date|RegExp|Promise|Proxy|Map|Set|WeakMap|WeakSet|WeakRef|FinalizationRegistry|ArrayBuffer|SharedArrayBuffer|DataView|Iterator|AsyncIterator|DisposableStack|AsyncDisposableStack|\w*Error|\w*Array)$/;
  for (const name of Object.getOwnPropertyNames(g)) {
    if (!/^[A-Z]/.test(name) || ecma.test(name)) continue;
    const C = Object.getOwnPropertyDescriptor(g, name).value;
    if (typeof C !== 'function' || !C.prototype || C.name !== name && name !== 'HTMLDocument') continue;
    if (!Object.prototype.hasOwnProperty.call(C.prototype, Symbol.toStringTag)) {
      Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    }
  }
  if (g.Document) Object.defineProperty(g.Document.prototype, Symbol.toStringTag, { value: 'HTMLDocument', configurable: true });

  // Engine plumbing (__sarko_*, __n) stays reachable for the host but is not enumerable.
  for (const k of Object.getOwnPropertyNames(g)) if (/^__/.test(k)) hide(g, k);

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
  nameAll(g); nameAll(g.document); nameAll(g.history); nameAll(g.location);
  for (const n of ['EventTarget', 'Node', 'Element', 'HTMLElement', 'Document', 'HTMLDocument', 'Window', 'Navigator', 'Screen', 'ScreenOrientation', 'History', 'Location',
    'Performance', 'HTMLCanvasElement', 'CanvasRenderingContext2D', 'WebGLRenderingContext', 'WebGL2RenderingContext', 'OffscreenCanvas', 'HTMLIFrameElement', 'HTMLMediaElement',
    'HTMLVideoElement', 'MediaSource', 'SourceBuffer', 'Event', 'UIEvent', 'MouseEvent', 'KeyboardEvent', 'XMLHttpRequest', 'Storage', 'Crypto', 'SubtleCrypto', 'Permissions',
    'MediaDevices', 'MediaCapabilities', 'UserActivation', 'NavigatorUAData', 'Notification', 'PluginArray', 'MimeTypeArray', 'Intl', 'Request', 'Response', 'Headers', 'URL']) {
    // Lazily built APIs (canvas, WebGL, ...) stay unbuilt: a getter is skipped, not called.
    const d = Object.getOwnPropertyDescriptor(g, n), C = d && d.value;
    if (typeof C === 'function') { nameAll(C.prototype); nameAll(C); }
  }
})();
