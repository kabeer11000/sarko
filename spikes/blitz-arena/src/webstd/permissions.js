// navigator.permissions (Permissions) and navigator.storage (Storage Standard), of pages and
// workers. Evaluated when the realm's navigator is whole; __sarko_device_n: native ops
// (webstd/device.rs), taken by the last script that needs them.
(function () {
  'use strict';
  const g = globalThis, N = g.__sarko_device_n, NP = Object.getPrototypeOf(g.navigator);
  const iface = (name, parent) => {
    const C = { [name]: function () { throw new TypeError('Illegal constructor'); } }[name];
    if (parent) { Object.setPrototypeOf(C.prototype, parent.prototype); Object.setPrototypeOf(C, parent); }
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(g, name, { value: C, writable: true, configurable: true });
    return C;
  };
  const getters = (o, map) => { for (const [k, f] of Object.entries(map)) Object.defineProperty(o, k, { get: { [k]: f }[k], enumerable: true, configurable: true }); };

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
  getters(NP, { permissions() { return permissions; } });

  // StorageManager ([SecureContext]): this origin's stored bytes and the disk-share quota.
  if (g.isSecureContext) {
    const StorageManager = iface('StorageManager');
    Object.assign(StorageManager.prototype, {
      estimate() { const [usage, quota] = N(1212, g.location.href); return Promise.resolve({ quota, usage, usageDetails: {} }); },
      persisted() { return Promise.resolve(false); },
      persist() { return Promise.resolve(false); }, // no prompt to grant it
    });
    const storage = Object.create(StorageManager.prototype);
    getters(NP, { storage() { return storage; } });
  } else delete NP.storage;
})();
