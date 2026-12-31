// URL and URLSearchParams (WHATWG URL; parsing and setters natively via the url crate, ops 54
// urlParse and 55 urlSet in webstd/mod.rs). Shared by pages (before webstd/dom.js) and
// workers (before web/worker.js), like webstd/crypto.js; needs webstd/encoding.js first.
(function (W) {
  const N = W.__sarko_webstd ? W.__sarko_webstd.N : W.__n;
  const OP = { urlParse: 54, urlSet: 55 };
  const def = (o, k, d) => Object.defineProperty(o, k, Object.assign({ configurable: true }, d));
  const PARTS = ['href', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin'];
  let docEnc = 0; // 1 while __sarko_docurl parses: the query in the document's encoding
  // Megabytes of base64 in a data: URL that needs no escaping and has no query or fragment: the
  // native parser would only copy it, twice.
  const bigData = (s) => s.length > 65536 && /^data:(?!\/)[!"$->@-~]*$/.test(s) ? [s, 'data:', '', '', '', '', '', s.slice(5), '', '', 'null'] : null;
  const parse = (input, base) => {
    input = String(input);
    const big = bigData(input);
    if (big) return base === undefined || parse(base) ? big : null;
    const s = base === undefined ? N(OP.urlParse, String(input)) : N(OP.urlParse, String(input), String(base), docEnc);
    return s === null || s === undefined ? null : s.split('\x1f');
  };
  // application/x-www-form-urlencoded (URL standard 5).
  // Percent-decode to bytes, then UTF-8 decode without BOM, invalid sequences as U+FFFD.
  const formDecode = (s) => {
    s = s.replace(/\+/g, ' ');
    if (!s.includes('%')) return s;
    const b = new W.TextEncoder().encode(s), out = new Uint8Array(b.length);
    const hex = (c) => (c >= 48 && c <= 57) || (c >= 65 && c <= 70) || (c >= 97 && c <= 102);
    let n = 0;
    for (let i = 0; i < b.length; i++) {
      if (b[i] === 37 && i + 2 < b.length && hex(b[i + 1]) && hex(b[i + 2])) { out[n++] = parseInt(String.fromCharCode(b[i + 1], b[i + 2]), 16); i += 2; } else out[n++] = b[i];
    }
    return new W.TextDecoder('utf-8', { ignoreBOM: true }).decode(out.subarray(0, n));
  };
  const formEncode = (s) => encodeURIComponent(String(s)).replace(/%20/g, '+').replace(/[!'()~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
  const lone = W.__sarko_usv; // USVString conversion (webstd/encoding.js)
  class URLSearchParams {
    constructor(init = undefined) {
      Object.defineProperty(this, '__l', { value: [], writable: true });
      Object.defineProperty(this, '__url', { value: null, writable: true });
      if (init === undefined || init === null) return;
      if (typeof init === 'object' || typeof init === 'function') {
        if (typeof init[Symbol.iterator] === 'function') {
          for (const pair of init) {
            const p = Array.from(pair);
            if (p.length !== 2) throw new TypeError("Failed to construct 'URLSearchParams': Sequence initializer must only contain pair elements");
            this.__l.push([lone(p[0]), lone(p[1])]);
          }
        } else {
          // record<USVString, USVString>: keys equal after conversion keep the last value.
          for (const k of Object.keys(init)) {
            const key = lone(k), v = lone(init[k]), e = this.__l.find((x) => x[0] === key);
            if (e) e[1] = v; else this.__l.push([key, v]);
          }
        }
      } else this.__parse(String(init).replace(/^\?/, ''));
    }
    __parse(s) { this.__l = s.split('&').filter(Boolean).map((part) => { const i = part.indexOf('='); return i < 0 ? [formDecode(part), ''] : [formDecode(part.slice(0, i)), formDecode(part.slice(i + 1))]; }); }
    __update() { if (this.__url) this.__url.__apply(N(OP.urlSet, this.__url.href, 'search', this.toString())); }
    get size() { return this.__l.length; }
    append(k, v) { this.__l.push([lone(k), lone(v)]); this.__update(); }
    delete(k, v) { k = lone(k); this.__l = this.__l.filter((x) => !(x[0] === k && (v === undefined || x[1] === lone(v)))); this.__update(); }
    get(k) { k = lone(k); const e = this.__l.find((x) => x[0] === k); return e ? e[1] : null; }
    getAll(k) { k = lone(k); return this.__l.filter((x) => x[0] === k).map((x) => x[1]); }
    has(k, v) { k = lone(k); return this.__l.some((x) => x[0] === k && (v === undefined || x[1] === lone(v))); }
    set(k, v) {
      k = lone(k); v = lone(v);
      const i = this.__l.findIndex((x) => x[0] === k);
      if (i < 0) this.__l.push([k, v]);
      else { this.__l[i] = [k, v]; this.__l = this.__l.filter((x, j) => j <= i || x[0] !== k); }
      this.__update();
    }
    sort() {
      const cmp = (a, b) => { for (let i = 0; i < Math.min(a.length, b.length); i++) { const d = a.charCodeAt(i) - b.charCodeAt(i); if (d) return d; } return a.length - b.length; };
      this.__l = this.__l.map((x, i) => [x, i]).sort((a, b) => cmp(a[0][0], b[0][0]) || a[1] - b[1]).map((x) => x[0]);
      this.__update();
    }
    // Pair iterators and forEach see the live list by index (WebIDL default iterator).
    forEach(fn, self) { for (let i = 0; i < this.__l.length; i++) fn.call(self, this.__l[i][1], this.__l[i][0], this); }
    *keys() { for (let i = 0; i < this.__l.length; i++) yield this.__l[i][0]; }
    *values() { for (let i = 0; i < this.__l.length; i++) yield this.__l[i][1]; }
    *entries() { for (let i = 0; i < this.__l.length; i++) yield [this.__l[i][0], this.__l[i][1]]; }
    toString() { return this.__l.map(([k, v]) => formEncode(k) + '=' + formEncode(v)).join('&'); }
    get [Symbol.toStringTag]() { return 'URLSearchParams'; }
  }
  class URL {
    constructor(url, base = undefined) {
      if (arguments.length === 0) throw new TypeError("Failed to construct 'URL': 1 argument required, but only 0 present.");
      const p = parse(lone(url), base === undefined ? undefined : lone(base));
      if (!p) throw new TypeError("Failed to construct 'URL': Invalid URL");
      Object.defineProperty(this, '__p', { value: p, writable: true });
      const sp = new URLSearchParams(p[8]);
      sp.__url = this;
      Object.defineProperty(this, '__sp', { value: sp });
    }
    __apply(p) { if (p) { this.__p = p.split('\x1f'); } } // op urlSet returns parts like urlParse
    get searchParams() { if (!this || !this.__sp) throw new TypeError('Illegal invocation'); return this.__sp; }
    toString() { if (!this || !this.__p) throw new TypeError('Illegal invocation'); return this.href; }
    toJSON() { if (!this || !this.__p) throw new TypeError('Illegal invocation'); return this.href; }
    static canParse(url, base) { return parse(url, base) !== null; }
    static parse(url, base) { try { return new URL(url, base); } catch (e) { return null; } }
  }
  PARTS.forEach((k, i) => {
    def(URL.prototype, k, {
      get() { return this.__p[i]; },
      set: k === 'origin' ? undefined : function (v) {
        if (k === 'href') {
          const p = parse(lone(v));
          if (!p) throw new TypeError("Failed to set the 'href' property on 'URL': Invalid URL");
          this.__p = p;
        } else this.__apply(N(OP.urlSet, this.__p[0], k, lone(v)));
        if (k === 'href' || k === 'search') this.__sp.__parse(this.__p[8].replace(/^\?/, ''));
      },
      enumerable: true,
    });
  });
  // URL.createObjectURL / revokeObjectURL: web.js (it keeps the Blob for workers).
  // WebIDL shape (url/idlharness): operations and attributes are enumerable, accessors are
  // named "get x" / "set x", missing required arguments throw a TypeError, and interface
  // objects are non-enumerable globals.
  const idl = (o, iface, req) => {
    for (const k of Object.getOwnPropertyNames(o)) {
      if (['constructor', 'prototype', 'length', 'name'].includes(k) || k.startsWith('__')) continue;
      const d = Object.getOwnPropertyDescriptor(o, k);
      if (d.get) Object.defineProperty(d.get, 'name', { value: 'get ' + k });
      if (d.set) Object.defineProperty(d.set, 'name', { value: 'set ' + k });
      const f = d.value, n = req[k] || 0;
      if (typeof f === 'function' && n) {
        d.value = { [k](...a) { if (a.length < n) throw new TypeError("Failed to execute '" + k + "' on '" + iface + "': " + n + ' argument(s) required, but only ' + a.length + ' present.'); return f.apply(this, a); } }[k];
        Object.defineProperty(d.value, 'length', { value: n });
      }
      d.enumerable = true;
      Object.defineProperty(o, k, d);
    }
  };
  idl(URL, 'URL', { parse: 1, canParse: 1 });
  idl(URL.prototype, 'URL', {});
  idl(URLSearchParams.prototype, 'URLSearchParams', { append: 2, delete: 1, get: 1, getAll: 1, has: 1, set: 2, forEach: 1 });
  Object.defineProperty(URLSearchParams.prototype, Symbol.iterator, { value: URLSearchParams.prototype.entries, writable: true, configurable: true });
  def(W, 'URL', { value: URL, writable: true });
  // HTML "encoding-parse a URL" (<a>/<area> URL decomposition): webstd/encoding.rs op 54.
  // Pages only: a worker has no document encoding.
  if (W.__sarko_webstd) Object.defineProperty(W, '__sarko_docurl', { value: (input, base) => { docEnc = 1; try { return new URL(input, base); } finally { docEnc = 0; } } });
  if (W.__sarko_webstd) def(W, 'webkitURL', { value: URL, writable: true }); // Chromium's alias, windows only
  def(W, 'URLSearchParams', { value: URLSearchParams, writable: true });
})(globalThis);
