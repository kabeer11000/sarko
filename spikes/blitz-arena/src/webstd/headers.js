// Fetch Standard: Headers (https://fetch.spec.whatwg.org/#headers-class), spec by spec
// (behaviour reference: Ladybird LibWeb/Fetch/Headers.cpp and Infrastructure/HTTP/Headers.cpp).
// State lives in private slots; Request/Response (platform.js) reach the guard and the header
// list through __sarko_headers_internal, which platform.js deletes after capturing it.
// Checked by tests/wpt/fetch/api/headers.
(function () {
  'use strict';
  const slots = new WeakMap(); // Headers -> { list: [[name, value]], guard }
  const slot = (h) => { const s = slots.get(h); if (!s) throw new TypeError('Illegal invocation'); return s; };

  // WebIDL ByteString: ToString, then every code unit must be <= 0xFF.
  const byteString = (v, what) => {
    const s = String(v);
    for (let i = 0; i < s.length; i++) if (s.charCodeAt(i) > 0xff) throw new TypeError("Failed to execute '" + what + "' on 'Headers': String contains non ISO-8859-1 code point.");
    return s;
  };
  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  const isName = (n) => TOKEN.test(n);
  // Fetch "normalize": strip leading and trailing HTTP whitespace bytes.
  const normalize = (v) => v.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '');
  // Fetch "header value": no NUL, CR or LF (leading/trailing whitespace already stripped).
  const isValue = (v) => !/[\0\r\n]/.test(v);
  const lower = (s) => s.replace(/[A-Z]/g, (c) => c.toLowerCase());

  // Fetch "forbidden request-header".
  const FORBIDDEN = new Set(['accept-charset', 'accept-encoding', 'access-control-request-headers', 'access-control-request-method', 'connection', 'content-length', 'cookie', 'cookie2', 'date', 'dnt', 'expect', 'host', 'keep-alive', 'origin', 'referer', 'set-cookie', 'te', 'trailer', 'transfer-encoding', 'upgrade', 'via']);
  const METHOD_OVERRIDE = new Set(['x-http-method', 'x-http-method-override', 'x-method-override']);
  const forbiddenRequest = (name, value) => {
    const n = lower(name);
    if (FORBIDDEN.has(n) || n.startsWith('proxy-') || n.startsWith('sec-')) return true;
    if (METHOD_OVERRIDE.has(n)) return value.split(',').some((m) => ['CONNECT', 'TRACE', 'TRACK'].includes(normalize(m).toUpperCase()));
    return false;
  };
  const forbiddenResponse = (name) => ['set-cookie', 'set-cookie2'].includes(lower(name));
  // Fetch "CORS-unsafe request-header byte".
  const unsafeByte = (c) => (c < 0x20 && c !== 0x09) || c === 0x7f || '"():<>?@[\\]{}'.includes(String.fromCharCode(c));
  // Fetch "CORS-safelisted request-header" (name, value).
  const corsSafelisted = (name, value) => {
    if (value.length > 128) return false;
    const n = lower(name);
    const bytes = () => { for (let i = 0; i < value.length; i++) if (unsafeByte(value.charCodeAt(i))) return false; return true; };
    if (n === 'accept') return bytes();
    if (n === 'accept-language' || n === 'content-language') return /^[0-9A-Za-z *,\-.;=]*$/.test(value);
    if (n === 'content-type') {
      if (!bytes()) return false;
      const essence = lower(value.split(';')[0].replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, ''));
      return ['application/x-www-form-urlencoded', 'multipart/form-data', 'text/plain'].includes(essence);
    }
    return false;
  };
  const NO_CORS_NAMES = ['accept', 'accept-language', 'content-language', 'content-type'];
  const noCorsSafelisted = (name, value) => NO_CORS_NAMES.includes(lower(name)) && corsSafelisted(name, value);
  const PRIVILEGED_NO_CORS = ['range'];

  // Header list operations (Fetch "header list").
  const contains = (list, name) => { const n = lower(name); return list.some((e) => lower(e[0]) === n); };
  const getCombined = (list, name) => {
    const n = lower(name);
    const vs = list.filter((e) => lower(e[0]) === n).map((e) => e[1]);
    return vs.length ? vs.join(', ') : null;
  };
  const appendToList = (list, name, value) => {
    // A name already present keeps its first casing.
    const n = lower(name);
    const first = list.find((e) => lower(e[0]) === n);
    list.push([first ? first[0] : name, value]);
  };
  const removeFromList = (list, name) => { const n = lower(name); for (let i = list.length - 1; i >= 0; i--) if (lower(list[i][0]) === n) list.splice(i, 1); };
  const setInList = (list, name, value) => {
    const n = lower(name);
    const i = list.findIndex((e) => lower(e[0]) === n);
    if (i < 0) { list.push([name, value]); return; }
    list[i][1] = value;
    for (let j = list.length - 1; j > i; j--) if (lower(list[j][0]) === n) list.splice(j, 1);
  };
  const removePrivilegedNoCors = (list) => { for (const n of PRIVILEGED_NO_CORS) removeFromList(list, n); };
  // Fetch "sort and combine".
  const sortAndCombine = (list) => {
    const names = [...new Set(list.map((e) => lower(e[0])))].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    const out = [];
    for (const n of names) {
      if (n === 'set-cookie') { for (const e of list) if (lower(e[0]) === n) out.push([n, e[1]]); }
      else out.push([n, getCombined(list, n)]);
    }
    return out;
  };

  // Fetch "append" (to a Headers object), with the guard checks.
  function append(h, name, value, op) {
    const s = slot(h);
    value = normalize(byteString(value, op));
    name = byteString(name, op);
    if (!isName(name)) throw new TypeError("Failed to execute '" + op + "' on 'Headers': Invalid name");
    if (!isValue(value)) throw new TypeError("Failed to execute '" + op + "' on 'Headers': Invalid value");
    if (s.guard === 'immutable') throw new TypeError("Failed to execute '" + op + "' on 'Headers': Headers are immutable");
    if (s.guard === 'request' && forbiddenRequest(name, value)) return;
    if (s.guard === 'request-no-cors') {
      const existing = getCombined(s.list, name);
      const temp = existing === null ? value : existing + ', ' + value;
      if (!noCorsSafelisted(name, temp)) return;
    }
    if (s.guard === 'response' && forbiddenResponse(name)) return;
    appendToList(s.list, name, value);
    if (s.guard === 'request-no-cors') removePrivilegedNoCors(s.list);
  }

  // Fetch "fill": a sequence of pairs or a record.
  function fill(h, init) {
    if (init === undefined) return;
    if (init === null || (typeof init !== 'object' && typeof init !== 'function')) throw new TypeError("Failed to construct 'Headers': The provided value is not of type '(record<ByteString, ByteString> or sequence<sequence<ByteString>>)'.");
    const iter = init[Symbol.iterator];
    if (iter !== undefined && iter !== null) {
      if (typeof iter !== 'function') throw new TypeError("Failed to construct 'Headers': The object must have a callable @@iterator property.");
      const pairs = [];
      for (const pair of iter.call(init)) {
        if (pair === null || (typeof pair !== 'object' && typeof pair !== 'function')) throw new TypeError("Failed to construct 'Headers': The provided value cannot be converted to a sequence.");
        const p = [...pair];
        if (p.length !== 2) throw new TypeError("Failed to construct 'Headers': Invalid value");
        pairs.push([byteString(p[0], 'constructor'), byteString(p[1], 'constructor')]);
      }
      for (const [n, v] of pairs) append(h, n, v, 'append');
      return;
    }
    // WebIDL record: own enumerable string keys, in order (Reflect.ownKeys + descriptors).
    const pairs = [];
    for (const k of Reflect.ownKeys(init)) {
      const d = Reflect.getOwnPropertyDescriptor(init, k);
      if (!d || !d.enumerable) continue;
      // Converting a Symbol key to ByteString throws (WebIDL record<ByteString, ByteString>).
      if (typeof k === 'symbol') throw new TypeError("Failed to construct 'Headers': Cannot convert a Symbol value to a string");
      pairs.push([byteString(k, 'constructor'), byteString(init[k], 'constructor')]);
    }
    for (const [n, v] of pairs) append(h, n, v, 'append');
  }

  class Headers {
    constructor(init) {
      if (new.target === undefined) throw new TypeError("Failed to construct 'Headers': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
      slots.set(this, { list: [], guard: 'none' });
      fill(this, init);
    }
    append(name, value) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'append' on 'Headers': 2 arguments required, but only " + arguments.length + ' present.');
      append(this, name, value, 'append');
    }
    delete(name) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'delete' on 'Headers': 1 argument required, but only 0 present.");
      const s = slot(this);
      name = byteString(name, 'delete');
      if (!isName(name)) throw new TypeError("Failed to execute 'delete' on 'Headers': Invalid name");
      if (s.guard === 'immutable') throw new TypeError("Failed to execute 'delete' on 'Headers': Headers are immutable");
      if (s.guard === 'request' && forbiddenRequest(name, '')) return;
      if (s.guard === 'request-no-cors' && !NO_CORS_NAMES.includes(lower(name)) && !PRIVILEGED_NO_CORS.includes(lower(name))) return;
      if (s.guard === 'response' && forbiddenResponse(name)) return;
      if (!contains(s.list, name)) return;
      removeFromList(s.list, name);
      if (s.guard === 'request-no-cors') removePrivilegedNoCors(s.list);
    }
    get(name) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'get' on 'Headers': 1 argument required, but only 0 present.");
      const s = slot(this);
      name = byteString(name, 'get');
      if (!isName(name)) throw new TypeError("Failed to execute 'get' on 'Headers': Invalid name");
      return getCombined(s.list, name);
    }
    getSetCookie() {
      return slot(this).list.filter((e) => lower(e[0]) === 'set-cookie').map((e) => e[1]);
    }
    has(name) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'has' on 'Headers': 1 argument required, but only 0 present.");
      const s = slot(this);
      name = byteString(name, 'has');
      if (!isName(name)) throw new TypeError("Failed to execute 'has' on 'Headers': Invalid name");
      return contains(s.list, name);
    }
    set(name, value) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'set' on 'Headers': 2 arguments required, but only " + arguments.length + ' present.');
      const s = slot(this);
      value = normalize(byteString(value, 'set'));
      name = byteString(name, 'set');
      if (!isName(name)) throw new TypeError("Failed to execute 'set' on 'Headers': Invalid name");
      if (!isValue(value)) throw new TypeError("Failed to execute 'set' on 'Headers': Invalid value");
      if (s.guard === 'immutable') throw new TypeError("Failed to execute 'set' on 'Headers': Headers are immutable");
      if (s.guard === 'request' && forbiddenRequest(name, value)) return;
      if (s.guard === 'request-no-cors' && !noCorsSafelisted(name, value)) return;
      if (s.guard === 'response' && forbiddenResponse(name)) return;
      setInList(s.list, name, value);
      if (s.guard === 'request-no-cors') removePrivilegedNoCors(s.list);
    }
    forEach(callback, thisArg) {
      slot(this);
      if (typeof callback !== 'function') throw new TypeError("Failed to execute 'forEach' on 'Headers': The callback provided as parameter 1 is not a function.");
      // WebIDL pair iterator forEach: re-reads the pairs each step (mutations show).
      for (let i = 0; ; i++) {
        const pairs = sortAndCombine(slot(this).list);
        if (i >= pairs.length) break;
        callback.call(thisArg, pairs[i][1], pairs[i][0], this);
      }
    }
  }

  // WebIDL pair iterator: %HeadersIteratorPrototype%, live over "sort and combine".
  const IteratorProto = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
  const iterState = new WeakMap();
  const HeadersIterator = Object.create(IteratorProto, {
    next: {
      value: function next() {
        const st = iterState.get(this);
        if (!st) throw new TypeError('Illegal invocation');
        const pairs = sortAndCombine(slot(st.target).list);
        if (st.index >= pairs.length) return { value: undefined, done: true };
        const [n, v] = pairs[st.index++];
        return { value: st.kind === 'key' ? n : st.kind === 'value' ? v : [n, v], done: false };
      },
      writable: true, enumerable: true, configurable: true,
    },
    [Symbol.toStringTag]: { value: 'Headers Iterator', configurable: true },
  });
  const makeIter = (target, kind) => { slot(target); const it = Object.create(HeadersIterator); iterState.set(it, { target, kind, index: 0 }); return it; };
  const P = Headers.prototype;
  Object.defineProperties(P, {
    keys: { value: function keys() { return makeIter(this, 'key'); }, writable: true, enumerable: true, configurable: true },
    values: { value: function values() { return makeIter(this, 'value'); }, writable: true, enumerable: true, configurable: true },
    entries: { value: function entries() { return makeIter(this, 'key+value'); }, writable: true, enumerable: true, configurable: true },
    [Symbol.toStringTag]: { value: 'Headers', configurable: true },
  });
  Object.defineProperty(P, Symbol.iterator, { value: P.entries, writable: true, enumerable: false, configurable: true });
  // WebIDL operations are enumerable.
  for (const k of ['append', 'delete', 'get', 'getSetCookie', 'has', 'set', 'forEach']) Object.defineProperty(P, k, { enumerable: true });

  Object.defineProperty(globalThis, 'Headers', { value: Headers, writable: true, configurable: true, enumerable: false });
  // For Request/Response (platform.js): guarded construction, guard changes, the raw list.
  Object.defineProperty(globalThis, '__sarko_headers_internal', {
    value: {
      create(guard, init) { const h = new Headers(); slot(h).guard = guard; fill(h, init); return h; },
      guard(h, g) { if (g !== undefined) slot(h).guard = g; return slot(h).guard; },
      list(h) { return slot(h).list; },
      // Bypass the guard (responses built by the browser carry forbidden names like set-cookie).
      appendRaw(h, name, value) { slot(h).list.push([name, value]); },
      isHeaders(h) { return slots.has(h); },
    },
    configurable: true,
  });
})();
