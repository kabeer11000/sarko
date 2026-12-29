// Structured clone as a string (https://html.spec.whatwg.org/#structuredserialize): postMessage
// across heaps (workers, frames) and IndexedDB values (saved to the profile). A record is
// V + JSON of a node tree: primitives as themselves (tagged when JSON cannot hold them), each
// object a node { t, ... } numbered in first-visit order, a repeated object { t: 'r', v: n },
// so cycles, shared references and views sharing one buffer survive. Binary data goes through
// `bin`: a Uint8Array copy (`clone`: same-heap copies of IndexedDB values, no JSON), base64 in a
// saved record, [offset, length] into the bytes beside a message (`pack`, webstd/messaging.js).
// Records written before this format (no V prefix) still load through `deOld`.
const T = '\u0001';
const V = '\u0002';
const bin = (u8) => { let s = ''; for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192)); return s; };
const unbin = (s) => { const u = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i) & 255; return u; };
const cloneError = (what) => {
  const m = what + ' could not be cloned.';
  return typeof DOMException === 'function' ? new DOMException(m, 'DataCloneError') : Object.assign(new Error(m), { name: 'DataCloneError' });
};
const has = (C) => typeof globalThis[C] === 'function';
const errorNames = ['Error', 'EvalError', 'RangeError', 'ReferenceError', 'SyntaxError', 'TypeError', 'URIError'];
// Tags of objects the spec refuses (platform objects without serialization steps and the like).
const refused = new Set(['MessagePort', 'SharedArrayBuffer', 'Promise', 'WeakMap', 'WeakSet', 'WeakRef', 'FinalizationRegistry', 'Window', 'Generator', 'AsyncGenerator',
  'Navigator', 'WorkerNavigator', 'Location', 'WorkerLocation', 'DedicatedWorkerGlobalScope', 'SharedWorkerGlobalScope', 'Worker', 'SharedWorker', 'MessageChannel',
  'BroadcastChannel', 'Storage', 'History', 'Screen', 'Performance', 'Crypto', 'SubtleCrypto', 'Request', 'Response', 'Headers', 'ReadableStream', 'WritableStream', 'TransformStream', 'WebSocket', 'XMLHttpRequest']);
const native64 = typeof Uint8Array.fromBase64 === 'function';
const b64 = (u8) => (native64 ? u8.toBase64() : btoa(bin(u8))), unb64 = (s) => (native64 ? Uint8Array.fromBase64(s) : unbin(atob(s)));
const fields = (x, enc) => { const o = []; for (const k of Object.keys(x)) o.push(k, enc(x[k])); return o; };
// `ports`: the MessagePorts transferred with the value; it may refer to them.
function tree(v, bin = (u8) => u8.slice(), ports = undefined) {
  const ids = new Map();
  function enc(x) {
    switch (typeof x) {
      case 'string': case 'boolean': return x;
      case 'number': return Number.isFinite(x) && !Object.is(x, -0) ? x : { t: 'f', v: Object.is(x, -0) ? '-0' : String(x) };
      case 'undefined': return { t: 'u' };
      case 'bigint': return { t: 'n', v: String(x) };
      case 'function': throw cloneError(String(x).slice(0, 40));
      case 'symbol': throw cloneError(String(x));
    }
    if (x === null) return null;
    if (ids.has(x)) return { t: 'r', v: ids.get(x) };
    ids.set(x, ids.size);
    const tag = Object.prototype.toString.call(x).slice(8, -1);
    if (Array.isArray(x)) return { t: 'a', n: x.length, v: fields(x, enc) };
    if (x instanceof Date) return { t: 'd', v: String(x.getTime()) };
    if (x instanceof RegExp) return { t: 'x', v: x.source, f: x.flags };
    if (x instanceof Boolean) return { t: 'B', v: x.valueOf() };
    if (x instanceof Number) return { t: 'N', v: enc(x.valueOf()) };
    if (x instanceof String) return { t: 'S', v: x.valueOf() };
    if (typeof BigInt === 'function' && tag === 'BigInt') return { t: 'Z', v: String(x.valueOf()) };
    if (x instanceof ArrayBuffer && x.detached) throw cloneError('A detached ArrayBuffer');
    if (x instanceof ArrayBuffer) return { t: 'ab', v: bin(new Uint8Array(x)), m: x.resizable ? x.maxByteLength : undefined };
    if (ArrayBuffer.isView(x)) return { t: 'ta', c: tag, b: enc(x.buffer), o: x.byteOffset, l: x instanceof DataView ? x.byteLength : x.length };
    if (x instanceof Map) { const o = []; for (const [k, y] of x) o.push(enc(k), enc(y)); return { t: 'm', v: o }; }
    if (x instanceof Set) { const o = []; for (const y of x) o.push(enc(y)); return { t: 's', v: o }; }
    if (has('File') && x instanceof File) return { t: 'F', v: bin(x._b), type: x.type, name: x.name, lm: x.lastModified };
    if (has('Blob') && x instanceof Blob) return { t: 'b', v: bin(x._b), type: x.type };
    if (has('FileList') && x instanceof FileList) return { t: 'FL', v: Array.from(x, enc) };
    if (has('DOMException') && x instanceof DOMException) return { t: 'X', name: x.name, v: x.message };
    if (tag === 'ImageData') return { t: 'i', w: x.width, h: x.height, v: enc(x.data) };
    if (x instanceof Error) {
      const name = errorNames.includes(x.name) ? x.name : 'Error';
      const msg = Object.prototype.hasOwnProperty.call(x, 'message') ? String(x.message) : undefined;
      return { t: 'e', name, v: msg, s: typeof x.stack === 'string' ? x.stack : undefined };
    }
    const port = ports ? ports.indexOf(x) : -1;
    if (port >= 0) return { t: 'P', v: port };
    if (refused.has(tag) || (has('Node') && x instanceof Node) || (has('Event') && x instanceof Event)) throw cloneError(tag);
    return { t: 'o', v: fields(x, enc) };
  }
  return enc(v);
}
const json = (v) => JSON.stringify(tree(v, b64));
// A message: { s: JSON, bytes: every binary part joined (undefined: none) }.
function pack(v, ports) {
  const parts = [];
  let n = 0;
  const s = JSON.stringify(tree(v, (u8) => { const at = [n, u8.length]; if (u8.length) parts.push(u8); n += u8.length; return at; }, ports));
  if (parts.length < 2) return { s, bytes: parts[0] };
  const bytes = new Uint8Array(n);
  n = 0;
  for (const p of parts) { bytes.set(p, n); n += p.length; }
  return { s, bytes };
}
const unpack = (s, bytes, ports) => untree(JSON.parse(s), bytes, ports);
function de(s) {
  if (s === undefined || s === null || s === '') return undefined;
  if (s[0] !== V) return deOld(s);
  return untree(JSON.parse(s.slice(1)));
}
function untree(root, bytes = undefined, ports = undefined) {
  const objs = [];
  // One part that is all the bytes: their buffer as it is, no copy.
  const bytesOf = (v) => (typeof v === 'string' ? unb64(v) : !Array.isArray(v) ? v : !v[1] ? new Uint8Array(0) : v[1] === bytes.length ? bytes : bytes.slice(v[0], v[0] + v[1]));
  // A key named __proto__ is data, not the prototype (CreateDataProperty).
  const fill = (o, f) => {
    for (let i = 0; i < f.length; i += 2) {
      if (f[i] === '__proto__') Object.defineProperty(o, f[i], { value: dec(f[i + 1]), writable: true, enumerable: true, configurable: true });
      else o[f[i]] = dec(f[i + 1]);
    }
    return o;
  };
  function dec(x) {
    if (x === null || typeof x !== 'object') return x;
    switch (x.t) {
      case 'u': return undefined;
      case 'f': return x.v === '-0' ? -0 : Number(x.v);
      case 'n': return BigInt(x.v);
      case 'r': return objs[x.v];
    }
    const slot = objs.push(undefined) - 1;
    const keep = (o) => (objs[slot] = o);
    switch (x.t) {
      case 'a': { const a = keep(new Array(x.n)); return fill(a, x.v); }
      case 'o': return fill(keep({}), x.v);
      case 'd': return keep(new Date(Number(x.v)));
      case 'x': return keep(new RegExp(x.v, x.f));
      case 'B': return keep(new Boolean(x.v));
      case 'N': return keep(new Number(dec(x.v)));
      case 'S': return keep(new String(x.v));
      case 'Z': return keep(Object(BigInt(x.v)));
      case 'ab': {
        const b = bytesOf(x.v);
        if (x.m === undefined) return keep(b.buffer);
        const buf = keep(new ArrayBuffer(b.length, { maxByteLength: x.m }));
        new Uint8Array(buf).set(b);
        return buf;
      }
      case 'i': return keep(new ImageData(dec(x.v), x.w, x.h));
      case 'P': return keep(ports[x.v]);
      case 'ta': {
        const buf = dec(x.b);
        const C = globalThis[x.c];
        return keep(x.c === 'DataView' ? new DataView(buf, x.o, x.l) : new C(buf, x.o, x.l));
      }
      case 'm': { const m = keep(new Map()); for (let i = 0; i < x.v.length; i += 2) m.set(dec(x.v[i]), dec(x.v[i + 1])); return m; }
      case 's': { const m = keep(new Set()); for (const y of x.v) m.add(dec(y)); return m; }
      case 'F': return keep(has('File') ? new File([bytesOf(x.v)], x.name, { type: x.type, lastModified: x.lm }) : bytesOf(x.v));
      case 'b': return keep(has('Blob') ? new Blob([bytesOf(x.v)], { type: x.type }) : bytesOf(x.v));
      case 'FL': { const a = x.v.map(dec); return keep(has('FileList') ? new FileList(a) : a); }
      case 'X': return keep(has('DOMException') ? new DOMException(x.v, x.name) : new Error(x.v));
      case 'e': {
        const C = globalThis[x.name] || Error;
        const e = x.v === undefined ? new C() : new C(x.v);
        if (x.s !== undefined) Object.defineProperty(e, 'stack', { value: x.s, writable: true, configurable: true });
        return keep(e);
      }
    }
    throw cloneError('record node ' + x.t);
  }
  return dec(root);
}
// Records saved before the V format (IndexedDB data in existing profiles).
function deOld(s) {
  return JSON.parse(s, (k, x) => {
    if (!x || typeof x !== 'object' || !(T in x)) return x;
    switch (x[T]) {
      case 'u': return undefined;
      case 'f': return Number(x.v);
      case 'n': return typeof BigInt === 'function' ? BigInt(x.v) : Number(x.v);
      case 'd': return new Date(x.v);
      case 'ab': return unbin(x.v).buffer;
      case 'ta': { const u = unbin(x.v); const C = globalThis[x.t]; return C && C !== Uint8Array && C.BYTES_PER_ELEMENT ? new C(u.buffer, 0, u.length / C.BYTES_PER_ELEMENT) : C === DataView ? new DataView(u.buffer) : u; }
      case 'm': return new Map(x.v);
      case 's': return new Set(x.v);
      case 'r': return new RegExp(x.v, x.f);
      case 'b': return typeof Blob !== 'undefined' ? new Blob([x.v], { type: x.type }) : x.v;
      case 'e': { const e = new Error(x.v); e.name = x.name; return e; }
    }
    return x;
  });
}
// postMessage's transfer argument: a sequence, or (unless `seq`) StructuredSerializeOptions,
// converted as WebIDL does: an object that is no iterable, or another type, is a TypeError.
const transferList = (t, seq = false) => {
  if (t === undefined || (t === null && !seq)) return [];
  const list = seq || (Object(t) === t && t[Symbol.iterator] != null) ? t : Object(t) === t ? t.transfer : 1;
  if (list === undefined) return [];
  if (Object(list) !== list || list[Symbol.iterator] == null) throw new TypeError('The transfer list is not a sequence.');
  return Array.from(list);
};
// json / unjson: one record as JSON text / its parsed tree (IndexedDB files embed records).
return { de, json, unjson: (x) => untree(x), pack, unpack, bin, unbin, clone: (v) => untree(tree(v)), transferList, refused };
