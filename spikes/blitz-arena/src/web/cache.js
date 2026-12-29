// Cache API (https://w3c.github.io/ServiceWorker/#cache-objects) for pages and workers, lazy
// (web/net.js). Body of function (N, OP, D): D = fetch.js's internals. Storage, quota and origin
// isolation are native (web/cache.rs); a Cache here is only its number.
'use strict';
const { Request, Response, DOMException } = D;
const illegal = () => new TypeError('Illegal invocation');
const rejected = (e) => Promise.reject(e);
// Run `f` as an operation: what it throws rejects, and native errors become their DOMException.
const op = (f) => new Promise((resolve, reject) => {
  try { resolve(f()); } catch (e) { reject(translate(e)); }
});
const translate = (e) => {
  const m = /^(?:Error: )?(QuotaExceededError|SecurityError|UnknownError): (.*)$/.exec(String(e && e.message !== undefined ? e.message : e));
  return m ? new DOMException(m[2], m[1]) : e;
};
const need = (n, got, what) => { if (got < n) throw new TypeError("Failed to execute '" + what + "': " + n + ' argument required, but only ' + got + ' present.'); };
const dict = (o) => { if (o !== undefined && o !== null && typeof o !== 'object' && typeof o !== 'function') throw new TypeError('The options argument is not an object'); return o || {}; };
const options = (o) => { o = dict(o); return { ignoreSearch: !!o.ignoreSearch, ignoreMethod: !!o.ignoreMethod, ignoreVary: !!o.ignoreVary }; };

const bare = (url, search) => { const u = new URL(url); u.hash = ''; if (search) u.search = ''; return u.href; };
// The query of match()/delete()/keys(): a Request, or a URL string; null: nothing can match.
const query = (request, o) => {
  const q = D.request(request) || D.request(new Request(request));
  return q.method !== 'GET' && !o.ignoreMethod ? null : { url: q.url, headers: q.headers };
};
const varyOf = (headers) => headers.filter(([n]) => n.toLowerCase() === 'vary').flatMap(([, v]) => v.split(',')).map((v) => v.trim().toLowerCase()).filter(Boolean);
// "Request matches cached item".
const matches = (q, item, o) => {
  if (bare(q.url, o.ignoreSearch) !== bare(item.url, o.ignoreSearch)) return false;
  if (o.ignoreVary) return true;
  const fields = varyOf(item.headers);
  if (!fields.length) return true;
  const was = new Headers(item.reqHeaders);
  return fields.every((n) => n !== '*' && was.get(n) === q.headers.get(n));
};
// The last list, parsed: every match reads it, and parsing costs more than matching. Entries are
// never changed, only copied (stored, toRequest).
let seenText, seenList;
const entries = (id) => {
  const text = N(OP.cacheList, id);
  if (text !== seenText) { seenList = JSON.parse(text).map(([eid, meta]) => ({ eid, ...JSON.parse(meta) })); seenText = text; }
  return seenList;
};
const find = (id, request, o) => {
  if (request === undefined) return entries(id);
  const q = query(request, o);
  return q ? entries(id).filter((e) => matches(q, e, o)) : [];
};
const toResponse = (id, e) => D.make(e.body ? N(OP.cacheBody, id, e.eid) || new Uint8Array(0) : null, e);
const toRequest = (e) => new Request(e.url, { method: e.method, headers: e.reqHeaders });

const checkRequest = (q, what) => {
  if (!/^https?:/.test(q.url)) throw new TypeError("Failed to execute '" + what + "' on 'Cache': Request scheme '" + q.url.split(':')[0] + "' is unsupported");
  if (q.method !== 'GET') throw new TypeError("Failed to execute '" + what + "' on 'Cache': Request method '" + q.method + "' is unsupported");
};
const checkResponse = (r, what) => {
  const s = D.response(r);
  if (s.status === 206) throw new TypeError("Failed to execute '" + what + "' on 'Cache': Partial response (status code 206) is unsupported");
  if (varyOf(D.headers(s.headers)).includes('*')) throw new TypeError("Failed to execute '" + what + "' on 'Cache': Vary header contains *");
  if (D.used(s)) throw new TypeError("Failed to execute '" + what + "' on 'Cache': Response body is already used");
  return s;
};
// Write [request state, response state, body bytes] triples, replacing what they match; all or
// nothing. `batched` (addAll): two of them must not match each other.
const store = (id, batch, batched) => {
  const old = entries(id), gone = new Set(), items = [];
  for (const [q, s] of batch) {
    const item = {
      url: q.url, method: q.method, reqHeaders: D.headers(q.headers), resUrl: s.url,
      status: s.status, statusText: s.statusText, headers: D.headers(s.headers), type: s.type,
      redirected: s.redirected, body: s.body != null,
    };
    if (batched && items.some((a) => matches(q, a, {}))) throw new DOMException("Failed to execute 'addAll' on 'Cache': duplicate requests", 'InvalidStateError');
    for (const e of old) if (matches(q, e, {})) gone.add(e.eid);
    items.push(item);
  }
  const lengths = batch.map((b) => (b[2] ? b[2].length : 0));
  const all = new Uint8Array(lengths.reduce((n, l) => n + l, 0));
  batch.reduce((at, b, i) => { if (b[2]) all.set(b[2], at); return at + lengths[i]; }, 0);
  N(OP.cacheWrite, id, JSON.stringify([...gone]), JSON.stringify(items.map((i) => JSON.stringify(i))), JSON.stringify(lengths), all);
};

const ids = new WeakMap();
const cacheId = (c) => { const id = ids.get(c); if (id === undefined) throw illegal(); return id; };
// The response's URL is stored beside the request's (`resUrl`).
const stored = (id, e) => toResponse(id, { ...e, url: e.resUrl });

// add() and addAll(): fetch everything, then write it all or nothing.
const addAll = (cache, requests, what) => {
  let id, list;
  try {
    id = cacheId(cache);
    list = requests.map((r) => (D.request(r) ? r : new Request(r)));
    for (const r of list) checkRequest(D.request(r), what);
  } catch (e) { return rejected(e); }
  const stop = new AbortController();
  for (const r of list) {
    const signal = D.request(r).signal;
    if (!signal) continue;
    if (signal.aborted) stop.abort(signal.reason);
    else signal.addEventListener('abort', () => stop.abort(signal.reason), { once: true });
  }
  const fetches = list.map((r) => fetch(r, { signal: stop.signal }).then((res) => {
    if (!res.ok || res.status === 206) throw new TypeError("Failed to execute '" + what + "' on 'Cache': Request failed");
    const s = checkResponse(res, what);
    return D.read(s).then((bytes) => [D.request(r), s, s.body == null ? null : bytes]);
  }));
  return Promise.all(fetches).then((batch) => op(() => store(id, batch, true)), (e) => { stop.abort(); throw e; });
};

class Cache {
  constructor() { throw new TypeError('Illegal constructor'); }
  match(request, o = undefined) {
    const self = this, n = arguments.length;
    return op(() => { const id = cacheId(self); need(1, n, 'match'); const e = find(id, request, options(o))[0]; return e && stored(id, e); });
  }
  matchAll(request = undefined, o = undefined) {
    const self = this;
    return op(() => { const id = cacheId(self); return Object.freeze(find(id, request, options(o)).map((e) => stored(id, e))); });
  }
  add(request) {
    if (!arguments.length) return rejected(new TypeError("Failed to execute 'add' on 'Cache': 1 argument required, but only 0 present."));
    return addAll(this, [request], 'add').then(() => undefined);
  }
  addAll(requests) {
    if (!arguments.length || requests === null || typeof requests !== 'object' || typeof requests[Symbol.iterator] !== 'function') return rejected(new TypeError("Failed to execute 'addAll' on 'Cache': The argument is not a sequence"));
    let list;
    try { list = [...requests]; } catch (e) { return rejected(e); }
    return addAll(this, list, 'addAll').then(() => undefined);
  }
  put(request, response) {
    let id, q, s, n = arguments.length;
    try {
      id = cacheId(this);
      need(2, n, 'put');
      q = D.request(request) || D.request(new Request(request));
      checkRequest(q, 'put');
      if (!D.response(response)) throw new TypeError("Failed to execute 'put' on 'Cache': parameter 2 is not of type 'Response'.");
      s = checkResponse(response, 'put');
    } catch (e) { return rejected(e); }
    return D.read(s).then((bytes) => op(() => store(id, [[q, s, s.body == null ? null : bytes]])));
  }
  delete(request, o = undefined) {
    const self = this, n = arguments.length;
    return op(() => {
      const id = cacheId(self);
      need(1, n, 'delete');
      const gone = find(id, request, options(o)).map((e) => e.eid);
      return gone.length > 0 && N(OP.cacheWrite, id, JSON.stringify(gone), '[]', '[]', new Uint8Array(0)) > 0;
    });
  }
  keys(request = undefined, o = undefined) {
    const self = this;
    return op(() => Object.freeze(find(cacheId(self), request, options(o)).map(toRequest)));
  }
}
const newCache = (id) => { const c = Object.create(Cache.prototype); ids.set(c, id); return c; };

let storage = null;
const own = (o) => { if (o !== storage) throw illegal(); };
// Names cross as JSON strings: lone surrogates stay apart.
const nameArg = (n, name, what) => { need(1, n, what); return JSON.stringify(String(name)); };
class CacheStorage {
  constructor() { throw new TypeError('Illegal constructor'); }
  match(request, o = undefined) {
    const self = this, n = arguments.length;
    return op(() => {
      own(self);
      need(1, n, 'match');
      const d = dict(o), opts = options(d), only = d.cacheName;
      const names = only === undefined ? JSON.parse(N(OP.cacheNames)) : [String(only)];
      for (const name of names) {
        const id = N(OP.cacheFind, JSON.stringify(name));
        const e = id === null ? undefined : find(id, request, opts)[0];
        if (e) return stored(id, e);
      }
      return undefined;
    });
  }
  has(cacheName) { const self = this, n = arguments.length; return op(() => { own(self); return N(OP.cacheFind, nameArg(n, cacheName, 'has')) !== null; }); }
  open(cacheName) { const self = this, n = arguments.length; return op(() => { own(self); return newCache(N(OP.cacheOpen, nameArg(n, cacheName, 'open'))); }); }
  delete(cacheName) { const self = this, n = arguments.length; return op(() => { own(self); return N(OP.cacheDelete, nameArg(n, cacheName, 'delete')); }); }
  keys() { const self = this; return op(() => { own(self); return JSON.parse(N(OP.cacheNames)); }); }
}
storage = Object.create(CacheStorage.prototype);
return { CacheStorage, Cache, caches: storage };
