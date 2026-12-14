// TextEncoder / TextDecoder (WHATWG Encoding: utf-8, utf-16le/be, windows-1252; fatal mode,
// streaming, BOM handling). Shared by pages (before webstd/dom.js) and workers (before
// web/worker.js): one implementation. Uses the page's native UTF-8 fast path when present.
(function (W) {
  const lone = (s) => String(s).replace(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(^|[^\uD800-\uDBFF])[\uDC00-\uDFFF]/g, (m) => m.replace(/[\uD800-\uDFFF]/, '\uFFFD'));
  Object.defineProperty(W, '__sarko_usv', { value: lone }); // for webstd/dom.js (URL)
  const LABELS = { 'utf-8': ['unicode-1-1-utf-8', 'unicode11utf8', 'unicode20utf8', 'utf-8', 'utf8', 'x-unicode20utf8'], 'utf-16le': ['csunicode', 'iso-10646-ucs-2', 'ucs-2', 'unicode', 'unicodefeff', 'utf-16', 'utf-16le'],
    'utf-16be': ['unicodefffe', 'utf-16be'], 'windows-1252': ['ansi_x3.4-1968', 'ascii', 'cp1252', 'cp819', 'csisolatin1', 'ibm819', 'iso-8859-1', 'iso-ir-100', 'iso8859-1', 'iso88591', 'iso_8859-1', 'iso_8859-1:1987', 'l1', 'latin1', 'us-ascii', 'windows-1252', 'x-cp1252'] };
  // Encoding "get an encoding": strip leading/trailing ASCII whitespace only (not \v or U+00A0).
  const encodingOf = (label) => { label = String(label).replace(/^[\t\n\f\r ]+|[\t\n\f\r ]+$/g, '').toLowerCase(); for (const [k, v] of Object.entries(LABELS)) if (v.includes(label)) return k; return null; };
  const W1252 = [0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039, 0x152, 0x8d, 0x17d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x2dc, 0x2122, 0x161, 0x203a, 0x153, 0x9d, 0x17e, 0x178];
  const bytesOf = (b) => (b === undefined ? new Uint8Array(0) : b instanceof ArrayBuffer ? new Uint8Array(b) : ArrayBuffer.isView(b) ? new Uint8Array(b.buffer, b.byteOffset, b.byteLength) : (() => { throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'."); })());
  function utf8Encode(s) {
    s = String(s);
    const out = new Uint8Array(s.length * 3);
    let n = 0;
    for (let i = 0; i < s.length; i++) {
      let c = s.charCodeAt(i);
      if (c >= 0xd800 && c <= 0xdfff) {
        const d = s.charCodeAt(i + 1);
        if (c < 0xdc00 && d >= 0xdc00 && d <= 0xdfff) { c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00); i++; } else c = 0xfffd;
      }
      if (c < 0x80) out[n++] = c;
      else if (c < 0x800) { out[n++] = 0xc0 | (c >> 6); out[n++] = 0x80 | (c & 63); }
      else if (c < 0x10000) { out[n++] = 0xe0 | (c >> 12); out[n++] = 0x80 | ((c >> 6) & 63); out[n++] = 0x80 | (c & 63); }
      else { out[n++] = 0xf0 | (c >> 18); out[n++] = 0x80 | ((c >> 12) & 63); out[n++] = 0x80 | ((c >> 6) & 63); out[n++] = 0x80 | (c & 63); }
    }
    return out.slice(0, n);
  }
  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(s) { return utf8Encode(s === undefined ? '' : s); }
    encodeInto(s, dest) {
      s = String(s);
      let read = 0, written = 0;
      for (let i = 0; i < s.length; i++) {
        const pair = s.charCodeAt(i) >= 0xd800 && s.charCodeAt(i) < 0xdc00 && s.charCodeAt(i + 1) >= 0xdc00 && s.charCodeAt(i + 1) <= 0xdfff;
        const b = utf8Encode(pair ? s.slice(i, i + 2) : s[i]);
        if (written + b.length > dest.length) break;
        dest.set(b, written);
        written += b.length;
        read += pair ? 2 : 1;
        if (pair) i++;
      }
      return { read, written };
    }
  }
  // UTF-8 decoder with the WHATWG error handling (maximal subparts become U+FFFD).
  function utf8Decode(b, st, fatal, flush) {
    let s = '';
    let i = 0;
    const bytes = st.pending.length ? Uint8Array.from([...st.pending, ...b]) : b;
    st.pending = [];
    const bad = () => { if (fatal) throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid for encoding utf-8"); s += '\uFFFD'; };
    while (i < bytes.length) {
      const c = bytes[i];
      if (c < 0x80) { s += String.fromCharCode(c); i++; continue; }
      let need = 0, cp = 0, lo = 0x80, hi = 0xbf;
      if (c >= 0xc2 && c <= 0xdf) { need = 1; cp = c & 0x1f; }
      else if (c >= 0xe0 && c <= 0xef) { need = 2; cp = c & 0xf; if (c === 0xe0) lo = 0xa0; if (c === 0xed) hi = 0x9f; }
      else if (c >= 0xf0 && c <= 0xf4) { need = 3; cp = c & 7; if (c === 0xf0) lo = 0x90; if (c === 0xf4) hi = 0x8f; }
      else { bad(); i++; continue; }
      let j = 1;
      for (; j <= need; j++) {
        if (i + j >= bytes.length) break;
        const d = bytes[i + j];
        if (d < (j === 1 ? lo : 0x80) || d > (j === 1 ? hi : 0xbf)) break;
        cp = (cp << 6) | (d & 63);
      }
      if (j > need) { s += String.fromCodePoint(cp); i += need + 1; continue; }
      if (i + j >= bytes.length && !flush) { st.pending = Array.from(bytes.subarray(i)); break; }
      bad();
      i += j;
    }
    return s;
  }
  class TextDecoder {
    constructor(label, opts) {
      const enc = encodingOf(label === undefined ? 'utf-8' : label);
      if (!enc) throw new RangeError("Failed to construct 'TextDecoder': The encoding label provided ('" + label + "') is invalid.");
      Object.defineProperty(this, '__s', { value: { enc, fatal: !!(opts && opts.fatal), ignoreBOM: !!(opts && opts.ignoreBOM), pending: [], bomSeen: false } });
    }
    get encoding() { return this.__s.enc; }
    get fatal() { return this.__s.fatal; }
    get ignoreBOM() { return this.__s.ignoreBOM; }
    decode(buf, opts) {
      const st = this.__s, stream = !!(opts && opts.stream);
      let b = bytesOf(buf);
      let out = '';
      // Native fast path (platform.js op 51, from_utf8_lossy: same U+FFFD rules) for whole,
      // non-fatal buffers; the JS decoder handles fatal mode and streamed chunks.
      if (st.enc === 'utf-8' && !st.fatal && !stream && !st.pending.length && globalThis.__sarko_utf8) out = globalThis.__sarko_utf8(b);
      else if (st.enc === 'utf-8') out = utf8Decode(b, st, st.fatal, !stream);
      else if (st.enc === 'windows-1252') { for (const c of b) out += String.fromCharCode(c >= 0x80 && c < 0xa0 ? W1252[c - 0x80] : c); }
      else {
        const be = st.enc === 'utf-16be';
        if (st.pending.length) { b = Uint8Array.from([...st.pending, ...b]); st.pending = []; }
        const n = b.length & ~1;
        out = st.hi || '';
        st.hi = '';
        for (let i = 0; i < n; i += 2) out += String.fromCharCode(be ? (b[i] << 8) | b[i + 1] : b[i] | (b[i + 1] << 8));
        // A high surrogate at the end of a streamed chunk waits for its pair.
        if (stream && /[\uD800-\uDBFF]$/.test(out)) { st.hi = out.slice(-1); out = out.slice(0, -1); }
        if (n < b.length) { if (stream) st.pending = [b[n]]; else { if (st.fatal) throw new TypeError('The encoded data was not valid for encoding ' + st.enc); out += '\uFFFD'; } }
        if (st.fatal && out !== lone(out)) throw new TypeError('The encoded data was not valid for encoding ' + st.enc);
        out = lone(out);
      }
      if (!st.bomSeen && out.length) { st.bomSeen = true; if (!st.ignoreBOM && out.charCodeAt(0) === 0xfeff) out = out.slice(1); }
      if (!stream) { st.bomSeen = false; st.pending = []; st.hi = ''; }
      return out;
    }
  }
  Object.assign(W, { TextEncoder, TextDecoder });
})(globalThis);
