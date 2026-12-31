//! Web Audio (https://webaudio.github.io/web-audio-api/). webaudio.js holds the interfaces,
//! argument checks and the AudioBuffer arrays; the graph, the AudioParam timelines and all
//! signal processing run here, for OfflineAudioContext and AudioContext alike.
//!
//! A real-time context renders on the page thread: a page timer pumps (op 1263) until a short
//! lookahead is queued in `output::play`; the timer stops while nothing is scheduled or
//! audible. ponytail: a page task longer than the lookahead underruns; an audio thread with its
//! own copy of the graph is the upgrade.
//!
//! Ops 1250..=1269: 1250 new graph (channels, length or 0 for real time, rate) -> id, 1251
//! drop, 1252 node, 1253 set attribute, 1254 connect, 1255 disconnect, 1256 sample data, 1257
//! start/stop, 1258 automation, 1259 param value, 1260 render, 1261 rendered channel, 1262
//! read back, 1263 real-time clock and pump, 1264 release a node, 1265 decodeAudioData, 1266
//! autoplay allowed without a gesture.
//!
//! Hibernation: graphs live in the tab's JsState (arena memory); no statics, threads or
//! handles there. Device streams live in `output`, outside arenas.

mod decode;
mod dsp;
mod graph;
mod nodes;
pub mod output;
mod param;

use self::graph::{Graph, Live, Mode, Node};
use crate::arena;
use self::nodes::Kind;
use self::param::{Event, Param};
use crate::engine::Root;
use crate::js::{Arg, Ret};

/// Samples per block ("render quantum").
pub const Q: usize = 128;

/// Frames x channels one context may render (256 MiB of f32).
const MAX_SAMPLES: usize = 1 << 26;

/// The graphs of one document.
#[derive(Default)]
pub struct State {
    next: u32,
    graphs: Vec<(u32, Box<Graph>)>,
}

fn floats(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

fn bytes(v: impl IntoIterator<Item = f32>) -> Ret {
    Ret::Bytes(v.into_iter().flat_map(f32::to_le_bytes).collect())
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
    let st = unsafe { &mut (*p).js.audio };
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let int = |i: usize| arg(i).int().max(0) as usize;
    if op == 1250 {
        let (channels, length) = (int(0), int(1));
        if channels.saturating_mul(length) > MAX_SAMPLES {
            return Ret::Null;
        }
        st.next += 1;
        let mut g = Box::new(Graph::new(channels, length, arg(2).num()));
        if length == 0 {
            g.live = Some(Live { lookahead: 0.06 * g.sr, ..Live::default() });
        }
        st.graphs.push((st.next, g));
        return Ret::Num(st.next as f64);
    }
    if op == 1265 {
        // (bytes, rate) -> u32 channel count, then planar f32; Null when not decodable.
        let (data, rate) = (arg(0).bytes(), arg(1).num());
        let decoded = arena::outside(|| decode::decode(data, rate));
        return match &decoded {
            Some(channels) => {
                let mut out = (channels.len() as u32).to_le_bytes().to_vec();
                out.extend(channels.iter().flatten().flat_map(|v| v.to_le_bytes()));
                Ret::Bytes(out)
            }
            None => Ret::Null,
        };
    }
    if op == 1266 {
        return Ret::Bool(std::env::var_os("SARKO_AUTOPLAY").is_some());
    }
    let id = arg(0).int() as u32;
    if op == 1251 {
        if let Some(g) = st.graphs.iter().find(|g| g.0 == id).filter(|g| g.1.live.is_some()) {
            let stream = &*g.1 as *const Graph as u64;
            arena::outside(|| output::play(stream, 0, 0, &[]));
        }
        st.graphs.retain(|g| g.0 != id);
        return Ret::Undef;
    }
    let Some(g) = st.graphs.iter_mut().find(|g| g.0 == id).map(|g| &mut *g.1) else {
        // A finalizer may release nodes after its context went.
        return if op == 1264 { Ret::Undef } else { Ret::Throw("audio context is gone".into()) };
    };
    match op {
        1263 => live(g, arg(1).num(), int(2)),
        1264 => {
            if let Some(node) = g.nodes.get_mut(int(1)) {
                node.released = true;
            }
            if g.live.is_none() {
                g.collect(0);
            }
            Ret::Undef
        }
        1260 => {
            let ended = g.render(int(1) as u64);
            let ids: Vec<String> = ended.iter().map(usize::to_string).collect();
            Ret::Str(format!("{};{}", g.frame, ids.join(",")))
        }
        1261 => match g.output.get_mut(int(1)) {
            // Handed over once, at the end of rendering.
            Some(c) => bytes(std::mem::take(c)),
            None => Ret::Null,
        },
        1252 => {
            let Some(mut kind) = Kind::new(arg(1).str()) else { return Ret::Throw("unknown audio node".into()) };
            if let Kind::Delay(d) = &mut kind {
                d.max = arg(8).num();
            }
            // Params as "default,min,max,krate;...".
            let params = arg(7)
                .str()
                .split(';')
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let v: Vec<f64> = s.split(',').map(|x| x.parse().unwrap_or(0.0)).collect();
                    let at = |i: usize| v.get(i).copied().unwrap_or(0.0);
                    Param::new(at(0) as f32, at(1) as f32, at(2) as f32, at(3) != 0.0)
                })
                .collect();
            Ret::Num(g.add(Node::new(kind, int(2), int(3), int(4), mode(int(5)), arg(6).int() != 0, params)) as f64)
        }
        _ => {
            let (n, sr, now) = (int(1), g.sr, g.frame as f64 / g.sr);
            if n >= g.nodes.len() {
                return Ret::Throw("unknown audio node".into());
            }
            match op {
                1253 => set(g, n, arg(2).str(), arg(3).num()),
                1254 | 1255 => {
                    // (src, output, dst, input, param or -1)
                    let (output, dst, input, pin) = (int(2), int(3), int(4), arg(5).int());
                    if dst >= g.nodes.len() {
                        return Ret::Throw("unknown audio node".into());
                    }
                    let connect = op == 1254;
                    if pin >= 0 {
                        let entry = (pin as usize, n, output);
                        let pins = &mut g.nodes[dst].pins;
                        pins.retain(|&c| c != entry);
                        if connect {
                            pins.push(entry);
                        }
                    } else if let Some(list) = g.nodes[dst].inputs.get_mut(input) {
                        list.retain(|&c| c != (n, output));
                        if connect {
                            list.push((n, output));
                        }
                    }
                    g.dirty = true;
                }
                1256 => data(g, n, arg(2).str(), arg(3).bytes(), int(4)),
                1257 => {
                    let node = &mut g.nodes[n];
                    if let Kind::Source(s) = &mut node.kind {
                        if arg(2).str() == "start" {
                            s.offset = arg(4).num();
                            s.duration = (arg(5).num() >= 0.0).then(|| arg(5).num());
                        }
                    }
                    if let Some(s) = node.kind.sched() {
                        let when = arg(3).num().max(now);
                        if arg(2).str() == "start" {
                            s.start = Some(when);
                        } else {
                            s.stop = Some(when);
                        }
                    }
                }
                1258 => {
                    let Some(param) = g.nodes[n].params.get_mut(int(2)) else { return Ret::Throw("unknown AudioParam".into()) };
                    let (kind, value, time, extra) = (arg(3).str(), arg(4).num(), arg(5).num(), arg(6).num());
                    let kind = match kind {
                        "cancel" => {
                            param.cancel(time);
                            return Ret::Bool(true);
                        }
                        "hold" => {
                            param.cancel_and_hold(time.max(now));
                            return Ret::Bool(true);
                        }
                        "value" => return Ret::Bool(param.set(value, now)),
                        "rate" => {
                            param.k_rate = value != 0.0;
                            return Ret::Bool(true);
                        }
                        "set" => param::Kind::Set,
                        "lin" => param::Kind::Lin,
                        "exp" => param::Kind::Exp,
                        "target" => param::Kind::Target,
                        _ => param::Kind::Curve,
                    };
                    let curve = floats(arg(7).bytes());
                    return Ret::Bool(param.insert(Event { kind, time, value, extra, curve, aim: 0.0, end: 0.0 }, now));
                }
                1259 => {
                    return match g.nodes[n].params.get(int(2)) {
                        Some(p) => Ret::Num((p.value as f32).clamp(p.min, p.max) as f64),
                        None => Ret::Null,
                    };
                }
                1262 => {
                    let frame = g.frame;
                    let freqs = || floats(arg(3).bytes());
                    return match (&mut g.nodes[n].kind, arg(2).str()) {
                        (Kind::Analyser(a), "frequency") => bytes(a.frequency_data(frame)),
                        (Kind::Analyser(a), "time") => bytes(a.time_data()),
                        (Kind::Compressor(c), "reduction") => Ret::Num(c.reduction as f64),
                        (Kind::Biquad(b), "response") => {
                            let ty = b.ty;
                            let v: Vec<f64> = g.nodes[n].params.iter().map(|p| p.value).collect();
                            let c = dsp::biquad(ty, v[0], v[1], v[2], v[3], sr);
                            let (mag, phase) = dsp::response(&c[..3], &[1.0, c[3], c[4]], &freqs(), sr);
                            bytes(mag.into_iter().chain(phase))
                        }
                        (Kind::Iir(f), "response") => {
                            let (mag, phase) = dsp::response(&f.feedforward, &f.feedback, &freqs(), sr);
                            bytes(mag.into_iter().chain(phase))
                        }
                        _ => Ret::Null,
                    };
                }
                _ => return Ret::Throw(format!("unknown audio op {op}")),
            }
            Ret::Undef
        }
    }
}

/// Real-time pacing at page time `now` (ms). `what`: 0 render up to the lookahead, 1 only
/// advance the clock of an idle context, 2 resume (the clock stood still), 3 stop the stream.
/// Answers "frame;ended ids;1 if the pump must go on".
fn live(g: &mut Graph, now: f64, what: usize) -> Ret {
    let stream = g as *const Graph as u64;
    let (sr, channels) = (g.sr, g.output.len());
    let Some(state) = g.live.as_mut() else { return Ret::Throw("not a real-time context".into()) };
    let elapsed = state.clock.map_or(0.0, |then| (now - then).max(0.0)) * sr / 1000.0;
    state.clock = Some(now);
    match what {
        2 => {
            state.queued = 0.0;
            return Ret::Str(format!("{};;1", g.frame));
        }
        3 => {
            state.clock = None;
            arena::outside(|| output::play(stream, 0, 0, &[]));
            return Ret::Str(format!("{};;0", g.frame));
        }
        1 => {
            // Nothing to render: time passes all the same.
            let quanta = (elapsed / Q as f64) as u64;
            g.frame += quanta * Q as u64;
            state.clock = Some(now - (elapsed - (quanta * Q as u64) as f64) * 1000.0 / sr);
            return Ret::Str(format!("{};;0", g.frame));
        }
        _ => {}
    }
    let (rate, out) = (sr as u32, channels as u16);
    let device = arena::outside(|| output::play(stream, rate, out, &[]));
    let mut queued = device.map_or((state.queued - elapsed).max(0.0), |q| q as f64);
    if queued == 0.0 && elapsed > 0.0 {
        state.lookahead = (state.lookahead * 1.5).min(0.2 * sr);
    }
    let target = state.lookahead;
    state.block.clear();
    let mut ended = Vec::new();
    let from = g.frame;
    while queued < target && ended.is_empty() {
        ended = g.render(g.frame + Q as u64);
        queued += Q as f64;
    }
    g.collect(g.frame - from);
    if let Some(state) = g.live.as_mut() {
        state.queued = queued;
        let block = &state.block;
        if !block.is_empty() {
            arena::outside(|| output::play(stream, rate, out, block));
        }
    }
    let ids: Vec<String> = ended.iter().map(usize::to_string).collect();
    let active = g.active() as u8;
    Ret::Str(format!("{};{};{}", g.frame, ids.join(","), active))
}

fn mode(m: usize) -> Mode {
    match m {
        1 => Mode::ClampedMax,
        2 => Mode::Explicit,
        _ => Mode::Max,
    }
}

/// Attributes that are not AudioParams; enumerations arrive as their index.
fn set(g: &mut Graph, n: usize, key: &str, v: f64) {
    let node = &mut g.nodes[n];
    match (key, &mut node.kind) {
        ("channelCount", _) => node.channels = v as usize,
        ("channelCountMode", _) => node.mode = mode(v as usize),
        ("channelInterpretation", _) => node.discrete = v != 0.0,
        ("type", Kind::Biquad(b)) => b.ty = v as u8,
        ("type", Kind::Oscillator(o)) => o.ty = v as u8,
        ("loop", Kind::Source(s)) => s.looping = v != 0.0,
        ("loopStart", Kind::Source(s)) => s.loop_start = v,
        ("loopEnd", Kind::Source(s)) => s.loop_end = v,
        ("bufferRate", Kind::Source(s)) => s.rate = v,
        ("oversample", Kind::Shaper(s)) => s.over = [1, 2, 4][(v as usize).min(2)],
        ("distanceModel", Kind::Panner(p)) => p.distance = v as u8,
        ("refDistance", Kind::Panner(p)) => p.reference = v,
        ("maxDistance", Kind::Panner(p)) => p.max = v,
        ("rolloffFactor", Kind::Panner(p)) => p.rolloff = v,
        ("coneInnerAngle", Kind::Panner(p)) => p.inner = v,
        ("coneOuterAngle", Kind::Panner(p)) => p.outer = v,
        ("coneOuterGain", Kind::Panner(p)) => p.outer_gain = v,
        ("fftSize", Kind::Analyser(a)) => a.fft_size = (v as usize).clamp(32, 32768),
        ("smoothing", Kind::Analyser(a)) => a.smoothing = v as f32,
        _ => {}
    }
}

/// Sample data of a node; `extra`: channel count, or the normalize flag of a convolver
/// (times 64 plus the channel count).
fn data(g: &mut Graph, n: usize, key: &str, b: &[u8], extra: usize) {
    let v = floats(b);
    let split = |channels: usize| -> Vec<Vec<f32>> {
        if channels == 0 || v.is_empty() {
            return Vec::new();
        }
        v.chunks(v.len() / channels).map(<[f32]>::to_vec).collect()
    };
    let sr = g.sr;
    match (key, &mut g.nodes[n].kind) {
        ("buffer", Kind::Source(s)) => s.data = split(extra),
        ("buffer", Kind::Convolver(c)) => c.set(&split(extra % 64), sr, extra >= 64),
        ("curve", Kind::Shaper(s)) => s.curve = v,
        ("wave", Kind::Oscillator(o)) => {
            // real then imag, equally long; `extra`: normalize.
            let (real, imag) = v.split_at(v.len() / 2);
            o.wave = Some(dsp::Wave::new(real.to_vec(), imag.to_vec(), extra != 0));
            o.ty = 4;
        }
        // IIR coefficients arrive as f64.
        ("feedforward" | "feedback", Kind::Iir(f)) => {
            let c = b.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap_or([0; 8]))).collect();
            if key == "feedforward" {
                f.feedforward = c;
            } else {
                f.feedback = c;
            }
        }
        _ => {}
    }
}
