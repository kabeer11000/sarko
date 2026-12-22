// Property surface of the web API objects bot-detection scripts read (reCAPTCHA, YouTube
// integrity): every property name on each object's prototype chain. Run through probe.mjs in
// sarko and Edge and diff the two outputs (tools/compat/surface-diff.mjs).
(() => {
  const names = (o) => {
    const s = new Set();
    for (let p = o; p && p !== Object.prototype; p = Object.getPrototypeOf(p)) {
      for (const k of Object.getOwnPropertyNames(p)) s.add(k);
    }
    return [...s].sort();
  };
  const c2 = document.createElement('canvas');
  const c3 = document.createElement('canvas');
  const out = {
    window: names(window).filter((k) => !/^\d+$/.test(k)),
    document: names(document),
    navigator: names(navigator),
    screen: names(screen),
    performance: names(performance),
    history: names(history),
    location: names(location),
    div: names(document.createElement('div')),
    iframe: names(document.createElement('iframe')),
    input: names(document.createElement('input')),
    canvas: names(c2),
    ctx2d: names(c2.getContext('2d') || {}),
    webgl: names(c3.getContext('webgl') || {}),
    mouseEvent: names(new MouseEvent('click')),
    pointerEvent: window.PointerEvent ? names(new PointerEvent('pointerdown')) : [],
    keyboardEvent: names(new KeyboardEvent('keydown')),
    touchEvent: window.TouchEvent ? names(new TouchEvent('touchstart')) : [],
    crypto: names(crypto),
    subtle: crypto.subtle ? names(crypto.subtle) : [],
    localStorage: names(Storage.prototype),
    plugins: names(navigator.plugins || {}),
    mimeTypes: names(navigator.mimeTypes || {}),
    userAgentData: navigator.userAgentData ? names(navigator.userAgentData) : [],
    connection: navigator.connection ? names(navigator.connection) : [],
    intl: names(Intl),
    math: names(Math),
    error: names(new Error('x')),
  };
  return out;
})()
