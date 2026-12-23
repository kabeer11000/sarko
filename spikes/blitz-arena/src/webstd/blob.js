// File API (https://w3c.github.io/FileAPI/): Blob, File, FileList, FileReader; FormData
// (XHR spec) and the request-body encoder fetch.js and XHR use (__sarko_body). Shared by pages
// (after webstd/url.js) and workers, like webstd/crypto.js. Pages add FormData(form) through
// __sarko_blob.formEntries (forms.js), which also takes unlatin1 for file inputs.
(function (W) {
'use strict';
const N = W.__sarko_webstd ? W.__sarko_webstd.N : W.__n;
const report = (e) => console.error(String(e) + (e && e.stack ? '\n' + e.stack : ''));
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

class Blob {
  constructor(parts, opts) {
    const chunks = [];
    for (const p of parts || []) {
      if (p instanceof Blob) chunks.push(p._b);
      else if (p instanceof ArrayBuffer) chunks.push(new Uint8Array(p));
      else if (ArrayBuffer.isView(p)) chunks.push(new Uint8Array(p.buffer, p.byteOffset, p.byteLength));
      else chunks.push(enc.encode(String(p)));
    }
    let n = 0;
    for (const c of chunks) n += c.length;
    const b = new Uint8Array(n);
    let o = 0;
    for (const c of chunks) { b.set(c, o); o += c.length; }
    Object.defineProperty(this, '_b', { value: b });
    this.type = opts && opts.type ? String(opts.type).toLowerCase() : '';
  }
  get size() { return this._b.length; }
  // web.js / clone.js read Blob payloads as text through _t.
  get _t() { return dec.decode(this._b); }
  slice(start, end, type) {
    const n = this._b.length;
    const norm = (v, d) => (v === undefined ? d : v < 0 ? Math.max(n + v, 0) : Math.min(v, n));
    return new Blob([this._b.subarray(norm(start, 0), Math.max(norm(start, 0), norm(end, n)))], { type: type || '' });
  }
  text() { return Promise.resolve(dec.decode(this._b)); }
  arrayBuffer() { return Promise.resolve(this._b.slice().buffer); }
  bytes() { return Promise.resolve(this._b.slice()); }
  stream() {
    let done = false;
    const b = this._b;
    return { getReader: () => ({ read: () => Promise.resolve(done ? { done: true, value: undefined } : ((done = true), { done: false, value: b.slice() })), releaseLock() {}, cancel() { done = true; return Promise.resolve(); } }) };
  }
  get [Symbol.toStringTag]() { return 'Blob'; }
}
class File extends Blob {
  constructor(parts, name, opts) {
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
class Emitter {
  constructor() { Object.defineProperty(this, '_l', { value: Object.create(null) }); }
  addEventListener(t, f) { if (f) (this._l[t] = this._l[t] || []).push(f); }
  removeEventListener(t, f) { const l = this._l[t]; if (l) this._l[t] = l.filter((x) => x !== f); }
  dispatchEvent(ev) {
    try { Object.defineProperty(ev, 'target', { value: this, configurable: true }); Object.defineProperty(ev, 'currentTarget', { value: this, configurable: true }); } catch (e) {}
    const call = (f) => { try { typeof f === 'function' ? f.call(this, ev) : f.handleEvent(ev); } catch (e) { report(e); } };
    if (typeof this['on' + ev.type] === 'function') call(this['on' + ev.type]);
    for (const f of (this._l[ev.type] || []).slice()) call(f);
    return !ev.defaultPrevented;
  }
}

class FileReader extends Emitter {
  constructor() { super(); this.readyState = 0; this.result = null; this.error = null; this._gen = 0; }
  _read(blob, how, label) {
    if (!(blob instanceof Blob)) throw new TypeError("FileReader: parameter 1 is not of type 'Blob'");
    const gen = ++this._gen;
    this.readyState = 1;
    this.result = null;
    const total = blob.size;
    setTimeout(() => {
      if (gen !== this._gen) return;
      const b = blob._b;
      this.dispatchEvent(new ProgressEvent('loadstart', { loaded: 0, total }));
      if (how === 'text') this.result = new TextDecoder(label).decode(b);
      else if (how === 'buffer') this.result = b.slice().buffer;
      else if (how === 'url') this.result = 'data:' + (blob.type || 'application/octet-stream') + ';base64,' + btoa(latin1(b));
      else this.result = latin1(b);
      this.readyState = 2;
      this.dispatchEvent(new ProgressEvent('progress', { loaded: total, total }));
      this.dispatchEvent(new ProgressEvent('load', { loaded: total, total }));
      this.dispatchEvent(new ProgressEvent('loadend', { loaded: total, total }));
    }, 0);
  }
  readAsText(b, label) { this._read(b, 'text', label); }
  readAsArrayBuffer(b) { this._read(b, 'buffer'); }
  readAsDataURL(b) { this._read(b, 'url'); }
  readAsBinaryString(b) { this._read(b, 'binary'); }
  abort() {
    if (this.readyState !== 1) return;
    this._gen++;
    this.readyState = 2;
    this.result = null;
    this.dispatchEvent(new ProgressEvent('abort', {}));
    this.dispatchEvent(new ProgressEvent('loadend', {}));
  }
}
FileReader.EMPTY = 0; FileReader.LOADING = 1; FileReader.DONE = 2;
Object.assign(W, { Blob, File, FileList, FileReader });


function entryValue(v, filename) {
  if (v instanceof Blob) {
    if (v instanceof File && filename === undefined) return v;
    return new File([v], filename !== undefined ? String(filename) : v instanceof File ? v.name : 'blob', { type: v.type });
  }
  return String(v);
}
class FormData {
  constructor(form, submitter) {
    this._e = [];
    if (form === undefined || form === null) return;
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
  forEach(fn, self) { this._e.forEach(([k, v]) => fn.call(self, v, k, this)); }
  [Symbol.iterator]() { return this._e.map((x) => x.slice())[Symbol.iterator](); }
  entries() { return this[Symbol.iterator](); }
  keys() { return this._e.map((x) => x[0])[Symbol.iterator](); }
  values() { return this._e.map((x) => x[1])[Symbol.iterator](); }
}
W.FormData = FormData;

// Request bodies for fetch / XHR (platform.js): [text, 1 if binary string, content type].
Object.defineProperty(W, '__sarko_body', { configurable: true, value: (body) => {
  if (body === undefined || body === null) return ['', 0, ''];
  if (typeof body === 'string') return [body, 0, 'text/plain;charset=UTF-8'];
  if (body instanceof W.URLSearchParams) return [body.toString(), 0, 'application/x-www-form-urlencoded;charset=UTF-8'];
  if (body instanceof FormData) {
    const parts = body._e.map(([k, v]) => [k, typeof v === 'string' ? v : { name: v.name, type: v.type, data: latin1(v._b) }]);
    const out = N(414, JSON.stringify(parts), 'multipart/form-data'); // forms/mod.rs op "encode"
    const i = out.indexOf('\n');
    return [out.slice(i + 1), 1, out.slice(0, i)];
  }
  if (body instanceof Blob) return [latin1(body._b), 1, body.type];
  if (body instanceof ArrayBuffer) return [latin1(new Uint8Array(body)), 1, ''];
  if (ArrayBuffer.isView(body)) return [latin1(new Uint8Array(body.buffer, body.byteOffset, body.byteLength)), 1, ''];
  return [String(body), 0, 'text/plain;charset=UTF-8'];
} });

Object.defineProperty(W, '__sarko_blob', { configurable: true, value: { unlatin1, formEntries: (f) => { formEntries = f; } } });
})(globalThis);
