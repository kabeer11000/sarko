// WHATWG Streams, part 2 of 4: readable byte streams (https://streams.spec.whatwg.org/#rbs-controller-class),
// ReadableStreamBYOBReader, ReadableStreamBYOBRequest and the byte-stream tee. Uses the
// helpers of webstd/streams.js through the hidden __sarko_streams; see that file's header.
(function () {
  'use strict';
  const I = globalThis.__sarko_streams;
  const { newPromise, resolvePromise, rejectPromise, resolvedWith, rejectedWith, upon, microtask, noop, dict, member, enforceRange, attach, brand, promiseOp, expose, illegal,
    ResetQueue, InitializeReadableStream, IsReadableStreamLocked, ReadableStreamCancel, ReadableStreamClose, ReadableStreamError, ReadableStreamAddReadRequest,
    ReadableStreamFulfillReadRequest, ReadableStreamGetNumReadRequests, ReadableStreamHasDefaultReader, ReadableStreamReaderGenericInitialize,
    ReadableStreamReaderGenericRelease, readerClosed, readerCancel, AcquireReadableStreamDefaultReader, ReadableStreamDefaultReaderRead,
    ReadableStreamDefaultReaderRelease, newController, sourceAlgorithms } = I;

  // ArrayBuffer helpers (ECMAScript TransferArrayBuffer / IsDetachedBuffer, ES2024).
  const IsDetachedBuffer = (buffer) => buffer.detached === true;
  function TransferArrayBuffer(buffer) {
    if (typeof SharedArrayBuffer === 'function' && buffer instanceof SharedArrayBuffer) throw new TypeError('Cannot transfer a SharedArrayBuffer');
    if (IsDetachedBuffer(buffer)) throw new TypeError('Cannot transfer a detached ArrayBuffer');
    // Non-detachable buffers (WebAssembly.Memory) make transfer() throw; the spec wants a TypeError.
    try { return buffer.transfer(); } catch (e) { throw new TypeError('Cannot transfer this ArrayBuffer'); }
  }
  const CanTransferArrayBuffer = (buffer) => !IsDetachedBuffer(buffer) && !(typeof SharedArrayBuffer === 'function' && buffer instanceof SharedArrayBuffer);
  const CloneArrayBuffer = (buffer, byteOffset, byteLength) => buffer.slice(byteOffset, byteOffset + byteLength);
  const CloneAsUint8Array = (view) => new Uint8Array(CloneArrayBuffer(view.buffer, view.byteOffset, view.byteLength));
  function CopyDataBlockBytes(dest, destOffset, src, srcOffset, n) {
    new Uint8Array(dest, destOffset, n).set(new Uint8Array(src, srcOffset, n));
  }
  // WebIDL ArrayBufferView conversion.
  function toView(v, what) {
    if (!ArrayBuffer.isView(v)) throw new TypeError(what + ' is not an ArrayBufferView');
    return v;
  }
  const isDataView = (v) => v instanceof DataView;

  // ---------------------------------------------------------------------------------------
  // https://streams.spec.whatwg.org/#rs-byob-request-class

  class ReadableStreamBYOBRequest {
    constructor() { throw illegal(); }
    get view() { return brand(this, 'BYOBReq', 'ReadableStreamBYOBRequest').view; }
    respond(bytesWritten) {
      const r = brand(this, 'BYOBReq', 'ReadableStreamBYOBRequest');
      bytesWritten = enforceRange(bytesWritten, 'bytesWritten');
      if (r.controller === undefined) throw new TypeError('This BYOB request has been invalidated');
      if (IsDetachedBuffer(r.view.buffer)) throw new TypeError("The BYOB request's buffer has been detached");
      ReadableByteStreamControllerRespond(r.controller, bytesWritten);
    }
    respondWithNewView(view) {
      const r = brand(this, 'BYOBReq', 'ReadableStreamBYOBRequest');
      toView(view, 'view');
      if (r.controller === undefined) throw new TypeError('This BYOB request has been invalidated');
      if (IsDetachedBuffer(view.buffer)) throw new TypeError("The view's buffer has been detached");
      ReadableByteStreamControllerRespondWithNewView(r.controller, view);
    }
  }

  // https://streams.spec.whatwg.org/#rbs-controller-class
  class ReadableByteStreamController {
    constructor() { throw illegal(); }
    get byobRequest() {
      const r = ReadableByteStreamControllerGetBYOBRequest(brand(this, 'RBSC', 'ReadableByteStreamController'));
      return r === null ? null : r.pub;
    }
    get desiredSize() { return ReadableByteStreamControllerGetDesiredSize(brand(this, 'RBSC', 'ReadableByteStreamController')); }
    close() {
      const c = brand(this, 'RBSC', 'ReadableByteStreamController');
      if (c.closeRequested) throw new TypeError('The stream is already closing');
      if (c.stream.state !== 'readable') throw new TypeError('The stream is not readable');
      ReadableByteStreamControllerClose(c);
    }
    enqueue(chunk) {
      const c = brand(this, 'RBSC', 'ReadableByteStreamController');
      toView(chunk, 'chunk');
      if (chunk.byteLength === 0) throw new TypeError('chunk is empty');
      if (chunk.buffer.byteLength === 0) throw new TypeError("chunk's buffer is empty or detached");
      if (c.closeRequested) throw new TypeError('The stream is closing');
      if (c.stream.state !== 'readable') throw new TypeError('The stream is not readable');
      ReadableByteStreamControllerEnqueue(c, chunk);
    }
    error(e = undefined) { ReadableByteStreamControllerError(brand(this, 'RBSC', 'ReadableByteStreamController'), e); }
  }

  // https://streams.spec.whatwg.org/#set-up-readable-byte-stream-controller
  function SetUpReadableByteStreamController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, highWaterMark, autoAllocateChunkSize) {
    controller.stream = stream;
    controller.pullAgain = controller.pulling = false;
    controller.byobRequest = null;
    ResetQueue(controller);
    controller.closeRequested = controller.started = false;
    controller.strategyHWM = highWaterMark;
    controller.pullAlgorithm = pullAlgorithm;
    controller.cancelAlgorithm = cancelAlgorithm;
    controller.autoAllocateChunkSize = autoAllocateChunkSize;
    controller.pendingPullIntos = [];
    // https://streams.spec.whatwg.org/#rbs-controller-private-cancel
    controller.cancelSteps = (reason) => {
      ReadableByteStreamControllerClearPendingPullIntos(controller);
      ResetQueue(controller);
      const result = controller.cancelAlgorithm(reason);
      ReadableByteStreamControllerClearAlgorithms(controller);
      return result;
    };
    // https://streams.spec.whatwg.org/#rbs-controller-private-pull
    controller.pullSteps = (readRequest) => {
      const s = controller.stream;
      if (controller.queueTotalSize > 0) { ReadableByteStreamControllerFillReadRequestFromQueue(controller, readRequest); return; }
      const size = controller.autoAllocateChunkSize;
      if (size !== undefined) {
        let buffer;
        try { buffer = new ArrayBuffer(size); } catch (e) { readRequest.error(e); return; }
        controller.pendingPullIntos.push({ buffer, bufferByteLength: size, byteOffset: 0, byteLength: size, bytesFilled: 0, minimumFill: 1, elementSize: 1, viewConstructor: Uint8Array, readerType: 'default' });
      }
      ReadableStreamAddReadRequest(s, readRequest);
      ReadableByteStreamControllerCallPullIfNeeded(controller);
    };
    // https://streams.spec.whatwg.org/#abstract-opdef-readablebytestreamcontroller-releasesteps
    controller.releaseSteps = () => {
      if (controller.pendingPullIntos.length > 0) {
        const first = controller.pendingPullIntos[0];
        first.readerType = 'none';
        controller.pendingPullIntos = [first];
      }
    };
    stream.controller = controller;
    const startResult = startAlgorithm();
    upon(resolvedWith(startResult), () => {
      controller.started = true;
      ReadableByteStreamControllerCallPullIfNeeded(controller);
    }, (r) => ReadableByteStreamControllerError(controller, r));
  }
  // https://streams.spec.whatwg.org/#set-up-readable-byte-stream-controller-from-underlying-source
  function SetUpReadableByteStreamControllerFromUnderlyingSource(stream, underlyingSource, d, highWaterMark) {
    const controller = newController(ReadableByteStreamController, { kind: 'RBSC' });
    const algos = sourceAlgorithms(underlyingSource, d, controller);
    const autoAllocateChunkSize = d.autoAllocateChunkSize;
    if (autoAllocateChunkSize === 0) throw new TypeError('autoAllocateChunkSize must be greater than 0');
    SetUpReadableByteStreamController(stream, controller, algos.start, algos.pull, algos.cancel, highWaterMark, autoAllocateChunkSize);
  }
  // https://streams.spec.whatwg.org/#abstract-opdef-createreadablebytestream
  function CreateReadableByteStream(startAlgorithm, pullAlgorithm, cancelAlgorithm) {
    const stream = InitializeReadableStream(Object.create(I.ReadableStream.prototype));
    const controller = newController(ReadableByteStreamController, { kind: 'RBSC' });
    SetUpReadableByteStreamController(stream, controller, startAlgorithm, pullAlgorithm, cancelAlgorithm, 0, undefined);
    return stream;
  }

  // https://streams.spec.whatwg.org/#rbs-controller-abstract-ops
  function ReadableByteStreamControllerCallPullIfNeeded(controller) {
    if (!ReadableByteStreamControllerShouldCallPull(controller)) return;
    if (controller.pulling) { controller.pullAgain = true; return; }
    controller.pulling = true;
    upon(controller.pullAlgorithm(), () => {
      controller.pulling = false;
      if (controller.pullAgain) { controller.pullAgain = false; ReadableByteStreamControllerCallPullIfNeeded(controller); }
    }, (e) => ReadableByteStreamControllerError(controller, e));
  }
  function ReadableByteStreamControllerClearAlgorithms(controller) { controller.pullAlgorithm = controller.cancelAlgorithm = undefined; }
  function ReadableByteStreamControllerClearPendingPullIntos(controller) {
    ReadableByteStreamControllerInvalidateBYOBRequest(controller);
    controller.pendingPullIntos = [];
  }
  // https://streams.spec.whatwg.org/#readable-byte-stream-controller-close
  function ReadableByteStreamControllerClose(controller) {
    const stream = controller.stream;
    if (controller.closeRequested || stream.state !== 'readable') return;
    if (controller.queueTotalSize > 0) { controller.closeRequested = true; return; }
    if (controller.pendingPullIntos.length > 0) {
      const first = controller.pendingPullIntos[0];
      if (first.bytesFilled % first.elementSize !== 0) {
        const e = new TypeError('Insufficient bytes to fill elements in the given buffer');
        ReadableByteStreamControllerError(controller, e);
        throw e;
      }
    }
    ReadableByteStreamControllerClearAlgorithms(controller);
    ReadableStreamClose(stream);
  }
  function ReadableByteStreamControllerCommitPullIntoDescriptor(stream, pullIntoDescriptor) {
    let done = false;
    if (stream.state === 'closed') done = true;
    const filledView = ReadableByteStreamControllerConvertPullIntoDescriptor(pullIntoDescriptor);
    if (pullIntoDescriptor.readerType === 'default') ReadableStreamFulfillReadRequest(stream, filledView, done);
    else ReadableStreamFulfillReadIntoRequest(stream, filledView, done);
  }
  function ReadableByteStreamControllerConvertPullIntoDescriptor(d) {
    const buffer = TransferArrayBuffer(d.buffer);
    return new d.viewConstructor(buffer, d.byteOffset, d.bytesFilled / d.elementSize);
  }
  // https://streams.spec.whatwg.org/#readable-byte-stream-controller-enqueue
  function ReadableByteStreamControllerEnqueue(controller, chunk) {
    const stream = controller.stream;
    if (controller.closeRequested || stream.state !== 'readable') return;
    const { buffer, byteOffset, byteLength } = chunk;
    if (IsDetachedBuffer(buffer)) throw new TypeError("chunk's buffer is detached");
    const transferredBuffer = TransferArrayBuffer(buffer);
    if (controller.pendingPullIntos.length > 0) {
      const first = controller.pendingPullIntos[0];
      if (IsDetachedBuffer(first.buffer)) throw new TypeError("The BYOB request's buffer has been detached");
      ReadableByteStreamControllerInvalidateBYOBRequest(controller);
      first.buffer = TransferArrayBuffer(first.buffer);
      if (first.readerType === 'none') ReadableByteStreamControllerEnqueueDetachedPullIntoToQueue(controller, first);
    }
    if (ReadableStreamHasDefaultReader(stream)) {
      ReadableByteStreamControllerProcessReadRequestsUsingQueue(controller);
      if (ReadableStreamGetNumReadRequests(stream) === 0) {
        ReadableByteStreamControllerEnqueueChunkToQueue(controller, transferredBuffer, byteOffset, byteLength);
      } else {
        if (controller.pendingPullIntos.length > 0) ReadableByteStreamControllerShiftPendingPullInto(controller);
        ReadableStreamFulfillReadRequest(stream, new Uint8Array(transferredBuffer, byteOffset, byteLength), false);
      }
    } else if (ReadableStreamHasBYOBReader(stream)) {
      ReadableByteStreamControllerEnqueueChunkToQueue(controller, transferredBuffer, byteOffset, byteLength);
      const filled = ReadableByteStreamControllerProcessPullIntoDescriptorsUsingQueue(controller);
      for (const d of filled) ReadableByteStreamControllerCommitPullIntoDescriptor(stream, d);
    } else {
      ReadableByteStreamControllerEnqueueChunkToQueue(controller, transferredBuffer, byteOffset, byteLength);
    }
    ReadableByteStreamControllerCallPullIfNeeded(controller);
  }
  function ReadableByteStreamControllerEnqueueChunkToQueue(controller, buffer, byteOffset, byteLength) {
    controller.queue.push({ buffer, byteOffset, byteLength });
    controller.queueTotalSize += byteLength;
  }
  function ReadableByteStreamControllerEnqueueClonedChunkToQueue(controller, buffer, byteOffset, byteLength) {
    let clone;
    try { clone = CloneArrayBuffer(buffer, byteOffset, byteLength); } catch (e) { ReadableByteStreamControllerError(controller, e); throw e; }
    ReadableByteStreamControllerEnqueueChunkToQueue(controller, clone, 0, byteLength);
  }
  function ReadableByteStreamControllerEnqueueDetachedPullIntoToQueue(controller, d) {
    if (d.bytesFilled > 0) ReadableByteStreamControllerEnqueueClonedChunkToQueue(controller, d.buffer, d.byteOffset, d.bytesFilled);
    ReadableByteStreamControllerShiftPendingPullInto(controller);
  }
  function ReadableByteStreamControllerError(controller, e) {
    const stream = controller.stream;
    if (stream.state !== 'readable') return;
    ReadableByteStreamControllerClearPendingPullIntos(controller);
    ResetQueue(controller);
    ReadableByteStreamControllerClearAlgorithms(controller);
    ReadableStreamError(stream, e);
  }
  function ReadableByteStreamControllerFillHeadPullIntoDescriptor(controller, size, d) { d.bytesFilled += size; }
  // https://streams.spec.whatwg.org/#readable-byte-stream-controller-fill-pull-into-descriptor-from-queue
  function ReadableByteStreamControllerFillPullIntoDescriptorFromQueue(controller, d) {
    const maxBytesToCopy = Math.min(controller.queueTotalSize, d.byteLength - d.bytesFilled);
    const maxBytesFilled = d.bytesFilled + maxBytesToCopy;
    let totalBytesToCopyRemaining = maxBytesToCopy;
    let ready = false;
    const remainderBytes = maxBytesFilled % d.elementSize;
    const maxAlignedBytes = maxBytesFilled - remainderBytes;
    if (maxAlignedBytes >= d.minimumFill) {
      totalBytesToCopyRemaining = maxAlignedBytes - d.bytesFilled;
      ready = true;
    }
    const queue = controller.queue;
    while (totalBytesToCopyRemaining > 0) {
      const head = queue[0];
      const bytesToCopy = Math.min(totalBytesToCopyRemaining, head.byteLength);
      const destStart = d.byteOffset + d.bytesFilled;
      CopyDataBlockBytes(d.buffer, destStart, head.buffer, head.byteOffset, bytesToCopy);
      if (head.byteLength === bytesToCopy) queue.shift();
      else { head.byteOffset += bytesToCopy; head.byteLength -= bytesToCopy; }
      controller.queueTotalSize -= bytesToCopy;
      ReadableByteStreamControllerFillHeadPullIntoDescriptor(controller, bytesToCopy, d);
      totalBytesToCopyRemaining -= bytesToCopy;
    }
    return ready;
  }
  function ReadableByteStreamControllerFillReadRequestFromQueue(controller, readRequest) {
    const entry = controller.queue.shift();
    controller.queueTotalSize -= entry.byteLength;
    ReadableByteStreamControllerHandleQueueDrain(controller);
    readRequest.chunk(new Uint8Array(entry.buffer, entry.byteOffset, entry.byteLength));
  }
  // https://streams.spec.whatwg.org/#abstract-opdef-readablebytestreamcontrollergetbyobrequest
  function ReadableByteStreamControllerGetBYOBRequest(controller) {
    if (controller.byobRequest === null && controller.pendingPullIntos.length > 0) {
      const first = controller.pendingPullIntos[0];
      const view = new Uint8Array(first.buffer, first.byteOffset + first.bytesFilled, first.byteLength - first.bytesFilled);
      controller.byobRequest = attach(Object.create(ReadableStreamBYOBRequest.prototype), { kind: 'BYOBReq', controller, view });
    }
    return controller.byobRequest;
  }
  function ReadableByteStreamControllerGetDesiredSize(controller) {
    const state = controller.stream.state;
    if (state === 'errored') return null;
    if (state === 'closed') return 0;
    return controller.strategyHWM - controller.queueTotalSize;
  }
  function ReadableByteStreamControllerHandleQueueDrain(controller) {
    if (controller.queueTotalSize === 0 && controller.closeRequested) {
      ReadableByteStreamControllerClearAlgorithms(controller);
      ReadableStreamClose(controller.stream);
    } else ReadableByteStreamControllerCallPullIfNeeded(controller);
  }
  function ReadableByteStreamControllerInvalidateBYOBRequest(controller) {
    if (controller.byobRequest === null) return;
    controller.byobRequest.controller = undefined;
    controller.byobRequest.view = null;
    controller.byobRequest = null;
  }
  function ReadableByteStreamControllerProcessPullIntoDescriptorsUsingQueue(controller) {
    const filled = [];
    while (controller.pendingPullIntos.length > 0) {
      if (controller.queueTotalSize === 0) break;
      const d = controller.pendingPullIntos[0];
      if (ReadableByteStreamControllerFillPullIntoDescriptorFromQueue(controller, d)) {
        ReadableByteStreamControllerShiftPendingPullInto(controller);
        filled.push(d);
      }
    }
    return filled;
  }
  function ReadableByteStreamControllerProcessReadRequestsUsingQueue(controller) {
    const reader = controller.stream.reader;
    while (reader.readRequests.length > 0) {
      if (controller.queueTotalSize === 0) return;
      ReadableByteStreamControllerFillReadRequestFromQueue(controller, reader.readRequests.shift());
    }
  }
  // https://streams.spec.whatwg.org/#readable-byte-stream-controller-pull-into
  function ReadableByteStreamControllerPullInto(controller, view, min, readIntoRequest) {
    const stream = controller.stream;
    let elementSize = 1;
    let ctor = DataView;
    if (!isDataView(view)) { elementSize = view.constructor.BYTES_PER_ELEMENT; ctor = view.constructor; }
    const minimumFill = min * elementSize;
    const { byteOffset, byteLength } = view;
    let buffer;
    try { buffer = TransferArrayBuffer(view.buffer); } catch (e) { readIntoRequest.error(e); return; }
    const d = { buffer, bufferByteLength: buffer.byteLength, byteOffset, byteLength, bytesFilled: 0, minimumFill, elementSize, viewConstructor: ctor, readerType: 'byob' };
    if (controller.pendingPullIntos.length > 0) {
      controller.pendingPullIntos.push(d);
      ReadableStreamAddReadIntoRequest(stream, readIntoRequest);
      return;
    }
    if (stream.state === 'closed') {
      readIntoRequest.close(new ctor(d.buffer, d.byteOffset, 0));
      return;
    }
    if (controller.queueTotalSize > 0) {
      if (ReadableByteStreamControllerFillPullIntoDescriptorFromQueue(controller, d)) {
        const filledView = ReadableByteStreamControllerConvertPullIntoDescriptor(d);
        ReadableByteStreamControllerHandleQueueDrain(controller);
        readIntoRequest.chunk(filledView);
        return;
      }
      if (controller.closeRequested) {
        const e = new TypeError('Insufficient bytes to fill elements in the given buffer');
        ReadableByteStreamControllerError(controller, e);
        readIntoRequest.error(e);
        return;
      }
    }
    controller.pendingPullIntos.push(d);
    ReadableStreamAddReadIntoRequest(stream, readIntoRequest);
    ReadableByteStreamControllerCallPullIfNeeded(controller);
  }
  // https://streams.spec.whatwg.org/#readable-byte-stream-controller-respond
  function ReadableByteStreamControllerRespond(controller, bytesWritten) {
    const first = controller.pendingPullIntos[0];
    if (controller.stream.state === 'closed') {
      if (bytesWritten !== 0) throw new TypeError('bytesWritten must be 0 when calling respond() on a closed stream');
    } else {
      if (bytesWritten === 0) throw new TypeError('bytesWritten must be greater than 0 when calling respond() on a readable stream');
      if (first.bytesFilled + bytesWritten > first.byteLength) throw new RangeError('bytesWritten out of range');
    }
    first.buffer = TransferArrayBuffer(first.buffer);
    ReadableByteStreamControllerRespondInternal(controller, bytesWritten);
  }
  function ReadableByteStreamControllerRespondInClosedState(controller, first) {
    if (first.readerType === 'none') ReadableByteStreamControllerShiftPendingPullInto(controller);
    const stream = controller.stream;
    if (ReadableStreamHasBYOBReader(stream)) {
      const filled = [];
      while (filled.length < ReadableStreamGetNumReadIntoRequests(stream)) filled.push(ReadableByteStreamControllerShiftPendingPullInto(controller));
      for (const d of filled) ReadableByteStreamControllerCommitPullIntoDescriptor(stream, d);
    }
  }
  function ReadableByteStreamControllerRespondInReadableState(controller, bytesWritten, d) {
    ReadableByteStreamControllerFillHeadPullIntoDescriptor(controller, bytesWritten, d);
    if (d.readerType === 'none') {
      ReadableByteStreamControllerEnqueueDetachedPullIntoToQueue(controller, d);
      const filled = ReadableByteStreamControllerProcessPullIntoDescriptorsUsingQueue(controller);
      for (const f of filled) ReadableByteStreamControllerCommitPullIntoDescriptor(controller.stream, f);
      return;
    }
    if (d.bytesFilled < d.minimumFill) return;
    ReadableByteStreamControllerShiftPendingPullInto(controller);
    const remainderSize = d.bytesFilled % d.elementSize;
    if (remainderSize > 0) {
      const end = d.byteOffset + d.bytesFilled;
      ReadableByteStreamControllerEnqueueClonedChunkToQueue(controller, d.buffer, end - remainderSize, remainderSize);
    }
    d.bytesFilled -= remainderSize;
    const filled = ReadableByteStreamControllerProcessPullIntoDescriptorsUsingQueue(controller);
    ReadableByteStreamControllerCommitPullIntoDescriptor(controller.stream, d);
    for (const f of filled) ReadableByteStreamControllerCommitPullIntoDescriptor(controller.stream, f);
  }
  function ReadableByteStreamControllerRespondInternal(controller, bytesWritten) {
    const first = controller.pendingPullIntos[0];
    ReadableByteStreamControllerInvalidateBYOBRequest(controller);
    if (controller.stream.state === 'closed') ReadableByteStreamControllerRespondInClosedState(controller, first);
    else ReadableByteStreamControllerRespondInReadableState(controller, bytesWritten, first);
    ReadableByteStreamControllerCallPullIfNeeded(controller);
  }
  // https://streams.spec.whatwg.org/#readable-byte-stream-controller-respond-with-new-view
  function ReadableByteStreamControllerRespondWithNewView(controller, view) {
    const first = controller.pendingPullIntos[0];
    if (controller.stream.state === 'closed') {
      if (view.byteLength !== 0) throw new TypeError("The view's length must be 0 when calling respondWithNewView() on a closed stream");
    } else if (view.byteLength === 0) throw new TypeError("The view's length must be greater than 0 when calling respondWithNewView() on a readable stream");
    if (first.byteOffset + first.bytesFilled !== view.byteOffset) throw new RangeError('The region specified by view does not match byobRequest');
    if (first.bufferByteLength !== view.buffer.byteLength) throw new RangeError('The buffer of view has different capacity than byobRequest');
    if (first.bytesFilled + view.byteLength > first.byteLength) throw new RangeError('The region specified by view is larger than byobRequest');
    const viewByteLength = view.byteLength;
    first.buffer = TransferArrayBuffer(view.buffer);
    ReadableByteStreamControllerRespondInternal(controller, viewByteLength);
  }
  const ReadableByteStreamControllerShiftPendingPullInto = (controller) => controller.pendingPullIntos.shift();
  function ReadableByteStreamControllerShouldCallPull(controller) {
    const stream = controller.stream;
    if (stream.state !== 'readable') return false;
    if (controller.closeRequested) return false;
    if (!controller.started) return false;
    if (ReadableStreamHasDefaultReader(stream) && ReadableStreamGetNumReadRequests(stream) > 0) return true;
    if (ReadableStreamHasBYOBReader(stream) && ReadableStreamGetNumReadIntoRequests(stream) > 0) return true;
    return ReadableByteStreamControllerGetDesiredSize(controller) > 0;
  }

  // ---------------------------------------------------------------------------------------
  // https://streams.spec.whatwg.org/#byob-reader-class

  class ReadableStreamBYOBReader {
    constructor(stream) {
      const s = brand(stream, 'RS', 'ReadableStream');
      SetUpReadableStreamBYOBReader(attach(this, { kind: 'BR' }), s);
    }
    get closed() { return readerClosed(this, 'BR'); }
    cancel(reason = undefined) { return readerCancel(this, 'BR', reason); }
    // https://streams.spec.whatwg.org/#byob-reader-read
    read(view, options = undefined) {
      const r = brand(this, 'BR', 'ReadableStreamBYOBReader');
      toView(view, 'view');
      const o = dict(options, 'options');
      let min = member(o, 'min');
      min = min === undefined ? 1 : enforceRange(min, 'min');
      if (view.byteLength === 0) return rejectedWith(new TypeError('view must have non-zero byteLength'));
      if (view.buffer.byteLength === 0) {
        if (IsDetachedBuffer(view.buffer)) return rejectedWith(new TypeError("view's buffer has been detached"));
        return rejectedWith(new TypeError("view's buffer must have non-zero byteLength"));
      }
      if (IsDetachedBuffer(view.buffer)) return rejectedWith(new TypeError("view's buffer has been detached"));
      if (min === 0) return rejectedWith(new TypeError('options.min must be greater than 0'));
      if (!isDataView(view)) { if (min > view.length) return rejectedWith(new RangeError('options.min must be less than or equal to view.length')); }
      else if (min > view.byteLength) return rejectedWith(new RangeError('options.min must be less than or equal to view.byteLength'));
      if (r.stream === undefined) return rejectedWith(new TypeError('The reader has no stream'));
      const promise = newPromise();
      ReadableStreamBYOBReaderRead(r, view, min, {
        chunk: (chunk) => resolvePromise(promise, { value: chunk, done: false }),
        close: (chunk) => resolvePromise(promise, { value: chunk, done: true }),
        error: (e) => rejectPromise(promise, e),
      });
      return promise;
    }
    releaseLock() {
      const r = brand(this, 'BR', 'ReadableStreamBYOBReader');
      if (r.stream === undefined) return;
      ReadableStreamBYOBReaderRelease(r);
    }
  }
  promiseOp(ReadableStreamBYOBReader.prototype, 'cancel', 0);
  promiseOp(ReadableStreamBYOBReader.prototype, 'read', 1);
  function AcquireReadableStreamBYOBReader(stream) {
    const reader = attach(Object.create(ReadableStreamBYOBReader.prototype), { kind: 'BR' });
    SetUpReadableStreamBYOBReader(reader, stream);
    return reader;
  }
  function SetUpReadableStreamBYOBReader(reader, stream) {
    if (IsReadableStreamLocked(stream)) throw new TypeError('ReadableStream is locked');
    if (stream.controller.kind !== 'RBSC') throw new TypeError('A BYOB reader needs a byte stream');
    ReadableStreamReaderGenericInitialize(reader, stream);
    reader.readIntoRequests = [];
  }
  function ReadableStreamBYOBReaderRead(reader, view, min, readIntoRequest) {
    const stream = reader.stream;
    stream.disturbed = true;
    if (stream.state === 'errored') readIntoRequest.error(stream.storedError);
    else ReadableByteStreamControllerPullInto(stream.controller, view, min, readIntoRequest);
  }
  function ReadableStreamBYOBReaderRelease(reader) {
    ReadableStreamReaderGenericRelease(reader);
    ReadableStreamBYOBReaderErrorReadIntoRequests(reader, new TypeError('Reader was released'));
  }
  function ReadableStreamBYOBReaderErrorReadIntoRequests(reader, e) {
    const list = reader.readIntoRequests;
    reader.readIntoRequests = [];
    for (const r of list) r.error(e);
  }
  const ReadableStreamAddReadIntoRequest = (stream, r) => { stream.reader.readIntoRequests.push(r); };
  function ReadableStreamFulfillReadIntoRequest(stream, chunk, done) {
    const r = stream.reader.readIntoRequests.shift();
    if (done) r.close(chunk); else r.chunk(chunk);
  }
  const ReadableStreamGetNumReadIntoRequests = (stream) => stream.reader.readIntoRequests.length;
  const ReadableStreamHasBYOBReader = (stream) => stream.reader !== undefined && stream.reader.kind === 'BR';

  // https://streams.spec.whatwg.org/#abstract-opdef-readablebytestreamtee
  function ReadableByteStreamTee(stream) {
    let reader = AcquireReadableStreamDefaultReader(stream);
    let reading = false, readAgainForBranch1 = false, readAgainForBranch2 = false, canceled1 = false, canceled2 = false, reason1, reason2, branch1, branch2;
    const cancelPromise = newPromise();
    const forwardReaderError = (thisReader) => {
      upon(thisReader.closedPromise, undefined, (r) => {
        if (thisReader !== reader) return;
        ReadableByteStreamControllerError(branch1.controller, r);
        ReadableByteStreamControllerError(branch2.controller, r);
        if (!canceled1 || !canceled2) resolvePromise(cancelPromise, undefined);
      });
    };
    const cloneFailed = (e) => {
      ReadableByteStreamControllerError(branch1.controller, e);
      ReadableByteStreamControllerError(branch2.controller, e);
      resolvePromise(cancelPromise, ReadableStreamCancel(stream, e));
    };
    const pullWithDefaultReader = () => {
      if (reader.kind === 'BR') {
        ReadableStreamBYOBReaderRelease(reader);
        reader = AcquireReadableStreamDefaultReader(stream);
        forwardReaderError(reader);
      }
      ReadableStreamDefaultReaderRead(reader, {
        chunk: (chunk) => microtask(() => {
          readAgainForBranch1 = readAgainForBranch2 = false;
          const chunk1 = chunk;
          let chunk2 = chunk;
          if (!canceled1 && !canceled2) {
            try { chunk2 = CloneAsUint8Array(chunk); } catch (e) { cloneFailed(e); return; }
          }
          if (!canceled1) ReadableByteStreamControllerEnqueue(branch1.controller, chunk1);
          if (!canceled2) ReadableByteStreamControllerEnqueue(branch2.controller, chunk2);
          reading = false;
          if (readAgainForBranch1) pull1Algorithm();
          else if (readAgainForBranch2) pull2Algorithm();
        }),
        close: () => {
          reading = false;
          if (!canceled1) ReadableByteStreamControllerClose(branch1.controller);
          if (!canceled2) ReadableByteStreamControllerClose(branch2.controller);
          if (branch1.controller.pendingPullIntos.length > 0) ReadableByteStreamControllerRespond(branch1.controller, 0);
          if (branch2.controller.pendingPullIntos.length > 0) ReadableByteStreamControllerRespond(branch2.controller, 0);
          if (!canceled1 || !canceled2) resolvePromise(cancelPromise, undefined);
        },
        error: () => { reading = false; },
      });
    };
    const pullWithBYOBReader = (view, forBranch2) => {
      if (reader.kind === 'DR') {
        ReadableStreamDefaultReaderRelease(reader);
        reader = AcquireReadableStreamBYOBReader(stream);
        forwardReaderError(reader);
      }
      const byobBranch = forBranch2 ? branch2 : branch1;
      const otherBranch = forBranch2 ? branch1 : branch2;
      ReadableStreamBYOBReaderRead(reader, view, 1, {
        chunk: (chunk) => microtask(() => {
          readAgainForBranch1 = readAgainForBranch2 = false;
          const byobCanceled = forBranch2 ? canceled2 : canceled1;
          const otherCanceled = forBranch2 ? canceled1 : canceled2;
          if (!otherCanceled) {
            let clonedChunk;
            try { clonedChunk = CloneAsUint8Array(chunk); } catch (e) { cloneFailed(e); return; }
            if (!byobCanceled) ReadableByteStreamControllerRespondWithNewView(byobBranch.controller, chunk);
            ReadableByteStreamControllerEnqueue(otherBranch.controller, clonedChunk);
          } else if (!byobCanceled) ReadableByteStreamControllerRespondWithNewView(byobBranch.controller, chunk);
          reading = false;
          if (readAgainForBranch1) pull1Algorithm();
          else if (readAgainForBranch2) pull2Algorithm();
        }),
        close: (chunk) => {
          reading = false;
          const byobCanceled = forBranch2 ? canceled2 : canceled1;
          const otherCanceled = forBranch2 ? canceled1 : canceled2;
          if (!byobCanceled) ReadableByteStreamControllerClose(byobBranch.controller);
          if (!otherCanceled) ReadableByteStreamControllerClose(otherBranch.controller);
          if (chunk !== undefined) {
            if (!byobCanceled) ReadableByteStreamControllerRespondWithNewView(byobBranch.controller, chunk);
            if (!otherCanceled && otherBranch.controller.pendingPullIntos.length > 0) ReadableByteStreamControllerRespond(otherBranch.controller, 0);
          }
          if (!byobCanceled || !otherCanceled) resolvePromise(cancelPromise, undefined);
        },
        error: () => { reading = false; },
      });
    };
    const pullAlgorithm = (forBranch2) => {
      if (reading) {
        if (forBranch2) readAgainForBranch2 = true; else readAgainForBranch1 = true;
        return resolvedWith(undefined);
      }
      reading = true;
      const byobRequest = ReadableByteStreamControllerGetBYOBRequest((forBranch2 ? branch2 : branch1).controller);
      if (byobRequest === null) pullWithDefaultReader();
      else pullWithBYOBReader(byobRequest.view, forBranch2);
      return resolvedWith(undefined);
    };
    const pull1Algorithm = () => pullAlgorithm(false);
    const pull2Algorithm = () => pullAlgorithm(true);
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
    const startAlgorithm = noop;
    branch1 = CreateReadableByteStream(startAlgorithm, pull1Algorithm, cancel1Algorithm);
    branch2 = CreateReadableByteStream(startAlgorithm, pull2Algorithm, cancel2Algorithm);
    forwardReaderError(reader);
    return [branch1, branch2];
  }

  expose(ReadableStreamBYOBReader, 'ReadableStreamBYOBReader');
  expose(ReadableByteStreamController, 'ReadableByteStreamController');
  expose(ReadableStreamBYOBRequest, 'ReadableStreamBYOBRequest');
  Object.assign(I, {
    SetUpReadableByteStreamControllerFromUnderlyingSource, AcquireReadableStreamBYOBReader, ReadableStreamBYOBReaderErrorReadIntoRequests, ReadableByteStreamTee,
    CreateReadableByteStream, ReadableByteStreamControllerEnqueue, ReadableByteStreamControllerClose, ReadableByteStreamControllerError,
    ReadableByteStreamControllerGetBYOBRequest, ReadableByteStreamControllerRespond,
  });
})();
