// Device and storage APIs on navigator (recaptcha stream, tasks/recaptcha.md), every value
// sarko's real state: javaEnabled (HTML: always false), getGamepads (no gamepad API devices
// connected), geolocation (no permission prompt exists, so a request ends as a dismissed one:
// PERMISSION_DENIED), storage (StorageManager: this origin's stored bytes and the disk-share
// quota, webstd/device.rs), getBattery (the OS power status), credentials (no credential
// types: get() finds none), mediaCapabilities (answered from what the media stack decodes).
// Runs after conform.js, so members go onto Navigator.prototype as WebIDL lays them out.
(function () {
  'use strict';
  const W = globalThis;
  const N = W.__sarko_device_n; // native ops (jsdom.rs keeps the handle for this script)
  delete W.__sarko_device_n;
  const NP = Object.getPrototypeOf(W.navigator);
  const secure = () => W.isSecureContext;
  const illegal = function () { throw new TypeError('Illegal constructor'); };
  const iface = (name, parent) => {
    const C = { [name]: function () { illegal(); } }[name];
    if (parent) { Object.setPrototypeOf(C.prototype, parent.prototype); Object.setPrototypeOf(C, parent); }
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(W, name, { value: C, writable: true, configurable: true });
    return C;
  };
  const S = new WeakMap(); // object -> internal slots (no own properties, as on platform objects)
  const make = (C, slots) => { const o = Object.create(C.prototype); S.set(o, slots); return o; };
  const slot = (o) => { const s = S.get(o); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const attrs = (C, names) => { for (const k of names) Object.defineProperty(C.prototype, k, { get: Object.getOwnPropertyDescriptor({ get [k]() { return slot(this)[k]; } }, k).get, enumerable: true, configurable: true }); };
  const op = (o, name, f, length) => { Object.defineProperty(o, name, { value: { [name](...a) { return f.apply(this, a); } }[name], writable: true, enumerable: true, configurable: true }); Object.defineProperty(o[name], 'length', { value: length || 0 }); };
  const getter = (o, name, f) => Object.defineProperty(o, name, { get: Object.getOwnPropertyDescriptor({ get [name]() { return f(); } }, name).get, enumerable: true, configurable: true });
  const need = (got, n, what) => { if (got < n) throw new TypeError("Failed to execute '" + what + "': " + n + ' argument' + (n > 1 ? 's' : '') + ' required, but only ' + got + ' present.'); };
  const secureOnly = (name, f) => { if (secure()) f(); else delete NP[name]; };

  // ------------------------------------------------------------------ javaEnabled, gamepads
  op(NP, 'javaEnabled', () => false);
  op(NP, 'getGamepads', () => []); // spec: one entry per connected gamepad; none are

  // ------------------------------------------------------------------ geolocation
  const Geolocation = iface('Geolocation');
  const GeolocationPositionError = iface('GeolocationPositionError');
  iface('GeolocationPosition');
  iface('GeolocationCoordinates');
  for (const [k, v] of [['PERMISSION_DENIED', 1], ['POSITION_UNAVAILABLE', 2], ['TIMEOUT', 3]]) {
    Object.defineProperty(GeolocationPositionError, k, { value: v, enumerable: true });
    Object.defineProperty(GeolocationPositionError.prototype, k, { value: v, enumerable: true });
  }
  attrs(GeolocationPositionError, ['code', 'message']);
  let watches = 0;
  const deny = (error) => {
    if (typeof error !== 'function') return;
    const e = make(GeolocationPositionError, { code: 1, message: secure() ? 'User denied Geolocation' : 'Only secure origins are allowed' });
    setTimeout(() => error(e), 0);
  };
  const check = (success, what) => { if (typeof success !== 'function') throw new TypeError("Failed to execute '" + what + "' on 'Geolocation': The callback provided as parameter 1 is not a function."); };
  op(Geolocation.prototype, 'getCurrentPosition', function (success, error) { need(arguments.length, 1, 'getCurrentPosition'); check(success, 'getCurrentPosition'); deny(error); }, 1);
  op(Geolocation.prototype, 'watchPosition', function (success, error) { need(arguments.length, 1, 'watchPosition'); check(success, 'watchPosition'); deny(error); return ++watches; }, 1);
  op(Geolocation.prototype, 'clearWatch', function () { need(arguments.length, 1, 'clearWatch'); }, 1);
  const geolocation = make(Geolocation, {});
  getter(NP, 'geolocation', () => geolocation);

  // ------------------------------------------------------------------ storage ([SecureContext])
  const StorageManager = iface('StorageManager');
  const estimate = () => { const [usage, quota] = N(1212, location.href); return { quota, usage, usageDetails: {} }; };
  op(StorageManager.prototype, 'estimate', () => Promise.resolve(estimate()));
  op(StorageManager.prototype, 'persisted', () => Promise.resolve(false));
  op(StorageManager.prototype, 'persist', () => Promise.resolve(false)); // no prompt to grant it
  const storage = make(StorageManager, {});
  secureOnly('storage', () => getter(NP, 'storage', () => storage));

  // ------------------------------------------------------------------ battery ([SecureContext])
  const BatteryManager = iface('BatteryManager', W.EventTarget);
  attrs(BatteryManager, ['charging', 'chargingTime', 'dischargingTime', 'level']);
  for (const t of ['chargingchange', 'chargingtimechange', 'dischargingtimechange', 'levelchange']) {
    const k = 'on' + t;
    Object.defineProperty(BatteryManager.prototype, k, { get() { return slot(this)[k] || null; }, set(f) { const s = slot(this); if (s[k]) this.removeEventListener(t, s[k]); s[k] = typeof f === 'function' ? f : null; if (s[k]) this.addEventListener(t, s[k]); }, enumerable: true, configurable: true });
  }
  let battery = null;
  // ponytail: the values are read once, when the page first asks; no change events follow.
  secureOnly('getBattery', () => op(NP, 'getBattery', () => {
    if (!battery) {
      const [c, level, ct, dt] = N(1211);
      battery = make(BatteryManager, { charging: !!c, level, chargingTime: ct < 0 ? Infinity : ct, dischargingTime: dt < 0 ? Infinity : dt });
    }
    return Promise.resolve(battery);
  }));

  // ------------------------------------------------------------------ credentials ([SecureContext])
  const CredentialsContainer = iface('CredentialsContainer');
  iface('Credential');
  const unsupported = (what) => Promise.reject(new DOMException("Failed to execute '" + what + "' on 'CredentialsContainer': Only PasswordCredential, FederatedCredential, IdentityCredential and PublicKeyCredential are supported, and none of them is available.", 'NotSupportedError'));
  op(CredentialsContainer.prototype, 'get', () => Promise.resolve(null)); // no credential to return
  op(CredentialsContainer.prototype, 'store', function () { need(arguments.length, 1, 'store'); return unsupported('store'); }, 1);
  op(CredentialsContainer.prototype, 'create', () => unsupported('create'));
  op(CredentialsContainer.prototype, 'preventSilentAccess', () => Promise.resolve());
  const credentials = make(CredentialsContainer, {});
  secureOnly('credentials', () => getter(NP, 'credentials', () => credentials));

  // ------------------------------------------------------------------ mediaCapabilities
  const MediaCapabilities = iface('MediaCapabilities');
  const mime = /^[\w!#$&^.+-]+\/[\w!#$&^.+-]+(\s*;.*)?$/;
  const supports = (type, contentType) => {
    if (type === 'media-source') return !!(W.MediaSource && W.MediaSource.isTypeSupported(contentType));
    return document.createElement(/^audio\//i.test(contentType) ? 'audio' : 'video').canPlayType(contentType) !== '';
  };
  const configCheck = (c, what, types) => {
    if (!c || typeof c !== 'object') throw new TypeError("Failed to execute '" + what + "' on 'MediaCapabilities': parameter 1 is not of type 'MediaConfiguration'.");
    if (!types.includes(c.type)) throw new TypeError("Failed to execute '" + what + "' on 'MediaCapabilities': The provided value '" + c.type + "' is not a valid enum value.");
    if (!c.video && !c.audio) throw new TypeError("Failed to execute '" + what + "' on 'MediaCapabilities': The configuration dictionary has neither |video| nor |audio| specified.");
    for (const k of ['video', 'audio']) if (c[k] && !mime.test(String(c[k].contentType || ''))) throw new TypeError("Failed to execute '" + what + "' on 'MediaCapabilities': The provided " + k + ' contentType is not a valid MIME type.');
  };
  op(MediaCapabilities.prototype, 'decodingInfo', function (c) {
    try { configCheck(c, 'decodingInfo', ['file', 'media-source', 'webrtc']); } catch (e) { return Promise.reject(e); }
    const ok = c.type !== 'webrtc' && ['video', 'audio'].every((k) => !c[k] || supports(c.type, String(c[k].contentType)));
    // ponytail: smooth = supported, powerEfficient unknown (false) until the media stack reports
    // hardware decode per codec.
    return Promise.resolve({ supported: ok, smooth: ok, powerEfficient: false, configuration: c });
  }, 1);
  op(MediaCapabilities.prototype, 'encodingInfo', function (c) {
    try { configCheck(c, 'encodingInfo', ['record', 'webrtc']); } catch (e) { return Promise.reject(e); }
    return Promise.resolve({ supported: false, smooth: false, powerEfficient: false, configuration: c }); // no encoders
  }, 1);
  const mediaCapabilities = make(MediaCapabilities, {});
  getter(NP, 'mediaCapabilities', () => mediaCapabilities);
})();
