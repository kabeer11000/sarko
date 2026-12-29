// Messaging of every realm (HTML 9.3-9.5, 10.2): structuredClone, MessageChannel / MessagePort,
// BroadcastChannel, Worker, SharedWorker, a window's postMessage to itself. Body of
// function (N, OP, C, ENV), called by web.js (pages, frames) and web/worker.js. N = native
// dispatcher, OP = op table (web/mod.rs), C = clone codec (web/clone.js), ENV:
//   task(fn): queue a task; fire(target, ev): dispatch a trusted event;
//   on(proto, ...types): on<type> handler attributes; own(name, value): define on the global;
//   base(): the API base URL; uncaught(info): an error a Worker object's handlers left
//   unhandled; window: the global when it is a Window (postMessage, SharedWorker).
//
// A channel within a realm never leaves JS. A port sent elsewhere gets an engine id
// (web/messaging.rs), and so does its peer: both ends then send through the engine, which knows
// the realm holding each end. Messages from other realms arrive at __sarko_mail(id,
// "kind\nport ids\norigin\ndata"), their binary part through OP.msgBytes.
'use strict';
const need = (got, n, what, on) => { if (got < n) throw new TypeError("Failed to execute '" + what + "' on '" + on + "': " + n + ' argument required, but only ' + got + ' present.'); };
const cloneError = (m) => new DOMException(m, 'DataCloneError');
const tag = (K, name) => { Object.defineProperty(K.prototype, Symbol.toStringTag, { value: name, configurable: true }); ENV.own(name, K); };

// ---------------------------------------------------------------------------- ports
// State of a port: { port, other: the peer in this realm, id: the engine's id of this end (0:
// none), queue: [{ data, ports }], started, closed (also: moved away), scheduled }.
// It belongs to the port object of the moment: a transfer hands it to a new MessagePort.
const KEY = {};
const fresh = (port) => ({ port, other: null, id: 0, queue: [], started: false, closed: false, scheduled: false });
let st, put;
// ponytail: ports entangled across realms stay here until closed; weak references if pages churn them.
const held = new Map(); // engine id -> port
class MessagePort extends EventTarget {
  #s;
  constructor() { super(); if (arguments[0] !== KEY) throw new TypeError('Illegal constructor'); this.#s = fresh(this); }
  static { st = (p) => p.#s; put = (p, s) => { p.#s = s; s.port = p; }; }
  postMessage(message, transfer = undefined) {
    need(arguments.length, 1, 'postMessage', 'MessagePort');
    const t = transferable(transfer);
    if (t.ports.includes(this)) throw cloneError('Port at index ' + t.ports.indexOf(this) + ' contains the source port.');
    if (this.#s.id) return send(t, message, (s, ids, bytes) => N(OP.portPost, this.#s.id, s, ids, bytes));
    const m = move(t, message), to = this.#s.other; // read after the clone: its getters run code
    if (!to || t.ports.includes(to)) return; // sent through itself: nobody can receive it
    st(to).queue.push(m);
    pump(st(to));
  }
  start() { begin(this); }
  close() {
    const s = this.#s;
    if (s.closed) return;
    s.closed = true;
    if (s.id) { held.delete(s.id); N(OP.portClose, s.id); }
    else if (s.other) s.other = st(s.other).other = null; // no event at the other end (WPT message-channels/historical)
  }
}
ENV.on(MessagePort.prototype, 'message', 'messageerror');
{
  // Setting onmessage starts the port (HTML 9.4.4).
  const d = Object.getOwnPropertyDescriptor(MessagePort.prototype, 'onmessage');
  Object.defineProperty(MessagePort.prototype, 'onmessage', { ...d, set: { onmessage(f) { d.set.call(this, f); begin(this); } }.onmessage });
}
const begin = (port) => { const s = st(port); if (!s.started) { s.started = true; pump(s); } };
// Each message is its own task.
const pump = (s) => {
  if (!s.started || s.scheduled || !s.queue.length) return;
  s.scheduled = true;
  ENV.task(() => {
    s.scheduled = false;
    const m = s.queue.shift();
    pump(s); // the next one, also when this one's handler throws
    if (m) deliver(s.port, m);
  });
};
const deliver = (target, m, origin = '', source = null) => {
  const ev = m.bad ? new MessageEvent('messageerror', { origin, source }) : new MessageEvent('message', { data: m.data, ports: m.ports, origin, source });
  // An init dictionary's undefined is its default, null; a message can be undefined.
  if (m.data === undefined && !m.bad) Object.defineProperty(ev, 'data', { value: undefined, writable: true, enumerable: true, configurable: true });
  ENV.fire(target, ev);
};
class MessageChannel {
  constructor() {
    const a = new MessagePort(KEY), b = new MessagePort(KEY);
    st(a).other = b; st(b).other = a;
    Object.defineProperty(this, 'port1', { value: a, enumerable: true });
    Object.defineProperty(this, 'port2', { value: b, enumerable: true });
  }
}
tag(MessagePort, 'MessagePort');
tag(MessageChannel, 'MessageChannel');

// ---------------------------------------------------------------------------- transfer
const NONE = { ports: [], buffers: [] };
// The transfer argument checked (StructuredSerializeWithTransfer steps 1-2): its kinds apart. Detached
// ones are refused once the message is serialized (step 5), whose getters may throw first.
// seq: `arg` can only be the sequence (window.postMessage's third argument).
const transferable = (arg, seq = false) => {
  const list = C.transferList(arg, seq);
  if (!list.length) return NONE;
  if (new Set(list).size !== list.length) throw cloneError('Duplicate object in the transfer list.');
  const t = { ports: [], buffers: [] };
  for (const x of list) {
    if (x instanceof MessagePort) t.ports.push(x);
    // An ImageBitmap cannot be moved yet: refused like a buffer that cannot, after serializing.
    else if (x instanceof ArrayBuffer || Object.prototype.toString.call(x) === '[object ImageBitmap]') t.buffers.push(x);
    else throw cloneError('Value in the transfer list is not transferable.');
  }
  return t;
};
const detach = (b) => { if (b.detached) throw cloneError('An ArrayBuffer in the transfer list is detached.'); try { return b.transfer(); } catch (e) { throw cloneError('An ArrayBuffer could not be detached.'); } };
// A message for another realm: `post(json, port ids, bytes)` once it is serialized and every
// buffer of the list is detached: a buffer that cannot be stops the message.
function send(t, message, post) {
  let { s, bytes } = C.pack(message, t.ports);
  if (t.ports.some((p) => st(p).closed)) throw cloneError('A MessagePort in the transfer list is detached.');
  for (const b of t.buffers) {
    // One binary part is not a copy but a view of the sender's buffer: it follows the memory.
    const view = bytes && bytes.buffer === b, at = view && bytes.byteOffset, n = view && bytes.length;
    const moved = detach(b);
    if (view) bytes = new Uint8Array(moved, at, n);
  }
  ship(t.ports, (ids) => post(s, ids, bytes));
}
// Take `ports` out of this realm: `post(ids)` sends the message that carries them. Messages
// still queued on a port are handed to the engine first; they follow it.
function ship(ports, post) {
  const left = []; // [id, its queue], growing by the ports in those messages
  const leave = (port) => {
    const s = st(port);
    if (!s.id) {
      const [mine, its] = N(OP.portPair);
      s.id = mine;
      if (s.other) { const o = st(s.other); o.other = null; o.id = its; held.set(its, o.port); } else N(OP.portClose, its);
    }
    held.delete(s.id);
    left.push([s.id, s.queue.splice(0)]); // off this state: a delivery scheduled for it finds nothing
    put(port, { ...fresh(port), closed: true });
    return s.id;
  };
  const ids = ports.map(leave).join(',');
  for (const [id, queue] of left) for (const m of queue) {
    const { s, bytes } = C.pack(m.data, m.ports);
    N(OP.portQueue, id, s, m.ports.map(leave).join(','), bytes);
  }
  post(ids);
}
// The ports a message brought.
const receive = (ids) => (ids ? ids.split(',').map((id) => { const p = new MessagePort(KEY); st(p).id = +id; held.set(+id, p); return p; }) : []);

// Structured clone within the realm (HTML 2.7), straight from object to object: { data, ports }.
function move(t, value) {
  const ports = t.ports.map(() => new MessagePort(KEY));
  const seen = new Map();
  const fail = (what) => { throw cloneError(what + ' could not be cloned.'); };
  t.ports.forEach((p, i) => seen.set(p, ports[i]));
  const data = cl(value);
  t.ports.forEach((p, i) => {
    const s = st(p);
    if (s.closed) fail('A detached MessagePort');
    put(p, { ...fresh(p), closed: true });
    // A task already queued for the old state finds it empty.
    const n = { ...s, started: false, scheduled: false };
    s.queue = [];
    put(ports[i], n);
    if (n.other) st(n.other).other = ports[i];
    if (n.id) held.set(n.id, ports[i]);
  });
  for (const b of t.buffers) if (!seen.has(b)) detach(b); // detached even if the value has no use for them
  return { data, ports };
  function cl(v) {
    const type = typeof v;
    if (v === null || (type !== 'object' && type !== 'function' && type !== 'symbol')) return v;
    if (type !== 'object') fail(String(v).slice(0, 40));
    if (seen.has(v)) return seen.get(v);
    const kind = Object.prototype.toString.call(v).slice(8, -1);
    let out;
    const keep = (o) => { seen.set(v, o); return o; };
    switch (kind) {
      case 'Boolean': case 'Number': case 'String': case 'BigInt': return keep(Object(v.valueOf()));
      case 'Date': return keep(new Date(v.getTime()));
      case 'RegExp': return keep(new RegExp(v.source, v.flags));
      // A transferred buffer moves: the sender's is detached (read a view's bounds first).
      case 'ArrayBuffer': {
        if (t.buffers.includes(v)) return keep(detach(v));
        if (!v.resizable) return keep(v.slice(0));
        out = keep(new ArrayBuffer(v.byteLength, { maxByteLength: v.maxByteLength }));
        new Uint8Array(out).set(new Uint8Array(v));
        return out;
      }
      case 'DataView': { const o = v.byteOffset, n = v.byteLength; return keep(new DataView(cl(v.buffer), o, n)); }
      case 'Map': out = keep(new Map()); for (const [a, b] of [...v]) out.set(cl(a), cl(b)); return out;
      case 'Set': out = keep(new Set()); for (const a of [...v]) out.add(cl(a)); return out;
      case 'Error': {
        const K = { EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError }[v.name] || Error;
        // Only own data: an Error without its own message gets none.
        out = keep(new K(Object.prototype.hasOwnProperty.call(v, 'message') ? String(v.message) : undefined));
        if (v.stack !== undefined) Object.defineProperty(out, 'stack', { value: String(v.stack), writable: true, configurable: true });
        if (Object.prototype.hasOwnProperty.call(v, 'cause')) Object.defineProperty(out, 'cause', { value: cl(v.cause), writable: true, configurable: true });
        return out;
      }
      case 'Array': out = keep(new Array(v.length)); break;
      case 'Object': out = keep({}); break;
      default:
        if (ArrayBuffer.isView(v)) { const o = v.byteOffset, n = v.length; return keep(new v.constructor(cl(v.buffer), o, n)); }
        if (v instanceof DOMException) return keep(new DOMException(v.message, v.name));
        // A new object over the same bytes (Blob data is immutable, slice copies it).
        if (globalThis.File && v instanceof globalThis.File) return keep(new File([v], v.name, { type: v.type, lastModified: v.lastModified }));
        if (globalThis.Blob && v instanceof globalThis.Blob) return keep(v.slice(0, v.size, v.type));
        if (globalThis.FileList && v instanceof globalThis.FileList) return keep(new FileList(Array.from(v, cl)));
        if (kind === 'ImageData') return keep(new ImageData(cl(v.data), v.width, v.height));
        if (v.__sarko_id !== undefined || C.refused.has(kind)) fail(kind);
        out = keep({});
    }
    for (const k of Object.keys(v)) {
      const x = cl(v[k]);
      if (k === '__proto__') Object.defineProperty(out, k, { value: x, writable: true, enumerable: true, configurable: true }); else out[k] = x;
    }
    return out;
  }
}
ENV.own('structuredClone', function structuredClone(value, options = undefined) {
  if (!arguments.length) throw new TypeError("Failed to execute 'structuredClone': 1 argument required, but only 0 present.");
  return move(transferable(options), value).data;
});

// ---------------------------------------------------------------------------- mail
const mail = Object.create(null); // kind -> handler(id, { data, ports, bad }, origin)
globalThis.__sarko_mail = (id, text) => {
  const i = text.indexOf('\n'), j = text.indexOf('\n', i + 1), k = text.indexOf('\n', j + 1);
  const m = { data: undefined, ports: receive(text.slice(i + 1, j)), bad: false };
  if (k + 1 < text.length) { try { m.data = C.unpack(text.slice(k + 1), N(OP.msgBytes), m.ports); } catch (e) { m.bad = true; } }
  mail[text.slice(0, i)](id, m, text.slice(j + 1, k));
};
mail.port = (id, m) => { const p = held.get(id); if (p) { st(p).queue.push(m); pump(st(p)); } };
// The other end closed, or its realm ended: so does the engine's part of this one.
mail.portclose = (id) => { const p = held.get(id); if (p) { held.delete(id); st(p).id = 0; N(OP.portClose, id); } };

// ---------------------------------------------------------------------------- BroadcastChannel
const channels = new Map(); // engine id -> channel, while open
class BroadcastChannel extends EventTarget {
  #name;
  #id = 0;
  constructor(name) {
    super();
    if (!arguments.length) throw new TypeError("Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.");
    this.#name = String(name);
    channels.set(this.#id = N(OP.bcOpen, this.#name), this);
  }
  get name() { return this.#name; }
  postMessage(message) {
    need(arguments.length, 1, 'postMessage', 'BroadcastChannel');
    if (!this.#id) throw new DOMException("Failed to execute 'postMessage' on 'BroadcastChannel': Channel is closed", 'InvalidStateError');
    const { s, bytes } = C.pack(message);
    N(OP.bcPost, this.#id, s, bytes);
  }
  close() { if (this.#id) { channels.delete(this.#id); N(OP.bcClose, this.#id); this.#id = 0; } }
}
ENV.on(BroadcastChannel.prototype, 'message', 'messageerror');
tag(BroadcastChannel, 'BroadcastChannel');
mail.bc = (id, m, origin) => { const c = channels.get(id); if (c) deliver(c, m, origin); };

// ---------------------------------------------------------------------------- Worker
const workers = new Map(); // engine id -> Worker / SharedWorker, until it ended or failed
function decodeData(u) {
  const i = u.indexOf(','), body = u.slice(i + 1).replace(/#.*$/, '');
  return /;\s*base64$/i.test(u.slice(5, i)) ? atob(decodeURIComponent(body)) : decodeURIComponent(body);
}
// [URL, the code of a data: URL, options.name, option bits (web/worker.rs Worker.options)], getters
// read in WebIDL's order.
function workerArgs(got, what, url, options) {
  if (!got) throw new TypeError("Failed to construct '" + what + "': 1 argument required, but only 0 present.");
  let u = String(url); // once: it may be the page's code
  const bad = (k, v) => new TypeError("Failed to construct '" + what + "': Failed to read the '" + k + "' property from 'WorkerOptions': The provided value '" + v + "' is not a valid enum value.");
  const o = Object(options), cred = o.credentials === undefined ? 'same-origin' : String(o.credentials), creds = ['same-origin', 'omit', 'include'];
  if (!creds.includes(cred)) throw bad('credentials', cred);
  const name = o.name === undefined ? '' : String(o.name), type = o.type === undefined ? 'classic' : String(o.type);
  if (type !== 'classic' && type !== 'module') throw bad('type', type);
  try { u = new URL(u, ENV.base()).href; } catch (e) { throw new DOMException("Failed to construct '" + what + "': '" + u + "' is not a valid URL.", 'SyntaxError'); }
  return [u, u.startsWith('data:') ? decodeData(u) : undefined, name, (type === 'module' ? 1 : 0) | (creds.indexOf(cred) << 1) | (what === 'SharedWorker' && o.extendedLifetime ? 8 : 0)];
}
class Worker extends EventTarget {
  #id;
  constructor(url, options = undefined) {
    super();
    const [u, code, name, bits] = workerArgs(arguments.length, 'Worker', url, options);
    this.#id = N(OP.workerNew, u, code, name, isSecureContext ? 1 : 0, bits);
    workers.set(this.#id, this);
  }
  postMessage(message, transfer = undefined) {
    need(arguments.length, 1, 'postMessage', 'Worker');
    send(transferable(transfer), message, (s, ids, bytes) => N(OP.workerPost, this.#id, s, ids, bytes));
  }
  terminate() { workers.delete(this.#id); N(OP.workerEnd, this.#id); }
}
ENV.on(Worker.prototype, 'message', 'messageerror', 'error');
tag(Worker, 'Worker');
mail.worker = (id, m) => { const w = workers.get(id); if (w) deliver(w, m); };
mail.workerend = (id) => workers.delete(id);
// The script could not be loaded: a plain, not bubbling event (HTML "run a worker").
mail.workerfail = (id) => { const w = workers.get(id); workers.delete(id); if (w) ENV.fire(w, new Event('error')); };
// An error its own handlers left unhandled: here, then in this realm's global.
mail.workererror = (id, { data }) => {
  const w = workers.get(id);
  if (w && ENV.fire(w, new ErrorEvent('error', { ...data, error: null, cancelable: true }))) ENV.uncaught(data);
};

if (ENV.window) {
  class SharedWorker extends EventTarget {
    #port;
    constructor(url, options = undefined) {
      super();
      const [u, code, name, bits] = workerArgs(arguments.length, 'SharedWorker', url, options === undefined || options === null || typeof options === 'object' ? options : { name: options });
      const [id, port] = N(OP.sharedNew, u, code, name, isSecureContext ? 1 : 0, bits);
      this.#port = receive(String(port))[0];
      workers.set(id, this);
    }
    get port() { return this.#port; }
  }
  ENV.on(SharedWorker.prototype, 'error');
  tag(SharedWorker, 'SharedWorker');

  // window.postMessage() to itself (setImmediate polyfills use it constantly): no engine. Posts
  // to other windows: frames.js.
  ENV.own('postMessage', function postMessage(message, options = undefined, transfer = undefined) {
    need(arguments.length, 1, 'postMessage', 'Window');
    const dict = options !== null && typeof options === 'object';
    const target = String(dict ? (options.targetOrigin === undefined ? '/' : options.targetOrigin) : options === undefined ? '/' : options);
    // Any URL names its origin ("https://site.example/path" matches site.example).
    let ok = target === '*' || target === '/';
    if (!ok) try { ok = new URL(target).origin === location.origin; } catch (e) { throw new DOMException("Invalid target origin '" + target + "' in a call to 'postMessage'.", 'SyntaxError'); }
    const m = move(transferable(dict ? options.transfer : transfer, true), message);
    if (ok) ENV.task(() => deliver(ENV.window, m, location.origin, ENV.window));
  });
}

return { transferable, send, receive, deliver, mail, channels };
