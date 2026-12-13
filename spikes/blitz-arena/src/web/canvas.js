// Canvas 2D context (lazily evaluated by web.js as the body of function (N, OP, C)).
// State is mirrored here for getters; every change and draw call is queued as a command
// (fields joined by U+0002, commands by U+0001) and sent to Rust (src/web/canvas.rs) in one
// batch per task, or before any read.
const SEP = '\u0002';
const ctxs = new WeakMap();
const fmt = (n) => { n = +n; return Number.isFinite(n) ? String(Math.round(n * 1e4) / 1e4) : '0'; };

class DOMMatrix {
  constructor(init) {
    let [a, b, c, d, e, f] = [1, 0, 0, 1, 0, 0];
    if (Array.isArray(init) && init.length >= 6) [a, b, c, d, e, f] = init.length === 16 ? [init[0], init[1], init[4], init[5], init[12], init[13]] : init;
    else if (init && typeof init === 'object') ({ a = 1, b = 0, c = 0, d = 1, e = 0, f = 0 } = init);
    Object.assign(this, { a, b, c, d, e, f });
  }
  get m11() { return this.a; } get m12() { return this.b; } get m21() { return this.c; } get m22() { return this.d; } get m41() { return this.e; } get m42() { return this.f; }
  get is2D() { return true; }
  get isIdentity() { return this.a === 1 && this.b === 0 && this.c === 0 && this.d === 1 && this.e === 0 && this.f === 0; }
  multiply(m) { const t = this; return new DOMMatrix([t.a * m.a + t.c * m.b, t.b * m.a + t.d * m.b, t.a * m.c + t.c * m.d, t.b * m.c + t.d * m.d, t.a * m.e + t.c * m.f + t.e, t.b * m.e + t.d * m.f + t.f]); }
  translate(x = 0, y = 0) { return this.multiply(new DOMMatrix([1, 0, 0, 1, x, y])); }
  scale(x = 1, y = x) { return this.multiply(new DOMMatrix([x, 0, 0, y, 0, 0])); }
  rotate(deg = 0) { const r = (deg * Math.PI) / 180, c = Math.cos(r), s = Math.sin(r); return this.multiply(new DOMMatrix([c, s, -s, c, 0, 0])); }
  inverse() { const { a, b, c, d, e, f } = this; const det = a * d - b * c; if (!det) return new DOMMatrix([NaN, NaN, NaN, NaN, NaN, NaN]); return new DOMMatrix([d / det, -b / det, -c / det, a / det, (c * f - d * e) / det, (b * e - a * f) / det]); }
  transformPoint(p) { const x = (p && p.x) || 0, y = (p && p.y) || 0; return { x: this.a * x + this.c * y + this.e, y: this.b * x + this.d * y + this.f, z: 0, w: 1 }; }
  toFloat32Array() { return new Float32Array([this.a, this.b, 0, 0, this.c, this.d, 0, 0, 0, 0, 1, 0, this.e, this.f, 0, 1]); }
  toString() { return `matrix(${this.a}, ${this.b}, ${this.c}, ${this.d}, ${this.e}, ${this.f})`; }
}

class CanvasGradient {
  constructor(head) { this._head = head; this._stops = []; }
  addColorStop(off, color) {
    off = +off;
    if (!(off >= 0 && off <= 1)) { const e = new Error('offset out of range'); e.name = 'IndexSizeError'; throw e; }
    this._stops.push([off, String(color)]);
  }
  _spec() { return [this._head, ...this._stops.slice().sort((a, b) => a[0] - b[0]).flat().map(String)].join('\u0003'); }
}
class CanvasPattern { constructor(id, rep) { this._id = id; this._rep = rep; } setTransform() {} _spec() { return ['P', this._id, this._rep].join('\u0003'); } }

class ImageData {
  constructor(a, b, c) {
    if (typeof a === 'number') { this.width = a | 0; this.height = b | 0; this.data = new Uint8ClampedArray(this.width * this.height * 4); }
    else { this.data = a; this.width = b | 0; this.height = c === undefined ? (a.length / 4 / b) | 0 : c | 0; }
    this.colorSpace = 'srgb';
  }
}
class TextMetrics {}

// Path commands in user space; replayed into the context (where they are transformed).
class Path2D {
  constructor(src) {
    this._c = [];
    if (src instanceof Path2D) this._c = src._c.slice();
    else if (typeof src === 'string') svgPath(this, src);
  }
  _p(...a) { this._c.push(a.map((x, i) => (i ? fmt(x) : x)).join(SEP)); }
  moveTo(x, y) { this._p('m', x, y); }
  lineTo(x, y) { this._p('l', x, y); }
  quadraticCurveTo(a, b, x, y) { this._p('q', a, b, x, y); }
  bezierCurveTo(a, b, c, d, x, y) { this._p('c', a, b, c, d, x, y); }
  arc(x, y, r, a0, a1, ccw) { this._p('a', x, y, r, a0, a1, ccw ? 1 : 0); }
  arcTo(x1, y1, x2, y2, r) { this._p('at', x1, y1, x2, y2, r); }
  ellipse(x, y, rx, ry, rot, a0, a1, ccw) { this._p('e', x, y, rx, ry, rot, a0, a1, ccw ? 1 : 0); }
  rect(x, y, w, h) { this._p('r', x, y, w, h); }
  roundRect(x, y, w, h, r) { this._p('rr', x, y, w, h, radius(r)); }
  closePath() { this._c.push('z'); }
  addPath(p) { if (p && p._c) this._c.push(...p._c); }
}
const radius = (r) => (Array.isArray(r) ? +(typeof r[0] === 'object' ? r[0].x : r[0]) || 0 : typeof r === 'object' && r ? +r.x || 0 : +r || 0);

// SVG path data. ponytail: arcs (A) become straight lines to their end point.
function svgPath(p, d) {
  const toks = String(d).match(/[a-zA-Z]|[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/g) || [];
  let i = 0, cmd = '', x = 0, y = 0, sx = 0, sy = 0, cx = 0, cy = 0, prev = '';
  const num = () => +toks[i++];
  while (i < toks.length) {
    if (/[a-zA-Z]/.test(toks[i])) cmd = toks[i++];
    const rel = cmd === cmd.toLowerCase(), C = cmd.toUpperCase();
    const ox = rel ? x : 0, oy = rel ? y : 0;
    if (C === 'Z') { p.closePath(); x = sx; y = sy; prev = 'Z'; continue; }
    if (i >= toks.length || /[a-zA-Z]/.test(toks[i])) { i++; continue; }
    switch (C) {
      case 'M': x = ox + num(); y = oy + num(); sx = x; sy = y; p.moveTo(x, y); cmd = rel ? 'l' : 'L'; break;
      case 'L': x = ox + num(); y = oy + num(); p.lineTo(x, y); break;
      case 'H': x = ox + num(); p.lineTo(x, y); break;
      case 'V': y = (rel ? y : 0) + num(); p.lineTo(x, y); break;
      case 'C': { const a = ox + num(), b = oy + num(); cx = ox + num(); cy = oy + num(); x = ox + num(); y = oy + num(); p.bezierCurveTo(a, b, cx, cy, x, y); break; }
      case 'S': { const a = 'CS'.includes(prev) ? 2 * x - cx : x, b = 'CS'.includes(prev) ? 2 * y - cy : y; cx = ox + num(); cy = oy + num(); x = ox + num(); y = oy + num(); p.bezierCurveTo(a, b, cx, cy, x, y); break; }
      case 'Q': cx = ox + num(); cy = oy + num(); x = ox + num(); y = oy + num(); p.quadraticCurveTo(cx, cy, x, y); break;
      case 'T': cx = 'QT'.includes(prev) ? 2 * x - cx : x; cy = 'QT'.includes(prev) ? 2 * y - cy : y; x = ox + num(); y = oy + num(); p.quadraticCurveTo(cx, cy, x, y); break;
      case 'A': i += 5; x = ox + num(); y = oy + num(); p.lineTo(x, y); break;
      default: i++;
    }
    prev = C;
  }
}

const DEFAULTS = {
  fillStyle: '#000000', strokeStyle: '#000000', lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', miterLimit: 10,
  lineDashOffset: 0, globalAlpha: 1, globalCompositeOperation: 'source-over', font: '10px sans-serif',
  textAlign: 'start', textBaseline: 'alphabetic', direction: 'inherit', shadowBlur: 0, shadowColor: 'rgba(0, 0, 0, 0)',
  shadowOffsetX: 0, shadowOffsetY: 0, imageSmoothingEnabled: true, imageSmoothingQuality: 'low', filter: 'none',
  letterSpacing: '0px', wordSpacing: '0px', fontKerning: 'auto', textRendering: 'auto',
};
// Property -> command for the ones Rust needs.
const CMD = { fillStyle: 'fs', strokeStyle: 'ss', lineWidth: 'lw', lineCap: 'lc', lineJoin: 'lj', miterLimit: 'ml', globalAlpha: 'ga', globalCompositeOperation: 'gc', font: 'font', textAlign: 'ta', textBaseline: 'tb' };

class CanvasRenderingContext2D {
  constructor(el) {
    Object.defineProperty(this, 'canvas', { value: el, enumerable: true });
    this._q = [];
    this._queued = false;
    this._s = Object.assign({ m: [1, 0, 0, 1, 0, 0], dash: [] }, DEFAULTS);
    this._stack = [];
    this._push('bp');
    this._flush();
  }
  _push(...a) {
    this._q.push(a.join(SEP));
    if (!this._queued) { this._queued = true; queueMicrotask(() => this._flush()); }
  }
  _flush() {
    this._queued = false;
    const el = this.canvas;
    N(OP.canvasCmds, el.__id, el.width, el.height, this._q.join('\u0001'));
    this._q = [];
  }
  _style(v) { return typeof v === 'string' ? v : v && v._spec ? v._spec() : '#000000'; }
  _sendStyles() {
    for (const k of ['fillStyle', 'strokeStyle']) if (typeof this._s[k] === 'object') this._push(CMD[k], this._s[k]._spec());
  }
  _sendAll() {
    const s = this._s;
    this._push('t', ...s.m.map(fmt));
    for (const k in CMD) this._push(CMD[k], k.endsWith('Style') ? this._style(s[k]) : String(s[k]));
    this._push('ld', fmt(s.lineDashOffset), ...s.dash.map(fmt));
  }
  _reset() { this._q = []; this._s = Object.assign({ m: [1, 0, 0, 1, 0, 0], dash: [] }, DEFAULTS); this._stack = []; }

  // state
  save() { this._stack.push(Object.assign({}, this._s, { m: this._s.m.slice(), dash: this._s.dash.slice() })); this._push('sv'); }
  restore() { const s = this._stack.pop(); if (!s) return; this._s = s; this._push('rs'); this._sendAll(); }
  reset() { this._reset(); N(OP.canvasReset, this.canvas.__id, this.canvas.width, this.canvas.height); }
  getContextAttributes() { return { alpha: true, colorSpace: 'srgb', desynchronized: false, willReadFrequently: false }; }
  isContextLost() { return false; }

  // transforms
  _setM(m) { if (m.every(Number.isFinite)) { this._s.m = m; this._push('t', ...m.map(fmt)); } }
  setTransform(a, b, c, d, e, f) {
    if (a === undefined) return this.resetTransform();
    if (typeof a === 'object') { const m = new DOMMatrix(a); return this._setM([m.a, m.b, m.c, m.d, m.e, m.f]); }
    this._setM([+a, +b, +c, +d, +e, +f]);
  }
  resetTransform() { this._setM([1, 0, 0, 1, 0, 0]); }
  transform(a, b, c, d, e, f) { const m = new DOMMatrix(this._s.m).multiply(new DOMMatrix([+a, +b, +c, +d, +e, +f])); this._setM([m.a, m.b, m.c, m.d, m.e, m.f]); }
  translate(x, y) { this.transform(1, 0, 0, 1, x, y); }
  scale(x, y) { this.transform(x, 0, 0, y, 0, 0); }
  rotate(r) { const c = Math.cos(r), s = Math.sin(r); this.transform(c, s, -s, c, 0, 0); }
  getTransform() { return new DOMMatrix(this._s.m); }

  // paths
  beginPath() { this._push('bp'); }
  closePath() { this._push('z'); }
  moveTo(x, y) { this._push('m', fmt(x), fmt(y)); }
  lineTo(x, y) { this._push('l', fmt(x), fmt(y)); }
  quadraticCurveTo(a, b, x, y) { this._push('q', fmt(a), fmt(b), fmt(x), fmt(y)); }
  bezierCurveTo(a, b, c, d, x, y) { this._push('c', fmt(a), fmt(b), fmt(c), fmt(d), fmt(x), fmt(y)); }
  arc(x, y, r, a0, a1, ccw) { if (r < 0) { const e = new Error('negative radius'); e.name = 'IndexSizeError'; throw e; } this._push('a', fmt(x), fmt(y), fmt(r), fmt(a0), fmt(a1), ccw ? 1 : 0); }
  arcTo(x1, y1, x2, y2, r) { this._push('at', fmt(x1), fmt(y1), fmt(x2), fmt(y2), fmt(r)); }
  ellipse(x, y, rx, ry, rot, a0, a1, ccw) { this._push('e', fmt(x), fmt(y), fmt(rx), fmt(ry), fmt(rot), fmt(a0), fmt(a1), ccw ? 1 : 0); }
  rect(x, y, w, h) { this._push('r', fmt(x), fmt(y), fmt(w), fmt(h)); }
  roundRect(x, y, w, h, r) { this._push('rr', fmt(x), fmt(y), fmt(w), fmt(h), fmt(radius(r))); }
  _path(p) { this._push('bp'); for (const c of p._c) this._push(c); }

  // drawing
  fill(a, b) { this._sendStyles(); if (a instanceof Path2D) { this._path(a); this._push('fi', b || 'nonzero'); } else this._push('fi', a || 'nonzero'); }
  stroke(p) { this._sendStyles(); if (p instanceof Path2D) this._path(p); this._push('st'); }
  clip(a, b) { if (a instanceof Path2D) { this._path(a); this._push('cl', b || 'nonzero'); } else this._push('cl', a || 'nonzero'); }
  fillRect(x, y, w, h) { this._sendStyles(); this._push('fr', fmt(x), fmt(y), fmt(w), fmt(h)); }
  strokeRect(x, y, w, h) { this._sendStyles(); this._push('sr', fmt(x), fmt(y), fmt(w), fmt(h)); }
  clearRect(x, y, w, h) { this._push('cr', fmt(x), fmt(y), fmt(w), fmt(h)); }
  fillText(t, x, y, mw) { this._sendStyles(); this._push('ft', String(t).replace(/[\u0001-\u0003]/g, ''), fmt(x), fmt(y), mw === undefined ? -1 : fmt(mw)); }
  strokeText(t, x, y, mw) { this._sendStyles(); this._push('stt', String(t).replace(/[\u0001-\u0003]/g, ''), fmt(x), fmt(y), mw === undefined ? -1 : fmt(mw)); }
  measureText(t) {
    const [w, a, d] = N(OP.measureText, this._s.font, String(t));
    return Object.assign(new TextMetrics(), { width: w, actualBoundingBoxLeft: 0, actualBoundingBoxRight: w, actualBoundingBoxAscent: a, actualBoundingBoxDescent: d, fontBoundingBoxAscent: a, fontBoundingBoxDescent: d, emHeightAscent: a, emHeightDescent: d, alphabeticBaseline: 0, hangingBaseline: a * 0.8, ideographicBaseline: -d });
  }
  drawImage(img, ...a) {
    if (!img || img.__id === undefined) return;
    if (img.tagName === 'CANVAS' || img.localName === 'canvas') { const o = ctxs.get(img); if (o && o._q.length) o._flush(); }
    let v;
    if (a.length >= 8) v = a.slice(0, 8);
    else if (a.length >= 4) v = [0, 0, -1, -1, a[0], a[1], a[2], a[3]];
    else v = [0, 0, -1, -1, a[0], a[1], -1, -1];
    this._push('di', img.__id, ...v.map(fmt));
  }
  createLinearGradient(x0, y0, x1, y1) { return new CanvasGradient(['L', x0, y0, x1, y1].map(String).join('\u0003')); }
  createRadialGradient(x0, y0, r0, x1, y1, r1) { return new CanvasGradient(['R', x0, y0, r0, x1, y1, r1].map(String).join('\u0003')); }
  createConicGradient() { return new CanvasGradient('C'); }
  createPattern(img, rep) { return img && img.__id !== undefined ? new CanvasPattern(img.__id, rep || 'repeat') : null; }
  createImageData(w, h) { return typeof w === 'object' ? new ImageData(w.width, w.height) : new ImageData(Math.abs(w), Math.abs(h)); }
  getImageData(x, y, w, h) {
    this._flush();
    const el = this.canvas;
    const s = N(OP.canvasRead, el.__id, el.width, el.height, x | 0, y | 0, w | 0, h | 0);
    return new ImageData(new Uint8ClampedArray(C.unbin(s).buffer), w | 0, h | 0);
  }
  putImageData(d, x, y) {
    this._flush();
    const el = this.canvas;
    N(OP.canvasPut, el.__id, el.width, el.height, x | 0, y | 0, d.width, d.height, C.bin(new Uint8Array(d.data.buffer, d.data.byteOffset, d.data.byteLength)));
  }
  isPointInPath(a, b, c) {
    // ponytail: the Path2D form is not supported (answers false).
    if (a instanceof Path2D) return false;
    this._flush();
    const el = this.canvas;
    return N(OP.pointInPath, el.__id, el.width, el.height, +a, +b, c || 'nonzero');
  }
  isPointInStroke() { return false; }
  setLineDash(v) { if (!Array.isArray(v) || v.some((x) => !(x >= 0))) return; const d = v.length % 2 ? v.concat(v) : v.slice(); this._s.dash = d; this._push('ld', fmt(this._s.lineDashOffset), ...d.map(fmt)); }
  getLineDash() { return this._s.dash.slice(); }
  drawFocusIfNeeded() {}
  scrollPathIntoView() {}
}
for (const k in DEFAULTS) {
  Object.defineProperty(CanvasRenderingContext2D.prototype, k, {
    get() { return this._s[k]; },
    set(v) {
      if (k.endsWith('Style') && typeof v !== 'string' && !(v instanceof CanvasGradient || v instanceof CanvasPattern)) v = String(v);
      if ((k === 'lineWidth' || k === 'miterLimit') && !(+v > 0)) return;
      if (k === 'globalAlpha' && !(+v >= 0 && +v <= 1)) return;
      this._s[k] = typeof DEFAULTS[k] === 'number' ? +v : v;
      if (k === 'lineDashOffset') this._push('ld', fmt(v), ...this._s.dash.map(fmt));
      else if (CMD[k]) this._push(CMD[k], k.endsWith('Style') ? this._style(v) : String(v));
    },
    configurable: true,
  });
}

function context(el) {
  let c = ctxs.get(el);
  if (!c) { c = new CanvasRenderingContext2D(el); ctxs.set(el, c); }
  return c;
}
function dataUrl(el, type) {
  const c = ctxs.get(el);
  if (c && c._q.length) c._flush();
  // ponytail: always PNG (image/jpeg and image/webp requests get PNG too).
  return N(OP.canvasUrl, el.__id, el.width, el.height);
}
function resized(el) {
  const c = ctxs.get(el);
  if (!c) return;
  c._reset();
  N(OP.canvasReset, el.__id, el.width, el.height);
}
return { context, dataUrl, resized, Path2D, CanvasRenderingContext2D, ImageData, CanvasGradient, CanvasPattern, TextMetrics, DOMMatrix };
