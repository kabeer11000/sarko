// Window and navigator members pages (and attestation scripts) expect from any browser:
// BarProp (HTML 7.2.2.1), screenX/screenY (CSSOM View 4), navigator.mediaDevices (Media Capture and Streams).
// (navigator.userActivation is html/popover.js's.) Values are what sarko really has: no capture devices, no permission grants yet.
// conform.js (after this) moves the navigator accessors onto Navigator.prototype.
(function () {
  'use strict';
  const g = globalThis;
  const iface = (name, parent) => {
    const C = { [name]: function () { throw new TypeError('Illegal constructor'); } }[name];
    if (parent) Object.setPrototypeOf(C.prototype, parent.prototype);
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(g, name, { value: C, writable: true, configurable: true, enumerable: false });
    return C;
  };
  const getters = (o, map) => { for (const [k, f] of Object.entries(map)) Object.defineProperty(o, k, { get: { [k]: f }[k], enumerable: true, configurable: true }); };
  const nav = g.navigator;

  // BarProp: a top-level browsing context shows its bars (no popup chrome modes here).
  const BarProp = iface('BarProp');
  getters(BarProp.prototype, { visible() { return true; } });
  for (const k of ['locationbar', 'menubar', 'personalbar', 'scrollbars', 'statusbar', 'toolbar']) {
    const bar = Object.create(BarProp.prototype);
    Object.defineProperty(g, k, { get: { [k]() { return bar; } }[k], set: { [k](v) { Object.defineProperty(g, k, { value: v, writable: true, configurable: true, enumerable: true }); } }[k], enumerable: true, configurable: true });
  }

  // screenX/screenY (and the screenLeft/screenTop aliases): the window's position on the screen.
  // ponytail: 0 (the shell does not report its position); add a native op when it does.
  for (const k of ['screenX', 'screenY', 'screenLeft', 'screenTop']) {
    if (!Object.getOwnPropertyDescriptor(g, k)) Object.defineProperty(g, k, { get: { [k]() { return 0; } }[k], set: { [k](v) { Object.defineProperty(g, k, { value: v, writable: true, configurable: true, enumerable: true }); } }[k], enumerable: true, configurable: true });
  }

  // Window and document members pages call without testing for them. print: no printing yet,
  // so nothing is printed. stop: ponytail: loads go on; abort them when the engine can.
  const own = (o, k, value) => { if (!(k in o)) Object.defineProperty(o, k, { value, writable: true, enumerable: true, configurable: true }); };
  own(g, 'print', function print() { console.warn('window.print: printing is not supported'); });
  own(g, 'stop', function stop() {});
  own(g, 'status', '');
  own(g, 'clientInformation', nav);
  own(g, 'webkitRequestAnimationFrame', g.requestAnimationFrame);
  own(g, 'webkitCancelAnimationFrame', g.cancelAnimationFrame);
  // ponytail: the time the document was made, not its Last-Modified header.
  const born = new Date(), two = (n) => String(n).padStart(2, '0');
  let design = 'off';
  const members = {
    get lastModified() { return `${two(born.getMonth() + 1)}/${two(born.getDate())}/${born.getFullYear()} ${two(born.getHours())}:${two(born.getMinutes())}:${two(born.getSeconds())}`; },
    get designMode() { return design; }, // read by isContentEditable (platform.js)
    set designMode(v) { v = String(v).toLowerCase(); if (v === 'on' || v === 'off') design = v; },
    get dir() { return this.documentElement ? this.documentElement.dir : ''; },
    set dir(v) { if (this.documentElement) this.documentElement.dir = v; },
    get prerendering() { return false; },
    get wasDiscarded() { return false; }, // hibernated tabs come back as they were
    get webkitHidden() { return this.hidden; },
    get webkitVisibilityState() { return this.visibilityState; },
  };
  for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(members))) if (!(k in document)) Object.defineProperty(document, k, d);

  // HTML 6.8 / 6.10: editing hints of every HTML element.
  const HP = g.HTMLElement.prototype;
  const [innerW, innerH] = ['innerWidth', 'innerHeight'].map((k) => Object.getOwnPropertyDescriptor(g, k).get); // pages may replace them
  const oneOf = (attr, values, missing, invalid = missing) => ({
    get() { const v = this.getAttribute(attr); if (v === null) return missing; const l = v.toLowerCase(); return values.includes(l) ? l : invalid; },
    set(v) { this.setAttribute(attr, v); },
  });
  const caps = { off: 'none', none: 'none', on: 'sentences', words: 'words', characters: 'characters', '': '' };
  const hints = {
    spellcheck: {
      get() { for (let e = this; e && e.getAttribute; e = e.parentElement) { const v = e.getAttribute('spellcheck'); if (v !== null && /^(true|false|)$/i.test(v)) return v.toLowerCase() !== 'false'; } return true; },
      set(v) { this.setAttribute('spellcheck', !!v); },
    },
    autocapitalize: { get() { const v = this.getAttribute('autocapitalize'); return v === null ? '' : caps[v.toLowerCase()] ?? 'sentences'; }, set(v) { this.setAttribute('autocapitalize', v); } },
    autocorrect: { get() { return (this.getAttribute('autocorrect') || '').toLowerCase() !== 'off'; }, set(v) { this.setAttribute('autocorrect', v ? 'on' : 'off'); } },
    inputMode: oneOf('inputmode', ['none', 'text', 'tel', 'url', 'email', 'numeric', 'decimal', 'search'], ''),
    enterKeyHint: oneOf('enterkeyhint', ['enter', 'done', 'go', 'next', 'previous', 'search', 'send'], ''),
    virtualKeyboardPolicy: oneOf('virtualkeyboardpolicy', ['auto', 'manual'], ''),
  };
  for (const k in hints) if (!(k in HP)) Object.defineProperty(HP, k, { ...hints[k], enumerable: true, configurable: true });
  own(g.Element.prototype, 'scrollIntoViewIfNeeded', function scrollIntoViewIfNeeded(center = true) {
    const r = this.getBoundingClientRect();
    if (r.top < 0 || r.left < 0 || r.bottom > innerH() || r.right > innerW()) this.scrollIntoView({ block: center ? 'center' : 'nearest', inline: center ? 'center' : 'nearest' });
  });

  // Notifications API (https://notifications.spec.whatwg.org/), secure contexts only.
  // ponytail: sarko has no permission prompt yet, so the permission stays "default"
  // (requestPermission resolves as if the prompt was dismissed) and every notification fails
  // with an error event, as the spec's "show steps" require without permission. The upgrade
  // is a shell prompt plus an OS toast, with the decision stored per origin.
  if (g.isSecureContext !== false && g.EventTarget) {
    const data = new WeakMap();
    const DIRS = ['auto', 'ltr', 'rtl'];
    const Notification = { Notification: class extends g.EventTarget {
      constructor(title, options) {
        if (!new.target) throw new TypeError("Failed to construct 'Notification': Please use the 'new' operator.");
        if (arguments.length < 1) throw new TypeError("Failed to construct 'Notification': 1 argument required, but only 0 present.");
        super();
        const o = options == null ? {} : options;
        if (typeof o !== 'object') throw new TypeError("Failed to construct 'Notification': The provided value is not of type 'NotificationOptions'.");
        const dir = o.dir === undefined ? 'auto' : String(o.dir);
        if (!DIRS.includes(dir)) throw new TypeError("Failed to construct 'Notification': The provided value '" + dir + "' is not a valid enum value of type NotificationDirection.");
        if (o.actions !== undefined && o.actions.length) throw new TypeError("Failed to construct 'Notification': Actions are only supported for persistent notifications shown using ServiceWorkerRegistration.showNotification().");
        const url = (v) => (v === undefined ? '' : new URL(String(v), document.baseURI).href);
        data.set(this, { title: String(title), dir, lang: o.lang === undefined ? '' : String(o.lang), body: o.body === undefined ? '' : String(o.body),
          tag: o.tag === undefined ? '' : String(o.tag), image: url(o.image), icon: url(o.icon), badge: url(o.badge), timestamp: o.timestamp === undefined ? Date.now() : Number(o.timestamp),
          renotify: !!o.renotify, silent: o.silent == null ? null : !!o.silent, requireInteraction: !!o.requireInteraction, data: o.data === undefined ? null : structuredClone(o.data) });
        if (data.get(this).renotify && !data.get(this).tag) throw new TypeError("Failed to construct 'Notification': Notifications which set the renotify flag must specify a non-empty tag.");
        // Not granted: queue an error event (show steps, step 1).
        setTimeout(() => this.dispatchEvent(new Event('error')), 0);
      }
      static get permission() { return 'default'; }
      static get maxActions() { return 2; }
      static requestPermission() {
        const callback = arguments[0], p = Promise.resolve('default');
        if (typeof callback === 'function') p.then((v) => callback(v));
        return p;
      }
      close() {}
    } }.Notification;
    const fields = ['title', 'dir', 'lang', 'body', 'tag', 'image', 'icon', 'badge', 'timestamp', 'renotify', 'silent', 'requireInteraction', 'data'];
    getters(Notification.prototype, Object.fromEntries(fields.map((k) => [k, function () { const d = data.get(this); if (!d) throw new TypeError('Illegal invocation'); return d[k]; }])));
    getters(Notification.prototype, { actions() { return []; }, vibrate() { return []; } });
    for (const k of ['permission', 'maxActions', 'requestPermission']) Object.defineProperty(Notification, k, { ...Object.getOwnPropertyDescriptor(Notification, k), enumerable: true });
    Object.defineProperty(Notification.prototype, 'close', { enumerable: true });
    Object.defineProperty(Notification.prototype, Symbol.toStringTag, { value: 'Notification', configurable: true });
    if (g.__sarko_handlers) g.__sarko_handlers(Notification.prototype, ['click', 'show', 'error', 'close']);
    Object.defineProperty(g, 'Notification', { value: Notification, writable: true, configurable: true, enumerable: false });
  }

  // Media Capture: sarko has no capture devices, so the list is empty and getUserMedia finds
  // nothing (secure contexts only, as the spec exposes it).
  if (g.isSecureContext !== false) {
    const MediaDevices = iface('MediaDevices', g.EventTarget);
    Object.assign(MediaDevices.prototype, {
      enumerateDevices() { return Promise.resolve([]); },
      getSupportedConstraints() { return {}; },
      getUserMedia() { return Promise.reject(new DOMException('Requested device not found', 'NotFoundError')); },
      getDisplayMedia() { return Promise.reject(new DOMException('Permission denied', 'NotAllowedError')); },
    });
    Object.defineProperty(MediaDevices.prototype, 'ondevicechange', { get() { return null; }, set(v) {}, enumerable: true, configurable: true });
    const devices = Object.create(MediaDevices.prototype);
    getters(nav, { mediaDevices() { return devices; } });
  }
})();
