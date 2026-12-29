// File API (https://w3c.github.io/FileAPI/): Blob, File, FileList, FileReader; FormData
// (XHR spec) and the request-body encoder fetch.js and XHR use (__sarko_body). Shared by pages
// (after webstd/url.js) and workers, like webstd/crypto.js. Pages add FormData(form) through
// __sarko_blob.formEntries (forms.js), which also takes unlatin1 for file inputs.
(function (W) {
'use strict';
const N = W.__sarko_webstd ? W.__sarko_webstd.N : W.__n;
const report = (e) => W.reportError(e);
// XHR ProgressEvent (FileReader's events; forms.js and XHR reuse it).
const ProgressEvent = typeof W.ProgressEvent === 'function' ? W.ProgressEvent : class ProgressEvent extends W.Event {
  constructor(type, init) {
    super(type, init);
    const i = init || {};
    this.lengthComputable = !!i.lengthComputable; this.loaded = Number(i.loaded) || 0; this.total = Number(i.total) || 0;
  }
};
Object.defineProperty(ProgressEvent.prototype, Symbol.toStringTag, { value: 'ProgressEvent', configurable: true });
Object.defineProperty(W, 'ProgressEvent', { value: ProgressEvent, writable: true, configurable: true });
let formEntries = null;
const enc = new TextEncoder(), dec = new TextDecoder();
const latin1 = (b) => { let s = ''; for (let i = 0; i < b.length; i += 8192) s += String.fromCharCode.apply(null, b.subarray(i, i + 8192)); return s; };
const unlatin1 = (s) => { const b = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) b[i] = s.charCodeAt(i) & 255; return b; };

// File API "type": anything outside U+0020..U+007E gives the empty string, else ASCII lowercase.
const mimeType = (t) => { t = t === undefined ? '' : String(t); return /[^\x20-\x7e]/.test(t) ? '' : t.toLowerCase(); };
const nativeEol = W.navigator && String(W.navigator.platform).startsWith('Win') ? '\r\n' : '\n';
class Blob {
  constructor(parts, opts) {
    const object = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
    const iter = object(parts) ? parts[Symbol.iterator] : undefined;
    if (parts !== undefined && typeof iter !== 'function') throw new TypeError("Failed to construct 'Blob': The provided value cannot be converted to a sequence.");
    if (opts !== undefined && opts !== null && !object(opts)) throw new TypeError("Failed to construct 'Blob': The provided value is not of type 'BlobPropertyBag'.");
    // WebIDL order: the sequence is converted while it is iterated, then the options are read.
    const seq = [];
    if (parts !== undefined) for (const p of { [Symbol.iterator]: () => iter.call(parts) }) seq.push(p instanceof Blob || p instanceof ArrayBuffer || ArrayBuffer.isView(p) ? p : String(p));
    let endings = opts ? opts.endings : undefined;
    endings = endings === undefined ? 'transparent' : String(endings);
    if (endings !== 'transparent' && endings !== 'native') throw new TypeError("Failed to construct 'Blob': The provided value '" + endings + "' is not a valid enum value of type EndingType.");
    const type = mimeType(opts ? opts.type : undefined);
    const chunks = [];
    for (const p of seq) {
      if (p instanceof Blob) chunks.push(p._b);
      else if (p instanceof ArrayBuffer) chunks.push(new Uint8Array(p));
      else if (ArrayBuffer.isView(p)) chunks.push(new Uint8Array(p.buffer, p.byteOffset, p.byteLength));
      else chunks.push(enc.encode(endings === 'native' ? p.replace(/\r\n|\r|\n/g, nativeEol) : p));
    }
    let n = 0;
    for (const c of chunks) n += c.length;
    const b = new Uint8Array(n);
    let o = 0;
    for (const c of chunks) { b.set(c, o); o += c.length; }
    Object.defineProperty(this, '_b', { value: b });
    this.type = type;
  }
  get size() { return this._b.length; }
  // web.js / clone.js read Blob payloads as text through _t.
  get _t() { return dec.decode(this._b); }
  slice(start, end, type) {
    const n = this._b.length;
    // WebIDL [Clamp] long long: halves round to even.
    const even = (x) => { const r = Math.round(x); return r - x === 0.5 && r % 2 !== 0 ? r - 1 : r; };
    const norm = (v, d) => { if (v === undefined) return d; v = even(Number(v)) || 0; return v < 0 ? Math.max(n + v, 0) : Math.min(v, n); };
    return new Blob([this._b.subarray(norm(start, 0), Math.max(norm(start, 0), norm(end, n)))], { type });
  }
  text() { return Promise.resolve(dec.decode(this._b)); }
  arrayBuffer() { return Promise.resolve(this._b.slice().buffer); }
  bytes() { return Promise.resolve(this._b.slice()); }
  stream() {
    const b = this._b;
    // A real byte stream (pipeThrough, BYOB readers, new Response(stream)); the copy is made on read.
    let done = false;
    return new W.ReadableStream({ type: 'bytes', pull(c) {
      if (!done && b.length) c.enqueue(b.slice());
      done = true;
      c.close();
      if (c.byobRequest) c.byobRequest.respond(0);
    } });
  }
  textStream() { return this.stream().pipeThrough(new W.TextDecoderStream()); }
  get [Symbol.toStringTag]() { return 'Blob'; }
}
class File extends Blob {
  constructor(parts, name, opts) {
    if (arguments.length < 2) throw new TypeError("Failed to construct 'File': 2 arguments required.");
    super(parts, opts);
    this.name = String(name);
    this.lastModified = opts && opts.lastModified !== undefined ? Number(opts.lastModified) : Date.now();
    this.webkitRelativePath = '';
  }
  get [Symbol.toStringTag]() { return 'File'; }
}
class FileList {
  constructor(files) { this._f = files; files.forEach((f, i) => { this[i] = f; }); }
  get length() { return this._f.length; }
  item(i) { return this._f[i] || null; }
  [Symbol.iterator]() { return this._f[Symbol.iterator](); }
}

// Minimal event target with on<type> properties (FileReader).
const invalidState = () => new W.DOMException("Failed to read: the object is already busy reading Blobs.", 'InvalidStateError');
// File API "package data".
const packaged = (blob, how, label) => {
  const b = blob._b;
  if (how === 'text') {
    // The label, else the type's charset, else UTF-8.
    const m = /;\s*charset\s*=\s*"?([^";\s]+)/i.exec(blob.type);
    let d;
    for (const l of [label, m && m[1]]) if (l && !d) try { d = new TextDecoder(l); } catch (e) { /* unknown label */ }
    return (d || new TextDecoder()).decode(b);
  }
  if (how === 'buffer') return b.slice().buffer;
  return how === 'url' ? 'data:' + (blob.type || 'application/octet-stream') + ';base64,' + btoa(latin1(b)) : latin1(b);
};
class FileReader extends W.EventTarget {
  #state = 0; #result = null; #error = null; #gen = 0;
  get readyState() { return this.#state; }
  get result() { return this.#result; }
  get error() { return this.#error; }
  #read(blob, how, label) {
    if (!(blob instanceof Blob)) throw new TypeError("FileReader: parameter 1 is not of type 'Blob'");
    if (this.#state === 1) throw invalidState();
    const gen = ++this.#gen;
    this.#state = 1;
    this.#result = null;
    this.#error = null;
    const total = blob.size;
    const fire = (type, loaded) => { if (gen === this.#gen) this.dispatchEvent(new ProgressEvent(type, { lengthComputable: true, loaded, total })); };
    setTimeout(() => {
      if (gen !== this.#gen) return;
      fire('loadstart', 0);
      if (total) fire('progress', total);
      if (gen !== this.#gen) return;
      this.#state = 2;
      this.#result = packaged(blob, how, label);
      fire('load', total);
      // Not after a load handler started another read.
      if (this.#state !== 1) fire('loadend', total);
    }, 0);
  }
  readAsText(blob, label = undefined) { this.#read(blob, 'text', label); }
  readAsArrayBuffer(blob) { this.#read(blob, 'buffer'); }
  readAsDataURL(blob) { this.#read(blob, 'url'); }
  readAsBinaryString(blob) { this.#read(blob, 'binary'); }
  abort() {
    this.#result = null;
    if (this.#state !== 1) return;
    const gen = ++this.#gen;
    this.#state = 2;
    this.dispatchEvent(new ProgressEvent('abort', {}));
    if (gen === this.#gen) this.dispatchEvent(new ProgressEvent('loadend', {}));
  }
}
for (const type of ['loadstart', 'progress', 'load', 'abort', 'error', 'loadend']) {
  const handlers = new WeakMap(), wired = new WeakSet();
  Object.defineProperty(FileReader.prototype, 'on' + type, {
    get() { if (!(this instanceof FileReader)) throw new TypeError('Illegal invocation'); return handlers.get(this) ?? null; },
    set(v) {
      handlers.set(this, typeof v === 'function' || (typeof v === 'object' && v) ? v : null);
      // A page's dispatch calls on<type> itself; a worker's EventTarget (web/worker_events.js)
      // only runs listeners.
      if (W.document || wired.has(this)) return;
      wired.add(this);
      this.addEventListener(type, (ev) => { const f = handlers.get(this); if (typeof f === 'function') f.call(this, ev); });
    },
    enumerable: true, configurable: true,
  });
}
FileReader.EMPTY = FileReader.prototype.EMPTY = 0; FileReader.LOADING = FileReader.prototype.LOADING = 1; FileReader.DONE = FileReader.prototype.DONE = 2;
Object.assign(W, { Blob, File, FileList, FileReader });
if (!W.document) { // Exposed=(DedicatedWorker,SharedWorker)
  const read = (b, how, label) => { if (!(b instanceof Blob)) throw new TypeError("FileReaderSync: parameter 1 is not of type 'Blob'"); return packaged(b, how, label); };
  W.FileReaderSync = class FileReaderSync {
    readAsText(b, label) { return read(b, 'text', label); }
    readAsArrayBuffer(b) { return read(b, 'buffer'); }
    readAsDataURL(b) { return read(b, 'url'); }
    readAsBinaryString(b) { return read(b, 'binary'); }
    get [Symbol.toStringTag]() { return 'FileReaderSync'; }
  };
}


function entryValue(v, filename) {
  if (v instanceof Blob) {
    if (v instanceof File && filename === undefined) return v;
    return new File([v], filename !== undefined ? String(filename) : v instanceof File ? v.name : 'blob', { type: v.type, lastModified: v instanceof File ? v.lastModified : undefined });
  }
  if (filename !== undefined) throw new TypeError("FormData: parameter 2 is not of type 'Blob'.");
  return String(v);
}
class FormData {
  constructor(form, submitter) {
    this._e = [];
    if (form === undefined) return;
    // A worker has no forms: any argument is not an HTMLFormElement.
    if (!formEntries) throw new TypeError("Failed to construct 'FormData': parameter 1 is not of type 'HTMLFormElement'.");
    this._e = formEntries(this, form, submitter);
  }
  append(k, v, fn) { this._e.push([String(k), entryValue(v, fn)]); }
  set(k, v, fn) {
    k = String(k);
    const val = entryValue(v, fn);
    const i = this._e.findIndex((e) => e[0] === k);
    if (i < 0) { this._e.push([k, val]); return; }
    this._e[i][1] = val;
    this._e = this._e.filter((e, j) => j <= i || e[0] !== k);
  }
  get(k) { const e = this._e.find((x) => x[0] === String(k)); return e ? e[1] : null; }
  getAll(k) { return this._e.filter((x) => x[0] === String(k)).map((x) => x[1]); }
  has(k) { return this._e.some((x) => x[0] === String(k)); }
  delete(k) { this._e = this._e.filter((x) => x[0] !== String(k)); }
  forEach(fn, self) { for (let i = 0; i < this._e.length; i++) fn.call(self, this._e[i][1], this._e[i][0], this); }
  *entries() { for (let i = 0; i < this._e.length; i++) yield this._e[i].slice(); }
  *keys() { for (let i = 0; i < this._e.length; i++) yield this._e[i][0]; }
  *values() { for (let i = 0; i < this._e.length; i++) yield this._e[i][1]; }
}
Object.defineProperty(FormData.prototype, Symbol.iterator, { value: FormData.prototype.entries, writable: true, configurable: true });
W.FormData = FormData;

// A FormData's list as the engine reads it (forms/mod.rs `parts`).
const formParts = (fd) => JSON.stringify(fd._e.map(([k, v]) => [k, typeof v === 'string' ? v : { name: v.name, type: v.type, data: latin1(v._b) }]));

// Request bodies for fetch / XHR (platform.js): [text, 1 if binary string, content type].
Object.defineProperty(W, '__sarko_body', { configurable: true, value: (body) => {
  if (body === undefined || body === null) return ['', 0, ''];
  if (typeof body === 'string') return [body, 0, 'text/plain;charset=UTF-8'];
  if (body instanceof W.URLSearchParams) return [body.toString(), 0, 'application/x-www-form-urlencoded;charset=UTF-8'];
  if (body instanceof FormData) {
    const out = N(414, formParts(body), 'multipart/form-data'); // forms/mod.rs op "encode"
    const i = out.indexOf('\n');
    return [out.slice(i + 1), 1, out.slice(0, i)];
  }
  if (body instanceof Blob) return [latin1(body._b), 1, body.type];
  if (body instanceof ArrayBuffer) return [latin1(new Uint8Array(body)), 1, ''];
  if (ArrayBuffer.isView(body)) return [latin1(new Uint8Array(body.buffer, body.byteOffset, body.byteLength)), 1, ''];
  return [String(body), 0, 'text/plain;charset=UTF-8'];
} });

Object.defineProperty(W, '__sarko_blob', { configurable: true, value: { unlatin1, formParts, formEntries: (f) => { formEntries = f; } } });
})(globalThis);
