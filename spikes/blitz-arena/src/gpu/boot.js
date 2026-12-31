// WebGPU boot (src/gpu): body of function (N, OP), evaluated once per realm. Only cheap glue
// lives here: navigator.gpu, getContext('webgpu'), the flag namespaces and lazy class globals.
// The API itself (webgpu.js) is evaluated on first use, so pages without WebGPU pay nothing.
const g = globalThis;
let mod = null;
// Classes made on first use get their WebIDL @@toStringTag then (conform-last.js tags boot ones).
const tagged = (m) => {
  for (const [n, K] of Object.entries(m.classes || {})) if (typeof K === 'function' && K.prototype && !Object.prototype.hasOwnProperty.call(K.prototype, Symbol.toStringTag)) Object.defineProperty(K.prototype, Symbol.toStringTag, { value: n, configurable: true });
  return m;
};
const api = () => mod || (mod = tagged(new Function('N', 'OP', N(OP.module))(N, OP)));

// Selftest introspection (src/gpu/selftest.rs): [log entries, released, table objects, compositor canvases].
Object.defineProperty(g, '__sarko_gpu_stats', { value: () => Array.from(N(OP.stats)), configurable: true });
const flags = {
  GPUBufferUsage: { MAP_READ: 1, MAP_WRITE: 2, COPY_SRC: 4, COPY_DST: 8, INDEX: 16, VERTEX: 32, UNIFORM: 64, STORAGE: 128, INDIRECT: 256, QUERY_RESOLVE: 512 },
  GPUTextureUsage: { COPY_SRC: 1, COPY_DST: 2, TEXTURE_BINDING: 4, STORAGE_BINDING: 8, RENDER_ATTACHMENT: 16 },
  GPUMapMode: { READ: 1, WRITE: 2 },
  GPUShaderStage: { VERTEX: 1, FRAGMENT: 2, COMPUTE: 4 },
  GPUColorWrite: { RED: 1, GREEN: 2, BLUE: 4, ALPHA: 8, ALL: 15 },
};
if (g.isSecureContext !== false) {
  for (const [k, v] of Object.entries(flags)) if (!(k in g)) Object.defineProperty(g, k, { value: Object.freeze(v), writable: true, configurable: true });
  const NP = g.Navigator ? g.Navigator.prototype : g.navigator;
  if (NP && !('gpu' in NP)) Object.defineProperty(NP, 'gpu', { get() { return api().gpu; }, configurable: true, enumerable: true });
  const names = ['GPU', 'GPUAdapter', 'GPUAdapterInfo', 'GPUDevice', 'GPUQueue', 'GPUBuffer', 'GPUTexture', 'GPUTextureView', 'GPUSampler',
    'GPUBindGroupLayout', 'GPUPipelineLayout', 'GPUBindGroup', 'GPUShaderModule', 'GPUComputePipeline', 'GPURenderPipeline',
    'GPUCommandEncoder', 'GPUComputePassEncoder', 'GPURenderPassEncoder', 'GPURenderBundle', 'GPURenderBundleEncoder', 'GPUCommandBuffer', 'GPUQuerySet', 'GPUCanvasContext',
    'GPUSupportedLimits', 'GPUSupportedFeatures', 'GPUError', 'GPUValidationError', 'GPUOutOfMemoryError', 'GPUInternalError',
    'GPUPipelineError', 'GPUUncapturedErrorEvent', 'GPUDeviceLostInfo', 'GPUCompilationInfo', 'GPUCompilationMessage'];
  for (const n of names) {
    if (n in g) continue;
    Object.defineProperty(g, n, { get: () => api().classes[n], set(v) { Object.defineProperty(g, n, { value: v, writable: true, configurable: true }); }, configurable: true });
  }
  // No WebCodecs: three.js's WebGPU renderer tests `instanceof VideoFrame` on every texture.
  if (!('VideoFrame' in g)) Object.defineProperty(g, 'VideoFrame', { value: class VideoFrame { constructor() { throw new TypeError('WebCodecs is not supported'); } }, writable: true, configurable: true });
}
// ImageBitmap: straight RGBA bytes (`_rgba`), which texture uploads read. `__sarko_el` (here and on
// OffscreenCanvas) is the canvas element drawImage and patterns take in its place.
if (!g.ImageBitmap && g.document) {
  const surface = (w, h) => { const c = document.createElement('canvas'); c.width = w; c.height = h; return c; };
  const px = (d) => new Uint8Array(d.buffer, d.byteOffset, d.byteLength);
  class ImageBitmap {
    constructor() { throw new TypeError('Illegal constructor'); }
    close() { this._rgba = this._el = null; this.width = this.height = 0; }
    get __sarko_el() {
      if (!this._el && this._rgba) {
        const c = surface(this.width, this.height);
        c.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(this._rgba.buffer, this._rgba.byteOffset, this._rgba.byteLength), this.width, this.height), 0, 0);
        Object.defineProperty(this, '_el', { value: c, writable: true, configurable: true });
      }
      return this._el;
    }
  }
  const bitmap = (width, height, rgba) => {
    const b = Object.create(ImageBitmap.prototype);
    Object.defineProperty(b, '_rgba', { value: rgba, writable: true, configurable: true });
    return Object.assign(b, { width, height });
  };
  // The rectangle of `src` (anything drawImage takes) as a w x h bitmap.
  const cut = (src, sx, sy, sw, sh, w = sw, h = sh, smooth = true) => {
    const x = surface(w, h).getContext('2d');
    x.imageSmoothingEnabled = smooth;
    x.drawImage(src, sx, sy, sw, sh, 0, 0, w, h);
    return bitmap(w, h, px(x.getImageData(0, 0, w, h).data));
  };
  // HTML createImageBitmap(), decoding on other threads (bitmap.rs). ponytail: colorSpaceConversion and
  // premultiplyAlpha do nothing (the bytes stay straight, uploads premultiply as they are told).
  const decoding = new Map(); // id: [resolve, reject]
  const other = g.__sarko_web_bytes;
  g.__sarko_web_bytes = (id, buffer) => {
    const p = decoding.get(id);
    if (!p) return other(id, buffer);
    decoding.delete(id);
    if (!buffer || !buffer.byteLength) return p[1](new DOMException('The source image could not be decoded.', 'InvalidStateError'));
    const dv = new DataView(buffer);
    p[0](bitmap(dv.getUint32(0, true), dv.getUint32(4, true), new Uint8Array(buffer, 8)));
  };
  const make = async (src, rest) => {
    const crop = rest.length >= 4 ? rest.slice(0, 4).map((v) => Number(v) | 0) : null; // WebIDL long: wraps
    const o = (crop ? rest[4] : rest[0]) || {};
    if (crop && (!crop[2] || !crop[3])) throw new RangeError('The crop rect width or height is 0.');
    const side = (v) => (v === undefined ? v : Number(v) >>> 0); // unsigned long
    const rw = side(o.resizeWidth), rh = side(o.resizeHeight);
    if (rw === 0 || rh === 0) throw new DOMException('The resize width or height is 0.', 'InvalidStateError');
    // More than a tab can hold must be refused: running out of memory ends the process.
    const fits = (w, h) => { if (!(w * h <= 1 << 28)) throw new DOMException('The image is too large.', 'InvalidStateError'); };
    const bytes = g.Blob && src instanceof g.Blob ? src._b : null;
    const size = crop || rw !== undefined || rh !== undefined;
    let b, flip = o.imageOrientation === 'flipY';
    if (g.ImageData && src instanceof g.ImageData) b = bitmap(src.width, src.height, px(src.data).slice());
    else if (src instanceof ImageBitmap) {
      if (!src._rgba) throw new DOMException('The image source is detached.', 'InvalidStateError');
      b = bitmap(src.width, src.height, src._rgba);
    } else if (bytes) {
      b = await new Promise((ok, no) => decoding.set(N(OP.decodeImage, bytes, flip && !size ? 1 : 0), [ok, no]));
      if (!size) return b; // turned over already
    } else if (src && (src.__sarko_el || src.__sarko_id !== undefined)) {
      const w = src.naturalWidth ?? src.videoWidth ?? src.width, h = src.naturalHeight ?? src.videoHeight ?? src.height;
      if (!(w > 0 && h > 0)) throw new DOMException('The image source has no pixels.', 'InvalidStateError');
      fits(w, h);
      b = cut(src, 0, 0, w, h);
    } else throw new TypeError("Failed to execute 'createImageBitmap' on 'Window': The provided value is not an image source.");
    const [x, y, w, h] = crop ? [Math.min(crop[0], crop[0] + crop[2]), Math.min(crop[1], crop[1] + crop[3]), Math.abs(crop[2]), Math.abs(crop[3])] : [0, 0, b.width, b.height];
    const W = Math.trunc(rw ?? (rh ? Math.ceil(w * rh / h) : w)), H = Math.trunc(rh ?? (rw ? Math.ceil(h * rw / w) : h));
    fits(W, H);
    if (crop || W !== w || H !== h) b = cut(b, x, y, w, h, W, H, o.resizeQuality !== 'pixelated');
    if (flip) {
      const row = W * 4, from = b._rgba, to = new Uint8Array(from.length);
      for (let i = 0; i < H; i++) to.set(from.subarray(i * row, (i + 1) * row), (H - 1 - i) * row);
      b = bitmap(W, H, to);
    }
    return b;
  };
  // A canvas that is not in the document. ponytail: windows only; a worker has no canvas natives.
  const size = (v) => { v = Number(v); if (!(v >= 0 && v <= Number.MAX_SAFE_INTEGER)) throw new TypeError('OffscreenCanvas: bad size'); return Math.trunc(v); };
  class OffscreenCanvas extends EventTarget {
    #c;
    constructor(w, h) {
      if (arguments.length < 2) throw new TypeError(`Failed to construct 'OffscreenCanvas': 2 arguments required, but only ${arguments.length} present.`);
      super();
      this.#c = surface(size(w), size(h));
      Object.defineProperty(this.#c, '__sarko_off', { value: this });
    }
    get __sarko_el() { return this.#c; }
    get width() { return this.#c.width; }
    set width(v) { this.#c.width = size(v); }
    get height() { return this.#c.height; }
    set height(v) { this.#c.height = size(v); }
    getContext(kind, options = undefined) {
      if (!['2d', 'webgl', 'webgl2', 'bitmaprenderer', 'webgpu'].includes(String(kind))) throw new TypeError(`Failed to execute 'getContext' on 'OffscreenCanvas': '${kind}' is not a valid context type.`);
      return this.#c.getContext(kind, options);
    }
    convertToBlob(options = undefined) {
      return new Promise((ok, no) => {
        if (!this.width || !this.height) throw new DOMException('The canvas has no pixels.', 'IndexSizeError');
        this.#c.toBlob((b) => (b ? ok(b) : no(new DOMException('Encoding failed.', 'EncodingError'))), options && options.type, options && options.quality);
      });
    }
    transferToImageBitmap() {
      const c = this.#c;
      if (!c.width || !c.height) throw new DOMException('The canvas has no pixels.', 'InvalidStateError');
      const b = cut(this, 0, 0, c.width, c.height), x = c.getContext('2d');
      // The canvas is blank after; its context's state stays.
      if (x) { x.save(); x.resetTransform(); x.clearRect(0, 0, c.width, c.height); x.restore(); }
      return b;
    }
  }
  const own = (k, value) => Object.defineProperty(g, k, { value, writable: true, configurable: true });
  own('ImageBitmap', ImageBitmap);
  own('OffscreenCanvas', OffscreenCanvas);
  own('createImageBitmap', function createImageBitmap(src, ...rest) { return make(src, rest); });
}
// WebGL (webgl.js, evaluated on the first WebGL context) and getContext for both APIs.
let glmod = null;
const gl = () => glmod || (glmod = tagged(new Function('N', 'OP', N(OP.glModule))(N, OP)));
const glNames = ['WebGLRenderingContext', 'WebGL2RenderingContext', 'WebGLObject', 'WebGLBuffer', 'WebGLFramebuffer', 'WebGLProgram', 'WebGLRenderbuffer',
  'WebGLShader', 'WebGLTexture', 'WebGLVertexArrayObject', 'WebGLSampler', 'WebGLQuery', 'WebGLSync', 'WebGLTransformFeedback', 'WebGLUniformLocation',
  'WebGLActiveInfo', 'WebGLShaderPrecisionFormat', 'WebGLContextEvent'];
for (const n of glNames) {
  if (n in g) continue;
  Object.defineProperty(g, n, { get: () => gl().classes[n], set(v) { Object.defineProperty(g, n, { value: v, writable: true, configurable: true }); }, configurable: true });
}
const C = g.HTMLCanvasElement && g.HTMLCanvasElement.prototype;
if (C) {
  const prev = C.getContext;
  C.getContext = function (kind, opts) {
    const k = String(kind);
    if (k === 'webgpu' && g.isSecureContext !== false) return api().canvasContext(this);
    if (k === 'webgl' || k === 'experimental-webgl' || k === 'webgl2') {
      if (mod && mod.owns(this)) return null;
      return gl().context(this, k === 'webgl2' ? 'webgl2' : 'webgl', opts);
    }
    if (glmod && glmod.owns(this)) return null;
    return prev.call(this, kind, opts);
  };
}
