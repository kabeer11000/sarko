// XMLHttpRequest (https://xhr.spec.whatwg.org/) over fetch.js's network start (pages and
// workers, after webstd/fetch.js, which hands over its helpers as __sarko_xhr_deps).
// XMLHttpRequest : XMLHttpRequestEventTarget : EventTarget; Meta's Hyperion asserts this chain
// when it intercepts XHR methods ("Invalid prototype chain" on Instagram).
// abort(), timeouts and a new open() detach the running request (`gen`): the network read
// finishes in the background and its result is dropped, which is what the page observes.
// A synchronous request (open(..., false)) blocks the tab in send(), as in browsers.
(function () {
  'use strict';
  const { startFetch, decodeAs, charsetOf } = globalThis.__sarko_xhr_deps;
  delete globalThis.__sarko_xhr_deps;
  // Workers' EventTarget runs no plain on<type> properties: there the handlers are IDL
  // attributes (web/worker_events.js onAttr) and trusted events go through wev.fire.
  const wev = globalThis.__sarko_wev;
  const { listens } = wev || globalThis.__sarko_dom;
  // XHR send(): any upload listener makes a cross-origin request a preflighted one.
  const uploadWatched = (u) => listens(u) || ['loadstart', 'progress', 'abort', 'error', 'load', 'timeout', 'loadend'].some((t) => typeof u['on' + t] === 'function');
  const UNSENT = 0, OPENED = 1, HEADERS_RECEIVED = 2, LOADING = 3, DONE = 4;
  const token = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  const forbiddenHeader = /^(accept-charset|accept-encoding|access-control-request-headers|access-control-request-method|connection|content-length|cookie|cookie2|date|dnt|expect|host|keep-alive|origin|referer|set-cookie|te|trailer|transfer-encoding|upgrade|via|proxy-.*|sec-.*)$/i;
  const normalMethods = ['DELETE', 'GET', 'HEAD', 'OPTIONS', 'POST', 'PUT'];
  const types = ['', 'arraybuffer', 'blob', 'document', 'json', 'text'];
  const invalidState = (what) => new DOMException(`Failed to execute '${what}' on 'XMLHttpRequest': The object's state must be OPENED.`, 'InvalidStateError');
  const isWindow = !!globalThis.document;
  const slots = new WeakMap();
  const S = (x) => { const s = slots.get(x); if (!s) throw new TypeError('Illegal invocation'); return s; };

  class XMLHttpRequestEventTarget extends EventTarget {}
  class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {}

  function emit(target, type, init) {
    const ev = type === 'readystatechange' ? new Event(type) : new (globalThis.ProgressEvent || Event)(type, init);
    if (wev) return wev.fire(target, ev);
    ev.isTrusted = true;
    target.dispatchEvent(ev);
  }
  const progress = (loaded, total) => ({ lengthComputable: total > 0, loaded, total: total > 0 ? total : 0 });

  function fresh(s) {
    s.status = 0; s.statusText = ''; s.url = ''; s.headers = null; s.ct = ''; s.chunks = []; s.loaded = 0; s.total = 0;
    s.cache = undefined; s.text = null; s.doc = undefined;
  }
  function bytes(s) {
    if (s.chunks.length !== 1) {
      let n = 0;
      for (const c of s.chunks) n += c.length;
      const out = new Uint8Array(n);
      let o = 0;
      for (const c of s.chunks) { out.set(c, o); o += c.length; }
      s.chunks = [out];
    }
    return s.chunks[0] || new Uint8Array(0);
  }
  const mimeOf = (s) => s.mime || s.ct || 'text/xml';
  function text(s) {
    if (s.text !== null && s.state === DONE) return s.text;
    const charset = charsetOf(s.mime) ?? charsetOf(s.ct);
    const t = decodeAs(bytes(s), charset);
    if (s.state === DONE) s.text = t;
    return t;
  }

  // https://xhr.spec.whatwg.org/#request-error-steps: abort, timeout and network errors.
  function fail(x, s, type) {
    if (s.cancel) s.cancel(); s.gen++;
    s.state = DONE; s.sent = false;
    fresh(s);
    emit(x, 'readystatechange');
    if (s.uploadListening && !s.uploadDone) {
      s.uploadDone = true;
      for (const t of ['progress', type, 'loadend']) emit(s.upload, t, progress(0, 0));
    }
    for (const t of ['progress', type, 'loadend']) emit(x, t, progress(0, 0));
  }

  class XMLHttpRequest extends XMLHttpRequestEventTarget {
    constructor() {
      super();
      const s = { state: UNSENT, sent: false, gen: 0, method: 'GET', url: '', async: true, req: [], type: '', timeout: 0, cred: false, mime: null, upload: new XMLHttpRequestUpload(), start: 0, timer: 0 };
      fresh(s);
      slots.set(this, s);
      if (!wev) { this.onreadystatechange = null; this.onloadstart = this.onprogress = this.onabort = this.onerror = this.onload = this.ontimeout = this.onloadend = null; }
    }
    get readyState() { return S(this).state; }
    get status() { return S(this).status; }
    get statusText() { return S(this).statusText; }
    get responseURL() { return S(this).url.replace(/#.*$/, ''); }
    get upload() { return S(this).upload; }
    get timeout() { return S(this).timeout; }
    set timeout(v) {
      const s = S(this);
      if (isWindow && !s.async && s.state !== UNSENT) throw new DOMException("Failed to set the 'timeout' property on 'XMLHttpRequest': Timeouts cannot be set for synchronous requests made from a document.", 'InvalidAccessError');
      s.timeout = Math.max(0, Math.trunc(Number(v)) || 0);
      if (s.sent) arm(this, s);
    }
    get withCredentials() { return S(this).cred; }
    set withCredentials(v) {
      const s = S(this);
      if (s.state > OPENED || s.sent) throw new DOMException("Failed to set the 'withCredentials' property on 'XMLHttpRequest': The value may only be set if the object's state is UNSENT or OPENED.", 'InvalidStateError');
      // Instagram asserts `'withCredentials' in xhr` (Minified invariant #5150).
      s.cred = !!v;
    }
    get responseType() { return S(this).type; }
    set responseType(v) {
      const s = S(this);
      v = String(v);
      if (!types.includes(v) || (v === 'document' && !isWindow)) return; // ignored, as the spec says
      if (s.state >= LOADING) throw new DOMException("Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be set if the object's state is LOADING or DONE.", 'InvalidStateError');
      if (isWindow && !s.async && s.state !== UNSENT) throw new DOMException("Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be changed for synchronous requests made from a document.", 'InvalidAccessError');
      s.type = v;
    }
    get responseText() {
      const s = S(this);
      if (s.type !== '' && s.type !== 'text') throw new DOMException(`Failed to read the 'responseText' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'text' (was '${s.type}').`, 'InvalidStateError');
      return s.state < LOADING ? '' : text(s);
    }
    get response() {
      const s = S(this);
      if (s.type === '' || s.type === 'text') return this.responseText;
      if (s.state !== DONE) return null;
      if (s.cache !== undefined) return s.cache;
      const u = bytes(s);
      if (s.type === 'arraybuffer') s.cache = u.slice().buffer;
      else if (s.type === 'blob') s.cache = new Blob([u], { type: s.mime || s.ct });
      else if (s.type === 'json') { try { s.cache = u.length ? JSON.parse(decodeAs(u, 'utf-8')) : null; } catch (e) { s.cache = null; } }
      else s.cache = this.responseXML;
      return s.cache;
    }
    get responseXML() {
      const s = S(this);
      if (s.type !== '' && s.type !== 'document') throw new DOMException(`Failed to read the 'responseXML' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'document' (was '${s.type}').`, 'InvalidStateError');
      if (s.state !== DONE || !globalThis.DOMParser) return null;
      if (s.doc !== undefined) return s.doc;
      const mime = mimeOf(s).split(';')[0].trim().toLowerCase();
      const xml = mime === 'text/xml' || mime === 'application/xml' || mime.endsWith('+xml');
      const html = mime === 'text/html' && s.type === 'document';
      if (!xml && !html) return null;
      try { s.doc = new DOMParser().parseFromString(text(s), html ? 'text/html' : mime); } catch (e) { s.doc = null; }
      return s.doc;
    }
    open(method, url, async = true, user = undefined, password = undefined) {
      const s = S(this);
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'open' on 'XMLHttpRequest': 2 arguments required, but only ${arguments.length} present.`);
      method = String(method);
      if (!token.test(method)) throw new DOMException(`Failed to execute 'open' on 'XMLHttpRequest': '${method}' is not a valid HTTP method.`, 'SyntaxError');
      if (/^(connect|trace|track)$/i.test(method)) throw new DOMException(`Failed to execute 'open' on 'XMLHttpRequest': '${method}' HTTP method is unsupported.`, 'SecurityError');
      const up = method.toUpperCase();
      if (normalMethods.includes(up)) method = up;
      let parsed;
      try { parsed = new URL(url, (globalThis.document && document.baseURI) || globalThis.location.href); } catch (e) { throw new DOMException("Failed to execute 'open' on 'XMLHttpRequest': Invalid URL", 'SyntaxError'); }
      async = arguments.length < 3 ? true : !!async;
      if (!async && isWindow && (s.timeout !== 0 || s.type !== '')) throw new DOMException("Failed to execute 'open' on 'XMLHttpRequest': Synchronous requests from a document must not set a timeout or a response type.", 'InvalidAccessError');
      if (user !== undefined && user !== null) parsed.username = String(user);
      if (password !== undefined && password !== null) parsed.password = String(password);
      if (s.cancel) s.cancel(); s.gen++; clearTimeout(s.timer);
      s.method = method; s.url = ''; s.reqUrl = parsed.href; s.async = async; s.req = []; s.sent = false; s.uploadDone = false;
      fresh(s);
      if (s.state !== OPENED) { s.state = OPENED; emit(this, 'readystatechange'); }
    }
    setRequestHeader(name, value) {
      const s = S(this);
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'setRequestHeader' on 'XMLHttpRequest': 2 arguments required, but only ${arguments.length} present.`);
      if (s.state !== OPENED || s.sent) throw invalidState('setRequestHeader');
      name = String(name); value = String(value).replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '');
      if (!token.test(name)) throw new DOMException(`Failed to execute 'setRequestHeader' on 'XMLHttpRequest': '${name}' is not a valid HTTP header field name.`, 'SyntaxError');
      if (/[\0\r\n]/.test(value) || /[^\x00-\xff]/.test(value)) throw new DOMException(`Failed to execute 'setRequestHeader' on 'XMLHttpRequest': '${value}' is not a valid HTTP header field value.`, 'SyntaxError');
      if (forbiddenHeader.test(name)) return;
      const e = s.req.find((h) => h[0].toLowerCase() === name.toLowerCase());
      if (e) e[1] += ', ' + value; else s.req.push([name, value]);
    }
    overrideMimeType(mime) {
      const s = S(this);
      if (s.state >= LOADING) throw new DOMException("Failed to execute 'overrideMimeType' on 'XMLHttpRequest': MimeType cannot be overridden when the state is LOADING or DONE.", 'InvalidStateError');
      s.mime = String(mime);
    }
    // XHR: combined values, set-cookie hidden; getAllResponseHeaders sorts lowercase names.
    getResponseHeader(k) {
      const s = S(this);
      if (!s.headers) return null;
      const n = String(k).toLowerCase();
      if (/^set-cookie2?$/.test(n)) return null;
      const vs = s.headers.filter((e) => e[0].toLowerCase() === n).map((e) => e[1]);
      return vs.length ? vs.join(', ') : null;
    }
    getAllResponseHeaders() {
      const s = S(this);
      if (!s.headers) return '';
      const names = [...new Set(s.headers.map((e) => e[0].toLowerCase()).filter((n) => !/^set-cookie2?$/.test(n)))].sort();
      return names.map((n) => n + ': ' + this.getResponseHeader(n) + '\r\n').join('');
    }
    send(body = null) {
      const s = S(this);
      if (s.state !== OPENED || s.sent) throw invalidState('send');
      if (s.method === 'GET' || s.method === 'HEAD') body = null;
      s.sent = true; s.uploadDone = body === null; s.start = Date.now();
      s.uploadListening = !s.uploadDone;
      const g = ++s.gen;
      const how = `cors ${s.cred ? 'include' : 'same-origin'} follow ${s.async && body !== null && uploadWatched(s.upload) ? 1 : 0}`;
      if (!s.async) {
        const r = startFetch(s.reqUrl, s.method, body, s.req, undefined, 'xmlhttprequest', undefined, how, true);
        s.sent = false; s.uploadDone = true;
        s.state = DONE;
        if (!r) throw new DOMException(`Failed to execute 'send' on 'XMLHttpRequest': Failed to load '${s.reqUrl}'.`, 'NetworkError');
        head(this, s, r);
        s.chunks.push(r.body); s.loaded = r.body.length; s.text = null;
        emit(this, 'readystatechange');
        for (const t of ['load', 'loadend']) { emit(this, t, progress(s.loaded, s.total)); if (s.gen !== g) return; }
        return;
      }
      emit(this, 'loadstart', progress(0, 0));
      if (!s.uploadDone) emit(s.upload, 'loadstart', progress(0, 0));
      if (s.gen !== g) return; // a loadstart listener aborted or reopened
      arm(this, s);
      const req = startFetch(s.reqUrl, s.method, body, s.req, undefined, 'xmlhttprequest', undefined, how);
      s.cancel = req.cancel;
      req.then((r) => {
        if (s.gen !== g) return;
        if (!s.uploadDone) { s.uploadDone = true; for (const t of ['progress', 'load', 'loadend']) emit(s.upload, t, progress(0, 0)); if (s.gen !== g) return; }
        head(this, s, r);
        s.state = HEADERS_RECEIVED; emit(this, 'readystatechange');
        let read = 0;
        const pump = () => {
          if (s.gen !== g) return;
          const src = r.src;
          if (read < src.chunks.length) {
            for (; read < src.chunks.length; read++) { const c = src.chunks[read]; if (c && c.length) { s.chunks.push(c); s.loaded += c.length; } }
            if (s.state === HEADERS_RECEIVED) s.state = LOADING;
            s.text = null;
            emit(this, 'readystatechange');
            if (s.gen !== g) return;
            emit(this, 'progress', progress(s.loaded, s.total));
            if (s.gen !== g) return;
          }
          if (!src.done) return src.changed().then(pump);
          if (src.error) return fail(this, s, 'error');
          clearTimeout(s.timer);
          if (s.state === HEADERS_RECEIVED) s.state = LOADING;
          s.state = DONE; s.sent = false;
          emit(this, 'readystatechange');
          if (s.gen !== g) return;
          for (const t of ['load', 'loadend']) { emit(this, t, progress(s.loaded, s.total)); if (s.gen !== g) return; }
        };
        return pump();
      }).catch(() => { if (s.gen === g) fail(this, s, 'error'); });
    }
    abort() {
      const s = S(this);
      clearTimeout(s.timer);
      if ((s.state === OPENED && s.sent) || s.state === HEADERS_RECEIVED || s.state === LOADING) fail(this, s, 'abort');
      else s.gen++;
      if (s.state === DONE) { s.state = UNSENT; fresh(s); }
    }
  }
  function head(x, s, r) {
    s.status = r.status; s.statusText = r.statusText || (r.status === 200 && !/^https?:/i.test(r.url) ? 'OK' : ''); s.ct = r.ct; s.url = r.url;
    s.headers = r.headers.length ? r.headers : r.ct ? [['content-type', r.ct]] : [];
    s.total = Number(x.getResponseHeader('content-length')) || 0;
  }
  // The timeout counts from send(); setting it later re-arms against the same start.
  function arm(x, s) {
    clearTimeout(s.timer);
    if (!s.timeout || !s.sent) return;
    const g = s.gen;
    s.timer = setTimeout(() => { if (s.gen === g && s.sent) fail(x, s, 'timeout'); }, Math.max(0, s.start + s.timeout - Date.now()));
  }
  ['UNSENT', 'OPENED', 'HEADERS_RECEIVED', 'LOADING', 'DONE'].forEach((k, i) => {
    Object.defineProperty(XMLHttpRequest, k, { value: i, enumerable: true });
    Object.defineProperty(XMLHttpRequest.prototype, k, { value: i, enumerable: true });
  });
  // WebIDL attributes and operations are enumerable.
  for (const C of [XMLHttpRequest]) for (const k of Object.getOwnPropertyNames(C.prototype)) {
    const d = Object.getOwnPropertyDescriptor(C.prototype, k);
    if (k !== 'constructor' && !d.enumerable) Object.defineProperty(C.prototype, k, { ...d, enumerable: true });
  }
  if (!isWindow) delete XMLHttpRequest.prototype.responseXML; // Window-only (Exposed=Window)
  if (wev) {
    for (const t of ['loadstart', 'progress', 'abort', 'error', 'load', 'timeout', 'loadend']) wev.onAttr(XMLHttpRequestEventTarget.prototype, t);
    wev.onAttr(XMLHttpRequest.prototype, 'readystatechange');
  }
  globalThis.XMLHttpRequestEventTarget = XMLHttpRequestEventTarget;
  globalThis.XMLHttpRequestUpload = XMLHttpRequestUpload;
  globalThis.XMLHttpRequest = XMLHttpRequest;
})();
