// Debug preload (SARKO_PRELOAD_JS=$(cat tools/compat/apilog.js)): logs, per realm, uncaught
// errors, unhandled rejections, caught-and-rethrown native errors, and property lookups that miss
// on the main web API objects (window, document, navigator, screen, performance, elements,
// canvas contexts). Output goes to console.warn with an "APILOG" prefix (browser log: [js warn]).
// Debug tool only; never shipped.
(() => {
  const host = (() => { try { return location.host + location.pathname.slice(0, 30); } catch (e) { return '?'; } })();
  const warn = console.warn.bind(console);
  const seen = new Set();
  const log = (kind, what) => {
    const k = kind + ' ' + what;
    if (seen.has(k)) return;
    seen.add(k);
    warn('APILOG [' + host + '] ' + k);
  };
  addEventListener('error', e => log('error', (e.message || e.error) + ' @' + e.filename + ':' + e.lineno + ':' + e.colno + ' ' + (e.error && e.error.stack || '').split('\n').slice(0, 3).join(' < ')));
  addEventListener('unhandledrejection', e => log('rejection', String(e.reason && (e.reason.stack || e.reason))));
  const skip = new Set(['then', 'toJSON', 'constructor', '__proto__', 'nodeType', 'prototype', 'length', 'asymmetricMatch', '$$typeof', 'jquery', 'window', 'inspect']);
  const watch = (obj, name) => {
    if (!obj) return;
    try {
      const proto = Object.getPrototypeOf(obj);
      const p = new Proxy(proto, {
        get(t, k, r) {
          if (typeof k === 'string' && !(k in t) && !skip.has(k)) log('missing', name + '.' + k);
          return Reflect.get(t, k, r);
        },
        has(t, k) {
          const v = Reflect.has(t, k);
          if (!v && typeof k === 'string') log('missing(in)', name + '.' + k);
          return v;
        },
      });
      Object.setPrototypeOf(obj, p);
    } catch (e) { log('watch-failed', name + ' ' + e); }
  };
  watch(navigator, 'navigator');
  watch(document, 'document');
  watch(screen, 'screen');
  watch(performance, 'performance');
  watch(history, 'history');
  watch(location, 'location');
  try { watch(window, 'window'); } catch (e) {}
  for (const [ctor, name] of [[window.HTMLCanvasElement, 'canvas'], [window.HTMLIFrameElement, 'iframe'], [window.HTMLDivElement, 'div'], [window.HTMLScriptElement, 'script'], [window.HTMLInputElement, 'input']]) {
    if (!ctor) { log('missing', 'ctor ' + name); continue; }
    const proto = ctor.prototype;
    const p2 = Object.getPrototypeOf(proto);
    try {
      Object.setPrototypeOf(proto, new Proxy(p2, {
        get(t, k, r) {
          if (typeof k === 'string' && !(k in t) && !skip.has(k) && !k.startsWith('__')) log('missing', name + '.' + k);
          return Reflect.get(t, k, r);
        },
      }));
    } catch (e) { log('watch-failed', name + ' ' + e); }
  }
  const gc = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (type, ...a) {
    const c = gc.call(this, type, ...a);
    log('getContext', type + ' -> ' + (c ? Object.prototype.toString.call(c) : c));
    if (c && !c.__apilog) { try { c.__apilog = 1; watch(c, 'ctx:' + type); } catch (e) {} }
    return c;
  };
  const ce = Document.prototype.createElement;
  Document.prototype.createElement = function (t, ...a) {
    if (/iframe/i.test(t)) log('createElement', t + ' ' + new Error().stack.split('\n').slice(1, 3).join(' < '));
    return ce.call(this, t, ...a);
  };
})();
