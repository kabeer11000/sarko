// Standards conformance of the page-visible environment (jsdom::ensure_ctx): navigator,
// screen and performance attributes, before the boot scripts that extend navigator
// (selection.js: clipboard). conform-last.js runs after every boot script. Attestation scripts
// (BotGuard, Google's enablejs) probe these; see tasks/youtube.md. Nothing here imitates another
// browser: it makes platform objects look like platform objects.
(function () {
  'use strict';
  const g = globalThis;
  // navigator: a Navigator instance whose attributes are accessors on Navigator.prototype.
  const old = g.navigator || {};
  const ua = g.__sarko_ua || old.userAgent;
  const values = {
    userAgent: ua, appVersion: String(ua || '').replace(/^Mozilla\//, ''), appName: 'Netscape', appCodeName: 'Mozilla', product: 'Gecko',
    // languages: the Accept-Language list the network layer sends; hardwareConcurrency: the
    // logical processors (both from jsdom.rs, like the UA).
    platform: g.__sarko_platform || old.platform, language: (g.__sarko_langs || [])[0] || old.language || 'en-US', languages: Object.freeze((g.__sarko_langs || old.languages || ['en-US']).slice()),
    onLine: old.onLine !== false, cookieEnabled: true, webdriver: false, hardwareConcurrency: g.__sarko_cores || old.hardwareConcurrency || 4, maxTouchPoints: 0,
    // HTML's navigator compatibility mode follows the UA string: "Google Inc." in Chrome mode.
    vendor: /Chrome\//.test(ua) ? 'Google Inc.' : '', vendorSub: '', productSub: '20030107', doNotTrack: null, pdfViewerEnabled: false,
  };
  const uaData = g.__sarko_uadata;
  delete g.__sarko_uadata;
  delete g.__sarko_ua;
  delete g.__sarko_langs;
  delete g.__sarko_cores;
  // navigator.deviceMemory ([SecureContext], webstd/device.rs: real RAM, coarsened).
  const secure = /^(https:|file:)/.test(document.baseURI) || /^http:\/\/(localhost|127\.0\.0\.1|\[::1\])(:|\/|$)/.test(document.baseURI);
  if (secure && g.__sarko_memory) values.deviceMemory = g.__sarko_memory;
  delete g.__sarko_memory;
  delete g.__sarko_platform;
  if (secure && uaData) {
    values.userAgentData = uaData.data;
    Object.defineProperty(g, 'NavigatorUAData', { value: uaData.NavigatorUAData, writable: true, configurable: true });
  }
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
    if (typeof d.value === 'function' || d.get) Object.defineProperty(Navigator.prototype, k, { ...d, configurable: true, enumerable: true });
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
})();
