// Fetch (https://fetch.spec.whatwg.org/): Response, Request, the body mixin over WHATWG
// streams (webstd/streams*.js), fetch(), sendBeacon (XMLHttpRequest: webstd/xhr.js). Boot script
// (jsdom::ensure_ctx, after webstd/headers.js, before platform.js). Everything lives in the
// tab's JS heap (arena). Checked by tests/wpt/fetch.
(function () {
  // fetch / XMLHttpRequest over native op 40; responses arrive via __sarko_fetch_head, _chunk, _end.
  const pending = new Map();
  const native = globalThis.__sarko_native;
  delete globalThis.__sarko_native;
  const hooks = globalThis.__sarko_dom.hooks; // hooks.rt: Resource Timing (webstd/perf.js)

  // Headers: webstd/headers.js (Fetch spec, guards, sort-and-combine); HI reaches its internals.
  const HI = globalThis.__sarko_headers_internal;
  delete globalThis.__sarko_headers_internal;
  const Headers = globalThis.Headers;

  // UTF-8 decoding in native code (op 51 takes a binary string: one char per byte).
  const latin1 = (u) => { let s = ''; for (let i = 0; i < u.length; i += 8192) s += String.fromCharCode.apply(null, u.subarray(i, i + 8192)); return s; };
  // UTF-8 decode (BOM removed) and XHR's charset decode (BOM sniffed): encoding op 841.
  const utf8 = (u) => (u.length ? native(841, 0, 'utf-8', u, 0) : '');
  const decodeAs = (u, charset) => (u.length ? native(841, 0, charset || 'utf-8', u, 8) ?? native(841, 0, 'utf-8', u, 8) : '');
  const charsetOf = (mime) => { const m = /;\s*charset\s*=\s*(?:"([^"]*)"|([^;\s]*))/i.exec(mime || ''); return m ? m[1] ?? m[2] : null; };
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
    // fetch() aborted: the body stream errors with the signal's reason (a no-op once it closed).
    abort(reason) { if (this.controller) try { this.controller.error(reason); } catch (e) { /* closed */ } this.end(reason); }
    // Resolves on the next chunk or the end (stream readers wait for either).
    changed() { return this.done ? Promise.resolve() : new Promise((r) => this.wait.push(r)); }
    // Resolves once the body is complete. (It used to resolve on the first chunk too, so
    // text()/json()/arrayBuffer() and XHR saw only the first network read of larger bodies.)
    settled() { return this.done ? Promise.resolve() : this.changed().then(() => this.settled()); }
    all() {
      return this.settled().then(() => {
        if (this.error) throw new TypeError('network error'); // Chromium's text (SARKO_LOG_FETCH shows the cause)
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
    // The body's ReadableStream record (Fetch: "set up with byte reading support"), pulling
    // from this source, which it then owns: enqueue() transfers (detaches) each chunk's buffer,
    // so a source read by stream() must not also be read by all() (XHR has its own).
    stream() {
      let i = 0;
      const src = this;
      const pull = (c) => {
        while (i < src.chunks.length) { const u = src.chunks[i]; src.chunks[i++] = null; if (u.byteLength) { c.enqueue(u); return; } }
        // Streams "close" for a byte stream: a pending BYOB read is answered with 0 bytes.
        if (src.done) { if (src.error) c.error(new TypeError('network error')); else { c.close(); if (c.byobRequest) c.byobRequest.respond(0); } return; }
        return S.then(src.changed(), () => pull(c));
      };
      return S.slots.get(new S.ReadableStream({ type: 'bytes', start(c) { src.controller = c; }, pull, cancel() { if (src.drop) src.drop(); } }));
    }
  }

  // Fetch body mixin (https://fetch.spec.whatwg.org/#body-mixin): a body is a ReadableStream
  // record of webstd/streams.js (null for no body), kept in the Response / Request slots.
  // Reads use read requests, never page-visible promise plumbing.
  const S = globalThis.__sarko_streams;
  delete globalThis.__sarko_streams;
  const unusable = (s) => s != null && (s.disturbed || S.IsReadableStreamLocked(s));
  // https://fetch.spec.whatwg.org/#concept-bodyinit-extract: { stream, type, source }, source
  // being the bytes to send (null for a ReadableStream). FormData is encoded here so its
  // boundary and the Content-Type agree (forms.js encoder).
  function extractBody(x, keepalive) {
    if (S.is(x, 'RS')) {
      if (keepalive) throw new TypeError('A keepalive request cannot have a ReadableStream body');
      const s = S.slots.get(x);
      if (unusable(s)) throw new TypeError('The ReadableStream is disturbed or locked');
      return { stream: s, type: null, source: null };
    }
    let bytes, type = null;
    if (typeof x === 'string') { bytes = new TextEncoder().encode(x); type = 'text/plain;charset=UTF-8'; }
    else if (x instanceof ArrayBuffer || ArrayBuffer.isView(x)) bytes = toBytes(x).slice();
    else if (globalThis.__sarko_body) { const e = globalThis.__sarko_body(x); bytes = e[1] ? Uint8Array.from(e[0], (ch) => ch.charCodeAt(0)) : new TextEncoder().encode(e[0]); type = e[2] || null; }
    else { bytes = toBytes(x).slice(); type = bodyType(x); }
    const src = new BodySource();
    src.push(bytes.slice());
    src.end();
    return { stream: src.stream(), type, source: bytes };
  }
  // https://fetch.spec.whatwg.org/#concept-body-consume-body: convert(bytes) gives the value.
  function consumeBody(s, convert) {
    if (unusable(s)) return S.rejectedWith(new TypeError('Body has already been consumed.'));
    const p = S.newPromise();
    const ok = (bytes) => { try { S.resolvePromise(p, convert(bytes)); } catch (e) { S.rejectPromise(p, e); } };
    if (s == null) ok(new Uint8Array(0));
    else S.readAllBytes(S.AcquireReadableStreamDefaultReader(s), ok, (e) => S.rejectPromise(p, e));
    return p;
  }
  // The body members of Response and Request. body(o) gives the stream record (brand check).
  function bodyMixin(C, body) {
    const ct = (o) => o.headers.get('content-type') || '';
    const consume = (o, convert) => {
      let s;
      try { s = body(o); } catch (e) { return S.rejectedWith(e); }
      return consumeBody(s, convert);
    };
    const m = {
      arrayBuffer() { return consume(this, (u) => u.buffer); },
      blob() { const t = ct(this); return consume(this, (u) => new Blob([u], { type: t })); },
      bytes() { return consume(this, (u) => u); },
      formData() { const t = ct(this); return consume(this, (u) => parseFormData(u, t)); },
      json() { return consume(this, (u) => JSON.parse(utf8(u))); },
      text() { return consume(this, utf8); },
      // Always UTF-8, whatever the Content-Type says.
      textStream() {
        const s = body(this);
        if (unusable(s)) throw new TypeError('Body has already been consumed.');
        if (!s) return new ReadableStream({ start(c) { c.close(); } });
        const out = s.pub.pipeThrough(new TextDecoderStream());
        s.disturbed = true;
        return out;
      },
    };
    for (const k of Object.keys(m)) Object.defineProperty(C.prototype, k, { value: m[k], writable: true, enumerable: true, configurable: true });
    Object.defineProperty(C.prototype, 'body', { get() { const s = body(this); return s ? s.pub : null; }, enumerable: true, configurable: true });
    Object.defineProperty(C.prototype, 'bodyUsed', { get() { const s = body(this); return !!s && s.disturbed; }, enumerable: true, configurable: true });
  }
  // A Headers copy with the same guard and list (clone()).
  function copyHeaders(h) {
    const out = HI.create(HI.guard(h));
    for (const [k, v] of HI.list(h)) HI.appendRaw(out, k, v);
    return out;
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
      // The browser's own bodies are a BodySource (network) or bytes (Response.json).
      const b = body == null ? null : body instanceof BodySource ? { stream: body.stream(), type: null } : extractBody(body, false);
      const type = own ? null : b && b.type;
      const status = init.status === undefined ? 200 : own ? Number(init.status) : u16(init.status);
      const statusText = init.statusText === undefined ? '' : String(init.statusText);
      if (!own) {
        // Fetch "initialize a response".
        if (status < 200 || status > 599) throw new RangeError("Failed to construct 'Response': The status provided (" + status + ') is outside the range [200, 599].');
        if (!/^[\t\x20-\x7e\x80-\xff]*$/.test(statusText)) throw new TypeError("Failed to construct 'Response': Invalid statusText");
        if (body != null && NULL_BODY_STATUS.includes(status)) throw new TypeError("Failed to construct 'Response': Response with null body status cannot have body");
      }
      const headers = HI.create('response', init.headers);
      if (type && !headers.has('content-type')) HI.appendRaw(headers, 'content-type', type);
      resSlots.set(this, { status, statusText, headers, url: own ? init.url || '' : '', type: own ? init.type || 'basic' : 'default', redirected: false, body: b && b.stream });
    }
    // https://fetch.spec.whatwg.org/#dom-response-clone: same state, the body teed.
    clone() {
      const q = rslot(this);
      if (unusable(q.body)) throw new TypeError("Failed to execute 'clone' on 'Response': Response body is already used");
      const r = new Response(null, { status: q.status, statusText: q.statusText, url: q.url, type: q.type }, INTERNAL);
      const c = rslot(r);
      c.headers = copyHeaders(q.headers);
      c.redirected = q.redirected;
      if (q.body) [q.body, c.body] = S.ReadableStreamTee(q.body, true);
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
  bodyMixin(Response, (o) => rslot(o).body);
  Object.defineProperty(Response.prototype, 'ok', { get() { const s = rslot(this).status; return s >= 200 && s <= 299; }, configurable: true, enumerable: true });

  // Fetch "package data" for formData(): multipart/form-data or application/x-www-form-urlencoded.
  const fromLatin1 = (s) => utf8(Uint8Array.from(s, (c) => c.charCodeAt(0)));
  function parseFormData(u, ct) {
    const essence = String(ct || '').split(';')[0].trim().toLowerCase();
    const fd = new FormData();
    if (essence === 'application/x-www-form-urlencoded') {
      for (const [k, v] of new URLSearchParams(u.length ? native(841, 0, 'utf-8', u, 2) : '')) fd.append(k, v);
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
  // A response head as the engine writes it (jsdom.rs fetch_head).
  const parseHead = (payload, url) => {
    // "sarko-response: <type>[ redirected]" comes from src/net/cors.rs, not from the server.
    let type = 'basic', redirected = false;
    const a = payload.indexOf('\n'), b = payload.indexOf('\n', a + 1), c = payload.indexOf('\n', b + 1), headers = [];
    let statusText = '';
    if (c >= 0) for (const line of payload.slice(c + 1).split('\n')) { const i = line.indexOf(': '); if (i <= 0) continue; const n = line.slice(0, i), v = line.slice(i + 2); if (n === 'sarko-response') [type, redirected] = [v.split(' ')[0], v.endsWith(' redirected')]; else if (n === 'sarko-status-text') statusText = v; else headers.push([n, v]); }
    return { status: Number(payload.slice(0, a)), ct: payload.slice(a + 1, b), url: payload.slice(b + 1, c < 0 ? undefined : c) || (type === 'opaque' ? '' : url), headers, type, redirected, statusText };
  };
  // Models and images inlined as megabytes of base64: decoded here by the JS engine instead of
  // the address going to the network thread and back (20 MB: 1.9 s before). null: not that simple
  // a URL (MIME parameters, escapes, bad base64); src/data_url.rs then decides.
  const from64 = Uint8Array.fromBase64;
  function bigData(url, signal) {
    const m = from64 && typeof url === 'string' && /^data:([a-z0-9.+-]+\/[a-z0-9.+-]+);base64,/.exec(url);
    if (!m) return null;
    let bytes;
    try { bytes = from64.call(Uint8Array, url.slice(m[0].length)); } catch (e) { return null; }
    const src = new BodySource();
    src.push(bytes);
    src.end();
    const res = Promise.resolve().then(() => {
      if (signal && signal.aborted) throw signal.reason;
      return { status: 200, ct: m[1], url, headers: [], type: 'basic', redirected: false, src };
    });
    res.cancel = () => {};
    return res;
  }
  // `how`: "<mode> <credentials> <redirect> <1 = always preflight>"; enforced in src/net/cors.rs.
  // `sync` (a synchronous XHR): the whole response at once, { ...head, body }, or null.
  function startFetch(url, method, body, headers, cache, initiator, signal, how, sync = false) {
    // forms.js encodes FormData / URLSearchParams / Blob / ArrayBuffer bodies: [text, binary?, content type].
    const enc = globalThis.__sarko_body ? globalThis.__sarko_body(body) : [bodyText(body), 0, ''];
    const h = new Headers(headers);
    if (enc[2] && !h.has('content-type')) h.set('content-type', enc[2]);
    let hs = '';
    h.forEach((v, k) => { hs += k + ':' + String(v).replace(/[\r\n]/g, ' ') + '\n'; });
    // Fetch cache mode for the HTTP cache (src/net/cache.rs MODE_HEADER; never sent).
    if (cache && cache !== 'default') hs += 'sarko-cache-mode:' + cache + '\n';
    if (sync) {
      const all = native(348, String(url), method || 'GET', enc[0], hs, enc[1], how); // web/worker.rs fetchSync
      if (!all) return null;
      const n = all.indexOf(0);
      return { ...parseHead(new TextDecoder().decode(all.subarray(0, n)), String(url)), body: all.slice(n + 1) };
    }
    if (url.length > 65536) {
      const p = bigData(url, signal);
      if (p) return p;
    }
    const id = native(40, String(url), method || 'GET', enc[0], hs, enc[1], how);
    // Resolves with the head ({ status, ct, url, src }) once it arrives; the body keeps
    // filling `src` (__sarko_fetch_chunk) until __sarko_fetch_end.
    // Resource Timing record (webstd/perf.js).
    const rt = hooks.rt ? hooks.rt(String(url), initiator || 'fetch') : null;
    // Stops the request unless it already ended (op 39).
    const drop = () => { if (pending.delete(id)) native(39, id); };
    const res = new Promise((resolve, reject) => {
      const p = { resolve, reject, url: String(url), src: null, rt, drop };
      pending.set(id, p);
      if (!signal) return;
      // Fetch "abort fetch": reject, or error the response body; later network events find no id.
      signal.addEventListener('abort', () => { drop(); if (p.src) p.src.abort(signal.reason); else reject(signal.reason); });
    });
    res.cancel = drop; // XHR: abort(), timeout, a new open()
    return res;
  }

  globalThis.__sarko_fetch_head = (id, payload) => {
    const p = pending.get(id);
    if (!p || p.src) return;
    if (p.rt) p.rt.head(parseInt(payload, 10), payload.split('\n')[1]);
    p.src = new BodySource();
    p.src.drop = p.drop;
    p.resolve({ ...parseHead(payload, p.url), src: p.src });
  };
  globalThis.__sarko_fetch_chunk = (id, buf) => {
    const p = pending.get(id);
    if (p && p.src) { if (p.rt) p.rt.size(buf.byteLength); p.src.push(new Uint8Array(buf)); }
  };
  globalThis.__sarko_fetch_end = (id, err) => {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    if (p.rt) p.rt.end();
    if (p.src) p.src.end(err);
    // "a network error": the page sees only a TypeError (the network stack's error text, e.g. a
    // DNS or certificate failure, stays out of page reach, as in browsers).
    else p.reject(new TypeError('Failed to fetch'));
  };

  // Fetch spec: fetch(input) reads the Request's internal state (`reqSlots`), never its public
  // properties; pages probe this by redefining url/method/body on an instance (YouTube's
  // fetch-integrity check posts a data: Request disguised as a player request).
  globalThis.fetch = function (input, init) {
    let r;
    try { r = new Request(input, init); } catch (e) { return Promise.reject(e); }
    const q = reqSlots.get(r);
    if (q.signal && q.signal.aborted) return Promise.reject(q.signal.reason || new DOMException('The operation was aborted.', 'AbortError'));
    const send = (body) => q.signal && q.signal.aborted ? Promise.reject(q.signal.reason) : startFetch(q.url, q.method, body, q.headers, q.cache, undefined, q.signal, `${q.mode} ${q.credentials} ${q.redirect} ${q.stream && q.body == null ? 1 : 0}`).then(
      (res) => {
        // Filtered responses with status 0 (opaque, opaque-redirect) have a null body.
        const r = new Response(res.status ? res.src : null, { status: res.status, statusText: /^data:/i.test(res.url) ? 'OK' : res.statusText || '', url: res.url, type: res.type }, INTERNAL);
        rslot(r).redirected = res.redirected;
        const list = res.headers.length ? res.headers : res.ct ? [['content-type', res.ct]] : [];
        for (const [n, v] of list) if (!/^set-cookie2?$/i.test(n)) HI.appendRaw(r.headers, n, v);
        HI.guard(r.headers, 'immutable');
        return r;
      }
    );
    // ponytail: a ReadableStream request body is read fully, then sent (no streaming upload).
    return q.stream && q.body == null ? S.then(consumeBody(q.stream, (u) => u), send) : send(q.body);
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
      if (init.signal != null && !(init.signal instanceof AbortSignal)) throw new TypeError("Failed to construct 'Request': member signal is not of type AbortSignal.");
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
      // RequestInit.duplex: enum RequestDuplex { "half" }.
      if (init.duplex !== undefined && String(init.duplex) !== 'half') throw new TypeError("Failed to construct 'Request': duplex must be 'half'");
      const keepalive = init.keepalive !== undefined ? !!init.keepalive : src ? src.keepalive : false;
      // Body (Fetch Request constructor steps 36-44): the init body is extracted; otherwise the
      // input request's body moves into this one through a proxy, which disturbs the input.
      // `body` keeps the bytes to send (null for a ReadableStream body), `stream` the body.
      const initBody = init.body != null ? init.body : null;
      if ((initBody !== null || (src && src.stream)) && (method === 'GET' || method === 'HEAD')) throw new TypeError('Request with GET/HEAD method cannot have body.');
      let body = null, stream = null, bodyCt = null;
      if (initBody !== null) {
        const b = extractBody(initBody, keepalive);
        if (S.is(initBody, 'RS') && init.duplex === undefined) throw new TypeError("Failed to construct 'Request': duplex is required for a ReadableStream body");
        body = b.source; stream = b.stream; bodyCt = b.type;
      } else if (src && src.stream) {
        if (unusable(src.stream)) throw new TypeError("Failed to construct 'Request': the input request's body is already used");
        const t = new S.TransformStream();
        S.markHandled(S.ReadableStreamPipeTo(src.stream, S.slots.get(t.writable), false, false, false, undefined));
        body = src.body; stream = S.slots.get(t.readable);
      }
      reqSlots.set(this, {
        url, method, body, stream,
        headers: HI.create((init.mode || (src ? src.mode : 'cors')) === 'no-cors' ? 'request-no-cors' : 'request', init.headers !== undefined ? init.headers : src ? src.headers : undefined),
        signal: init.signal !== undefined ? init.signal : src ? src.signal : null,
        credentials: init.credentials || (src ? src.credentials : 'same-origin'),
        mode: init.mode || (src ? src.mode : 'cors'),
        cache: init.cache || (src ? src.cache : 'default'),
        redirect: init.redirect || (src ? src.redirect : 'follow'),
        referrer: init.referrer !== undefined ? String(init.referrer) : src ? src.referrer : 'about:client',
        referrerPolicy: init.referrerPolicy || (src ? src.referrerPolicy : ''),
        integrity: init.integrity || (src ? src.integrity : ''),
        keepalive,
      });
      // Fetch Request constructor: the body's Content-Type goes into the headers if missing.
      const bt = bodyCt;
      if (bt && !this.headers.has('content-type')) this.headers.append('content-type', bt);
    }
    // https://fetch.spec.whatwg.org/#dom-request-clone: same state, the body teed.
    clone() {
      const q = slot(this);
      if (unusable(q.stream)) throw new TypeError("Failed to execute 'clone' on 'Request': Request body is already used");
      const r = Object.create(Request.prototype);
      const c = Object.assign({}, q, { headers: copyHeaders(q.headers), own: undefined, signal: q.own || q.signal });
      if (q.stream) [q.stream, c.stream] = S.ReadableStreamTee(q.stream, true);
      reqSlots.set(r, c);
      return r;
    }
  };
  bodyMixin(globalThis.Request, (o) => slot(o).stream);
  for (const k of ['url', 'method', 'headers', 'credentials', 'mode', 'cache', 'redirect', 'referrer', 'referrerPolicy', 'integrity', 'keepalive']) {
    Object.defineProperty(globalThis.Request.prototype, k, { get() { return slot(this)[k]; }, configurable: true, enumerable: true });
  }
  // Request.signal is never null: a signal of its own that follows init's (made on first use).
  Object.defineProperty(globalThis.Request.prototype, 'signal', { get() { const q = slot(this); return q.own || (q.own = AbortSignal.any(q.signal ? [q.signal] : [])); }, configurable: true, enumerable: true });
  Object.defineProperty(globalThis.Request.prototype, 'destination', { get() { slot(this); return ''; }, configurable: true, enumerable: true });
  for (const [k, v] of [['isReloadNavigation', false], ['isHistoryNavigation', false], ['duplex', 'half']]) {
    Object.defineProperty(globalThis.Request.prototype, k, { get() { slot(this); return v; }, configurable: true, enumerable: true });
  }
  const Request = globalThis.Request;

  // The interface names, in workers too (pages' conformance pass would set them).
  for (const C of [Response, globalThis.Request]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
  // Cache API (web/net.js takes this; web/cache.js uses it): Request and Response from their
  // internal state, and responses with any type and URL.
  Object.defineProperty(globalThis, '__sarko_cache_deps', { value: {
    Request, Response, DOMException: globalThis.DOMException,
    request: (r) => reqSlots.get(r),
    response: (r) => resSlots.get(r),
    used: (s) => unusable(s.body),
    read: (s) => consumeBody(s.body, (u) => u),
    make: (bytes, m) => {
      let src = null;
      if (bytes) { src = new BodySource(); src.push(bytes); src.end(); }
      const r = new Response(src, { status: m.status, statusText: m.statusText, url: m.url, type: m.type }, INTERNAL);
      const q = rslot(r);
      q.redirected = m.redirected;
      for (const [n, v] of m.headers) HI.appendRaw(q.headers, n, v);
      HI.guard(q.headers, 'immutable');
      return r;
    },
    headers: (h) => HI.list(h),
  }, configurable: true });
  // XMLHttpRequest: webstd/xhr.js (loaded next) takes these.
  Object.defineProperty(globalThis, '__sarko_xhr_deps', { value: { startFetch, decodeAs, charsetOf }, configurable: true });
  // sendBeacon: Navigator only (WorkerNavigator has none).
  if (globalThis.document) globalThis.navigator.sendBeacon = function (url, data) { new URL(url, (globalThis.document && document.baseURI) || globalThis.location.href); /* TypeError when it does not parse */ /* Beacon 3.1: no-cors when a form could send it */ const plain = /^(text\/plain|multipart\/form-data|application\/x-www-form-urlencoded)?\s*(;|$)/i.test(bodyType(data) || ''); startFetch(url, 'POST', data, undefined, undefined, 'beacon', undefined, (plain ? 'no-cors' : 'cors') + ' include follow 0').catch(() => {}); return true; };
})();
