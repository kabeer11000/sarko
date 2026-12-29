// WHATWG Streams (https://streams.spec.whatwg.org/), part 1 of 4: shared helpers (promises,
// WebIDL conversions, queue-with-sizes, queuing strategies) and ReadableStream with its default
// controller, default reader, async iterator, ReadableStream.from and the default tee.
// Parts 2-4: streams-bytes.js (byte streams, BYOB), streams-writable.js (WritableStream,
// pipeTo), streams-transform.js (TransformStream). Boot scripts (jsdom::ensure_ctx, after
// events.js, before platform.js; also in workers). Behaviour reference: Ladybird
// LibWeb/Streams and the spec's reference implementation; tasks/streams.md.
//
// Internal state lives in records (plain objects) reachable from the public objects only
// through the module-private WeakMap `slots`; algorithms take records, `rec.pub` is the
// page-visible object. The parts share their abstract operations through the hidden
// global __sarko_streams (platform.js uses it for fetch bodies).
(function () {
  'use strict';
  const g = globalThis;
  const I = {};
  Object.defineProperty(g, '__sarko_streams', { value: I, configurable: true });

  // Promises (WebIDL "a new promise", "resolve", "react", ...): the original Promise and
  // Promise.prototype.then, so a page that patches them cannot see or break internal steps.
  const OrigPromise = Promise;
  const pThen = Promise.prototype.then;
  const apply = Reflect.apply;
  const pstate = new WeakMap(); // promise -> { res, rej, state } for promises we settle
  function newPromise() {
    let rec;
    const p = new OrigPromise((res, rej) => { rec = { res, rej, state: 'pending' }; });
    pstate.set(p, rec);
    return p;
  }
  function resolvePromise(p, v) { const r = pstate.get(p); if (r && r.state === 'pending') { r.state = 'fulfilled'; r.res(v); } }
  function rejectPromise(p, e) { const r = pstate.get(p); if (r && r.state === 'pending') { r.state = 'rejected'; r.rej(e); } }
  const isPending = (p) => { const r = pstate.get(p); return !!r && r.state === 'pending'; };
  // WebIDL "a promise resolved with x": always a new promise (adopting a thenable takes extra
  // ticks), unlike Promise.resolve, which returns x itself when it is a native promise.
  const resolvedWith = (v) => new OrigPromise((res) => res(v));
  function rejectedWith(e) { const p = newPromise(); rejectPromise(p, e); return p; }
  const then = (p, f, r) => apply(pThen, p, [f, r]);
  const noop = () => {};
  const markHandled = (p) => { then(p, undefined, noop); };
  // "upon fulfillment/rejection": reactions whose own result is never observed.
  const upon = (p, f, r) => { markHandled(then(p, f, r)); };
  const RESOLVED = resolvedWith(undefined);
  const microtask = (f) => { then(RESOLVED, f); };
  // "wait for all" (WebIDL) without Promise.all, which reads the page-visible then.
  function waitForAll(promises) {
    const out = newPromise();
    let left = promises.length;
    if (!left) resolvePromise(out, []);
    for (const p of promises) upon(p, () => { if (--left === 0) resolvePromise(out, []); }, (e) => rejectPromise(out, e));
    return out;
  }

  // WebIDL conversions.
  const isObject = (x) => (typeof x === 'object' && x !== null) || typeof x === 'function';
  function dict(v, what) {
    if (v === undefined || v === null) return null;
    if (!isObject(v)) throw new TypeError(what + ' is not an object');
    return v;
  }
  const member = (d, k) => (d === null ? undefined : d[k]);
  function callback(v, what) {
    if (v === undefined) return undefined;
    if (typeof v !== 'function') throw new TypeError(what + ' is not a function');
    return v;
  }
  // [EnforceRange] unsigned long long
  function enforceRange(v, what) {
    let x = +v;
    if (!isFinite(x)) throw new TypeError(what + ' is not a finite number');
    x = Math.trunc(x);
    if (x < 0 || x > Number.MAX_SAFE_INTEGER) throw new TypeError(what + ' is out of range');
    return x === 0 ? 0 : x;
  }
  // Invoke a callback whose return type is a promise: exceptions become rejections.
  function invokeP(fn, thisArg, args) {
    try { return resolvedWith(apply(fn, thisArg, args)); } catch (e) { return rejectedWith(e); }
  }

  // Platform objects: records keyed by the public object; brand checks throw TypeError.
  const slots = new WeakMap();
  function attach(pub, rec) { rec.pub = pub; slots.set(pub, rec); return rec; }
  function brand(o, kind, what) {
    const r = slots.get(o);
    if (r === undefined || r.kind !== kind) throw new TypeError('Illegal invocation: not a ' + (what || kind));
    return r;
  }
  const is = (o, kind) => { const r = slots.get(o); return r !== undefined && r.kind === kind; };
  // WebIDL operations returning promises turn thrown exceptions into rejections.
  function promiseOp(O, k, length) {
    const f = O[k];
    const m = { [k]() { try { return apply(f, this, arguments); } catch (e) { return rejectedWith(e); } } }[k];
    Object.defineProperty(m, 'length', { value: length, configurable: true });
    Object.defineProperty(O, k, { value: m, writable: true, configurable: true });
  }
  // WebIDL interface object: operations and attributes enumerable, @@toStringTag, exposed on
  // the global as a non-enumerable property.
  function expose(C, name) {
    for (const O of [C.prototype, C]) {
      for (const k of Object.getOwnPropertyNames(O)) {
        if (k === 'constructor' || k === 'prototype' || k === 'length' || k === 'name') continue;
        const d = Object.getOwnPropertyDescriptor(O, k);
        if (!d.enumerable) { d.enumerable = true; Object.defineProperty(O, k, d); }
      }
    }
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(g, name, { value: C, writable: true, configurable: true });
  }
  const illegal = () => new TypeError('Illegal constructor');
  const DOMEx = (msg, name) => (typeof g.DOMException === 'function' ? new g.DOMException(msg, name) : Object.assign(new Error(msg), { name }));

  // https://streams.spec.whatwg.org/#queue-with-sizes
  function DequeueValue(c) { const pair = c.queue.shift(); c.queueTotalSize -= pair.size; if (c.queueTotalSize < 0) c.queueTotalSize = 0; return pair.value; }
  function EnqueueValueWithSize(c, value, size) {
    // 1. If ! IsNonNegativeNumber(size) is false, throw a RangeError exception.
    if (typeof size !== 'number' || size !== size || size < 0) throw new RangeError('chunk size must be a non-negative number');
    // 2. If size is +Infinity, throw a RangeError exception.
    if (size === Infinity) throw new RangeError('chunk size must be finite');
    c.queue.push({ value, size });
    c.queueTotalSize += size;
  }
  const PeekQueueValue = (c) => c.queue[0].value;
  function ResetQueue(c) { c.queue = []; c.queueTotalSize = 0; }

  // https://streams.spec.whatwg.org/#qs-api: QueuingStrategy dictionary (highWaterMark, size).
  function toStrategy(v) {
    const d = dict(v, 'strategy');
    const out = {};
    const hwm = member(d, 'highWaterMark');
    if (hwm !== undefined) out.highWaterMark = +hwm;
    const size = member(d, 'size');
    if (size !== undefined) out.size = callback(size, 'size');
    return out;
  }
  // https://streams.spec.whatwg.org/#validate-and-normalize-high-water-mark
  function ExtractHighWaterMark(strategy, defaultHWM) {
    if (strategy.highWaterMark === undefined) return defaultHWM;
    const hwm = strategy.highWaterMark;
    if (hwm !== hwm || hwm < 0) throw new RangeError('highWaterMark must be a non-negative number');
    return hwm;
  }
  // https://streams.spec.whatwg.org/#make-size-algorithm-from-size-function
  function ExtractSizeAlgorithm(strategy) {
    const size = strategy.size;
    if (size === undefined) return () => 1;
    return (chunk) => +apply(size, undefined, [chunk]);
  }

  // https://streams.spec.whatwg.org/#blqs-class and #cqs-class
  const byteLengthSize = { size(chunk) { return chunk.byteLength; } }.size;
  const countSize = { size() { return 1; } }.size;
  function strategyInit(init, what) {
    const d = dict(init, what);
    const hwm = member(d, 'highWaterMark');
    if (hwm === undefined) throw new TypeError(what + ': highWaterMark is required');
    return +hwm;
  }
  class ByteLengthQueuingStrategy {
    constructor(init) { attach(this, { kind: 'BLQS', hwm: strategyInit(init, 'ByteLengthQueuingStrategy') }); }
    get highWaterMark() { return brand(this, 'BLQS', 'ByteLengthQueuingStrategy').hwm; }
    get size() { brand(this, 'BLQS', 'ByteLengthQueuingStrategy'); return byteLengthSize; }
  }
  class CountQueuingStrategy {
    constructor(init) { attach(this, { kind: 'CQS', hwm: strategyInit(init, 'CountQueuingStrategy') }); }
    get highWaterMark() { return brand(this, 'CQS', 'CountQueuingStrategy').hwm; }
    get size() { brand(this, 'CQS', 'CountQueuingStrategy'); return countSize; }
  }

  // ---------------------------------------------------------------------------------------
  // ReadableStream: https://streams.spec.whatwg.org/#rs-class

  const ITER_END = {}; // WebIDL "end of iteration"
  const iterResult = (value, done) => ({ value, done });

  class ReadableStream {
    constructor(underlyingSource = undefined, strategy = undefined) {
      // WebIDL: `optional object underlyingSource` (null is not an object), then the
      // QueuingStrategy dictionary; the source dictionary is converted in the body.
      if (underlyingSource !== undefined && !isObject(underlyingSource)) throw new TypeError('ReadableStream: underlyingSource is not an object');
      strategy = toStrategy(strategy);
      // 1-2. underlyingSourceDict: autoAllocateChunkSize, cancel, pull, start, type.
      const src = underlyingSource === undefined ? null : underlyingSource;
      const d = { __proto__: null };
      const aacs = member(src, 'autoAllocateChunkSize');
      if (aacs !== undefined) d.autoAllocateChunkSize = enforceRange(aacs, 'autoAllocateChunkSize');
      d.cancel = callback(member(src, 'cancel'), 'cancel');
      d.pull = callback(member(src, 'pull'), 'pull');
      d.start = callback(member(src, 'start'), 'start');
      const type = member(src, 'type');
      if (type !== undefined) { d.type = String(type); if (d.type !== 'bytes') throw new TypeError("ReadableStream: type must be 'bytes'"); }
      // 3. Perform ! InitializeReadableStream(this).
      const stream = InitializeReadableStream(this);
      // 4. If underlyingSourceDict["type"] is "bytes":
      if (d.type === 'bytes') {
        if (strategy.size !== undefined) throw new RangeError('ReadableStream: a byte stream cannot have a size function');
        const hwm = ExtractHighWaterMark(strategy, 0);
        I.SetUpReadableByteStreamControllerFromUnderlyingSource(stream, src, d, hwm);
      } else {
        // 5. Otherwise: default controller.
        const sizeAlgorithm = ExtractSizeAlgorithm(strategy);
        const hwm = ExtractHighWaterMark(strategy, 1);
        SetUpReadableStreamDefaultControllerFromUnderlyingSource(stream, src, d, hwm, sizeAlgorithm);
      }
    }
    // https://streams.spec.whatwg.org/#rs-from
    static from(asyncIterable) {
      // WebIDL async_sequence conversion: only objects (strings are not accepted).
      if (!isObject(asyncIterable)) throw new TypeError('ReadableStream.from: argument is not an object');
      return ReadableStreamFromIterable(asyncIterable).pub;
    }
    get locked() { return IsReadableStreamLocked(brand(this, 'RS', 'ReadableStream')); }
    cancel(reason = undefined) {
      const s = brand(this, 'RS', 'ReadableStream');
      if (IsReadableStreamLocked(s)) return rejectedWith(new TypeError('Cannot cancel a locked stream'));
      return ReadableStreamCancel(s, reason);
    }
    getReader(options = undefined) {
      const s = brand(this, 'RS', 'ReadableStream');
      const d = dict(options, 'options');
      let mode = member(d, 'mode');
      if (mode !== undefined) { mode = String(mode); if (mode !== 'byob') throw new TypeError("getReader: mode must be 'byob'"); }
      if (mode === undefined) return AcquireReadableStreamDefaultReader(s).pub;
      return I.AcquireReadableStreamBYOBReader(s).pub;
    }
    // https://streams.spec.whatwg.org/#rs-pipe-through
    pipeThrough(transform, options = undefined) {
      const s = brand(this, 'RS', 'ReadableStream');
      const t = dict(transform, 'transform');
      if (t === null) throw new TypeError('pipeThrough: transform is required');
      const readable = t.readable;
      if (!is(readable, 'RS')) throw new TypeError('pipeThrough: transform.readable is not a ReadableStream');
      const writable = t.writable;
      if (!is(writable, 'WS')) throw new TypeError('pipeThrough: transform.writable is not a WritableStream');
      const o = toPipeOptions(options);
      if (IsReadableStreamLocked(s)) throw new TypeError('pipeThrough: the stream is locked');
      const ws = slots.get(writable);
      if (I.IsWritableStreamLocked(ws)) throw new TypeError('pipeThrough: the writable side is locked');
      const promise = I.ReadableStreamPipeTo(s, ws, o.preventClose, o.preventAbort, o.preventCancel, o.signal);
      markHandled(promise);
      return readable;
    }
    pipeTo(destination, options = undefined) {
      const s = brand(this, 'RS', 'ReadableStream');
      if (!is(destination, 'WS')) throw new TypeError('pipeTo: destination is not a WritableStream');
      const o = toPipeOptions(options);
      if (IsReadableStreamLocked(s)) throw new TypeError('pipeTo: the stream is locked');
      const ws = slots.get(destination);
      if (I.IsWritableStreamLocked(ws)) throw new TypeError('pipeTo: the destination is locked');
      return I.ReadableStreamPipeTo(s, ws, o.preventClose, o.preventAbort, o.preventCancel, o.signal);
    }
    tee() { return ReadableStreamTee(brand(this, 'RS', 'ReadableStream'), false).map((b) => b.pub); }
    // WebIDL async iterable<any>(optional ReadableStreamIteratorOptions options = {})
    values(options = undefined) {
      const s = brand(this, 'RS', 'ReadableStream');
      const preventCancel = !!member(dict(options, 'options'), 'preventCancel');
      // https://streams.spec.whatwg.org/#ref-for-asynchronous-iterator-initialization-steps
      const reader = AcquireReadableStreamDefaultReader(s);
      const it = Object.create(AsyncIteratorPrototype);
      attach(it, { kind: 'RSIter', reader, preventCancel, ongoing: null, finished: false });
      return it;
    }
  }
  promiseOp(ReadableStream.prototype, 'pipeTo', 1);
  promiseOp(ReadableStream.prototype, 'cancel', 0);

  // StreamPipeOptions: preventAbort, preventCancel, preventClose, signal.
  function toPipeOptions(v) {
    const d = dict(v, 'options');
    const preventAbort = !!member(d, 'preventAbort');
    const preventCancel = !!member(d, 'preventCancel');
    const preventClose = !!member(d, 'preventClose');
    const signal = member(d, 'signal');
    if (signal !== undefined && !(typeof g.AbortSignal === 'function' && signal instanceof g.AbortSignal)) throw new TypeError('options.signal is not an AbortSignal');
    return { preventAbort, preventCancel, preventClose, signal };
  }

  // https://streams.spec.whatwg.org/#rs-asynciterator: the async iterator prototype.
  const AsyncIteratorPrototype = Object.create(Object.getPrototypeOf(Object.getPrototypeOf(async function* () {}).prototype));
  const iterMethods = {
    // WebIDL asynchronous iterator prototype object: next()
    next() {
      let it;
      try { it = brand(this, 'RSIter', 'ReadableStream async iterator'); } catch (e) { return rejectedWith(e); }
      const nextSteps = () => {
        if (it.finished) return resolvedWith(iterResult(undefined, true));
        const nextPromise = ReadableStreamIteratorNext(it);
        return then(nextPromise, (next) => {
          it.ongoing = null;
          if (next === ITER_END) { it.finished = true; return iterResult(undefined, true); }
          return iterResult(next, false);
        }, (reason) => { it.ongoing = null; it.finished = true; throw reason; });
      };
      it.ongoing = it.ongoing !== null ? then(it.ongoing, nextSteps, nextSteps) : nextSteps();
      return it.ongoing;
    },
    // WebIDL asynchronous iterator prototype object: return(value)
    return(value) {
      let it;
      try { it = brand(this, 'RSIter', 'ReadableStream async iterator'); } catch (e) { return rejectedWith(e); }
      const returnSteps = () => {
        if (it.finished) return resolvedWith(iterResult(value, true));
        it.finished = true;
        return ReadableStreamIteratorReturn(it, value);
      };
      const after = it.ongoing !== null ? then(it.ongoing, returnSteps, returnSteps) : returnSteps();
      it.ongoing = then(after, () => iterResult(value, true));
      return it.ongoing;
    },
  };
  for (const k of ['next', 'return']) Object.defineProperty(AsyncIteratorPrototype, k, { value: iterMethods[k], writable: true, enumerable: true, configurable: true });
  Object.defineProperty(AsyncIteratorPrototype, Symbol.toStringTag, { value: 'ReadableStream AsyncIterator', configurable: true });

  // https://streams.spec.whatwg.org/#ref-for-dfn-get-the-next-iteration-result
  function ReadableStreamIteratorNext(it) {
    const reader = it.reader;
    const promise = newPromise();
    ReadableStreamDefaultReaderRead(reader, {
      chunk: (chunk) => resolvePromise(promise, chunk),
      close: () => { ReadableStreamDefaultReaderRelease(reader); resolvePromise(promise, ITER_END); },
      error: (e) => { ReadableStreamDefaultReaderRelease(reader); rejectPromise(promise, e); },
    });
    return promise;
  }
  // https://streams.spec.whatwg.org/#ref-for-asynchronous-iterator-return
  function ReadableStreamIteratorReturn(it, arg) {
    const reader = it.reader;
    if (reader.stream === undefined) return resolvedWith(undefined);
    if (!it.preventCancel) {
      const result = ReadableStreamReaderGenericCancel(reader, arg);
      ReadableStreamDefaultReaderRelease(reader);
      return result;
    }
    ReadableStreamDefaultReaderRelease(reader);
    return resolvedWith(undefined);
  }

  // https://streams.spec.whatwg.org/#readable-stream-from-iterable
  function ReadableStreamFromIterable(asyncIterable) {
    let stream;
    // 2. Let iteratorRecord be ? GetIterator(asyncIterable, async).
    const rec = GetAsyncIterator(asyncIterable);
    const startAlgorithm = () => undefined;
    const pullAlgorithm = () => {
      let nextResult;
      try { nextResult = apply(rec.next, rec.iterator, []); } catch (e) { return rejectedWith(e); }
      return then(resolvedWith(nextResult), (r) => {
        if (!isObject(r)) throw new TypeError('iterator result is not an object');
        if (r.done) ReadableStreamDefaultControllerClose(stream.controller);
        else ReadableStreamDefaultControllerEnqueue(stream.controller, r.value);
      });
    };
    const cancelAlgorithm = (reason) => {
      const iterator = rec.iterator;
      let returnMethod, returnResult;
      try {
        returnMethod = iterator.return;
        if (returnMethod === undefined || returnMethod === null) return resolvedWith(undefined);
        if (typeof returnMethod !== 'function') throw new TypeError('iterator.return is not a function');
        returnResult = apply(returnMethod, iterator, [reason]);
      } catch (e) { return rejectedWith(e); }
      return then(resolvedWith(returnResult), (r) => { if (!isObject(r)) throw new TypeError('iterator.return() result is not an object'); });
    };
    stream = CreateReadableStream(startAlgorithm, pullAlgorithm, cancelAlgorithm, 0);
    return stream;
  }
  // ECMAScript GetIterator(obj, async), with CreateAsyncFromSyncIterator for sync iterables.
  function GetAsyncIterator(obj) {
    const method = obj == null ? undefined : obj[Symbol.asyncIterator];
    if (method === undefined || method === null) {
      const sync = obj == null ? undefined : obj[Symbol.iterator];
      if (sync === undefined || sync === null) throw new TypeError('ReadableStream.from: argument is not iterable');
      if (typeof sync !== 'function') throw new TypeError('@@iterator is not a function');
      const iterator = apply(sync, obj, []);
      if (!isObject(iterator)) throw new TypeError('iterator is not an object');
      return AsyncFromSyncIterator(iterator, iterator.next);
    }
    if (typeof method !== 'function') throw new TypeError('@@asyncIterator is not a function');
    const iterator = apply(method, obj, []);
    if (!isObject(iterator)) throw new TypeError('iterator is not an object');
    return { iterator, next: iterator.next };
  }
  // https://tc39.es/ecma262/#sec-createasyncfromsynciterator
  function AsyncFromSyncIterator(syncIterator, syncNext) {
    const settle = (r, closeOnReject) => {
      if (!isObject(r)) throw new TypeError('iterator result is not an object');
      const done = !!r.done;
      return then(resolvedWith(r.value), (v) => iterResult(v, done), (e) => {
        if (!done && closeOnReject) { try { const m = syncIterator.return; if (m != null) apply(m, syncIterator, []); } catch (x) { /* the original rejection wins */ } }
        throw e;
      });
    };
    const iterator = {
      next() { try { return settle(apply(syncNext, syncIterator, []), true); } catch (e) { return rejectedWith(e); } },
      return(v) {
        try {
          const m = syncIterator.return;
          if (m === undefined || m === null) return resolvedWith(iterResult(v, true));
          return settle(apply(m, syncIterator, [v]), false);
        } catch (e) { return rejectedWith(e); }
      },
    };
    return { iterator, next: iterator.next };
  }

  // https://streams.spec.whatwg.org/#rs-abstract-ops
  function InitializeReadableStream(pub) {
    return attach(pub, { kind: 'RS', state: 'readable', reader: undefined, storedError: undefined, disturbed: false, controller: undefined });
  }
  // https://streams.spec.whatwg.org/#create-readable-stream
  function CreateReadableStream(startAlgorithm, pullAlgorithm, cancelAlgorithm, highWaterMark = 1, sizeAlgorithm = () => 1) {
    const stream = InitializeReadableStream(Object.create(ReadableStream.prototype));
    const controller = newController(ReadableStreamDefaultController, { kind: 'RSDC' });
    SetUpReadableStreamDefaultController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, highWaterMark, sizeAlgorithm);
    return stream;
  }
  const newController = (C, rec) => attach(Object.create(C.prototype), rec);
  const IsReadableStreamLocked = (s) => s.reader !== undefined;
  // https://streams.spec.whatwg.org/#readable-stream-cancel
  function ReadableStreamCancel(stream, reason) {
    stream.disturbed = true;
    if (stream.state === 'closed') return resolvedWith(undefined);
    if (stream.state === 'errored') return rejectedWith(stream.storedError);
    ReadableStreamClose(stream);
    const reader = stream.reader;
    // 6. If reader is not undefined and reader implements ReadableStreamBYOBReader: close its read-into requests.
    if (reader !== undefined && reader.kind === 'BR') {
      const list = reader.readIntoRequests;
      reader.readIntoRequests = [];
      for (const r of list) r.close(undefined);
    }
    const sourceCancelPromise = stream.controller.cancelSteps(reason);
    return then(sourceCancelPromise, () => undefined);
  }
  // https://streams.spec.whatwg.org/#readable-stream-close
  function ReadableStreamClose(stream) {
    stream.state = 'closed';
    const reader = stream.reader;
    if (reader === undefined) return;
    resolvePromise(reader.closedPromise, undefined);
    if (reader.kind === 'DR') {
      const list = reader.readRequests;
      reader.readRequests = [];
      for (const r of list) r.close();
    }
  }
  // https://streams.spec.whatwg.org/#readable-stream-error
  function ReadableStreamError(stream, e) {
    stream.state = 'errored';
    stream.storedError = e;
    const reader = stream.reader;
    if (reader === undefined) return;
    rejectPromise(reader.closedPromise, e);
    markHandled(reader.closedPromise);
    if (reader.kind === 'DR') ReadableStreamDefaultReaderErrorReadRequests(reader, e);
    else I.ReadableStreamBYOBReaderErrorReadIntoRequests(reader, e);
  }
  const ReadableStreamAddReadRequest = (stream, readRequest) => { stream.reader.readRequests.push(readRequest); };
  function ReadableStreamFulfillReadRequest(stream, chunk, done) {
    const readRequest = stream.reader.readRequests.shift();
    if (done) readRequest.close(); else readRequest.chunk(chunk);
  }
  const ReadableStreamGetNumReadRequests = (stream) => stream.reader.readRequests.length;
  const ReadableStreamHasDefaultReader = (stream) => stream.reader !== undefined && stream.reader.kind === 'DR';

  // https://streams.spec.whatwg.org/#readable-stream-tee
  function ReadableStreamTee(stream, cloneForBranch2) {
    if (stream.controller.kind === 'RBSC') return I.ReadableByteStreamTee(stream);
    return ReadableStreamDefaultTee(stream, cloneForBranch2);
  }
  // https://streams.spec.whatwg.org/#abstract-opdef-readablestreamdefaulttee
  function ReadableStreamDefaultTee(stream, cloneForBranch2) {
    const reader = AcquireReadableStreamDefaultReader(stream);
    let reading = false, readAgain = false, canceled1 = false, canceled2 = false, reason1, reason2, branch1, branch2;
    const cancelPromise = newPromise();
    const pullAlgorithm = () => {
      if (reading) { readAgain = true; return resolvedWith(undefined); }
      reading = true;
      ReadableStreamDefaultReaderRead(reader, {
        chunk: (chunk) => microtask(() => {
          readAgain = false;
          const chunk1 = chunk;
          let chunk2 = chunk;
          if (!canceled2 && cloneForBranch2) {
            try { chunk2 = StructuredClone(chunk2); } catch (e) {
              ReadableStreamDefaultControllerError(branch1.controller, e);
              ReadableStreamDefaultControllerError(branch2.controller, e);
              resolvePromise(cancelPromise, ReadableStreamCancel(stream, e));
              return;
            }
          }
          if (!canceled1) ReadableStreamDefaultControllerEnqueue(branch1.controller, chunk1);
          if (!canceled2) ReadableStreamDefaultControllerEnqueue(branch2.controller, chunk2);
          reading = false;
          if (readAgain) pullAlgorithm();
        }),
        close: () => {
          reading = false;
          if (!canceled1) ReadableStreamDefaultControllerClose(branch1.controller);
          if (!canceled2) ReadableStreamDefaultControllerClose(branch2.controller);
          if (!canceled1 || !canceled2) resolvePromise(cancelPromise, undefined);
        },
        error: () => { reading = false; },
      });
      return resolvedWith(undefined);
    };
    const cancel1Algorithm = (reason) => {
      canceled1 = true; reason1 = reason;
      if (canceled2) resolvePromise(cancelPromise, ReadableStreamCancel(stream, [reason1, reason2]));
      return cancelPromise;
    };
    const cancel2Algorithm = (reason) => {
      canceled2 = true; reason2 = reason;
      if (canceled1) resolvePromise(cancelPromise, ReadableStreamCancel(stream, [reason1, reason2]));
      return cancelPromise;
    };
    const startAlgorithm = () => undefined;
    branch1 = CreateReadableStream(startAlgorithm, pullAlgorithm, cancel1Algorithm);
    branch2 = CreateReadableStream(startAlgorithm, pullAlgorithm, cancel2Algorithm);
    upon(reader.closedPromise, undefined, (r) => {
      ReadableStreamDefaultControllerError(branch1.controller, r);
      ReadableStreamDefaultControllerError(branch2.controller, r);
      if (!canceled1 || !canceled2) resolvePromise(cancelPromise, undefined);
    });
    return [branch1, branch2];
  }
  // HTML StructuredClone for tee(cloneForBranch2) (fetch's Response.clone()).
  function StructuredClone(v) {
    if (typeof g.structuredClone === 'function') return g.structuredClone(v);
    if (ArrayBuffer.isView(v)) return new v.constructor(v.buffer.slice(v.byteOffset, v.byteOffset + v.byteLength));
    return v;
  }

  // ---------------------------------------------------------------------------------------
  // Readers: https://streams.spec.whatwg.org/#generic-reader-mixin

  // https://streams.spec.whatwg.org/#readable-stream-reader-generic-initialize
  function ReadableStreamReaderGenericInitialize(reader, stream) {
    reader.stream = stream;
    stream.reader = reader;
    if (stream.state === 'readable') reader.closedPromise = newPromise();
    else if (stream.state === 'closed') { reader.closedPromise = newPromise(); resolvePromise(reader.closedPromise, undefined); }
    else { reader.closedPromise = rejectedWith(stream.storedError); markHandled(reader.closedPromise); }
  }
  const ReadableStreamReaderGenericCancel = (reader, reason) => ReadableStreamCancel(reader.stream, reason);
  // https://streams.spec.whatwg.org/#readable-stream-reader-generic-release
  function ReadableStreamReaderGenericRelease(reader) {
    const stream = reader.stream;
    const e = new TypeError('Reader was released');
    if (stream.state === 'readable') rejectPromise(reader.closedPromise, e);
    else reader.closedPromise = rejectedWith(e);
    markHandled(reader.closedPromise);
    stream.controller.releaseSteps();
    stream.reader = undefined;
    reader.stream = undefined;
  }
  // Shared members of ReadableStreamDefaultReader and ReadableStreamBYOBReader.
  function readerClosed(o, kind) {
    try { return brand(o, kind).closedPromise; } catch (e) { return rejectedWith(e); }
  }
  function readerCancel(o, kind, reason) {
    const r = brand(o, kind);
    if (r.stream === undefined) return rejectedWith(new TypeError('The reader has no stream'));
    return ReadableStreamReaderGenericCancel(r, reason);
  }

  // https://streams.spec.whatwg.org/#default-reader-class
  class ReadableStreamDefaultReader {
    constructor(stream) {
      const s = brand(stream, 'RS', 'ReadableStream');
      SetUpReadableStreamDefaultReader(attach(this, { kind: 'DR' }), s);
    }
    get closed() { return readerClosed(this, 'DR'); }
    cancel(reason = undefined) { return readerCancel(this, 'DR', reason); }
    read() {
      const r = brand(this, 'DR', 'ReadableStreamDefaultReader');
      if (r.stream === undefined) return rejectedWith(new TypeError('The reader has no stream'));
      const promise = newPromise();
      ReadableStreamDefaultReaderRead(r, {
        chunk: (chunk) => resolvePromise(promise, iterResult(chunk, false)),
        close: () => resolvePromise(promise, iterResult(undefined, true)),
        error: (e) => rejectPromise(promise, e),
      });
      return promise;
    }
    releaseLock() {
      const r = brand(this, 'DR', 'ReadableStreamDefaultReader');
      if (r.stream === undefined) return;
      ReadableStreamDefaultReaderRelease(r);
    }
  }
  for (const k of ['cancel', 'read']) promiseOp(ReadableStreamDefaultReader.prototype, k, 0);
  function AcquireReadableStreamDefaultReader(stream) {
    const reader = attach(Object.create(ReadableStreamDefaultReader.prototype), { kind: 'DR' });
    SetUpReadableStreamDefaultReader(reader, stream);
    return reader;
  }
  function SetUpReadableStreamDefaultReader(reader, stream) {
    if (IsReadableStreamLocked(stream)) throw new TypeError('ReadableStream is locked');
    ReadableStreamReaderGenericInitialize(reader, stream);
    reader.readRequests = [];
  }
  // https://streams.spec.whatwg.org/#readable-stream-default-reader-read
  function ReadableStreamDefaultReaderRead(reader, readRequest) {
    const stream = reader.stream;
    stream.disturbed = true;
    if (stream.state === 'closed') readRequest.close();
    else if (stream.state === 'errored') readRequest.error(stream.storedError);
    else stream.controller.pullSteps(readRequest);
  }
  function ReadableStreamDefaultReaderRelease(reader) {
    ReadableStreamReaderGenericRelease(reader);
    ReadableStreamDefaultReaderErrorReadRequests(reader, new TypeError('Reader was released'));
  }
  function ReadableStreamDefaultReaderErrorReadRequests(reader, e) {
    const list = reader.readRequests;
    reader.readRequests = [];
    for (const r of list) r.error(e);
  }

  // ---------------------------------------------------------------------------------------
  // https://streams.spec.whatwg.org/#rs-default-controller-class

  class ReadableStreamDefaultController {
    constructor() { throw illegal(); }
    get desiredSize() { return ReadableStreamDefaultControllerGetDesiredSize(brand(this, 'RSDC', 'ReadableStreamDefaultController')); }
    close() {
      const c = brand(this, 'RSDC', 'ReadableStreamDefaultController');
      if (!ReadableStreamDefaultControllerCanCloseOrEnqueue(c)) throw new TypeError('The stream is not in a state that permits close');
      ReadableStreamDefaultControllerClose(c);
    }
    enqueue(chunk = undefined) {
      const c = brand(this, 'RSDC', 'ReadableStreamDefaultController');
      if (!ReadableStreamDefaultControllerCanCloseOrEnqueue(c)) throw new TypeError('The stream is not in a state that permits enqueue');
      ReadableStreamDefaultControllerEnqueue(c, chunk);
    }
    error(e = undefined) { ReadableStreamDefaultControllerError(brand(this, 'RSDC', 'ReadableStreamDefaultController'), e); }
  }
  // https://streams.spec.whatwg.org/#set-up-readable-stream-default-controller
  function SetUpReadableStreamDefaultController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, highWaterMark, sizeAlgorithm) {
    controller.stream = stream;
    ResetQueue(controller);
    controller.started = controller.closeRequested = controller.pullAgain = controller.pulling = false;
    controller.strategySizeAlgorithm = sizeAlgorithm;
    controller.strategyHWM = highWaterMark;
    controller.pullAlgorithm = pullAlgorithm;
    controller.cancelAlgorithm = cancelAlgorithm;
    // [[CancelSteps]], [[PullSteps]], [[ReleaseSteps]]
    controller.cancelSteps = (reason) => {
      ResetQueue(controller);
      const result = controller.cancelAlgorithm(reason);
      ReadableStreamDefaultControllerClearAlgorithms(controller);
      return result;
    };
    controller.pullSteps = (readRequest) => {
      const s = controller.stream;
      if (controller.queue.length > 0) {
        const chunk = DequeueValue(controller);
        if (controller.closeRequested && controller.queue.length === 0) {
          ReadableStreamDefaultControllerClearAlgorithms(controller);
          ReadableStreamClose(s);
        } else ReadableStreamDefaultControllerCallPullIfNeeded(controller);
        readRequest.chunk(chunk);
      } else {
        ReadableStreamAddReadRequest(s, readRequest);
        ReadableStreamDefaultControllerCallPullIfNeeded(controller);
      }
    };
    controller.releaseSteps = noop;
    stream.controller = controller;
    const startResult = startAlgorithm();
    upon(resolvedWith(startResult), () => {
      controller.started = true;
      ReadableStreamDefaultControllerCallPullIfNeeded(controller);
    }, (r) => ReadableStreamDefaultControllerError(controller, r));
  }
  // https://streams.spec.whatwg.org/#set-up-readable-stream-default-controller-from-underlying-source
  function SetUpReadableStreamDefaultControllerFromUnderlyingSource(stream, underlyingSource, d, highWaterMark, sizeAlgorithm) {
    const controller = newController(ReadableStreamDefaultController, { kind: 'RSDC' });
    const algos = sourceAlgorithms(underlyingSource, d, controller);
    SetUpReadableStreamDefaultController(stream, controller, algos.start, algos.pull, algos.cancel, highWaterMark, sizeAlgorithm);
  }
  // Steps 2-7 shared with the byte controller: start/pull/cancel from the source dictionary.
  function sourceAlgorithms(source, d, controller) {
    return {
      start: d.start ? () => apply(d.start, source, [controller.pub]) : () => undefined,
      pull: d.pull ? () => invokeP(d.pull, source, [controller.pub]) : () => resolvedWith(undefined),
      cancel: d.cancel ? (reason) => invokeP(d.cancel, source, [reason]) : () => resolvedWith(undefined),
    };
  }
  // https://streams.spec.whatwg.org/#readable-stream-default-controller-call-pull-if-needed
  function ReadableStreamDefaultControllerCallPullIfNeeded(controller) {
    if (!ReadableStreamDefaultControllerShouldCallPull(controller)) return;
    if (controller.pulling) { controller.pullAgain = true; return; }
    controller.pulling = true;
    upon(controller.pullAlgorithm(), () => {
      controller.pulling = false;
      if (controller.pullAgain) { controller.pullAgain = false; ReadableStreamDefaultControllerCallPullIfNeeded(controller); }
    }, (e) => ReadableStreamDefaultControllerError(controller, e));
  }
  function ReadableStreamDefaultControllerShouldCallPull(controller) {
    const stream = controller.stream;
    if (!ReadableStreamDefaultControllerCanCloseOrEnqueue(controller)) return false;
    if (!controller.started) return false;
    if (IsReadableStreamLocked(stream) && ReadableStreamGetNumReadRequests(stream) > 0) return true;
    return ReadableStreamDefaultControllerGetDesiredSize(controller) > 0;
  }
  function ReadableStreamDefaultControllerClearAlgorithms(controller) {
    controller.pullAlgorithm = controller.cancelAlgorithm = controller.strategySizeAlgorithm = undefined;
  }
  // https://streams.spec.whatwg.org/#readable-stream-default-controller-close
  function ReadableStreamDefaultControllerClose(controller) {
    if (!ReadableStreamDefaultControllerCanCloseOrEnqueue(controller)) return;
    controller.closeRequested = true;
    if (controller.queue.length === 0) {
      ReadableStreamDefaultControllerClearAlgorithms(controller);
      ReadableStreamClose(controller.stream);
    }
  }
  // https://streams.spec.whatwg.org/#readable-stream-default-controller-enqueue
  function ReadableStreamDefaultControllerEnqueue(controller, chunk) {
    if (!ReadableStreamDefaultControllerCanCloseOrEnqueue(controller)) return;
    const stream = controller.stream;
    if (IsReadableStreamLocked(stream) && ReadableStreamGetNumReadRequests(stream) > 0) {
      ReadableStreamFulfillReadRequest(stream, chunk, false);
    } else {
      let chunkSize;
      try { chunkSize = controller.strategySizeAlgorithm(chunk); } catch (e) { ReadableStreamDefaultControllerError(controller, e); throw e; }
      try { EnqueueValueWithSize(controller, chunk, chunkSize); } catch (e) { ReadableStreamDefaultControllerError(controller, e); throw e; }
    }
    ReadableStreamDefaultControllerCallPullIfNeeded(controller);
  }
  function ReadableStreamDefaultControllerError(controller, e) {
    const stream = controller.stream;
    if (stream.state !== 'readable') return;
    ResetQueue(controller);
    ReadableStreamDefaultControllerClearAlgorithms(controller);
    ReadableStreamError(stream, e);
  }
  function ReadableStreamDefaultControllerGetDesiredSize(controller) {
    const state = controller.stream.state;
    if (state === 'errored') return null;
    if (state === 'closed') return 0;
    return controller.strategyHWM - controller.queueTotalSize;
  }
  const ReadableStreamDefaultControllerHasBackpressure = (controller) => !ReadableStreamDefaultControllerShouldCallPull(controller);
  const ReadableStreamDefaultControllerCanCloseOrEnqueue = (controller) => !controller.closeRequested && controller.stream.state === 'readable';

  // Fetch "read all bytes" (https://streams.spec.whatwg.org/#readablestreamdefaultreader-read-all-bytes):
  // read requests, not promises of {value, done}, so a patched Object.prototype.then cannot
  // inject chunks (fetch/api/response/response-stream-with-broken-then).
  function readAllBytes(reader, successSteps, failureSteps) {
    const bytes = [];
    let total = 0;
    const step = () => ReadableStreamDefaultReaderRead(reader, {
      chunk: (chunk) => {
        if (!(chunk instanceof Uint8Array)) { failureSteps(new TypeError('Received non-Uint8Array chunk')); return; }
        bytes.push(chunk); total += chunk.byteLength;
        microtask(step);
      },
      close: () => {
        const out = new Uint8Array(total);
        let o = 0;
        for (const c of bytes) { out.set(c, o); o += c.byteLength; }
        successSteps(out);
      },
      error: failureSteps,
    });
    step();
  }

  for (const [C, name] of [[ByteLengthQueuingStrategy, 'ByteLengthQueuingStrategy'], [CountQueuingStrategy, 'CountQueuingStrategy'],
    [ReadableStream, 'ReadableStream'], [ReadableStreamDefaultReader, 'ReadableStreamDefaultReader'], [ReadableStreamDefaultController, 'ReadableStreamDefaultController']]) expose(C, name);
  Object.defineProperty(ReadableStream.prototype, Symbol.asyncIterator, { value: ReadableStream.prototype.values, writable: true, configurable: true });

  Object.assign(I, {
    newPromise, resolvePromise, rejectPromise, isPending, resolvedWith, rejectedWith, then, upon, markHandled, microtask, waitForAll, noop,
    isObject, dict, member, callback, enforceRange, invokeP, attach, brand, is, slots, promiseOp, expose, illegal, DOMEx, apply,
    DequeueValue, EnqueueValueWithSize, PeekQueueValue, ResetQueue, toStrategy, ExtractHighWaterMark, ExtractSizeAlgorithm,
    ReadableStream, InitializeReadableStream, CreateReadableStream, IsReadableStreamLocked, ReadableStreamCancel, ReadableStreamClose, ReadableStreamError,
    ReadableStreamAddReadRequest, ReadableStreamFulfillReadRequest, ReadableStreamGetNumReadRequests, ReadableStreamHasDefaultReader, ReadableStreamTee,
    ReadableStreamReaderGenericInitialize, ReadableStreamReaderGenericCancel, ReadableStreamReaderGenericRelease, readerClosed, readerCancel,
    AcquireReadableStreamDefaultReader, ReadableStreamDefaultReaderRead, ReadableStreamDefaultReaderRelease, newController, sourceAlgorithms,
    ReadableStreamDefaultControllerClose, ReadableStreamDefaultControllerEnqueue, ReadableStreamDefaultControllerError,
    ReadableStreamDefaultControllerGetDesiredSize, ReadableStreamDefaultControllerHasBackpressure, ReadableStreamDefaultControllerCanCloseOrEnqueue,
    readAllBytes,
  });
})();
