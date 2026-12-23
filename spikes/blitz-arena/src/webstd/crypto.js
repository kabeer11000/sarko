// Web Crypto: crypto.getRandomValues, randomUUID, subtle.digest (natively: ops 56 random,
// 57 digest); the other SubtleCrypto operations reject with NotSupportedError. Shared by pages
// (before webstd/dom.js) and workers (before web/worker.js), like webstd/encoding.js.
(function (W) {
  const N = W.__sarko_webstd ? W.__sarko_webstd.N : W.__n;
  const OP = { random: 56, digest: 57 };
  const def = (o, k, d) => Object.defineProperty(o, k, Object.assign({ configurable: true }, d));
  const latin = (u8) => { let s = ''; for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192)); return s; };
  const unlatin = (s) => { const u = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i); return u; };
  const intArray = (a) => a instanceof Int8Array || a instanceof Uint8Array || a instanceof Uint8ClampedArray || a instanceof Int16Array || a instanceof Uint16Array || a instanceof Int32Array || a instanceof Uint32Array || (typeof BigInt64Array === 'function' && (a instanceof BigInt64Array || a instanceof BigUint64Array));
  class SubtleCrypto {
    digest(alg, data) {
      try {
        const name = typeof alg === 'string' ? alg : alg && alg.name;
        const bytes = data instanceof ArrayBuffer ? new Uint8Array(data) : ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : null;
        if (!bytes) throw new TypeError("Failed to execute 'digest' on 'SubtleCrypto': parameter 2 is not of type 'ArrayBuffer or ArrayBufferView'.");
        let out;
        try { out = N(OP.digest, String(name), latin(bytes)); } catch (e) { throw new DOMException('Unrecognized name.', 'NotSupportedError'); }
        return Promise.resolve(unlatin(out).buffer);
      } catch (e) { return Promise.reject(e); }
    }
  }
  for (const k of ['encrypt', 'decrypt', 'sign', 'verify', 'generateKey', 'deriveKey', 'deriveBits', 'importKey', 'exportKey', 'wrapKey', 'unwrapKey']) {
    SubtleCrypto.prototype[k] = function () { return Promise.reject(new DOMException('SubtleCrypto.' + k + ' is not supported', 'NotSupportedError')); };
  }
  class Crypto {
    getRandomValues(a) {
      if (!intArray(a)) throw new DOMException("Failed to execute 'getRandomValues' on 'Crypto': The provided ArrayBufferView is of type '" + (a && a.constructor && a.constructor.name) + "', which is not an integer array type.", 'TypeMismatchError');
      if (a.byteLength > 65536) throw new DOMException("Failed to execute 'getRandomValues' on 'Crypto': The ArrayBufferView's byte length (" + a.byteLength + ') exceeds the number of bytes of entropy available via this API (65536).', 'QuotaExceededError');
      new Uint8Array(a.buffer, a.byteOffset, a.byteLength).set(unlatin(N(OP.random, a.byteLength)));
      return a;
    }
    randomUUID() {
      const b = this.getRandomValues(new Uint8Array(16));
      b[6] = (b[6] & 0x0f) | 0x40; b[8] = (b[8] & 0x3f) | 0x80;
      const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
      return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20);
    }
  }
  for (const C of [Crypto, SubtleCrypto]) def(C.prototype, Symbol.toStringTag, { value: C.name });
  const subtle = new SubtleCrypto();
  def(Crypto.prototype, 'subtle', { get: () => subtle });
  const crypto = new Crypto();
  def(W, 'crypto', { get: () => crypto, enumerable: true });
  Object.assign(W, { Crypto, SubtleCrypto, CryptoKey: W.CryptoKey || class CryptoKey {} });
})(globalThis);
