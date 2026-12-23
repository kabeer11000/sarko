// Web Crypto: crypto.getRandomValues, randomUUID, subtle.digest (natively: ops 56 random,
// 57 digest), CryptoKey and AES-GCM generateKey/importKey/exportKey (raw, jwk)/encrypt/decrypt
// (op 1220, webstd/crypto.rs); the other SubtleCrypto operations reject with NotSupportedError.
// Shared by pages (before webstd/dom.js) and workers (before web/worker.js), like
// webstd/encoding.js. Key bytes live in a CryptoKey's internal slot (this heap, so they
// hibernate with the tab).
(function (W) {
  const N = W.__sarko_webstd ? W.__sarko_webstd.N : W.__n;
  const OP = { random: 56, digest: 57, aesGcm: 1220 };
  const def = (o, k, d) => Object.defineProperty(o, k, Object.assign({ configurable: true }, d));
  const latin = (u8) => { let s = ''; for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192)); return s; };
  const unlatin = (s) => { const u = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i); return u; };
  const intArray = (a) => a instanceof Int8Array || a instanceof Uint8Array || a instanceof Uint8ClampedArray || a instanceof Int16Array || a instanceof Uint16Array || a instanceof Int32Array || a instanceof Uint32Array || (typeof BigInt64Array === 'function' && (a instanceof BigInt64Array || a instanceof BigUint64Array));
  const err = (name, msg) => new DOMException(msg, name);

  // CryptoKey: [[type]], [[extractable]], [[algorithm]], [[usages]] and the key bytes.
  const slots = new WeakMap();
  let minting = false;
  class CryptoKey {
    constructor() { if (!minting) throw new TypeError('Illegal constructor'); }
    get type() { return slot(this).type; }
    get extractable() { return slot(this).extractable; }
    get algorithm() { return slot(this).algorithm; }
    get usages() { return slot(this).usages; }
  }
  const slot = (k) => { const s = slots.get(k); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const mint = (s) => { minting = true; let k; try { k = new CryptoKey(); } finally { minting = false; } slots.set(k, s); return k; };
  const keySlot = (key) => { const s = slots.get(key); if (!s) throw new TypeError("parameter 'key' is not of type 'CryptoKey'."); return s; };

  // A native op's "NameError: message" throw as that DOMException.
  const native = (...a) => { try { return N(...a); } catch (e) { const m = /^(\w+Error): (.*)$/.exec(String((e && e.message) || e)); throw m ? err(m[1], m[2]) : e; } };
  // "Get a copy of the bytes held by the buffer source".
  const copy = (x, what) => {
    if (x instanceof ArrayBuffer) return new Uint8Array(x.slice(0));
    if (ArrayBuffer.isView(x)) return new Uint8Array(x.buffer.slice(x.byteOffset, x.byteOffset + x.byteLength));
    throw new TypeError(what + " is not of type '(ArrayBuffer or ArrayBufferView)'.");
  };
  // [EnforceRange] integer conversion.
  const enforce = (v, max, what) => { const n = Math.trunc(Number(v)); if (!Number.isFinite(n) || n < 0 || n > max) throw new TypeError(what + ' is outside the range [0, ' + max + '].'); return n; };
  const format = (f) => { f = String(f); if (!['raw', 'spki', 'pkcs8', 'jwk'].includes(f)) throw new TypeError("The provided value '" + f + "' is not a valid enum value of type KeyFormat."); return f; };

  // Algorithm normalization (WebCrypto 18.4): registered names per operation, case-insensitive.
  // ponytail: AES-GCM only (Instagram's login); add HMAC, AES-CBC, ECDSA... here with their ops.
  const REG = { encrypt: ['AES-GCM'], decrypt: ['AES-GCM'], generateKey: ['AES-GCM'], importKey: ['AES-GCM'], exportKey: ['AES-GCM'] };
  const normalize = (op, alg) => {
    if (typeof alg === 'string') alg = { name: alg };
    if (alg === null || (typeof alg !== 'object' && typeof alg !== 'function')) throw new TypeError('Algorithm: Not an object');
    if (alg.name === undefined) throw new TypeError('Algorithm: name: Missing or not a string');
    const up = String(alg.name).toUpperCase();
    const name = REG[op].find((n) => n === up);
    if (!name) throw err('NotSupportedError', 'Algorithm: Unrecognized name');
    return { name, alg };
  };

  // Key usages: valid enum values, allowed for the algorithm, not empty; kept in spec order.
  const ORDER = ['encrypt', 'decrypt', 'sign', 'verify', 'deriveKey', 'deriveBits', 'wrapKey', 'unwrapKey'];
  const AES_USAGES = ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'];
  const usageList = (u, allowed) => {
    if (u === null || typeof u !== 'object' || typeof u[Symbol.iterator] !== 'function') throw new TypeError("parameter 'keyUsages' is not iterable");
    const list = Array.from(u, String);
    for (const x of list) {
      if (!ORDER.includes(x)) throw new TypeError("The provided value '" + x + "' is not a valid enum value of type KeyUsage.");
      if (!allowed.includes(x)) throw err('SyntaxError', 'Cannot create a key using the specified key usages.');
    }
    if (!list.length) throw err('SyntaxError', 'Usages cannot be empty when creating a key.');
    return ORDER.filter((x) => list.includes(x));
  };

  // AES (WebCrypto 30): 128/256-bit keys; 192 rejects as in Chromium (ring has no AES-192).
  const aesBits = (bits, bad) => {
    if (bits !== 128 && bits !== 192 && bits !== 256) throw err(bad, 'AES key length must be 128, 192 or 256 bits');
    if (bits === 192) throw err('OperationError', '192-bit AES keys are not supported');
    return bits;
  };
  const aesKey = (name, raw, extractable, usages) => mint({ type: 'secret', extractable: !!extractable, algorithm: { name, length: raw.length * 8 }, usages, raw });
  const b64u = (u8) => btoa(latin(u8)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  const unb64u = (s) => { try { return unlatin(atob(String(s).replace(/-/g, '+').replace(/_/g, '/'))); } catch (e) { throw err('DataError', 'The JWK member "k" could not be base64url decoded'); } };
  const gcm = (enc, alg, key, data) => {
    const { name, alg: a } = normalize(enc ? 'encrypt' : 'decrypt', alg);
    if (a.iv === undefined) throw new TypeError('AesGcmParams: iv: Missing');
    const iv = copy(a.iv, 'AesGcmParams: iv');
    const ad = a.additionalData === undefined ? new Uint8Array(0) : copy(a.additionalData, 'AesGcmParams: additionalData');
    const tag = a.tagLength === undefined ? 128 : enforce(a.tagLength, 255, 'AesGcmParams: tagLength');
    const bytes = copy(data, 'parameter 3');
    const s = keySlot(key);
    if (s.algorithm.name !== name || !s.usages.includes(enc ? 'encrypt' : 'decrypt')) throw err('InvalidAccessError', 'The requested operation is not valid for the provided key');
    if (![32, 64, 96, 104, 112, 120, 128].includes(tag)) throw err('OperationError', 'The tag length is not valid');
    // ponytail: full tags only (ring); truncated ones need GHASH outside ring's AEAD API.
    if (tag !== 128) throw err('NotSupportedError', 'Only 128-bit AES-GCM tags are supported');
    if (!enc && bytes.length < 16) throw err('OperationError', 'The provided data is too small');
    return native(OP.aesGcm, enc ? 1 : 0, s.raw, iv, ad, bytes).buffer;
  };

  // Every method returns a promise; argument and algorithm errors reject it (WebCrypto 14.3).
  const later = (f) => function (...a) { try { return Promise.resolve(f(...a)); } catch (e) { return Promise.reject(e); } };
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
  const P = SubtleCrypto.prototype;
  for (const k of ['sign', 'verify', 'deriveKey', 'deriveBits', 'wrapKey', 'unwrapKey']) {
    P[k] = function () { return Promise.reject(new DOMException('SubtleCrypto.' + k + ' is not supported', 'NotSupportedError')); };
  }
  P.encrypt = later((alg, key, data) => gcm(true, alg, key, data));
  P.decrypt = later((alg, key, data) => gcm(false, alg, key, data));
  P.generateKey = later((alg, extractable, usages) => {
    const { name, alg: a } = normalize('generateKey', alg);
    if (a.length === undefined) throw new TypeError('AesKeyGenParams: length: Missing');
    const bits = aesBits(enforce(a.length, 65535, 'AesKeyGenParams: length'), 'OperationError');
    return aesKey(name, crypto.getRandomValues(new Uint8Array(bits / 8)), extractable, usageList(usages, AES_USAGES));
  });
  P.importKey = later((fmt, keyData, alg, extractable, usages) => {
    fmt = format(fmt);
    const jwk = fmt === 'jwk';
    if (jwk && (keyData === null || typeof keyData !== 'object' || keyData instanceof ArrayBuffer || ArrayBuffer.isView(keyData))) throw new TypeError('Key data must be an object for JWK import');
    const raw = jwk ? null : copy(keyData, 'parameter 2');
    const { name } = normalize('importKey', alg);
    const use = usageList(usages, AES_USAGES);
    if (fmt === 'raw') {
      aesBits(raw.length * 8, 'DataError');
      return aesKey(name, raw, extractable, use);
    }
    if (!jwk) throw err('NotSupportedError', 'Unsupported import key format for algorithm');
    const j = keyData;
    if (j.kty !== 'oct') throw err('DataError', 'The JWK "kty" member was not "oct"');
    if (typeof j.k !== 'string') throw err('DataError', 'The required JWK member "k" was missing');
    const k = unb64u(j.k);
    aesBits(k.length * 8, 'DataError');
    if (j.alg !== undefined && j.alg !== 'A' + k.length * 8 + 'GCM') throw err('DataError', 'The JWK "alg" member was inconsistent with that specified by the Web Crypto call');
    if (j.use !== undefined && j.use !== 'enc') throw err('DataError', 'The JWK "use" member was not "enc"');
    if (j.key_ops !== undefined && (!Array.isArray(j.key_ops) || use.some((u) => !j.key_ops.includes(u)))) throw err('DataError', 'The JWK "key_ops" member was inconsistent with that specified by the Web Crypto call.');
    if (j.ext === false && extractable) throw err('DataError', 'The JWK "ext" member was inconsistent with that specified by the Web Crypto call.');
    return aesKey(name, k, extractable, use);
  });
  P.exportKey = later((fmt, key) => {
    fmt = format(fmt);
    const s = keySlot(key);
    if (!s.extractable) throw err('InvalidAccessError', 'key is not extractable');
    if (fmt === 'raw') return s.raw.slice(0).buffer;
    if (fmt === 'jwk') return { alg: 'A' + s.raw.length * 8 + 'GCM', ext: true, k: b64u(s.raw), key_ops: s.usages.slice(), kty: 'oct' };
    throw err('NotSupportedError', 'Unsupported export key format for algorithm');
  });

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
  for (const C of [Crypto, SubtleCrypto, CryptoKey]) def(C.prototype, Symbol.toStringTag, { value: C.name });
  const subtle = new SubtleCrypto();
  def(Crypto.prototype, 'subtle', { get: () => subtle });
  const crypto = new Crypto();
  def(W, 'crypto', { get: () => crypto, enumerable: true });
  Object.assign(W, { Crypto, SubtleCrypto, CryptoKey });
})(globalThis);
