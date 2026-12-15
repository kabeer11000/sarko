// WHATWG Encoding: TextEncoder, TextDecoder (every encoding and label; fatal, ignoreBOM,
// streaming), TextEncoderStream, TextDecoderStream. Decoding and encoding run natively over
// encoding_rs (webstd/encoding.rs, ops 840..=849); a streaming decoder's state lives in the
// tab's JsState (arena) under an id, dropped when the stream ends or the TextDecoder is
// collected. Shared by pages (before webstd/dom.js) and workers (before web/worker.js).
(function (W) {
  const N = W.__sarko_webstd ? W.__sarko_webstd.N : W.__n;
  const OP = { label: 840, decode: 841, newId: 842, drop: 843, encode: 844, encodeInto: 845 };
  const lone = (s) => String(s).replace(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(^|[^\uD800-\uDBFF])[\uDC00-\uDFFF]/g, (m) => m.replace(/[\uD800-\uDFFF]/, '\uFFFD'));
  Object.defineProperty(W, '__sarko_usv', { value: lone }); // for webstd/dom.js (URL)

  const S = new WeakMap();
  const slot = (o) => { const s = S.get(o); if (s === undefined) throw new TypeError('Illegal invocation'); return s; };
  const gone = new FinalizationRegistry((id) => N(OP.drop, id));
  const getter = (C, p) => Object.getOwnPropertyDescriptor(C.prototype, p).get;
  const abLen = getter(ArrayBuffer, 'byteLength');
  const sabLen = typeof SharedArrayBuffer === 'function' ? getter(SharedArrayBuffer, 'byteLength') : null;
  const taTag = getter(Object.getPrototypeOf(Uint8Array), Symbol.toStringTag);
  const is = (get, b) => { try { get.call(b); return true; } catch (e) { return false; } };
  // AllowSharedBufferSource (any realm). Views and ArrayBuffers go to the native op as they are
  // (it copies their bytes; a detached one reads as empty); a SharedArrayBuffer through a view.
  const source = (b, what) => {
    if (ArrayBuffer.isView(b) || is(abLen, b)) return b;
    if (sabLen && is(sabLen, b)) return new Uint8Array(b);
    throw new TypeError(`Failed to execute '${what}': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.`);
  };
  const dict = (o, what) => {
    if (o === undefined || o === null) return {};
    if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError(`Failed to ${what}: The provided value is not of type 'object'.`);
    return o;
  };
  // WebIDL: operations and attributes are enumerable; [Symbol.toStringTag] names the interface.
  const idl = (C, names) => {
    for (const n of names) Object.defineProperty(C.prototype, n, { enumerable: true });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
  };

  class TextDecoder {
    constructor(label = 'utf-8', options = undefined) {
      label = `${label}`;
      const o = dict(options, "construct 'TextDecoder'");
      const fatal = !!o.fatal, ignoreBOM = !!o.ignoreBOM;
      const enc = N(OP.label, label);
      if (enc === null) throw new RangeError(`Failed to construct 'TextDecoder': The encoding label provided ('${label}') is invalid.`);
      S.set(this, { enc, fatal, ignoreBOM, id: 0, streaming: false });
    }
    get encoding() { return slot(this).enc; }
    get fatal() { return slot(this).fatal; }
    get ignoreBOM() { return slot(this).ignoreBOM; }
    decode(input = undefined, options = undefined) {
      const s = slot(this);
      const src = input === undefined ? undefined : source(input, "decode' on 'TextDecoder");
      const stream = !!dict(options, "execute 'decode' on 'TextDecoder'").stream;
      // A stream (this call or the one it ends) needs the decoder state kept natively.
      let id = 0;
      if (stream || s.streaming) {
        if (!s.id) { s.id = N(OP.newId); gone.register(this, s.id); }
        id = s.id;
      }
      s.streaming = stream;
      const out = N(OP.decode, id, s.enc, src, (s.fatal ? 1 : 0) | (s.ignoreBOM ? 2 : 0) | (stream ? 4 : 0));
      if (out === undefined) throw new TypeError("Failed to execute 'decode' on 'TextDecoder': the realm's document is gone.");
      if (out === null) { s.streaming = false; throw new TypeError(`Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid for encoding ${s.enc}`); }
      return out;
    }
  }
  idl(TextDecoder, ['encoding', 'fatal', 'ignoreBOM', 'decode']);

  // UTF-8 byte length of each UTF-16 code unit run, to report encodeInto's `read`.
  const readOf = (s, written) => {
    let read = 0, n = 0;
    while (n < written) {
      const c = s.charCodeAt(read++);
      if (c < 0x80) n += 1;
      else if (c < 0x800) n += 2;
      else if (c >= 0xd800 && c < 0xdc00 && (s.charCodeAt(read) & 0xfc00) === 0xdc00) { n += 4; read++; }
      else n += 3;
    }
    return read;
  };
  // Short strings: a JS loop beats the native call (bench dom text_encode_small: 14 ms vs 30 ms
  // for 50k 37-character strings); long ones go native.
  const utf8Small = (s) => {
    const out = new Uint8Array(s.length * 3);
    let n = 0;
    for (let i = 0; i < s.length; i++) {
      let c = s.charCodeAt(i);
      if (c < 0x80) { out[n++] = c; continue; }
      if (c >= 0xd800 && c <= 0xdfff) {
        const d = s.charCodeAt(i + 1);
        if (c < 0xdc00 && d >= 0xdc00 && d <= 0xdfff) { c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00); i++; } else c = 0xfffd;
      }
      if (c < 0x800) { out[n++] = 0xc0 | (c >> 6); out[n++] = 0x80 | (c & 63); }
      else if (c < 0x10000) { out[n++] = 0xe0 | (c >> 12); out[n++] = 0x80 | ((c >> 6) & 63); out[n++] = 0x80 | (c & 63); }
      else { out[n++] = 0xf0 | (c >> 18); out[n++] = 0x80 | ((c >> 12) & 63); out[n++] = 0x80 | ((c >> 6) & 63); out[n++] = 0x80 | (c & 63); }
    }
    return out.slice(0, n);
  };
  class TextEncoder {
    constructor() { S.set(this, null); }
    get encoding() { slot(this); return 'utf-8'; }
    // A detached realm's natives do nothing (js.rs `guarded`): the JS encoder still works there.
    encode(input = '') { slot(this); const s = `${input}`; return s.length < 64 ? utf8Small(s) : N(OP.encode, s) ?? utf8Small(s); }
    encodeInto(src, dest) {
      slot(this);
      src = `${src}`;
      if (!is(taTag, dest) || taTag.call(dest) !== 'Uint8Array') throw new TypeError("Failed to execute 'encodeInto' on 'TextEncoder': parameter 2 is not of type 'Uint8Array'.");
      const b = N(OP.encodeInto, src, dest.length);
      dest.set(b);
      return { read: readOf(src, b.length), written: b.length };
    }
  }
  idl(TextEncoder, ['encoding', 'encode', 'encodeInto']);

  // Encoding streams: a TransformStream each (GenericTransformStream readable/writable).
  const streamGetters = (C) => {
    Object.defineProperty(C.prototype, 'readable', { get() { return slot(this).ts.readable; }, enumerable: true, configurable: true });
    Object.defineProperty(C.prototype, 'writable', { get() { return slot(this).ts.writable; }, enumerable: true, configurable: true });
  };
  class TextDecoderStream {
    constructor(label = 'utf-8', options = undefined) {
      const dec = new TextDecoder(label, options);
      const ts = new TransformStream({
        transform(chunk, c) {
          if (chunk === undefined) throw new TypeError("Failed to execute 'decode' on 'TextDecoderStream': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
          const s = dec.decode(chunk, { stream: true });
          if (s) c.enqueue(s);
        },
        flush(c) {
          const s = dec.decode();
          if (s) c.enqueue(s);
        },
      });
      S.set(this, { dec, ts });
    }
    get encoding() { return slot(this).dec.encoding; }
    get fatal() { return slot(this).dec.fatal; }
    get ignoreBOM() { return slot(this).dec.ignoreBOM; }
  }
  streamGetters(TextDecoderStream);
  idl(TextDecoderStream, ['encoding', 'fatal', 'ignoreBOM']);

  class TextEncoderStream {
    constructor() {
      let high = ''; // a high surrogate that ended the last chunk waits for its pair
      const ts = new TransformStream({
        transform(chunk, c) {
          let s = high + `${chunk}`;
          high = '';
          const last = s.charCodeAt(s.length - 1);
          if (last >= 0xd800 && last < 0xdc00) { high = s[s.length - 1]; s = s.slice(0, -1); }
          if (s) c.enqueue(N(OP.encode, s) ?? utf8Small(s));
        },
        flush(c) {
          if (high) c.enqueue(new Uint8Array([0xef, 0xbf, 0xbd]));
        },
      });
      S.set(this, { ts });
    }
    get encoding() { slot(this); return 'utf-8'; }
  }
  streamGetters(TextEncoderStream);
  idl(TextEncoderStream, ['encoding']);

  // document.characterSet (and its legacy aliases): the encoding the page was decoded with;
  // documents not parsed from the network (DOMParser, createHTMLDocument) are UTF-8.
  if (W.Document && W.document) {
    const characterSet = { get() { return this === W.document ? N(846) : 'UTF-8'; }, enumerable: true, configurable: true };
    for (const p of ['characterSet', 'charset', 'inputEncoding']) Object.defineProperty(W.Document.prototype, p, characterSet);
  }
  for (const C of [TextEncoder, TextDecoder, TextEncoderStream, TextDecoderStream]) Object.defineProperty(W, C.name, { value: C, writable: true, configurable: true });
})(globalThis);
