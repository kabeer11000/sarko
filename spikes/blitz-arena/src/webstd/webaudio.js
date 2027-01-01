// Web Audio (https://webaudio.github.io/web-audio-api/): interfaces and argument checks. The
// graph, AudioParam timelines, all processing and the output are native (webstd/webaudio, ops
// 1250..=1269). AudioWorklet, ScriptProcessorNode and media sources are absent.
// Lazily evaluated by web.js as the body of function (N); returns the interface objects.
'use strict';
const OP = { create: 1250, drop: 1251, node: 1252, set: 1253, connect: 1254, disconnect: 1255, data: 1256, sched: 1257, auto: 1258, value: 1259, render: 1260, output: 1261, read: 1262, live: 1263, release: 1264, decode: 1265, autoplay: 1266 };
const PUMP = 0, SYNC = 1, RESUME = 2, STOP = 3;
const Q = 128, FMAX = 3.4028234663852886e38;
const MODES = ['max', 'clamped-max', 'explicit'], INTERPRETATIONS = ['speakers', 'discrete'], RATES = ['a-rate', 'k-rate'];
const TOKEN = {};
const S = new WeakMap();
const gone = new FinalizationRegistry((id) => N(OP.drop, id));
const released = new FinalizationRegistry(([context, node]) => N(OP.release, context, node));

const fail = (name, message) => { throw new DOMException(message || name, name); };
const double = (v) => { v = Number(v); if (!Number.isFinite(v)) throw new TypeError('The provided double value is non-finite.'); return v; };
const float = (v) => { v = Math.fround(double(v)); if (!Number.isFinite(v)) throw new TypeError('The provided float value is out of range.'); return v; };
const time = (v) => { v = double(v); if (v < 0) throw new RangeError('The time must not be negative.'); return v; };
const slot = (o, C) => { if (!(o instanceof C) || !S.has(o)) throw new TypeError('Illegal invocation'); return S.get(o); };
const dict = (o) => {
  if (o === undefined || o === null) return {};
  if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError('The options are not an object.');
  return o;
};
const member = (list, v) => { const i = list.indexOf(String(v)); if (i < 0) throw new TypeError(`'${v}' is not a valid enum value.`); return i; };
const floats = (u8) => new Float32Array(u8.buffer, u8.byteOffset, u8.byteLength / 4);
const isFloat32 = (a) => { if (!(a instanceof Float32Array)) throw new TypeError('A Float32Array is required.'); };
const accessor = (C, name, get, set) => Object.defineProperty(C.prototype, name, { get, set, enumerable: true, configurable: true });
const readonly = (C, names, read) => { for (const n of names) accessor(C, n, function () { return read(slot(this, C), n); }); };

// on<type> attributes: event dispatch calls them (prelude.js invoke), so only the value is kept.
const handlers = new WeakMap();
function handler(C, type) {
  accessor(C, `on${type}`, function () { return handlers.get(this)?.[type] ?? null; }, function (fn) {
    let m = handlers.get(this);
    if (!m) handlers.set(this, m = {});
    m[type] = typeof fn === 'function' ? fn : null;
  });
}

// ------------------------------------------------------------------------------ AudioBuffer
class AudioBuffer {
  constructor(options) {
    if (options === null || typeof options !== 'object') throw new TypeError('AudioBufferOptions are required.');
    let { length, numberOfChannels = 1, sampleRate } = options;
    if (length === undefined || sampleRate === undefined) throw new TypeError('length and sampleRate are required.');
    length >>>= 0;
    numberOfChannels >>>= 0;
    sampleRate = float(sampleRate);
    if (numberOfChannels < 1 || numberOfChannels > 32 || length < 1 || sampleRate < 3000 || sampleRate > 768000) fail('NotSupportedError', 'The buffer parameters are out of range.');
    S.set(this, { length, sampleRate, data: Array.from({ length: numberOfChannels }, () => new Float32Array(length)) });
  }
  getChannelData(channel) {
    const s = slot(this, AudioBuffer);
    if (arguments.length < 1) throw new TypeError('A channel is required.');
    channel >>>= 0;
    if (channel >= s.data.length) fail('IndexSizeError', 'No such channel.');
    return s.data[channel];
  }
  copyFromChannel(destination, channelNumber, bufferOffset = 0) {
    isFloat32(destination);
    const data = this.getChannelData(channelNumber), at = bufferOffset >>> 0;
    if (at < data.length) destination.set(data.subarray(at, at + destination.length));
  }
  copyToChannel(source, channelNumber, bufferOffset = 0) {
    isFloat32(source);
    const data = this.getChannelData(channelNumber), at = bufferOffset >>> 0;
    if (at < data.length) data.set(source.subarray(0, data.length - at), at);
  }
}
readonly(AudioBuffer, ['length', 'sampleRate'], (s, n) => s[n]);
readonly(AudioBuffer, ['numberOfChannels', 'duration'], (s, n) => (n === 'duration' ? s.length / s.sampleRate : s.data.length));
// "Acquire the content": the native side works on a copy.
// As browsers do, the caller keeps its arrays (the spec's detaching would break pages that
// keep them). A buffer the page transferred away is silent.
const planar = (buffer) => {
  const { data, length } = S.get(buffer), all = new Float32Array(length * data.length);
  if (!data.some((d) => d.length !== length)) data.forEach((d, c) => all.set(d, c * length));
  return all;
};

// ------------------------------------------------------------------------------ AudioParam
class AudioParam {
  constructor(token, state) {
    if (token !== TOKEN) throw new TypeError('Illegal constructor');
    S.set(this, state);
  }
  get value() { const s = slot(this, AudioParam); return N(OP.value, s.context, s.node, s.index); }
  set value(v) { const s = slot(this, AudioParam); automate(s, 'value', float(v), 0); }
  get automationRate() { return RATES[slot(this, AudioParam).rate]; }
  set automationRate(v) {
    const s = slot(this, AudioParam), rate = RATES.indexOf(String(v));
    if (rate < 0) return;
    if (s.fixed && rate !== s.rate) fail('InvalidStateError', 'The automation rate of this AudioParam cannot change.');
    s.rate = rate;
    automate(s, 'rate', rate, 0);
  }
  setValueAtTime(value, startTime) {
    if (arguments.length < 2) throw new TypeError('2 arguments required.');
    automate(slot(this, AudioParam), 'set', float(value), time(startTime));
    return this;
  }
  linearRampToValueAtTime(value, endTime) {
    if (arguments.length < 2) throw new TypeError('2 arguments required.');
    automate(slot(this, AudioParam), 'lin', float(value), time(endTime));
    return this;
  }
  exponentialRampToValueAtTime(value, endTime) {
    if (arguments.length < 2) throw new TypeError('2 arguments required.');
    value = float(value);
    endTime = double(endTime);
    if (value === 0) throw new RangeError('The target of an exponential ramp must not be zero.');
    automate(slot(this, AudioParam), 'exp', value, time(endTime));
    return this;
  }
  setTargetAtTime(target, startTime, timeConstant) {
    if (arguments.length < 3) throw new TypeError('3 arguments required.');
    target = float(target);
    startTime = time(startTime);
    timeConstant = float(timeConstant);
    if (timeConstant < 0) throw new RangeError('The time constant must not be negative.');
    automate(slot(this, AudioParam), 'target', target, startTime, timeConstant);
    return this;
  }
  setValueCurveAtTime(values, startTime, duration) {
    if (arguments.length < 3) throw new TypeError('3 arguments required.');
    const s = slot(this, AudioParam), curve = Float32Array.from(values, float);
    startTime = double(startTime);
    duration = double(duration);
    if (curve.length < 2) fail('InvalidStateError', 'A value curve needs at least two values.');
    if (startTime < 0 || duration <= 0) throw new RangeError('The start time and duration must be positive.');
    automate(s, 'curve', 0, startTime, duration, curve);
    return this;
  }
  cancelScheduledValues(cancelTime) { automate(slot(this, AudioParam), 'cancel', 0, time(cancelTime)); return this; }
  cancelAndHoldAtTime(cancelTime) { automate(slot(this, AudioParam), 'hold', 0, time(cancelTime)); return this; }
}
function automate(s, kind, value, at, extra = 0, curve = '') {
  if (!N(OP.auto, s.context, s.node, s.index, kind, value, at, extra, curve)) fail('NotSupportedError', 'The automation event overlaps a value curve.');
}
readonly(AudioParam, ['defaultValue', 'minValue', 'maxValue'], (s, n) => s[n]);

// ------------------------------------------------------------------------------ AudioNode
function setChannelCount(s, v) {
  v >>>= 0;
  const r = s.rules;
  if (r.count !== undefined && v !== r.count) fail('InvalidStateError', 'channelCount cannot change.');
  if (r.destination && v > r.max) fail('IndexSizeError', 'channelCount exceeds maxChannelCount.');
  if (v < 1 || v > (r.max || 32)) fail('NotSupportedError', 'channelCount is out of range.');
  s.channels = v;
  N(OP.set, s.context, s.id, 'channelCount', v);
}
function setMode(s, v) {
  if (s.rules.mode !== undefined && v !== s.rules.mode) fail('InvalidStateError', 'channelCountMode cannot change.');
  if (s.rules.pair && v === 0) fail('NotSupportedError', "channelCountMode 'max' is not supported.");
  s.mode = v;
  N(OP.set, s.context, s.id, 'channelCountMode', v);
}
function setInterpretation(s, v) {
  if (s.rules.interpretation !== undefined && v !== s.rules.interpretation) fail('InvalidStateError', 'channelInterpretation cannot change.');
  s.interpretation = v;
  N(OP.set, s.context, s.id, 'channelInterpretation', v);
}

class AudioNode extends EventTarget {
  constructor(token) {
    if (token !== TOKEN) throw new TypeError('Illegal constructor');
    super();
  }
  get channelCount() { return slot(this, AudioNode).channels; }
  set channelCount(v) { setChannelCount(slot(this, AudioNode), v); }
  get channelCountMode() { return MODES[slot(this, AudioNode).mode]; }
  set channelCountMode(v) { const s = slot(this, AudioNode), m = MODES.indexOf(String(v)); if (m >= 0) setMode(s, m); }
  get channelInterpretation() { return INTERPRETATIONS[slot(this, AudioNode).interpretation]; }
  set channelInterpretation(v) { const s = slot(this, AudioNode), m = INTERPRETATIONS.indexOf(String(v)); if (m >= 0) setInterpretation(s, m); }

  connect(destination, output = 0, input = 0) {
    const s = slot(this, AudioNode);
    const param = destination instanceof AudioParam;
    if (!param && !(destination instanceof AudioNode)) throw new TypeError('The destination is not an AudioNode or AudioParam.');
    const d = S.get(destination);
    if (d.owner !== s.owner) fail('InvalidAccessError', 'The destination belongs to another context.');
    output >>>= 0;
    input >>>= 0;
    if (output >= s.outputs) fail('IndexSizeError', 'No such output.');
    if (!param && input >= d.inputs) fail('IndexSizeError', 'No such input.');
    const edge = param ? { to: destination, output, input: 0, node: d.node, pin: d.index } : { to: destination, output, input, node: d.id, pin: -1 };
    if (!s.edges.some((e) => e.to === edge.to && e.output === output && e.input === edge.input)) {
      s.edges.push(edge);
      N(OP.connect, s.context, s.id, output, edge.node, edge.input, edge.pin);
    }
    return param ? undefined : destination;
  }
  disconnect(target = undefined, output = undefined, input = undefined) {
    const s = slot(this, AudioNode);
    let match = () => true;
    if (arguments.length && typeof target !== 'object') {
      const o = target >>> 0;
      if (o >= s.outputs) fail('IndexSizeError', 'No such output.');
      match = (e) => e.output === o;
    } else if (arguments.length) {
      if (!(target instanceof AudioNode) && !(target instanceof AudioParam)) throw new TypeError('The destination is not an AudioNode or AudioParam.');
      let o, i;
      if (output !== undefined && (o = output >>> 0) >= s.outputs) fail('IndexSizeError', 'No such output.');
      if (input !== undefined && (i = input >>> 0) >= S.get(target).inputs) fail('IndexSizeError', 'No such input.');
      match = (e) => e.to === target && (o === undefined || e.output === o) && (i === undefined || e.input === i);
      if (!s.edges.some(match)) fail('InvalidAccessError', 'The destination is not connected.');
    }
    s.edges = s.edges.filter((e) => {
      if (!match(e)) return true;
      N(OP.disconnect, s.context, s.id, e.output, e.node, e.input, e.pin);
      return false;
    });
  }
}
readonly(AudioNode, ['context', 'numberOfInputs', 'numberOfOutputs'], (s, n) => (n === 'context' ? s.owner : n === 'numberOfInputs' ? s.inputs : s.outputs));

// Make the native node behind `node`. `spec.params`: [name, default, min, max, rate, fixed].
function init(node, context, options, spec) {
  if (!(context instanceof BaseAudioContext)) throw new TypeError('A BaseAudioContext is required.');
  const o = dict(options), c = S.get(context);
  const { kind, inputs = 1, outputs = 1, channels = 2, mode = 0, interpretation = 0, params = [], rules = {}, max = 0 } = spec;
  const id = N(OP.node, c.id, kind, inputs, outputs, channels, mode, interpretation, params.map((p) => [p[1], p[2], p[3], p[4] || 0].join(',')).join(';'), max);
  const s = { owner: context, context: c.id, id, inputs, outputs, channels, mode, interpretation, rules, edges: [], params: {} };
  S.set(node, s);
  // The destination and the listener live as long as the context.
  if (kind !== 'destination' && kind !== 'listener') released.register(node, [c.id, id]);
  params.forEach(([name, value, min, top, rate = 0, fixed = false], index) => {
    s.params[name] = new AudioParam(TOKEN, { owner: context, context: c.id, node: id, index, defaultValue: Math.fround(value), minValue: min, maxValue: top, rate, fixed, inputs: 1, holder: node });
  });
  if (o.channelCount !== undefined) setChannelCount(s, o.channelCount);
  if (o.channelCountMode !== undefined) setMode(s, member(MODES, o.channelCountMode));
  if (o.channelInterpretation !== undefined) setInterpretation(s, member(INTERPRETATIONS, o.channelInterpretation));
  for (const [name] of params) if (o[name] !== undefined) s.params[name].value = o[name];
  return s;
}
const params = (C, list) => { for (const [n] of list) accessor(C, n, function () { return slot(this, C).params[n]; }); };
// Plain attributes mirrored natively: check(value) returns the stored value, or undefined to ignore.
function attribute(C, name, check, native = Number) {
  accessor(C, name, function () { return slot(this, C)[name]; }, function (v) {
    const s = slot(this, C), value = check(v, s);
    if (value === undefined) return;
    s[name] = value;
    N(OP.set, s.context, s.id, name, native(value));
  });
}
const enumeration = (C, name, list) => attribute(C, name, (v) => (list.includes(String(v)) ? String(v) : undefined), (v) => list.indexOf(v));
// Constructor options of such attributes.
function apply(node, s, options, names, lists = {}) {
  const o = dict(options);
  for (const n of names) {
    if (o[n] === undefined) continue;
    if (lists[n]) member(lists[n], o[n]);
    node[n] = o[n];
  }
}

class AudioDestinationNode extends AudioNode {
  get maxChannelCount() { return slot(this, AudioDestinationNode).maxChannels; }
}

class AudioScheduledSourceNode extends AudioNode {
  start(when = 0) { startSource(slot(this, AudioScheduledSourceNode), this, time(when), 0, -1); }
  stop(when = 0) {
    const s = slot(this, AudioScheduledSourceNode);
    when = time(when);
    if (!s.started) fail('InvalidStateError', 'The source was not started.');
    N(OP.sched, s.context, s.id, 'stop', when, 0, -1);
  }
}
handler(AudioScheduledSourceNode, 'ended');
function startSource(s, node, when, offset, duration) {
  if (s.started) fail('InvalidStateError', 'The source was already started.');
  s.started = true;
  const c = S.get(s.owner);
  c.sources.set(s.id, node);
  N(OP.sched, s.context, s.id, 'start', when, offset, duration);
  if (!c.live) return;
  // As Chrome: a context held back by the autoplay policy starts with a source after a gesture.
  if (c.state === 'suspended' && !c.held && !c.closed && allowed()) run(s.owner, c);
  else wake(s.owner, c);
}

const nyquist = (context) => S.get(context).sampleRate / 2;
const WAVES = ['sine', 'square', 'sawtooth', 'triangle', 'custom'];
class PeriodicWave {
  constructor(context, options = {}) {
    if (!(context instanceof BaseAudioContext)) throw new TypeError('A BaseAudioContext is required.');
    const o = dict(options);
    let real = o.real === undefined ? undefined : Float32Array.from(o.real, float);
    let imag = o.imag === undefined ? undefined : Float32Array.from(o.imag, float);
    if (real && imag && real.length !== imag.length) fail('IndexSizeError', 'real and imag differ in length.');
    const length = (real || imag || [0, 0]).length;
    if (length < 2) fail('IndexSizeError', 'At least two coefficients are required.');
    if (!real && !imag) imag = new Float32Array([0, 1]);
    real ||= new Float32Array(length);
    imag ||= new Float32Array(length);
    const data = new Float32Array(length * 2);
    data.set(real);
    data.set(imag, length);
    S.set(this, { data, normalize: o.disableNormalization ? 0 : 1 });
  }
}
function setWave(s, wave) {
  if (!(wave instanceof PeriodicWave)) throw new TypeError('A PeriodicWave is required.');
  const w = S.get(wave);
  N(OP.data, s.context, s.id, 'wave', w.data, w.normalize);
  s.type = 'custom';
}
const oscParams = (context) => [['frequency', 440, -nyquist(context), nyquist(context)], ['detune', 0, -153600, 153600]];
class OscillatorNode extends AudioScheduledSourceNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const s = init(this, context, options, { kind: 'oscillator', inputs: 0, params: context instanceof BaseAudioContext ? oscParams(context) : [] });
    s.type = 'sine';
    const o = dict(options);
    if (o.type !== undefined) member(WAVES, o.type);
    if (o.periodicWave !== undefined) setWave(s, o.periodicWave);
    else if (o.type !== undefined) this.type = o.type;
  }
  setPeriodicWave(wave) { setWave(slot(this, OscillatorNode), wave); }
}
params(OscillatorNode, [['frequency'], ['detune']]);
attribute(OscillatorNode, 'type', (v) => {
  if (String(v) === 'custom') fail('InvalidStateError', "'custom' is set with setPeriodicWave().");
  return WAVES.includes(String(v)) ? String(v) : undefined;
}, (v) => WAVES.indexOf(v));

const SOURCE = [['playbackRate', 1, -FMAX, FMAX, 1, true], ['detune', 0, -FMAX, FMAX, 1, true]];
function acquire(s) {
  if (!s.buffer) return N(OP.data, s.context, s.id, 'buffer', '', 0);
  const b = S.get(s.buffer);
  N(OP.set, s.context, s.id, 'bufferRate', b.sampleRate);
  N(OP.data, s.context, s.id, 'buffer', planar(s.buffer), b.data.length);
}
function setBuffer(s, buffer, apply, once = false) {
  if (buffer !== null && !(buffer instanceof AudioBuffer)) throw new TypeError('The buffer is not an AudioBuffer.');
  if (buffer !== null) {
    if (s.bufferSet && once) fail('InvalidStateError', 'The buffer was already set.');
    s.bufferSet = true;
  }
  s.buffer = buffer;
  apply();
}
class AudioBufferSourceNode extends AudioScheduledSourceNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const s = init(this, context, options, { kind: 'source', inputs: 0, params: SOURCE });
    Object.assign(s, { buffer: null, loop: false, loopStart: 0, loopEnd: 0 });
    apply(this, s, options, ['buffer', 'loop', 'loopStart', 'loopEnd']);
  }
  get buffer() { return slot(this, AudioBufferSourceNode).buffer; }
  set buffer(v) { const s = slot(this, AudioBufferSourceNode); setBuffer(s, v === undefined ? null : v, () => { if (s.started) acquire(s); }, true); }
  start(when = 0, offset = 0, duration = undefined) {
    const s = slot(this, AudioBufferSourceNode);
    when = time(when);
    offset = time(offset);
    duration = duration === undefined ? -1 : time(duration);
    if (s.started) fail('InvalidStateError', 'The source was already started.');
    acquire(s);
    startSource(s, this, when, offset, duration);
  }
}
params(AudioBufferSourceNode, SOURCE);
attribute(AudioBufferSourceNode, 'loop', (v) => !!v);
attribute(AudioBufferSourceNode, 'loopStart', double);
attribute(AudioBufferSourceNode, 'loopEnd', double);

const CONSTANT = [['offset', 1, -FMAX, FMAX]];
class ConstantSourceNode extends AudioScheduledSourceNode {
  constructor(context, options = {}) { super(TOKEN); init(this, context, options, { kind: 'constant', inputs: 0, params: CONSTANT }); }
}
params(ConstantSourceNode, CONSTANT);

// ponytail: the element keeps playing straight to the speakers and this node is silent, so the
// graph's gain and effects do not reach it (and an analyser sees nothing). Its samples are
// decoded in the broker (media/player.rs); routing them means a PCM tap per player, sent here.
const tapped = new WeakSet();
class MediaElementAudioSourceNode extends AudioNode {
  constructor(context, options) {
    super(TOKEN);
    const el = dict(options).mediaElement;
    if (!(context instanceof AudioContext)) throw new TypeError('An AudioContext is required.');
    if (!(el instanceof HTMLMediaElement)) throw new TypeError('mediaElement must be an HTMLMediaElement.');
    if (tapped.has(el)) fail('InvalidStateError', 'The element already has a source node.');
    init(this, context, {}, { kind: 'constant', inputs: 0, params: CONSTANT }).mediaElement = el; // never started: silence
    tapped.add(el);
  }
  get mediaElement() { return slot(this, MediaElementAudioSourceNode).mediaElement; }
}

const GAIN = [['gain', 1, -FMAX, FMAX]];
class GainNode extends AudioNode {
  constructor(context, options = {}) { super(TOKEN); init(this, context, options, { kind: 'gain', params: GAIN }); }
}
params(GainNode, GAIN);

class DelayNode extends AudioNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const o = dict(options), max = o.maxDelayTime === undefined ? 1 : double(o.maxDelayTime);
    if (!(max > 0 && max < 180)) fail('NotSupportedError', 'maxDelayTime must be between 0 and 180 seconds.');
    init(this, context, options, { kind: 'delay', max, params: [['delayTime', 0, 0, max]] });
  }
}
params(DelayNode, [['delayTime']]);

const FILTERS = ['lowpass', 'highpass', 'bandpass', 'lowshelf', 'highshelf', 'peaking', 'notch', 'allpass'];
function frequencyResponse(node, C, frequencyHz, magResponse, phaseResponse) {
  const s = slot(node, C);
  for (const a of [frequencyHz, magResponse, phaseResponse]) isFloat32(a);
  const n = frequencyHz.length;
  if (magResponse.length !== n || phaseResponse.length !== n) fail('InvalidAccessError', 'The arrays differ in length.');
  const out = floats(N(OP.read, s.context, s.id, 'response', frequencyHz));
  magResponse.set(out.subarray(0, n));
  phaseResponse.set(out.subarray(n));
}
const biquadParams = (context) => [['frequency', 350, 0, nyquist(context)], ['detune', 0, -153600, 153600], ['Q', 1, -FMAX, FMAX], ['gain', 0, -FMAX, 1541.273681640625]];
class BiquadFilterNode extends AudioNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const s = init(this, context, options, { kind: 'biquad', params: context instanceof BaseAudioContext ? biquadParams(context) : [] });
    s.type = 'lowpass';
    apply(this, s, options, ['type'], { type: FILTERS });
  }
  getFrequencyResponse(frequencyHz, magResponse, phaseResponse) { frequencyResponse(this, BiquadFilterNode, frequencyHz, magResponse, phaseResponse); }
}
params(BiquadFilterNode, [['frequency'], ['detune'], ['Q'], ['gain']]);
enumeration(BiquadFilterNode, 'type', FILTERS);

class IIRFilterNode extends AudioNode {
  constructor(context, options) {
    super(TOKEN);
    if (!options || options.feedforward === undefined || options.feedback === undefined) throw new TypeError('feedforward and feedback are required.');
    const feedforward = Float64Array.from(options.feedforward, double), feedback = Float64Array.from(options.feedback, double);
    for (const c of [feedforward, feedback]) if (c.length < 1 || c.length > 20) fail('NotSupportedError', 'Between 1 and 20 coefficients are required.');
    if (feedback[0] === 0 || feedforward.every((v) => v === 0)) fail('InvalidStateError', 'The coefficients make no filter.');
    const s = init(this, context, options, { kind: 'iir' });
    N(OP.data, s.context, s.id, 'feedforward', feedforward, 0);
    N(OP.data, s.context, s.id, 'feedback', feedback, 0);
  }
  getFrequencyResponse(frequencyHz, magResponse, phaseResponse) { frequencyResponse(this, IIRFilterNode, frequencyHz, magResponse, phaseResponse); }
}

const OVERSAMPLE = ['none', '2x', '4x'];
class WaveShaperNode extends AudioNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const s = init(this, context, options, { kind: 'shaper' });
    s.curve = null;
    s.oversample = 'none';
    apply(this, s, options, ['curve', 'oversample'], { oversample: OVERSAMPLE });
  }
  get curve() { const c = slot(this, WaveShaperNode).curve; return c && c.slice(); }
  set curve(v) {
    const s = slot(this, WaveShaperNode);
    const curve = v === null || v === undefined ? null : Float32Array.from(v, float);
    if (curve && curve.length < 2) fail('InvalidStateError', 'The curve needs at least two values.');
    s.curve = curve;
    N(OP.data, s.context, s.id, 'curve', curve || '', 0);
  }
}
enumeration(WaveShaperNode, 'oversample', OVERSAMPLE);

const PAIR = { max: 2, pair: true };
const PAN = [['pan', 0, -1, 1]];
class StereoPannerNode extends AudioNode {
  constructor(context, options = {}) { super(TOKEN); init(this, context, options, { kind: 'stereo', mode: 1, rules: PAIR, params: PAN }); }
}
params(StereoPannerNode, PAN);

const vector = (prefix, x, y, z) => [[`${prefix}X`, x, -FMAX, FMAX], [`${prefix}Y`, y, -FMAX, FMAX], [`${prefix}Z`, z, -FMAX, FMAX]];
const setVector = (p, prefix, values) => ['X', 'Y', 'Z'].forEach((axis, i) => { p[prefix + axis].value = values[i]; });
const PANNER = [...vector('position', 0, 0, 0), ...vector('orientation', 1, 0, 0)];
const PANNING = ['equalpower', 'HRTF'], DISTANCE = ['linear', 'inverse', 'exponential'];
class PannerNode extends AudioNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const s = init(this, context, options, { kind: 'panner', mode: 1, rules: PAIR, params: PANNER });
    Object.assign(s, { panningModel: 'equalpower', distanceModel: 'inverse', refDistance: 1, maxDistance: 10000, rolloffFactor: 1, coneInnerAngle: 360, coneOuterAngle: 360, coneOuterGain: 0 });
    apply(this, s, options, ['panningModel', 'distanceModel', 'refDistance', 'maxDistance', 'rolloffFactor', 'coneInnerAngle', 'coneOuterAngle', 'coneOuterGain'], { panningModel: PANNING, distanceModel: DISTANCE });
  }
  setPosition(x, y, z) { setVector(slot(this, PannerNode).params, 'position', [float(x), float(y), float(z)]); }
  setOrientation(x, y, z) { setVector(slot(this, PannerNode).params, 'orientation', [float(x), float(y), float(z)]); }
}
params(PannerNode, PANNER);
enumeration(PannerNode, 'panningModel', PANNING);
enumeration(PannerNode, 'distanceModel', DISTANCE);
const ranged = (low, high, open) => (v) => {
  v = double(v);
  if (v < low || (open && v === low) || v > high) {
    if (high === 1) fail('InvalidStateError', 'The value is out of range.');
    throw new RangeError('The value is out of range.');
  }
  return v;
};
attribute(PannerNode, 'refDistance', ranged(0, Infinity));
attribute(PannerNode, 'maxDistance', ranged(0, Infinity, true));
attribute(PannerNode, 'rolloffFactor', ranged(0, Infinity));
attribute(PannerNode, 'coneInnerAngle', double);
attribute(PannerNode, 'coneOuterAngle', double);
attribute(PannerNode, 'coneOuterGain', ranged(0, 1));

const LISTENER = [...vector('position', 0, 0, 0), ...vector('forward', 0, 0, -1), ...vector('up', 0, 1, 0)];
class AudioListener {
  constructor(token) { if (token !== TOKEN) throw new TypeError('Illegal constructor'); }
  setPosition(x, y, z) { setVector(slot(this, AudioListener).params, 'position', [float(x), float(y), float(z)]); }
  setOrientation(x, y, z, xUp, yUp, zUp) {
    const p = slot(this, AudioListener).params;
    setVector(p, 'forward', [float(x), float(y), float(z)]);
    setVector(p, 'up', [float(xUp), float(yUp), float(zUp)]);
  }
}
params(AudioListener, LISTENER);

class ConvolverNode extends AudioNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const s = init(this, context, options, { kind: 'convolver', mode: 1, rules: PAIR });
    const o = dict(options);
    s.normalize = !o.disableNormalization;
    s.buffer = null;
    if (o.buffer !== undefined) this.buffer = o.buffer;
  }
  get buffer() { return slot(this, ConvolverNode).buffer; }
  set buffer(v) {
    const s = slot(this, ConvolverNode);
    if (v instanceof AudioBuffer) {
      const b = S.get(v);
      if (![1, 2, 4].includes(b.data.length) || b.sampleRate !== S.get(s.owner).sampleRate) fail('NotSupportedError', 'The impulse response has the wrong channel count or sample rate.');
    }
    setBuffer(s, v === undefined ? null : v, () => {
      if (s.buffer) N(OP.data, s.context, s.id, 'buffer', planar(s.buffer), (s.normalize ? 64 : 0) + S.get(s.buffer).data.length);
      else N(OP.data, s.context, s.id, 'buffer', '', 0);
    });
  }
  get normalize() { return slot(this, ConvolverNode).normalize; }
  set normalize(v) { slot(this, ConvolverNode).normalize = !!v; }
}

const ports = (v) => { v >>>= 0; if (v < 1 || v > 32) fail('IndexSizeError', 'The number of channels is out of range.'); return v; };
class ChannelSplitterNode extends AudioNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const o = dict(options), n = ports(o.numberOfOutputs === undefined ? 6 : o.numberOfOutputs);
    init(this, context, options, { kind: 'splitter', outputs: n, channels: n, mode: 2, interpretation: 1, rules: { count: n, mode: 2, interpretation: 1 } });
  }
}
class ChannelMergerNode extends AudioNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const o = dict(options), n = ports(o.numberOfInputs === undefined ? 6 : o.numberOfInputs);
    init(this, context, options, { kind: 'merger', inputs: n, channels: 1, mode: 2, rules: { count: 1, mode: 2 } });
  }
}

const COMPRESSOR = [['threshold', -24, -100, 0, 1, true], ['knee', 30, 0, 40, 1, true], ['ratio', 12, 1, 20, 1, true], ['attack', 0.003, 0, 1, 1, true], ['release', 0.25, 0, 1, 1, true]];
class DynamicsCompressorNode extends AudioNode {
  constructor(context, options = {}) { super(TOKEN); init(this, context, options, { kind: 'compressor', mode: 1, rules: PAIR, params: COMPRESSOR }); }
  get reduction() { const s = slot(this, DynamicsCompressorNode); return N(OP.read, s.context, s.id, 'reduction', ''); }
}
params(DynamicsCompressorNode, COMPRESSOR);

class AnalyserNode extends AudioNode {
  constructor(context, options = {}) {
    super(TOKEN);
    const s = init(this, context, options, { kind: 'analyser' });
    Object.assign(s, { fftSize: 2048, minDecibels: -100, maxDecibels: -30, smoothingTimeConstant: 0.8 });
    const o = dict(options);
    if (o.maxDecibels !== undefined || o.minDecibels !== undefined) {
      const min = o.minDecibels === undefined ? -100 : double(o.minDecibels), max = o.maxDecibels === undefined ? -30 : double(o.maxDecibels);
      if (min >= max) fail('IndexSizeError', 'minDecibels must be less than maxDecibels.');
      Object.assign(s, { minDecibels: min, maxDecibels: max });
    }
    apply(this, s, options, ['fftSize', 'smoothingTimeConstant']);
  }
  get frequencyBinCount() { return slot(this, AnalyserNode).fftSize / 2; }
  getFloatFrequencyData(array) { isFloat32(array); array.set(read(this, 'frequency').subarray(0, array.length)); }
  getFloatTimeDomainData(array) { isFloat32(array); array.set(read(this, 'time').subarray(0, array.length)); }
  getByteFrequencyData(array) {
    const s = slot(this, AnalyserNode);
    if (!(array instanceof Uint8Array)) throw new TypeError('A Uint8Array is required.');
    const data = read(this, 'frequency'), scale = 255 / (s.maxDecibels - s.minDecibels);
    for (let i = 0; i < Math.min(array.length, data.length); i++) array[i] = Math.max(0, Math.min(255, Math.floor(scale * (data[i] - s.minDecibels))));
  }
  getByteTimeDomainData(array) {
    if (!(array instanceof Uint8Array)) throw new TypeError('A Uint8Array is required.');
    const data = read(this, 'time');
    for (let i = 0; i < Math.min(array.length, data.length); i++) array[i] = Math.max(0, Math.min(255, Math.floor(128 * (1 + data[i]))));
  }
}
const read = (node, what) => { const s = slot(node, AnalyserNode); return floats(N(OP.read, s.context, s.id, what, '')); };
attribute(AnalyserNode, 'fftSize', (v) => {
  v >>>= 0;
  if (v < 32 || v > 32768 || (v & (v - 1))) fail('IndexSizeError', 'fftSize must be a power of two from 32 to 32768.');
  return v;
});
attribute(AnalyserNode, 'minDecibels', (v, s) => { v = double(v); if (v >= s.maxDecibels) fail('IndexSizeError', 'minDecibels must be less than maxDecibels.'); return v; });
attribute(AnalyserNode, 'maxDecibels', (v, s) => { v = double(v); if (v <= s.minDecibels) fail('IndexSizeError', 'maxDecibels must exceed minDecibels.'); return v; });
accessor(AnalyserNode, 'smoothingTimeConstant', function () { return slot(this, AnalyserNode).smoothingTimeConstant; }, function (v) {
  const s = slot(this, AnalyserNode);
  v = double(v);
  if (v < 0 || v > 1) fail('IndexSizeError', 'smoothingTimeConstant must be from 0 to 1.');
  s.smoothingTimeConstant = v;
  N(OP.set, s.context, s.id, 'smoothing', v);
});

// ------------------------------------------------------------------------------ contexts
class BaseAudioContext extends EventTarget {
  constructor(token) {
    if (token !== TOKEN) throw new TypeError('Illegal constructor');
    super();
  }
  get currentTime() {
    const c = slot(this, BaseAudioContext);
    // An idle real-time context has no pump: its clock moves when it is read.
    if (c.live && c.state === 'running' && !c.timer) c.frame = Number(N(OP.live, c.id, performance.now(), SYNC).split(';')[0]);
    return c.frame / c.sampleRate;
  }
  decodeAudioData(audioData, successCallback = undefined, errorCallback = undefined) {
    const c = slot(this, BaseAudioContext);
    if (!(audioData instanceof ArrayBuffer)) return Promise.reject(new TypeError('decodeAudioData needs an ArrayBuffer.'));
    if (audioData.detached) return Promise.reject(new DOMException('The buffer is detached.', 'DataCloneError'));
    const bytes = audioData.transfer();
    return new Promise((resolve, reject) => {
      setTimeout(() => {
        const out = N(OP.decode, bytes, c.sampleRate);
        if (out === null) {
          const error = new DOMException('Unable to decode audio data.', 'EncodingError');
          reject(error);
          if (typeof errorCallback === 'function') errorCallback(error);
          return;
        }
        const channels = new DataView(out.buffer).getUint32(0, true);
        const samples = new Float32Array(out.buffer, 4);
        const length = samples.length / channels;
        const buffer = new AudioBuffer({ numberOfChannels: channels, length, sampleRate: c.sampleRate });
        for (let i = 0; i < channels; i++) buffer.getChannelData(i).set(samples.subarray(i * length, (i + 1) * length));
        resolve(buffer);
        if (typeof successCallback === 'function') successCallback(buffer);
      }, 0);
    });
  }
  createBuffer(numberOfChannels, length, sampleRate) {
    if (arguments.length < 3) throw new TypeError('3 arguments required.');
    return new AudioBuffer({ numberOfChannels, length, sampleRate });
  }
  createGain() { return new GainNode(this); }
  createOscillator() { return new OscillatorNode(this); }
  createBufferSource() { return new AudioBufferSourceNode(this); }
  createConstantSource() { return new ConstantSourceNode(this); }
  createDelay(maxDelayTime = 1) { return new DelayNode(this, { maxDelayTime }); }
  createBiquadFilter() { return new BiquadFilterNode(this); }
  createIIRFilter(feedforward, feedback) { return new IIRFilterNode(this, { feedforward, feedback }); }
  createWaveShaper() { return new WaveShaperNode(this); }
  createStereoPanner() { return new StereoPannerNode(this); }
  createPanner() { return new PannerNode(this); }
  createConvolver() { return new ConvolverNode(this); }
  createChannelSplitter(numberOfOutputs = 6) { return new ChannelSplitterNode(this, { numberOfOutputs }); }
  createChannelMerger(numberOfInputs = 6) { return new ChannelMergerNode(this, { numberOfInputs }); }
  createDynamicsCompressor() { return new DynamicsCompressorNode(this); }
  createAnalyser() { return new AnalyserNode(this); }
  createPeriodicWave(real, imag, constraints = {}) {
    if (arguments.length < 2) throw new TypeError('2 arguments required.');
    return new PeriodicWave(this, { real, imag, disableNormalization: !!dict(constraints).disableNormalization });
  }
}
readonly(BaseAudioContext, ['sampleRate', 'destination', 'listener', 'state'], (s, n) => s[n]);
handler(BaseAudioContext, 'statechange');

const setState = (context, c, state) => {
  if (c.state === state) return;
  c.state = state;
  setTimeout(() => context.dispatchEvent(new Event('statechange')), 0);
};

class OfflineAudioCompletionEvent extends Event {
  constructor(type, eventInitDict) {
    if (!(eventInitDict?.renderedBuffer instanceof AudioBuffer)) throw new TypeError('renderedBuffer is required.');
    super(type, eventInitDict);
    S.set(this, { renderedBuffer: eventInitDict.renderedBuffer });
  }
}
readonly(OfflineAudioCompletionEvent, ['renderedBuffer'], (s) => s.renderedBuffer);

function fireEnded(c, ended) {
  if (!ended) return;
  for (const id of ended.split(',')) {
    const node = c.sources.get(Number(id));
    c.sources.delete(Number(id));
    if (node) node.dispatchEvent(new Event('ended'));
  }
}

// The destination and listener of a new context.
function endpoints(context, c, channels) {
  const destination = new AudioDestinationNode(TOKEN);
  init(destination, context, {}, { kind: 'destination', outputs: 1, channels, mode: 2, rules: c.live ? { max: channels, destination: true } : { count: channels } });
  S.get(destination).maxChannels = channels;
  c.destination = destination;
  const listener = new AudioListener(TOKEN);
  init(listener, context, {}, { kind: 'listener', inputs: 0, params: LISTENER });
  c.listener = listener;
}

// ------------------------------------------------------------------------------ real time
const allowed = () => !!navigator.userActivation?.hasBeenActive || N(OP.autoplay);
function wake(context, c) {
  if (c.state === 'running' && !c.timer) c.timer = setTimeout(pump, 10, context, c);
}
// Render ahead of the device; the timer stops while nothing is scheduled or audible.
function pump(context, c) {
  c.timer = 0;
  if (c.state !== 'running') return;
  const [frame, ended, active] = N(OP.live, c.id, performance.now(), PUMP).split(';');
  c.frame = Number(frame);
  if (Number(active)) wake(context, c);
  fireEnded(c, ended);
}
// State changes take effect in a task, as the spec queues them.
function run(context, c) {
  c.held = false;
  setTimeout(() => {
    // A suspend() called meanwhile still settles after this.
    if (c.closed) return;
    if (c.state !== 'running') {
      N(OP.live, c.id, performance.now(), RESUME);
      setState(context, c, 'running');
      wake(context, c);
    }
    for (const resolve of c.waiting.splice(0)) resolve();
  }, 0);
}
function stop(context, c, state) {
  clearTimeout(c.timer);
  c.timer = 0;
  if (c.state === 'running') N(OP.live, c.id, performance.now(), SYNC);
  N(OP.live, c.id, performance.now(), STOP);
  setState(context, c, state);
}

const LATENCY = ['balanced', 'interactive', 'playback'];
class AudioContext extends BaseAudioContext {
  constructor(options = {}) {
    super(TOKEN);
    const o = dict(options);
    if (o.latencyHint !== undefined && typeof o.latencyHint !== 'number') member(LATENCY, o.latencyHint);
    const sampleRate = o.sampleRate === undefined ? 48000 : float(o.sampleRate);
    if (sampleRate < 3000 || sampleRate > 768000) fail('NotSupportedError', 'sampleRate is out of range.');
    const id = N(OP.create, 2, 0, sampleRate);
    gone.register(this, id);
    const c = { id, live: true, sampleRate, frame: 0, state: 'suspended', held: false, closed: false, timer: 0, waiting: [], sources: new Map() };
    S.set(this, c);
    endpoints(this, c, 2);
    // Autoplay policy: silent until a user gesture.
    if (allowed()) run(this, c);
  }
  get baseLatency() { slot(this, AudioContext); return 0.01; }
  get outputLatency() { slot(this, AudioContext); return 0.06; }
  getOutputTimestamp() {
    slot(this, AudioContext);
    return { contextTime: this.currentTime, performanceTime: performance.now() };
  }
  resume() {
    const c = slot(this, AudioContext);
    if (c.closed) return Promise.reject(new DOMException('The context is closed.', 'InvalidStateError'));
    return new Promise((resolve) => {
      c.waiting.push(resolve);
      if (c.state === 'running' || allowed()) run(this, c);
    });
  }
  createMediaElementSource(mediaElement) { return new MediaElementAudioSourceNode(this, { mediaElement }); }
  suspend() {
    const c = slot(this, AudioContext);
    if (c.closed) return Promise.reject(new DOMException('The context is closed.', 'InvalidStateError'));
    c.held = true;
    return new Promise((resolve) => setTimeout(() => {
      if (c.held && !c.closed) stop(this, c, 'suspended');
      resolve();
    }, 0));
  }
  close() {
    const c = slot(this, AudioContext);
    if (c.closed) return Promise.reject(new DOMException('The context is closed.', 'InvalidStateError'));
    c.closed = true;
    return new Promise((resolve) => setTimeout(() => {
      stop(this, c, 'closed');
      c.sources.clear();
      resolve();
    }, 0));
  }
}

// Render up to the next suspension, at most a second of audio per task so the page stays live.
function step(context, c) {
  if (c.state === 'suspended' || c.state === 'closed') return;
  const pause = c.suspends.get(c.frame);
  if (pause) {
    c.suspends.delete(c.frame);
    setState(context, c, 'suspended');
    pause();
    return;
  }
  try {
    if (c.frame >= c.length) return finish(context, c);
    let until = Math.min(c.length, c.frame + Math.ceil(c.sampleRate / Q) * Q);
    for (const at of c.suspends.keys()) until = Math.min(until, at);
    const [frame, ended] = N(OP.render, c.id, until).split(';');
    c.frame = Number(frame);
    fireEnded(c, ended);
    setTimeout(step, 0, context, c);
  } catch (e) {
    c.reject(e);
  }
}
function finish(context, c) {
  const buffer = new AudioBuffer({ numberOfChannels: c.channels, length: c.length, sampleRate: c.sampleRate });
  for (let i = 0; i < c.channels; i++) buffer.getChannelData(i).set(floats(N(OP.output, c.id, i)));
  c.sources.clear();
  setState(context, c, 'closed');
  c.resolve(buffer);
  setTimeout(() => context.dispatchEvent(new OfflineAudioCompletionEvent('complete', { renderedBuffer: buffer })), 0);
}

class OfflineAudioContext extends BaseAudioContext {
  constructor(numberOfChannels, length = undefined, sampleRate = undefined) {
    super(TOKEN);
    if (arguments.length === 1) {
      const o = numberOfChannels;
      if (o === null || typeof o !== 'object' || o.length === undefined || o.sampleRate === undefined) throw new TypeError('OfflineAudioContextOptions need length and sampleRate.');
      ({ numberOfChannels = 1, length, sampleRate } = o);
    } else if (arguments.length < 3) {
      throw new TypeError('1 or 3 arguments required.');
    }
    const channels = numberOfChannels >>> 0;
    length >>>= 0;
    sampleRate = float(sampleRate);
    if (channels < 1 || channels > 32 || length < 1 || sampleRate < 3000 || sampleRate > 768000) fail('NotSupportedError', 'The context parameters are out of range.');
    const id = N(OP.create, channels, length, sampleRate);
    if (id === null) fail('NotSupportedError', 'The rendering is too large.');
    gone.register(this, id);
    const c = { id, channels, length, sampleRate, frame: 0, state: 'suspended', started: false, suspends: new Map(), sources: new Map(), resolve: null, reject: null };
    S.set(this, c);
    endpoints(this, c, channels);

  }
  get length() { return slot(this, OfflineAudioContext).length; }
  startRendering() {
    const c = slot(this, OfflineAudioContext);
    if (c.started) return Promise.reject(new DOMException('Rendering was already started.', 'InvalidStateError'));
    c.started = true;
    return new Promise((resolve, reject) => {
      c.resolve = resolve;
      c.reject = reject;
      setState(this, c, 'running');
      // A suspension at frame 0 holds rendering before the first block.
      c.state = 'running';
      setTimeout(step, 0, this, c);
    });
  }
  suspend(suspendTime) {
    const c = slot(this, OfflineAudioContext);
    if (!Number.isFinite(Number(suspendTime))) return Promise.reject(new TypeError('A suspend time is required.'));
    const at = Math.ceil((Number(suspendTime) * c.sampleRate) / Q) * Q;
    if (c.state === 'closed' || suspendTime < 0 || at < c.frame || at >= c.length || c.suspends.has(at)) {
      return Promise.reject(new DOMException('Cannot suspend at that time.', 'InvalidStateError'));
    }
    return new Promise((resolve) => c.suspends.set(at, resolve));
  }
  resume() {
    const c = slot(this, OfflineAudioContext);
    if (!c.started || c.state === 'closed') return Promise.reject(new DOMException('Rendering is not running.', 'InvalidStateError'));
    if (c.state === 'suspended') {
      setState(this, c, 'running');
      setTimeout(step, 0, this, c);
    }
    return Promise.resolve();
  }
}
handler(OfflineAudioContext, 'complete');

return {
  BaseAudioContext, AudioContext, OfflineAudioContext, OfflineAudioCompletionEvent, AudioBuffer, AudioNode, AudioParam, AudioDestinationNode, AudioListener,
  AudioScheduledSourceNode, OscillatorNode, PeriodicWave, AudioBufferSourceNode, ConstantSourceNode, MediaElementAudioSourceNode, GainNode, DelayNode, BiquadFilterNode,
  IIRFilterNode, WaveShaperNode, StereoPannerNode, PannerNode, ConvolverNode, ChannelSplitterNode, ChannelMergerNode, DynamicsCompressorNode, AnalyserNode,
};
