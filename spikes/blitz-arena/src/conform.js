// Standards conformance of the page-visible environment, run after every other boot script
// and before page scripts (jsdom::ensure_ctx). Attestation scripts (BotGuard, Google's enablejs)
// probe these; see tasks/js-engine.md "BotGuard". Nothing here imitates another browser: it
// makes platform objects look like platform objects.
(function () {
  'use strict';
  const g = globalThis;
  const hide = (o, k) => { try { const d = Object.getOwnPropertyDescriptor(o, k); if (d && d.configurable) Object.defineProperty(o, k, { ...d, enumerable: false }); } catch (e) {} };

  // Interface prototypes carry their name as @@toStringTag (WebIDL), so
  // Object.prototype.toString gives "[object HTMLDivElement]", "[object Window]", ...
  for (const name of Object.getOwnPropertyNames(g)) {
    if (!/^[A-Z]/.test(name)) continue;
    const C = Object.getOwnPropertyDescriptor(g, name).value;
    if (typeof C !== 'function' || !C.prototype || C.name !== name && name !== 'HTMLDocument') continue;
    if (!Object.prototype.hasOwnProperty.call(C.prototype, Symbol.toStringTag) && /^(HTML|SVG|Window|Document|Node|Element|Event|Text|Comment|CharacterData|ShadowRoot|DocumentFragment|Navigator|Location|History|Screen|Performance|Storage|DOM|CSS|Media|Mutation|Intersection|Resize|Abort|Blob|File|FormData|Headers|Request|Response|URL|XMLHttpRequest|WebSocket|Worker|Crypto|Canvas)/.test(name)) {
      Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    }
  }
  if (g.Document) Object.defineProperty(g.Document.prototype, Symbol.toStringTag, { value: 'HTMLDocument', configurable: true });

  // navigator: a Navigator instance whose attributes are accessors on Navigator.prototype.
  const old = g.navigator || {};
  const ua = g.__sarko_ua || old.userAgent;
  delete g.__sarko_ua;
  const values = {
    userAgent: ua, appVersion: String(ua || '').replace(/^Mozilla\//, ''), appName: 'Netscape', appCodeName: 'Mozilla', product: 'Gecko',
    platform: old.platform || 'Win32', language: old.language || 'en-US', languages: Object.freeze((old.languages || ['en-US']).slice()),
    onLine: old.onLine !== false, cookieEnabled: true, webdriver: false, hardwareConcurrency: old.hardwareConcurrency || 4, maxTouchPoints: 0,
    vendor: '', vendorSub: '', productSub: '20030107', doNotTrack: null, pdfViewerEnabled: false,
  };
  function PluginArray() { throw new TypeError('Illegal constructor'); }
  Object.defineProperty(PluginArray.prototype, Symbol.toStringTag, { value: 'PluginArray' });
  Object.assign(PluginArray.prototype, { item() { return null; }, namedItem() { return null; }, refresh() {} });
  Object.defineProperty(PluginArray.prototype, 'length', { get() { return 0; }, configurable: true, enumerable: true });
  PluginArray.prototype[Symbol.iterator] = function* () {};
  function MimeTypeArray() { throw new TypeError('Illegal constructor'); }
  Object.defineProperty(MimeTypeArray.prototype, Symbol.toStringTag, { value: 'MimeTypeArray' });
  Object.assign(MimeTypeArray.prototype, { item() { return null; }, namedItem() { return null; } });
  Object.defineProperty(MimeTypeArray.prototype, 'length', { get() { return 0; }, configurable: true, enumerable: true });
  values.plugins = Object.create(PluginArray.prototype);
  values.mimeTypes = Object.create(MimeTypeArray.prototype);
  function Navigator() { throw new TypeError('Illegal constructor'); }
  Object.defineProperty(Navigator.prototype, Symbol.toStringTag, { value: 'Navigator' });
  for (const k of Object.keys(values)) {
    Object.defineProperty(Navigator.prototype, k, { get: { [k]() { return values[k]; } }[k], configurable: true, enumerable: true });
  }
  const nav = Object.create(Navigator.prototype);
  // Methods and objects other boot scripts put on the old navigator (sendBeacon, clipboard, ...).
  for (const k of Object.getOwnPropertyNames(old)) {
    if (k in values) continue;
    const d = Object.getOwnPropertyDescriptor(old, k);
    if (typeof d.value === 'function') Object.defineProperty(Navigator.prototype, k, { value: d.value, writable: true, configurable: true, enumerable: true });
    else Object.defineProperty(nav, k, d);
  }
  Object.defineProperty(g, 'navigator', { get: Object.getOwnPropertyDescriptor({ get navigator() { return nav; } }, 'navigator').get, configurable: true, enumerable: true });
  g.Navigator = Navigator; g.PluginArray = PluginArray; g.MimeTypeArray = MimeTypeArray;

  // screen and performance attributes pages read.
  if (g.screen) {
    for (const [k, v] of [['colorDepth', 24], ['pixelDepth', 24]]) if (!(k in g.screen)) Object.defineProperty(g.screen, k, { value: v, enumerable: true });
    for (const [k, w] of [['availWidth', 'width'], ['availHeight', 'height']]) if (!(k in g.screen)) Object.defineProperty(g.screen, k, { get() { return g.screen[w]; }, enumerable: true });
  }
  if (g.performance && typeof g.performance.timeOrigin !== 'number') {
    const origin = Date.now() - g.performance.now();
    Object.defineProperty(g.performance, 'timeOrigin', { value: origin, enumerable: true });
  }

  // Engine plumbing (__sarko_*, __n) stays reachable for the host but is not enumerable.
  for (const k of Object.getOwnPropertyNames(g)) if (/^__/.test(k)) hide(g, k);

  // Platform functions are built-ins: Function.prototype.toString returns NativeFunction
  // syntax for them ("function name() { [native code] }"). Everything reachable from the
  // global at this point is platform (page scripts have not run yet).
  const natives = new WeakSet();
  const seen = new WeakSet();
  const mark = (o, depth) => {
    if (o === null || (typeof o !== 'object' && typeof o !== 'function') || seen.has(o) || depth > 4) return;
    seen.add(o);
    if (typeof o === 'function') natives.add(o);
    let keys;
    try { keys = Reflect.ownKeys(o); } catch (e) { return; }
    for (const k of keys) {
      let d;
      try { d = Object.getOwnPropertyDescriptor(o, k); } catch (e) { continue; }
      if (!d) continue;
      if (d.get) natives.add(d.get);
      if (d.set) natives.add(d.set);
      if (typeof d.value === 'function') mark(d.value, depth + 1);
      else if (d.value && typeof d.value === 'object' && depth < 2 && k !== 'document' && !(typeof k === 'string' && /^__/.test(k))) mark(d.value, depth + 1);
    }
    if (typeof o === 'function' && o.prototype && typeof o.prototype === 'object') mark(o.prototype, depth + 1);
  };
  mark(g, 0);
  for (const o of [g.document, Object.getPrototypeOf(g.document || {}), nav, g.location, g.history, g.screen, g.performance, g.console, g.localStorage, g.sessionStorage, g.crypto]) mark(o, 1);
  const fts = Function.prototype.toString;
  const toString = { toString() { return natives.has(this) ? 'function ' + String(this.name).replace(/^bound /, '') + '() { [native code] }' : fts.call(this); } }.toString;
  natives.add(toString);
  Object.defineProperty(Function.prototype, 'toString', { value: toString, writable: true, configurable: true, enumerable: false });
})();
