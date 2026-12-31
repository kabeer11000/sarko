//! What each AudioNode computes for one render quantum (Web Audio 1.0). Inputs arrive already
//! mixed to the node's computed channel count; params as per-sample values.

use super::dsp::{self, equal_power, Fft, Vec3, Wave};
use super::graph::{mix, resize, Bus};
use super::Q;

/// Scheduled playback of a source node (start / stop times in seconds).
#[derive(Default)]
pub struct Sched {
    pub start: Option<f64>,
    pub stop: Option<f64>,
    ended: bool,
}

/// Frame at or after time `t`, forgiving the rounding of `frames / sampleRate`.
fn frame_of(t: f64, sr: f64) -> u64 {
    (t * sr - 1e-7).ceil().max(0.0) as u64
}

impl Sched {
    /// Never going to make sound: finished, or never started.
    pub fn done(&self) -> bool {
        self.ended || self.start.is_none()
    }

    /// Started and not finished.
    pub fn pending(&self) -> bool {
        !self.done()
    }

    /// The part of the quantum at `frame` in which the source plays.
    fn range(&self, frame: u64, sr: f64) -> (usize, usize) {
        let Some(start) = self.start else { return (0, 0) };
        if self.ended {
            return (0, 0);
        }
        let at = |t: f64| (frame_of(t, sr).saturating_sub(frame) as usize).min(Q);
        (at(start), self.stop.map_or(Q, at))
    }

    /// True once, in the quantum in which playback finishes (`done`: out of data).
    fn finished(&mut self, frame: u64, sr: f64, done: bool) -> bool {
        let stopped = self.stop.is_some_and(|s| frame_of(s, sr) <= frame + Q as u64);
        if self.ended || self.start.is_none() || !(stopped || done) {
            return false;
        }
        self.ended = true;
        true
    }
}

#[derive(Default)]
pub struct Source {
    pub sched: Sched,
    pub data: Vec<Vec<f32>>,
    pub rate: f64,
    pub looping: bool,
    pub loop_start: f64,
    pub loop_end: f64,
    pub offset: f64,
    pub duration: Option<f64>,
    pos: f64,
    played: f64,
    begun: bool,
    done: bool,
}

impl Source {
    fn process(&mut self, params: &[[f32; Q]], out: &mut Bus, frame: u64, sr: f64) -> bool {
        let (first, last) = self.sched.range(frame, sr);
        let len = self.data.first().map_or(0, Vec::len);
        let playing = first < last && len > 0 && !self.done;
        resize(out, if playing { self.data.len() } else { 1 });
        if playing {
            let rate = params[0][0] as f64 * (params[1][0] as f64 / 1200.0).exp2() * self.rate / sr;
            let frames = len as f64;
            let (mut lo, mut hi) = (self.loop_start * self.rate, self.loop_end * self.rate);
            lo = lo.max(0.0);
            if hi > 0.0 && lo < hi {
                hi = hi.min(frames);
            } else {
                (lo, hi) = (0.0, frames);
            }
            if !self.begun {
                self.begun = true;
                // The start time may fall between two samples.
                let mut late = (frame + first as u64) as f64 - self.sched.start.unwrap_or(0.0) * sr;
                if late.abs() < 1e-7 {
                    late = 0.0;
                }
                let mut offset = (self.offset * self.rate).clamp(0.0, frames);
                if self.looping && rate >= 0.0 && offset >= hi {
                    offset = lo;
                }
                if self.looping && rate < 0.0 && offset < lo {
                    offset = lo;
                }
                self.pos = offset + late * rate;
                self.played = late * rate.abs();
            }
            let limit = self.duration.map_or(f64::INFINITY, |d| d * self.rate);
            for i in first..last {
                if self.looping && hi > lo {
                    if rate >= 0.0 && self.pos >= hi {
                        self.pos = lo + (self.pos - hi) % (hi - lo);
                    } else if rate < 0.0 && self.pos < lo {
                        self.pos = hi - (lo - self.pos) % (hi - lo);
                    }
                } else if (rate >= 0.0 && self.pos >= frames) || (rate < 0.0 && self.pos < 0.0) {
                    self.done = true;
                }
                if self.played >= limit - 1e-7 {
                    self.done = true;
                }
                if self.done {
                    break;
                }
                let mut pos = self.pos;
                if (pos - pos.round()).abs() < 1e-7 {
                    pos = pos.round();
                }
                if pos >= 0.0 && pos < frames {
                    let k = pos as usize;
                    let t = (pos - k as f64) as f32;
                    for (c, d) in self.data.iter().enumerate() {
                        let a = d[k];
                        out[c][i] = if t == 0.0 {
                            a
                        } else {
                            // The neighbour of the last frame: the loop start, or extrapolated.
                            let b = if self.looping && (k + 1) as f64 >= hi { d[lo as usize] } else if k + 1 < len { d[k + 1] } else if k > 0 { 2.0 * a - d[k - 1] } else { a };
                            a + (b - a) * t
                        };
                    }
                }
                self.pos += rate;
                self.played += rate.abs();
            }
        }
        // Started without a buffer: over at once.
        self.done |= self.sched.start.is_some() && len == 0 && !self.begun;
        self.sched.finished(frame, sr, self.done)
    }
}

#[derive(Default)]
pub struct Osc {
    pub sched: Sched,
    /// OscillatorType: sine, square, sawtooth, triangle, custom.
    pub ty: u8,
    pub wave: Option<Wave>,
    phase: f64,
    begun: bool,
}

impl Osc {
    fn process(&mut self, params: &[[f32; Q]], out: &mut Bus, frame: u64, sr: f64) -> bool {
        resize(out, 1);
        let (first, last) = self.sched.range(frame, sr);
        if first < last {
            let freq = |i: usize| (params[0][i] as f64 * (params[1][i] as f64 / 1200.0).exp2()).clamp(-sr / 2.0, sr / 2.0);
            if !self.begun {
                self.begun = true;
                let late = (frame + first as u64) as f64 - self.sched.start.unwrap_or(0.0) * sr;
                self.phase = (late * freq(first) / sr).rem_euclid(1.0);
            }
            if (1..4).contains(&self.ty) && self.wave.is_none() {
                self.wave = Some(Wave::builtin(self.ty));
            }
            let table = match self.wave.as_mut() {
                Some(w) if self.ty != 0 => Some(w.table(freq(first), sr)),
                _ => None,
            };
            for i in first..last {
                // At Nyquist or above there is nothing to play.
                if freq(i).abs() >= sr / 2.0 {
                    continue;
                }
                out[0][i] = match table {
                    None => (self.phase * std::f64::consts::TAU).sin() as f32,
                    Some(t) => {
                        let x = self.phase * dsp::TABLE as f64;
                        let k = x as usize % dsp::TABLE;
                        let f = x.fract() as f32;
                        t[k] + (t[(k + 1) % dsp::TABLE] - t[k]) * f
                    }
                };
                self.phase = (self.phase + freq(i) / sr).rem_euclid(1.0);
            }
        }
        self.sched.finished(frame, sr, false)
    }
}

/// A delay line per channel. The channel count only grows, so a tail keeps its channels.
#[derive(Default)]
pub struct Delay {
    pub max: f64,
    ring: Vec<Vec<f32>>,
    write: usize,
    scratch: Bus,
    /// Input channel count of each quantum in the ring.
    widths: Vec<u8>,
}

impl Delay {
    fn size(&self, sr: f64) -> usize {
        ((self.max * sr).ceil() as usize).next_multiple_of(Q) + 2 * Q
    }

    pub fn write(&mut self, input: &Bus, discrete: bool, sr: f64) {
        let size = self.size(sr);
        let channels = input.len().max(self.ring.len());
        while self.ring.len() < channels {
            let copy = if self.ring.len() == 1 && channels == 2 && !discrete { self.ring[0].clone() } else { vec![0.0; size] };
            self.ring.push(copy);
        }
        self.widths.resize(size / Q, 1);
        self.widths[self.write / Q] = input.len() as u8;
        resize(&mut self.scratch, channels);
        mix(&mut self.scratch, input, discrete);
        for (r, s) in self.ring.iter_mut().zip(&self.scratch) {
            for i in 0..Q {
                r[(self.write + i) % size] = s[i];
            }
        }
    }

    /// Read the quantum `delay` seconds back; in a cycle the delay is at least one quantum.
    pub fn read(&self, delay: &[f32; Q], cycle: bool, out: &mut Bus, sr: f64) {
        let size = self.size(sr);
        let back = ((delay[0] as f64).min(self.max) * sr).round() as usize;
        let then = (self.write + size - back.max(if cycle { Q } else { 0 })) % size;
        let width = [then, (then + Q - 1) % size].iter().map(|&p| self.widths.get(p / Q).map_or(1, |&w| w as usize)).max().unwrap_or(1);
        resize(out, width.min(self.ring.len()).max(1));
        for (o, r) in out.iter_mut().zip(&self.ring) {
            for i in 0..Q {
                let mut d = (delay[i] as f64).min(self.max) * sr;
                if cycle {
                    d = d.max(Q as f64);
                }
                if (d - d.round()).abs() < 1e-4 {
                    d = d.round();
                }
                let at = (self.write + i) as f64 - d + size as f64;
                let k = at as usize;
                let t = (at - k as f64) as f32;
                let a = r[k % size];
                // A fractional delay below one sample would read ahead of the write position.
                o[i] = if t == 0.0 { a } else { a + (r[(k + 1) % size] - a) * t };
            }
        }
    }

    pub fn advance(&mut self, sr: f64) {
        self.write = (self.write + Q) % self.size(sr);
    }
}

#[derive(Default)]
pub struct Biquad {
    pub ty: u8,
    state: Vec<[f64; 4]>,
}

impl Biquad {
    fn process(&mut self, input: &Bus, params: &[[f32; Q]], varies: bool, discrete: bool, out: &mut Bus, sr: f64) {
        let channels = input.len().max(self.state.len());
        self.state.resize(channels, [0.0; 4]);
        resize(out, channels);
        mix(out, input, discrete);
        let coefficients = |i: usize| dsp::biquad(self.ty, params[0][i] as f64, params[1][i] as f64, params[2][i] as f64, params[3][i] as f64, sr);
        let mut c = coefficients(0);
        for i in 0..Q {
            if varies && i > 0 {
                c = coefficients(i);
            }
            for (o, s) in out.iter_mut().zip(&mut self.state) {
                let x = o[i] as f64;
                let mut y = c[0] * x + c[1] * s[0] + c[2] * s[1] - c[3] * s[2] - c[4] * s[3];
                if !y.is_finite() || y.abs() < 1e-30 {
                    y = 0.0;
                }
                *s = [x, s[0], y, s[2]];
                o[i] = y as f32;
            }
        }
    }
}

/// Coefficients IIRFilterNode takes at most.
const ORDER: usize = 20;

#[derive(Default)]
pub struct Iir {
    pub feedforward: Vec<f64>,
    pub feedback: Vec<f64>,
    /// Per channel: past inputs and outputs, newest at `head`.
    state: Vec<([f64; ORDER], [f64; ORDER])>,
    head: usize,
}

impl Iir {
    fn process(&mut self, input: &Bus, discrete: bool, out: &mut Bus) {
        let channels = input.len().max(self.state.len());
        self.state.resize(channels, ([0.0; ORDER], [0.0; ORDER]));
        resize(out, channels);
        mix(out, input, discrete);
        let a0 = self.feedback.first().copied().unwrap_or(1.0);
        for i in 0..Q {
            self.head = (self.head + 1) % ORDER;
            let h = self.head;
            for (o, (x, y)) in out.iter_mut().zip(&mut self.state) {
                x[h] = o[i] as f64;
                let mut v = 0.0;
                for (k, b) in self.feedforward.iter().enumerate() {
                    v += b * x[(h + ORDER - k) % ORDER];
                }
                for (k, a) in self.feedback.iter().enumerate().skip(1) {
                    v -= a * y[(h + ORDER - k) % ORDER];
                }
                y[h] = v / a0;
                o[i] = y[h] as f32;
            }
        }
    }
}

#[derive(Default)]
pub struct Shaper {
    pub curve: Vec<f32>,
    /// Oversampling factor (1, 2 or 4).
    pub over: u32,
    last: Vec<f32>,
}

impl Shaper {
    fn shape(&self, x: f32) -> f32 {
        let c = &self.curve;
        let v = (c.len() - 1) as f32 / 2.0 * (x + 1.0);
        if !(v > 0.0) {
            c[0]
        } else if v >= (c.len() - 1) as f32 {
            c[c.len() - 1]
        } else {
            let k = v as usize;
            c[k] + (c[k + 1] - c[k]) * (v - k as f32)
        }
    }

    fn process(&mut self, input: &Bus, out: &mut Bus) {
        out.clone_from(input);
        if self.curve.is_empty() {
            return;
        }
        self.last.resize(input.len(), 0.0);
        let n = self.over.max(1);
        for (c, o) in out.iter_mut().enumerate() {
            for v in o.iter_mut() {
                let (from, to) = (self.last[c], *v);
                self.last[c] = to;
                // ponytail: linear upsampling and a box filter down, not a windowed resampler;
                // aliasing is reduced, not removed. A polyphase FIR is the upgrade.
                *v = (1..=n).map(|k| self.shape(from + (to - from) * k as f32 / n as f32)).sum::<f32>() / n as f32;
            }
        }
    }
}

pub struct Panner {
    /// DistanceModelType: linear, inverse, exponential.
    pub distance: u8,
    pub reference: f64,
    pub max: f64,
    pub rolloff: f64,
    pub inner: f64,
    pub outer: f64,
    pub outer_gain: f64,
}

impl Default for Panner {
    fn default() -> Panner {
        Panner { distance: 1, reference: 1.0, max: 10000.0, rolloff: 1.0, inner: 360.0, outer: 360.0, outer_gain: 0.0 }
    }
}

impl Panner {
    /// Equal-power panning with distance and cone gain.
    /// ponytail: "HRTF" renders the same way (no impulse response set is shipped).
    fn process(&self, input: &Bus, params: &[[f32; Q]], listener: &Bus, varies: bool, out: &mut Bus) {
        resize(out, 2);
        if listener.len() < 9 {
            return;
        }
        let at = |v: &[[f32; Q]], k: usize, i: usize| -> Vec3 { [v[k][i] as f64, v[k + 1][i] as f64, v[k + 2][i] as f64] };
        let mut gains = (0.0, 0.0);
        for i in 0..Q {
            if varies || i == 0 {
                let (source, orientation) = (at(params, 0, i), at(params, 3, i));
                let (ear, forward, up) = (at(listener, 0, i), at(listener, 3, i), at(listener, 6, i));
                let azimuth = dsp::azimuth(source, ear, forward, up);
                let d = source.iter().zip(&ear).map(|(a, b)| (a - b).powi(2)).sum::<f64>().sqrt();
                let level = dsp::distance_gain(self.distance, d, self.reference, self.max, self.rolloff) * dsp::cone_gain(source, ear, orientation, self.inner, self.outer, self.outer_gain);
                gains = (azimuth, level);
            }
            let (azimuth, level) = gains;
            let (l, r) = if input.len() == 1 {
                let (gl, gr) = equal_power((azimuth + 90.0) / 180.0);
                (input[0][i] as f64 * gl, input[0][i] as f64 * gr)
            } else {
                pan_stereo(input[0][i], input[1][i], if azimuth <= 0.0 { (azimuth + 90.0) / 90.0 } else { azimuth / 90.0 }, azimuth <= 0.0)
            };
            out[0][i] = l as f32 * level as f32;
            out[1][i] = r as f32 * level as f32;
        }
    }
}

fn pan_stereo(l: f32, r: f32, x: f64, left: bool) -> (f64, f64) {
    let (gl, gr) = equal_power(x);
    let (l, r) = (l as f64, r as f64);
    if left { (l + r * gl, r * gr) } else { (l * gl, r + l * gr) }
}

fn stereo_pan(input: &Bus, pan: &[f32; Q], out: &mut Bus) {
    resize(out, 2);
    for i in 0..Q {
        let p = pan[i] as f64;
        let (l, r) = if input.len() == 1 {
            let (gl, gr) = equal_power((p + 1.0) / 2.0);
            (input[0][i] as f64 * gl, input[0][i] as f64 * gr)
        } else {
            pan_stereo(input[0][i], input[1][i], if p <= 0.0 { p + 1.0 } else { p }, p <= 0.0)
        };
        out[0][i] = l as f32;
        out[1][i] = r as f32;
    }
}

/// Uniformly partitioned convolution: one FFT of two quanta per block, one complex
/// multiply-accumulate per response partition.
struct Partitions {
    fft: Fft,
    /// Per response channel and partition: spectrum.
    response: Vec<Vec<(Vec<f64>, Vec<f64>)>>,
    /// Per input channel: spectra of the last inputs (a ring) and the previous block.
    history: [(Vec<(Vec<f64>, Vec<f64>)>, [f32; Q]); 2],
    head: usize,
}

#[derive(Default)]
pub struct Convolver {
    partitions: Option<Partitions>,
    /// Blocks for which the right channel of an earlier stereo input still rings.
    stereo: usize,
}

const N: usize = 2 * Q;

impl Convolver {
    pub fn set(&mut self, response: &[Vec<f32>], sr: f64, normalize: bool) {
        let len = response.first().map_or(0, Vec::len);
        if len == 0 {
            self.partitions = None;
            return;
        }
        let mut scale = 1.0;
        if normalize {
            let sum: f64 = response.iter().flatten().map(|&v| (v as f64).powi(2)).sum();
            let mut power = (sum / (response.len() * len) as f64).sqrt();
            if !power.is_finite() || power < 0.000125 {
                power = 0.000125;
            }
            scale = (1.0 / power * 0.00125 * 44100.0 / sr) as f32;
            if response.len() == 4 {
                scale *= 0.5;
            }
        }
        let fft = Fft::new(N);
        let count = len.div_ceil(Q);
        let spectra = response
            .iter()
            .map(|channel| {
                channel
                    .chunks(Q)
                    .map(|block| {
                        let (mut re, mut im) = (vec![0.0; N], vec![0.0; N]);
                        for (r, v) in re.iter_mut().zip(block) {
                            *r = (v * scale) as f64;
                        }
                        fft.run(&mut re, &mut im, false);
                        (re, im)
                    })
                    .collect()
            })
            .collect();
        let empty = || (vec![(vec![0.0; N], vec![0.0; N]); count], [0.0; Q]);
        self.partitions = Some(Partitions { fft, response: spectra, history: [empty(), empty()], head: 0 });
    }

    fn process(&mut self, input: &Bus, discrete: bool, out: &mut Bus) {
        let Some(p) = &mut self.partitions else {
            resize(out, 1);
            return;
        };
        let channels = p.response.len();
        let count = p.history[0].0.len();
        self.stereo = if input.len() > 1 { count + 1 } else { self.stereo.saturating_sub(1) };
        resize(out, if channels == 1 && self.stereo == 0 { 1 } else { 2 });
        const SILENT: [f32; Q] = [0.0; Q];
        p.head = (p.head + 1) % count;
        for (c, (ring, previous)) in p.history.iter_mut().enumerate() {
            // A mono input feeds both sides, except when up-mixed discretely.
            let block = match input.get(c) {
                Some(b) => b,
                None if discrete && channels == 1 => &SILENT,
                None => &input[0],
            };
            let (re, im) = &mut ring[p.head];
            for (to, from) in re.iter_mut().zip(previous.iter().chain(block)) {
                *to = *from as f64;
            }
            im.fill(0.0);
            p.fft.run(re, im, false);
            *previous = *block;
        }
        // (input channel, response channel, output channel)
        let paths: &[(usize, usize, usize)] = match channels {
            1 if out.len() == 1 => &[(0, 0, 0)],
            1 => &[(0, 0, 0), (1, 0, 1)],
            4 => &[(0, 0, 0), (1, 2, 0), (0, 1, 1), (1, 3, 1)],
            _ => &[(0, 0, 0), (1, 1, 1)],
        };
        for (o, out) in out.iter_mut().enumerate() {
            let (mut re, mut im) = ([0.0f64; N], [0.0f64; N]);
            for &(i, r, _) in paths.iter().filter(|p| p.2 == o) {
                for (k, (hr, hi)) in p.response[r].iter().enumerate() {
                    let (xr, xi) = &p.history[i].0[(p.head + count - k) % count];
                    for b in 0..N {
                        re[b] += xr[b] * hr[b] - xi[b] * hi[b];
                        im[b] += xr[b] * hi[b] + xi[b] * hr[b];
                    }
                }
            }
            p.fft.run(&mut re, &mut im, true);
            for (v, s) in out.iter_mut().zip(&re[Q..]) {
                *v = (s / N as f64) as f32;
            }
        }
    }
}

/// DynamicsCompressorNode: peak detector, soft-knee curve, attack/release smoothing, 6 ms
/// lookahead and the specified makeup gain.
pub struct Compressor {
    /// Smoothed gain in dB (<= 0): the `reduction` attribute.
    pub reduction: f32,
    delay: Vec<Vec<f32>>,
    pos: usize,
}

impl Default for Compressor {
    fn default() -> Compressor {
        Compressor { reduction: 0.0, delay: Vec::new(), pos: 0 }
    }
}

impl Compressor {
    fn process(&mut self, input: &Bus, params: &[[f32; Q]], out: &mut Bus, sr: f64) {
        let [threshold, knee, ratio, attack, release] = [0, 1, 2, 3, 4].map(|k| params[k][0]);
        let curve = |db: f32| {
            let over = db - threshold;
            if over <= 0.0 {
                db
            } else if over < knee {
                db + (1.0 / ratio - 1.0) * over * over / (2.0 * knee)
            } else {
                threshold + knee / 2.0 + (over - knee / 2.0) / ratio
            }
        };
        let makeup = 10f32.powf(-curve(0.0) * 0.6 / 20.0);
        let coefficient = |time: f32| if time > 0.0 { (-1.0 / (time as f64 * sr)).exp() as f32 } else { 0.0 };
        let (up, down) = (coefficient(attack), coefficient(release));
        let ahead = (0.006 * sr) as usize;
        let channels = input.len().max(self.delay.len());
        self.delay.resize_with(channels, || vec![0.0; ahead.max(1)]);
        resize(out, channels);
        let size = ahead.max(1);
        for i in 0..Q {
            let peak = input.iter().fold(0f32, |m, c| m.max(c[i].abs()));
            let db = 20.0 * peak.max(1e-6).log10();
            let target = curve(db) - db;
            let k = if target < self.reduction { up } else { down };
            self.reduction = target + (self.reduction - target) * k;
            let gain = 10f32.powf(self.reduction / 20.0) * makeup;
            for (c, (o, d)) in out.iter_mut().zip(&mut self.delay).enumerate() {
                o[i] = d[self.pos] * gain;
                d[self.pos] = input.get(c).map_or(0.0, |b| b[i]);
            }
            self.pos = (self.pos + 1) % size;
        }
    }
}

const HISTORY: usize = 32768;

pub struct Analyser {
    pub fft_size: usize,
    pub smoothing: f32,
    ring: Vec<f32>,
    pos: usize,
    smoothed: Vec<f32>,
    /// Frame at which `smoothed` was last updated (once per quantum).
    at: u64,
    mono: Bus,
}

impl Default for Analyser {
    fn default() -> Analyser {
        Analyser { fft_size: 2048, smoothing: 0.8,ring: vec![0.0; HISTORY], pos: 0, smoothed: Vec::new(), at: u64::MAX, mono: Vec::new() }
    }
}

impl Analyser {
    fn process(&mut self, input: &Bus, out: &mut Bus) {
        out.clone_from(input);
        resize(&mut self.mono, 1);
        mix(&mut self.mono, input, false);
        for &v in &self.mono[0] {
            self.ring[self.pos] = v;
            self.pos = (self.pos + 1) % HISTORY;
        }
    }

    /// The last `fft_size` samples, oldest first.
    pub fn time_data(&self) -> Vec<f32> {
        (0..self.fft_size).map(|i| self.ring[(self.pos + HISTORY - self.fft_size + i) % HISTORY]).collect()
    }

    /// Smoothed magnitudes in dB, `fft_size / 2` of them.
    pub fn frequency_data(&mut self, frame: u64) -> Vec<f32> {
        let n = self.fft_size;
        if self.at != frame || self.smoothed.len() != n / 2 {
            self.at = frame;
            self.smoothed.resize(n / 2, 0.0);
            let mut re: Vec<f64> = self.time_data().iter().enumerate().map(|(i, &v)| {
                let x = i as f64 / n as f64 * std::f64::consts::TAU;
                v as f64 * (0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos())
            }).collect();
            let mut im = vec![0.0; n];
            Fft::new(n).run(&mut re, &mut im, false);
            for (k, s) in self.smoothed.iter_mut().enumerate() {
                let magnitude = (re[k].hypot(im[k]) / n as f64) as f32;
                *s = self.smoothing * *s + (1.0 - self.smoothing) * magnitude;
                if !s.is_finite() {
                    *s = 0.0;
                }
            }
        }
        self.smoothed.iter().map(|v| 20.0 * v.log10()).collect()
    }
}

pub enum Kind {
    Destination,
    Listener,
    Gain,
    Delay(Delay),
    Biquad(Biquad),
    Iir(Box<Iir>),
    Shaper(Shaper),
    StereoPanner,
    Panner(Panner),
    Convolver(Box<Convolver>),
    Splitter,
    Merger,
    Compressor(Compressor),
    Analyser(Box<Analyser>),
    Oscillator(Box<Osc>),
    Constant(Sched),
    Source(Box<Source>),
}

impl Kind {
    pub fn new(name: &str) -> Option<Kind> {
        Some(match name {
            "destination" => Kind::Destination,
            "listener" => Kind::Listener,
            "gain" => Kind::Gain,
            "delay" => Kind::Delay(Delay::default()),
            "biquad" => Kind::Biquad(Biquad::default()),
            "iir" => Kind::Iir(Box::default()),
            "shaper" => Kind::Shaper(Shaper::default()),
            "stereo" => Kind::StereoPanner,
            "panner" => Kind::Panner(Panner::default()),
            "convolver" => Kind::Convolver(Box::default()),
            "splitter" => Kind::Splitter,
            "merger" => Kind::Merger,
            "compressor" => Kind::Compressor(Compressor::default()),
            "analyser" => Kind::Analyser(Box::default()),
            "oscillator" => Kind::Oscillator(Box::default()),
            "constant" => Kind::Constant(Sched::default()),
            "source" => Kind::Source(Box::default()),
            _ => return None,
        })
    }

    pub fn sched(&mut self) -> Option<&mut Sched> {
        match self {
            Kind::Oscillator(o) => Some(&mut o.sched),
            Kind::Constant(s) => Some(s),
            Kind::Source(s) => Some(&mut s.sched),
            _ => None,
        }
    }
}

/// What a node sees of one quantum.
pub struct Block<'a> {
    pub inputs: &'a [Bus],
    pub params: &'a [[f32; Q]],
    /// Some param (of the node, or of the listener) changes within the quantum.
    pub varies: bool,
    pub discrete: bool,
    pub listener: &'a Bus,
    pub frame: u64,
    pub sr: f64,
}

/// Compute the node's outputs; true when a source finished in this quantum.
/// Delay nodes are driven by the graph (it splits them in cycles).
pub fn process(kind: &mut Kind, b: Block, outs: &mut [Bus]) -> bool {
    let input = b.inputs.first();
    match kind {
        Kind::Destination => {
            if let Some(i) = input {
                outs[0].clone_from(i);
            }
        }
        Kind::Listener => {
            resize(&mut outs[0], b.params.len());
            outs[0].copy_from_slice(b.params);
        }
        Kind::Gain => {
            let i = &b.inputs[0];
            outs[0].clone_from(i);
            for c in outs[0].iter_mut() {
                for (v, g) in c.iter_mut().zip(&b.params[0]) {
                    *v *= g;
                }
            }
        }
        Kind::Delay(_) => {}
        Kind::Biquad(f) => f.process(&b.inputs[0], b.params, b.varies, b.discrete, &mut outs[0], b.sr),
        Kind::Iir(f) => f.process(&b.inputs[0], b.discrete, &mut outs[0]),
        Kind::Shaper(s) => s.process(&b.inputs[0], &mut outs[0]),
        Kind::StereoPanner => stereo_pan(&b.inputs[0], &b.params[0], &mut outs[0]),
        Kind::Panner(p) => p.process(&b.inputs[0], b.params, b.listener, b.varies, &mut outs[0]),
        Kind::Convolver(c) => c.process(&b.inputs[0], b.discrete, &mut outs[0]),
        Kind::Splitter => {
            for (k, o) in outs.iter_mut().enumerate() {
                resize(o, 1);
                if let Some(c) = b.inputs[0].get(k) {
                    o[0] = *c;
                }
            }
        }
        Kind::Merger => {
            resize(&mut outs[0], b.inputs.len());
            for (o, i) in outs[0].iter_mut().zip(b.inputs) {
                *o = i[0];
            }
        }
        Kind::Compressor(c) => c.process(&b.inputs[0], b.params, &mut outs[0], b.sr),
        Kind::Analyser(a) => a.process(&b.inputs[0], &mut outs[0]),
        Kind::Oscillator(o) => return o.process(b.params, &mut outs[0], b.frame, b.sr),
        Kind::Constant(s) => {
            resize(&mut outs[0], 1);
            let (first, last) = s.range(b.frame, b.sr);
            if first < last {
                outs[0][0][first..last].copy_from_slice(&b.params[0][first..last]);
            }
            return s.finished(b.frame, b.sr, false);
        }
        Kind::Source(s) => return s.process(b.params, &mut outs[0], b.frame, b.sr),
    }
    false
}
