// Web platform APIs layered on prelude.js. Everything lives in the tab's JS heap (arena).
(function () {
  // fetch / XMLHttpRequest over native op 40; responses arrive via __sarko_fetch_head, _chunk, _end.
  const pending = new Map();
  const native = globalThis.__sarko_native;
  delete globalThis.__sarko_native;

  // Headers: webstd/headers.js (Fetch spec, guards, sort-and-combine); HI reaches its internals.
  const HI = globalThis.__sarko_headers_internal;
  delete globalThis.__sarko_headers_internal;
  const Headers = globalThis.Headers;

  // UTF-8 decoding in native code (op 51 takes a binary string: one char per byte).
  const latin1 = (u) => { let s = ''; for (let i = 0; i < u.length; i += 8192) s += String.fromCharCode.apply(null, u.subarray(i, i + 8192)); return s; };
  const utf8 = (u) => (u.length ? native(51, latin1(u)) : '');
  const toBytes = (b) => {
    if (b == null) return new Uint8Array(0);
    if (b instanceof ArrayBuffer) return new Uint8Array(b);
    if (ArrayBuffer.isView(b)) return new Uint8Array(b.buffer, b.byteOffset, b.byteLength);
    if (b._b instanceof Uint8Array) return b._b; // forms.js Blob
    return new TextEncoder().encode(typeof b === 'string' ? b : b._t !== undefined ? b._t : String(b));
  };

  // A response body: chunks as they arrive from the network (or all at once), then done.
  class BodySource {
    constructor() { this.chunks = []; this.done = false; this.error = null; this.wait = []; }
    push(u8) { this.chunks.push(u8); this.wake(); }
    end(err) { this.done = true; this.error = err || null; this.wake(); }
    wake() { const w = this.wait; this.wait = []; w.forEach((f) => f()); }
    // Resolves on the next chunk or the end (stream readers wait for either).
    changed() { return this.done ? Promise.resolve() : new Promise((r) => this.wait.push(r)); }
    // Resolves once the body is complete. (It used to resolve on the first chunk too, so
    // text()/json()/arrayBuffer() and XHR saw only the first network read of larger bodies.)
    settled() { return this.done ? Promise.resolve() : this.changed().then(() => this.settled()); }
    all() {
      return this.settled().then(() => {
        if (this.error) throw new TypeError('Failed to fetch: ' + this.error);
        if (this.chunks.length === 1) return this.chunks[0];
        let n = 0;
        for (const c of this.chunks) n += c.length;
        const out = new Uint8Array(n);
        let o = 0;
        for (const c of this.chunks) { out.set(c, o); o += c.length; }
        this.chunks = [out];
        return out;
      });
    }
    // ponytail: a reader object, not a full WHATWG ReadableStream (no tee/pipeTo/locking).
    stream() {
      let i = 0;
      const src = this;
      const read = () => {
        if (i < src.chunks.length) return Promise.resolve({ done: false, value: src.chunks[i++] });
        if (src.done) return src.error ? Promise.reject(new TypeError(src.error)) : Promise.resolve({ done: true, value: undefined });
        return src.changed().then(read);
      };
      return {
        locked: false,
        getReader() { return { read, releaseLock() {}, cancel() { i = Infinity; return Promise.resolve(); }, closed: src.settled() }; },
        cancel() { i = Infinity; return Promise.resolve(); },
        [Symbol.asyncIterator]() { return { next: read, return() { return Promise.resolve({ done: true }); } }; },
      };
    }
  }

  // Response (Fetch "Response class"): metadata in private slots, attributes on the prototype.
  // The browser's own responses (network, error, redirect) pass INTERNAL to skip the checks
  // that apply to page-constructed ones (they may carry 204/304 with a body source).
  const INTERNAL = Symbol('internal');
  const resSlots = new WeakMap();
  const rslot = (r) => { const s = resSlots.get(r); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const NULL_BODY_STATUS = [101, 103, 204, 205, 304];
  const REDIRECT_STATUS = [301, 302, 303, 307, 308];
  // WebIDL unsigned short.
  const u16 = (v) => { const n = Math.trunc(Number(v)); return Number.isFinite(n) ? ((n % 65536) + 65536) % 65536 : 0; };
  class Response {
    constructor(body, init, internal) {
      init = init == null ? {} : init;
      const own = internal === INTERNAL;
      let bytes = body, type = null;
      if (!own && body != null && !(body instanceof BodySource)) [bytes, type] = extractBody(body);
      const status = init.status === undefined ? 200 : own ? Number(init.status) : u16(init.status);
      const statusText = init.statusText === undefined ? '' : String(init.statusText);
      if (!own) {
        // Fetch "initialize a response".
        if (status < 200 || status > 599) throw new RangeError("Failed to construct 'Response': The status provided (" + status + ') is outside the range [200, 599].');
        if (!/^[\t\x20-\x7e\x80-\xff]*$/.test(statusText)) throw new TypeError("Failed to construct 'Response': Invalid statusText");
        if (body != null && NULL_BODY_STATUS.includes(status)) throw new TypeError("Failed to construct 'Response': Response with null body status cannot have body");
      }
      if (bytes instanceof BodySource) this._src = bytes;
      else { this._src = new BodySource(); if (bytes != null) this._src.push(toBytes(bytes)); this._src.end(); }
      this._null = body == null;
      this.bodyUsed = false;
      const headers = HI.create('response', init.headers);
      if (type && !headers.has('content-type')) HI.appendRaw(headers, 'content-type', type);
      resSlots.set(this, { status, statusText, headers, url: own ? init.url || '' : '', type: own ? init.type || 'basic' : 'default', redirected: false });
    }
    get body() { if (this._null) return null; if (!this._stream) this._stream = this._src.stream(); return this._stream; }
    bytes() { if (this.bodyUsed) return Promise.reject(new TypeError('Body has already been consumed.')); this.bodyUsed = true; return this._src.all().then((u) => u.slice()); }
    arrayBuffer() { return this.bytes().then((u) => u.buffer); }
    text() { return this.bytes().then(utf8); }
    json() { return this.text().then(JSON.parse); }
    blob() { return this.bytes().then((u) => new Blob([u], { type: this.headers.get('content-type') || '' })); }
    formData() { return this.bytes().then((u) => parseFormData(u, this.headers.get('content-type'))); }
    clone() {
      const q = rslot(this);
      if (this.bodyUsed) throw new TypeError("Failed to execute 'clone' on 'Response': Response body is already used");
      const r = new Response(this._null ? null : this._src, { status: q.status, statusText: q.statusText, url: q.url, type: q.type }, INTERNAL);
      const c = rslot(r);
      c.headers = HI.create(HI.guard(q.headers), undefined);
      for (const [n, v] of HI.list(q.headers)) HI.appendRaw(c.headers, n, v);
      c.redirected = q.redirected;
      return r;
    }
    // Fetch Response.json(): the serialized data with application/json unless init sets a type.
    static json(data, init) {
      const text = JSON.stringify(data);
      if (text === undefined) throw new TypeError("Failed to execute 'json' on 'Response': The data is not JSON serializable");
      const bytes = new TextEncoder().encode(text);
      init = init == null ? {} : init;
      const status = init.status === undefined ? 200 : u16(init.status);
      if (status < 200 || status > 599) throw new RangeError("Failed to execute 'json' on 'Response': The status provided (" + status + ') is outside the range [200, 599].');
      if (NULL_BODY_STATUS.includes(status)) throw new TypeError("Failed to execute 'json' on 'Response': Response with null body status cannot have body");
      const statusText = init.statusText === undefined ? '' : String(init.statusText);
      if (!/^[\t\x20-\x7e\x80-\xff]*$/.test(statusText)) throw new TypeError("Failed to execute 'json' on 'Response': Invalid statusText");
      const r = new Response(bytes, { status, statusText, type: 'default' }, INTERNAL);
      const h = rslot(r).headers;
      if (init.headers !== undefined) for (const [n, v] of HI.list(new Headers(init.headers))) HI.appendRaw(h, n, v);
      if (!h.has('content-type')) HI.appendRaw(h, 'content-type', 'application/json');
      return r;
    }
    static redirect(url, status) {
      let parsed;
      const base = (globalThis.document && document.baseURI) || (globalThis.location && location.href);
      try { parsed = new URL(String(url), base && base !== 'about:blank' ? base : undefined); } catch (e) { throw new TypeError("Failed to execute 'redirect' on 'Response': Invalid URL"); }
      status = status === undefined ? 302 : u16(status);
      if (!REDIRECT_STATUS.includes(status)) throw new RangeError("Failed to execute 'redirect' on 'Response': Invalid status code");
      const r = new Response(null, { status, type: 'default' }, INTERNAL);
      const h = rslot(r).headers;
      HI.appendRaw(h, 'location', parsed.href);
      HI.guard(h, 'immutable');
      return r;
    }
    static error() { const r = new Response(null, { status: 0, type: 'error' }, INTERNAL); HI.guard(r.headers, 'immutable'); return r; }
  }
  for (const k of ['type', 'url', 'redirected', 'status', 'statusText', 'headers']) {
    Object.defineProperty(Response.prototype, k, { get() { return rslot(this)[k]; }, configurable: true, enumerable: true });
  }
  Object.defineProperty(Response.prototype, 'ok', { get() { const s = rslot(this).status; return s >= 200 && s <= 299; }, configurable: true, enumerable: true });

  // Fetch "extract a body" for page-provided bodies: [bytes or original value, Content-Type].
  // FormData is encoded here so its boundary and the Content-Type agree (forms.js encoder).
  function extractBody(b) {
    if (globalThis.FormData && b instanceof FormData && globalThis.__sarko_body) {
      const [text, binary, ct] = globalThis.__sarko_body(b);
      const u = binary ? Uint8Array.from(text, (c) => c.charCodeAt(0)) : new TextEncoder().encode(text);
      return [u, ct];
    }
    return [b, bodyType(b)];
  }

  // Fetch "package data" for formData(): multipart/form-data or application/x-www-form-urlencoded.
  const fromLatin1 = (s) => utf8(Uint8Array.from(s, (c) => c.charCodeAt(0)));
  function parseFormData(u, ct) {
    const essence = String(ct || '').split(';')[0].trim().toLowerCase();
    const fd = new FormData();
    if (essence === 'application/x-www-form-urlencoded') {
      for (const [k, v] of new URLSearchParams(utf8(u))) fd.append(k, v);
      return fd;
    }
    if (essence === 'multipart/form-data') {
      const m = /;\s*boundary=(?:"([^"]+)"|([^;]+))/i.exec(String(ct));
      if (!m) throw new TypeError('Could not parse content as FormData.');
      const boundary = '--' + (m[1] || m[2]).trim();
      const parts = latin1(u).split(boundary);
      if (parts.length < 3) throw new TypeError('Could not parse content as FormData.');
      for (let i = 1; i < parts.length - 1; i++) {
        const part = parts[i].replace(/^\r\n/, '');
        const end = part.indexOf('\r\n\r\n');
        if (end < 0) throw new TypeError('Could not parse content as FormData.');
        const head = part.slice(0, end);
        let data = part.slice(end + 4);
        if (data.endsWith('\r\n')) data = data.slice(0, -2);
        const name = /name="([^"]*)"/i.exec(head);
        if (!name) throw new TypeError('Could not parse content as FormData.');
        const file = /filename="([^"]*)"/i.exec(head);
        if (file) {
          const type = (/content-type:\s*([^\r\n]*)/i.exec(head) || [])[1] || 'text/plain';
          fd.append(fromLatin1(name[1]), new File([Uint8Array.from(data, (c) => c.charCodeAt(0))], fromLatin1(file[1]), { type }));
        } else fd.append(fromLatin1(name[1]), fromLatin1(data));
      }
      return fd;
    }
    throw new TypeError('Could not parse content as FormData.');
  }


  // Body as text for Request.text() and the fallback when forms.js (__sarko_body, which also
  // sends binary bodies as bytes) is not loaded.
  // Fetch "extract a body": the Content-Type each body kind implies (FormData's boundary is
  // chosen when the request is sent, by forms.js).
  function bodyType(b) {
    if (b == null) return null;
    if (typeof b === 'string') return 'text/plain;charset=UTF-8';
    if (globalThis.URLSearchParams && b instanceof URLSearchParams) return 'application/x-www-form-urlencoded;charset=UTF-8';
    if (globalThis.Blob && b instanceof Blob) return b.type || null;
    return null;
  }
  function bodyText(b) {
    if (b == null) return '';
    if (typeof b === 'string') return b;
    if (b instanceof ArrayBuffer) b = new Uint8Array(b);
    if (ArrayBuffer.isView(b)) { let s = ''; const u = new Uint8Array(b.buffer, b.byteOffset, b.byteLength); for (let i = 0; i < u.length; i++) s += String.fromCharCode(u[i]); return s; }
    if (b._t !== undefined) return b._t;
    return String(b);
  }
  function startFetch(url, method, body, headers) {
    // forms.js encodes FormData / URLSearchParams / Blob / ArrayBuffer bodies: [text, binary?, content type].
    const enc = globalThis.__sarko_body ? globalThis.__sarko_body(body) : [bodyText(body), 0, ''];
    const h = new Headers(headers);
    if (enc[2] && !h.has('content-type')) h.set('content-type', enc[2]);
    let hs = '';
    h.forEach((v, k) => { hs += k + ':' + String(v).replace(/[\r\n]/g, ' ') + '\n'; });
    const id = native(40, String(url), method || 'GET', enc[0], hs, enc[1]);
    // Resolves with the head ({ status, ct, url, src }) once it arrives; the body keeps
    // filling `src` (__sarko_fetch_chunk) until __sarko_fetch_end.
    return new Promise((resolve, reject) => pending.set(id, { resolve, reject, url: String(url), src: null }));
  }

  globalThis.__sarko_fetch_head = (id, payload) => {
    const p = pending.get(id);
    if (!p || p.src) return;
    const a = payload.indexOf('\n');
    const b = payload.indexOf('\n', a + 1);
    const c = payload.indexOf('\n', b + 1);
    const headers = [];
    if (c >= 0) for (const line of payload.slice(c + 1).split('\n')) { const i = line.indexOf(': '); if (i > 0) headers.push([line.slice(0, i), line.slice(i + 2)]); }
    p.src = new BodySource();
    p.resolve({ status: Number(payload.slice(0, a)), ct: payload.slice(a + 1, b), url: payload.slice(b + 1, c < 0 ? undefined : c) || p.url, headers, src: p.src });
  };
  globalThis.__sarko_fetch_chunk = (id, buf) => {
    const p = pending.get(id);
    if (p && p.src) p.src.push(new Uint8Array(buf));
  };
  globalThis.__sarko_fetch_end = (id, err) => {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    if (p.src) p.src.end(err);
    else p.reject(new TypeError('Failed to fetch: ' + (err || 'no response')));
  };

  // Fetch spec: fetch(input) reads the Request's internal state (`reqSlots`), never its public
  // properties; pages probe this by redefining url/method/body on an instance (YouTube's
  // fetch-integrity check posts a data: Request disguised as a player request).
  globalThis.fetch = function (input, init) {
    let r;
    try { r = new Request(input, init); } catch (e) { return Promise.reject(e); }
    const q = reqSlots.get(r);
    if (q.signal && q.signal.aborted) return Promise.reject(q.signal.reason || new DOMException('The operation was aborted.', 'AbortError'));
    return startFetch(q.url, q.method, q.body, q.headers).then(
      (res) => {
        const r = new Response(res.src, { status: res.status, statusText: /^data:/i.test(res.url) ? 'OK' : '', url: res.url, type: 'basic' }, INTERNAL);
        const list = res.headers.length ? res.headers : res.ct ? [['content-type', res.ct]] : [];
        for (const [n, v] of list) if (!/^set-cookie2?$/i.test(n)) HI.appendRaw(r.headers, n, v);
        HI.guard(r.headers, 'immutable');
        return r;
      }
    );
  };
  globalThis.Headers = Headers;
  // For TextDecoder below (a later IIFE without the native handle).
  Object.defineProperty(globalThis, '__sarko_utf8', { value: utf8 });
  globalThis.Response = Response;
  const reqSlots = new WeakMap();
  const slot = (r) => { const q = reqSlots.get(r); if (!q) throw new TypeError('Illegal invocation'); return q; };
  globalThis.Request = class Request {
    constructor(input, init) {
      if (new.target === undefined) throw new TypeError("Constructor Request requires 'new'");
      init = init == null ? {} : init;
      const src = input instanceof Request ? slot(input) : null;
      const base = (globalThis.document && document.baseURI) || (globalThis.location && location.href);
      let url;
      if (src) url = src.url;
      else {
        let parsed;
        try { parsed = new URL(String(input), base && base !== 'about:blank' ? base : undefined); } catch (e) { throw new TypeError("Failed to construct 'Request': Invalid URL"); }
        if (parsed.username || parsed.password) throw new TypeError("Failed to construct 'Request': Request cannot be constructed from a URL that includes credentials");
        url = parsed.href;
      }
      if (init.window !== undefined && init.window !== null) throw new TypeError("Failed to construct 'Request': 'window' can only be null");
      if (init.mode === 'navigate') throw new TypeError("Failed to construct 'Request': Cannot construct a Request with a RequestInit whose mode member is set as 'navigate'");
      if (init.referrer !== undefined && String(init.referrer) !== '') {
        try { new URL(String(init.referrer), base && base !== 'about:blank' ? base : undefined); } catch (e) { throw new TypeError("Failed to construct 'Request': Invalid referrer URL"); }
      }
      // Fetch "normalize a method": only the six standard methods are uppercased.
      let method = src ? src.method : 'GET';
      if (init.method !== undefined) {
        method = String(init.method);
        if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(method)) throw new TypeError("Failed to construct 'Request': '" + method + "' is not a valid HTTP method.");
        if (/^(connect|trace|track)$/i.test(method)) throw new TypeError("Failed to construct 'Request': '" + method + "' HTTP method is unsupported.");
        if (/^(delete|get|head|options|post|put)$/i.test(method)) method = method.toUpperCase();
      }
      const mode = init.mode || (src ? src.mode : 'cors');
      if (mode === 'no-cors' && !['GET', 'HEAD', 'POST'].includes(method)) throw new TypeError("Failed to construct 'Request': '" + method + "' is unsupported in no-cors mode.");
      if ((init.cache || (src ? src.cache : 'default')) === 'only-if-cached' && mode !== 'same-origin') throw new TypeError("Failed to construct 'Request': 'only-if-cached' can be set only with 'same-origin' mode");
      let body = init.body !== undefined ? init.body : src ? src.body : null;
      let bodyCt = null;
      if (init.body != null) [body, bodyCt] = extractBody(init.body);
      if (body != null && (method === 'GET' || method === 'HEAD')) throw new TypeError('Request with GET/HEAD method cannot have body.');
      reqSlots.set(this, {
        url, method, body,
        headers: HI.create((init.mode || (src ? src.mode : 'cors')) === 'no-cors' ? 'request-no-cors' : 'request', init.headers !== undefined ? init.headers : src ? src.headers : undefined),
        signal: init.signal !== undefined ? init.signal : src ? src.signal : null,
        credentials: init.credentials || (src ? src.credentials : 'same-origin'),
        mode: init.mode || (src ? src.mode : 'cors'),
        cache: init.cache || (src ? src.cache : 'default'),
        redirect: init.redirect || (src ? src.redirect : 'follow'),
        referrer: init.referrer !== undefined ? String(init.referrer) : src ? src.referrer : 'about:client',
        referrerPolicy: init.referrerPolicy || (src ? src.referrerPolicy : ''),
        integrity: init.integrity || (src ? src.integrity : ''),
        keepalive: init.keepalive !== undefined ? !!init.keepalive : src ? src.keepalive : false,
        used: false, stream: null,
      });
      // Fetch Request constructor: the body's Content-Type goes into the headers if missing.
      const bt = bodyCt;
      if (bt && !this.headers.has('content-type')) this.headers.append('content-type', bt);
    }
    get body() {
      const q = slot(this);
      if (q.body == null) return null;
      if (!q.stream) { const b = new BodySource(); b.push(toBytes(q.body)); b.end(); q.stream = b.stream(); }
      return q.stream;
    }
    bytes() {
      const q = slot(this);
      if (q.signal && q.signal.aborted) return Promise.reject(q.signal.reason !== undefined ? q.signal.reason : new DOMException('The operation was aborted.', 'AbortError'));
      if (q.used) return Promise.reject(new TypeError('Body has already been consumed.'));
      q.used = true;
      return Promise.resolve(q.body == null ? new Uint8Array(0) : toBytes(q.body).slice());
    }
    formData() { return this.bytes().then((u) => parseFormData(u, this.headers.get('content-type'))); }
    arrayBuffer() { return this.bytes().then((u) => u.buffer); }
    text() { return this.bytes().then(utf8); }
    json() { return this.text().then(JSON.parse); }
    blob() { const t = this.headers.get('content-type') || ''; return this.bytes().then((u) => new Blob([u], { type: t })); }
    clone() { if (slot(this).used) throw new TypeError('Body has already been consumed.'); return new Request(this); }
  };
  for (const k of ['url', 'method', 'headers', 'signal', 'credentials', 'mode', 'cache', 'redirect', 'referrer', 'referrerPolicy', 'integrity', 'keepalive']) {
    Object.defineProperty(globalThis.Request.prototype, k, { get() { return slot(this)[k]; }, configurable: true, enumerable: true });
  }
  Object.defineProperty(globalThis.Request.prototype, 'bodyUsed', { get() { return slot(this).used; }, configurable: true, enumerable: true });
  Object.defineProperty(globalThis.Request.prototype, 'destination', { get() { slot(this); return ''; }, configurable: true, enumerable: true });
  for (const [k, v] of [['isReloadNavigation', false], ['isHistoryNavigation', false], ['duplex', 'half']]) {
    Object.defineProperty(globalThis.Request.prototype, k, { get() { slot(this); return v; }, configurable: true, enumerable: true });
  }
  const Request = globalThis.Request;

  class XMLHttpRequest {
    constructor() { this.readyState = 0; this.status = 0; this.responseText = ''; this.response = ''; this.responseType = ''; this._h = {}; this.onload = null; this.onerror = null; this.onreadystatechange = null; this._l = {}; }
    open(method, url) { this._m = method; this._u = url; this.readyState = 1; }
    setRequestHeader(k, v) { this._h[k] = v; }
    // XHR: combined values, set-cookie hidden; getAllResponseHeaders sorts lowercase names.
    getResponseHeader(k) {
      if (!this._hl) return null;
      const n = String(k).toLowerCase();
      const vs = this._hl.filter((e) => e[0].toLowerCase() === n && !/^set-cookie2?$/.test(n)).map((e) => e[1]);
      return vs.length ? vs.join(', ') : null;
    }
    getAllResponseHeaders() {
      if (!this._hl) return '';
      const names = [...new Set(this._hl.map((e) => e[0].toLowerCase()).filter((n) => !/^set-cookie2?$/.test(n)))].sort();
      return names.map((n) => n + ': ' + this.getResponseHeader(n) + '\r\n').join('');
    }
    addEventListener(t, fn) { (this._l[t] = this._l[t] || []).push(fn); }
    removeEventListener(t, fn) { const l = this._l[t]; if (l) { const i = l.indexOf(fn); if (i >= 0) l.splice(i, 1); } }
    _emit(t) {
      const ev = { type: t, target: this };
      if (typeof this['on' + t] === 'function') this['on' + t](ev);
      for (const fn of this._l[t] || []) fn.call(this, ev);
    }
    send(body) {
      const fail = () => { this.readyState = 4; this._emit('readystatechange'); this._emit('error'); this._emit('loadend'); };
      startFetch(this._u, this._m, body, this._h).then((r) => {
        this.status = r.status; this._ct = r.ct; this.responseURL = r.url; this._hl = r.headers.length ? r.headers : r.ct ? [['content-type', r.ct]] : [];
        this.readyState = 2; this._emit('readystatechange');
        return r.src.all().then((u) => {
          const t = this.responseType;
          if (t === 'arraybuffer') this.response = u.slice().buffer;
          else if (t === 'blob') this.response = new Blob([u], { type: r.ct });
          else {
            this.responseText = utf8(u);
            this.response = t === 'json' ? (() => { try { return JSON.parse(this.responseText); } catch (e) { return null; } })() : this.responseText;
          }
          this.readyState = 4; this._emit('readystatechange'); this._emit('load'); this._emit('loadend');
        });
      }).catch(fail);
    }
    abort() {}
  }
  XMLHttpRequest.DONE = 4;
  globalThis.XMLHttpRequest = XMLHttpRequest;
  globalThis.navigator.sendBeacon = function (url, data) { startFetch(url, 'POST', bodyText(data)).catch(() => {}); return true; };
})();

(function () {
  // base64, Blob (encoding, URL, crypto: webstd/dom.js).
  const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  globalThis.btoa = globalThis.btoa || ((s) => {
    s = String(s); let out = '';
    for (let i = 0; i < s.length; i += 3) {
      const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + (i + 1 < s.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < s.length ? B64[n & 63] : '=');
    }
    return out;
  });
  globalThis.atob = globalThis.atob || ((s) => {
    s = String(s).replace(/[^A-Za-z0-9+/]/g, ''); let out = '';
    for (let i = 0; i < s.length; i += 4) {
      const n = (B64.indexOf(s[i]) << 18) | (B64.indexOf(s[i + 1]) << 12) | ((B64.indexOf(s[i + 2]) & 63) << 6) | (B64.indexOf(s[i + 3]) & 63);
      out += String.fromCharCode((n >> 16) & 255);
      if (s[i + 2] !== undefined) out += String.fromCharCode((n >> 8) & 255);
      if (s[i + 3] !== undefined) out += String.fromCharCode(n & 255);
    }
    return out;
  });
  globalThis.Blob = globalThis.Blob || class Blob { constructor(parts) { this._t = (parts || []).join(''); this.size = this._t.length; } text() { return Promise.resolve(this._t); } };
  globalThis.CSS = globalThis.CSS || { supports: () => true };
})();

(function () {
  // DOM node classes, custom elements and shadow DOM over the Blitz ops (jsdom.rs):
  // 41 custom-element candidates in a subtree, 42 createComment, 43 clone, 44 template
  // contents, 45 attachShadow, 46 host/shadow-root link, 47 isConnected, 48 tree navigation,
  // 49 composed event path, 50 inert (inside template contents).
  const { D, N, OP, wrap, wrappers, idOf } = globalThis.__sarko_dom;
  delete globalThis.__sarko_dom;
  // A child frame's window.frameElement is this document's element, wrapped by this realm.
  Object.defineProperty(globalThis, '__sarko_wrap', { value: wrap });
  const Node = globalThis.Node, Element = globalThis.Element, Text = globalThis.Text;
  const report = (e) => console.error(String(e) + (e && e.stack ? '\n' + e.stack : ''));

  const consts = { ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4, PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11,
    DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16 };
  Object.assign(Node, consts);
  Object.assign(Node.prototype, consts);

  const nav = (n, w) => wrap(N(48, n.__id, w));
  Object.defineProperties(Node.prototype, {
    firstChild: { get() { return nav(this, 2); }, configurable: true },
    lastChild: { get() { return nav(this, 3); }, configurable: true },
    nextSibling: { get() { return nav(this, 0); }, configurable: true },
    previousSibling: { get() { return nav(this, 1); }, configurable: true },
    isConnected: { get() { return !!N(47, this.__id); }, configurable: true },
  });
  Node.prototype.getRootNode = function (opts) {
    let n = this;
    for (;;) {
      const p = n.parentNode;
      if (p) { n = p; continue; }
      if (opts && opts.composed && n instanceof ShadowRoot) { n = n.host; continue; }
      return n;
    }
  };
  Node.prototype.isSameNode = function (o) { return this === o; };
  Node.prototype.isEqualNode = function (o) { return !!o && this.nodeType === o.nodeType && (this.nodeType === 1 ? this.outerHTML === o.outerHTML : this.textContent === o.textContent); };
  Node.prototype.compareDocumentPosition = function (o) {
    if (o === this) return 0;
    if (this.contains(o)) return 20;
    if (o.contains(this)) return 10;
    const path = (n) => { const p = []; for (; n; n = n.parentNode) p.unshift(n); return p; };
    const a = path(this), b = path(o);
    if (a[0] !== b[0]) return 1 | 32;
    let i = 0;
    while (a[i] === b[i]) i++;
    for (let s = a[i]; s; s = s.nextSibling) if (s === b[i]) return 4;
    return 2;
  };
  Node.prototype.normalize = function () {};
  Element.prototype.hasAttributes = function () { return this.getAttributeNames().length > 0; };
  // attributes as a NamedNodeMap-like array of Attr-like records.
  Object.defineProperty(Element.prototype, 'attributes', {
    get() {
      const el = this;
      const list = this.getAttributeNames().map((name) => ({ name, localName: name, nodeName: name, value: el.getAttribute(name), nodeValue: el.getAttribute(name), specified: true, ownerElement: el, namespaceURI: null, prefix: null }));
      for (const a of list) if (!(a.name in list)) list[a.name] = a; // named access (jQuery 1.x)
      list.item = (i) => list[i] || null;
      list.getNamedItem = (n) => list.find((a) => a.name === String(n).toLowerCase()) || null;
      list.getNamedItemNS = (_, n) => list.getNamedItem(n);
      list.removeNamedItem = (n) => { const a = list.getNamedItem(n); el.removeAttribute(n); return a; };
      list.setNamedItem = (a) => { el.setAttribute(a.name, a.value); return null; };
      return list;
    },
    configurable: true,
  });
  Element.prototype.getAttributeNS = function (_, k) { return this.getAttribute(k); };
  Element.prototype.setAttributeNS = function (_, k, v) { this.setAttribute(String(k).replace(/^.*:/, ''), v); };
  Element.prototype.removeAttributeNS = function (_, k) { this.removeAttribute(k); };
  Element.prototype.hasAttributeNS = function (_, k) { return this.hasAttribute(k); };
  Element.prototype.replaceWith = function (...ns) { const p = this.parentNode; if (!p) return; const nx = this.nextSibling; this.remove(); for (const n of ns) p.insertBefore(typeof n === 'string' ? document.createTextNode(n) : n, nx); };
  Element.prototype.animate = function () { return { finished: Promise.resolve(), cancel() {}, finish() {}, play() {}, pause() {}, addEventListener() {}, onfinish: null }; };
  Element.prototype.getAnimations = function () { return []; };
  Element.prototype.getClientRects = function () { return [this.getBoundingClientRect()]; };
  Element.prototype.scrollTo = Element.prototype.scroll = Element.prototype.scrollBy = function () {};
  // Pointer capture (Pointer Events 3), native: Blitz retargets the pointer's events to the
  // element and fires gotpointercapture / lostpointercapture (op pointerCapture).
  const capture = (el, id, mode) => {
    const r = N(OP.pointerCapture, el.__id, Number(id), mode);
    if (r === -1) throw new DOMException("Failed to execute 'setPointerCapture': No active pointer with the given id is found.", 'NotFoundError');
    if (r === -2) throw new DOMException("Failed to execute 'setPointerCapture': The element is not connected.", 'InvalidStateError');
    return r === 1;
  };
  Element.prototype.setPointerCapture = function (id) { capture(this, id, 0); };
  Element.prototype.releasePointerCapture = function (id) { capture(this, id, 1); };
  Element.prototype.hasPointerCapture = function (id) { return capture(this, id, 2); };
  Element.prototype.checkVisibility = function () { return true; };
  Object.defineProperty(Element.prototype, 'outerHTML', {
    get() { const t = this.localName; const at = this.getAttributeNames().map((k) => ' ' + k + '="' + String(this.getAttribute(k)).replace(/&/g, '&amp;').replace(/"/g, '&quot;') + '"').join(''); return '<' + t + at + '>' + this.innerHTML + '</' + t + '>'; },
    set(v) { const p = this.parentNode; if (!p) return; const t = document.createElement('template'); t.innerHTML = v; p.insertBefore(t.content, this); this.remove(); },
    configurable: true,
  });
  for (const k of ['scrollTop', 'scrollLeft']) Object.defineProperty(Element.prototype, k, { get() { return 0; }, set() {}, configurable: true });
  for (const [k, i] of [['offsetTop', 1], ['offsetLeft', 0]]) Object.defineProperty(Element.prototype, k, { get() { return this.getBoundingClientRect()[i ? 'top' : 'left']; }, configurable: true });
  for (const k of ['scrollWidth', 'clientWidth']) Object.defineProperty(Element.prototype, k, { get() { return this.getBoundingClientRect().width; }, configurable: true });
  for (const k of ['scrollHeight', 'clientHeight']) Object.defineProperty(Element.prototype, k, { get() { return this.getBoundingClientRect().height; }, configurable: true });
  Object.defineProperty(Element.prototype, 'offsetParent', { get() { return this.parentElement; }, configurable: true });

  class CharacterData extends Node {
    get length() { return this.data.length; }
    appendData(s) { this.data += s; }
    get wholeText() { return this.data; }
  }
  Object.setPrototypeOf(Text.prototype, CharacterData.prototype);
  class Comment extends CharacterData { get nodeName() { return '#comment'; } }
  class CDATASection extends Text {}
  class ProcessingInstruction extends CharacterData {}
  class DocumentType extends Node {}
  class Attr extends Node {}
  Object.assign(globalThis, { CDATASection, ProcessingInstruction, DocumentType, Attr });

  class DocumentFragment extends Node {
    get nodeType() { return 11; }
    get nodeName() { return '#document-fragment'; }
    getElementById(id) { return this.querySelector('#' + CSS.escape(String(id))); }
  }
  for (const k of ['children', 'childElementCount', 'firstElementChild', 'lastElementChild', 'querySelector', 'querySelectorAll', 'append', 'prepend', 'replaceChildren', 'getElementsByTagName', 'getElementsByClassName', 'innerHTML']) {
    Object.defineProperty(DocumentFragment.prototype, k, Object.getOwnPropertyDescriptor(Element.prototype, k));
  }
  class ShadowRoot extends DocumentFragment {
    get host() { return wrap(N(46, this.__id, 0)); }
    get mode() { return this.__mode || 'open'; }
    get activeElement() { return null; }
    get delegatesFocus() { return false; }
    get slotAssignment() { return 'named'; }
  }

  // CSSOM View hit testing, native (op fromPoint; Blitz's element_from_point semantics).
  document.elementFromPoint = (x, y) => { const l = N(OP.fromPoint, Number(x), Number(y), 0); return l.length ? wrap(l[0]) : null; };
  document.elementsFromPoint = (x, y) => N(OP.fromPoint, Number(x), Number(y), 1).map(wrap);

  function Document() { throw new TypeError('Illegal constructor'); }
  Document.prototype = Object.create(Element.prototype, { constructor: { value: Document, writable: true, configurable: true } });
  Object.setPrototypeOf(document, Document.prototype);

  // --- Custom elements -------------------------------------------------------------------
  const registry = new Map(); // name -> constructor
  const names = new Map(); // constructor -> name
  const waiting = new Map(); // name -> [resolve]
  let upgrading = null;
  const call = (el, cb, ...args) => {
    const f = el[cb];
    if (typeof f === 'function') { try { f.apply(el, args); } catch (e) { report(e); } }
  };

  class HTMLElement extends Element {
    constructor() {
      if (upgrading) {
        const el = upgrading;
        upgrading = null;
        Object.setPrototypeOf(el, new.target.prototype);
        return el;
      }
      const name = names.get(new.target);
      if (!name) throw new TypeError('Illegal constructor');
      const el = Object.create(new.target.prototype);
      el.__id = N(OP.create, name);
      el.__ce = 'custom';
      wrappers.set(el.__id, el);
      return el;
    }
  }

  function upgrade(el, C) {
    if (el.__ce) return;
    el.__ce = 'pending';
    upgrading = el;
    try {
      new C();
      el.__ce = 'custom';
    } catch (e) {
      el.__ce = 'failed';
      report(e);
    } finally {
      upgrading = null;
    }
    if (el.__ce !== 'custom') return;
    const obs = C.__observed;
    if (obs && typeof el.attributeChangedCallback === 'function') {
      for (const a of obs) { const v = el.getAttribute(a); if (v !== null) call(el, 'attributeChangedCallback', a, null, v); }
    }
    if (el.isConnected) call(el, 'connectedCallback');
  }

  // Wrapper classes per tag.
  const tagClass = Object.create(null);
  const def = (name, tags, C) => {
    C = C || class extends HTMLElement {};
    Object.defineProperty(C, 'name', { value: name });
    globalThis[name] = C;
    for (const t of tags) tagClass[t] = C;
    return C;
  };
  const simple = { HTMLDivElement: ['div'], HTMLSpanElement: ['span'], HTMLAnchorElement: ['a'], HTMLImageElement: ['img'], HTMLInputElement: ['input'], HTMLButtonElement: ['button'],
    HTMLFormElement: ['form'], HTMLScriptElement: ['script'], HTMLStyleElement: ['style'], HTMLLinkElement: ['link'], HTMLIFrameElement: ['iframe'], HTMLCanvasElement: ['canvas'],
    HTMLSelectElement: ['select'], HTMLOptionElement: ['option'], HTMLTextAreaElement: ['textarea'], HTMLUListElement: ['ul'], HTMLOListElement: ['ol'], HTMLLIElement: ['li'],
    HTMLParagraphElement: ['p'], HTMLHeadingElement: ['h1', 'h2', 'h3', 'h4', 'h5', 'h6'], HTMLBodyElement: ['body'], HTMLHeadElement: ['head'], HTMLHtmlElement: ['html'],
    HTMLMetaElement: ['meta'], HTMLTableElement: ['table'], HTMLTableRowElement: ['tr'], HTMLTableCellElement: ['td', 'th'], HTMLLabelElement: ['label'], HTMLPreElement: ['pre'],
    HTMLBRElement: ['br'], HTMLHRElement: ['hr'], HTMLDialogElement: ['dialog'], HTMLPictureElement: ['picture'], HTMLSourceElement: ['source'], HTMLTitleElement: ['title'],
    HTMLUnknownElement: [], HTMLFieldSetElement: ['fieldset'], HTMLDetailsElement: ['details'], HTMLProgressElement: ['progress'], HTMLObjectElement: ['object'], HTMLEmbedElement: ['embed'] };
  for (const [n, tags] of Object.entries(simple)) def(n, tags);
  const Media = def('HTMLMediaElement', [], class extends HTMLElement {
    play() { return Promise.resolve(); } pause() {} load() {} canPlayType() { return ''; }
    get paused() { return true; } get duration() { return NaN; } get currentTime() { return 0; } set currentTime(v) {}
    get volume() { return 1; } set volume(v) {} get muted() { return this.hasAttribute('muted'); } set muted(v) {}
    get readyState() { return 0; } get buffered() { return { length: 0, start() { return 0; }, end() { return 0; } }; }
  });
  def('HTMLVideoElement', ['video'], class extends Media {});
  def('HTMLAudioElement', ['audio'], class extends Media {});
  def('HTMLTemplateElement', ['template'], class extends HTMLElement { get content() { return wrap(N(44, this.__id)); } });
  def('HTMLSlotElement', ['slot'], class extends HTMLElement {
    get name() { return this.getAttribute('name') || ''; }
    assignedNodes(opts) {
      const root = this.getRootNode();
      const host = root instanceof ShadowRoot ? root.host : null;
      if (!host) return [];
      const name = this.name;
      const out = host.childNodes.filter((n) => (n.nodeType === 1 ? n.getAttribute('slot') || '' : n.nodeType === 3 ? '' : null) === name);
      return opts && opts.flatten ? out.flatMap((n) => (n instanceof globalThis.HTMLSlotElement ? n.assignedNodes(opts) : [n])) : out;
    }
    assignedElements(opts) { return this.assignedNodes(opts).filter((n) => n.nodeType === 1); }
    assign() {}
  });
  class SVGElement extends Element {}
  globalThis.SVGElement = SVGElement;
  globalThis.SVGSVGElement = class SVGSVGElement extends SVGElement { createSVGPoint() { return { x: 0, y: 0, matrixTransform() { return this; } }; } };
  // SVG 2 geometry interfaces: SVGGraphicsElement > SVGGeometryElement > basic shapes.
  // https://svgwg.org/svg2-draft/types.html#InterfaceSVGGeometryElement; path measurement is
  // native (op svgGeometry, webstd/svg.rs).
  class SVGGraphicsElement extends SVGElement {}
  const noPath = () => new DOMException("The element's path is empty or cannot be measured.", 'InvalidStateError');
  class SVGGeometryElement extends SVGGraphicsElement {
    getTotalLength() { const v = N(OP.svgGeometry, this.__id, 0, 0); if (v === null) throw noPath(); return v; }
    getPointAtLength(distance) {
      const d = Number(distance);
      if (!Number.isFinite(d)) throw new TypeError("Failed to execute 'getPointAtLength': The provided float value is non-finite.");
      const p = N(OP.svgGeometry, this.__id, 1, d);
      if (p === null) throw noPath();
      return new DOMPoint(p[0], p[1]);
    }
  }
  globalThis.SVGGraphicsElement = SVGGraphicsElement;
  globalThis.SVGGeometryElement = SVGGeometryElement;
  const shapes = { path: 'SVGPathElement', rect: 'SVGRectElement', circle: 'SVGCircleElement', ellipse: 'SVGEllipseElement', line: 'SVGLineElement', polyline: 'SVGPolylineElement', polygon: 'SVGPolygonElement' };
  for (const t of ['path', 'g', 'circle', 'rect', 'use', 'defs', 'symbol', 'polygon', 'line', 'polyline', 'ellipse', 'text', 'tspan', 'clippath', 'lineargradient', 'radialgradient', 'stop', 'mask', 'filter', 'image', 'foreignobject']) tagClass[t] = SVGElement;
  tagClass.svg = globalThis.SVGSVGElement;
  for (const [t, name] of Object.entries(shapes)) {
    const C = { [name]: class extends SVGGeometryElement {} }[name];
    globalThis[name] = C;
    tagClass[t] = C;
  }

  let autoUpgrade = true;
  let creating = false; // document.createElement in progress: upgrade at creation
  D.make = (id, t) => {
    let o;
    if (t === 1) {
      const tag = N(OP.tag, id);
      const C = tag === 'sarko-fragment' || tag === '#document-fragment' ? DocumentFragment : tag === 'sarko-shadow-root' ? ShadowRoot : tagClass[tag] || HTMLElement;
      o = Object.create(C.prototype);
      o.__id = id;
      wrappers.set(id, o);
      // Upgrade when first seen only if created now (createElement) or connected; detached
      // trees and template contents stay undefined until connected (see react()).
      if (autoUpgrade && registry.size && tag.includes('-') && registry.has(tag) && (creating || N(47, id))) upgrade(o, registry.get(tag));
      return o;
    }
    o = Object.create((t === 3 ? Text : t === 8 ? Comment : Node).prototype);
    o.__id = id;
    wrappers.set(id, o);
    return o;
  };
  D.path = (id) => N(49, id);

  // Upgrade (and if connected, connect) every custom element in a subtree.
  // Insertion upgrades (and connects) custom elements only when the tree is connected (DOM
  // insertion steps); a detached tree or fragment keeps them undefined. `force`: clones and
  // imports into this document, which upgrade at creation (HTML create-an-element).
  // Polymer parses templates in detached fragments of the content's document: upgrading there
  // ran attributeChangedCallback on raw "[[binding]]" attributes (YouTube).
  function react(rootId, connected, force) {
    if (!registry.size || (!force && !connected)) return;
    for (const id of N(41, rootId, 0)) {
      let el = wrappers.get(id);
      if (!el) { autoUpgrade = false; try { el = wrap(id); } finally { autoUpgrade = true; } }
      if (!el.__ce) { const C = registry.get(N(OP.tag, id)); if (C) upgrade(el, C); }
      else if (connected && el.__ce === 'custom') call(el, 'connectedCallback');
    }
  }
  function customIn(id) {
    if (!registry.size) return [];
    const out = [];
    for (const x of N(41, id, 1)) { const el = wrappers.get(x); if (el && el.__ce === 'custom') out.push(el); }
    return out;
  }

  const NP = Node.prototype;
  const origInsert = NP.insertBefore, origRemoveChild = NP.removeChild, origClone = NP.cloneNode;
  NP.insertBefore = function (c, r) {
    if (!registry.size) return origInsert.call(this, c, r);
    const nodes = c instanceof DocumentFragment ? c.childNodes : [c];
    const gone = nodes.flatMap((n) => customIn(n.__id));
    const out = origInsert.call(this, c, r);
    for (const el of gone) call(el, 'disconnectedCallback');
    const connected = this.isConnected;
    for (const n of nodes) react(n.__id, connected);
    return out;
  };
  NP.appendChild = function (c) {
    if (!c || c.__id === undefined) throw new TypeError("Failed to execute 'appendChild': parameter is not a Node");
    if (c === this || (c.contains && c.contains(this))) throw new Error('HierarchyRequestError');
    return this.insertBefore(c, null);
  };
  NP.removeChild = function (c) {
    const gone = customIn(c.__id);
    origRemoveChild.call(this, c);
    for (const el of gone) call(el, 'disconnectedCallback');
    return c;
  };
  NP.remove = function () { const p = this.parentNode; if (p) p.removeChild(this); };
  NP.cloneNode = function (deep) {
    if (this.nodeType === 9) return this;
    const inert = N(50, this.__id); // a clone stays in the template contents' inert document
    const c = wrap(N(43, this.__id, deep ? 1 : 0));
    if (c && !inert) react(c.__id, false, true);
    return c;
  };
  void origClone;
  for (const [proto, key] of [[Element.prototype, 'innerHTML'], [NP, 'textContent']]) {
    const d = Object.getOwnPropertyDescriptor(proto, key);
    Object.defineProperty(proto, key, {
      get: d.get,
      set(v) {
        if (!registry.size || this.nodeType === 3 || this.nodeType === 8) return d.set.call(this, v);
        const gone = this.childNodes.flatMap((n) => customIn(n.__id));
        d.set.call(this, v);
        for (const el of gone) call(el, 'disconnectedCallback');
        const connected = this.isConnected;
        for (const n of this.childNodes) react(n.__id, connected);
      },
      configurable: true,
    });
  }
  Object.defineProperty(DocumentFragment.prototype, 'innerHTML', Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML'));
  const EP = Element.prototype, origSet = EP.setAttribute, origRemoveAttr = EP.removeAttribute;
  EP.setAttribute = function (k, v) {
    const obs = this.__ce === 'custom' && this.constructor.__observed;
    k = Element.__attrKey(this, k);
    if (!obs || !obs.has(k)) return origSet.call(this, k, v);
    const old = this.getAttribute(k);
    origSet.call(this, k, v);
    call(this, 'attributeChangedCallback', k, old, String(v));
  };
  EP.removeAttribute = function (k) {
    const obs = this.__ce === 'custom' && this.constructor.__observed;
    k = Element.__attrKey(this, k);
    if (!obs || !obs.has(k)) return origRemoveAttr.call(this, k);
    const old = this.getAttribute(k);
    if (old === null) return;
    origRemoveAttr.call(this, k);
    call(this, 'attributeChangedCallback', k, old, null);
  };

  globalThis.customElements = {
    define(name, C) {
      name = String(name);
      if (registry.has(name)) throw new Error("Failed to execute 'define': the name \"" + name + '" has already been used');
      if (names.has(C)) throw new Error("Failed to execute 'define': this constructor has already been used");
      let obs = [];
      try { obs = C.observedAttributes || []; } catch (e) { report(e); }
      Object.defineProperty(C, '__observed', { value: new Set(Array.from(obs, (a) => String(a).toLowerCase())), configurable: true });
      registry.set(name, C);
      names.set(C, name);
      for (const id of N(41, 0, 0, name)) {
        const el = wrappers.get(id);
        if (!el) wrap(id);
        else if (!el.__ce) upgrade(el, C);
      }
      const w = waiting.get(name);
      if (w) { waiting.delete(name); for (const f of w) f(C); }
    },
    get(name) { return registry.get(String(name)); },
    getName(C) { return names.get(C) || null; },
    whenDefined(name) {
      name = String(name);
      if (registry.has(name)) return Promise.resolve(registry.get(name));
      return new Promise((res) => { const l = waiting.get(name) || []; l.push(res); waiting.set(name, l); });
    },
    upgrade(root) { if (root) react(root.__id, false, true); },
  };
  globalThis.CustomElementRegistry = function CustomElementRegistry() {};

  EP.attachShadow = function (init) {
    const r = wrap(N(45, this.__id));
    r.__mode = (init && init.mode) || 'open';
    return r;
  };
  Object.defineProperty(EP, 'shadowRoot', { get() { const r = wrap(N(46, this.__id, 1)); return r && r.__mode !== 'closed' ? r : null; }, configurable: true });
  Object.defineProperty(EP, 'assignedSlot', { get() { const p = this.parentNode; const r = p && p.shadowRoot; if (!r) return null; const name = this.getAttribute('slot') || ''; return r.querySelectorAll('slot').find((s) => (s.getAttribute('name') || '') === name) || null; }, configurable: true });

  const created = (id) => { creating = true; try { return wrap(id); } finally { creating = false; } };
  document.createElement = (t) => created(N(OP.create, String(t)));
  document.createElementNS = (ns, t) => created(N(OP.create, String(t), ns == null ? '' : String(ns)));
  document.createComment = (t) => wrap(N(42, t == null ? '' : String(t)));
  // Importing into this document upgrades the copies (template stamping), even from inert contents.
  document.importNode = (n, deep) => { const c = wrap(N(43, n.__id, deep ? 1 : 0)); if (c) react(c.__id, false, true); return c; };
  document.adoptNode = (n) => { if (n.parentNode) n.remove(); return n; };
  document.createRange = () => ({
    setStart() {}, setEnd() {}, setStartBefore() {}, setEndAfter() {}, selectNode() {}, selectNodeContents() {}, collapse() {}, deleteContents() {},
    getBoundingClientRect: () => ({ x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 }), getClientRects: () => [],
    createContextualFragment(html) { const t = document.createElement('template'); t.innerHTML = html; return t.content; },
  });

  // Inert documents (DOMImplementation): nodes live under a '#document-fragment' root, which
  // makes them inert (op 50), so custom elements in them are not upgraded.
  const noUpgrade = (f) => (...a) => { autoUpgrade = false; try { return f(...a); } finally { autoUpgrade = true; } };
  function inertDocument(title) {
    const root = document.createElement('#document-fragment');
    const html = document.createElement('html'), head = document.createElement('head'), body = document.createElement('body');
    root.appendChild(html);
    html.appendChild(head);
    html.appendChild(body);
    const q = (f) => (...a) => root[f](...a);
    return { nodeType: 9, nodeName: '#document', documentElement: html, head, body, title: title || '', defaultView: null, readyState: 'complete',
      createElement: noUpgrade(document.createElement), createElementNS: noUpgrade(document.createElementNS), createTextNode: document.createTextNode, createComment: document.createComment,
      createDocumentFragment: document.createDocumentFragment, importNode: noUpgrade((n, d) => wrap(N(43, n.__id, d ? 1 : 0))), adoptNode: document.adoptNode,
      createTreeWalker: document.createTreeWalker, createRange: document.createRange, querySelector: q('querySelector'), querySelectorAll: q('querySelectorAll'),
      getElementById: (id) => root.querySelector('#' + CSS.escape(String(id))), getElementsByTagName: q('getElementsByTagName'), addEventListener() {}, removeEventListener() {} };
  }
  document.implementation = { createHTMLDocument: inertDocument, createDocument: () => inertDocument(''), createDocumentType: () => null, hasFeature: () => true };

  // document.all: an IsHTMLDDA object made by the engine (falsy, typeof "undefined", but not
  // undefined), with the HTMLAllCollection surface over the live document. polymer-resin tests
  // `value !== document.all`; with document.all undefined every undefined binding value was
  // replaced by "zClosurez" (YouTube's search results stayed hidden).
  // ponytail: no indexed access (document.all[0]); item(i) covers it.
  if (typeof globalThis.__sarko_htmldda === 'function') {
    const all = globalThis.__sarko_htmldda();
    const els = () => document.getElementsByTagName('*');
    Object.defineProperties(all, {
      length: { get: () => els().length },
      namedItem: { value: (n) => document.getElementById(String(n)) || document.querySelector('[name="' + CSS.escape(String(n)) + '"]') },
      item: { value: (i) => (typeof i === 'number' ? els()[i] || null : all.namedItem(i)) },
    });
    Object.defineProperty(document, 'all', { value: all, configurable: true, enumerable: true });
  }
  delete globalThis.__sarko_htmldda;

  // Template contents belong to the template's inert document (HTML "appropriate template
  // contents owner document"): elements made through it are never upgraded. Polymer turns
  // <template is="dom-repeat" items="[[...]]"> into t.ownerDocument.createElement('dom-repeat')
  // and copies the binding attributes onto it; with the main document as owner that element
  // was upgraded and decoded "[[...]]" as data (YouTube result lists).
  let templateDoc = null;
  Object.defineProperty(NP, 'ownerDocument', {
    get() {
      if (this.nodeType === 9) return null;
      if (!N(50, this.__id)) return document;
      return templateDoc || (templateDoc = inertDocument(''));
    },
    configurable: true,
  });

  EP.attachInternals = function () {
    const el = this;
    return { setFormValue() {}, setValidity() {}, checkValidity: () => true, reportValidity: () => true, states: new Set(), form: null, labels: [], willValidate: false,
      validity: { valid: true }, validationMessage: '', get shadowRoot() { return el.shadowRoot; } };
  };
  globalThis.ElementInternals = globalThis.ElementInternals || function ElementInternals() {};

  // --- TreeWalker / NodeIterator ---------------------------------------------------------
  const NodeFilter = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1, SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_CDATA_SECTION: 8,
    SHOW_PROCESSING_INSTRUCTION: 64, SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512, SHOW_DOCUMENT_FRAGMENT: 1024 };
  class TreeWalker {
    constructor(root, what, filter) { this.root = root; this.whatToShow = what === undefined || what === null ? 0xffffffff : what >>> 0; this.filter = filter || null; this.currentNode = root; }
    _ok(n) {
      if (!(this.whatToShow & (1 << (n.nodeType - 1)))) return 3;
      const f = this.filter;
      if (!f) return 1;
      return typeof f === 'function' ? f(n) : f.acceptNode(n);
    }
    nextNode() {
      let node = this.currentNode, result = 1;
      for (;;) {
        while (result !== 2) {
          const c = node.firstChild;
          if (!c) break;
          node = c;
          result = this._ok(node);
          if (result === 1) return (this.currentNode = node);
        }
        let sib = null;
        for (let t = node; t; t = t.parentNode) {
          if (t === this.root) return null;
          sib = t.nextSibling;
          if (sib) break;
        }
        if (!sib) return null;
        node = sib;
        result = this._ok(node);
        if (result === 1) return (this.currentNode = node);
      }
    }
    previousNode() {
      let node = this.currentNode;
      while (node !== this.root) {
        let sib = node.previousSibling;
        while (sib) {
          node = sib;
          let r = this._ok(node);
          while (r !== 2 && node.lastChild) { node = node.lastChild; r = this._ok(node); }
          if (r === 1) return (this.currentNode = node);
          sib = node.previousSibling;
        }
        if (node === this.root || !node.parentNode) return null;
        node = node.parentNode;
        if (this._ok(node) === 1) return (this.currentNode = node);
      }
      return null;
    }
    parentNode() {
      for (let n = this.currentNode; n && n !== this.root; ) { n = n.parentNode; if (n && this._ok(n) === 1) return (this.currentNode = n); }
      return null;
    }
    firstChild() { for (let n = this.currentNode.firstChild; n; n = n.nextSibling) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
    lastChild() { for (let n = this.currentNode.lastChild; n; n = n.previousSibling) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
    nextSibling() { for (let n = this.currentNode.nextSibling; n; n = n.nextSibling) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
    previousSibling() { for (let n = this.currentNode.previousSibling; n; n = n.previousSibling) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
  }
  document.createTreeWalker = (root, what, filter) => new TreeWalker(root, what, filter);
  document.createNodeIterator = (root, what, filter) => {
    const w = new TreeWalker(root, what, filter);
    let first = true;
    return {
      root,
      nextNode() { if (first) { first = false; if (w._ok(root) === 1) return root; } return w.nextNode(); },
      previousNode() { return w.previousNode(); },
      detach() {},
    };
  };

  Object.assign(globalThis, { HTMLElement, CharacterData, Comment, DocumentFragment, ShadowRoot, Document, HTMLDocument: Document, NodeFilter, TreeWalker });

  // HTMLImageElement state from the native image request (vendor/blitz-dom sarko_image_state).
  // https://html.spec.whatwg.org/multipage/embedded-content.html#dom-img-complete: true with no
  // src/srcset, an empty src, or a request that is completely available or broken.
  // #dom-img-naturalwidth: the natural size when completely available, else 0.
  if (globalThis.HTMLImageElement) {
    const IP = globalThis.HTMLImageElement.prototype;
    const st = (el) => N(OP.imageState, el.__id);
    Object.defineProperties(IP, {
      complete: { get() { return st(this)[2] !== 1; }, configurable: true, enumerable: true },
      naturalWidth: { get() { return st(this)[0]; }, configurable: true, enumerable: true },
      naturalHeight: { get() { return st(this)[1]; }, configurable: true, enumerable: true },
    });
  }
})();

(function () {
  // Small constructors many sites assume exist.
  globalThis.Image = globalThis.Image || function Image(w, h) {
    const el = document.createElement('img');
    if (w) el.setAttribute('width', w);
    if (h) el.setAttribute('height', h);
    return el;
  };
  globalThis.Audio = globalThis.Audio || function Audio() { return document.createElement('audio'); };
  globalThis.Option = globalThis.Option || function Option(text, value) { const o = document.createElement('option'); o.textContent = text || ''; if (value !== undefined) o.setAttribute('value', value); return o; };
  globalThis.Worker = globalThis.Worker || class Worker { constructor() { this.onmessage = null; } postMessage() {} terminate() {} addEventListener() {} };
})();

(function () {
  // A no-op canvas, as polyfills (web-animations, Polymer) probe it.
  const noop = () => {};
  const ctx2d = () => new Proxy({ canvas: null, measureText: (s) => ({ width: String(s).length * 7 }), getImageData: (x, y, w, h) => ({ width: w, height: h, data: new Uint8ClampedArray(Math.max(0, w * h * 4)) }), createLinearGradient: () => ({ addColorStop: noop }), createRadialGradient: () => ({ addColorStop: noop }), createPattern: () => ({}), getLineDash: () => [], isPointInPath: () => false, getTransform: () => ({ a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 }) },
    { get: (o, k) => (k in o ? o[k] : typeof k === 'string' ? noop : undefined), set: (o, k, v) => { o[k] = v; return true; } });
  if (globalThis.HTMLCanvasElement) {
    const C = globalThis.HTMLCanvasElement.prototype;
    C.getContext = function (kind) { if (String(kind) !== '2d') return null; const c = ctx2d(); c.canvas = this; return c; };
    C.toDataURL = () => 'data:,';
    C.toBlob = (cb) => setTimeout(() => cb(null), 0);
    for (const k of ['width', 'height']) Object.defineProperty(C, k, { get() { return Number(this.getAttribute(k)) || (k === 'width' ? 300 : 150); }, set(v) { this.setAttribute(k, v); }, configurable: true });
  }
})();

(function () {
  // performance timeline, CSSStyleSheet (constructable, not adoptable), DOMParser.
  const perf = globalThis.performance;
  const entries = [];
  perf.timeOrigin = Date.now() - perf.now();
  perf.mark = (name, opts) => { const e = { name, entryType: 'mark', startTime: perf.now(), duration: 0, detail: opts && opts.detail }; entries.push(e); return e; };
  perf.measure = (name, a, b) => { const t = (x) => (typeof x === 'string' ? (entries.find((e) => e.name === x) || { startTime: 0 }).startTime : perf.now()); const s = typeof a === 'string' ? t(a) : 0; const e = { name, entryType: 'measure', startTime: s, duration: (b ? t(b) : perf.now()) - s }; entries.push(e); return e; };
  perf.getEntries = () => entries.slice();
  perf.getEntriesByName = (n, ty) => entries.filter((e) => e.name === n && (!ty || e.entryType === ty));
  perf.getEntriesByType = (ty) => entries.filter((e) => e.entryType === ty);
  perf.clearMarks = perf.clearMeasures = perf.clearResourceTimings = (n) => { for (let i = entries.length - 1; i >= 0; i--) if (!n || entries[i].name === n) entries.splice(i, 1); };
  perf.setResourceTimingBufferSize = () => {};
  perf.toJSON = () => ({});
  perf.navigation = perf.navigation || { type: 0 };
  perf.memory = perf.memory || { usedJSHeapSize: 0, totalJSHeapSize: 0, jsHeapSizeLimit: 0 };

  // Constructable stylesheets. Adopting one (document or shadow root adoptedStyleSheets)
  // materialises it as a <style> element there, kept in sync on change; inside a shadow
  // tree that <style> is scoped like any other (jsdom.rs scope_css).
  class CSSStyleSheet {
    constructor() { this._text = ''; this.cssRules = []; this.disabled = false; this._owners = new Set(); }
    get _css() { return this._text + (this.cssRules.length ? '\n' + this.cssRules.map((r) => r.cssText).join('\n') : ''); }
    _sync() { for (const el of this._owners) el.textContent = this._css; }
    replaceSync(t) { this._text = String(t); this.cssRules = []; this._sync(); }
    replace(t) { this.replaceSync(t); return Promise.resolve(this); }
    insertRule(r, i) { i = i || 0; this.cssRules.splice(i, 0, { cssText: String(r) }); this._sync(); return i; }
    deleteRule(i) { this.cssRules.splice(i, 1); this._sync(); }
    addRule(sel, body) { return this.insertRule(sel + '{' + body + '}', this.cssRules.length); }
  }
  const adopted = {
    get() { return this.__adopted || []; },
    set(list) {
      const where = this === document ? document.head : this;
      for (const el of this.__adoptedEls || []) { el.remove(); for (const sh of this.__adopted) sh._owners.delete(el); }
      this.__adopted = Array.from(list || []);
      this.__adoptedEls = this.__adopted.map((sheet) => {
        const st = document.createElement('style');
        st.textContent = sheet._css;
        sheet._owners.add(st);
        where.appendChild(st);
        return st;
      });
    },
    configurable: true,
  };
  Object.defineProperty(globalThis.Document.prototype, 'adoptedStyleSheets', adopted);
  Object.defineProperty(globalThis.ShadowRoot.prototype, 'adoptedStyleSheets', adopted);
  globalThis.CSSStyleSheet = globalThis.CSSStyleSheet || CSSStyleSheet;
  globalThis.StyleSheet = globalThis.StyleSheet || CSSStyleSheet;
  globalThis.CSSRule = globalThis.CSSRule || class CSSRule {};

  globalThis.DOMParser = globalThis.DOMParser || class DOMParser {
    parseFromString(s) {
      const t = document.createElement('template');
      t.innerHTML = String(s);
      const f = t.content;
      return { body: f, head: f, documentElement: f, title: '', querySelector: (q) => f.querySelector(q), querySelectorAll: (q) => f.querySelectorAll(q), getElementById: (id) => f.getElementById(id), getElementsByTagName: (n) => f.getElementsByTagName(n) };
    }
  };
  globalThis.XMLSerializer = globalThis.XMLSerializer || class XMLSerializer { serializeToString(n) { return n.outerHTML || n.textContent || ''; } };
})();

(function () {
  // Window/EventTarget shape, Range, reportError, reflected attributes.
  const ET = globalThis.EventTarget;
  try { Object.setPrototypeOf(globalThis.Node.prototype, ET.prototype); } catch (e) {}
  function Window() { throw new TypeError('Illegal constructor'); }
  Window.prototype = Object.create(ET.prototype, { constructor: { value: Window, writable: true, configurable: true } });
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent']) Window.prototype[k] = globalThis[k];
  try { Object.setPrototypeOf(globalThis, Window.prototype); } catch (e) {}
  globalThis.Window = Window;

  class Range {
    constructor() { this.collapsed = true; this.startContainer = this.endContainer = this.commonAncestorContainer = document; this.startOffset = this.endOffset = 0; }
    setStart(n, o) { this.startContainer = n; this.startOffset = o; }
    setEnd(n, o) { this.endContainer = n; this.endOffset = o; }
    setStartBefore(n) { this.startContainer = n; } setStartAfter(n) { this.startContainer = n; } setEndBefore(n) { this.endContainer = n; } setEndAfter(n) { this.endContainer = n; }
    selectNode(n) { this.startContainer = this.endContainer = n; } selectNodeContents(n) { this.selectNode(n); }
    collapse() {} deleteContents() {} detach() {} cloneRange() { return new Range(); } toString() { return ''; }
    insertNode(n) { const c = this.startContainer; if (c && c.insertBefore) c.insertBefore(n, c.childNodes[this.startOffset] || null); }
    surroundContents(n) { this.insertNode(n); }
    extractContents() { return document.createDocumentFragment(); } cloneContents() { return document.createDocumentFragment(); }
    getBoundingClientRect() { return { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 }; }
    getClientRects() { return []; }
    createContextualFragment(html) { const t = document.createElement('template'); t.innerHTML = html; return t.content; }
    compareBoundaryPoints() { return 0; }
  }
  globalThis.Range = Range;
  globalThis.StaticRange = Range;
  document.createRange = () => new Range();
  globalThis.getSelection = document.getSelection = () => ({ rangeCount: 0, isCollapsed: true, type: 'None', anchorNode: null, focusNode: null, getRangeAt: () => new Range(), removeAllRanges() {}, addRange() {}, collapse() {}, toString: () => '', containsNode: () => false });
  globalThis.Selection = globalThis.Selection || function Selection() {};

  globalThis.reportError = globalThis.reportError || ((e) => {
    console.error(e);
    try { const ev = new Event('error'); ev.error = e; ev.message = String(e && e.message || e); dispatchEvent(ev); } catch (x) {}
  });

  // Reflected attributes, on the interfaces that have them (a generic Element-level
  // reflection would shadow component properties/methods such as Polymer's async()).
  const S = (attr) => ({ get() { return this.getAttribute(attr) || ''; }, set(v) { this.setAttribute(attr, v); } });
  const B = (attr) => ({ get() { return this.hasAttribute(attr); }, set(v) { this.toggleAttribute(attr, !!v); } });
  const I = (attr, dflt) => ({ get() { const v = parseInt(this.getAttribute(attr), 10); return isNaN(v) ? dflt : v; }, set(v) { this.setAttribute(attr, v); } });
  const EP = globalThis.Element.prototype;
  const refl = (cls, props) => {
    const C = globalThis[cls];
    if (!C) return;
    for (const [p, d] of Object.entries(props)) if (!Object.getOwnPropertyDescriptor(C.prototype, p)) Object.defineProperty(C.prototype, p, typeof d === 'function' ? { value: d, writable: true, configurable: true } : Object.assign({ configurable: true }, d));
  };
  refl('HTMLElement', { lang: S('lang'), dir: S('dir'), slot: S('slot'), translate: S('translate'), draggable: S('draggable'), contentEditable: S('contenteditable'), accessKey: S('accesskey'), nonce: S('nonce'), tabIndex: I('tabindex', -1), inert: B('inert'), autofocus: B('autofocus') });
  refl('HTMLScriptElement', { async: B('async'), defer: B('defer'), noModule: B('nomodule'), crossOrigin: S('crossorigin'), integrity: S('integrity'), referrerPolicy: S('referrerpolicy'), charset: S('charset'), text: { get() { return this.textContent; }, set(v) { this.textContent = v; } } });
  const field = { required: B('required'), readOnly: B('readonly'), multiple: B('multiple'), placeholder: S('placeholder'), pattern: S('pattern'), min: S('min'), max: S('max'), step: S('step'), accept: S('accept'),
    autocomplete: S('autocomplete'), inputMode: S('inputmode'), enterKeyHint: S('enterkeyhint'), maxLength: I('maxlength', -1), minLength: I('minlength', -1), size: I('size', 20), indeterminate: B('indeterminate'),
    defaultChecked: B('checked'), formNoValidate: B('formnovalidate'), alt: S('alt'), form: { get() { return this.closest('form'); } } };
  refl('HTMLInputElement', field);
  refl('HTMLTextAreaElement', Object.assign({}, field, { rows: I('rows', 2), cols: I('cols', 20) }));
  refl('HTMLSelectElement', { required: B('required'), multiple: B('multiple'), size: I('size', 0) });
  refl('HTMLButtonElement', { formNoValidate: B('formnovalidate') });
  refl('HTMLOptionElement', { selected: B('selected'), label: S('label') });
  refl('HTMLMediaElement', { controls: B('controls'), autoplay: B('autoplay'), loop: B('loop'), preload: S('preload'), crossOrigin: S('crossorigin') });
  refl('HTMLVideoElement', { poster: S('poster'), playsInline: B('playsinline'), width: I('width', 0), height: I('height', 0) });
  refl('HTMLDetailsElement', { open: B('open') });
  refl('HTMLDialogElement', { open: B('open'), show() { this.setAttribute('open', ''); }, showModal() { this.setAttribute('open', ''); }, close() { this.removeAttribute('open'); } });
  refl('HTMLTableCellElement', { colSpan: I('colspan', 1), rowSpan: I('rowspan', 1) });
  refl('HTMLOListElement', { reversed: B('reversed'), start: I('start', 1) });
  refl('HTMLImageElement', { alt: S('alt'), srcset: S('srcset'), sizes: S('sizes'), loading: S('loading'), decoding: S('decoding'), width: I('width', 0), height: I('height', 0), isMap: B('ismap'), crossOrigin: S('crossorigin'), referrerPolicy: S('referrerpolicy'),
  }); // complete / naturalWidth / naturalHeight: native, defined with the element classes above
  for (const c of ['HTMLAnchorElement', 'HTMLLinkElement']) refl(c, { rel: S('rel'), target: S('target'), download: S('download'), hreflang: S('hreflang'), media: S('media'), as: S('as'), crossOrigin: S('crossorigin'), referrerPolicy: S('referrerpolicy'), integrity: S('integrity') });
  // URL decomposition on links (resolved against the document URL).
  const urlOf = (el) => { try { return new URL(el.getAttribute('href') || '', location.href); } catch (e) { return null; } };
  for (const c of ['HTMLAnchorElement', 'HTMLAreaElement']) {
    const props = { href: { get() { const u = urlOf(this); return u ? u.href : this.getAttribute('href') || ''; }, set(v) { this.setAttribute('href', v); } } };
    for (const k of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin']) {
      props[k] = { get() { const u = urlOf(this); return u ? u[k] : ''; }, set(v) { const u = urlOf(this); if (u && k !== 'origin') { const parts = { protocol: u.protocol, host: u.host, pathname: u.pathname, search: u.search, hash: u.hash }; parts[k] = String(v); this.setAttribute('href', (k === 'hostname' || k === 'port' ? u.href : parts.protocol + '//' + parts.host + parts.pathname + parts.search + parts.hash)); } } };
    }
    if (c === 'HTMLAreaElement' && !globalThis[c]) globalThis[c] = class HTMLAreaElement extends globalThis.HTMLElement {};
    const C = globalThis[c];
    for (const [p, d] of Object.entries(props)) Object.defineProperty(C.prototype, p, Object.assign({ configurable: true }, d));
  }
  refl('HTMLFormElement', { action: S('action'), method: S('method'), target: S('target'), noValidate: B('novalidate'), elements: { get() { return this.querySelectorAll('input,select,textarea,button'); } }, submit() {}, reset() {}, requestSubmit() {} });
  refl('HTMLLabelElement', { htmlFor: S('for') });
  refl('HTMLMetaElement', { content: S('content'), charset: S('charset') });
  refl('HTMLIFrameElement', { allowFullscreen: B('allowfullscreen'), loading: S('loading'), width: S('width'), height: S('height'), contentWindow: { get() { return null; } }, contentDocument: { get() { return null; } } });
  // prelude's read-only name/type get setters.
  for (const p of ['name', 'type']) { const d = Object.getOwnPropertyDescriptor(EP, p); if (d && !d.set) Object.defineProperty(EP, p, { get: d.get, set(v) { this.setAttribute(p, v); }, configurable: true }); }

  // EventTarget methods borrowed onto window or nodes (Shady DOM calls them that way).
  const ETP = ET.prototype;
  for (const k of ['addEventListener', 'removeEventListener', 'dispatchEvent']) {
    const own = ETP[k];
    ETP[k] = function (...a) {
      if (this === globalThis || this === undefined) return globalThis[k](...a);
      if (this.__id !== undefined) return globalThis.Node.prototype[k].apply(this, a);
      return own.apply(this, a);
    };
  }
  Object.defineProperty(document, 'domain', { get: () => location.hostname, set() {}, configurable: true });
  for (const [k, sel] of [['scripts', 'script'], ['forms', 'form'], ['images', 'img'], ['links', 'a[href],area[href]'], ['anchors', 'a[name]'], ['embeds', 'embed'], ['plugins', 'embed']]) {
    Object.defineProperty(document, k, { get: () => document.querySelectorAll(sel), configurable: true });
  }
  document.getElementsByName = (n) => document.querySelectorAll('[name="' + String(n).replace(/"/g, '\\"') + '"]');
  Object.defineProperty(document, 'activeElement', { get: () => document.body, configurable: true });
  // URL-valued attributes read back resolved, as in browsers (script.src, img.src, ...).
  Object.defineProperty(EP, 'src', {
    get() { const v = this.getAttribute('src'); if (!v) return ''; try { return new URL(v, location.href).href; } catch (e) { return v; } },
    set(v) { this.setAttribute('src', v); },
    configurable: true,
  });
  Object.defineProperty(document, 'baseURI', { get: () => location.href, configurable: true });
  Object.defineProperty(globalThis.Node.prototype, 'baseURI', { get: () => location.href, configurable: true });
})();


(function () {
  // MutationObserver: records from the DOM entry points JS can use (insert/remove, attribute
  // and text changes), delivered in a microtask. Polyfills rely on it as a microtask queue
  // (Shady DOM flushes slot distribution through a characterData observer).
  const NP = globalThis.Node.prototype, EP = globalThis.Element.prototype;
  const regs = []; // { mo, target, o }
  const NativePromise = Promise;
  const pending = new Set();
  let scheduled = false;
  const deliver = () => {
    scheduled = false;
    for (const mo of Array.from(pending)) {
      pending.delete(mo);
      const recs = mo._q.splice(0);
      if (recs.length) { try { mo._cb.call(mo, recs, mo); } catch (e) { console.error(e); } }
    }
  };
  const within = (target, node) => { for (let n = node; n; n = n.parentNode || n.host) if (n === target) return true; return false; };
  function queue(type, target, extra, check) {
    if (!regs.length) return;
    for (const r of regs) {
      const o = r.o;
      if (r.target !== target && !(o.subtree && within(r.target, target))) continue;
      if (!check(o)) continue;
      const rec = Object.assign({ type, target, addedNodes: [], removedNodes: [], previousSibling: null, nextSibling: null, attributeName: null, attributeNamespace: null, oldValue: null }, extra);
      if (!((type === 'attributes' && o.attributeOldValue) || (type === 'characterData' && o.characterDataOldValue))) rec.oldValue = null;
      if (!r.mo._q.includes(rec)) r.mo._q.push(rec);
      pending.add(r.mo);
    }
    if (pending.size && !scheduled) { scheduled = true; NativePromise.resolve().then(deliver); }
  }
  class MutationObserver {
    constructor(cb) { this._cb = cb; this._q = []; }
    observe(target, o) {
      o = Object.assign({}, o);
      if (o.attributeOldValue || o.attributeFilter) o.attributes = o.attributes !== false;
      if (o.characterDataOldValue) o.characterData = o.characterData !== false;
      const r = regs.find((x) => x.mo === this && x.target === target);
      if (r) r.o = o; else regs.push({ mo: this, target, o });
    }
    disconnect() { for (let i = regs.length - 1; i >= 0; i--) if (regs[i].mo === this) regs.splice(i, 1); this._q = []; pending.delete(this); }
    takeRecords() { return this._q.splice(0); }
  }
  globalThis.MutationObserver = globalThis.WebKitMutationObserver = MutationObserver;
  globalThis.MutationRecord = function MutationRecord() {};

  const child = (o) => o.childList;
  const wrapMethod = (proto, name, f) => { const orig = proto[name]; proto[name] = function (...a) { return f.call(this, orig, ...a); }; };
  wrapMethod(NP, 'insertBefore', function (orig, c, ref) {
    if (!regs.length) return orig.call(this, c, ref);
    const nodes = c && c.nodeType === 11 ? c.childNodes : [c];
    const oldParent = c && c.nodeType !== 11 ? c.parentNode : null;
    const oldNext = oldParent ? c.nextSibling : null, oldPrev = oldParent ? c.previousSibling : null;
    const out = orig.call(this, c, ref);
    if (oldParent) queue('childList', oldParent, { removedNodes: [c], previousSibling: oldPrev, nextSibling: oldNext }, child);
    if (nodes.length) queue('childList', this, { addedNodes: nodes, previousSibling: nodes[0].previousSibling, nextSibling: ref || null }, child);
    return out;
  });
  wrapMethod(NP, 'removeChild', function (orig, c) {
    if (!regs.length) return orig.call(this, c);
    const prev = c.previousSibling, next = c.nextSibling;
    const out = orig.call(this, c);
    queue('childList', this, { removedNodes: [c], previousSibling: prev, nextSibling: next }, child);
    return out;
  });
  const attr = (name) => (o) => o.attributes && (!o.attributeFilter || o.attributeFilter.includes(name));
  wrapMethod(EP, 'setAttribute', function (orig, k, v) {
    if (!regs.length) return orig.call(this, k, v);
    const name = Element.__attrKey(this, k), old = this.getAttribute(name);
    const out = orig.call(this, k, v);
    queue('attributes', this, { attributeName: name, oldValue: old }, attr(name));
    return out;
  });
  wrapMethod(EP, 'removeAttribute', function (orig, k) {
    if (!regs.length) return orig.call(this, k);
    const name = Element.__attrKey(this, k), old = this.getAttribute(name);
    const out = orig.call(this, k);
    if (old !== null) queue('attributes', this, { attributeName: name, oldValue: old }, attr(name));
    return out;
  });
  for (const [proto, key] of [[NP, 'textContent'], [EP, 'innerHTML']]) {
    const d = Object.getOwnPropertyDescriptor(proto, key);
    Object.defineProperty(proto, key, {
      get: d.get,
      set(v) {
        if (!regs.length) return d.set.call(this, v);
        const t = this.nodeType;
        if (t === 3 || t === 8) {
          const old = d.get.call(this);
          d.set.call(this, v);
          queue('characterData', this, { oldValue: old }, (o) => o.characterData);
          return;
        }
        const removed = this.childNodes;
        d.set.call(this, v);
        queue('childList', this, { removedNodes: removed, addedNodes: this.childNodes }, child);
      },
      configurable: true,
    });
  }
  // `data` exists only on CharacterData: on elements it must stay a plain (own) property, which
  // component frameworks use (Polymer/YouTube renderers' `data`, set before upgrade).
  delete NP.data;
  Object.defineProperty(globalThis.CharacterData.prototype, 'data', {
    get() { return this.textContent; },
    set(v) { this.textContent = v; },
    configurable: true,
  });
  for (const key of ['nodeValue']) {
    Object.defineProperty(NP, key, {
      get() { return this.nodeType === 3 || this.nodeType === 8 ? this.textContent : null; },
      set(v) { if (this.nodeType === 3 || this.nodeType === 8) this.textContent = v; },
      configurable: true,
    });
  }
})();

(function () {
  // prelude.js puts value/checked/disabled/href/src/name/type accessors on every Element. In
  // browsers they live on specific interfaces, so on a not-yet-upgraded custom element an
  // assignment creates an own property that the component picks up when it upgrades. Move them.
  const EP = globalThis.Element.prototype;
  const on = {
    value: ['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLOptionElement', 'HTMLButtonElement', 'HTMLLIElement', 'HTMLProgressElement'],
    checked: ['HTMLInputElement'],
    disabled: ['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLOptionElement', 'HTMLButtonElement', 'HTMLFieldSetElement', 'HTMLLinkElement', 'HTMLStyleElement'],
    href: ['HTMLAnchorElement', 'HTMLAreaElement', 'HTMLLinkElement'],
    src: ['HTMLImageElement', 'HTMLScriptElement', 'HTMLIFrameElement', 'HTMLMediaElement', 'HTMLSourceElement', 'HTMLEmbedElement', 'HTMLInputElement'],
    name: ['HTMLInputElement', 'HTMLTextAreaElement', 'HTMLSelectElement', 'HTMLButtonElement', 'HTMLFormElement', 'HTMLIFrameElement', 'HTMLMetaElement', 'HTMLObjectElement', 'HTMLFieldSetElement'],
    type: ['HTMLInputElement', 'HTMLButtonElement', 'HTMLScriptElement', 'HTMLStyleElement', 'HTMLLinkElement', 'HTMLSourceElement', 'HTMLEmbedElement', 'HTMLObjectElement', 'HTMLOListElement', 'HTMLSelectElement', 'HTMLTextAreaElement'],
  };
  for (const [p, classes] of Object.entries(on)) {
    const d = Object.getOwnPropertyDescriptor(EP, p);
    if (!d) continue;
    for (const c of classes) {
      const C = globalThis[c];
      if (C && !Object.prototype.hasOwnProperty.call(C.prototype, p)) Object.defineProperty(C.prototype, p, d);
    }
    delete EP[p];
  }
  // SVG <a> and <use> keep href.
  const href = { get() { return this.getAttribute('href') || this.getAttribute('xlink:href') || ''; }, set(v) { this.setAttribute('href', v); }, configurable: true };
  if (globalThis.SVGElement && !Object.getOwnPropertyDescriptor(globalThis.SVGElement.prototype, 'href')) Object.defineProperty(globalThis.SVGElement.prototype, 'href', href);
})();

(function () {
  // getComputedStyle on nodes without a style (document, text) and the IntersectionObserver
  // feature test that decides whether sites load their own polyfill.
  const gcs = globalThis.getComputedStyle;
  const empty = new Proxy({ getPropertyValue: () => '', setProperty() {}, removeProperty: () => '' }, { get: (o, k) => (k in o ? o[k] : '') });
  globalThis.getComputedStyle = (el, pseudo) => (el && el.nodeType === 1 ? gcs(el, pseudo) : empty);
  if (!globalThis.IntersectionObserverEntry) {
    globalThis.IntersectionObserverEntry = function IntersectionObserverEntry() {};
    for (const k of ['intersectionRatio', 'isIntersecting']) Object.defineProperty(globalThis.IntersectionObserverEntry.prototype, k, { get() { return k === 'isIntersecting' ? true : 1; } });
  }
})();

// URL.canParse / URL.parse: webstd/dom.js (GitHub's landing page relies on canParse).

// DOMTokenList (iterable, value, supports): prelude.js ClassList.
