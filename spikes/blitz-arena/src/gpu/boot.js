// WebGPU boot (src/gpu): body of function (N, OP), evaluated once per realm. Only cheap glue
// lives here: navigator.gpu, getContext('webgpu'), the flag namespaces and lazy class globals.
// The API itself (webgpu.js) is evaluated on first use, so pages without WebGPU pay nothing.
const g = globalThis;
let mod = null;
const api = () => mod || (mod = new Function('N', 'OP', N(OP.module))(N, OP));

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
    'GPUCommandEncoder', 'GPUComputePassEncoder', 'GPURenderPassEncoder', 'GPUCommandBuffer', 'GPUQuerySet', 'GPUCanvasContext',
    'GPUSupportedLimits', 'GPUSupportedFeatures', 'GPUError', 'GPUValidationError', 'GPUOutOfMemoryError', 'GPUInternalError',
    'GPUPipelineError', 'GPUUncapturedErrorEvent', 'GPUDeviceLostInfo', 'GPUCompilationInfo', 'GPUCompilationMessage'];
  for (const n of names) {
    if (n in g) continue;
    Object.defineProperty(g, n, { get: () => api().classes[n], set(v) { Object.defineProperty(g, n, { value: v, writable: true, configurable: true }); }, configurable: true });
  }
  const C = g.HTMLCanvasElement && g.HTMLCanvasElement.prototype;
  if (C) {
    const prev = C.getContext;
    C.getContext = function (kind, opts) {
      if (String(kind) === 'webgpu') return api().canvasContext(this);
      return prev.call(this, kind, opts);
    };
  }
}
