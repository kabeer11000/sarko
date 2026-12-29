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
  // createImageBitmap for encoded images (Blob/ArrayBuffer) and ImageData: decoded pixels the
  // WebGPU copyExternalImageToTexture path reads (_rgba). Other sources keep web.js's behaviour.
  if (!g.ImageBitmap) {
    class ImageBitmap {
      constructor() { throw new TypeError('Illegal constructor'); }
      close() { this._rgba = null; this.width = this.height = 0; }
    }
    const bitmap = (w, h, rgba) => Object.assign(Object.create(ImageBitmap.prototype), { width: w, height: h, _rgba: rgba });
    const prev = g.createImageBitmap;
    g.ImageBitmap = ImageBitmap;
    g.createImageBitmap = function (src, ...rest) {
      // HTML createImageBitmap(): an empty crop rectangle or resize is refused before decoding.
      if (rest.length >= 4 && (!Number(rest[2]) || !Number(rest[3]))) return Promise.reject(new RangeError('The crop rect width or height is 0.'));
      const o = rest.length >= 4 ? rest[4] : rest[0];
      if (o && (o.resizeWidth !== undefined && !Number(o.resizeWidth) || o.resizeHeight !== undefined && !Number(o.resizeHeight))) return Promise.reject(new DOMException('The resize width or height is 0.', 'InvalidStateError'));
      const bytes = src instanceof ArrayBuffer ? new Uint8Array(src) : ArrayBuffer.isView(src) ? new Uint8Array(src.buffer, src.byteOffset, src.byteLength)
        : g.Blob && src instanceof g.Blob ? src._b : null;
      if (g.ImageData && src instanceof g.ImageData) return Promise.resolve(bitmap(src.width, src.height, new Uint8Array(src.data)));
      if (!bytes) return prev ? prev.call(this, src, ...rest) : Promise.resolve(src);
      const out = N(OP.decodeImage, bytes);
      if (!out) return Promise.reject(new DOMException('The source image could not be decoded.', 'InvalidStateError'));
      const dv = new DataView(out.buffer);
      return Promise.resolve(bitmap(dv.getUint32(0, true), dv.getUint32(4, true), out.subarray(8)));
    };
  }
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
