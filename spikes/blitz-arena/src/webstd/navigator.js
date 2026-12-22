// Window and navigator members pages (and attestation scripts) expect from any browser:
// BarProp (HTML 7.2.2.1), screenX/screenY (CSSOM View 4), navigator.userActivation (HTML 6.4.3),
// navigator.permissions (Permissions), navigator.mediaDevices (Media Capture and Streams).
// Values are what sarko really has: no capture devices, no permission grants yet.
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

  // User activation (HTML 6.4.3): sticky once any activation-triggering input event arrives,
  // transient for 5 s after the last one (Chromium's transient activation duration).
  const UserActivation = iface('UserActivation');
  let last = -Infinity;
  const activate = (e) => {
    if (!e.isTrusted) return;
    if (e.type === 'keydown' && (e.key === 'Escape' || /^(Shift|Control|Alt|Meta|CapsLock|NumLock|ScrollLock|Fn|OS)$/.test(e.key))) return;
    if (e.type === 'pointerdown' && e.pointerType && e.pointerType !== 'mouse') return;
    if (e.type === 'pointerup' && (!e.pointerType || e.pointerType === 'mouse')) return;
    last = performance.now();
  };
  for (const t of ['keydown', 'mousedown', 'pointerdown', 'pointerup', 'touchend']) g.addEventListener(t, activate, { capture: true, passive: true });
  getters(UserActivation.prototype, {
    hasBeenActive() { return last > -Infinity; },
    isActive() { return performance.now() - last < 5000; },
  });
  const activation = Object.create(UserActivation.prototype);
  getters(nav, { userActivation() { return activation; } });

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
