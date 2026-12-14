// JS environment conformance probe (tasks/js-engine.md, "BotGuard"): the checks attestation
// scripts typically make. Run in a page: PROBE_EVAL="$(cat envcheck.js)" browser --selftest --probe <url>.
// Prints one "ENV <name> <ok|BAD> <detail>" line per check to the console.
(function () {
  const out = [];
  const check = (name, fn) => {
    let ok = false, detail = '';
    try { const r = fn(); ok = r === true || (Array.isArray(r) && r[0] === true); detail = Array.isArray(r) ? String(r[1]) : (r === true ? '' : String(r)); }
    catch (e) { detail = 'threw ' + e; }
    out.push('ENV ' + name + ' ' + (ok ? 'ok' : 'BAD') + ' ' + detail.slice(0, 160));
  };
  const nat = (f, name) => {
    const s = Function.prototype.toString.call(f);
    return [/^function \w*\(\) \{\s*\[native code\]\s*\}$/.test(s), s.slice(0, 80)];
  };
  check('toString createElement', () => nat(document.createElement));
  check('toString getAttribute', () => nat(Element.prototype.getAttribute));
  check('toString addEventListener', () => nat(EventTarget.prototype.addEventListener));
  check('toString setTimeout', () => nat(setTimeout));
  check('toString fetch', () => nat(fetch));
  check('toString querySelector', () => nat(Document.prototype.querySelector || document.querySelector));
  check('toString of toString', () => nat(Function.prototype.toString));
  check('getter toString cookie', () => { const d = Object.getOwnPropertyDescriptor(Document.prototype, 'cookie'); return d && d.get ? nat(d.get) : [false, 'no accessor on Document.prototype']; });
  check('navigator.webdriver false', () => [navigator.webdriver === false, navigator.webdriver]);
  check('navigator.languages', () => [Array.isArray(navigator.languages) && navigator.languages.length > 0, JSON.stringify(navigator.languages)]);
  check('navigator.plugins', () => [typeof navigator.plugins === 'object' && navigator.plugins !== null && 'length' in navigator.plugins, String(navigator.plugins)]);
  check('navigator.hardwareConcurrency', () => [navigator.hardwareConcurrency > 0, navigator.hardwareConcurrency]);
  check('navigator.platform', () => [typeof navigator.platform === 'string' && navigator.platform.length > 0, navigator.platform]);
  check('navigator on prototype', () => { const d = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent'); return [!!(d && d.get) && !Object.getOwnPropertyDescriptor(navigator, 'userAgent'), d ? 'proto accessor' : 'missing']; });
  check('window === self === globalThis', () => window === self && window === globalThis && window.window === window);
  check('window instanceof Window', () => typeof Window === 'function' && window instanceof Window);
  check('document instanceof HTMLDocument', () => typeof HTMLDocument === 'function' && document instanceof HTMLDocument);
  check('Object.prototype.toString window', () => [Object.prototype.toString.call(window) === '[object Window]', Object.prototype.toString.call(window)]);
  check('Object.prototype.toString document', () => [Object.prototype.toString.call(document) === '[object HTMLDocument]', Object.prototype.toString.call(document)]);
  check('Object.prototype.toString navigator', () => [Object.prototype.toString.call(navigator) === '[object Navigator]', Object.prototype.toString.call(navigator)]);
  check('div toStringTag', () => { const s = Object.prototype.toString.call(document.createElement('div')); return [s === '[object HTMLDivElement]', s]; });
  check('no sarko globals enumerable', () => { const k = Object.keys(window).filter((n) => /^__|sarko/i.test(n)); return [k.length === 0, k.slice(0, 8).join(',')]; });
  check('Error().stack string', () => [typeof new Error('x').stack === 'string', (new Error('x').stack || '').split('\n')[0]]);
  check('performance.now monotonic', () => { const a = performance.now(), b = performance.now(); return [b >= a && a > 0, a]; });
  check('performance.timeOrigin', () => [typeof performance.timeOrigin === 'number' && performance.timeOrigin > 1e12, performance.timeOrigin]);
  check('Date.now ~ timeOrigin+now', () => { const d = Date.now() - (performance.timeOrigin + performance.now()); return [Math.abs(d) < 1000, d]; });
  check('canvas 2d', () => { const c = document.createElement('canvas'); const x = c.getContext && c.getContext('2d'); return [!!x, typeof x]; });
  check('canvas toDataURL', () => { const c = document.createElement('canvas'); c.width = 16; c.height = 16; const u = c.toDataURL(); return [typeof u === 'string' && u.startsWith('data:image/png'), String(u).slice(0, 30)]; });
  check('webgl null (absent is allowed)', () => { const c = document.createElement('canvas'); const g = c.getContext('webgl'); return [g === null, String(g)]; });
  check('iframe contentWindow', () => { const f = document.createElement('iframe'); document.body.appendChild(f); const w = f.contentWindow; f.remove(); return [!!w && typeof w.document === 'object', String(w)]; });
  check('document.createEvent', () => [typeof document.createEvent === 'function', '']);
  check('MutationObserver', () => typeof MutationObserver === 'function');
  check('crypto.getRandomValues', () => { const a = new Uint8Array(8); crypto.getRandomValues(a); return a.some((v) => v !== 0); });
  check('crypto.subtle', () => [typeof crypto.subtle === 'object' && crypto.subtle !== null, typeof crypto.subtle]);
  check('TextDecoder', () => new TextDecoder().decode(new Uint8Array([104, 105])) === 'hi');
  check('WebAssembly', () => [typeof WebAssembly === 'object', typeof WebAssembly]);
  check('screen props', () => [screen.width > 0 && screen.height > 0 && screen.colorDepth > 0, screen.width + 'x' + screen.height + ' ' + screen.colorDepth]);
  check('document.hidden/visibilityState', () => [document.visibilityState === 'visible' && document.hidden === false, document.visibilityState]);
  check('history/location', () => typeof history.pushState === 'function' && typeof location.href === 'string');
  check('requestAnimationFrame', () => typeof requestAnimationFrame === 'function');
  check('getComputedStyle', () => typeof getComputedStyle(document.body).getPropertyValue === 'function');
  check('Intl.DateTimeFormat timeZone', () => [typeof Intl === 'object' && !!Intl.DateTimeFormat().resolvedOptions().timeZone, typeof Intl === 'object' ? Intl.DateTimeFormat().resolvedOptions().timeZone : 'no Intl']);
  check('Function.prototype.toString on class method', () => { class A { m() { return 1; } } return Function.prototype.toString.call(A.prototype.m) === 'm() { return 1; }'; });
  check('Proxy/Reflect', () => typeof Proxy === 'function' && typeof Reflect === 'object');
  out.forEach((l) => console.log(l));
})();
