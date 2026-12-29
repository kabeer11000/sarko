// WHATWG Streams, part 3 of 4: WritableStream, its default writer and controller
// (https://streams.spec.whatwg.org/#ws-class) and ReadableStreamPipeTo. Uses the helpers of
// webstd/streams.js through the hidden __sarko_streams; see that file's header.
(function () {
  'use strict';
  const g = globalThis;
  const I = g.__sarko_streams;
  const { newPromise, resolvePromise, rejectPromise, isPending, resolvedWith, rejectedWith, then, upon, markHandled, microtask, waitForAll,
    isObject, member, callback, invokeP, attach, brand, promiseOp, expose, illegal, DOMEx, apply,
    DequeueValue, EnqueueValueWithSize, PeekQueueValue, ResetQueue, toStrategy, ExtractHighWaterMark, ExtractSizeAlgorithm,
    ReadableStreamCancel, AcquireReadableStreamDefaultReader, ReadableStreamDefaultReaderRead, ReadableStreamDefaultReaderRelease } = I;
  const CLOSE_SENTINEL = {};

  class WritableStream {
    constructor(underlyingSink = undefined, strategy = undefined) {
      if (underlyingSink !== undefined && !isObject(underlyingSink)) throw new TypeError('WritableStream: underlyingSink is not an object');
      strategy = toStrategy(strategy);
      // 1-2. underlyingSinkDict: abort, close, start, type, write.
      const sink = underlyingSink === undefined ? null : underlyingSink;
      const d = { __proto__: null };
      d.abort = callback(member(sink, 'abort'), 'abort');
      d.close = callback(member(sink, 'close'), 'close');
      d.start = callback(member(sink, 'start'), 'start');
      const type = member(sink, 'type');
      d.write = callback(member(sink, 'write'), 'write');
      // 3. If underlyingSinkDict["type"] exists, throw a RangeError exception.
      if (type !== undefined) throw new RangeError('WritableStream: invalid type');
      const stream = InitializeWritableStream(this);
      const sizeAlgorithm = ExtractSizeAlgorithm(strategy);
      const hwm = ExtractHighWaterMark(strategy, 1);
      SetUpWritableStreamDefaultControllerFromUnderlyingSink(stream, sink, d, hwm, sizeAlgorithm);
    }
    get locked() { return IsWritableStreamLocked(brand(this, 'WS', 'WritableStream')); }
    abort(reason = undefined) {
      const s = brand(this, 'WS', 'WritableStream');
      if (IsWritableStreamLocked(s)) return rejectedWith(new TypeError('Cannot abort a locked stream'));
      return WritableStreamAbort(s, reason);
    }
    close() {
      const s = brand(this, 'WS', 'WritableStream');
      if (IsWritableStreamLocked(s)) return rejectedWith(new TypeError('Cannot close a locked stream'));
      if (WritableStreamCloseQueuedOrInFlight(s)) return rejectedWith(new TypeError('The stream is already closing'));
      return WritableStreamClose(s);
    }
    getWriter() { return AcquireWritableStreamDefaultWriter(brand(this, 'WS', 'WritableStream')).pub; }
  }
  promiseOp(WritableStream.prototype, 'abort', 0);
  promiseOp(WritableStream.prototype, 'close', 0);

  // https://streams.spec.whatwg.org/#ws-abstract-ops
  function AcquireWritableStreamDefaultWriter(stream) {
    const writer = attach(Object.create(WritableStreamDefaultWriter.prototype), { kind: 'WSDW' });
    SetUpWritableStreamDefaultWriter(writer, stream);
    return writer;
  }
  // https://streams.spec.whatwg.org/#create-writable-stream
  function CreateWritableStream(startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, highWaterMark = 1, sizeAlgorithm = () => 1) {
    const stream = InitializeWritableStream(Object.create(WritableStream.prototype));
    const controller = attach(Object.create(WritableStreamDefaultController.prototype), { kind: 'WSDC' });
    SetUpWritableStreamDefaultController(stream, controller, startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, highWaterMark, sizeAlgorithm);
    return stream;
  }
  function InitializeWritableStream(pub) {
    return attach(pub, {
      kind: 'WS', state: 'writable', storedError: undefined, writer: undefined, controller: undefined, inFlightWriteRequest: undefined,
      closeRequest: undefined, inFlightCloseRequest: undefined, pendingAbortRequest: undefined, writeRequests: [], backpressure: false,
    });
  }
  const IsWritableStreamLocked = (stream) => stream.writer !== undefined;
  // https://streams.spec.whatwg.org/#writable-stream-abort
  function WritableStreamAbort(stream, reason) {
    if (stream.state === 'closed' || stream.state === 'errored') return resolvedWith(undefined);
    // 2. Signal abort on stream.[[controller]].[[abortController]] with reason.
    stream.controller.abortController.abort(reason);
    // 3. Let state be stream.[[state]] (abort listeners may have changed it).
    const state = stream.state;
    if (state === 'closed' || state === 'errored') return resolvedWith(undefined);
    if (stream.pendingAbortRequest !== undefined) return stream.pendingAbortRequest.promise;
    let wasAlreadyErroring = false;
    if (state === 'erroring') { wasAlreadyErroring = true; reason = undefined; }
    const promise = newPromise();
    stream.pendingAbortRequest = { promise, reason, wasAlreadyErroring };
    if (!wasAlreadyErroring) WritableStreamStartErroring(stream, reason);
    return promise;
  }
  // https://streams.spec.whatwg.org/#writable-stream-close
  function WritableStreamClose(stream) {
    const state = stream.state;
    if (state === 'closed' || state === 'errored') return rejectedWith(new TypeError('The stream is closed or errored'));
    const promise = newPromise();
    stream.closeRequest = promise;
    const writer = stream.writer;
    if (writer !== undefined && stream.backpressure && state === 'writable') resolvePromise(writer.readyPromise, undefined);
    WritableStreamDefaultControllerClose(stream.controller);
    return promise;
  }
  function WritableStreamAddWriteRequest(stream) {
    const promise = newPromise();
    stream.writeRequests.push(promise);
    return promise;
  }
  function WritableStreamDealWithRejection(stream, error) {
    if (stream.state === 'writable') { WritableStreamStartErroring(stream, error); return; }
    WritableStreamFinishErroring(stream);
  }
  // https://streams.spec.whatwg.org/#writable-stream-finish-erroring
  function WritableStreamFinishErroring(stream) {
    stream.state = 'errored';
    stream.controller.errorSteps();
    const storedError = stream.storedError;
    for (const writeRequest of stream.writeRequests) rejectPromise(writeRequest, storedError);
    stream.writeRequests = [];
    if (stream.pendingAbortRequest === undefined) { WritableStreamRejectCloseAndClosedPromiseIfNeeded(stream); return; }
    const abortRequest = stream.pendingAbortRequest;
    stream.pendingAbortRequest = undefined;
    if (abortRequest.wasAlreadyErroring) {
      rejectPromise(abortRequest.promise, storedError);
      WritableStreamRejectCloseAndClosedPromiseIfNeeded(stream);
      return;
    }
    const promise = stream.controller.abortSteps(abortRequest.reason);
    upon(promise, () => {
      resolvePromise(abortRequest.promise, undefined);
      WritableStreamRejectCloseAndClosedPromiseIfNeeded(stream);
    }, (reason) => {
      rejectPromise(abortRequest.promise, reason);
      WritableStreamRejectCloseAndClosedPromiseIfNeeded(stream);
    });
  }
  function WritableStreamFinishInFlightClose(stream) {
    resolvePromise(stream.inFlightCloseRequest, undefined);
    stream.inFlightCloseRequest = undefined;
    if (stream.state === 'erroring') {
      stream.storedError = undefined;
      if (stream.pendingAbortRequest !== undefined) {
        resolvePromise(stream.pendingAbortRequest.promise, undefined);
        stream.pendingAbortRequest = undefined;
      }
    }
    stream.state = 'closed';
    const writer = stream.writer;
    if (writer !== undefined) resolvePromise(writer.closedPromise, undefined);
  }
  function WritableStreamFinishInFlightCloseWithError(stream, error) {
    rejectPromise(stream.inFlightCloseRequest, error);
    stream.inFlightCloseRequest = undefined;
    if (stream.pendingAbortRequest !== undefined) {
      rejectPromise(stream.pendingAbortRequest.promise, error);
      stream.pendingAbortRequest = undefined;
    }
    WritableStreamDealWithRejection(stream, error);
  }
  function WritableStreamFinishInFlightWrite(stream) {
    resolvePromise(stream.inFlightWriteRequest, undefined);
    stream.inFlightWriteRequest = undefined;
  }
  function WritableStreamFinishInFlightWriteWithError(stream, error) {
    rejectPromise(stream.inFlightWriteRequest, error);
    stream.inFlightWriteRequest = undefined;
    WritableStreamDealWithRejection(stream, error);
  }
  const WritableStreamCloseQueuedOrInFlight = (stream) => stream.closeRequest !== undefined || stream.inFlightCloseRequest !== undefined;
  const WritableStreamHasOperationMarkedInFlight = (stream) => stream.inFlightWriteRequest !== undefined || stream.inFlightCloseRequest !== undefined;
  function WritableStreamMarkCloseRequestInFlight(stream) { stream.inFlightCloseRequest = stream.closeRequest; stream.closeRequest = undefined; }
  function WritableStreamMarkFirstWriteRequestInFlight(stream) { stream.inFlightWriteRequest = stream.writeRequests.shift(); }
  function WritableStreamRejectCloseAndClosedPromiseIfNeeded(stream) {
    if (stream.closeRequest !== undefined) {
      rejectPromise(stream.closeRequest, stream.storedError);
      stream.closeRequest = undefined;
    }
    const writer = stream.writer;
    if (writer !== undefined) {
      rejectPromise(writer.closedPromise, stream.storedError);
      markHandled(writer.closedPromise);
    }
  }
  // https://streams.spec.whatwg.org/#writable-stream-start-erroring
  function WritableStreamStartErroring(stream, reason) {
    const controller = stream.controller;
    stream.state = 'erroring';
    stream.storedError = reason;
    const writer = stream.writer;
    if (writer !== undefined) WritableStreamDefaultWriterEnsureReadyPromiseRejected(writer, reason);
    if (!WritableStreamHasOperationMarkedInFlight(stream) && controller.started) WritableStreamFinishErroring(stream);
  }
  function WritableStreamUpdateBackpressure(stream, backpressure) {
    const writer = stream.writer;
    if (writer !== undefined && backpressure !== stream.backpressure) {
      if (backpressure) writer.readyPromise = newPromise();
      else resolvePromise(writer.readyPromise, undefined);
    }
    stream.backpressure = backpressure;
  }

  // ---------------------------------------------------------------------------------------
  // https://streams.spec.whatwg.org/#default-writer-class

  class WritableStreamDefaultWriter {
    constructor(stream) {
      const s = brand(stream, 'WS', 'WritableStream');
      SetUpWritableStreamDefaultWriter(attach(this, { kind: 'WSDW' }), s);
    }
    get closed() { try { return brand(this, 'WSDW', 'WritableStreamDefaultWriter').closedPromise; } catch (e) { return rejectedWith(e); } }
    get ready() { try { return brand(this, 'WSDW', 'WritableStreamDefaultWriter').readyPromise; } catch (e) { return rejectedWith(e); } }
    get desiredSize() {
      const w = brand(this, 'WSDW', 'WritableStreamDefaultWriter');
      if (w.stream === undefined) throw new TypeError('The writer has no stream');
      return WritableStreamDefaultWriterGetDesiredSize(w);
    }
    abort(reason = undefined) {
      const w = brand(this, 'WSDW', 'WritableStreamDefaultWriter');
      if (w.stream === undefined) return rejectedWith(new TypeError('The writer has no stream'));
      return WritableStreamAbort(w.stream, reason);
    }
    close() {
      const w = brand(this, 'WSDW', 'WritableStreamDefaultWriter');
      const stream = w.stream;
      if (stream === undefined) return rejectedWith(new TypeError('The writer has no stream'));
      if (WritableStreamCloseQueuedOrInFlight(stream)) return rejectedWith(new TypeError('The stream is already closing'));
      return WritableStreamClose(stream);
    }
    releaseLock() {
      const w = brand(this, 'WSDW', 'WritableStreamDefaultWriter');
      if (w.stream === undefined) return;
      WritableStreamDefaultWriterRelease(w);
    }
    write(chunk = undefined) {
      const w = brand(this, 'WSDW', 'WritableStreamDefaultWriter');
      if (w.stream === undefined) return rejectedWith(new TypeError('The writer has no stream'));
      return WritableStreamDefaultWriterWrite(w, chunk);
    }
  }
  for (const k of ['abort', 'close', 'write']) promiseOp(WritableStreamDefaultWriter.prototype, k, 0);
  // https://streams.spec.whatwg.org/#set-up-writable-stream-default-writer
  function SetUpWritableStreamDefaultWriter(writer, stream) {
    if (IsWritableStreamLocked(stream)) throw new TypeError('WritableStream is locked');
    writer.stream = stream;
    stream.writer = writer;
    const state = stream.state;
    if (state === 'writable') {
      writer.readyPromise = newPromise();
      if (WritableStreamCloseQueuedOrInFlight(stream) || !stream.backpressure) resolvePromise(writer.readyPromise, undefined);
      writer.closedPromise = newPromise();
    } else if (state === 'erroring') {
      writer.readyPromise = rejectedWith(stream.storedError);
      markHandled(writer.readyPromise);
      writer.closedPromise = newPromise();
    } else if (state === 'closed') {
      writer.readyPromise = newPromise(); resolvePromise(writer.readyPromise, undefined);
      writer.closedPromise = newPromise(); resolvePromise(writer.closedPromise, undefined);
    } else {
      writer.readyPromise = rejectedWith(stream.storedError);
      markHandled(writer.readyPromise);
      writer.closedPromise = rejectedWith(stream.storedError);
      markHandled(writer.closedPromise);
    }
  }
  // https://streams.spec.whatwg.org/#writable-stream-default-writer-close-with-error-propagation
  function WritableStreamDefaultWriterCloseWithErrorPropagation(writer) {
    const stream = writer.stream;
    const state = stream.state;
    if (WritableStreamCloseQueuedOrInFlight(stream) || state === 'closed') return resolvedWith(undefined);
    if (state === 'errored') return rejectedWith(stream.storedError);
    return WritableStreamClose(stream);
  }
  function WritableStreamDefaultWriterEnsureClosedPromiseRejected(writer, error) {
    if (isPending(writer.closedPromise)) rejectPromise(writer.closedPromise, error);
    else writer.closedPromise = rejectedWith(error);
    markHandled(writer.closedPromise);
  }
  function WritableStreamDefaultWriterEnsureReadyPromiseRejected(writer, error) {
    if (isPending(writer.readyPromise)) rejectPromise(writer.readyPromise, error);
    else writer.readyPromise = rejectedWith(error);
    markHandled(writer.readyPromise);
  }
  function WritableStreamDefaultWriterGetDesiredSize(writer) {
    const stream = writer.stream;
    const state = stream.state;
    if (state === 'errored' || state === 'erroring') return null;
    if (state === 'closed') return 0;
    return WritableStreamDefaultControllerGetDesiredSize(stream.controller);
  }
  // https://streams.spec.whatwg.org/#writable-stream-default-writer-release
  function WritableStreamDefaultWriterRelease(writer) {
    const stream = writer.stream;
    const releasedError = new TypeError('Writer was released');
    WritableStreamDefaultWriterEnsureReadyPromiseRejected(writer, releasedError);
    WritableStreamDefaultWriterEnsureClosedPromiseRejected(writer, releasedError);
    stream.writer = undefined;
    writer.stream = undefined;
  }
  // https://streams.spec.whatwg.org/#writable-stream-default-writer-write
  function WritableStreamDefaultWriterWrite(writer, chunk) {
    const stream = writer.stream;
    const controller = stream.controller;
    const chunkSize = WritableStreamDefaultControllerGetChunkSize(controller, chunk);
    // 4. If stream is not equal to writer.[[stream]] (the size algorithm released the lock).
    if (stream !== writer.stream) return rejectedWith(new TypeError('Writer was released'));
    const state = stream.state;
    if (state === 'errored') return rejectedWith(stream.storedError);
    if (WritableStreamCloseQueuedOrInFlight(stream) || state === 'closed') return rejectedWith(new TypeError('The stream is closing or closed'));
    if (state === 'erroring') return rejectedWith(stream.storedError);
    const promise = WritableStreamAddWriteRequest(stream);
    WritableStreamDefaultControllerWrite(controller, chunk, chunkSize);
    return promise;
  }

  // ---------------------------------------------------------------------------------------
  // https://streams.spec.whatwg.org/#ws-default-controller-class

  class WritableStreamDefaultController {
    constructor() { throw illegal(); }
    get signal() { return brand(this, 'WSDC', 'WritableStreamDefaultController').abortController.signal; }
    error(e = undefined) {
      const c = brand(this, 'WSDC', 'WritableStreamDefaultController');
      if (c.stream.state !== 'writable') return;
      WritableStreamDefaultControllerError(c, e);
    }
  }
  // Workers have no AbortController yet: a signal that only records the abort.
  // ponytail: no 'abort' event outside documents; workers get AbortController from events.js later.
  function newAbortController() {
    if (typeof g.AbortController === 'function') return new g.AbortController();
    const signal = { aborted: false, reason: undefined };
    return { signal, abort(reason) { if (!signal.aborted) { signal.aborted = true; signal.reason = reason === undefined ? DOMEx('signal is aborted without reason', 'AbortError') : reason; } } };
  }
  // https://streams.spec.whatwg.org/#set-up-writable-stream-default-controller
  function SetUpWritableStreamDefaultController(stream, controller, startAlgorithm, writeAlgorithm, closeAlgorithm, abortAlgorithm, highWaterMark, sizeAlgorithm) {
    controller.stream = stream;
    stream.controller = controller;
    ResetQueue(controller);
    controller.abortController = newAbortController();
    controller.started = false;
    controller.strategySizeAlgorithm = sizeAlgorithm;
    controller.strategyHWM = highWaterMark;
    controller.writeAlgorithm = writeAlgorithm;
    controller.closeAlgorithm = closeAlgorithm;
    controller.abortAlgorithm = abortAlgorithm;
    // [[AbortSteps]], [[ErrorSteps]]
    controller.abortSteps = (reason) => {
      const result = controller.abortAlgorithm(reason);
      WritableStreamDefaultControllerClearAlgorithms(controller);
      return result;
    };
    controller.errorSteps = () => ResetQueue(controller);
    WritableStreamUpdateBackpressure(stream, WritableStreamDefaultControllerGetBackpressure(controller));
    const startResult = startAlgorithm();
    upon(resolvedWith(startResult), () => {
      controller.started = true;
      WritableStreamDefaultControllerAdvanceQueueIfNeeded(controller);
    }, (r) => {
      controller.started = true;
      WritableStreamDealWithRejection(stream, r);
    });
  }
  function SetUpWritableStreamDefaultControllerFromUnderlyingSink(stream, sink, d, highWaterMark, sizeAlgorithm) {
    const controller = attach(Object.create(WritableStreamDefaultController.prototype), { kind: 'WSDC' });
    const start = d.start ? () => apply(d.start, sink, [controller.pub]) : () => undefined;
    const write = d.write ? (chunk) => invokeP(d.write, sink, [chunk, controller.pub]) : () => resolvedWith(undefined);
    const close = d.close ? () => invokeP(d.close, sink, []) : () => resolvedWith(undefined);
    const abort = d.abort ? (reason) => invokeP(d.abort, sink, [reason]) : () => resolvedWith(undefined);
    SetUpWritableStreamDefaultController(stream, controller, start, write, close, abort, highWaterMark, sizeAlgorithm);
  }
  // https://streams.spec.whatwg.org/#writable-stream-default-controller-advance-queue-if-needed
  function WritableStreamDefaultControllerAdvanceQueueIfNeeded(controller) {
    const stream = controller.stream;
    if (!controller.started) return;
    if (stream.inFlightWriteRequest !== undefined) return;
    if (stream.state === 'erroring') { WritableStreamFinishErroring(stream); return; }
    if (controller.queue.length === 0) return;
    const value = PeekQueueValue(controller);
    if (value === CLOSE_SENTINEL) WritableStreamDefaultControllerProcessClose(controller);
    else WritableStreamDefaultControllerProcessWrite(controller, value);
  }
  function WritableStreamDefaultControllerClearAlgorithms(controller) {
    controller.writeAlgorithm = controller.closeAlgorithm = controller.abortAlgorithm = controller.strategySizeAlgorithm = undefined;
  }
  function WritableStreamDefaultControllerClose(controller) {
    EnqueueValueWithSize(controller, CLOSE_SENTINEL, 0);
    WritableStreamDefaultControllerAdvanceQueueIfNeeded(controller);
  }
  function WritableStreamDefaultControllerError(controller, error) {
    WritableStreamDefaultControllerClearAlgorithms(controller);
    WritableStreamStartErroring(controller.stream, error);
  }
  function WritableStreamDefaultControllerErrorIfNeeded(controller, error) {
    if (controller.stream.state === 'writable') WritableStreamDefaultControllerError(controller, error);
  }
  const WritableStreamDefaultControllerGetBackpressure = (controller) => WritableStreamDefaultControllerGetDesiredSize(controller) <= 0;
  function WritableStreamDefaultControllerGetChunkSize(controller, chunk) {
    if (controller.strategySizeAlgorithm === undefined) return 1;
    try { return controller.strategySizeAlgorithm(chunk); } catch (e) {
      WritableStreamDefaultControllerErrorIfNeeded(controller, e);
      return 1;
    }
  }
  const WritableStreamDefaultControllerGetDesiredSize = (controller) => controller.strategyHWM - controller.queueTotalSize;
  function WritableStreamDefaultControllerProcessClose(controller) {
    const stream = controller.stream;
    WritableStreamMarkCloseRequestInFlight(stream);
    DequeueValue(controller);
    const sinkClosePromise = controller.closeAlgorithm();
    WritableStreamDefaultControllerClearAlgorithms(controller);
    upon(sinkClosePromise, () => WritableStreamFinishInFlightClose(stream), (reason) => WritableStreamFinishInFlightCloseWithError(stream, reason));
  }
  function WritableStreamDefaultControllerProcessWrite(controller, chunk) {
    const stream = controller.stream;
    WritableStreamMarkFirstWriteRequestInFlight(stream);
    const sinkWritePromise = controller.writeAlgorithm(chunk);
    upon(sinkWritePromise, () => {
      WritableStreamFinishInFlightWrite(stream);
      const state = stream.state;
      DequeueValue(controller);
      if (!WritableStreamCloseQueuedOrInFlight(stream) && state === 'writable') {
        WritableStreamUpdateBackpressure(stream, WritableStreamDefaultControllerGetBackpressure(controller));
      }
      WritableStreamDefaultControllerAdvanceQueueIfNeeded(controller);
    }, (reason) => {
      if (stream.state === 'writable') WritableStreamDefaultControllerClearAlgorithms(controller);
      WritableStreamFinishInFlightWriteWithError(stream, reason);
    });
  }
  function WritableStreamDefaultControllerWrite(controller, chunk, chunkSize) {
    try { EnqueueValueWithSize(controller, chunk, chunkSize); } catch (e) {
      WritableStreamDefaultControllerErrorIfNeeded(controller, e);
      return;
    }
    const stream = controller.stream;
    if (!WritableStreamCloseQueuedOrInFlight(stream) && stream.state === 'writable') {
      WritableStreamUpdateBackpressure(stream, WritableStreamDefaultControllerGetBackpressure(controller));
    }
    WritableStreamDefaultControllerAdvanceQueueIfNeeded(controller);
  }

  // ---------------------------------------------------------------------------------------
  // https://streams.spec.whatwg.org/#readable-stream-pipe-to

  function ReadableStreamPipeTo(source, dest, preventClose, preventAbort, preventCancel, signal) {
    const reader = AcquireReadableStreamDefaultReader(source);
    const writer = AcquireWritableStreamDefaultWriter(dest);
    source.disturbed = true;
    let shuttingDown = false;
    // The last write's promise, so shutdown waits for writes in flight.
    let currentWrite = resolvedWith(undefined);
    const promise = newPromise();
    let abortAlgorithm;
    // 14. If signal is not undefined: abort steps.
    if (signal !== undefined) {
      abortAlgorithm = () => {
        const error = signal.reason;
        const actions = [];
        if (!preventAbort) actions.push(() => (dest.state === 'writable' ? WritableStreamAbort(dest, error) : resolvedWith(undefined)));
        if (!preventCancel) actions.push(() => (source.state === 'readable' ? ReadableStreamCancel(source, error) : resolvedWith(undefined)));
        shutdownWithAnAction(() => waitForAll(actions.map((a) => a())), true, error);
      };
      if (signal.aborted) { abortAlgorithm(); return promise; }
      signal.addEventListener('abort', abortAlgorithm);
    }
    // 15. In parallel (but not really): read chunks from reader and write them to writer.
    function pipeStep() {
      if (shuttingDown) return resolvedWith(true);
      return then(writer.readyPromise, () => {
        const read = newPromise();
        ReadableStreamDefaultReaderRead(reader, {
          // The write runs in a microtask, so enqueue() never runs the sink's write algorithm
          // synchronously (piping/general-addition); currentWrite covers the queued write.
          chunk: (chunk) => {
            const write = newPromise();
            currentWrite = write;
            microtask(() => {
              if (writer.stream === undefined) { resolvePromise(write, undefined); return; }
              upon(WritableStreamDefaultWriterWrite(writer, chunk), () => resolvePromise(write, undefined), () => resolvePromise(write, undefined));
            });
            resolvePromise(read, false);
          },
          close: () => resolvePromise(read, true),
          error: (e) => rejectPromise(read, e),
        });
        return read;
      });
    }
    function pipeLoop() {
      const loop = newPromise();
      const next = (done) => { if (done) resolvePromise(loop, undefined); else then(pipeStep(), next, (e) => rejectPromise(loop, e)); };
      next(false);
      return loop;
    }
    // Errors must be propagated forward.
    isOrBecomesErrored(source, reader.closedPromise, (storedError) => {
      if (!preventAbort) shutdownWithAnAction(() => WritableStreamAbort(dest, storedError), true, storedError);
      else shutdown(true, storedError);
    });
    // Errors must be propagated backward.
    isOrBecomesErrored(dest, writer.closedPromise, (storedError) => {
      if (!preventCancel) shutdownWithAnAction(() => ReadableStreamCancel(source, storedError), true, storedError);
      else shutdown(true, storedError);
    });
    // Closing must be propagated forward.
    isOrBecomesClosed(source, reader.closedPromise, () => {
      if (!preventClose) shutdownWithAnAction(() => WritableStreamDefaultWriterCloseWithErrorPropagation(writer));
      else shutdown();
    });
    // Closing must be propagated backward.
    if (WritableStreamCloseQueuedOrInFlight(dest) || dest.state === 'closed') {
      const destClosed = new TypeError('the destination writable stream closed before all data could be piped to it');
      if (!preventCancel) shutdownWithAnAction(() => ReadableStreamCancel(source, destClosed), true, destClosed);
      else shutdown(true, destClosed);
    }
    markHandled(pipeLoop());
    return promise;

    function waitForWritesToFinish() {
      const old = currentWrite;
      return then(currentWrite, () => (old !== currentWrite ? waitForWritesToFinish() : undefined));
    }
    function isOrBecomesErrored(stream, p, action) {
      if (stream.state === 'errored') action(stream.storedError);
      else upon(p, undefined, action);
    }
    function isOrBecomesClosed(stream, p, action) {
      if (stream.state === 'closed') action();
      else upon(p, action);
    }
    // https://streams.spec.whatwg.org/#rs-pipeTo-shutdown-with-action
    function shutdownWithAnAction(action, originalIsError, originalError) {
      if (shuttingDown) return;
      shuttingDown = true;
      const doTheRest = () => { upon(action(), () => finalize(originalIsError, originalError), (newError) => finalize(true, newError)); };
      if (dest.state === 'writable' && !WritableStreamCloseQueuedOrInFlight(dest)) upon(waitForWritesToFinish(), doTheRest);
      else doTheRest();
    }
    // https://streams.spec.whatwg.org/#rs-pipeTo-shutdown
    function shutdown(isError, error) {
      if (shuttingDown) return;
      shuttingDown = true;
      if (dest.state === 'writable' && !WritableStreamCloseQueuedOrInFlight(dest)) upon(waitForWritesToFinish(), () => finalize(isError, error));
      else finalize(isError, error);
    }
    function finalize(isError, error) {
      WritableStreamDefaultWriterRelease(writer);
      ReadableStreamDefaultReaderRelease(reader);
      if (signal !== undefined) signal.removeEventListener('abort', abortAlgorithm);
      if (isError) rejectPromise(promise, error); else resolvePromise(promise, undefined);
    }
  }

  expose(WritableStream, 'WritableStream');
  expose(WritableStreamDefaultWriter, 'WritableStreamDefaultWriter');
  expose(WritableStreamDefaultController, 'WritableStreamDefaultController');
  Object.assign(I, {
    WritableStream, CreateWritableStream, IsWritableStreamLocked, WritableStreamAbort, WritableStreamCloseQueuedOrInFlight,
    WritableStreamDefaultControllerErrorIfNeeded, ReadableStreamPipeTo,
  });
})();
