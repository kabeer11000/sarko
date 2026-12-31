// WebGL 1 and 2 (src/gpu/gl; specs: https://registry.khronos.org/webgl/specs/latest/). Body of
// function (N, OP), evaluated on first getContext('webgl'|'webgl2'); returns { context, classes }.
// Thin bindings: argument conversion (overloads, typed arrays, object wrappers) and result
// shaping. Every GL call is one native call (OP.gl, entry point number from gl/api.rs NAMES);
// validation and state live in Rust.
'use strict';
const g = globalThis;
const [names, k1, k2] = N(OP.glNames).split('|');
const F = {};
names.split(',').forEach((n, i) => { F[n] = i; });
const table = (s) => Object.fromEntries(s.split(',').map((kv) => { const [n, v] = kv.split(':'); return [n, +v]; }));
const K1 = table(k1);
const K2 = Object.assign({}, K1, table(k2), { TIMEOUT_IGNORED: -1 });
const K = K2;
const ID = Symbol('gl id'), CTX = Symbol('gl context'), GEN = Symbol('gl generation'), LOC = Symbol('gl location');
// The context owning each canvas (getContext returns it again; other context kinds are refused).
const owners = new WeakMap();
// Context state lives in a private field (Slot below); st() reaches it.
const TOKEN = {};
let st;
// An object argument of another context: the call reports INVALID_OPERATION and does nothing.
const FOREIGN = -(2 ** 53);
const illegal = () => { throw new TypeError('Illegal constructor'); };
let making = false;
const make = (C, props) => { making = true; try { return Object.assign(new C(), props); } finally { making = false; } };

class WebGLObject { constructor() { if (!making) illegal(); } }
const kinds = ['WebGLBuffer', 'WebGLFramebuffer', 'WebGLProgram', 'WebGLRenderbuffer', 'WebGLShader', 'WebGLTexture', 'WebGLVertexArrayObject', 'WebGLSampler', 'WebGLQuery', 'WebGLSync', 'WebGLTransformFeedback'];
const classes = { WebGLObject };
for (const n of kinds) classes[n] = { [n]: class extends WebGLObject {} }[n];
classes.WebGLVertexArrayObjectOES = { WebGLVertexArrayObjectOES: class extends WebGLObject {} }.WebGLVertexArrayObjectOES;
class WebGLUniformLocation { constructor() { if (!making) illegal(); } }
class WebGLActiveInfo { constructor() { if (!making) illegal(); } }
class WebGLShaderPrecisionFormat { constructor() { if (!making) illegal(); } }
class WebGLContextEvent extends Event {
  constructor(type, init = {}) { super(type, init); this.statusMessage = init.statusMessage || ''; }
}
Object.assign(classes, { WebGLUniformLocation, WebGLActiveInfo, WebGLShaderPrecisionFormat, WebGLContextEvent });
const C = classes;

// getParameter results that are arrays or objects.
const F32 = new Set([K.ALIASED_LINE_WIDTH_RANGE, K.ALIASED_POINT_SIZE_RANGE, K.BLEND_COLOR, K.COLOR_CLEAR_VALUE, K.DEPTH_RANGE]);
const I32 = new Set([K.MAX_VIEWPORT_DIMS, K.SCISSOR_BOX, K.VIEWPORT]);
const OBJ = new Map([
  [K.ARRAY_BUFFER_BINDING, 'WebGLBuffer'], [K.ELEMENT_ARRAY_BUFFER_BINDING, 'WebGLBuffer'], [K.CURRENT_PROGRAM, 'WebGLProgram'],
  [K.FRAMEBUFFER_BINDING, 'WebGLFramebuffer'], [K.READ_FRAMEBUFFER_BINDING, 'WebGLFramebuffer'], [K.RENDERBUFFER_BINDING, 'WebGLRenderbuffer'],
  [K.TEXTURE_BINDING_2D, 'WebGLTexture'], [K.TEXTURE_BINDING_CUBE_MAP, 'WebGLTexture'], [K.TEXTURE_BINDING_3D, 'WebGLTexture'], [K.TEXTURE_BINDING_2D_ARRAY, 'WebGLTexture'],
  [K.VERTEX_ARRAY_BINDING, 'WebGLVertexArrayObject'], [0x85B5, 'WebGLVertexArrayObject'], [K.SAMPLER_BINDING, 'WebGLSampler'],
  [K.COPY_READ_BUFFER_BINDING, 'WebGLBuffer'], [K.COPY_WRITE_BUFFER_BINDING, 'WebGLBuffer'], [K.PIXEL_PACK_BUFFER_BINDING, 'WebGLBuffer'],
  [K.PIXEL_UNPACK_BUFFER_BINDING, 'WebGLBuffer'], [K.UNIFORM_BUFFER_BINDING, 'WebGLBuffer'], [K.TRANSFORM_FEEDBACK_BUFFER_BINDING, 'WebGLBuffer'],
]);
// Typed array kinds a pixel/data type accepts.
const VIEW = {
  [K.UNSIGNED_BYTE]: [Uint8Array, Uint8ClampedArray], [K.BYTE]: [Int8Array], [K.UNSIGNED_SHORT]: [Uint16Array], [K.SHORT]: [Int16Array],
  [K.UNSIGNED_SHORT_5_6_5]: [Uint16Array], [K.UNSIGNED_SHORT_4_4_4_4]: [Uint16Array], [K.UNSIGNED_SHORT_5_5_5_1]: [Uint16Array],
  [K.UNSIGNED_INT]: [Uint32Array], [K.INT]: [Int32Array], [K.FLOAT]: [Float32Array], [K.HALF_FLOAT]: [Uint16Array], 0x8D61: [Uint16Array],
  [K.UNSIGNED_INT_2_10_10_10_REV]: [Uint32Array], [K.UNSIGNED_INT_10F_11F_11F_REV]: [Uint32Array], [K.UNSIGNED_INT_5_9_9_9_REV]: [Uint32Array],
  [K.UNSIGNED_INT_24_8]: [Uint32Array], 0x84FA: [Uint32Array], [K.FLOAT_32_UNSIGNED_INT_24_8_REV]: [null],
};
const bytes = (v, off = 0, len) => {
  if (v instanceof ArrayBuffer) return new Uint8Array(v, off, len);
  const el = v.BYTES_PER_ELEMENT || 1;
  const n = len === undefined ? v.length - off : len;
  return new Uint8Array(v.buffer, v.byteOffset + off * el, Math.max(0, n) * el);
};

// The context's state, a private field stamped on the context object (reading it from anything
// else throws a TypeError, which is the brand check).
class Stamp { constructor(o) { return o; } }
class Slot extends Stamp {
  #s;
  constructor(o, state) { super(o); this.#s = state; }
  static { st = (x) => x.#s; }
}
// The WebGLRenderingContextBase members WebGL 1 and 2 both include (WebGL IDL mixins): copied
// onto both prototypes below, since neither interface inherits from the other.
const shared = {
  get canvas() { const c = st(this).canvas; return c.__sarko_off || c; },
  get drawingBufferWidth() { return st(this).lost ? 0 : bufferSize(st(this).canvas)[0]; },
  get drawingBufferHeight() { return st(this).lost ? 0 : bufferSize(st(this).canvas)[1]; },
  // sRGB only: another space is not taken, which a page sees by reading it back.
  get drawingBufferColorSpace() { st(this); return 'srgb'; },
  set drawingBufferColorSpace(_v) { st(this); },
  get unpackColorSpace() { st(this); return 'srgb'; },
  set unpackColorSpace(_v) { st(this); },
  getContextAttributes() { const s = st(this); return s.lost ? null : Object.assign({}, s.attrs); },
  isContextLost() { return st(this).lost; },
  getError() {
    const s = st(this);
    if (s.lostError) { s.lostError = false; return K.CONTEXT_LOST_WEBGL; }
    const e = s.pending;
    s.pending = K.NO_ERROR;
    return s.lost || e ? e : gl(this, 'getError');
  },
  getSupportedExtensions() { return st(this).lost ? null : String(gl(this, 'getSupportedExtensions')).split(','); },
  getExtension(name) {
    const s = st(this);
    if (s.lost) return null;
    const n = gl(this, 'getExtension', String(name));
    if (!n) return null;
    return s.exts[n] || (s.exts[n] = extension(this, n));
  },
};
// The drawing buffer: the canvas size, scaled down to at most 8192 a side and 16 M pixels (a
// 32767x32767 canvas is 4 GB, which no GPU has and the tab's arena cannot hold).
const bufferSize = (c) => {
  const w = Math.max(1, c.width | 0), h = Math.max(1, c.height | 0);
  const k = Math.min(1, 8192 / Math.max(w, h), Math.sqrt(16777216 / (w * h)));
  return [Math.max(1, Math.floor(w * k)), Math.max(1, Math.floor(h * k))];
};
// Calls without a result, of numbers only, are collected here (gl/mod.rs `Contexts::batches`);
// native code runs them before anything that could see the difference.
const B = new Float64Array(N(OP.glBatch));
const LATER = [];
for (const n of ['activeTexture', 'blendColor', 'blendEquationSeparate', 'blendFuncSeparate', 'clearColor', 'clearDepth', 'clearStencil', 'colorMask',
  'cullFace', 'depthFunc', 'depthMask', 'depthRange', 'enable', 'disable', 'frontFace', 'polygonOffset', 'scissor', 'stencilFuncSeparate', 'stencilMaskSeparate',
  'stencilOpSeparate', 'viewport', 'bindBuffer', 'bindBufferBase', 'bindBufferRange', 'bindVertexArray', 'enableVertexAttribArray', 'disableVertexAttribArray',
  'vertexAttribPointer', 'vertexAttribDivisor', 'vertexAttrib', 'useProgram', 'clear', 'drawArrays', 'drawElements', 'bindTexture', 'texParameter', 'bindSampler']) LATER[F[n]] = true;
// Whether the call was put off.
const later = (s, f, a) => {
  const at = B[0], n = a.length;
  if (at + 3 + n > B.length) return false; // full: a direct call empties it first
  for (let i = 0; i < n; i++) {
    if (typeof a[i] !== 'number') return false;
    B[at + 3 + i] = a[i];
  }
  B[at] = n; B[at + 1] = s.id; B[at + 2] = f;
  B[0] = at + 3 + n;
  return true;
};
// One GL call (null once the context is lost).
const gl = (x, f, ...a) => {
  const s = st(x);
  if (s.lost) return null;
  if (a.includes(FOREIGN)) { N(OP.gl, s.id, F.synthError, K.INVALID_OPERATION); return null; }
  const op = F[f];
  if (LATER[op] && later(s, op, a)) return;
  return N(OP.gl, s.id, op, ...a);
};
const err = (x, e) => { gl(x, 'synthError', e); };
// A wrapper argument: its id, 0 for null, -1 for another context's object; TypeError otherwise.
function obj(x, o, kind, nullable = true) {
  if (o === null || o === undefined) { if (nullable) return 0; throw new TypeError('expected ' + kind); }
  if (!(o instanceof C[kind]) && !(kind === 'WebGLVertexArrayObject' && o instanceof C.WebGLVertexArrayObjectOES)) throw new TypeError('expected ' + kind);
  return o[CTX] === x && o[GEN] === st(x).gen ? o[ID] : FOREIGN;
}
function wrap(x, kind, id) {
  if (id === null || id === undefined || id <= 0) return null;
  const s = st(x);
  let w = s.objs.get(id);
  if (!w) { w = make(C[kind], { [ID]: id, [CTX]: x, [GEN]: s.gen }); s.objs.set(id, w); }
  return w;
}
function sync(x) {
  const s = st(x);
  if (s.lost) return;
  if (s.sized === B[1]) return; // no canvas changed since
  s.sized = B[1];
  const [w, h] = bufferSize(s.canvas);
  if (w !== s.bw || h !== s.bh) { s.bw = w; s.bh = h; gl(x, 'resize', w, h); }
}
// The default framebuffer changed: present it after this task.
function drew(x) {
  const s = st(x);
  if (s.drawFb || s.presenting || s.lost) return;
  s.presenting = true;
  setTimeout(() => { s.presenting = false; if (!s.lost) N(OP.glPresent, s.id); }, 0);
}

const M = {
  activeTexture(t) { gl(this, 'activeTexture', t); },
  attachShader(p, s) { gl(this, 'attachShader', obj(this, p, 'WebGLProgram', false), obj(this, s, 'WebGLShader', false)); },
  bindAttribLocation(p, i, n) { gl(this, 'bindAttribLocation', obj(this, p, 'WebGLProgram', false), i, String(n)); },
  bindBuffer(t, b) { gl(this, 'bindBuffer', t, obj(this, b, 'WebGLBuffer')); },
  bindFramebuffer(t, f) {
    const id = obj(this, f, 'WebGLFramebuffer');
    gl(this, 'bindFramebuffer', t, id);
    if (t === K.FRAMEBUFFER || t === K.DRAW_FRAMEBUFFER) st(this).drawFb = gl(this, 'getParameter', K.FRAMEBUFFER_BINDING) || 0;
  },
  bindRenderbuffer(t, r) { gl(this, 'bindRenderbuffer', t, obj(this, r, 'WebGLRenderbuffer')); },
  bindTexture(t, x) { gl(this, 'bindTexture', t, obj(this, x, 'WebGLTexture')); },
  blendColor(r, gg, b, a) { gl(this, 'blendColor', r, gg, b, a); },
  blendEquation(m) { gl(this, 'blendEquationSeparate', m, m); },
  blendEquationSeparate(a, b) { gl(this, 'blendEquationSeparate', a, b); },
  blendFunc(s, d) { gl(this, 'blendFuncSeparate', s, d, s, d); },
  blendFuncSeparate(a, b, c, d) { gl(this, 'blendFuncSeparate', a, b, c, d); },
  bufferData(t, data, usage, srcOffset = 0, length) {
    if (typeof data === 'number') { if (data < 0) return err(this, K.INVALID_VALUE); return gl(this, 'bufferData', t, null, data, usage); }
    if (data === null || data === undefined) return err(this, K.INVALID_VALUE);
    if (!(data instanceof ArrayBuffer || ArrayBuffer.isView(data) || (g.SharedArrayBuffer && data instanceof SharedArrayBuffer))) throw new TypeError('bufferData: bad data');
    if (srcOffset && !ArrayBuffer.isView(data)) return err(this, K.INVALID_VALUE);
    const b = bytes(data, srcOffset, length || undefined);
    gl(this, 'bufferData', t, b, b.byteLength, usage);
  },
  bufferSubData(t, off, data, srcOffset = 0, length) {
    if (data === null || data === undefined) return err(this, K.INVALID_VALUE);
    gl(this, 'bufferSubData', t, off, bytes(data, srcOffset, length || undefined));
  },
  checkFramebufferStatus(t) { return st(this).lost ? K.FRAMEBUFFER_UNSUPPORTED : gl(this, 'checkFramebufferStatus', t); },
  clear(m) { sync(this); gl(this, 'clear', m); drew(this); },
  clearColor(r, gg, b, a) { gl(this, 'clearColor', r, gg, b, a); },
  clearDepth(d) { gl(this, 'clearDepth', d); },
  clearStencil(s) { gl(this, 'clearStencil', s); },
  colorMask(r, gg, b, a) { gl(this, 'colorMask', +!!r, +!!gg, +!!b, +!!a); },
  compileShader(s) { gl(this, 'compileShader', obj(this, s, 'WebGLShader', false)); },
  compressedTexImage2D() { err(this, K.INVALID_ENUM); },
  compressedTexSubImage2D() { err(this, K.INVALID_ENUM); },
  copyTexImage2D(t, level, internal, x, y, w, h, border) {
    if (border) return err(this, K.INVALID_VALUE);
    sync(this); gl(this, 'copyTexImage', 0, t, level, internal, 0, 0, 0, x, y, w, h);
  },
  copyTexSubImage2D(t, level, xo, yo, x, y, w, h) { sync(this); gl(this, 'copyTexImage', 1, t, level, 0, xo, yo, 0, x, y, w, h); },
  createBuffer() { return wrap(this, 'WebGLBuffer', gl(this, 'createBuffer')); },
  createFramebuffer() { return wrap(this, 'WebGLFramebuffer', gl(this, 'createFramebuffer')); },
  createProgram() { return wrap(this, 'WebGLProgram', gl(this, 'createProgram')); },
  createRenderbuffer() { return wrap(this, 'WebGLRenderbuffer', gl(this, 'createRenderbuffer')); },
  createShader(t) { return wrap(this, 'WebGLShader', gl(this, 'createShader', t)); },
  createTexture() { return wrap(this, 'WebGLTexture', gl(this, 'createTexture')); },
  cullFace(m) { gl(this, 'cullFace', m); },
  depthFunc(f) { gl(this, 'depthFunc', f); },
  depthMask(m) { gl(this, 'depthMask', +!!m); },
  depthRange(a, b) { gl(this, 'depthRange', a, b); },
  detachShader(p, s) { gl(this, 'detachShader', obj(this, p, 'WebGLProgram', false), obj(this, s, 'WebGLShader', false)); },
  disable(c) { gl(this, 'disable', c); },
  disableVertexAttribArray(i) { gl(this, 'disableVertexAttribArray', i); },
  drawArrays(m, f, n) { sync(this); gl(this, 'drawArrays', m, f | 0, n | 0, 1); drew(this); },
  drawElements(m, n, t, o) { sync(this); gl(this, 'drawElements', m, n | 0, t, o, 1); drew(this); },
  enable(c) { gl(this, 'enable', c); },
  enableVertexAttribArray(i) { gl(this, 'enableVertexAttribArray', i); },
  finish() { gl(this, 'finish'); },
  flush() { gl(this, 'flush'); },
  framebufferRenderbuffer(t, a, rt, r) { gl(this, 'framebufferRenderbuffer', t, a, rt, obj(this, r, 'WebGLRenderbuffer')); },
  framebufferTexture2D(t, a, tt, x, level) { gl(this, 'framebufferTexture', t, a, tt, obj(this, x, 'WebGLTexture'), level, 0); },
  frontFace(m) { gl(this, 'frontFace', m); },
  generateMipmap(t) { gl(this, 'generateMipmap', t); },
  getActiveAttrib(p, i) { return info(gl(this, 'getActiveAttrib', obj(this, p, 'WebGLProgram', false), i)); },
  getActiveUniform(p, i) { return info(gl(this, 'getActiveUniform', obj(this, p, 'WebGLProgram', false), i)); },
  getAttachedShaders(p) { const l = gl(this, 'getAttachedShaders', obj(this, p, 'WebGLProgram', false)); return l ? Array.from(l, (id) => wrap(this, 'WebGLShader', id)) : null; },
  getAttribLocation(p, n) { return st(this).lost ? -1 : gl(this, 'getAttribLocation', obj(this, p, 'WebGLProgram', false), String(n)); },
  getBufferParameter(t, p) { return gl(this, 'getBufferParameter', t, p); },
  getFramebufferAttachmentParameter(t, a, p) {
    const r = gl(this, 'getFramebufferAttachmentParameter', t, a, p);
    if (p === K.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME && r) return wrap(this, r[0] === K.RENDERBUFFER ? 'WebGLRenderbuffer' : 'WebGLTexture', r[1]);
    return r;
  },
  getParameter(p) {
    if (st(this).lost) return null;
    const r = gl(this, 'getParameter', p);
    if (OBJ.has(p)) return wrap(this, OBJ.get(p), r);
    if (r === null || typeof r !== 'object') return r;
    if (F32.has(p)) return new Float32Array(r);
    if (I32.has(p)) return new Int32Array(r);
    if (p === K.COLOR_WRITEMASK) return Array.from(r, Boolean);
    if (p === K.COMPRESSED_TEXTURE_FORMATS) return new Uint32Array(r);
    return r;
  },
  getProgramInfoLog(p) { return gl(this, 'getProgramInfoLog', obj(this, p, 'WebGLProgram', false)); },
  getProgramParameter(p, n) { return gl(this, 'getProgramParameter', obj(this, p, 'WebGLProgram', false), n); },
  getRenderbufferParameter(t, p) { return gl(this, 'getRenderbufferParameter', t, p); },
  getShaderInfoLog(s) { return gl(this, 'getShaderInfoLog', obj(this, s, 'WebGLShader', false)); },
  getShaderParameter(s, p) { return gl(this, 'getShaderParameter', obj(this, s, 'WebGLShader', false), p); },
  getShaderPrecisionFormat(s, p) { const r = gl(this, 'getShaderPrecisionFormat', s, p); return r && make(WebGLShaderPrecisionFormat, { rangeMin: r[0], rangeMax: r[1], precision: r[2] }); },
  getShaderSource(s) { return gl(this, 'getShaderSource', obj(this, s, 'WebGLShader', false)); },
  getTexParameter(t, p) { return gl(this, 'getTexParameter', t, p); },
  getUniform(p, loc) {
    const r = gl(this, 'getUniform', obj(this, p, 'WebGLProgram', false), ...loc[LOC].slice(1));
    if (!r) return null;
    const [type, ...v] = r;
    if (v.length === 1 && !VEC.has(type)) return BOOLS.has(type) ? !!v[0] : v[0];
    if (BOOLS.has(type)) return v.map(Boolean);
    if (INTS.has(type)) return new Int32Array(v);
    if (UINTS.has(type)) return new Uint32Array(v);
    return new Float32Array(v);
  },
  getUniformLocation(p, n) {
    const id = obj(this, p, 'WebGLProgram', false);
    const r = gl(this, 'getUniformLocation', id, String(n));
    return r ? make(WebGLUniformLocation, { [LOC]: [id, r[0], r[1], r[2]], [CTX]: this }) : null;
  },
  getVertexAttrib(i, p) {
    const r = gl(this, 'getVertexAttrib', i, p);
    if (p === K.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) return wrap(this, 'WebGLBuffer', r);
    if (p === K.CURRENT_VERTEX_ATTRIB && r) return r[0] === K.INT ? new Int32Array(r.slice(1)) : r[0] === K.UNSIGNED_INT ? new Uint32Array(r.slice(1)) : new Float32Array(r.slice(1));
    return r;
  },
  getVertexAttribOffset(i, p) { return p === K.VERTEX_ATTRIB_ARRAY_POINTER ? gl(this, 'getVertexAttrib', i, p) || 0 : (err(this, K.INVALID_ENUM), 0); },
  hint(t, m) { gl(this, 'hint', t, m); },
  isBuffer(x) { return !!x && obj(this, x, 'WebGLBuffer') > 0 && gl(this, 'isBuffer', x[ID]); },
  isEnabled(c) { return !!gl(this, 'isEnabled', c); },
  isFramebuffer(x) { return !!x && obj(this, x, 'WebGLFramebuffer') > 0 && gl(this, 'isFramebuffer', x[ID]); },
  isProgram(x) { return !!x && obj(this, x, 'WebGLProgram') > 0 && gl(this, 'isProgram', x[ID]); },
  isRenderbuffer(x) { return !!x && obj(this, x, 'WebGLRenderbuffer') > 0 && gl(this, 'isRenderbuffer', x[ID]); },
  isShader(x) { return !!x && obj(this, x, 'WebGLShader') > 0 && gl(this, 'isShader', x[ID]); },
  isTexture(x) { return !!x && obj(this, x, 'WebGLTexture') > 0 && gl(this, 'isTexture', x[ID]); },
  lineWidth(w) { gl(this, 'lineWidth', w); },
  linkProgram(p) { gl(this, 'linkProgram', obj(this, p, 'WebGLProgram', false)); },
  pixelStorei(p, v) { gl(this, 'pixelStorei', p, typeof v === 'boolean' ? +v : v); },
  polygonOffset(f, u) { gl(this, 'polygonOffset', f, u); },
  readPixels(x, y, w, h, format, type, dst, dstOffset = 0) {
    if (typeof dst === 'number') return err(this, K.INVALID_OPERATION); // pixel pack buffers: not yet
    if (!dst) return err(this, K.INVALID_VALUE);
    if (!ArrayBuffer.isView(dst)) throw new TypeError('readPixels: pixels must be an ArrayBufferView');
    const ok = VIEW[type];
    if (ok && !ok.some((T) => T && dst instanceof T)) return err(this, K.INVALID_OPERATION);
    sync(this);
    const all = new Uint8Array(dst.buffer, dst.byteOffset, dst.byteLength);
    gl(this, 'readPixels', x, y, w, h, format, type, all, dstOffset * (dst.BYTES_PER_ELEMENT || 1)); // written in place
  },
  renderbufferStorage(t, i, w, h) { gl(this, 'renderbufferStorage', t, 0, i, w, h); },
  sampleCoverage(v, inv) { gl(this, 'sampleCoverage', v, +!!inv); },
  scissor(x, y, w, h) { gl(this, 'scissor', x, y, w, h); },
  shaderSource(s, src) { gl(this, 'shaderSource', obj(this, s, 'WebGLShader', false), String(src)); },
  stencilFunc(f, r, m) { gl(this, 'stencilFuncSeparate', K.FRONT_AND_BACK, f, r, m); },
  stencilFuncSeparate(face, f, r, m) { gl(this, 'stencilFuncSeparate', face, f, r, m); },
  stencilMask(m) { gl(this, 'stencilMaskSeparate', K.FRONT_AND_BACK, m); },
  stencilMaskSeparate(face, m) { gl(this, 'stencilMaskSeparate', face, m); },
  stencilOp(a, b, c) { gl(this, 'stencilOpSeparate', K.FRONT_AND_BACK, a, b, c); },
  stencilOpSeparate(face, a, b, c) { gl(this, 'stencilOpSeparate', face, a, b, c); },
  texImage2D(t, level, internal, ...r) { texImage(this, false, t, level, internal, r, 2); },
  texSubImage2D(t, level, x, y, ...r) { texImage(this, true, t, level, 0, r, 2, x, y, 0); },
  texParameterf(t, p, v) { gl(this, 'texParameter', t, p, v); },
  texParameteri(t, p, v) { gl(this, 'texParameter', t, p, v); },
  useProgram(p) { gl(this, 'useProgram', obj(this, p, 'WebGLProgram')); },
  validateProgram(p) { gl(this, 'validateProgram', obj(this, p, 'WebGLProgram', false)); },
  vertexAttribPointer(i, size, type, norm, stride, off) { gl(this, 'vertexAttribPointer', i, size, type, +!!norm, stride, off, 0); },
  viewport(x, y, w, h) { gl(this, 'viewport', x, y, w, h); },
};
for (const k of ['Buffer', 'Framebuffer', 'Program', 'Renderbuffer', 'Shader', 'Texture']) {
  M['delete' + k] = function (x) { const id = obj(this, x, 'WebGL' + k); if (id > 0 || id === FOREIGN) gl(this, 'delete' + k, id); };
}
// uniform{1,2,3,4}{f,i,ui}[v], uniformMatrix{2,3,4}[x{2,3,4}]fv
const VEC = new Set([K.FLOAT_VEC2, K.FLOAT_VEC3, K.FLOAT_VEC4, K.INT_VEC2, K.INT_VEC3, K.INT_VEC4, K.BOOL_VEC2, K.BOOL_VEC3, K.BOOL_VEC4, K.UNSIGNED_INT_VEC2, K.UNSIGNED_INT_VEC3, K.UNSIGNED_INT_VEC4,
  K.FLOAT_MAT2, K.FLOAT_MAT3, K.FLOAT_MAT4, K.FLOAT_MAT2x3, K.FLOAT_MAT2x4, K.FLOAT_MAT3x2, K.FLOAT_MAT3x4, K.FLOAT_MAT4x2, K.FLOAT_MAT4x3]);
const BOOLS = new Set([K.BOOL, K.BOOL_VEC2, K.BOOL_VEC3, K.BOOL_VEC4]);
const INTS = new Set([K.INT, K.INT_VEC2, K.INT_VEC3, K.INT_VEC4]);
const UINTS = new Set([K.UNSIGNED_INT, K.UNSIGNED_INT_VEC2, K.UNSIGNED_INT_VEC3, K.UNSIGNED_INT_VEC4]);
// Whether there is a location to set (null is ignored, another context's is an error).
function ours(ctx, loc) {
  if (loc === null || loc === undefined) return false;
  if (!(loc instanceof WebGLUniformLocation)) throw new TypeError('expected WebGLUniformLocation');
  if (loc[CTX] !== ctx) { err(ctx, K.INVALID_OPERATION); return false; }
  return true;
}
function uniform(ctx, loc, base, cols, rows, transpose, vals) {
  if (!ours(ctx, loc)) return;
  const n = cols * rows;
  if (!vals.length || vals.length % n) return err(ctx, K.INVALID_VALUE);
  const T = base === K.FLOAT ? Float32Array : base === K.INT ? Int32Array : Uint32Array;
  send(ctx, loc, base, cols, rows, transpose, vals instanceof T ? vals : T.from(vals, Number));
}
function send(ctx, loc, base, cols, rows, transpose, arr) {
  const s = st(ctx), l = loc[LOC], n = arr.length, at = B[0];
  if (s.lost) return;
  if (n <= 16 && at + 11 + n <= B.length) {
    B[at] = 8 + n; B[at + 1] = s.id; B[at + 2] = F.uniform;
    B[at + 3] = l[0]; B[at + 4] = l[1]; B[at + 5] = l[2]; B[at + 6] = l[3];
    B[at + 7] = base; B[at + 8] = cols; B[at + 9] = rows; B[at + 10] = +!!transpose;
    for (let i = 0; i < n; i++) B[at + 11 + i] = arr[i];
    B[0] = at + 11 + n;
  } else N(OP.gl, s.id, F.uniform, l[0], l[1], l[2], l[3], base, cols, rows, +!!transpose, arr);
}
const tail = (v, off = 0, len = 0) => {
  if (!v || typeof v.length !== 'number') throw new TypeError('expected a sequence');
  return off || len ? Array.prototype.slice.call(v, off, len ? off + len : undefined) : v;
};
for (const n of [1, 2, 3, 4]) {
  for (const [s, base] of [['f', K.FLOAT], ['i', K.INT], ['ui', K.UNSIGNED_INT]]) {
    // One array for every call: the native reads it before it returns.
    const vals = new (base === K.FLOAT ? Float32Array : base === K.INT ? Int32Array : Uint32Array)(n);
    M[`uniform${n}${s}`] = function (loc, ...v) {
      if (v.length < n) throw new TypeError(`uniform${n}${s} needs ${n + 1} arguments`);
      for (let k = 0; k < n; k++) vals[k] = v[k];
      if (ours(this, loc)) send(this, loc, base, 1, n, false, vals);
    };
    M[`uniform${n}${s}v`] = function (loc, v, off, len) { uniform(this, loc, base, 1, n, false, tail(v, off, len)); };
  }
}
for (const [cols, rows] of [[2, 2], [3, 3], [4, 4], [2, 3], [2, 4], [3, 2], [3, 4], [4, 2], [4, 3]]) {
  const name = cols === rows ? `uniformMatrix${cols}fv` : `uniformMatrix${cols}x${rows}fv`;
  M[name] = function (loc, tr, v, off, len) { uniform(this, loc, K.FLOAT, cols, rows, tr, tail(v, off, len)); };
}
for (const n of [1, 2, 3, 4]) {
  M[`vertexAttrib${n}f`] = function (i, ...v) { const a = [0, 0, 0, 1]; for (let k = 0; k < n; k++) a[k] = +v[k]; gl(this, 'vertexAttrib', i, K.FLOAT, ...a); };
  M[`vertexAttrib${n}fv`] = function (i, v) {
    if (!v || v.length < n) return err(this, K.INVALID_VALUE);
    const a = [0, 0, 0, 1]; for (let k = 0; k < n; k++) a[k] = +v[k]; gl(this, 'vertexAttrib', i, K.FLOAT, ...a);
  };
}
function info(s) {
  if (!s) return null;
  const i = s.indexOf(','), j = s.indexOf(',', i + 1);
  return make(WebGLActiveInfo, { size: +s.slice(0, i), type: +s.slice(i + 1, j), name: s.slice(j + 1) });
}

// texImage2D/3D, texSubImage2D/3D: overloads -> (w, h, d, border, format, type, source).
// dims 2 or 3; `r` holds the arguments after (target, level, internalformat | offsets).
function texImage(ctx, sub, t, level, internal, r, dims, x = 0, y = 0, z = 0) {
  let w, h, d = 1, border = 0, format, type, src;
  const source = (s) => s && typeof s === 'object' && !ArrayBuffer.isView(s);
  if (r.length <= 3 && dims === 2 && source(r[2])) {
    [format, type, src] = r; // (format, type, source)
  } else if (dims === 2) {
    if (r.length <= 3) throw new TypeError('texImage: unsupported source');
    if (sub) [w, h, format, type, src] = r; else [w, h, border, format, type, src] = r;
  } else if (sub) [d, w, h, format, type, src] = [r[2], r[0], r[1], r[3], r[4], r[5]];
  else [w, h, d, border, format, type, src] = r;
  const srcOffset = (sub ? (dims === 2 ? r[5] : r[6]) : (dims === 2 ? r[6] : r[7])) | 0;
  let kind = 0, data = null, node = -1;
  if (typeof src === 'number') return err(ctx, K.INVALID_OPERATION); // pixel unpack buffers: not yet
  if (ArrayBuffer.isView(src)) {
    const ok = VIEW[type];
    if (ok && !ok.some((T) => T && src instanceof T)) return err(ctx, K.INVALID_OPERATION);
    kind = 1; data = bytes(src, srcOffset);
  } else if (source(src)) {
    if (!src._rgba) src = src.__sarko_el || src; // OffscreenCanvas
    if (g.ImageData && src instanceof g.ImageData) { kind = 2; data = src.data; w = src.width; h = src.height; }
    else if (src._rgba) { kind = 2; data = src._rgba; w = src.width; h = src.height; }
    else if (src.tagName === 'CANVAS' && !owners.has(src)) {
      const c2 = src.getContext('2d');
      w = src.width | 0; h = src.height | 0;
      // One pixel read draws what is queued (and refuses a tainted canvas); the upload then takes
      // the bitmap itself.
      if (c2 && w && h) { c2.getImageData(0, 0, 1, 1); kind = 3; node = src.__sarko_id; }
      else { kind = 2; data = new Uint8Array(w * h * 4); }
    } else if (src.__sarko_id !== undefined) {
      kind = 3; node = src.__sarko_id;
      w = src.naturalWidth !== undefined ? src.naturalWidth : src.videoWidth !== undefined ? src.videoWidth : src.width | 0;
      h = src.naturalHeight !== undefined ? src.naturalHeight : src.videoHeight !== undefined ? src.videoHeight : src.height | 0;
    } else throw new TypeError('texImage: unsupported source');
    if (r.length <= 3 && dims === 2 && !sub) border = 0;
  } else if (src !== null && src !== undefined) throw new TypeError('texImage: bad pixels');
  if (kind === 2 && data) data = bytes(data);
  if (kind === 1 && !data) kind = 0;
  // WebGL 1.0 5.14.8: another origin's image is refused (Rust decides: false).
  if (gl(ctx, 'texImage', t, level, internal, w | 0, h | 0, d | 0, border | 0, format, type, kind, data, node, +sub, x, y, z) === false) throw new DOMException(`Failed to execute '${sub ? 'texSubImage' : 'texImage'}${dims}D' on 'WebGLRenderingContext': The image element contains cross-origin data, and may not be loaded.`, 'SecurityError');
}

// WebGL 2 only.
const M2 = {
  bufferSubData: M.bufferSubData,
  copyBufferSubData(r, w, ro, wo, n) { gl(this, 'copyBufferSubData', r, w, ro, wo, n); },
  getBufferSubData(t, off, dst, dstOffset = 0, length = 0) {
    if (!ArrayBuffer.isView(dst)) throw new TypeError('getBufferSubData: expected an ArrayBufferView');
    const el = dst.BYTES_PER_ELEMENT || 1;
    const n = (length || (dst.length - dstOffset)) * el;
    if (dstOffset > dst.length || n < 0 || dstOffset * el + n > dst.byteLength) return err(this, K.INVALID_VALUE);
    const r = gl(this, 'getBufferSubData', t, off, n);
    if (r) new Uint8Array(dst.buffer, dst.byteOffset + dstOffset * el, n).set(r);
  },
  blitFramebuffer(...a) { sync(this); gl(this, 'blitFramebuffer', ...a); drew(this); },
  framebufferTextureLayer(t, a, x, level, layer) { gl(this, 'framebufferTexture', t, a, 0, obj(this, x, 'WebGLTexture'), level, layer); },
  invalidateFramebuffer() {},
  invalidateSubFramebuffer() {},
  readBuffer(s) { gl(this, 'readBuffer', s); },
  getInternalformatParameter(t, i, p) { const r = gl(this, 'getInternalformatParameter', t, i, p); return r && new Int32Array(r); },
  renderbufferStorageMultisample(t, s, i, w, h) { gl(this, 'renderbufferStorage', t, s, i, w, h); },
  texStorage2D(t, l, i, w, h) { gl(this, 'texStorage', t, l, i, w, h, 1); },
  texStorage3D(t, l, i, w, h, d) { gl(this, 'texStorage', t, l, i, w, h, d); },
  texImage3D(t, level, internal, ...r) { texImage(this, false, t, level, internal, r, 3); },
  texSubImage3D(t, level, x, y, z, ...r) { texImage(this, true, t, level, 0, [r[0], r[1], r[2], r[3], r[4], r[5], r[6]], 3, x, y, z); },
  copyTexSubImage3D(t, level, xo, yo, zo, x, y, w, h) { sync(this); gl(this, 'copyTexImage', 1, t, level, 0, xo, yo, zo, x, y, w, h); },
  compressedTexImage3D() { err(this, K.INVALID_ENUM); },
  compressedTexSubImage3D() { err(this, K.INVALID_ENUM); },
  getFragDataLocation(p, n) { return gl(this, 'getFragDataLocation', obj(this, p, 'WebGLProgram', false), String(n)); },
  vertexAttribI4i(i, a, b, c, d) { gl(this, 'vertexAttrib', i, K.INT, a, b, c, d); },
  vertexAttribI4ui(i, a, b, c, d) { gl(this, 'vertexAttrib', i, K.UNSIGNED_INT, a, b, c, d); },
  vertexAttribI4iv(i, v) { gl(this, 'vertexAttrib', i, K.INT, v[0], v[1], v[2], v[3]); },
  vertexAttribI4uiv(i, v) { gl(this, 'vertexAttrib', i, K.UNSIGNED_INT, v[0], v[1], v[2], v[3]); },
  vertexAttribIPointer(i, size, type, stride, off) { gl(this, 'vertexAttribPointer', i, size, type, 0, stride, off, 1); },
  vertexAttribDivisor(i, d) { gl(this, 'vertexAttribDivisor', i, d); },
  drawArraysInstanced(m, f, n, inst) { sync(this); gl(this, 'drawArrays', m, f, n, inst); drew(this); },
  drawElementsInstanced(m, n, t, o, inst) { sync(this); gl(this, 'drawElements', m, n, t, o, inst); drew(this); },
  drawRangeElements(m, s, e, n, t, o) { if (e < s) return err(this, K.INVALID_VALUE); sync(this); gl(this, 'drawElements', m, n, t, o, 1); drew(this); },
  drawBuffers(list) { gl(this, 'drawBuffers', ...Array.from(list)); },
  clearBufferfv(b, i, v, off = 0) { if (v.length - off < (b === K.COLOR ? 4 : 1)) return err(this, K.INVALID_VALUE); sync(this); gl(this, 'clearBuffer', b, i, K.FLOAT, v[off], v[off + 1], v[off + 2], v[off + 3]); drew(this); },
  clearBufferiv(b, i, v, off = 0) { if (v.length - off < (b === K.COLOR ? 4 : 1)) return err(this, K.INVALID_VALUE); sync(this); gl(this, 'clearBuffer', b, i, K.INT, v[off], v[off + 1], v[off + 2], v[off + 3]); drew(this); },
  clearBufferuiv(b, i, v, off = 0) { if (v.length - off < (4)) return err(this, K.INVALID_VALUE); sync(this); gl(this, 'clearBuffer', b, i, K.UNSIGNED_INT, v[off], v[off + 1], v[off + 2], v[off + 3]); drew(this); },
  clearBufferfi(b, i, depth, stencil) { sync(this); gl(this, 'clearBuffer', b, i, K.FLOAT, depth, stencil, 0, 0); drew(this); },
  createQuery() { return wrap(this, 'WebGLQuery', gl(this, 'createQuery')); },
  deleteQuery(q) { const id = obj(this, q, 'WebGLQuery'); if (id > 0) gl(this, 'deleteQuery', id); },
  isQuery(q) { return !!q && obj(this, q, 'WebGLQuery') > 0 && gl(this, 'isQuery', q[ID]); },
  beginQuery(t, q) { gl(this, 'beginQuery', t, obj(this, q, 'WebGLQuery', false)); },
  endQuery(t) { gl(this, 'endQuery', t); },
  getQuery() { return null; },
  getQueryParameter(q, p) { return gl(this, 'getQueryParameter', obj(this, q, 'WebGLQuery', false), p); },
  createSampler() { return wrap(this, 'WebGLSampler', gl(this, 'createSampler')); },
  deleteSampler(s) { const id = obj(this, s, 'WebGLSampler'); if (id > 0) gl(this, 'deleteSampler', id); },
  isSampler(s) { return !!s && obj(this, s, 'WebGLSampler') > 0 && gl(this, 'isSampler', s[ID]); },
  bindSampler(u, s) { gl(this, 'bindSampler', u, obj(this, s, 'WebGLSampler')); },
  samplerParameteri(s, p, v) { gl(this, 'samplerParameter', obj(this, s, 'WebGLSampler', false), p, v); },
  samplerParameterf(s, p, v) { gl(this, 'samplerParameter', obj(this, s, 'WebGLSampler', false), p, v); },
  getSamplerParameter(s, p) { return gl(this, 'getSamplerParameter', obj(this, s, 'WebGLSampler', false), p); },
  fenceSync(c, f) { return wrap(this, 'WebGLSync', gl(this, 'fenceSync', c, f)); },
  isSync(s) { return !!s && obj(this, s, 'WebGLSync') > 0 && gl(this, 'isSync', s[ID]); },
  deleteSync(s) { const id = obj(this, s, 'WebGLSync'); if (id > 0) gl(this, 'deleteSync', id); },
  clientWaitSync(s) { obj(this, s, 'WebGLSync', false); return gl(this, 'clientWaitSync'); },
  waitSync(s) { obj(this, s, 'WebGLSync', false); },
  getSyncParameter(s, p) { return gl(this, 'getSyncParameter', obj(this, s, 'WebGLSync', false), p); },
  createTransformFeedback() { return make(C.WebGLTransformFeedback, { [ID]: 0, [CTX]: this, [GEN]: st(this).gen }); },
  deleteTransformFeedback() {},
  isTransformFeedback(t) { return !!t && t[CTX] === this; },
  bindTransformFeedback() {},
  beginTransformFeedback() { err(this, K.INVALID_OPERATION); },
  endTransformFeedback() { err(this, K.INVALID_OPERATION); },
  pauseTransformFeedback() { err(this, K.INVALID_OPERATION); },
  resumeTransformFeedback() { err(this, K.INVALID_OPERATION); },
  transformFeedbackVaryings() {},
  getTransformFeedbackVarying() { return null; },
  bindBufferBase(t, i, b) { gl(this, 'bindBufferBase', t, i, obj(this, b, 'WebGLBuffer')); },
  bindBufferRange(t, i, b, off, size) { gl(this, 'bindBufferRange', t, i, obj(this, b, 'WebGLBuffer'), off, size); },
  getIndexedParameter(t, i) { const r = gl(this, 'getIndexedParameter', t, i); return t === K.UNIFORM_BUFFER_BINDING || t === K.TRANSFORM_FEEDBACK_BUFFER_BINDING ? wrap(this, 'WebGLBuffer', r) : r; },
  getUniformIndices(p, names) { const r = gl(this, 'getUniformIndices', obj(this, p, 'WebGLProgram', false), Array.from(names).join(',')); return r && Array.from(r); },
  getActiveUniforms(p, idx, pname) {
    const r = gl(this, 'getActiveUniforms', obj(this, p, 'WebGLProgram', false), pname, ...Array.from(idx));
    return r && (pname === K.UNIFORM_IS_ROW_MAJOR ? r.map(Boolean) : Array.from(r));
  },
  getUniformBlockIndex(p, n) { return gl(this, 'getUniformBlockIndex', obj(this, p, 'WebGLProgram', false), String(n)); },
  getActiveUniformBlockParameter(p, i, n) {
    const r = gl(this, 'getActiveUniformBlockParameter', obj(this, p, 'WebGLProgram', false), i, n);
    return n === K.UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES && r ? new Uint32Array(r) : r;
  },
  getActiveUniformBlockName(p, i) { return gl(this, 'getActiveUniformBlockName', obj(this, p, 'WebGLProgram', false), i); },
  uniformBlockBinding(p, i, b) { gl(this, 'uniformBlockBinding', obj(this, p, 'WebGLProgram', false), i, b); },
  createVertexArray() { return wrap(this, 'WebGLVertexArrayObject', gl(this, 'createVertexArray')); },
  deleteVertexArray(v) { const id = obj(this, v, 'WebGLVertexArrayObject'); if (id > 0) gl(this, 'deleteVertexArray', id); },
  isVertexArray(v) { return !!v && obj(this, v, 'WebGLVertexArrayObject') > 0 && gl(this, 'isVertexArray', v[ID]); },
  bindVertexArray(v) { gl(this, 'bindVertexArray', obj(this, v, 'WebGLVertexArrayObject')); },
};

// A lost context still hands out objects (WebGL 1.0 5.14); they belong to no generation.
const lostObject = (ctx, kind) => make(C[kind], { [ID]: -1, [CTX]: ctx, [GEN]: -1 });
for (const src of [M, M2]) {
  for (const k of Object.keys(src).filter((n) => /^create(Buffer|Framebuffer|Program|Renderbuffer|Shader|Texture|Query|Sampler|VertexArray)$/.test(n))) {
    const f = src[k];
    src[k] = function (...a) { return st(this).lost ? lostObject(this, 'WebGL' + k.slice(6)) : f.apply(this, a); };
  }
}
function extension(ctx, name) {
  // The registry gives each extension object its own interface, named like the extension.
  const proto = Object.defineProperty({}, Symbol.toStringTag, { value: name, configurable: true });
  const ext = (consts, fns = {}) => Object.assign(Object.create(proto), consts, fns);
  switch (name) {
    case 'ANGLE_instanced_arrays': return ext({ VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE: 0x88FE }, {
      drawArraysInstancedANGLE: (m, f, n, i) => M2.drawArraysInstanced.call(ctx, m, f, n, i),
      drawElementsInstancedANGLE: (m, n, t, off, i) => M2.drawElementsInstanced.call(ctx, m, n, t, off, i),
      vertexAttribDivisorANGLE: (i, d) => M2.vertexAttribDivisor.call(ctx, i, d),
    });
    case 'OES_vertex_array_object': return ext({ VERTEX_ARRAY_BINDING_OES: 0x85B5 }, {
      createVertexArrayOES: () => { if (st(ctx).lost) return lostObject(ctx, 'WebGLVertexArrayObjectOES'); const id = gl(ctx, 'createVertexArray'); return id ? make(C.WebGLVertexArrayObjectOES, { [ID]: id, [CTX]: ctx, [GEN]: st(ctx).gen }) : null; },
      deleteVertexArrayOES: (v) => M2.deleteVertexArray.call(ctx, v),
      isVertexArrayOES: (v) => M2.isVertexArray.call(ctx, v),
      bindVertexArrayOES: (v) => M2.bindVertexArray.call(ctx, v),
    });
    case 'OES_standard_derivatives': return ext({ FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8B8B });
    case 'OES_texture_half_float': return ext({ HALF_FLOAT_OES: 0x8D61 });
    case 'EXT_texture_filter_anisotropic': return ext({ TEXTURE_MAX_ANISOTROPY_EXT: 0x84FE, MAX_TEXTURE_MAX_ANISOTROPY_EXT: 0x84FF });
    case 'EXT_blend_minmax': return ext({ MIN_EXT: 0x8007, MAX_EXT: 0x8008 });
    case 'WEBGL_depth_texture': return ext({ UNSIGNED_INT_24_8_WEBGL: 0x84FA });
    case 'WEBGL_debug_renderer_info': return ext({ UNMASKED_VENDOR_WEBGL: 0x9245, UNMASKED_RENDERER_WEBGL: 0x9246 });
    case 'EXT_color_buffer_half_float': return ext({ RGBA16F_EXT: 0x881A, RGB16F_EXT: 0x881B, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT: 0x8211, UNSIGNED_NORMALIZED_EXT: 0x8C17 });
    case 'WEBGL_lose_context': return ext({}, {
      loseContext: () => lose(ctx),
      restoreContext: () => restore(ctx),
    });
    default: return ext({});
  }
}

function lose(ctx) {
  const s = st(ctx);
  if (s.lost) { s.pending = K.INVALID_OPERATION; return; }
  s.lost = true; s.lostError = true; s.restorable = false;
  setTimeout(() => {
    const ev = new WebGLContextEvent('webglcontextlost', { cancelable: true, statusMessage: '' });
    s.canvas.dispatchEvent(ev);
    s.restorable = ev.defaultPrevented;
  }, 0);
}

function restore(ctx) {
  const s = st(ctx);
  if (!s.lost) return err(ctx, K.INVALID_OPERATION);
  if (!s.restorable) s.pending = K.INVALID_OPERATION;
  setTimeout(() => {
    if (!s.restorable) return;
    s.gen++; s.objs = new Map(); s.exts = {}; s.bw = s.bh = s.sized = -1; s.drawFb = 0;
    s.id = newContext(s.canvas, s.v2 ? 2 : 1, s.attrs);
    s.lost = false; s.pending = 0;
    s.canvas.dispatchEvent(new WebGLContextEvent('webglcontextrestored', {}));
  }, 0);
}

const contextClass = (name) => ({ [name]: class { constructor(token, state) { if (token !== TOKEN) illegal(); new Slot(this, state); } } })[name];
const WebGLRenderingContext = contextClass('WebGLRenderingContext');
const WebGL2RenderingContext = contextClass('WebGL2RenderingContext');
for (const [Ctor, Kt, methods] of [[WebGLRenderingContext, K1, [M]], [WebGL2RenderingContext, K2, [M, M2]]]) {
  for (const src of [shared, ...methods]) Object.defineProperties(Ctor.prototype, Object.getOwnPropertyDescriptors(src));
  for (const [k, v] of Object.entries(Kt)) {
    Object.defineProperty(Ctor, k, { value: v, enumerable: true });
    Object.defineProperty(Ctor.prototype, k, { value: v, enumerable: true });
  }
}
Object.assign(classes, { WebGLRenderingContext, WebGL2RenderingContext });

function newContext(canvas, version, a) {
  return N(OP.glContext, canvas.__sarko_id, version, +a.alpha, +a.depth, +a.stencil, +a.antialias, +a.premultipliedAlpha, +a.preserveDrawingBuffer, ...bufferSize(canvas));
}

// HTMLCanvasElement.getContext('webgl' | 'experimental-webgl' | 'webgl2', attributes).
function context(canvas, kind, opts) {
  const v2 = kind === 'webgl2';
  const had = owners.get(canvas);
  if (had) return st(had).v2 === v2 ? had : null;
  const o = opts && typeof opts === 'object' ? opts : {};
  const b = (v, d) => (v === undefined ? d : !!v);
  const attrs = { alpha: b(o.alpha, true), depth: b(o.depth, true), stencil: b(o.stencil, false), antialias: b(o.antialias, true), premultipliedAlpha: b(o.premultipliedAlpha, true),
    preserveDrawingBuffer: b(o.preserveDrawingBuffer, false), powerPreference: o.powerPreference || 'default', failIfMajorPerformanceCaveat: b(o.failIfMajorPerformanceCaveat, false), desynchronized: false, xrCompatible: false };
  const id = newContext(canvas, v2 ? 2 : 1, attrs);
  if (!id) return null;
  const Ctor = v2 ? WebGL2RenderingContext : WebGLRenderingContext;
  const ctx = new Ctor(TOKEN, { id, canvas, v2, attrs, objs: new Map(), exts: {}, gen: 1, lost: false, lostError: false, pending: 0, restorable: false, bw: -1, bh: -1, drawFb: 0, presenting: false });
  owners.set(canvas, ctx);
  return ctx;
}

return { context, classes, owns: (canvas) => owners.has(canvas) };
