// Diagnostic tracer (preload, before page scripts): records which platform getters/methods are
// used, by which script, and the first value returned. Dump with __bgdump(filterRegex).
// Not for shipping: it replaces natives (toString is patched to hide that).
(() => {
  const T = new Map(); // key -> {c: {script: n}, v}
  const BG = []; // first reads by the BotGuard script, in order (ms since navigation)
  const origNow = performance.now.bind(performance);
  globalThis.__bgseq = () => BG.slice();
  Object.defineProperty(globalThis, '__bgseq', { enumerable: false });
  const origToString = Function.prototype.toString;
  const wrapped = new WeakMap();
  const tracerLine = /bgtrace|preload-env|__bgwrap|^Error/;
  const caller = () => {
    const st = new Error().stack || '';
    for (const line of st.split('\n')) {
      if (tracerLine.test(line)) continue;
      const m = line.match(/(https?:\/\/[^\s)]+?)(?::\d+){1,2}\)?\s*$/) || line.match(/(https?:\/\/[^\s)@]+)/);
      if (m) return m[1].replace(/\?.*/, '').replace(/^https?:\/\/(www\.)?/, '').slice(0, 90);
      if (/eval|Function|anonymous/.test(line)) return 'eval:' + line.trim().slice(0, 40);
    }
    return '?';
  };
  const sum = (v) => {
    const t = typeof v;
    if (v === null) return 'null';
    if (t === 'string') return JSON.stringify(v.slice(0, 120));
    if (t === 'number' || t === 'boolean' || t === 'undefined' || t === 'bigint') return String(v);
    if (t === 'function') return 'fn ' + (v.name || '');
    let n = '';
    try { n = Object.prototype.toString.call(v); } catch (e) { n = '[obj]'; }
    try { if (typeof v.length === 'number') n += ' len=' + v.length; } catch (e) {}
    if (v && typeof v.then === 'function') n += ' promise';
    return n;
  };
  let busy = false; // the tracer's own calls into wrapped natives are not recorded
  const rec = (key, v) => {
    if (busy) return;
    busy = true;
    try {
      let e = T.get(key);
      if (!e) { e = { c: {}, v: sum(v) }; T.set(key, e); }
      const c = caller();
      if (!e.c[c]) { e.c[c] = 0; if (/js\/th\//.test(c)) BG.push(Math.round(origNow()) + ' ' + key + ' = ' + e.v); }
      e.c[c]++;
    } finally { busy = false; }
  };
  const argKey = new Set(['getParameter', 'getExtension', 'canPlayType', 'isTypeSupported', 'matchMedia', 'query', 'getContext', 'createElement', 'getShaderPrecisionFormat', 'decodingInfo', 'getHighEntropyValues', 'requestMediaKeySystemAccess', 'supportedValuesOf', 'hasOwnProperty', 'getOwnPropertyDescriptor', 'getComputedStyle', 'measureText', 'toDataURL', 'getAttribute', 'hasAttribute', 'querySelector', 'createEvent', 'enumerateDevices', 'check', 'getVoices']);
  const argSum = (a) => { try { return a === undefined ? '' : typeof a === 'object' && a ? (a === window ? 'window' : a === navigator ? 'navigator' : a === document ? 'document' : sum(a)) : String(a).slice(0, 60); } catch (e) { return '?'; } };
  const wrapFn = (key, f, isCtor) => {
    if (typeof f !== 'function' || wrapped.has(f)) return f;
    const name = key.split('.').pop();
    const w = {
      [name]: function (...args) {
        let v;
        if (new.target) v = Reflect.construct(f, args, new.target === w ? f : new.target); else v = f.apply(this, args);
        rec(argKey.has(name) ? key + '(' + argSum(args[0]) + (key.endsWith('getOwnPropertyDescriptor') ? ',' + argSum(args[1]) : '') + ')' : key, v);
        return v;
      },
    }[name];
    try { Object.defineProperty(w, 'length', { value: f.length }); Object.defineProperty(w, 'name', { value: f.name }); } catch (e) {}
    if (f.prototype && /^[A-Z]/.test(f.name)) { Object.setPrototypeOf(w, f); w.prototype = f.prototype; }
    if (f.prototype && isCtor) { w.prototype = f.prototype; try { Object.defineProperty(f.prototype, 'constructor', { value: w, writable: true, configurable: true, enumerable: false }); } catch (e) {} }
    wrapped.set(w, f);
    return w;
  };
  Function.prototype.toString = wrapFn('Function.toString', function toString() { return origToString.call(wrapped.get(this) || this); });
  wrapped.set(Function.prototype.toString, origToString);
  const wrapObj = (obj, label, only) => {
    if (!obj) return;
    for (const k of Object.getOwnPropertyNames(obj)) {
      if (only && !only.includes(k)) continue;
      if (k === 'constructor' || k === 'toString' && obj === Function.prototype) continue;
      const d = Object.getOwnPropertyDescriptor(obj, k);
      if (!d || !d.configurable) continue;
      const key = label + '.' + k;
      if (d.get) {
        const g = d.get;
        const ng = wrapFn('get ' + k, function () { const v = g.call(this); rec(key, v); return v; });
        wrapped.set(ng, g);
        Object.defineProperty(obj, k, { ...d, get: ng });
      } else if (typeof d.value === 'function') {
        Object.defineProperty(obj, k, { ...d, value: wrapFn(key, d.value) });
      }
    }
  };
  const P = (n) => globalThis[n] && globalThis[n].prototype;
  for (const n of ['Navigator', 'Screen', 'ScreenOrientation', 'Plugin', 'PluginArray', 'MimeType', 'MimeTypeArray', 'Permissions', 'PermissionStatus', 'NavigatorUAData', 'MediaDevices', 'MediaCapabilities', 'StorageManager', 'Geolocation', 'NetworkInformation', 'BatteryManager', 'Keyboard', 'UserActivation', 'Clipboard', 'CredentialsContainer', 'ServiceWorkerContainer', 'Bluetooth', 'USB', 'HID', 'Serial', 'XRSystem', 'WakeLock', 'Scheduling', 'MediaSession',
    'HTMLCanvasElement', 'CanvasRenderingContext2D', 'OffscreenCanvas', 'OffscreenCanvasRenderingContext2D', 'WebGLRenderingContext', 'WebGL2RenderingContext', 'ImageData', 'TextMetrics', 'Path2D',
    'AudioContext', 'BaseAudioContext', 'OfflineAudioContext', 'AnalyserNode', 'OscillatorNode', 'DynamicsCompressorNode', 'AudioBuffer', 'AudioDestinationNode',
    'Performance', 'PerformanceTiming', 'PerformanceNavigation', 'PerformanceEntry', 'MemoryInfo', 'Crypto', 'SubtleCrypto',
    'HTMLMediaElement', 'HTMLVideoElement', 'MediaSource', 'SourceBuffer', 'MediaKeySystemAccess', 'Notification', 'History', 'Location', 'Storage', 'IDBFactory',
    'RTCPeerConnection', 'SpeechSynthesis', 'WebSocket', 'Worker', 'Intl.DateTimeFormat', 'DOMRect', 'VisualViewport', 'FontFaceSet', 'Gamepad']) {
    const proto = n.includes('.') ? n.split('.').reduce((o, k) => o && o[k], globalThis)?.prototype : P(n);
    wrapObj(proto, n);
    const ctor = n.includes('.') ? null : globalThis[n];
    if (typeof ctor === 'function') wrapObj(ctor, n + '$static');
  }
  wrapObj(P('Document'), 'Document', ['hidden', 'visibilityState', 'hasFocus', 'cookie', 'referrer', 'documentMode', 'fullscreenEnabled', 'webkitHidden', 'createEvent', 'elementFromPoint', 'characterSet', 'compatMode', 'designMode', 'lastModified', 'domain', 'title', 'readyState', 'timeline', 'fonts', 'featurePolicy', 'permissionsPolicy', 'wasDiscarded', 'prerendering', 'hasStorageAccess', 'browsingTopics']);
  wrapObj(P('Element'), 'Element', ['getClientRects', 'attachShadow', 'requestFullscreen', 'animate', 'checkVisibility']);
  wrapObj(P('HTMLElement'), 'HTMLElement', ['offsetWidth', 'offsetHeight', 'innerText']);
  wrapObj(P('HTMLIFrameElement'), 'HTMLIFrameElement');
  // Reflection on platform objects only (polymer calls these on its own objects constantly).
  const hot = new Set();
  const reflectOn = (obj, label, names) => { for (const k of names) { const f = obj[k]; if (typeof f !== 'function') continue; const w = { [k]: function (...a) { const v = f.apply(this, a); if (!busy && hot.has(a[0])) rec(label + '.' + k + '(' + argSum(a[0]) + (a.length > 1 && typeof a[1] !== 'object' ? ',' + String(a[1]).slice(0, 40) : '') + ')', v); return v; } }[k]; wrapped.set(w, f); Object.defineProperty(obj, k, { value: w, writable: true, configurable: true, enumerable: false }); } };
  reflectOn(Object, 'Object', ['getOwnPropertyNames', 'getOwnPropertyDescriptor', 'getOwnPropertyDescriptors', 'keys', 'getPrototypeOf', 'entries']);
  reflectOn(Reflect, 'Reflect', ['ownKeys', 'has', 'getOwnPropertyDescriptor', 'getPrototypeOf']);
  wrapObj(Date.prototype, 'Date', ['getTimezoneOffset', 'toString', 'toTimeString', 'toLocaleString']);
  wrapObj(Intl, 'Intl', null);
  wrapObj(Math, 'Math', ['random']);
  wrapObj(JSON, 'JSON', null);
  wrapObj(Error, 'Error$static', null);
  wrapObj(Error.prototype, 'Error', null);
  // Window-level accessors and functions (own properties of the global in both engines).
  for (const k of ['innerWidth', 'innerHeight', 'outerWidth', 'outerHeight', 'screenX', 'screenY', 'screenLeft', 'screenTop', 'devicePixelRatio', 'pageXOffset', 'scrollX', 'isSecureContext', 'crossOriginIsolated', 'origin', 'locationbar', 'menubar', 'toolbar', 'personalbar', 'statusbar', 'scrollbars', 'visualViewport', 'performance', 'navigator', 'chrome', 'external', 'clientInformation', 'styleMedia', 'speechSynthesis', 'indexedDB', 'caches', 'cookieStore', 'onappinstalled', 'getComputedStyle', 'matchMedia', 'requestIdleCallback', 'queueMicrotask', 'structuredClone', 'reportError', 'openDatabase', 'webkitRequestFileSystem', 'showDirectoryPicker', 'getScreenDetails', 'name', 'opener', 'frameElement', 'length', 'closed', 'status', 'event']) {
    let o = globalThis, d;
    while (o && !(d = Object.getOwnPropertyDescriptor(o, k))) o = Object.getPrototypeOf(o);
    if (!d) { T.set('window.' + k + ' (absent)', { c: {}, v: 'absent' }); continue; }
    if (!d.configurable) continue;
    if (d.get) { const g = d.get; Object.defineProperty(o, k, { ...d, get: wrapFn('get ' + k, function () { const v = g.call(this); rec('window.' + k, v); return v; }) }); }
    else if (typeof d.value === 'function') Object.defineProperty(o, k, { ...d, value: wrapFn('window.' + k, d.value) });
    else T.set('window.' + k + ' (data)', { c: {}, v: sum(d.value) });
  }
  for (const o of [globalThis, navigator, document, screen, Navigator.prototype, Document.prototype, Window.prototype, HTMLDocument.prototype, Screen.prototype, Function.prototype, Object.prototype, Error, Error.prototype, HTMLCanvasElement.prototype, HTMLElement.prototype, Element.prototype]) if (o) hot.add(o);
  globalThis.__bgdump = (re) => {
    const r = re ? new RegExp(re) : null;
    const out = {};
    for (const [k, e] of T) {
      const cs = Object.keys(e.c);
      if (r && !cs.some((c) => r.test(c))) continue;
      out[k] = e.v + '  <- ' + cs.map((c) => c + ':' + e.c[c]).join(', ');
    }
    return out;
  };
  Object.defineProperty(globalThis, '__bgdump', { enumerable: false });
})();
//# sourceURL=bgtrace.js
