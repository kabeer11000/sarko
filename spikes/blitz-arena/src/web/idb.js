// IndexedDB (lazily evaluated by web.js as the body of function (N, OP, C, Emitter,
// mkEvent, OPAQUE)).
// Each database is held in memory as plain JS data and written back whole (C.ser) through
// op idbSave when a readwrite/versionchange transaction commits; idbLoad reads it on open.
// The profile store (src/web/store.rs) keeps one JSON file per origin.
// Every realm (page, frame, worker, other tabs) has its own copy, `rev` its revision in the
// store: a transaction starts by reloading a stale copy, and a write transaction first takes
// the database's write lock for this realm (idbLock), so no realm saves over another's changes.
// ponytail: whole-database writes per commit and linear scans: fine for idb-keyval /
// localforage-sized data; a real B-tree store if a site keeps megabytes here.
const err = (name, msg) => (typeof DOMException === 'function' ? new DOMException(msg || name, name) : Object.assign(new Error(msg || name), { name }));
// ponytail: request callbacks ride setTimeout(0), clamped to 4 ms after 5 nested levels (long
// cursor walks); pass prelude's unclamped `task` into this module when that shows up in a profile.
const later = (f) => setTimeout(f, 0);

// ---- keys
function keyType(k) {
  if (typeof k === 'number') return Number.isNaN(k) ? 0 : 1;
  if (k instanceof Date) return Number.isNaN(k.getTime()) ? 0 : 2;
  if (typeof k === 'string') return 3;
  if (k instanceof ArrayBuffer || ArrayBuffer.isView(k)) return 4;
  if (Array.isArray(k)) return k.every((x) => keyType(x)) ? 5 : 0;
  return 0;
}
function valid(k) { if (!keyType(k)) throw err('DataError', 'The parameter is not a valid key.'); return k; }
function bytes(k) { return k instanceof ArrayBuffer ? new Uint8Array(k) : new Uint8Array(k.buffer, k.byteOffset, k.byteLength); }
function cmp(a, b) {
  const ta = keyType(valid(a)), tb = keyType(valid(b));
  if (ta !== tb) return ta < tb ? -1 : 1;
  switch (ta) {
    case 1: return a < b ? -1 : a > b ? 1 : 0;
    case 2: return cmp(a.getTime(), b.getTime());
    case 3: return a < b ? -1 : a > b ? 1 : 0;
    case 4: { const x = bytes(a), y = bytes(b); for (let i = 0; i < Math.min(x.length, y.length); i++) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1; return cmp(x.length, y.length); }
    case 5: { for (let i = 0; i < Math.min(a.length, b.length); i++) { const c = cmp(a[i], b[i]); if (c) return c; } return cmp(a.length, b.length); }
  }
  return 0;
}
// Binary keys are stored and returned as ArrayBuffer copies (convert a value to a key).
const copyKey = (k) => (k instanceof Date ? new Date(k.getTime()) : Array.isArray(k) ? k.map(copyKey) : k instanceof ArrayBuffer || ArrayBuffer.isView(k) ? bytes(k).slice().buffer : k);

// getAll / getAllKeys / getAllRecords: (query, count) or an IDBGetAllOptions dictionary
// { query, count, direction } (https://w3c.github.io/IndexedDB/#dom-idbobjectstore-getall).
const isKeyLike = (q) => q instanceof IDBKeyRange || Array.isArray(q) || q instanceof Date || q instanceof ArrayBuffer || ArrayBuffer.isView(q);
const directions = ['next', 'nextunique', 'prev', 'prevunique'];
function getAllArgs(q, n) {
  let dir = 'next';
  if (q !== null && typeof q === 'object' && !isKeyLike(q)) { n = q.count; dir = q.direction === undefined ? 'next' : String(q.direction); q = q.query; }
  if (!directions.includes(dir)) throw new TypeError(`'${dir}' is not a valid IDBCursorDirection`);
  if (n !== undefined) { n = Number(n); if (!Number.isFinite(n) || n < 0 || n > 4294967295) throw new TypeError('count is out of range'); n = Math.trunc(n); }
  return { r: toRange(q), n, dir };
}
// entries: [key, primaryKey, value] ascending; pick: what each result is.
function getAllFrom(entries, a, pick) {
  let e = entries.filter(([k]) => inRange(a.r, k));
  if (a.dir.endsWith('unique')) e = e.filter((x, i, all) => i === 0 || cmp(all[i - 1][0], x[0]) !== 0);
  if (a.dir.startsWith('prev')) e.reverse();
  if (a.n) e = e.slice(0, a.n);
  return e.map(pick);
}
const pickValue = (e) => C.clone(e[2]), pickKey = (e) => copyKey(e[1]);
class IDBRecord {
  constructor(e) { Object.defineProperty(this, '_e', { value: [copyKey(e[0]), copyKey(e[1]), C.clone(e[2])] }); }
  get key() { return this._e[0]; }
  get primaryKey() { return this._e[1]; }
  get value() { return this._e[2]; }
  get [Symbol.toStringTag]() { return 'IDBRecord'; }
}
const pickRecord = (e) => new IDBRecord(e);

class IDBKeyRange {
  constructor(lower, upper, lowerOpen, upperOpen) { Object.assign(this, { lower, upper, lowerOpen: !!lowerOpen, upperOpen: !!upperOpen }); }
  static only(k) { valid(k); return new IDBKeyRange(k, k, false, false); }
  static lowerBound(k, open) { valid(k); return new IDBKeyRange(k, undefined, open, true); }
  static upperBound(k, open) { valid(k); return new IDBKeyRange(undefined, k, true, open); }
  static bound(l, u, lo, uo) { if (cmp(l, u) > 0) throw err('DataError', 'lower > upper'); return new IDBKeyRange(l, u, lo, uo); }
  includes(k) {
    if (this.lower !== undefined) { const c = cmp(k, this.lower); if (c < 0 || (c === 0 && this.lowerOpen)) return false; }
    if (this.upper !== undefined) { const c = cmp(k, this.upper); if (c > 0 || (c === 0 && this.upperOpen)) return false; }
    return true;
  }
}
const toRange = (q) => (q === undefined || q === null ? null : q instanceof IDBKeyRange ? q : IDBKeyRange.only(q));
const inRange = (r, k) => !r || r.includes(k);

function extract(v, path) {
  if (Array.isArray(path)) return path.map((p) => extract(v, p));
  if (path === '') return v;
  let o = v;
  for (const part of String(path).split('.')) { if (o === null || o === undefined || typeof o !== 'object' && typeof o !== 'string') return undefined; o = part === 'length' && typeof o === 'string' ? o.length : o[part]; }
  return o;
}
function inject(v, path, key) {
  const parts = String(path).split('.');
  let o = v;
  for (let i = 0; i < parts.length - 1; i++) { if (o[parts[i]] === undefined) o[parts[i]] = {}; o = o[parts[i]]; }
  o[parts[parts.length - 1]] = key;
}

// https://w3c.github.io/IndexedDB/#valid-key-path: '' or identifiers joined by '.', or a list of
// those; stored as strings (a keyPath object with toString is converted once, here).
const validPath = (p) => p === '' || p.split('.').every((id) => /^[\p{ID_Start}$_][\p{ID_Continue}$\u200C\u200D]*$/u.test(id));
function toKeyPath(p) {
  const v = Array.isArray(p) ? Array.from(p, String) : String(p);
  if ((Array.isArray(v) ? v : [v]).some((x) => !validPath(x))) throw err('SyntaxError', 'Invalid keyPath');
  return v;
}
// ---- storage model: db = { name, version, stores: { name: { keyPath, autoIncrement, next, indexes: {name: {keyPath, unique, multiEntry}}, recs: [[key, value]] } } }
// name -> model, shared by the connections of this realm. `writers`: its active write
// transactions; `gen`: how many times this realm lost the lock under such transactions: one of an
// older generation neither saves nor restores its snapshot.
const open = new Map();
const me = crypto.randomUUID(); // this realm, as the lock's holder
function read(name) {
  const s = N(OP.idbLoad, name);
  return !s ? { version: 0, stores: {} } : s[0] === 'I' ? fromFile(JSON.parse(s.slice(1))) : C.de(s);
}
// The model of database `name`, reloaded if another realm saved it. Never while this realm
// writes: then it holds the lock and the model is ahead of the store.
function load(name, rev = Number(N(OP.idbRev, name, ''))) {
  let m = open.get(name);
  if (!m) open.set(name, (m = { name, version: 0, stores: {}, rev: 0, writers: 0, gen: 0 }));
  if (m.rev !== rev && !m.writers) { const { version, stores } = read(name); Object.assign(m, { version, stores, rev }); }
  return m;
}
// Run f(model) once this realm holds the write lock; f's transaction ends with unlock(m, gen).
// failed(e): the database could not be read (the lock is free again).
// ponytail: polled while another realm writes (a rare few ms); a queue with wake-ups if that
// shows up in a profile.
function locked(name, f, failed) {
  let m;
  try {
    const rev = N(OP.idbLock, name, me);
    if (rev === null) return void setTimeout(() => locked(name, f, failed), 2);
    m = open.get(name);
    // Our lease ran out under a transaction and another realm saved: taking the lock again must
    // not make that transaction's copy look current.
    if (m && m.writers && m.rev !== Number(rev)) { m.gen++; m.writers = 0; }
    m = load(name, Number(rev));
  } catch (e) {
    if (!m || !m.writers) N(OP.idbUnlock, name, me);
    return failed(unreadable(e));
  }
  m.writers++;
  f(m);
}
function unlock(m, gen) { if (gen === m.gen && !--m.writers) N(OP.idbUnlock, m.name, me); }
// Still ours to save? Also extends the lock's lease.
const holding = (m, gen) => gen === m.gen && N(OP.idbRev, m.name, me) !== null;
const unreadable = (e) => (e instanceof DOMException ? e : err('UnknownError', 'The database could not be read or written: ' + e));
// File: 'I' + { name, version, stores: { name: { meta, recs: [[keyTree, valueTree]] } } }. Records
// are immutable once stored (a put replaces the entry), so each entry's JSON is encoded once
// and reused by every later save; a commit then costs string joins, not re-encoding the
// database. Older files (one C.ser record) still load.
const fragments = new WeakMap();
const fragment = (e) => { let f = fragments.get(e); if (f === undefined) { f = '[' + C.json(e[0]) + ',' + C.json(e[1]) + ']'; fragments.set(e, f); } return f; };
const meta = (st) => ({ keyPath: st.keyPath, autoIncrement: st.autoIncrement, next: st.next, indexes: st.indexes });
function save(m) {
  const stores = Object.entries(m.stores).map(([n, st]) => JSON.stringify(n) + ':{"meta":' + JSON.stringify(meta(st)) + ',"recs":[' + st.recs.map(fragment).join(',') + ']}');
  N(OP.idbSave, m.name, 'I{"name":' + JSON.stringify(m.name) + ',"version":' + JSON.stringify(m.version) + ',"stores":{' + stores.join(',') + '}}');
  m.rev++; // as the store counts
}
function fromFile(o) {
  const stores = {};
  for (const [n, st] of Object.entries(o.stores)) stores[n] = { ...st.meta, recs: st.recs.map(([k, v]) => [C.unjson(k), C.unjson(v)]) };
  return { name: o.name, version: o.version, stores };
}
// Abort restores this copy: store and index metadata copied, record lists sliced (entries are
// immutable, see `fragment`), instead of serializing the whole database per write transaction.
const snapshot = (stores) => Object.fromEntries(Object.entries(stores).map(([n, st]) => [n, { ...st, indexes: Object.fromEntries(Object.entries(st.indexes).map(([k, ix]) => [k, { ...ix }])), recs: st.recs.slice() }]));
const find = (store, key) => lowerBound(store.recs, key);
// Sorted [key, primaryKey, value] lists, cached until the store changes (`touch`): cursors
// and getAll read them on every step, so rebuilding and sorting them each time made a cursor
// walk O(n^2 log n). Callers never mutate the returned arrays.
const revs = new WeakMap(), lists = new WeakMap();
const touch = (store) => revs.set(store, (revs.get(store) || 0) + 1);
function cached(owner, store, build) {
  const rev = revs.get(store) || 0, c = lists.get(owner);
  if (c && c.rev === rev && c.recs === store.recs) return c.out;
  const out = build();
  lists.set(owner, { rev, recs: store.recs, out });
  return out;
}
const storeEntries = (store) => cached(store, store, () => store.recs.map(([k, v]) => [k, k, v]));
// First index of `list` (sorted by [0]) whose key is not below `k`.
function lowerBound(list, k) {
  let lo = 0, hi = list.length;
  while (lo < hi) { const mid = (lo + hi) >> 1; if (cmp(list[mid][0], k) < 0) lo = mid + 1; else hi = mid; }
  return lo;
}
const indexEntries = (store, ix) => cached(ix, store, () => buildIndex(store, ix));
function buildIndex(store, ix) {
  const out = [];
  for (const [pk, v] of store.recs) {
    const k = extract(v, ix.keyPath);
    if (ix.multiEntry && Array.isArray(k)) { for (const x of new Set(k)) if (keyType(x)) out.push([x, pk, v]); }
    else if (k !== undefined && keyType(k)) out.push([k, pk, v]);
  }
  out.sort((a, b) => cmp(a[0], b[0]) || cmp(a[1], b[1]));
  return out;
}

// ---- requests and transactions
const listenerThrew = () => err('AbortError', 'An event listener threw.');
class IDBRequest extends Emitter {
  constructor(source, tx) { super(); this.source = source; this.transaction = tx; this.readyState = 'pending'; this._result = undefined; this._error = null; this.onsuccess = this.onerror = null; }
  get result() { if (this.readyState !== 'done') throw err('InvalidStateError', 'request not finished'); return this._result; }
  get error() { if (this.readyState !== 'done') throw err('InvalidStateError', 'request not finished'); return this._error; }
}
class IDBOpenDBRequest extends IDBRequest {
  constructor() { super(null, null); this.onupgradeneeded = this.onblocked = null; }
  _fail(e) { this._result = undefined; this._error = e; this.readyState = 'done'; this.dispatchEvent(mkEvent('error')); }
}
class IDBVersionChangeEvent {}

class IDBTransaction extends Emitter {
  constructor(db, names, mode) {
    super();
    this.db = db; this.mode = mode; this._names = names; this._q = []; this._done = false; this._dirty = false; this.error = null;
    this.oncomplete = this.onerror = this.onabort = null;
    this._snap = null;
    if (mode === 'versionchange') { this._begun = true; this._gen = db._m.gen; this._snap = snapshot(db._m.stores); } // open() holds the lock
    this._kick();
  }
  // Before the first request runs: the current data, for a writer under the lock.
  _begin() {
    if (this.mode === 'readonly') {
      try { load(this.db._m.name); } catch (e) { this._q = []; this._abort(unreadable(e)); return false; }
      return (this._begun = true);
    }
    if (!this._waiting) {
      this._waiting = true;
      locked(this.db._m.name, (m) => {
        this._begun = true;
        this._gen = m.gen;
        if (this._done) return unlock(m, m.gen);
        this._snap = snapshot(m.stores);
        this._kick();
      }, (e) => { this._q = []; this._abort(e); });
    }
    return this._begun;
  }
  get objectStoreNames() { return list(this._names); }
  get durability() { return 'default'; }
  objectStore(name) {
    if (this._done) throw err('InvalidStateError', 'The transaction has finished.');
    if (!this._names.includes(name)) throw err('NotFoundError', `No objectStore named ${name} in this transaction`);
    return new IDBObjectStore(this, name);
  }
  _req(source, run) {
    if (this._done || this._committing) throw err('TransactionInactiveError', 'The transaction has finished.');
    const r = new IDBRequest(source, this);
    this._q.push([r, run]);
    this._kick();
    return r;
  }
  _write() { if (this.mode === 'readonly') throw err('ReadOnlyError', 'The transaction is read-only.'); this._dirty = true; }
  _kick() { if (!this._sched) { this._sched = true; later(() => this._step()); } }
  _step() {
    this._sched = false;
    if (this._done || (!this._begun && !this._begin())) return;
    if (this._snap && !holding(this.db._m, this._gen)) return this._lost();
    while (this._q.length) {
      const [r, run] = this._q.shift();
      let ok = false;
      try {
        r._result = run(); r.readyState = 'done'; ok = true; r.dispatchEvent(mkEvent('success'));
        if (r._threw && !this._committing) { this._q = []; return this._abort(listenerThrew()); }
      }
      catch (e) {
        if (ok) throw e;
        r._error = e; r.readyState = 'done';
        const ev = mkEvent('error', { bubbles: true });
        let prevented = false; ev.preventDefault = () => { prevented = true; };
        r.dispatchEvent(ev);
        if (r._threw && !this._committing) { this._q = []; return this._abort(listenerThrew()); }
        if (!prevented) {
          this.error = e; this.dispatchEvent(ev);
          return this._abort(this._threw ? listenerThrew() : e);
        }
      }
    }
    // Requests queued by promise continuations of this task still get in: commit later.
    later(() => { if (!this._q.length && !this._done) this._commit(); else this._kick(); });
  }
  // The lock's lease ran out (this realm stood still for seconds) and another realm may have
  // written since: saving would undo that, so the transaction fails.
  _lost() {
    const m = this.db._m;
    if (this._gen === m.gen) { m.gen++; m.writers = 0; m.rev = 0; } // every writer here lost it: read again
    this._q = [];
    this._abort(err('UnknownError', 'The database was taken over by another writer.'));
  }
  _commit() {
    if (this._snap && this._dirty && !holding(this.db._m, this._gen)) return this._lost();
    if (this._dirty) { try { save(this.db._m); } catch (e) { return this._abort(unreadable(e)); } }
    this._done = true;
    if (this._snap) unlock(this.db._m, this._gen);
    this.dispatchEvent(mkEvent('complete'));
    if (this._after) this._after();
  }
  _abort(e) {
    if (this._done) return;
    this._done = true;
    const m = this.db._m;
    if (this._snap && this._gen === m.gen) { // else the model is another transaction's by now
      m.stores = this._snap;
      if (this.mode === 'versionchange') m.version = this._oldVersion || 0;
    }
    if (this.mode !== 'readonly' && this._begun) unlock(m, this._gen);
    this.error = e || err('AbortError', 'The transaction was aborted.');
    this.dispatchEvent(mkEvent('abort'));
    if (this._after) this._after(this.error);
  }
  _open() { if (this._done || this._committing) throw err('InvalidStateError', 'The transaction has finished.'); }
  abort() { this._open(); this._q = []; this._abort(); }
  commit() { this._open(); this._committing = true; this._kick(); }
}

const list = (names) => { const a = names.slice().sort(); a.contains = (n) => a.includes(n); a.item = (i) => a[i] ?? null; return a; };

class IDBObjectStore {
  constructor(tx, name) { this.transaction = tx; this.name = name; }
  get _s() { const s = this.transaction.db._m.stores[this.name]; if (!s) throw err('InvalidStateError', 'The object store has been deleted.'); return s; }
  get keyPath() { return this._s.keyPath; }
  get autoIncrement() { return this._s.autoIncrement; }
  get indexNames() { return list(Object.keys(this._s.indexes)); }
  _put(value, key, noOverwrite) {
    this.transaction._write();
    const s = this._s;
    const v = C.clone(value);
    if (s.keyPath !== null && s.keyPath !== undefined) {
      if (key !== undefined) throw err('DataError', 'key given for an in-line key store');
      key = extract(v, s.keyPath);
    }
    const generate = key === undefined && s.autoIncrement;
    if (!generate) key = copyKey(valid(key));
    // Runs once the transaction has its data: `_begin` may replace the store object, after it
    // the store is this one even if another took its name (deleteObjectStore, createObjectStore).
    const begun = this.transaction._begun && s;
    return () => {
      const s = begun || this._s;
      if (generate) { key = s.next++; if (s.keyPath !== null && s.keyPath !== undefined) inject(v, s.keyPath, key); }
      else if (s.autoIncrement && typeof key === 'number' && key >= s.next) s.next = Math.floor(key) + 1;
      const i = find(s, key);
      const exists = i < s.recs.length && cmp(s.recs[i][0], key) === 0;
      if (exists && noOverwrite) throw err('ConstraintError', 'Key already exists in the object store.');
      for (const [n, ix] of Object.entries(s.indexes)) {
        if (!ix.unique) continue;
        const k = extract(v, ix.keyPath);
        if (k === undefined || !keyType(k)) continue;
        const list = indexEntries(s, ix);
        for (let j = lowerBound(list, k); j < list.length && cmp(list[j][0], k) === 0; j++) if (cmp(list[j][1], key) !== 0) throw err('ConstraintError', `Unique index ${n} violated`);
      }
      if (exists) s.recs[i] = [key, v]; else s.recs.splice(i, 0, [key, v]);
      touch(s);
      return copyKey(key);
    };
  }
  put(value, key) { const run = this._put(value, key, false); return this.transaction._req(this, run); }
  add(value, key) { const run = this._put(value, key, true); return this.transaction._req(this, run); }
  get(q) { this._s; const r = toRange(q); return this.transaction._req(this, () => { const e = this._s.recs.find(([k]) => inRange(r, k)); return e ? C.clone(e[1]) : undefined; }); }
  getKey(q) { this._s; const r = toRange(q); return this.transaction._req(this, () => { const e = this._s.recs.find(([k]) => inRange(r, k)); return e ? copyKey(e[0]) : undefined; }); }
  _all(q, n, pick) { this._s; const a = getAllArgs(q, n); return this.transaction._req(this, () => getAllFrom(storeEntries(this._s), a, pick)); }
  getAll(q, n) { return this._all(q, n, pickValue); }
  getAllKeys(q, n) { return this._all(q, n, pickKey); }
  getAllRecords(o) { return this._all(o === undefined ? {} : o, undefined, pickRecord); }
  count(q) { this._s; const r = toRange(q); return this.transaction._req(this, () => this._s.recs.filter(([k]) => inRange(r, k)).length); }
  delete(q) { this._s; this.transaction._write(); const r = toRange(q); return this.transaction._req(this, () => { const s = this._s; s.recs = s.recs.filter(([k]) => !inRange(r, k)); return undefined; }); }
  clear() { this._s; this.transaction._write(); return this.transaction._req(this, () => { this._s.recs = []; return undefined; }); }
  openCursor(q, dir) { this._s; return cursor(this, toRange(q), dir, true, () => storeEntries(this._s)); }
  openKeyCursor(q, dir) { this._s; return cursor(this, toRange(q), dir, false, () => storeEntries(this._s)); }
  index(name) { if (!this._s.indexes[name]) throw err('NotFoundError', `No index named ${name}`); return new IDBIndex(this, name); }
  createIndex(name, keyPath, opts) {
    if (this.transaction.mode !== 'versionchange') throw err('InvalidStateError', 'Not in a versionchange transaction');
    if (this._s.indexes[name]) throw err('ConstraintError', `Index ${name} exists`);
    keyPath = toKeyPath(keyPath);
    if (Array.isArray(keyPath) && opts && opts.multiEntry) throw err('InvalidAccessError', 'multiEntry index with an array keyPath');
    this._s.indexes[name] = { keyPath, unique: !!(opts && opts.unique), multiEntry: !!(opts && opts.multiEntry) };
    this.transaction._dirty = true;
    return new IDBIndex(this, name);
  }
  deleteIndex(name) { delete this._s.indexes[name]; this.transaction._dirty = true; }
}

class IDBIndex {
  constructor(store, name) { this.objectStore = store; this.name = name; }
  get _ix() { return this.objectStore._s.indexes[this.name]; }
  get keyPath() { return this._ix.keyPath; }
  get unique() { return this._ix.unique; }
  get multiEntry() { return this._ix.multiEntry; }
  _entries() { return indexEntries(this.objectStore._s, this._ix); }
  _live() { if (!this._ix) throw err('InvalidStateError', 'The index has been deleted.'); }
  _req(run) { return this.objectStore.transaction._req(this, run); }
  get(q) { this._live(); const r = toRange(q); return this._req(() => { const e = this._entries().find(([k]) => inRange(r, k)); return e ? C.clone(e[2]) : undefined; }); }
  getKey(q) { this._live(); const r = toRange(q); return this._req(() => { const e = this._entries().find(([k]) => inRange(r, k)); return e ? copyKey(e[1]) : undefined; }); }
  _all(q, n, pick) { this._live(); const a = getAllArgs(q, n); return this._req(() => getAllFrom(this._entries(), a, pick)); }
  getAll(q, n) { return this._all(q, n, pickValue); }
  getAllKeys(q, n) { return this._all(q, n, pickKey); }
  getAllRecords(o) { return this._all(o === undefined ? {} : o, undefined, pickRecord); }
  count(q) { this._live(); const r = toRange(q); return this._req(() => this._entries().filter(([k]) => inRange(r, k)).length); }
  openCursor(q, dir) { this._live(); return cursor(this, toRange(q), dir, true, () => this._entries()); }
  openKeyCursor(q, dir) { this._live(); return cursor(this, toRange(q), dir, false, () => this._entries()); }
}

class IDBCursor {
  constructor(source, req, dir, withValue) { this._source = source; this._request = req; this._dir = dir; this._wv = withValue; this._got = false; }
  get source() { return this._source; }
  get request() { return this._request; }
  get direction() { return this._dir; }
  // The same key objects until the cursor moves (https://w3c.github.io/IndexedDB/#dom-idbcursor-key).
  get key() { if (!this._e) return undefined; if (this._k === undefined || this._ke !== this._e) { this._ke = this._e; this._k = copyKey(this._e[0]); this._pk = copyKey(this._e[1]); } return this._k; }
  get primaryKey() { return this._e ? (this.key, this._pk) : undefined; }
  get value() { return this._wv && this._e ? C.clone(this._e[2]) : undefined; }
  // The transaction, then the source, then a value to step from.
  _ready() {
    const s = this._store();
    if (s.transaction._done) throw err('TransactionInactiveError', 'The transaction has finished.');
    s._s;
    if (this._source instanceof IDBIndex) this._source._live();
    if (!this._got) throw err('InvalidStateError', 'The cursor is iterating or past its end.');
  }
  continue(key) { this._ready(); this._next(key === undefined ? null : valid(key), 1); }
  advance(n) {
    if (!(n >= 1)) throw new TypeError('advance count must be positive');
    this._ready(); this._next(null, Math.floor(n));
  }
  continuePrimaryKey(key, pk) { this._ready(); this._next(key, 1, pk); }
  update(v) { const s = this._store(); s.transaction._write(); this._ready(); return s.put(v, s.keyPath == null ? this._e[1] : undefined); }
  delete() { const s = this._store(); s.transaction._write(); this._ready(); return s.delete(this._e[1]); }
  _store() { return this.source instanceof IDBIndex ? this.source.objectStore : this.source; }
}
class IDBCursorWithValue extends IDBCursor {}

function cursor(source, range, dir, withValue, entries) {
  dir = dir || 'next';
  const tx = source instanceof IDBIndex ? source.objectStore.transaction : source.transaction;
  const cur = new (withValue ? IDBCursorWithValue : IDBCursor)(source, null, dir, withValue);
  let pos = null; // last visited [key, primaryKey]
  const step = (target, n, targetPk) => () => {
    let all = entries().filter(([k]) => inRange(range, k));
    const rev = dir.startsWith('prev');
    if (rev) all.reverse();
    if (dir.endsWith('unique')) all = all.filter((e, i) => i === 0 || cmp(e[0], all[i - 1][0]) !== 0);
    let i = 0;
    if (pos) {
      const after = (e) => { const c = cmp(e[0], pos[0]) || (source instanceof IDBIndex && !dir.endsWith('unique') ? cmp(e[1], pos[1]) : 0); return rev ? c < 0 : c > 0; };
      i = all.findIndex(after);
      if (i < 0) i = all.length;
    }
    if (target !== null && target !== undefined) while (i < all.length && (rev ? cmp(all[i][0], target) > 0 : cmp(all[i][0], target) < 0 || (targetPk !== undefined && cmp(all[i][0], target) === 0 && cmp(all[i][1], targetPk) < 0))) i++;
    i += n - 1;
    if (i >= all.length) { cur._e = null; return null; }
    cur._e = all[i];
    pos = [all[i][0], all[i][1]];
    cur._got = true;
    return cur;
  };
  const req = tx._req(source, step(null, 1));
  cur._request = req;
  cur._next = (target, n, pk) => {
    cur._got = false;
    tx._q.push([req, step(target, n, pk)]);
    req.readyState = 'pending';
    tx._kick();
  };
  return req;
}

// ---- databases
class IDBDatabase extends Emitter {
  constructor(m) { super(); this._m = m; this._closed = false; this.onversionchange = this.onclose = this.onabort = this.onerror = null; }
  get name() { return this._m.name; }
  get version() { return this._m.version; }
  get objectStoreNames() { return list(Object.keys(this._m.stores)); }
  transaction(names, mode) {
    if (this._closed) throw err('InvalidStateError', 'The database connection is closing.');
    names = typeof names === 'string' ? [names] : [...names];
    for (const n of names) if (!this._m.stores[n]) throw err('NotFoundError', `No objectStore named ${n}`);
    return new IDBTransaction(this, names, mode === 'readwrite' ? 'readwrite' : 'readonly');
  }
  createObjectStore(name, opts) {
    const tx = this._vtx;
    if (!tx || tx._done) throw err('InvalidStateError', 'Not in a versionchange transaction');
    if (this._m.stores[name]) throw err('ConstraintError', `Object store ${name} already exists`);
    const keyPath = opts && opts.keyPath !== undefined && opts.keyPath !== null ? toKeyPath(opts.keyPath) : null;
    if (opts && opts.autoIncrement && (keyPath === '' || Array.isArray(keyPath))) throw err('InvalidAccessError', 'autoIncrement needs a non-empty, non-array keyPath');
    this._m.stores[name] = { keyPath, autoIncrement: !!(opts && opts.autoIncrement), next: 1, indexes: {}, recs: [] };
    tx._names.push(name);
    tx._dirty = true;
    return new IDBObjectStore(tx, name);
  }
  deleteObjectStore(name) {
    const tx = this._vtx;
    if (!tx || tx._done) throw err('InvalidStateError', 'Not in a versionchange transaction');
    if (!this._m.stores[name]) throw err('NotFoundError', `No objectStore named ${name}`);
    delete this._m.stores[name];
    tx._dirty = true;
  }
  close() { this._closed = true; }
}

const allowed = () => { if (OPAQUE) throw err('SecurityError', 'IndexedDB is not available in a context with an opaque origin.'); };
class IDBFactory {
  open(name, version) {
    allowed();
    name = String(name);
    if (version !== undefined && !(version >= 1)) throw new TypeError('version must be a positive integer');
    const req = new IDBOpenDBRequest();
    const failed = (e) => req._fail(e);
    const start = (m, writing) => {
      const old = m.version;
      const want = version === undefined ? Math.max(old, 1) : Math.floor(version);
      if (want > old && !writing) return locked(name, (m) => start(m, true), failed);
      if (writing && want <= old) unlock(m, m.gen); // another realm upgraded it meanwhile
      if (want < old) return failed(err('VersionError', `Requested version (${want}) is less than the existing version (${old}).`));
      const db = new IDBDatabase(m);
      const ok = () => { req._result = db; req.readyState = 'done'; req.transaction = null; req.dispatchEvent(mkEvent('success')); };
      if (want === old) return ok();
      const tx = new IDBTransaction(db, Object.keys(m.stores), 'versionchange');
      m.version = want;
      tx._oldVersion = old;
      tx._dirty = true;
      db._vtx = tx;
      req.transaction = tx;
      tx._after = (e) => {
        db._vtx = null;
        if (e) failed(err('AbortError', 'The upgrade transaction was aborted.'));
        else later(ok);
      };
      req._result = db;
      req.readyState = 'done';
      req.dispatchEvent(mkEvent('upgradeneeded', { oldVersion: old, newVersion: want }));
      if (req._threw) tx._abort(listenerThrew());
    };
    later(() => { let m; try { m = load(name); } catch (e) { return failed(unreadable(e)); } start(m, false); });
    return req;
  }
  deleteDatabase(name) {
    allowed();
    const req = new IDBOpenDBRequest();
    const failed = (e) => req._fail(e);
    later(() => locked(String(name), (m) => {
      const old = m.version;
      try { N(OP.idbSave, m.name, ''); } catch (e) { return failed(unreadable(e)); } finally { unlock(m, m.gen); }
      Object.assign(m, { version: 0, stores: {}, rev: m.rev + 1 });
      req._result = undefined; req.readyState = 'done';
      req.dispatchEvent(mkEvent('success', { oldVersion: old, newVersion: null }));
    }, failed));
    return req;
  }
  async databases() { allowed(); const s = N(OP.idbNames); return (s ? s.split('\u0001') : []).map((name) => ({ name, version: load(name).version })); }
  cmp(a, b) { return cmp(a, b); }
}

return { indexedDB: new IDBFactory(), IDBFactory, IDBKeyRange, IDBDatabase, IDBTransaction, IDBObjectStore, IDBIndex, IDBCursor, IDBCursorWithValue, IDBRecord, IDBRequest, IDBOpenDBRequest, IDBVersionChangeEvent };
