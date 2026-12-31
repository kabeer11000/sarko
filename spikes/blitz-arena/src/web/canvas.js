// Canvas 2D context (lazily evaluated by web.js as the body of function (N, OP, C)).
// State is mirrored here for getters; every change and draw call is queued as a command
// (fields joined by U+0002, commands by U+0001) and sent to Rust (src/web/canvas.rs) in one
// batch per task, or before any read.
const SEP = '\u0002';
const ctxs = new WeakMap();
// Module-private access to class-private state (set by the classes' static blocks).
let gradSpec, patSpec, pathCmds, flushIfQueued, resetCtx;
const fmt = (n) => { n = +n; return Number.isFinite(n) ? String(Math.round(n * 1e4) / 1e4) : '0'; };

class DOMMatrix {
  constructor(init) {
    let [a, b, c, d, e, f] = [1, 0, 0, 1, 0, 0];
    if (Array.isArray(init) && init.length >= 6) [a, b, c, d, e, f] = init.length === 16 ? [init[0], init[1], init[4], init[5], init[12], init[13]] : init;
    else if (init && typeof init === 'object') ({ m11: a = 1, m12: b = 0, m21: c = 0, m22: d = 1, m41: e = 0, m42: f = 0, a = a, b = b, c = c, d = d, e = e, f = f } = init);
    Object.assign(this, { a, b, c, d, e, f });
  }
  get m11() { return this.a; } get m12() { return this.b; } get m21() { return this.c; } get m22() { return this.d; } get m41() { return this.e; } get m42() { return this.f; }
  get is2D() { return true; }
  get isIdentity() { return this.a === 1 && this.b === 0 && this.c === 0 && this.d === 1 && this.e === 0 && this.f === 0; }
  multiply(init) { const t = this, m = new DOMMatrix(init); return new DOMMatrix([t.a * m.a + t.c * m.b, t.b * m.a + t.d * m.b, t.a * m.c + t.c * m.d, t.b * m.c + t.d * m.d, t.a * m.e + t.c * m.f + t.e, t.b * m.e + t.d * m.f + t.f]); }
  translate(x = 0, y = 0) { return this.multiply(new DOMMatrix([1, 0, 0, 1, x, y])); }
  scale(x = 1, y = x) { return this.multiply(new DOMMatrix([x, 0, 0, y, 0, 0])); }
  rotate(deg = 0) { const r = (deg * Math.PI) / 180, c = Math.cos(r), s = Math.sin(r); return this.multiply(new DOMMatrix([c, s, -s, c, 0, 0])); }
  inverse() { const { a, b, c, d, e, f } = this; const det = a * d - b * c; if (!det) return new DOMMatrix([NaN, NaN, NaN, NaN, NaN, NaN]); return new DOMMatrix([d / det, -b / det, -c / det, a / det, (c * f - d * e) / det, (b * e - a * f) / det]); }
  transformPoint(p) { const x = (p && p.x) || 0, y = (p && p.y) || 0; return { x: this.a * x + this.c * y + this.e, y: this.b * x + this.d * y + this.f, z: 0, w: 1 }; }
  toFloat32Array() { return new Float32Array([this.a, this.b, 0, 0, this.c, this.d, 0, 0, 0, 0, 1, 0, this.e, this.f, 0, 1]); }
  toString() { return `matrix(${this.a}, ${this.b}, ${this.c}, ${this.d}, ${this.e}, ${this.f})`; }
}

class CanvasGradient {
  #head; #stops = [];
  constructor(head) { this.#head = head; }
  addColorStop(off, color) {
    off = +off;
    if (!(off >= 0 && off <= 1)) { const e = new Error('offset out of range'); e.name = 'IndexSizeError'; throw e; }
    this.#stops.push([off, String(color)]);
  }
  #spec() { return [this.#head, ...this.#stops.slice().sort((a, b) => a[0] - b[0]).flat().map(String)].join('\u0003'); }
  static { gradSpec = (g) => g.#spec(); }
}
class CanvasPattern {
  #id; #rep;
  constructor(id, rep) { this.#id = id; this.#rep = rep; }
  setTransform() {}
  #spec() { return ['P', this.#id, this.#rep].join('\u0003'); }
  static { patSpec = (p) => p.#spec(); }
}
// A gradient's or pattern's style string for the command queue (null for other values).
const spec = (v) => (v instanceof CanvasGradient ? gradSpec(v) : v instanceof CanvasPattern ? patSpec(v) : null);

class TextMetrics {}

// CSS `font` shorthand for canvas (HTML spec: parsed like the CSS property, relative sizes
// against the default 10px... and serialized as the computed value). null if invalid, which
// the setter ignores. ponytail: em/rem/% resolve against 16px, not the canvas element's
// computed font-size; system fonts (caption, menu...) map to 13px system-ui.
const SIZE_KW = { 'xx-small': 9, 'x-small': 10, small: 13, medium: 16, large: 18, 'x-large': 24, 'xx-large': 32, 'xxx-large': 48 };
const UNIT = { px: 1, pt: 4 / 3, pc: 16, in: 96, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, em: 16, rem: 16, ex: 8, ch: 8, '%': 0.16 };
const STRETCH = ['ultra-condensed', 'extra-condensed', 'condensed', 'semi-condensed', 'semi-expanded', 'expanded', 'extra-expanded', 'ultra-expanded'];
const SYSTEM_FONTS = ['caption', 'icon', 'menu', 'message-box', 'small-caption', 'status-bar'];
function parseFont(v) {
  v = String(v).trim();
  if (SYSTEM_FONTS.includes(v.toLowerCase())) return '13px system-ui';
  let style = '', variant = '', weight = '', stretch = '', i = 0;
  const toks = v.match(/"[^"]*"|'[^']*'|[^\s,"']+|,|\s+/g) || [];
  const words = [];
  for (const t of toks) if (!/^\s+$/.test(t)) words.push(t);
  for (; i < words.length && i < 4; i++) {
    const w = words[i].toLowerCase();
    if (w === 'normal') continue;
    if (!style && (w === 'italic' || w === 'oblique')) { style = w; continue; }
    if (!variant && w === 'small-caps') { variant = w; continue; }
    if (!weight && (w === 'bold' || w === 'bolder' || w === 'lighter' || (/^\d+(\.\d+)?$/.test(w) && +w >= 1 && +w <= 1000))) { weight = /^\d/.test(w) ? String(+w) : w; continue; }
    if (!stretch && STRETCH.includes(w)) { stretch = w; continue; }
    break;
  }
  if (i >= words.length) return null;
  let sz = words[i++].toLowerCase(), lh = null;
  const slash = sz.indexOf('/');
  if (slash > 0) { lh = sz.slice(slash + 1); sz = sz.slice(0, slash); }
  let px;
  if (SIZE_KW[sz] !== undefined) px = SIZE_KW[sz];
  else if (sz === 'larger') px = 12; else if (sz === 'smaller') px = 8.33;
  else { const m = /^(\d*\.?\d+)([a-z%]*)$/.exec(sz); if (!m || (m[2] === '' && +m[1] !== 0) || UNIT[m[2] || 'px'] === undefined) return null; px = +m[1] * UNIT[m[2] || 'px']; }
  if (slash < 0 && words[i] === '/') { i++; lh = words[i++]; } else if (slash < 0 && words[i] && words[i][0] === '/') { lh = words[i++].slice(1) || words[i++]; }
  if (lh === undefined) return null;
  const fam = words.slice(i).join(' ').replace(/ ,/g, ',');
  if (!fam || /^,|,$|,,/.test(fam.replace(/\s/g, ''))) return null;
  const parts = [style, variant, weight, stretch].filter(Boolean);
  return parts.concat([(Math.round(px * 1e4) / 1e4) + 'px', fam]).join(' ');
}
const ENUMS = {
  textAlign: ['start', 'end', 'left', 'right', 'center'],
  textBaseline: ['top', 'hanging', 'middle', 'alphabetic', 'ideographic', 'bottom'],
  direction: ['ltr', 'rtl', 'inherit'],
};

// Path commands in user space; replayed into the context (where they are transformed).
class Path2D {
  #c = [];
  constructor(src) {
    if (src instanceof Path2D) this.#c = src.#c.slice();
    else if (typeof src === 'string') svgPath(this, src);
  }
  #p(...a) { this.#c.push(a.map((x, i) => (i ? fmt(x) : x)).join(SEP)); }
  moveTo(x, y) { this.#p('m', x, y); }
  lineTo(x, y) { this.#p('l', x, y); }
  quadraticCurveTo(a, b, x, y) { this.#p('q', a, b, x, y); }
  bezierCurveTo(a, b, c, d, x, y) { this.#p('c', a, b, c, d, x, y); }
  arc(x, y, r, a0, a1, ccw) { this.#p('a', x, y, r, a0, a1, ccw ? 1 : 0); }
  arcTo(x1, y1, x2, y2, r) { this.#p('at', x1, y1, x2, y2, r); }
  ellipse(x, y, rx, ry, rot, a0, a1, ccw) { this.#p('e', x, y, rx, ry, rot, a0, a1, ccw ? 1 : 0); }
  rect(x, y, w, h) { this.#p('r', x, y, w, h); }
  roundRect(x, y, w, h, r) { this.#p('rr', x, y, w, h, radius(r)); }
  closePath() { this.#c.push('z'); }
  addPath(p) { if (p instanceof Path2D) this.#c.push(...p.#c); }
  static { pathCmds = (p) => p.#c; }
}
// HTML: reading a bitmap whose origin-clean flag is false. Rust keeps the flag and refuses the
// pixels (null).
const tainted = (what, on) => new DOMException(`Failed to execute '${what}' on '${on}': ${what === 'getImageData' ? 'The canvas has been tainted by cross-origin data.' : 'Tainted canvases may not be exported.'}`, 'SecurityError');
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

// A CSS color as fillStyle gives it back, or null.
const colors = new Map([['#000000', '#000000']]);
function color(s) {
  let c = colors.get(s);
  if (c === undefined) {
    c = N(OP.canvasColor, s);
    if (colors.size > 4096) colors.clear();
    colors.set(s, c);
  }
  return c;
}

const DEFAULTS = {
  fillStyle: '#000000', strokeStyle: '#000000', lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', miterLimit: 10,
  lineDashOffset: 0, globalAlpha: 1, globalCompositeOperation: 'source-over', font: '10px sans-serif',
  textAlign: 'start', textBaseline: 'alphabetic', direction: 'inherit', shadowBlur: 0, shadowColor: 'rgba(0, 0, 0, 0)',
  shadowOffsetX: 0, shadowOffsetY: 0, imageSmoothingEnabled: true, imageSmoothingQuality: 'low', filter: 'none',
  letterSpacing: '0px', wordSpacing: '0px', fontKerning: 'auto', textRendering: 'auto',
};
// Property -> command for the ones Rust needs.
const CMD = { fillStyle: 'fs', strokeStyle: 'ss', lineWidth: 'lw', lineCap: 'lc', lineJoin: 'lj', miterLimit: 'ml', globalAlpha: 'ga', globalCompositeOperation: 'gc', font: 'font', textAlign: 'ta', textBaseline: 'tb', direction: 'dir', imageSmoothingEnabled: 'is' };

class CanvasRenderingContext2D {
  #el; #q = []; #queued = false; #s; #stack = [];
  constructor(el) {
    this.#el = el;
    this.#s = Object.assign({ m: [1, 0, 0, 1, 0, 0], dash: [] }, DEFAULTS);
    this.#push('bp');
    this.#flush();
  }
  get canvas() { return this.#el.__sarko_off || this.#el; }
  #push(...a) {
    this.#q.push(a.join(SEP));
    if (this.#q.length >= 4096) this.#flush(); // a loop that never ends its task
    else if (!this.#queued) { this.#queued = true; queueMicrotask(() => { if (this.#q.length) this.#flush(); }); }
  }
  #flush() {
    this.#queued = false;
    const el = this.#el;
    N(OP.canvasCmds, el.__sarko_id, el.width, el.height, this.#q.join('\u0001'));
    this.#q = [];
  }
  #style(v) { return typeof v === 'string' ? v : spec(v) || '#000000'; }
  #sendStyles() {
    for (const k of ['fillStyle', 'strokeStyle']) if (typeof this.#s[k] === 'object') this.#push(CMD[k], spec(this.#s[k]));
  }
  #sendAll() {
    const s = this.#s;
    this.#push('t', ...s.m.map(fmt));
    for (const k in CMD) this.#push(CMD[k], k.endsWith('Style') ? this.#style(s[k]) : String(s[k]));
    this.#push('ld', fmt(s.lineDashOffset), ...s.dash.map(fmt));
  }
  #reset() { this.#q = []; this.#s = Object.assign({ m: [1, 0, 0, 1, 0, 0], dash: [] }, DEFAULTS); this.#stack = []; }

  // state
  save() { this.#stack.push(Object.assign({}, this.#s, { m: this.#s.m.slice(), dash: this.#s.dash.slice() })); this.#push('sv'); }
  restore() { const s = this.#stack.pop(); if (!s) return; this.#s = s; this.#push('rs'); this.#sendAll(); }
  reset() { this.#reset(); N(OP.canvasReset, this.#el.__sarko_id, this.#el.width, this.#el.height); }
  getContextAttributes() { return { alpha: true, colorSpace: 'srgb', desynchronized: false, willReadFrequently: false }; }
  isContextLost() { return false; }

  // transforms
  #setM(m) { if (m.every(Number.isFinite)) { this.#s.m = m; this.#push('t', ...m.map(fmt)); } }
  setTransform(a, b, c, d, e, f) {
    if (a === undefined) return this.resetTransform();
    if (typeof a === 'object') { const m = new DOMMatrix(a); return this.#setM([m.a, m.b, m.c, m.d, m.e, m.f]); }
    this.#setM([+a, +b, +c, +d, +e, +f]);
  }
  resetTransform() { this.#setM([1, 0, 0, 1, 0, 0]); }
  transform(a, b, c, d, e, f) { const m = new DOMMatrix(this.#s.m).multiply(new DOMMatrix([+a, +b, +c, +d, +e, +f])); this.#setM([m.a, m.b, m.c, m.d, m.e, m.f]); }
  translate(x, y) { this.transform(1, 0, 0, 1, x, y); }
  scale(x, y) { this.transform(x, 0, 0, y, 0, 0); }
  rotate(r) { const c = Math.cos(r), s = Math.sin(r); this.transform(c, s, -s, c, 0, 0); }
  getTransform() { return new DOMMatrix(this.#s.m); }

  // paths
  beginPath() { this.#push('bp'); }
  closePath() { this.#push('z'); }
  moveTo(x, y) { this.#push('m', fmt(x), fmt(y)); }
  lineTo(x, y) { this.#push('l', fmt(x), fmt(y)); }
  quadraticCurveTo(a, b, x, y) { this.#push('q', fmt(a), fmt(b), fmt(x), fmt(y)); }
  bezierCurveTo(a, b, c, d, x, y) { this.#push('c', fmt(a), fmt(b), fmt(c), fmt(d), fmt(x), fmt(y)); }
  arc(x, y, r, a0, a1, ccw) { if (r < 0) { const e = new Error('negative radius'); e.name = 'IndexSizeError'; throw e; } this.#push('a', fmt(x), fmt(y), fmt(r), fmt(a0), fmt(a1), ccw ? 1 : 0); }
  arcTo(x1, y1, x2, y2, r) { this.#push('at', fmt(x1), fmt(y1), fmt(x2), fmt(y2), fmt(r)); }
  ellipse(x, y, rx, ry, rot, a0, a1, ccw) { this.#push('e', fmt(x), fmt(y), fmt(rx), fmt(ry), fmt(rot), fmt(a0), fmt(a1), ccw ? 1 : 0); }
  rect(x, y, w, h) { this.#push('r', fmt(x), fmt(y), fmt(w), fmt(h)); }
  roundRect(x, y, w, h, r) { this.#push('rr', fmt(x), fmt(y), fmt(w), fmt(h), fmt(radius(r))); }
  #path(p) { this.#push('bp'); for (const c of pathCmds(p)) this.#push(c); }

  // drawing
  fill(a, b) { this.#sendStyles(); if (a instanceof Path2D) { this.#path(a); this.#push('fi', b || 'nonzero'); } else this.#push('fi', a || 'nonzero'); }
  stroke(p) { this.#sendStyles(); if (p instanceof Path2D) this.#path(p); this.#push('st'); }
  clip(a, b) { if (a instanceof Path2D) { this.#path(a); this.#push('cl', b || 'nonzero'); } else this.#push('cl', a || 'nonzero'); }
  fillRect(x, y, w, h) { this.#sendStyles(); this.#push('fr', fmt(x), fmt(y), fmt(w), fmt(h)); }
  strokeRect(x, y, w, h) { this.#sendStyles(); this.#push('sr', fmt(x), fmt(y), fmt(w), fmt(h)); }
  clearRect(x, y, w, h) { this.#push('cr', fmt(x), fmt(y), fmt(w), fmt(h)); }
  fillText(t, x, y, mw) { this.#sendStyles(); this.#sendDir(); this.#push('ft', String(t).replace(/[\u0001-\u0003]/g, ''), fmt(x), fmt(y), mw === undefined ? -1 : fmt(mw)); }
  strokeText(t, x, y, mw) { this.#sendStyles(); this.#sendDir(); this.#push('stt', String(t).replace(/[\u0001-\u0003]/g, ''), fmt(x), fmt(y), mw === undefined ? -1 : fmt(mw)); }
  // direction "inherit": the canvas element's computed direction (ltr when detached).
  #dir() {
    const d = this.#s.direction;
    if (d !== 'inherit') return d;
    const el = this.#el;
    try { return el.isConnected && getComputedStyle(el).direction === 'rtl' ? 'rtl' : 'ltr'; } catch (e) { return 'ltr'; }
  }
  #sendDir() { if (this.#s.direction === 'inherit') this.#push('dir', this.#dir()); }
  measureText(t) {
    const v = N(OP.measureText, this.#s.font, String(t), this.#s.textAlign, this.#s.textBaseline, this.#dir());
    const k = ['width', 'actualBoundingBoxLeft', 'actualBoundingBoxRight', 'actualBoundingBoxAscent', 'actualBoundingBoxDescent', 'fontBoundingBoxAscent', 'fontBoundingBoxDescent', 'emHeightAscent', 'emHeightDescent', 'hangingBaseline', 'alphabeticBaseline', 'ideographicBaseline'];
    const m = new TextMetrics();
    k.forEach((n, i) => Object.defineProperty(m, n, { value: v[i], enumerable: true }));
    return m;
  }
  drawImage(img, ...a) {
    img = (img && img.__sarko_el) || img;
    if (!img || img.__sarko_id === undefined) return;
    if (img.tagName === 'CANVAS' || img.localName === 'canvas') { const o = ctxs.get(img); if (o && o.#q.length) o.#flush(); }
    // A negative width or height names the same rectangle from its other edge: no mirroring.
    for (const i of a.length >= 8 ? [0, 1, 4, 5] : a.length >= 4 ? [0, 1] : []) if (+a[i + 2] < 0) { a[i] = +a[i] + +a[i + 2]; a[i + 2] = -a[i + 2]; }
    let v;
    if (a.length >= 8) v = a.slice(0, 8);
    else if (a.length >= 4) v = [0, 0, -1, -1, a[0], a[1], a[2], a[3]];
    else v = [0, 0, -1, -1, a[0], a[1], -1, -1];
    this.#push('di', img.__sarko_id, ...v.map(fmt));
  }
  createLinearGradient(x0, y0, x1, y1) { return new CanvasGradient(['L', x0, y0, x1, y1].map(String).join('\u0003')); }
  createRadialGradient(x0, y0, r0, x1, y1, r1) { return new CanvasGradient(['R', x0, y0, r0, x1, y1, r1].map(String).join('\u0003')); }
  createConicGradient() { return new CanvasGradient('C'); }
  createPattern(img, rep) { img = (img && img.__sarko_el) || img; return img && img.__sarko_id !== undefined ? new CanvasPattern(img.__sarko_id, rep || 'repeat') : null; }
  createImageData(w, h) { return typeof w === 'object' ? new ImageData(w.width, w.height) : new ImageData(Math.abs(w), Math.abs(h)); }
  getImageData(x, y, w, h) {
    this.#flush();
    const el = this.#el;
    const s = N(OP.canvasRead, el.__sarko_id, el.width, el.height, x | 0, y | 0, w | 0, h | 0);
    if (s === null) throw tainted('getImageData', 'CanvasRenderingContext2D');
    return new ImageData(new Uint8ClampedArray(s.buffer), w | 0, h | 0);
  }
  putImageData(d, x, y) {
    this.#flush();
    const el = this.#el;
    N(OP.canvasPut, el.__sarko_id, el.width, el.height, x | 0, y | 0, d.width, d.height, d.data);
  }
  isPointInPath(a, b, c) {
    // ponytail: the Path2D form is not supported (answers false).
    if (a instanceof Path2D) return false;
    this.#flush();
    const el = this.#el;
    return N(OP.pointInPath, el.__sarko_id, el.width, el.height, +a, +b, c || 'nonzero');
  }
  isPointInStroke() { return false; }
  setLineDash(v) { if (!Array.isArray(v) || v.some((x) => !(x >= 0))) return; const d = v.length % 2 ? v.concat(v) : v.slice(); this.#s.dash = d; this.#push('ld', fmt(this.#s.lineDashOffset), ...d.map(fmt)); }
  getLineDash() { return this.#s.dash.slice(); }
  drawFocusIfNeeded() {}
  scrollPathIntoView() {}
  static {
    flushIfQueued = (c) => { if (c.#q.length) c.#flush(); };
    resetCtx = (c) => c.#reset();
    for (const k in DEFAULTS) {
      Object.defineProperty(this.prototype, k, {
        get() { return this.#s[k]; },
        set(v) {
          if (k.endsWith('Style') && typeof v !== 'string' && !(v instanceof CanvasGradient || v instanceof CanvasPattern)) v = String(v);
          if ((k === 'lineWidth' || k === 'miterLimit') && !(+v > 0)) return;
          if (k === 'globalAlpha' && !(+v >= 0 && +v <= 1)) return;
          if (k === 'font') { v = parseFont(v); if (v === null) return; }
          if (ENUMS[k] && !ENUMS[k].includes(String(v))) return;
          if (typeof DEFAULTS[k] === 'boolean') v = !!v;
          if (k === 'shadowColor') v = String(v);
          if ((k.endsWith('Style') || k === 'shadowColor') && typeof v === 'string') {
            if (/^currentcolor$/i.test(v)) v = this.#el.isConnected ? getComputedStyle(this.#el).color : '#000000';
            if ((v = color(v)) === null) return;
          }
          this.#s[k] = typeof DEFAULTS[k] === 'number' ? +v : v;
          if (k === 'lineDashOffset') this.#push('ld', fmt(v), ...this.#s.dash.map(fmt));
          else if (CMD[k]) this.#push(CMD[k], k.endsWith('Style') ? this.#style(v) : String(v));
        },
        configurable: true,
      });
    }
  }
}

function context(el) {
  let c = ctxs.get(el);
  if (!c) { c = new CanvasRenderingContext2D(el); ctxs.set(el, c); }
  return c;
}
function dataUrl(el, type, what = 'toDataURL') {
  const c = ctxs.get(el);
  if (c) flushIfQueued(c);
  // ponytail: always PNG (image/jpeg and image/webp requests get PNG too).
  const url = N(OP.canvasUrl, el.__sarko_id, el.width, el.height);
  if (url === null) throw tainted(what, 'HTMLCanvasElement');
  return url;
}
function resized(el) {
  const c = ctxs.get(el);
  if (!c) return;
  resetCtx(c);
  N(OP.canvasReset, el.__sarko_id, el.width, el.height);
}
return { context, dataUrl, resized, Path2D, CanvasRenderingContext2D, ImageData, CanvasGradient, CanvasPattern, TextMetrics, DOMMatrix };
