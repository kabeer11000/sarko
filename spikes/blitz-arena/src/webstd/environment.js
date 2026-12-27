// Environment interfaces a Chromium-class browser exposes and sarko lacked (recaptcha stream,
// tasks/recaptcha.md): NetworkInformation, VisualViewport, moveTo/resizeTo, Screen as an
// EventTarget (BarProp, screenX/Y, permissions, mediaDevices are webstd/navigator.js's). Runs
// after conform.js, so attributes go straight onto the interface prototypes as accessors (as
// WebIDL lays them out). Every value is sarko's real state: network estimates from this
// document's own resource timings, no pinch zoom.
(function () {
  'use strict';
  const W = globalThis;
  const ET = W.EventTarget;
  // The window's own getters, kept from boot: pages may replace the properties.
  const [innerW, innerH, scrollX, scrollY] = ['innerWidth', 'innerHeight', 'scrollX', 'scrollY'].map((k) => Object.getOwnPropertyDescriptor(W, k).get);
  // An accessor whose getter is named 'get <k>', as WebIDL attributes are.
  const acc = (proto, k, fn) => Object.defineProperty(proto, k, { get: Object.getOwnPropertyDescriptor({ get [k]() { return fn.call(this); } }, k).get, enumerable: true, configurable: true });
  const method = (proto, k, value) => Object.defineProperty(proto, k, { value, writable: true, enumerable: true, configurable: true });
  const iface = (C, name) => {
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(W, name, { value: C, writable: true, configurable: true });
  };
  // on<type> event handler IDL attributes, as listeners (one per object and type).
  const handlers = new WeakMap();
  const onAttr = (proto, type) => Object.defineProperty(proto, 'on' + type, {
    get() { const m = handlers.get(this); return (m && m[type]) || null; },
    set(f) {
      let m = handlers.get(this);
      if (!m) handlers.set(this, (m = {}));
      if (m[type]) this.removeEventListener(type, m[type]);
      m[type] = typeof f === 'function' ? f : null;
      if (m[type]) this.addEventListener(type, m[type]);
    },
    enumerable: true, configurable: true,
  });
  const illegal = () => { throw new TypeError('Illegal constructor'); };
  const make = (C) => Object.setPrototypeOf(new ET(), C.prototype); // an EventTarget instance of C

  // ------------------------------------------------- NetworkInformation (WICG Network Information)
  // Estimates from this document's resource timings, rounded and capped as the spec says:
  // rtt to 25 ms, downlink to 25 kbit/s with a 10 Mbit/s ceiling, effectiveType from them.
  function NetworkInformation() { illegal(); }
  Object.setPrototypeOf(NetworkInformation.prototype, ET.prototype);
  const median = (a) => { if (!a.length) return NaN; a.sort((x, y) => x - y); return a[a.length >> 1]; };
  const estimate = () => {
    const perf = W.performance;
    const entries = perf && perf.getEntriesByType ? [...perf.getEntriesByType('navigation'), ...perf.getEntriesByType('resource')] : [];
    const rtts = [], rates = [];
    for (const e of entries) {
      const rtt = e.responseStart - e.requestStart;
      if (e.responseStart > 0 && e.requestStart > 0 && rtt > 0) rtts.push(rtt);
      const ms = e.responseEnd - e.responseStart, bytes = e.encodedBodySize || e.transferSize || 0;
      if (bytes >= 16384 && ms > 0) rates.push((bytes * 8) / (ms * 1000)); // Mbit/s
    }
    const rtt = Number.isNaN(median(rtts)) ? 0 : Math.min(3000, Math.round(median(rtts) / 25) * 25);
    const down = Number.isNaN(median(rates)) ? 10 : Math.min(10, Math.max(0.025, Math.round(median(rates) / 0.025) * 0.025));
    const type = rtt >= 2000 || down <= 0.05 ? 'slow-2g' : rtt >= 1400 || down <= 0.07 ? '2g' : rtt >= 270 || down <= 0.7 ? '3g' : '4g';
    return { rtt, downlink: Math.round(down * 1000) / 1000, effectiveType: type };
  };
  acc(NetworkInformation.prototype, 'effectiveType', () => estimate().effectiveType);
  acc(NetworkInformation.prototype, 'rtt', () => estimate().rtt);
  acc(NetworkInformation.prototype, 'downlink', () => estimate().downlink);
  acc(NetworkInformation.prototype, 'saveData', () => false); // sarko has no data-saver mode
  onAttr(NetworkInformation.prototype, 'change');
  iface(NetworkInformation, 'NetworkInformation');
  const connection = make(NetworkInformation);
  acc(W.Navigator.prototype, 'connection', () => connection);

  // ------------------------------------------------------------------ VisualViewport (CSSOM View)
  // No pinch zoom: the visual viewport is the layout viewport less scrollbars, at scale 1.
  function VisualViewport() { illegal(); }
  Object.setPrototypeOf(VisualViewport.prototype, ET.prototype);
  const root = () => W.document && W.document.documentElement;
  acc(VisualViewport.prototype, 'offsetLeft', () => 0);
  acc(VisualViewport.prototype, 'offsetTop', () => 0);
  acc(VisualViewport.prototype, 'pageLeft', () => scrollX());
  acc(VisualViewport.prototype, 'pageTop', () => scrollY());
  acc(VisualViewport.prototype, 'width', () => { const r = root(); return (r && r.clientWidth) || innerW(); });
  acc(VisualViewport.prototype, 'height', () => { const r = root(); return (r && r.clientHeight) || innerH(); });
  acc(VisualViewport.prototype, 'scale', () => 1);
  for (const t of ['resize', 'scroll', 'scrollend']) onAttr(VisualViewport.prototype, t);
  iface(VisualViewport, 'VisualViewport');
  const visual = make(VisualViewport);
  acc(W, 'visualViewport', () => visual);
  // The visual viewport follows the layout viewport: its events follow the window's.
  for (const t of ['resize', 'scroll', 'scrollend']) W.addEventListener(t, (e) => { if (e.target === W || e.target === W.document) visual.dispatchEvent(new Event(t)); });

  // moveTo/moveBy/resizeTo/resizeBy only act on script-opened popups (HTML); sarko's are tabs.
  for (const k of ['moveTo', 'moveBy', 'resizeTo', 'resizeBy']) if (!(k in W)) method(W, k, { [k](x, y) {} }[k]);

  // Screen is an EventTarget (CSSOM View / Window Management: change events).
  if (W.Screen && Object.getPrototypeOf(W.Screen.prototype) !== ET.prototype) {
    Object.setPrototypeOf(W.Screen.prototype, ET.prototype);
    onAttr(W.Screen.prototype, 'change');
  }
})();
