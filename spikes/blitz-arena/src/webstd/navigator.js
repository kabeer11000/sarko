// Window and navigator members pages (and attestation scripts) expect from any browser:
// BarProp (HTML 7.2.2.1), screenX/screenY (CSSOM View 4), navigator.permissions (Permissions), navigator.mediaDevices (Media Capture and Streams).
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

  // Permissions: every powerful feature sarko knows starts at "prompt"; notifications follows
  // Notification.permission ("default" is "prompt").
  const PermissionStatus = iface('PermissionStatus', g.EventTarget);
  const Permissions = iface('Permissions');
  const names = ['geolocation', 'notifications', 'push', 'midi', 'camera', 'microphone', 'speaker-selection', 'clipboard-read', 'clipboard-write', 'persistent-storage',
    'storage-access', 'top-level-storage-access', 'screen-wake-lock', 'background-sync', 'accelerometer', 'gyroscope', 'magnetometer', 'local-fonts', 'display-capture', 'window-management'];
  const status = new WeakMap(); // PermissionStatus -> [state, name]
  getters(PermissionStatus.prototype, { state() { return (status.get(this) || [])[0]; }, name() { return (status.get(this) || [])[1]; } });
  Object.defineProperty(PermissionStatus.prototype, 'onchange', { get() { return null; }, set(v) {}, enumerable: true, configurable: true }); // states never change yet
  Permissions.prototype.query = { query(desc) {
    if (!desc || typeof desc !== 'object' || !('name' in desc)) return Promise.reject(new TypeError("Failed to execute 'query' on 'Permissions': required member name is undefined."));
    const name = String(desc.name);
    if (!names.includes(name)) return Promise.reject(new TypeError("Failed to execute 'query' on 'Permissions': The provided value '" + name + "' is not a valid enum value of type PermissionName."));
    let state = 'prompt';
    if (name === 'notifications' && g.Notification) state = g.Notification.permission === 'default' ? 'prompt' : g.Notification.permission;
    const s = Object.create(PermissionStatus.prototype);
    status.set(s, [state, name]);
    return Promise.resolve(s);
  } }.query;
  const permissions = Object.create(Permissions.prototype);
  getters(nav, { permissions() { return permissions; } });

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
