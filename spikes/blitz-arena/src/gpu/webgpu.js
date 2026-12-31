// WebGPU API (src/gpu; spec: https://www.w3.org/TR/webgpu/). Body of function (N, OP), evaluated
// on first use by boot.js; returns { gpu, canvasContext, classes }.
// Every GPU object is a wrapper holding an id into the tab's table (src/gpu/table.rs).
// Descriptors travel as JSON with wrappers replaced by their ids. Encoders record commands into
// an array sent once at finish() (one native call per command buffer, not per draw).
'use strict';
const g = globalThis;
const ID = Symbol('gpu id');
const DEV = Symbol('gpu device');
const illegal = () => { throw new TypeError('Illegal constructor'); };
let making = false; // wrappers are only made here
const make = (C, props) => { making = true; try { return Object.assign(new C(), props); } finally { making = false; } };
// Wrappers with an arena id (below the transient range) tell Rust when they are collected,
// so the object and its description go away (src/gpu/mod.rs op 995).
const TRANSIENT = 1 << 30;
const collected = typeof FinalizationRegistry === 'function' ? new FinalizationRegistry((id) => N(OP.release, id)) : null;
const track = (o) => { if (collected && o[ID] < TRANSIENT) collected.register(o, o[ID]); return o; };
// GPU objects as "#<id>" (src/gpu/desc.rs id()).
const json = (d) => JSON.stringify(d === undefined ? {} : d, (k, v) => (v && typeof v === 'object' && v[ID] !== undefined ? '#' + v[ID] : v));
const domErr = (name, msg) => new DOMException(msg, name);
// Native ops throw Errors whose message starts with the WebIDL error name (table.rs Ret::Throw).
const native = N;
N = (...a) => {
  try { return native(...a); } catch (e) {
    const m = /^(TypeError|OperationError): ([^]*)$/.exec(String(e && e.message));
    throw !m ? e : m[1] === 'TypeError' ? new TypeError(m[2]) : domErr(m[1], m[2]);
  }
};
const bytesOf = (data, off = 0, size) => {
  // (ArrayBuffer | ArrayBufferView, element offset, element count) -> Uint8Array view.
  if (data instanceof ArrayBuffer || (g.SharedArrayBuffer && data instanceof SharedArrayBuffer)) {
    const len = size === undefined ? data.byteLength - off : size;
    if (off < 0 || len < 0 || off + len > data.byteLength) throw domErr('OperationError', 'data range out of bounds');
    return new Uint8Array(data, off, len);
  }
  if (ArrayBuffer.isView(data)) {
    const el = data.BYTES_PER_ELEMENT || 1, n = data.byteLength / el;
    const cnt = size === undefined ? n - off : size;
    if (off < 0 || cnt < 0 || off + cnt > n) throw domErr('OperationError', 'data range out of bounds');
    return new Uint8Array(data.buffer, data.byteOffset + off * el, cnt * el);
  }
  throw new TypeError('expected an ArrayBuffer or ArrayBufferView');
};

// GPUExtent3D (sequence or dictionary) as [w, h, d].
const ext = (s) => (s && typeof s[Symbol.iterator] === 'function' ? Array.from(s) : [s.width, s.height ?? 1, s.depthOrArrayLayers ?? 1]);

class GPUObjectBase { constructor() { if (!making) illegal(); this.label = ''; } }
const base = (name) => { const C = class extends GPUObjectBase {}; Object.defineProperty(C, 'name', { value: name }); Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name }); return C; };

// ------------------------------------------------------------------ errors
class GPUError { constructor(message = '') { this.message = String(message); } }
class GPUValidationError extends GPUError {}
class GPUOutOfMemoryError extends GPUError {}
class GPUInternalError extends GPUError {}
const ERRS = [GPUValidationError, GPUOutOfMemoryError, GPUInternalError];
const FILTERS = ['validation', 'out-of-memory', 'internal'];
class GPUPipelineError extends DOMException {
  constructor(message = '', options = {}) { super(message, 'GPUPipelineError'); this.reason = options.reason; }
}
class GPUUncapturedErrorEvent extends Event {
  constructor(type, init) { super(type, init); this.error = init && init.error; }
}
class GPUDeviceLostInfo { constructor(reason, message) { if (!making) illegal(); this.reason = reason; this.message = message; } }
class GPUCompilationMessage { constructor() { if (!making) illegal(); } }
class GPUCompilationInfo { constructor() { if (!making) illegal(); } }

// ------------------------------------------------------------------ limits and features
class GPUSupportedFeatures {
  constructor() { if (!making) illegal(); }
  get size() { return this[VALS].size; }
  has(k) { return this[VALS].has(k); }
  keys() { return this[VALS].keys(); } values() { return this[VALS].values(); } entries() { return this[VALS].entries(); }
  forEach(f, t) { this[VALS].forEach((v) => f.call(t, v, v, this)); }
  [Symbol.iterator]() { return this[VALS].values(); }
}
const LIMITS = ['maxTextureDimension1D', 'maxTextureDimension2D', 'maxTextureDimension3D', 'maxTextureArrayLayers', 'maxBindGroups',
  'maxBindGroupsPlusVertexBuffers', 'maxBindingsPerBindGroup', 'maxDynamicUniformBuffersPerPipelineLayout', 'maxDynamicStorageBuffersPerPipelineLayout',
  'maxSampledTexturesPerShaderStage', 'maxSamplersPerShaderStage', 'maxStorageBuffersPerShaderStage', 'maxStorageTexturesPerShaderStage',
  'maxUniformBuffersPerShaderStage', 'maxUniformBufferBindingSize', 'maxStorageBufferBindingSize', 'minUniformBufferOffsetAlignment',
  'minStorageBufferOffsetAlignment', 'maxVertexBuffers', 'maxBufferSize', 'maxVertexAttributes', 'maxVertexBufferArrayStride',
  'maxInterStageShaderVariables', 'maxColorAttachments', 'maxColorAttachmentBytesPerSample', 'maxComputeWorkgroupStorageSize',
  'maxComputeInvocationsPerWorkgroup', 'maxComputeWorkgroupSizeX', 'maxComputeWorkgroupSizeY', 'maxComputeWorkgroupSizeZ', 'maxComputeWorkgroupsPerDimension',
  'maxStorageBuffersInVertexStage', 'maxStorageBuffersInFragmentStage', 'maxStorageTexturesInVertexStage', 'maxStorageTexturesInFragmentStage'];
// WebGPU limits wgpu does not report: their defaults (also the only values a device gets).
const LIMIT_DEFAULTS = { maxBindGroupsPlusVertexBuffers: 24, maxInterStageShaderVariables: 16, maxColorAttachmentBytesPerSample: 32,
  maxStorageBuffersInVertexStage: 8, maxStorageBuffersInFragmentStage: 8, maxStorageTexturesInVertexStage: 4, maxStorageTexturesInFragmentStage: 4 };
const VALS = Symbol('values');
class GPUSupportedLimits { constructor() { if (!making) illegal(); } }
for (const k of LIMITS) Object.defineProperty(GPUSupportedLimits.prototype, k, { get() { const v = this[VALS][k]; return v === undefined ? LIMIT_DEFAULTS[k] : v; }, enumerable: true, configurable: true });
const limits = (v) => make(GPUSupportedLimits, { [VALS]: v || {} });
const DEFAULTS = Symbol('default limits'); // on a GPUAdapter: wgpu's defaults by WebGPU name
// requiredLimits (a record: own keys) -> the limits wgpu knows. OperationError for unknown names,
// values better than the adapter's, or alignments that are not powers of two; values worse than
// the default are raised to it.
function requiredLimits(req, adapter) {
  const out = {};
  for (const k of Object.keys(req || {})) {
    let v = req[k];
    if (v === undefined) continue;
    if (!LIMITS.includes(k)) throw domErr('OperationError', `unknown limit '${k}'`);
    v = Number(v);
    if (!(v >= 0 && v <= Number.MAX_SAFE_INTEGER)) throw new TypeError(`limit '${k}' is out of range`); // [EnforceRange]
    v = Math.trunc(v);
    const align = k.startsWith('min'), have = adapter.limits[k], def = adapter[DEFAULTS][k] ?? LIMIT_DEFAULTS[k];
    if (align && !(v > 0 && v <= 2 ** 31 && Number.isInteger(Math.log2(v)))) throw domErr('OperationError', `limit '${k}' must be a power of two`);
    if (align ? v < have : v > have) throw domErr('OperationError', `limit '${k}' is better than the adapter's ${have}`);
    if (align ? v > def : v < def) v = def;
    if (k in adapter.limits[VALS]) out[k] = v;
  }
  return out;
}
class GPUAdapterInfo { constructor() { if (!making) illegal(); } }

// ------------------------------------------------------------------ resources
const GPUBuffer = base('GPUBuffer');
Object.defineProperties(GPUBuffer.prototype, {
  size: { get() { return this._size; } }, usage: { get() { return this._usage; } }, mapState: { get() { return this._state; } },
});
Object.assign(GPUBuffer.prototype, {
  mapAsync(mode, offset = 0, size) {
    const sz = size === undefined ? Math.max(0, this._size - offset) : size;
    if (this[DEV]._destroyed) return new Promise((_, reject) => setTimeout(() => reject(domErr('AbortError', 'the device was destroyed')), 0)); // from the device timeline: not before a task
    if (this._state !== 'unmapped') { N(OP.mapAsync, this[ID], mode, offset, sz); touch(this[DEV]); return Promise.reject(domErr('OperationError', 'buffer is not unmapped')); } // Rust reports the validation error
    this._state = 'pending';
    const ticket = (this._ticket = {});
    // Mapped (and validated) now, so error scopes around the call see its errors; the promise
    // settles in a microtask, and unmap() before then aborts it.
    const r = N(OP.mapAsync, this[ID], mode, offset, sz);
    touch(this[DEV]);
    return new Promise((resolve, reject) => queueMicrotask(() => {
      if (this._ticket !== ticket) return reject(domErr('AbortError', 'unmapped before the mapping completed'));
      this._ticket = null;
      if (r === '') { this._state = 'mapped'; this._mode = mode; this._ranges = []; resolve(); } else { this._state = 'unmapped'; reject(domErr('OperationError', r)); }
    }));
  },
  getMappedRange(offset = 0, size) {
    if (this._state !== 'mapped') throw domErr('OperationError', 'buffer is not mapped');
    const sz = size === undefined ? Math.max(0, this._size - offset) : size;
    for (const [o, b] of this._ranges) if (offset < o + b.byteLength && o < offset + sz) throw domErr('OperationError', 'overlapping getMappedRange');
    const ab = N(OP.getMapped, this[ID], offset, sz).buffer;
    this._ranges.push([offset, ab]);
    return ab;
  },
  unmap() {
    if (this._state === 'pending') { this._ticket = null; this._state = 'unmapped'; N(OP.unmap, this[ID]); return; }
    if (this._state !== 'mapped') return;
    if (this._mode !== 1) for (const [o, ab] of this._ranges) if (ab.byteLength) N(OP.writeMapped, this[ID], o, new Uint8Array(ab));
    for (const [, ab] of this._ranges) if (ab.transfer) try { ab.transfer(); } catch (e) {} // detach
    this._ranges = []; this._state = 'unmapped';
    N(OP.unmap, this[ID]);
  },
  destroy() { if (this._state !== 'unmapped') this.unmap(); this._state = 'unmapped'; N(OP.destroy, this[ID]); },
});

const GPUTexture = base('GPUTexture');
for (const k of ['width', 'height', 'depthOrArrayLayers', 'mipLevelCount', 'sampleCount', 'dimension', 'format', 'usage']) Object.defineProperty(GPUTexture.prototype, k, { get() { return this._d[k]; } });
Object.assign(GPUTexture.prototype, {
  createView(desc = {}) { const id = N(OP.view, this[ID], json(desc)); return track(make(GPUTextureView, { [ID]: id, _fmt: desc.format || this._d.format, _samples: this._d.sampleCount, label: desc.label || '' })); },
  destroy() { N(OP.destroy, this[ID]); },
});
const GPUTextureView = base('GPUTextureView');
const GPUSampler = base('GPUSampler');
const GPUBindGroupLayout = base('GPUBindGroupLayout');
const GPUPipelineLayout = base('GPUPipelineLayout');
const GPUBindGroup = base('GPUBindGroup');
const GPUCommandBuffer = base('GPUCommandBuffer');
const GPUQuerySet = base('GPUQuerySet');
Object.assign(GPUQuerySet.prototype, { destroy() { N(OP.destroy, this[ID]); } });
Object.defineProperties(GPUQuerySet.prototype, { type: { get() { return this._type; } }, count: { get() { return this._count; } } });
const GPUShaderModule = base('GPUShaderModule');
GPUShaderModule.prototype.getCompilationInfo = function () {
  const msgs = JSON.parse(N(OP.compilationInfo, this[ID])).map((m) => make(GPUCompilationMessage, m));
  return Promise.resolve(make(GPUCompilationInfo, { messages: Object.freeze(msgs) }));
};
const pipelineBase = (name) => {
  const C = base(name);
  C.prototype.getBindGroupLayout = function (index) { const id = N(OP.getBindGroupLayout, this[ID], String(index >>> 0)); return track(make(GPUBindGroupLayout, { [ID]: id, [DEV]: this[DEV] })); };
  return C;
};
const GPUComputePipeline = pipelineBase('GPUComputePipeline');
const GPURenderPipeline = pipelineBase('GPURenderPipeline');

// ------------------------------------------------------------------ uncaptured errors
// Errors are collected per device in Rust; one drain per task that used the device.
const touch = (dev) => {
  if (!dev || dev._drain) return;
  dev._drain = true;
  setTimeout(() => {
    dev._drain = false;
    const list = JSON.parse(N(OP.errors, dev[ID]) || '[]');
    for (const [kind, msg] of list) {
      const ev = new GPUUncapturedErrorEvent('uncapturederror', { error: new ERRS[kind](msg), cancelable: true });
      dev._firing = true;
      let handled;
      try { handled = !dev.dispatchEvent(ev); } finally { dev._firing = false; }
      if (!handled && !dev._listened) console.warn('WebGPU: ' + msg);
    }
  }, 0);
};

// ------------------------------------------------------------------ device
class GPUQueue extends GPUObjectBase {
  submit(cbs) { N(OP.submit, this[DEV][ID], Array.from(cbs, (c) => c[ID]).join(',')); touch(this[DEV]); }
  writeBuffer(buffer, offset, data, dataOffset = 0, size) {
    const b = bytesOf(data, dataOffset, size);
    if (b.byteLength % 4) throw domErr('OperationError', 'writeBuffer size must be a multiple of 4');
    N(OP.writeBuffer, this[DEV][ID], buffer[ID], offset, b); touch(this[DEV]);
  }
  writeTexture(destination, data, dataLayout, size) {
    const off = dataLayout.offset || 0;
    const b = bytesOf(data, 0);
    N(OP.writeTexture, this[DEV][ID], json({ destination, dataLayout: { ...dataLayout, offset: 0 }, size }), b.subarray(off)); touch(this[DEV]);
  }
  onSubmittedWorkDone() { return new Promise((r) => queueMicrotask(() => { N(OP.workDone, this[DEV][ID]); r(); })); }
  copyExternalImageToTexture(source, destination, copySize) {
    const from = source.source, src = from && !from._rgba && from.__sarko_el ? from.__sarko_el : from, d = { destination, size: copySize, origin: source.origin, flipY: !!source.flipY, premultipliedAlpha: !!destination.premultipliedAlpha };
    let node = -1, bytes = null, w = 0, h = 0;
    if (g.ImageData && src instanceof ImageData) { bytes = src.data; w = src.width; h = src.height; }
    else if (src && src._rgba) { bytes = src._rgba; w = src.width; h = src.height; }
    else if (src && src.tagName === 'CANVAS' && !contexts.has(src)) {
      const c = src.getContext('2d');
      if (c) { const id = c.getImageData(0, 0, src.width, src.height); bytes = id.data; w = id.width; h = id.height; }
    }
    else if (src && src.__sarko_id !== undefined) node = src.__sarko_id;
    if (node < 0 && !bytes) throw domErr('OperationError', 'unsupported copyExternalImageToTexture source');
    if (N(OP.copyExternal, this[DEV][ID], json(d), node, bytes ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength) : null, w, h) === false) throw domErr('SecurityError', 'The external image is from another origin');
    touch(this[DEV]);
  }
}

// Pipeline-overridable constants are WebIDL doubles: NaN and infinities are TypeErrors.
const finite = (stage) => {
  for (const v of Object.values((stage && stage.constants) || {})) if (!Number.isFinite(Number(v))) throw new TypeError('pipeline constants must be finite');
};

class GPUDevice extends EventTarget {
  constructor() { if (!making) illegal(); super(); this.label = ''; this._onerr = null; }
  // ponytail: hidden while our own dispatch runs, since prelude.js invoke() also calls
  // target['on' + type] after the listeners (twice, out of order); drop when invoke registers
  // handler attributes as listeners.
  get onuncapturederror() { return this._firing ? null : this._onerr; }
  // An event handler attribute: one listener that keeps its place while the handler changes.
  set onuncapturederror(f) {
    const was = this._onerr;
    this._onerr = typeof f === 'function' ? f : null;
    if (!this._hl) this._hl = (e) => { if (this._onerr && this._onerr.call(this, e) === false) e.preventDefault(); };
    if (was && !this._onerr) this.removeEventListener('uncapturederror', this._hl);
    if (!was && this._onerr) { this.addEventListener('uncapturederror', this._hl); this._listened = true; }
  }
  addEventListener(t, f, o) { if (t === 'uncapturederror') this._listened = true; return super.addEventListener(t, f, o); }
  _make(C, op, desc, extra) { const id = N(op, this[ID], json(desc)); touch(this); return track(make(C, { [ID]: id, [DEV]: this, label: (desc && desc.label) || '', ...extra })); }
  destroy() {
    this._destroyed = true;
    if (this._lostResolve) { N(OP.deviceDestroy, this[ID]); this._lostResolve(make(GPUDeviceLostInfo, { reason: 'destroyed', message: 'device destroyed' })); this._lostResolve = null; }
  }
  createBuffer(desc) {
    if (desc.mappedAtCreation && desc.size % 4) throw new RangeError('mappedAtCreation size must be a multiple of 4');
    const b = this._make(GPUBuffer, OP.buffer, desc, { _size: desc.size, _usage: desc.usage, _state: desc.mappedAtCreation ? 'mapped' : 'unmapped', _mode: 2, _ranges: [] });
    return b;
  }
  createTexture(desc) {
    const a = ext(desc.size), size = { width: a[0], height: a[1] ?? 1, depthOrArrayLayers: a[2] ?? 1 };
    const d = { ...size, mipLevelCount: desc.mipLevelCount ?? 1, sampleCount: desc.sampleCount ?? 1, dimension: desc.dimension || '2d', format: desc.format, usage: desc.usage };
    return this._make(GPUTexture, OP.texture, { ...desc, size, viewFormats: desc.viewFormats ? Array.from(desc.viewFormats) : undefined }, { _d: d });
  }
  createSampler(desc = {}) { return this._make(GPUSampler, OP.sampler, desc); }
  importExternalTexture() { throw domErr('NotSupportedError', 'importExternalTexture is not supported yet'); }
  createBindGroupLayout(desc) { return this._make(GPUBindGroupLayout, OP.bindGroupLayout, desc); }
  createPipelineLayout(desc) { return this._make(GPUPipelineLayout, OP.pipelineLayout, { ...desc, bindGroupLayouts: Array.from(desc.bindGroupLayouts) }); }
  createBindGroup(desc) {
    const entries = Array.from(desc.entries || [], (e) => ({ binding: e.binding, resource: e.resource && e.resource[ID] === undefined && e.resource.buffer ? { buffer: e.resource.buffer, offset: e.resource.offset, size: e.resource.size } : e.resource }));
    return this._make(GPUBindGroup, OP.bindGroup, { label: desc.label, layout: desc.layout, entries });
  }
  createShaderModule(desc) { return this._make(GPUShaderModule, OP.shader, { label: desc.label, code: String(desc.code) }); }
  createComputePipeline(desc) { finite(desc.compute); return this._make(GPUComputePipeline, OP.computePipeline, desc); }
  createRenderPipeline(desc) { finite(desc.vertex); finite(desc.fragment); return this._make(GPURenderPipeline, OP.renderPipeline, desc); }
  _async(f) {
    N(OP.pushScope, this[ID], 0); N(OP.pushScope, this[ID], 2);
    let p, thrown;
    try { p = f(); } catch (x) { thrown = x; }
    const internal = N(OP.popScope, this[ID]), validation = N(OP.popScope, this[ID]);
    const e = validation || internal;
    if (thrown) return Promise.reject(thrown);
    if (e && e !== '!empty') return Promise.reject(new GPUPipelineError(JSON.parse(e)[1], { reason: validation ? 'validation' : 'internal' }));
    return Promise.resolve(p);
  }
  createComputePipelineAsync(desc) { return this._async(() => this.createComputePipeline(desc)); }
  createRenderPipelineAsync(desc) { return this._async(() => this.createRenderPipeline(desc)); }
  createCommandEncoder(desc = {}) { return make(GPUCommandEncoder, { [DEV]: this, label: desc.label || '', _c: [], _open: null }); }
  createRenderBundleEncoder(desc) {
    const d = { colorFormats: Array.from(desc.colorFormats), depthStencilFormat: desc.depthStencilFormat, sampleCount: desc.sampleCount ?? 1, maxColors: this.limits.maxColorAttachments, maxBytes: this.limits.maxColorAttachmentBytesPerSample };
    N(OP.validate, this[ID], '', json(d)); touch(this);
    return make(GPURenderBundleEncoder, { [DEV]: this, _e: { _c: [] }, _sig: signature(d.colorFormats, d.depthStencilFormat, d.sampleCount), label: desc.label || '' });
  }
  createQuerySet(desc) { return this._make(GPUQuerySet, OP.querySet, desc, { _type: desc.type, _count: desc.count }); }
  pushErrorScope(filter) {
    const i = FILTERS.indexOf(filter);
    if (i < 0) throw new TypeError('invalid GPUErrorFilter');
    N(OP.pushScope, this[ID], i);
  }
  popErrorScope() {
    const r = N(OP.popScope, this[ID]);
    if (r === '!empty') return Promise.reject(domErr('OperationError', 'error scope stack is empty'));
    if (!r) return Promise.resolve(null);
    const [kind, msg] = JSON.parse(r);
    return Promise.resolve(new ERRS[kind](msg));
  }
}

// ------------------------------------------------------------------ encoders
// Attachment formats of a pass or bundle; null when a view's format is unknown.
const signature = (colors, depth, samples) => {
  if (Array.from(colors).includes(undefined)) return null;
  const c = Array.from(colors, (f) => f || '');
  while (c.length && !c[c.length - 1]) c.pop();
  return c.join() + '|' + (depth || '') + '|' + samples;
};

// Encoder state (open, locked while a pass is open, ended): misuse is a validation error,
// never an exception. `_bad` is the first error that finish() reports.
class GPUCommandEncoder extends GPUObjectBase {
  // Without arguments: only the state check, nothing recorded.
  _rec(...c) {
    if (this._ended) this._fail('the encoder is finished');
    else if (this._open) this._bad ||= 'a pass is still open';
    else { if (c.length) this._c.push(c); return true; }
    return false;
  }
  _fail(msg) { N(OP.validate, this[DEV][ID], msg); touch(this[DEV]); }
  _begin(C, desc, extra, ...c) {
    const ok = this._rec(...c);
    const p = make(C, { _e: this, _dead: !ok, _depth: 0, label: desc.label || '', ...extra });
    if (ok) this._open = p;
    return p;
  }
  beginComputePass(desc = {}) { return this._begin(GPUComputePassEncoder, desc, {}, 'cp'); }
  beginRenderPass(desc) {
    const colors = Array.from(desc.colorAttachments || [], (a) => (a ? { ...a, clearValue: a.clearValue && typeof a.clearValue[Symbol.iterator] === 'function' ? Array.from(a.clearValue) : a.clearValue } : null));
    const ds = desc.depthStencilAttachment, depth = ds && ds.view;
    const fmt = (v) => v && (v._fmt || (v._d && v._d.format));
    const view = colors.map((a) => a && a.view).concat(depth).find(Boolean);
    const sig = signature(colors.map((a) => (a ? fmt(a.view) : null)), fmt(depth), (view && (view._samples || (view._d && view._d.sampleCount))) || 1);
    const p = this._begin(GPURenderPassEncoder, desc, { _sig: sig }, 'rp', { colorAttachments: colors, depthStencilAttachment: ds, occlusionQuerySet: desc.occlusionQuerySet });
    if (ds && ds.depthLoadOp === 'clear' && /^depth/.test(fmt(depth)) && !(ds.depthClearValue >= 0 && ds.depthClearValue <= 1)) this._bad ||= 'depthClearValue must be given, in [0, 1]';
    return p;
  }
  copyBufferToBuffer(src, a, b, c, d) {
    if (typeof a === 'object') this._rec('c2b', src, 0, a, 0, b === undefined ? null : b); // (src, dst[, size])
    else this._rec('c2b', src, a, b, c, d === undefined ? null : d);
  }
  copyBufferToTexture(src, dst, size) { this._rec('b2t', src, dst, ext(size)); }
  copyTextureToBuffer(src, dst, size) { this._rec('t2b', src, dst, ext(size)); }
  copyTextureToTexture(src, dst, size) { this._rec('t2t', src, dst, ext(size)); }
  clearBuffer(buf, offset = 0, size) { this._rec('clr', buf, offset, size === undefined ? null : size); }
  resolveQuerySet(qs, first, count, dst, dstOffset) { this._rec('rqs', qs, first, count, dst, dstOffset); }
  writeTimestamp() {}
  pushDebugGroup() { if (this._rec()) this._depth = (this._depth || 0) + 1; }
  popDebugGroup() { if (this._rec() && !this._depth) this._bad ||= 'popDebugGroup without a group'; else if (this._depth) this._depth--; }
  insertDebugMarker() { this._rec(); }
  finish(desc = {}) {
    const dev = this[DEV];
    const error = this._ended ? 'the encoder is finished' : this._open ? 'a pass is still open' : this._bad || (this._depth ? 'unbalanced debug groups' : null);
    this._ended = true;
    if (error) this._fail(error);
    const id = error ? 0 : N(OP.finish, dev[ID], json(this._c));
    this._c = [];
    touch(dev);
    return make(GPUCommandBuffer, { [ID]: id, label: desc.label || '' });
  }
}
class PassBase extends GPUObjectBase {
  _rec(...c) {
    if (this._ended) this._e._fail('the pass has ended');
    else if (!this._dead && !this._e._ended) { if (c.length) this._e._c.push(c); return true; }
    return false;
  }
  setPipeline(p) { this._rec('pip', p); }
  setBindGroup(i, bg, offs, start, len) {
    const o = offs === undefined ? [] : ArrayBuffer.isView(offs) ? Array.from(offs.subarray(start || 0, (start || 0) + (len ?? offs.length - (start || 0)))) : Array.from(offs);
    this._rec('bg', i, bg || null, o);
  }
  end() {
    if (this._ended || this._e._ended) return this._e._fail('the pass or its encoder has ended');
    if (!this._dead) {
      if (this._depth) this._e._bad ||= 'unbalanced debug groups';
      this._e._c.push(['end']); this._e._open = null;
    }
    this._ended = true;
  }
  pushDebugGroup() { if (this._rec()) this._depth++; }
  popDebugGroup() { if (this._rec() && !this._depth) this._e._bad ||= 'popDebugGroup without a group'; else if (this._depth) this._depth--; }
  insertDebugMarker() { this._rec(); }
}
class GPUComputePassEncoder extends PassBase {
  dispatchWorkgroups(x, y = 1, z = 1) { this._rec('wg', x, y, z); }
  dispatchWorkgroupsIndirect(b, off) { this._rec('wgi', b, off); }
}
class GPURenderPassEncoder extends PassBase {
  setVertexBuffer(slot, b, off = 0, size) { this._rec('vb', slot, b, off, size === undefined ? null : size); }
  setIndexBuffer(b, fmt, off = 0, size) { this._rec('ib', b, fmt, off, size === undefined ? null : size); }
  draw(vc, ic = 1, fv = 0, fi = 0) { this._rec('d', vc, ic, fv, fi); }
  drawIndexed(c, ic = 1, fi = 0, bv = 0, finst = 0) { this._rec('di', c, ic, fi, bv, finst); }
  drawIndirect(b, off) { this._rec('dind', b, off); }
  drawIndexedIndirect(b, off) { this._rec('diind', b, off); }
  setViewport(x, y, w, h, mn, mx) { this._rec('vp', x, y, w, h, mn, mx); }
  setScissorRect(x, y, w, h) { this._rec('sc', x, y, w, h); }
  setBlendConstant(c) { this._rec('bc', Array.isArray(c) ? c : c && c[Symbol.iterator] ? Array.from(c) : c); }
  setStencilReference(r) { this._rec('sr', r); }
  beginOcclusionQuery(i) { this._rec('oq', i); }
  endOcclusionQuery() { this._rec('eoq'); }
  // A bundle is its recorded commands, replayed into the pass.
  // ponytail: pipeline and bindings stay set afterwards (the spec clears them).
  executeBundles(bundles) {
    for (const b of bundles) {
      if (this._sig && b._sig && b._sig !== this._sig) this._e._bad ||= 'render bundle formats differ from the pass';
      for (const c of b._c) this._rec(...c);
    }
  }
}
class GPURenderBundle extends GPUObjectBase {}
class GPURenderBundleEncoder extends PassBase {
  _fail(msg) { N(OP.validate, this[DEV][ID], msg); touch(this[DEV]); }
  _rec(...c) {
    if (this._ended) this._fail('the render bundle encoder is finished');
    else { if (c.length) this._e._c.push(c); return true; }
    return false;
  }
  finish(desc = {}) {
    if (this._ended) this._fail('the render bundle encoder is finished');
    else if (this._depth) this._fail('unbalanced debug groups');
    this._ended = true;
    return make(GPURenderBundle, { [DEV]: this[DEV], _c: this._e._c.splice(0), _sig: this._sig, label: desc.label || '' });
  }
}
GPURenderBundleEncoder.prototype._depth = 0;
for (const m of ['setVertexBuffer', 'setIndexBuffer', 'draw', 'drawIndexed', 'drawIndirect', 'drawIndexedIndirect'])
  Object.defineProperty(GPURenderBundleEncoder.prototype, m, Object.getOwnPropertyDescriptor(GPURenderPassEncoder.prototype, m));
delete GPURenderBundleEncoder.prototype.end;

// ------------------------------------------------------------------ adapter
class GPUAdapter {
  constructor() { if (!making) illegal(); }
  requestDevice(desc = {}) {
    try {
      // An adapter gives out one device (spec: its state becomes "consumed").
      if (this._consumed) throw domErr('OperationError', 'the adapter already created a device');
      const d = { requiredFeatures: Array.from(desc.requiredFeatures || []), requiredLimits: requiredLimits(desc.requiredLimits, this) };
      for (const f of d.requiredFeatures) if (!this.features.has(f)) throw new TypeError(`feature '${f}' is not supported`);
      const id = N(OP.device, 0, json(d));
      let lostResolve;
      const dev = make(GPUDevice, {});
      dev[ID] = id;
      dev.label = (desc && desc.label) || '';
      Object.defineProperties(dev, {
        features: { value: make(GPUSupportedFeatures, { [VALS]: new Set(d.requiredFeatures) }), enumerable: true },
        // What was asked for over the defaults, not the device's (the renderer's may be higher).
        limits: { value: limits({ ...this[DEFAULTS], ...d.requiredLimits }), enumerable: true },
        adapterInfo: { value: this.info, enumerable: true },
        lost: { value: new Promise((r) => (lostResolve = r)), enumerable: true },
      });
      dev._lostResolve = lostResolve;
      const queue = make(GPUQueue, { [DEV]: dev, label: (desc.defaultQueue && desc.defaultQueue.label) || '' });
      Object.defineProperty(dev, 'queue', { value: queue, enumerable: true });
      this._consumed = true;
      return Promise.resolve(dev);
    } catch (e) {
      const m = String(e && e.message || e);
      if (e instanceof TypeError || m.startsWith('TypeError')) return Promise.reject(new TypeError(m.replace(/^TypeError: /, '')));
      return Promise.reject(domErr('OperationError', m.replace(/^OperationError: /, '')));
    }
  }
}

class GPU {
  constructor() { if (!making) illegal(); }
  requestAdapter(opts = {}) {
    if (opts.forceFallbackAdapter || ![undefined, 'core', 'compatibility'].includes(opts.featureLevel)) return Promise.resolve(null);
    const s = N(OP.adapter);
    if (!s) return Promise.resolve(null);
    const v = JSON.parse(s);
    const a = make(GPUAdapter, {});
    Object.defineProperties(a, {
      features: { value: make(GPUSupportedFeatures, { [VALS]: new Set(v.features) }), enumerable: true },
      limits: { value: limits(v.limits), enumerable: true },
      info: { value: make(GPUAdapterInfo, v.info), enumerable: true },
      isFallbackAdapter: { value: false, enumerable: true },
      [DEFAULTS]: { value: v.defaults },
    });
    return Promise.resolve(a);
  }
  getPreferredCanvasFormat() { return 'bgra8unorm'; }
  get wgslLanguageFeatures() { return this._wlf || (this._wlf = make(GPUSupportedFeatures, { [VALS]: new Set() })); }
}

// ------------------------------------------------------------------ canvas
const contexts = new WeakMap();
class GPUCanvasContext {
  constructor() { if (!making) illegal(); }
  configure(c) {
    if (!c || !c.device) throw new TypeError('configure: device is required');
    if (!['bgra8unorm', 'rgba8unorm', 'rgba16float'].includes(c.format)) throw new TypeError(`configure: unsupported format '${c.format}'`);
    this._cfg = { device: c.device, format: c.format, usage: c.usage ?? 16, viewFormats: c.viewFormats || [], colorSpace: c.colorSpace || 'srgb', toneMapping: c.toneMapping || { mode: 'standard' }, alphaMode: c.alphaMode || 'opaque' };
    this._tex = null;
  }
  unconfigure() { this._cfg = null; this._tex = null; }
  getConfiguration() { return this._cfg ? { ...this._cfg } : null; }
  getCurrentTexture() {
    const c = this._cfg;
    if (!c) throw domErr('InvalidStateError', 'canvas context is not configured');
    if (this._tex) return this._tex;
    const el = this.canvas, w = el.width, h = el.height;
    const id = N(OP.canvasTexture, c.device[ID], el.__sarko_id, w, h, c.format, c.usage);
    this._tex = make(GPUTexture, { [ID]: id, [DEV]: c.device, _d: { width: w, height: h, depthOrArrayLayers: 1, mipLevelCount: 1, sampleCount: 1, dimension: '2d', format: c.format, usage: c.usage } });
    // Present after the task that rendered (the page submits before returning to the loop).
    setTimeout(() => {
      const t = this._tex; this._tex = null;
      if (t && this._cfg) N(OP.present, c.device[ID], t[ID], el.__sarko_id, c.alphaMode);
    }, 0);
    return this._tex;
  }
}

const gpu = make(GPU, {});
const classes = {
  GPU, GPUAdapter, GPUAdapterInfo, GPUDevice, GPUQueue, GPUBuffer, GPUTexture, GPUTextureView, GPUSampler, GPUBindGroupLayout,
  GPUPipelineLayout, GPUBindGroup, GPUShaderModule, GPUComputePipeline, GPURenderPipeline, GPUCommandEncoder, GPUComputePassEncoder,
  GPURenderPassEncoder, GPURenderBundle, GPURenderBundleEncoder, GPUCommandBuffer, GPUQuerySet, GPUCanvasContext, GPUSupportedLimits, GPUSupportedFeatures, GPUError,
  GPUValidationError, GPUOutOfMemoryError, GPUInternalError, GPUPipelineError, GPUUncapturedErrorEvent, GPUDeviceLostInfo,
  GPUCompilationInfo, GPUCompilationMessage,
};
return {
  gpu,
  classes,
  canvasContext(el) {
    let c = contexts.get(el);
    if (!c) { c = make(GPUCanvasContext, { canvas: el }); contexts.set(el, c); }
    return c;
  },
  owns: (el) => contexts.has(el),
};
