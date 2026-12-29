// WHATWG Streams, part 4 of 4: TransformStream and its default controller
// (https://streams.spec.whatwg.org/#ts-class). Uses the helpers of webstd/streams.js through
// the hidden __sarko_streams; see that file's header.
(function () {
  'use strict';
  const I = globalThis.__sarko_streams;
  const { newPromise, resolvePromise, rejectPromise, resolvedWith, rejectedWith, then, upon, isObject, member, callback, invokeP, attach, brand, expose, illegal, apply,
    toStrategy, ExtractHighWaterMark, ExtractSizeAlgorithm, CreateReadableStream, ReadableStreamDefaultControllerClose, ReadableStreamDefaultControllerEnqueue,
    ReadableStreamDefaultControllerError, ReadableStreamDefaultControllerGetDesiredSize, ReadableStreamDefaultControllerHasBackpressure,
    ReadableStreamDefaultControllerCanCloseOrEnqueue, CreateWritableStream, WritableStreamDefaultControllerErrorIfNeeded } = I;

  class TransformStream {
    constructor(transformer = undefined, writableStrategy = undefined, readableStrategy = undefined) {
      if (transformer !== undefined && !isObject(transformer)) throw new TypeError('TransformStream: transformer is not an object');
      writableStrategy = toStrategy(writableStrategy);
      readableStrategy = toStrategy(readableStrategy);
      // 1-2. transformerDict: cancel, flush, readableType, start, transform, writableType.
      const t = transformer === undefined ? null : transformer;
      const d = { __proto__: null };
      d.cancel = callback(member(t, 'cancel'), 'cancel');
      d.flush = callback(member(t, 'flush'), 'flush');
      const readableType = member(t, 'readableType');
      d.start = callback(member(t, 'start'), 'start');
      d.transform = callback(member(t, 'transform'), 'transform');
      const writableType = member(t, 'writableType');
      // 3-4. If transformerDict["readableType"] / ["writableType"] exists, throw a RangeError.
      if (readableType !== undefined) throw new RangeError('TransformStream: invalid readableType');
      if (writableType !== undefined) throw new RangeError('TransformStream: invalid writableType');
      const readableHighWaterMark = ExtractHighWaterMark(readableStrategy, 0);
      const readableSizeAlgorithm = ExtractSizeAlgorithm(readableStrategy);
      const writableHighWaterMark = ExtractHighWaterMark(writableStrategy, 1);
      const writableSizeAlgorithm = ExtractSizeAlgorithm(writableStrategy);
      const startPromise = newPromise();
      const stream = attach(this, { kind: 'TS' });
      InitializeTransformStream(stream, startPromise, writableHighWaterMark, writableSizeAlgorithm, readableHighWaterMark, readableSizeAlgorithm);
      SetUpTransformStreamDefaultControllerFromTransformer(stream, t, d);
      // 12. If transformerDict["start"] exists, resolve startPromise with the result of invoking it.
      if (d.start) resolvePromise(startPromise, apply(d.start, t, [stream.controller.pub]));
      else resolvePromise(startPromise, undefined);
    }
    get readable() { return brand(this, 'TS', 'TransformStream').readable.pub; }
    get writable() { return brand(this, 'TS', 'TransformStream').writable.pub; }
  }

  // https://streams.spec.whatwg.org/#initialize-transform-stream
  function InitializeTransformStream(stream, startPromise, writableHighWaterMark, writableSizeAlgorithm, readableHighWaterMark, readableSizeAlgorithm) {
    const startAlgorithm = () => startPromise;
    stream.writable = CreateWritableStream(startAlgorithm, (chunk) => TransformStreamDefaultSinkWriteAlgorithm(stream, chunk),
      () => TransformStreamDefaultSinkCloseAlgorithm(stream), (reason) => TransformStreamDefaultSinkAbortAlgorithm(stream, reason),
      writableHighWaterMark, writableSizeAlgorithm);
    stream.readable = CreateReadableStream(startAlgorithm, () => TransformStreamDefaultSourcePullAlgorithm(stream),
      (reason) => TransformStreamDefaultSourceCancelAlgorithm(stream, reason), readableHighWaterMark, readableSizeAlgorithm);
    stream.backpressure = undefined;
    stream.backpressureChangePromise = undefined;
    TransformStreamSetBackpressure(stream, true);
    stream.controller = undefined;
  }
  function TransformStreamError(stream, e) {
    ReadableStreamDefaultControllerError(stream.readable.controller, e);
    TransformStreamErrorWritableAndUnblockWrite(stream, e);
  }
  function TransformStreamErrorWritableAndUnblockWrite(stream, e) {
    TransformStreamDefaultControllerClearAlgorithms(stream.controller);
    WritableStreamDefaultControllerErrorIfNeeded(stream.writable.controller, e);
    TransformStreamUnblockWrite(stream);
  }
  function TransformStreamSetBackpressure(stream, backpressure) {
    if (stream.backpressureChangePromise !== undefined) resolvePromise(stream.backpressureChangePromise, undefined);
    stream.backpressureChangePromise = newPromise();
    stream.backpressure = backpressure;
  }
  function TransformStreamUnblockWrite(stream) {
    if (stream.backpressure) TransformStreamSetBackpressure(stream, false);
  }

  // https://streams.spec.whatwg.org/#ts-default-controller-class
  class TransformStreamDefaultController {
    constructor() { throw illegal(); }
    get desiredSize() {
      const c = brand(this, 'TSDC', 'TransformStreamDefaultController');
      return ReadableStreamDefaultControllerGetDesiredSize(c.stream.readable.controller);
    }
    enqueue(chunk = undefined) { TransformStreamDefaultControllerEnqueue(brand(this, 'TSDC', 'TransformStreamDefaultController'), chunk); }
    error(reason = undefined) { TransformStreamError(brand(this, 'TSDC', 'TransformStreamDefaultController').stream, reason); }
    terminate() { TransformStreamDefaultControllerTerminate(brand(this, 'TSDC', 'TransformStreamDefaultController')); }
  }
  function SetUpTransformStreamDefaultController(stream, controller, transformAlgorithm, flushAlgorithm, cancelAlgorithm) {
    controller.stream = stream;
    stream.controller = controller;
    controller.transformAlgorithm = transformAlgorithm;
    controller.flushAlgorithm = flushAlgorithm;
    controller.cancelAlgorithm = cancelAlgorithm;
    controller.finishPromise = undefined;
  }
  // https://streams.spec.whatwg.org/#set-up-transform-stream-default-controller-from-transformer
  function SetUpTransformStreamDefaultControllerFromTransformer(stream, transformer, d) {
    const controller = attach(Object.create(TransformStreamDefaultController.prototype), { kind: 'TSDC' });
    let transformAlgorithm = (chunk) => {
      try { TransformStreamDefaultControllerEnqueue(controller, chunk); } catch (e) { return rejectedWith(e); }
      return resolvedWith(undefined);
    };
    if (d.transform) transformAlgorithm = (chunk) => invokeP(d.transform, transformer, [chunk, controller.pub]);
    const flushAlgorithm = d.flush ? () => invokeP(d.flush, transformer, [controller.pub]) : () => resolvedWith(undefined);
    const cancelAlgorithm = d.cancel ? (reason) => invokeP(d.cancel, transformer, [reason]) : () => resolvedWith(undefined);
    SetUpTransformStreamDefaultController(stream, controller, transformAlgorithm, flushAlgorithm, cancelAlgorithm);
  }
  function TransformStreamDefaultControllerClearAlgorithms(controller) {
    controller.transformAlgorithm = controller.flushAlgorithm = controller.cancelAlgorithm = undefined;
  }
  // https://streams.spec.whatwg.org/#transform-stream-default-controller-enqueue
  function TransformStreamDefaultControllerEnqueue(controller, chunk) {
    const stream = controller.stream;
    const readableController = stream.readable.controller;
    if (!ReadableStreamDefaultControllerCanCloseOrEnqueue(readableController)) throw new TypeError('The readable side cannot accept chunks');
    try { ReadableStreamDefaultControllerEnqueue(readableController, chunk); } catch (e) {
      TransformStreamErrorWritableAndUnblockWrite(stream, e);
      throw stream.readable.storedError;
    }
    const backpressure = ReadableStreamDefaultControllerHasBackpressure(readableController);
    if (backpressure !== stream.backpressure) TransformStreamSetBackpressure(stream, true);
  }
  function TransformStreamDefaultControllerPerformTransform(controller, chunk) {
    return then(controller.transformAlgorithm(chunk), undefined, (r) => { TransformStreamError(controller.stream, r); throw r; });
  }
  function TransformStreamDefaultControllerTerminate(controller) {
    const stream = controller.stream;
    ReadableStreamDefaultControllerClose(stream.readable.controller);
    TransformStreamErrorWritableAndUnblockWrite(stream, new TypeError('TransformStream terminated'));
  }

  // https://streams.spec.whatwg.org/#ts-default-sink-abstract-ops
  function TransformStreamDefaultSinkWriteAlgorithm(stream, chunk) {
    const controller = stream.controller;
    if (stream.backpressure) {
      return then(stream.backpressureChangePromise, () => {
        const writable = stream.writable;
        if (writable.state === 'erroring') throw writable.storedError;
        return TransformStreamDefaultControllerPerformTransform(controller, chunk);
      });
    }
    return TransformStreamDefaultControllerPerformTransform(controller, chunk);
  }
  function TransformStreamDefaultSinkAbortAlgorithm(stream, reason) {
    const controller = stream.controller;
    if (controller.finishPromise !== undefined) return controller.finishPromise;
    const readable = stream.readable;
    controller.finishPromise = newPromise();
    const cancelPromise = controller.cancelAlgorithm(reason);
    TransformStreamDefaultControllerClearAlgorithms(controller);
    upon(cancelPromise, () => {
      if (readable.state === 'errored') rejectPromise(controller.finishPromise, readable.storedError);
      else { ReadableStreamDefaultControllerError(readable.controller, reason); resolvePromise(controller.finishPromise, undefined); }
    }, (r) => {
      ReadableStreamDefaultControllerError(readable.controller, r);
      rejectPromise(controller.finishPromise, r);
    });
    return controller.finishPromise;
  }
  function TransformStreamDefaultSinkCloseAlgorithm(stream) {
    const controller = stream.controller;
    if (controller.finishPromise !== undefined) return controller.finishPromise;
    const readable = stream.readable;
    controller.finishPromise = newPromise();
    const flushPromise = controller.flushAlgorithm();
    TransformStreamDefaultControllerClearAlgorithms(controller);
    upon(flushPromise, () => {
      if (readable.state === 'errored') rejectPromise(controller.finishPromise, readable.storedError);
      else { ReadableStreamDefaultControllerClose(readable.controller); resolvePromise(controller.finishPromise, undefined); }
    }, (r) => {
      ReadableStreamDefaultControllerError(readable.controller, r);
      rejectPromise(controller.finishPromise, r);
    });
    return controller.finishPromise;
  }

  // https://streams.spec.whatwg.org/#ts-default-source-abstract-ops
  function TransformStreamDefaultSourceCancelAlgorithm(stream, reason) {
    const controller = stream.controller;
    if (controller.finishPromise !== undefined) return controller.finishPromise;
    const writable = stream.writable;
    controller.finishPromise = newPromise();
    const cancelPromise = controller.cancelAlgorithm(reason);
    TransformStreamDefaultControllerClearAlgorithms(controller);
    upon(cancelPromise, () => {
      if (writable.state === 'errored') rejectPromise(controller.finishPromise, writable.storedError);
      else {
        WritableStreamDefaultControllerErrorIfNeeded(writable.controller, reason);
        TransformStreamUnblockWrite(stream);
        resolvePromise(controller.finishPromise, undefined);
      }
    }, (r) => {
      WritableStreamDefaultControllerErrorIfNeeded(writable.controller, r);
      TransformStreamUnblockWrite(stream);
      rejectPromise(controller.finishPromise, r);
    });
    return controller.finishPromise;
  }
  function TransformStreamDefaultSourcePullAlgorithm(stream) {
    TransformStreamSetBackpressure(stream, false);
    return stream.backpressureChangePromise;
  }

  expose(TransformStream, 'TransformStream');
  expose(TransformStreamDefaultController, 'TransformStreamDefaultController');
  I.TransformStream = TransformStream;
})();
