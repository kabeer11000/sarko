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
const ID = Symbol('gl id'), CTX = Symbol('gl context');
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

class Base {
  constructor() { illegal(); }
  get canvas() { return this._canvas; }
  get drawingBufferWidth() { return this._lost ? 0 : Math.max(1, this._canvas.width | 0); }
  get drawingBufferHeight() { return this._lost ? 0 : Math.max(1, this._canvas.height | 0); }
  get drawingBufferColorSpace() { return 'srgb'; }
  _c(f, ...a) { return this._lost ? null : N(OP.gl, this._id, F[f], ...a); }
  _err(e) { this._c('synthError', e); }
  // A wrapper argument: its id, 0 for null, -1 for another context's object; TypeError otherwise.
  _o(x, kind, nullable = true) {
    if (x === null || x === undefined) { if (nullable) return 0; throw new TypeError('expected ' + kind); }
    if (!(x instanceof C[kind]) && !(kind === 'WebGLVertexArrayObject' && x instanceof C.WebGLVertexArrayObjectOES)) throw new TypeError('expected ' + kind);
    return x[CTX] === this && x._gen === this._gen ? x[ID] : -1;
  }
  _w(kind, id) {
    if (id === null || id === undefined || id <= 0) return null;
    let w = this._objs.get(id);
    if (!w) { w = make(C[kind], { [ID]: id, [CTX]: this, _gen: this._gen }); this._objs.set(id, w); }
    return w;
  }
  _sync() {
    const w = this.drawingBufferWidth, h = this.drawingBufferHeight;
    if (w !== this._bw || h !== this._bh) { this._bw = w; this._bh = h; this._c('resize', w, h); }
  }
  // The default framebuffer changed: present it after this task.
  _drew() {
    if (this._drawFb || this._presenting || this._lost) return;
    this._presenting = true;
    setTimeout(() => { this._presenting = false; if (!this._lost) N(OP.glPresent, this._id); }, 0);
  }
  getContextAttributes() { return this._lost ? null : Object.assign({}, this._attrs); }
  isContextLost() { return this._lost; }
  getError() { if (this._lostError) { this._lostError = false; return K.CONTEXT_LOST_WEBGL; } return this._lost ? K.NO_ERROR : this._c('getError'); }
  getSupportedExtensions() { return this._lost ? null : String(this._c('getSupportedExtensions')).split(','); }
  getExtension(name) {
    if (this._lost) return null;
    const n = this._c('getExtension', String(name));
    if (!n) return null;
    return this._exts[n] || (this._exts[n] = extension(this, n));
  }
}

const M = {
  activeTexture(t) { this._c('activeTexture', t); },
  attachShader(p, s) { this._c('attachShader', this._o(p, 'WebGLProgram', false), this._o(s, 'WebGLShader', false)); },
  bindAttribLocation(p, i, n) { this._c('bindAttribLocation', this._o(p, 'WebGLProgram', false), i, String(n)); },
  bindBuffer(t, b) { this._c('bindBuffer', t, this._o(b, 'WebGLBuffer')); },
  bindFramebuffer(t, f) {
    const id = this._o(f, 'WebGLFramebuffer');
    this._c('bindFramebuffer', t, id);
    if (t === K.FRAMEBUFFER || t === K.DRAW_FRAMEBUFFER) this._drawFb = this._c('getParameter', K.FRAMEBUFFER_BINDING) || 0;
  },
  bindRenderbuffer(t, r) { this._c('bindRenderbuffer', t, this._o(r, 'WebGLRenderbuffer')); },
  bindTexture(t, x) { this._c('bindTexture', t, this._o(x, 'WebGLTexture')); },
  blendColor(r, gg, b, a) { this._c('blendColor', r, gg, b, a); },
  blendEquation(m) { this._c('blendEquationSeparate', m, m); },
  blendEquationSeparate(a, b) { this._c('blendEquationSeparate', a, b); },
  blendFunc(s, d) { this._c('blendFuncSeparate', s, d, s, d); },
  blendFuncSeparate(a, b, c, d) { this._c('blendFuncSeparate', a, b, c, d); },
  bufferData(t, data, usage, srcOffset = 0, length) {
    if (typeof data === 'number') { if (data < 0) return this._err(K.INVALID_VALUE); return this._c('bufferData', t, null, data, usage); }
    if (data === null || data === undefined) return this._err(K.INVALID_VALUE);
    if (!(data instanceof ArrayBuffer || ArrayBuffer.isView(data) || (g.SharedArrayBuffer && data instanceof SharedArrayBuffer))) throw new TypeError('bufferData: bad data');
    if (srcOffset && !ArrayBuffer.isView(data)) return this._err(K.INVALID_VALUE);
    const b = bytes(data, srcOffset, length || undefined);
    this._c('bufferData', t, b, b.byteLength, usage);
  },
  bufferSubData(t, off, data, srcOffset = 0, length) {
    if (data === null || data === undefined) return this._err(K.INVALID_VALUE);
    this._c('bufferSubData', t, off, bytes(data, srcOffset, length || undefined));
  },
  checkFramebufferStatus(t) { return this._lost ? 0 : this._c('checkFramebufferStatus', t); },
  clear(m) { this._sync(); this._c('clear', m); this._drew(); },
  clearColor(r, gg, b, a) { this._c('clearColor', r, gg, b, a); },
  clearDepth(d) { this._c('clearDepth', d); },
  clearStencil(s) { this._c('clearStencil', s); },
  colorMask(r, gg, b, a) { this._c('colorMask', +!!r, +!!gg, +!!b, +!!a); },
  compileShader(s) { this._c('compileShader', this._o(s, 'WebGLShader', false)); },
  compressedTexImage2D() { this._err(K.INVALID_ENUM); },
  compressedTexSubImage2D() { this._err(K.INVALID_ENUM); },
  copyTexImage2D(t, level, internal, x, y, w, h, border) {
    if (border) return this._err(K.INVALID_VALUE);
    this._sync(); this._c('copyTexImage', 0, t, level, internal, 0, 0, 0, x, y, w, h);
  },
  copyTexSubImage2D(t, level, xo, yo, x, y, w, h) { this._sync(); this._c('copyTexImage', 1, t, level, 0, xo, yo, 0, x, y, w, h); },
  createBuffer() { return this._w('WebGLBuffer', this._c('createBuffer')); },
  createFramebuffer() { return this._w('WebGLFramebuffer', this._c('createFramebuffer')); },
  createProgram() { return this._w('WebGLProgram', this._c('createProgram')); },
  createRenderbuffer() { return this._w('WebGLRenderbuffer', this._c('createRenderbuffer')); },
  createShader(t) { return this._w('WebGLShader', this._c('createShader', t)); },
  createTexture() { return this._w('WebGLTexture', this._c('createTexture')); },
  cullFace(m) { this._c('cullFace', m); },
  depthFunc(f) { this._c('depthFunc', f); },
  depthMask(m) { this._c('depthMask', +!!m); },
  depthRange(a, b) { this._c('depthRange', a, b); },
  detachShader(p, s) { this._c('detachShader', this._o(p, 'WebGLProgram', false), this._o(s, 'WebGLShader', false)); },
  disable(c) { this._c('disable', c); },
  disableVertexAttribArray(i) { this._c('disableVertexAttribArray', i); },
  drawArrays(m, f, n) { this._sync(); this._c('drawArrays', m, f, n, 1); this._drew(); },
  drawElements(m, n, t, o) { this._sync(); this._c('drawElements', m, n, t, o, 1); this._drew(); },
  enable(c) { this._c('enable', c); },
  enableVertexAttribArray(i) { this._c('enableVertexAttribArray', i); },
  finish() { this._c('finish'); },
  flush() { this._c('flush'); },
  framebufferRenderbuffer(t, a, rt, r) { this._c('framebufferRenderbuffer', t, a, rt, this._o(r, 'WebGLRenderbuffer')); },
  framebufferTexture2D(t, a, tt, x, level) { this._c('framebufferTexture', t, a, tt, this._o(x, 'WebGLTexture'), level, 0); },
  frontFace(m) { this._c('frontFace', m); },
  generateMipmap(t) { this._c('generateMipmap', t); },
  getActiveAttrib(p, i) { return info(this._c('getActiveAttrib', this._o(p, 'WebGLProgram', false), i)); },
  getActiveUniform(p, i) { return info(this._c('getActiveUniform', this._o(p, 'WebGLProgram', false), i)); },
  getAttachedShaders(p) { const l = this._c('getAttachedShaders', this._o(p, 'WebGLProgram', false)); return l ? Array.from(l, (id) => this._w('WebGLShader', id)) : null; },
  getAttribLocation(p, n) { return this._lost ? -1 : this._c('getAttribLocation', this._o(p, 'WebGLProgram', false), String(n)); },
  getBufferParameter(t, p) { return this._c('getBufferParameter', t, p); },
  getFramebufferAttachmentParameter(t, a, p) {
    const r = this._c('getFramebufferAttachmentParameter', t, a, p);
    if (p === K.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME && r) return this._w(r[0] === K.RENDERBUFFER ? 'WebGLRenderbuffer' : 'WebGLTexture', r[1]);
    return r;
  },
  getParameter(p) {
    if (this._lost) return null;
    const r = this._c('getParameter', p);
    if (OBJ.has(p)) return this._w(OBJ.get(p), r);
    if (r === null || typeof r !== 'object') return r;
    if (F32.has(p)) return new Float32Array(r);
    if (I32.has(p)) return new Int32Array(r);
    if (p === K.COLOR_WRITEMASK) return Array.from(r, Boolean);
    if (p === K.COMPRESSED_TEXTURE_FORMATS) return new Uint32Array(r);
    return r;
  },
  getProgramInfoLog(p) { return this._c('getProgramInfoLog', this._o(p, 'WebGLProgram', false)); },
  getProgramParameter(p, n) { return this._c('getProgramParameter', this._o(p, 'WebGLProgram', false), n); },
  getRenderbufferParameter(t, p) { return this._c('getRenderbufferParameter', t, p); },
  getShaderInfoLog(s) { return this._c('getShaderInfoLog', this._o(s, 'WebGLShader', false)); },
  getShaderParameter(s, p) { return this._c('getShaderParameter', this._o(s, 'WebGLShader', false), p); },
  getShaderPrecisionFormat(s, p) { const r = this._c('getShaderPrecisionFormat', s, p); return r && make(WebGLShaderPrecisionFormat, { rangeMin: r[0], rangeMax: r[1], precision: r[2] }); },
  getShaderSource(s) { return this._c('getShaderSource', this._o(s, 'WebGLShader', false)); },
  getTexParameter(t, p) { return this._c('getTexParameter', t, p); },
  getUniform(p, loc) {
    const r = this._c('getUniform', this._o(p, 'WebGLProgram', false), loc._gen, loc._i, loc._e);
    if (!r) return null;
    const [type, ...v] = r;
    if (v.length === 1 && !VEC.has(type)) return BOOLS.has(type) ? !!v[0] : v[0];
    if (BOOLS.has(type)) return v.map(Boolean);
    if (INTS.has(type)) return new Int32Array(v);
    if (UINTS.has(type)) return new Uint32Array(v);
    return new Float32Array(v);
  },
  getUniformLocation(p, n) {
    const id = this._o(p, 'WebGLProgram', false);
    const r = this._c('getUniformLocation', id, String(n));
    return r ? make(WebGLUniformLocation, { _p: id, _gen: r[0], _i: r[1], _e: r[2], [CTX]: this }) : null;
  },
  getVertexAttrib(i, p) {
    const r = this._c('getVertexAttrib', i, p);
    if (p === K.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) return this._w('WebGLBuffer', r);
    if (p === K.CURRENT_VERTEX_ATTRIB && r) return r[0] === K.INT ? new Int32Array(r.slice(1)) : r[0] === K.UNSIGNED_INT ? new Uint32Array(r.slice(1)) : new Float32Array(r.slice(1));
    return r;
  },
  getVertexAttribOffset(i, p) { return p === K.VERTEX_ATTRIB_ARRAY_POINTER ? this._c('getVertexAttrib', i, p) : (this._err(K.INVALID_ENUM), 0); },
  hint(t, m) { this._c('hint', t, m); },
  isBuffer(x) { return !!x && this._o(x, 'WebGLBuffer') > 0 && this._c('isBuffer', x[ID]); },
  isEnabled(c) { return !!this._c('isEnabled', c); },
  isFramebuffer(x) { return !!x && this._o(x, 'WebGLFramebuffer') > 0 && this._c('isFramebuffer', x[ID]); },
  isProgram(x) { return !!x && this._o(x, 'WebGLProgram') > 0 && this._c('isProgram', x[ID]); },
  isRenderbuffer(x) { return !!x && this._o(x, 'WebGLRenderbuffer') > 0 && this._c('isRenderbuffer', x[ID]); },
  isShader(x) { return !!x && this._o(x, 'WebGLShader') > 0 && this._c('isShader', x[ID]); },
  isTexture(x) { return !!x && this._o(x, 'WebGLTexture') > 0 && this._c('isTexture', x[ID]); },
  lineWidth(w) { this._c('lineWidth', w); },
  linkProgram(p) { this._c('linkProgram', this._o(p, 'WebGLProgram', false)); },
  pixelStorei(p, v) { this._c('pixelStorei', p, typeof v === 'boolean' ? +v : v); },
  polygonOffset(f, u) { this._c('polygonOffset', f, u); },
  readPixels(x, y, w, h, format, type, dst, dstOffset = 0) {
    if (typeof dst === 'number') return this._err(K.INVALID_OPERATION); // pixel pack buffers: not yet
    if (!dst) return this._err(K.INVALID_VALUE);
    if (!ArrayBuffer.isView(dst)) throw new TypeError('readPixels: pixels must be an ArrayBufferView');
    const ok = VIEW[type];
    if (ok && !ok.some((T) => T && dst instanceof T)) return this._err(K.INVALID_OPERATION);
    this._sync();
    const all = new Uint8Array(dst.buffer, dst.byteOffset, dst.byteLength);
    const r = this._c('readPixels', x, y, w, h, format, type, all, dstOffset * (dst.BYTES_PER_ELEMENT || 1));
    if (r) all.set(r);
  },
  renderbufferStorage(t, i, w, h) { this._c('renderbufferStorage', t, 0, i, w, h); },
  sampleCoverage(v, inv) { this._c('sampleCoverage', v, +!!inv); },
  scissor(x, y, w, h) { this._c('scissor', x, y, w, h); },
  shaderSource(s, src) { this._c('shaderSource', this._o(s, 'WebGLShader', false), String(src)); },
  stencilFunc(f, r, m) { this._c('stencilFuncSeparate', K.FRONT_AND_BACK, f, r, m); },
  stencilFuncSeparate(face, f, r, m) { this._c('stencilFuncSeparate', face, f, r, m); },
  stencilMask(m) { this._c('stencilMaskSeparate', K.FRONT_AND_BACK, m); },
  stencilMaskSeparate(face, m) { this._c('stencilMaskSeparate', face, m); },
  stencilOp(a, b, c) { this._c('stencilOpSeparate', K.FRONT_AND_BACK, a, b, c); },
  stencilOpSeparate(face, a, b, c) { this._c('stencilOpSeparate', face, a, b, c); },
  texImage2D(t, level, internal, ...r) { texImage(this, false, t, level, internal, r, 2); },
  texSubImage2D(t, level, x, y, ...r) { texImage(this, true, t, level, 0, r, 2, x, y, 0); },
  texParameterf(t, p, v) { this._c('texParameter', t, p, v); },
  texParameteri(t, p, v) { this._c('texParameter', t, p, v); },
  useProgram(p) { this._c('useProgram', this._o(p, 'WebGLProgram')); },
  validateProgram(p) { this._c('validateProgram', this._o(p, 'WebGLProgram', false)); },
  vertexAttribPointer(i, size, type, norm, stride, off) { this._c('vertexAttribPointer', i, size, type, +!!norm, stride, off, 0); },
  viewport(x, y, w, h) { this._c('viewport', x, y, w, h); },
};
for (const k of ['Buffer', 'Framebuffer', 'Program', 'Renderbuffer', 'Shader', 'Texture']) {
  M['delete' + k] = function (x) { const id = this._o(x, 'WebGL' + k); if (id > 0) this._c('delete' + k, id); };
}
// uniform{1,2,3,4}{f,i,ui}[v], uniformMatrix{2,3,4}[x{2,3,4}]fv
const VEC = new Set([K.FLOAT_VEC2, K.FLOAT_VEC3, K.FLOAT_VEC4, K.INT_VEC2, K.INT_VEC3, K.INT_VEC4, K.BOOL_VEC2, K.BOOL_VEC3, K.BOOL_VEC4, K.UNSIGNED_INT_VEC2, K.UNSIGNED_INT_VEC3, K.UNSIGNED_INT_VEC4,
  K.FLOAT_MAT2, K.FLOAT_MAT3, K.FLOAT_MAT4, K.FLOAT_MAT2x3, K.FLOAT_MAT2x4, K.FLOAT_MAT3x2, K.FLOAT_MAT3x4, K.FLOAT_MAT4x2, K.FLOAT_MAT4x3]);
const BOOLS = new Set([K.BOOL, K.BOOL_VEC2, K.BOOL_VEC3, K.BOOL_VEC4]);
const INTS = new Set([K.INT, K.INT_VEC2, K.INT_VEC3, K.INT_VEC4]);
const UINTS = new Set([K.UNSIGNED_INT, K.UNSIGNED_INT_VEC2, K.UNSIGNED_INT_VEC3, K.UNSIGNED_INT_VEC4]);
function uniform(ctx, loc, base, cols, rows, transpose, vals) {
  if (loc === null || loc === undefined) return;
  if (!(loc instanceof WebGLUniformLocation)) throw new TypeError('expected WebGLUniformLocation');
  if (loc[CTX] !== ctx) return ctx._err(K.INVALID_OPERATION);
  const n = cols * rows;
  if (!vals.length || vals.length % n) return ctx._err(K.INVALID_VALUE);
  const T = base === K.FLOAT ? Float32Array : base === K.INT ? Int32Array : Uint32Array;
  const arr = vals instanceof T ? vals : T.from(vals, Number);
  ctx._c('uniform', loc._p, loc._gen, loc._i, loc._e, base, cols, rows, +!!transpose, bytes(arr));
}
const tail = (v, off = 0, len = 0) => {
  if (!v || typeof v.length !== 'number') throw new TypeError('expected a sequence');
  return off || len ? Array.prototype.slice.call(v, off, len ? off + len : undefined) : v;
};
for (const n of [1, 2, 3, 4]) {
  for (const [s, base] of [['f', K.FLOAT], ['i', K.INT], ['ui', K.UNSIGNED_INT]]) {
    M[`uniform${n}${s}`] = function (loc, ...v) { uniform(this, loc, base, 1, n, false, v.slice(0, n)); };
    M[`uniform${n}${s}v`] = function (loc, v, off, len) { uniform(this, loc, base, 1, n, false, tail(v, off, len)); };
  }
}
for (const [cols, rows] of [[2, 2], [3, 3], [4, 4], [2, 3], [2, 4], [3, 2], [3, 4], [4, 2], [4, 3]]) {
  const name = cols === rows ? `uniformMatrix${cols}fv` : `uniformMatrix${cols}x${rows}fv`;
  M[name] = function (loc, tr, v, off, len) { uniform(this, loc, K.FLOAT, cols, rows, tr, tail(v, off, len)); };
}
for (const n of [1, 2, 3, 4]) {
  M[`vertexAttrib${n}f`] = function (i, ...v) { const a = [0, 0, 0, 1]; for (let k = 0; k < n; k++) a[k] = +v[k]; this._c('vertexAttrib', i, K.FLOAT, ...a); };
  M[`vertexAttrib${n}fv`] = function (i, v) {
    if (!v || v.length < n) return this._err(K.INVALID_VALUE);
    const a = [0, 0, 0, 1]; for (let k = 0; k < n; k++) a[k] = +v[k]; this._c('vertexAttrib', i, K.FLOAT, ...a);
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
    if (sub) [w, h, format, type, src] = r; else [w, h, border, format, type, src] = r;
  } else if (sub) [d, w, h, format, type, src] = [r[2], r[0], r[1], r[3], r[4], r[5]];
  else [w, h, d, border, format, type, src] = r;
  const srcOffset = (sub ? (dims === 2 ? r[5] : r[6]) : (dims === 2 ? r[6] : r[7])) | 0;
  let kind = 0, data = null, node = -1;
  if (typeof src === 'number') return ctx._err(K.INVALID_OPERATION); // pixel unpack buffers: not yet
  if (ArrayBuffer.isView(src)) {
    const ok = VIEW[type];
    if (ok && !ok.some((T) => T && src instanceof T)) return ctx._err(K.INVALID_OPERATION);
    kind = 1; data = bytes(src, srcOffset);
  } else if (source(src)) {
    if (g.ImageData && src instanceof g.ImageData) { kind = 2; data = src.data; w = src.width; h = src.height; }
    else if (src._rgba) { kind = 2; data = src._rgba; w = src.width; h = src.height; }
    else if (src.tagName === 'CANVAS' && !src._glctx) {
      const c2 = src.getContext('2d');
      const id = c2 && src.width && src.height ? c2.getImageData(0, 0, src.width, src.height) : null;
      kind = 2; w = src.width | 0; h = src.height | 0; data = id ? id.data : new Uint8Array(w * h * 4);
    } else if (src.__sarko_id !== undefined) {
      kind = 3; node = src.__sarko_id;
      w = src.naturalWidth !== undefined ? src.naturalWidth : src.videoWidth !== undefined ? src.videoWidth : src.width | 0;
      h = src.naturalHeight !== undefined ? src.naturalHeight : src.videoHeight !== undefined ? src.videoHeight : src.height | 0;
    } else throw new TypeError('texImage: unsupported source');
    if (r.length <= 3 && dims === 2 && !sub) border = 0;
  } else if (src !== null && src !== undefined) throw new TypeError('texImage: bad pixels');
  if (kind === 2 && data) data = bytes(data);
  if (kind === 1 && !data) kind = 0;
  ctx._c('texImage', t, level, internal, w | 0, h | 0, d | 0, border | 0, format, type, kind, data, node, +sub, x, y, z);
}

// WebGL 2 only.
const M2 = {
  bufferSubData: M.bufferSubData,
  copyBufferSubData(r, w, ro, wo, n) { this._c('copyBufferSubData', r, w, ro, wo, n); },
  getBufferSubData(t, off, dst, dstOffset = 0, length = 0) {
    if (!ArrayBuffer.isView(dst)) throw new TypeError('getBufferSubData: expected an ArrayBufferView');
    const el = dst.BYTES_PER_ELEMENT || 1;
    const n = (length || (dst.length - dstOffset)) * el;
    if (dstOffset > dst.length || n < 0) return this._err(K.INVALID_VALUE);
    const r = this._c('getBufferSubData', t, off, n);
    if (r) new Uint8Array(dst.buffer, dst.byteOffset + dstOffset * el, n).set(r);
  },
  blitFramebuffer(...a) { this._sync(); this._c('blitFramebuffer', ...a); this._drew(); },
  framebufferTextureLayer(t, a, x, level, layer) { this._c('framebufferTexture', t, a, 0, this._o(x, 'WebGLTexture'), level, layer); },
  invalidateFramebuffer() {},
  invalidateSubFramebuffer() {},
  readBuffer(s) { this._c('readBuffer', s); },
  getInternalformatParameter(t, i, p) { const r = this._c('getInternalformatParameter', t, i, p); return r && new Int32Array(r); },
  renderbufferStorageMultisample(t, s, i, w, h) { this._c('renderbufferStorage', t, s, i, w, h); },
  texStorage2D(t, l, i, w, h) { this._c('texStorage', t, l, i, w, h, 1); },
  texStorage3D(t, l, i, w, h, d) { this._c('texStorage', t, l, i, w, h, d); },
  texImage3D(t, level, internal, ...r) { texImage(this, false, t, level, internal, r, 3); },
  texSubImage3D(t, level, x, y, z, ...r) { texImage(this, true, t, level, 0, [r[0], r[1], r[2], r[3], r[4], r[5], r[6]], 3, x, y, z); },
  copyTexSubImage3D(t, level, xo, yo, zo, x, y, w, h) { this._sync(); this._c('copyTexImage', 1, t, level, 0, xo, yo, zo, x, y, w, h); },
  compressedTexImage3D() { this._err(K.INVALID_ENUM); },
  compressedTexSubImage3D() { this._err(K.INVALID_ENUM); },
  getFragDataLocation(p, n) { return this._c('getFragDataLocation', this._o(p, 'WebGLProgram', false), String(n)); },
  vertexAttribI4i(i, a, b, c, d) { this._c('vertexAttrib', i, K.INT, a, b, c, d); },
  vertexAttribI4ui(i, a, b, c, d) { this._c('vertexAttrib', i, K.UNSIGNED_INT, a, b, c, d); },
  vertexAttribI4iv(i, v) { this._c('vertexAttrib', i, K.INT, v[0], v[1], v[2], v[3]); },
  vertexAttribI4uiv(i, v) { this._c('vertexAttrib', i, K.UNSIGNED_INT, v[0], v[1], v[2], v[3]); },
  vertexAttribIPointer(i, size, type, stride, off) { this._c('vertexAttribPointer', i, size, type, 0, stride, off, 1); },
  vertexAttribDivisor(i, d) { this._c('vertexAttribDivisor', i, d); },
  drawArraysInstanced(m, f, n, inst) { this._sync(); this._c('drawArrays', m, f, n, inst); this._drew(); },
  drawElementsInstanced(m, n, t, o, inst) { this._sync(); this._c('drawElements', m, n, t, o, inst); this._drew(); },
  drawRangeElements(m, s, e, n, t, o) { if (e < s) return this._err(K.INVALID_VALUE); this._sync(); this._c('drawElements', m, n, t, o, 1); this._drew(); },
  drawBuffers(list) { this._c('drawBuffers', ...Array.from(list)); },
  clearBufferfv(b, i, v, off = 0) { this._sync(); this._c('clearBuffer', b, i, K.FLOAT, v[off], v[off + 1], v[off + 2], v[off + 3]); this._drew(); },
  clearBufferiv(b, i, v, off = 0) { this._sync(); this._c('clearBuffer', b, i, K.INT, v[off], v[off + 1], v[off + 2], v[off + 3]); this._drew(); },
  clearBufferuiv(b, i, v, off = 0) { this._sync(); this._c('clearBuffer', b, i, K.UNSIGNED_INT, v[off], v[off + 1], v[off + 2], v[off + 3]); this._drew(); },
  clearBufferfi(b, i, depth, stencil) { this._sync(); this._c('clearBuffer', b, i, K.FLOAT, depth, stencil, 0, 0); this._drew(); },
  createQuery() { return this._w('WebGLQuery', this._c('createQuery')); },
  deleteQuery(q) { const id = this._o(q, 'WebGLQuery'); if (id > 0) this._c('deleteQuery', id); },
  isQuery(q) { return !!q && this._o(q, 'WebGLQuery') > 0 && this._c('isQuery', q[ID]); },
  beginQuery(t, q) { this._c('beginQuery', t, this._o(q, 'WebGLQuery', false)); },
  endQuery(t) { this._c('endQuery', t); },
  getQuery() { return null; },
  getQueryParameter(q, p) { return this._c('getQueryParameter', this._o(q, 'WebGLQuery', false), p); },
  createSampler() { return this._w('WebGLSampler', this._c('createSampler')); },
  deleteSampler(s) { const id = this._o(s, 'WebGLSampler'); if (id > 0) this._c('deleteSampler', id); },
  isSampler(s) { return !!s && this._o(s, 'WebGLSampler') > 0 && this._c('isSampler', s[ID]); },
  bindSampler(u, s) { this._c('bindSampler', u, this._o(s, 'WebGLSampler')); },
  samplerParameteri(s, p, v) { this._c('samplerParameter', this._o(s, 'WebGLSampler', false), p, v); },
  samplerParameterf(s, p, v) { this._c('samplerParameter', this._o(s, 'WebGLSampler', false), p, v); },
  getSamplerParameter(s, p) { return this._c('getSamplerParameter', this._o(s, 'WebGLSampler', false), p); },
  fenceSync(c, f) { return this._w('WebGLSync', this._c('fenceSync', c, f)); },
  isSync(s) { return !!s && this._o(s, 'WebGLSync') > 0 && this._c('isSync', s[ID]); },
  deleteSync(s) { const id = this._o(s, 'WebGLSync'); if (id > 0) this._c('deleteSync', id); },
  clientWaitSync(s) { this._o(s, 'WebGLSync', false); return this._c('clientWaitSync'); },
  waitSync(s) { this._o(s, 'WebGLSync', false); },
  getSyncParameter(s, p) { return this._c('getSyncParameter', this._o(s, 'WebGLSync', false), p); },
  createTransformFeedback() { return make(C.WebGLTransformFeedback, { [ID]: 0, [CTX]: this, _gen: this._gen }); },
  deleteTransformFeedback() {},
  isTransformFeedback(t) { return !!t && t[CTX] === this; },
  bindTransformFeedback() {},
  beginTransformFeedback() { this._err(K.INVALID_OPERATION); },
  endTransformFeedback() { this._err(K.INVALID_OPERATION); },
  pauseTransformFeedback() { this._err(K.INVALID_OPERATION); },
  resumeTransformFeedback() { this._err(K.INVALID_OPERATION); },
  transformFeedbackVaryings() {},
  getTransformFeedbackVarying() { return null; },
  bindBufferBase(t, i, b) { this._c('bindBufferBase', t, i, this._o(b, 'WebGLBuffer')); },
  bindBufferRange(t, i, b, off, size) { this._c('bindBufferRange', t, i, this._o(b, 'WebGLBuffer'), off, size); },
  getIndexedParameter(t, i) { const r = this._c('getIndexedParameter', t, i); return t === K.UNIFORM_BUFFER_BINDING || t === K.TRANSFORM_FEEDBACK_BUFFER_BINDING ? this._w('WebGLBuffer', r) : r; },
  getUniformIndices(p, names) { const r = this._c('getUniformIndices', this._o(p, 'WebGLProgram', false), Array.from(names).join(',')); return r && Array.from(r); },
  getActiveUniforms(p, idx, pname) {
    const r = this._c('getActiveUniforms', this._o(p, 'WebGLProgram', false), pname, ...Array.from(idx));
    return r && (pname === K.UNIFORM_IS_ROW_MAJOR ? r.map(Boolean) : Array.from(r));
  },
  getUniformBlockIndex(p, n) { return this._c('getUniformBlockIndex', this._o(p, 'WebGLProgram', false), String(n)); },
  getActiveUniformBlockParameter(p, i, n) {
    const r = this._c('getActiveUniformBlockParameter', this._o(p, 'WebGLProgram', false), i, n);
    return n === K.UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES && r ? new Uint32Array(r) : r;
  },
  getActiveUniformBlockName(p, i) { return this._c('getActiveUniformBlockName', this._o(p, 'WebGLProgram', false), i); },
  uniformBlockBinding(p, i, b) { this._c('uniformBlockBinding', this._o(p, 'WebGLProgram', false), i, b); },
  createVertexArray() { return this._w('WebGLVertexArrayObject', this._c('createVertexArray')); },
  deleteVertexArray(v) { const id = this._o(v, 'WebGLVertexArrayObject'); if (id > 0) this._c('deleteVertexArray', id); },
  isVertexArray(v) { return !!v && this._o(v, 'WebGLVertexArrayObject') > 0 && this._c('isVertexArray', v[ID]); },
  bindVertexArray(v) { this._c('bindVertexArray', this._o(v, 'WebGLVertexArrayObject')); },
};

function extension(ctx, name) {
  const ext = (consts, fns = {}) => Object.assign(Object.create(Object.prototype), consts, fns);
  switch (name) {
    case 'ANGLE_instanced_arrays': return ext({ VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE: 0x88FE }, {
      drawArraysInstancedANGLE: (m, f, n, i) => M2.drawArraysInstanced.call(ctx, m, f, n, i),
      drawElementsInstancedANGLE: (m, n, t, off, i) => M2.drawElementsInstanced.call(ctx, m, n, t, off, i),
      vertexAttribDivisorANGLE: (i, d) => M2.vertexAttribDivisor.call(ctx, i, d),
    });
    case 'OES_vertex_array_object': return ext({ VERTEX_ARRAY_BINDING_OES: 0x85B5 }, {
      createVertexArrayOES: () => { const id = ctx._c('createVertexArray'); return id ? make(C.WebGLVertexArrayObjectOES, { [ID]: id, [CTX]: ctx, _gen: ctx._gen }) : null; },
      deleteVertexArrayOES: (v) => M2.deleteVertexArray.call(ctx, v),
      isVertexArrayOES: (v) => M2.isVertexArray.call(ctx, v),
      bindVertexArrayOES: (v) => M2.bindVertexArray.call(ctx, v),
    });
    case 'OES_standard_derivatives': return ext({ FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8B8B });
    case 'OES_texture_half_float': return ext({ HALF_FLOAT_OES: 0x8D61 });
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
  if (ctx._lost) return ctx._err(K.INVALID_OPERATION);
  ctx._lost = true; ctx._lostError = true; ctx._restorable = false;
  setTimeout(() => {
    const ev = new WebGLContextEvent('webglcontextlost', { cancelable: true, statusMessage: '' });
    ctx._canvas.dispatchEvent(ev);
    ctx._restorable = ev.defaultPrevented;
  }, 0);
}

function restore(ctx) {
  if (!ctx._lost) return ctx._err(K.INVALID_OPERATION);
  setTimeout(() => {
    if (!ctx._restorable) return;
    ctx._gen++; ctx._objs = new Map(); ctx._exts = {}; ctx._bw = ctx._bh = -1; ctx._drawFb = 0;
    ctx._id = newContext(ctx._canvas, ctx._v2 ? 2 : 1, ctx._attrs);
    ctx._lost = false;
    ctx._canvas.dispatchEvent(new WebGLContextEvent('webglcontextrestored', {}));
  }, 0);
}

const WebGLRenderingContext = { WebGLRenderingContext: class extends Base {} }.WebGLRenderingContext;
const WebGL2RenderingContext = { WebGL2RenderingContext: class extends Base {} }.WebGL2RenderingContext;
for (const [Ctor, Kt, methods] of [[WebGLRenderingContext, K1, [M]], [WebGL2RenderingContext, K2, [M, M2]]]) {
  for (const src of methods) for (const k of Object.keys(src)) Object.defineProperty(Ctor.prototype, k, { value: src[k], writable: true, configurable: true, enumerable: true });
  for (const [k, v] of Object.entries(Kt)) {
    Object.defineProperty(Ctor, k, { value: v, enumerable: true });
    Object.defineProperty(Ctor.prototype, k, { value: v, enumerable: true });
  }
}
Object.assign(classes, { WebGLRenderingContext, WebGL2RenderingContext });

function newContext(canvas, version, a) {
  return N(OP.glContext, canvas.__sarko_id, version, +a.alpha, +a.depth, +a.stencil, +a.antialias, +a.premultipliedAlpha, +a.preserveDrawingBuffer, Math.max(1, canvas.width | 0), Math.max(1, canvas.height | 0));
}

// HTMLCanvasElement.getContext('webgl' | 'experimental-webgl' | 'webgl2', attributes).
function context(canvas, kind, opts) {
  const v2 = kind === 'webgl2';
  if (canvas._glctx) return canvas._glctx._v2 === v2 ? canvas._glctx : null;
  if (!N(OP.adapter)) return null;
  const o = opts && typeof opts === 'object' ? opts : {};
  const b = (v, d) => (v === undefined ? d : !!v);
  const attrs = { alpha: b(o.alpha, true), depth: b(o.depth, true), stencil: b(o.stencil, false), antialias: false, premultipliedAlpha: b(o.premultipliedAlpha, true),
    preserveDrawingBuffer: b(o.preserveDrawingBuffer, false), powerPreference: o.powerPreference || 'default', failIfMajorPerformanceCaveat: b(o.failIfMajorPerformanceCaveat, false), desynchronized: false, xrCompatible: false };
  const id = newContext(canvas, v2 ? 2 : 1, attrs);
  if (!id) return null;
  making = true;
  let ctx;
  try { ctx = Object.create((v2 ? WebGL2RenderingContext : WebGLRenderingContext).prototype); } finally { making = false; }
  Object.assign(ctx, { _id: id, _canvas: canvas, _v2: v2, _attrs: attrs, _objs: new Map(), _exts: {}, _gen: 1, _lost: false, _lostError: false, _bw: -1, _bh: -1, _drawFb: 0, _presenting: false });
  Object.defineProperty(canvas, '_glctx', { value: ctx, configurable: true });
  return ctx;
}

return { context, classes };
