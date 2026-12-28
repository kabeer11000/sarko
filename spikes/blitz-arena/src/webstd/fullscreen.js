// Fullscreen API (https://fullscreen.spec.whatwg.org/): Element.requestFullscreen,
// document.exitFullscreen / fullscreenElement / fullscreenEnabled, fullscreenchange and
// fullscreenerror, the webkit-prefixed aliases Chromium keeps, and Escape to exit. The
// element's fullscreen flag (`:fullscreen`, sized by the UA sheet) is native: op 1200.
// ponytail: fullscreen fills the tab's viewport, not the monitor (the shell does not switch
// its window yet), and there is no top layer (the UA sheet uses a maximal z-index).
(function () {
  'use strict';
  const g = globalThis;
  const N = g.__sarko_fullscreen_native;
  delete g.__sarko_fullscreen_native;
  if (typeof N !== 'function' || !g.Element || !g.Document) return;
  const SET = 1200;
  const stack = []; // the document's fullscreen element stack (top = fullscreenElement)
  const active = () => { const ua = g.navigator && g.navigator.userActivation; return !ua || ua.isActive; };
  const fire = (target, type) => {
    for (const t of [type, 'webkit' + type]) {
      const e = new Event(t, { bubbles: true, composed: true });
      (target.isConnected ? target : document).dispatchEvent(e);
    }
  };
  const flag = (el, on) => { if (el && el.__sarko_id !== undefined) N(SET, el.__sarko_id, on ? 1 : 0); };

  function requestFullscreen(options = undefined) {
    const el = this;
    if (!(el instanceof Element)) return Promise.reject(new TypeError('Illegal invocation'));
    return new Promise((resolve, reject) => {
      // HTML "fullscreen element ready check" and the user activation requirement.
      const ok = el instanceof Element && el.isConnected && el.ownerDocument === document && el.localName !== 'dialog' && active();
      setTimeout(() => {
        if (!ok) {
          fire(el, 'fullscreenerror');
          reject(new TypeError(el.isConnected === false ? 'Element is not connected' : 'Permissions check failed'));
          return;
        }
        if (stack[stack.length - 1] !== el) {
          flag(stack[stack.length - 1], false);
          const i = stack.indexOf(el);
          if (i >= 0) stack.splice(i, 1);
          stack.push(el);
          flag(el, true);
          fire(el, 'fullscreenchange');
        }
        resolve();
      }, 0);
    });
  }
  function exitFullscreen() {
    return new Promise((resolve, reject) => {
      if (!stack.length) { reject(new TypeError('Document not active')); return; }
      setTimeout(() => {
        // Fully exit: every element leaves fullscreen, one fullscreenchange per element.
        const left = stack.splice(0).reverse();
        for (const el of left) flag(el, false);
        for (const el of left) fire(el, 'fullscreenchange');
        resolve();
      }, 0);
    });
  }
  const def = (o, k, d) => Object.defineProperty(o, k, Object.assign({ enumerable: true, configurable: true }, d));
  const E = g.Element.prototype, D = g.Document.prototype;
  def(E, 'requestFullscreen', { value: requestFullscreen, writable: true });
  def(E, 'webkitRequestFullscreen', { value: requestFullscreen, writable: true });
  def(E, 'webkitRequestFullScreen', { value: requestFullscreen, writable: true });
  const element = () => { const el = stack[stack.length - 1]; return el && el.isConnected ? el : null; };
  def(D, 'exitFullscreen', { value: exitFullscreen, writable: true });
  def(D, 'webkitExitFullscreen', { value: exitFullscreen, writable: true });
  def(D, 'webkitCancelFullScreen', { value: exitFullscreen, writable: true });
  def(D, 'fullscreenEnabled', { get: { fullscreenEnabled() { return true; } }.fullscreenEnabled });
  def(D, 'webkitFullscreenEnabled', { get: { webkitFullscreenEnabled() { return true; } }.webkitFullscreenEnabled });
  def(D, 'fullscreenElement', { get: { fullscreenElement() { return element(); } }.fullscreenElement });
  def(D, 'webkitFullscreenElement', { get: { webkitFullscreenElement() { return element(); } }.webkitFullscreenElement });
  def(D, 'webkitCurrentFullScreenElement', { get: { webkitCurrentFullScreenElement() { return element(); } }.webkitCurrentFullScreenElement });
  def(D, 'fullscreen', { get: { fullscreen() { return !!element(); } }.fullscreen });
  def(D, 'webkitIsFullScreen', { get: { webkitIsFullScreen() { return !!element(); } }.webkitIsFullScreen });
  if (g.__sarko_handlers) {
    g.__sarko_handlers(E, ['fullscreenchange', 'fullscreenerror']);
    g.__sarko_handlers(D, ['fullscreenchange', 'fullscreenerror']);
  }
  // The user agent exits fullscreen on Escape.
  g.addEventListener('keydown', (e) => { if (e.isTrusted && e.key === 'Escape' && stack.length) exitFullscreen().catch(() => {}); }, true);
})();
