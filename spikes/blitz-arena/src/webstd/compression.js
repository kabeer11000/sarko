// Compression Streams (https://compression.spec.whatwg.org/): CompressionStream and
// DecompressionStream over a TransformStream. The codec runs natively (webstd/compress.rs, ops
// 1150..=1159); its state lives in the tab's JsState (arena) under an id, freed at the end of
// the stream, on error, or when the stream object is collected.
(function (W) {
  const N = W.__sarko_webstd ? W.__sarko_webstd.N : W.__n;
  const OP = { create: 1150, write: 1151, finish: 1152, drop: 1153, error: 1154 };
  const S = new WeakMap();
  const slot = (o) => { const s = S.get(o); if (s === undefined) throw new TypeError('Illegal invocation'); return s; };
  const gone = new FinalizationRegistry((id) => N(OP.drop, id));
  const getter = (C, p) => Object.getOwnPropertyDescriptor(C.prototype, p).get;
  const abLen = getter(ArrayBuffer, 'byteLength');
  const viewBuf = getter(Object.getPrototypeOf(Uint8Array), 'buffer');
  const dvBuf = getter(DataView, 'buffer');
  const is = (get, b) => { try { get.call(b); return true; } catch (e) { return false; } };
  // BufferSource, not AllowShared: a SharedArrayBuffer or a view on one errors the stream.
  const source = (b) => {
    if (ArrayBuffer.isView(b)) {
      let buf;
      try { buf = viewBuf.call(b); } catch (e) { buf = dvBuf.call(b); }
      if (is(abLen, buf)) return b;
    } else if (is(abLen, b)) return b;
    throw new TypeError('The provided value is not of type \'(ArrayBuffer or ArrayBufferView)\'');
  };
  const call = (op, id, arg) => {
    try { return N(op, id, arg); } catch (e) { throw new TypeError(e && e.message ? e.message : String(e)); }
  };

  const make = (self, format, decompress, what) => {
    format = `${format}`;
    const id = N(OP.create, format, decompress ? 1 : 0);
    if (id === null) throw new TypeError(`Failed to construct '${what}': The provided value '${format}' is not a valid enum value of type CompressionFormat.`);
    const st = { id, ts: null };
    gone.register(self, id, st);
    const done = () => { gone.unregister(st); };
    st.ts = new TransformStream({
      transform(chunk, c) {
        let out;
        try { out = call(OP.write, id, source(chunk)); } catch (e) { done(); throw e; }
        if (out.byteLength) {
          c.enqueue(out);
          // An error after output of the same chunk (data after the end of the stream): the
          // output is enqueued first, as the spec orders it.
          const e = N(OP.error, id);
          if (e !== null) { done(); throw new TypeError(e); }
        }
      },
      flush(c) {
        done();
        const out = call(OP.finish, id);
        if (out.byteLength) c.enqueue(out);
      },
      cancel() { done(); N(OP.drop, id); },
    });
    S.set(self, st);
  };

  class CompressionStream {
    constructor(format) { make(this, format, false, 'CompressionStream'); }
  }
  class DecompressionStream {
    constructor(format) { make(this, format, true, 'DecompressionStream'); }
  }
  for (const C of [CompressionStream, DecompressionStream]) {
    // GenericTransformStream: enumerable readable/writable getters; WebIDL toStringTag.
    Object.defineProperty(C.prototype, 'readable', { get() { return slot(this).ts.readable; }, enumerable: true, configurable: true });
    Object.defineProperty(C.prototype, 'writable', { get() { return slot(this).ts.writable; }, enumerable: true, configurable: true });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
    Object.defineProperty(W, C.name, { value: C, writable: true, configurable: true });
  }
})(globalThis);
