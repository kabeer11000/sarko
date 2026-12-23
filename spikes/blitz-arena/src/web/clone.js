// Structured clone over JSON (postMessage to/from workers, IndexedDB values): tagged objects
// carry Date, binary data, Map/Set, Blob, BigInt, undefined and non-finite numbers.
// ponytail: no cycles or shared references (they throw / duplicate); a real serializer if a
// site needs them.
const T = '\u0001';
const bin = (u8) => { let s = ''; for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192)); return s; };
const unbin = (s) => { const u = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i) & 255; return u; };
function ser(v) {
  return JSON.stringify(v, function (k, x) {
    const raw = this[k];
    if (raw === undefined) return { [T]: 'u' };
    if (typeof raw === 'number' && !Number.isFinite(raw)) return { [T]: 'f', v: String(raw) };
    if (typeof raw === 'bigint') return { [T]: 'n', v: String(raw) };
    if (raw === null || typeof raw !== 'object') return x;
    if (raw instanceof Date) return { [T]: 'd', v: raw.getTime() };
    if (raw instanceof ArrayBuffer) return { [T]: 'ab', v: bin(new Uint8Array(raw)) };
    if (ArrayBuffer.isView(raw)) return { [T]: 'ta', t: raw.constructor.name, v: bin(new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength)) };
    if (raw instanceof Map) return { [T]: 'm', v: [...raw] };
    if (raw instanceof Set) return { [T]: 's', v: [...raw] };
    if (raw instanceof RegExp) return { [T]: 'r', v: raw.source, f: raw.flags };
    if (typeof Blob !== 'undefined' && raw instanceof Blob) return { [T]: 'b', v: raw._t !== undefined ? String(raw._t) : '', type: raw.type || '' };
    if (raw instanceof Error) return { [T]: 'e', name: raw.name, v: raw.message };
    return x;
  });
}
function de(s) {
  if (s === undefined || s === null || s === '') return undefined;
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
// MessagePort transfer between realms that share no heap (page <-> worker): the sender keeps
// the transferred port and relays what its partner posts; the receiver hands out one end of a
// new local channel whose other end relays back. Both sides route { p, d } by port id.
// `prefix` keeps the two sides' ids apart.
// ponytail: close() is not propagated and ports nested in relayed messages are not transferred.
function link(send, prefix) {
  const ports = new Map();
  let next = 0;
  const relay = (pid, port) => { ports.set(pid, port); port.addEventListener('message', (e) => send(ser({ p: pid, d: e.data }))); port.start(); };
  return {
    out: (list) => list.map((port) => { const pid = prefix + ++next; relay(pid, port); return pid; }),
    in: (pids) => (pids || []).map((pid) => { const ch = new MessageChannel(); relay(pid, ch.port1); return ch.port2; }),
    deliver: (pid, d) => { const port = ports.get(pid); if (port) port.postMessage(d); },
  };
}
// postMessage's transfer argument: a sequence or { transfer } (HTML StructuredSerializeOptions).
const transferList = (t) => Array.from(t === undefined || t === null ? [] : Symbol.iterator in Object(t) ? t : t.transfer || []);
return { ser, de, bin, unbin, clone: (v) => de(ser(v)), link, transferList };
