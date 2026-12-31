//! Signal processing shared by the nodes: radix-2 FFT, biquad coefficients, band-limited
//! oscillator tables and the panning formulas of the Web Audio specification.

use std::f64::consts::{PI, TAU};

/// In-place complex FFT of a power-of-two size.
pub struct Fft {
    n: usize,
    twiddle: Vec<(f64, f64)>,
}

impl Fft {
    pub fn new(n: usize) -> Fft {
        let twiddle = (0..n / 2).map(|k| { let (s, c) = (-TAU * k as f64 / n as f64).sin_cos(); (c, s) }).collect();
        Fft { n, twiddle }
    }

    /// Forward transform; `inverse` conjugates the twiddles and does not scale by 1/n.
    pub fn run(&self, re: &mut [f64], im: &mut [f64], inverse: bool) {
        let n = self.n;
        let bits = n.trailing_zeros();
        for i in 0..n {
            let j = i.reverse_bits() >> (usize::BITS - bits);
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let sign = if inverse { -1.0 } else { 1.0 };
        let mut len = 2;
        while len <= n {
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let (c, s) = self.twiddle[k * step];
                    let s = s * sign;
                    let (a, b) = (start + k, start + k + len / 2);
                    let (tr, ti) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
            }
            len *= 2;
        }
    }
}

/// Normalized biquad coefficients [b0, b1, b2, a1, a2] (BiquadFilterNode, "Filter
/// characteristics"). `kind`: index into the BiquadFilterType enumeration.
pub fn biquad(kind: u8, freq: f64, detune: f64, q: f64, gain: f64, sr: f64) -> [f64; 5] {
    let nyquist = sr / 2.0;
    let f = (freq * (detune / 1200.0).exp2()).clamp(0.0, nyquist) / nyquist;
    let a = 10f64.powf(gain / 40.0);
    let (sin, cos) = (PI * f).sin_cos();
    let through = |g: f64| [g, 0.0, 0.0, 0.0, 0.0];
    // The limits at 0 Hz, Nyquist and Q <= 0, where the general formulas degenerate.
    let edge = f <= 0.0 || f >= 1.0;
    let top = f >= 1.0;
    match kind {
        0 if edge => return through(if top { 1.0 } else { 0.0 }),
        1 if edge => return through(if top { 0.0 } else { 1.0 }),
        2 if edge => return through(0.0),
        3 if edge => return through(if top { a * a } else { 1.0 }),
        4 if edge => return through(if top { 1.0 } else { a * a }),
        5..=7 if edge => return through(1.0),
        2 if q <= 0.0 => return through(1.0),
        5 if q <= 0.0 => return through(a * a),
        6 if q <= 0.0 => return through(0.0),
        7 if q <= 0.0 => return through(-1.0),
        _ => {}
    }
    let aq = sin / (2.0 * q);
    let aqdb = sin / (2.0 * 10f64.powf(q / 20.0));
    let shelf = 2.0 * a.sqrt() * sin / 2.0 * std::f64::consts::SQRT_2;
    let (p, m) = (a + 1.0, a - 1.0);
    let [b0, b1, b2, a0, a1, a2] = match kind {
        0 => [(1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0, 1.0 + aqdb, -2.0 * cos, 1.0 - aqdb],
        1 => [(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0, 1.0 + aqdb, -2.0 * cos, 1.0 - aqdb],
        2 => [aq, 0.0, -aq, 1.0 + aq, -2.0 * cos, 1.0 - aq],
        3 => [a * (p - m * cos + shelf), 2.0 * a * (m - p * cos), a * (p - m * cos - shelf), p + m * cos + shelf, -2.0 * (m + p * cos), p + m * cos - shelf],
        4 => [a * (p + m * cos + shelf), -2.0 * a * (m + p * cos), a * (p + m * cos - shelf), p - m * cos + shelf, 2.0 * (m - p * cos), p - m * cos - shelf],
        5 => [1.0 + aq * a, -2.0 * cos, 1.0 - aq * a, 1.0 + aq / a, -2.0 * cos, 1.0 - aq / a],
        6 => [1.0, -2.0 * cos, 1.0, 1.0 + aq, -2.0 * cos, 1.0 - aq],
        _ => [1.0 - aq, -2.0 * cos, 1.0 + aq, 1.0 + aq, -2.0 * cos, 1.0 - aq],
    };
    [b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0]
}

/// Magnitude and phase of H(z) = b(z)/a(z) at each frequency in Hz (NaN outside 0..Nyquist).
pub fn response(b: &[f64], a: &[f64], freqs: &[f32], sr: f64) -> (Vec<f32>, Vec<f32>) {
    let poly = |c: &[f64], w: f64| {
        c.iter().enumerate().fold((0.0, 0.0), |(re, im), (k, &v)| (re + v * (w * k as f64).cos(), im - v * (w * k as f64).sin()))
    };
    freqs
        .iter()
        .map(|&f| {
            let f = f as f64;
            if !(0.0..=sr / 2.0).contains(&f) {
                return (f32::NAN, f32::NAN);
            }
            let w = TAU * f / sr;
            let ((nr, ni), (dr, di)) = (poly(b, w), poly(a, w));
            let d = dr * dr + di * di;
            let (re, im) = ((nr * dr + ni * di) / d, (ni * dr - nr * di) / d);
            (re.hypot(im) as f32, im.atan2(re) as f32)
        })
        .unzip()
}

pub const TABLE: usize = 4096;
const RANGES: usize = 34;

/// A periodic waveform as Fourier coefficients, with band-limited tables built on demand:
/// three per octave, each keeping only the partials below Nyquist.
pub struct Wave {
    real: Vec<f32>,
    imag: Vec<f32>,
    scale: f32,
    tables: Vec<Vec<f32>>,
}

impl Wave {
    pub fn new(mut real: Vec<f32>, mut imag: Vec<f32>, normalize: bool) -> Wave {
        real.truncate(TABLE / 2);
        imag.truncate(TABLE / 2);
        let mut w = Wave { real, imag, scale: 1.0, tables: vec![Vec::new(); RANGES] };
        if normalize {
            let peak = w.build(0).iter().fold(0f32, |m, v| m.max(v.abs()));
            if peak > 0.0 {
                w.scale = 1.0 / peak;
            }
        }
        w
    }

    /// Built-in OscillatorType shapes: 1 square, 2 sawtooth, 3 triangle.
    pub fn builtin(kind: u8) -> Wave {
        let imag = (0..TABLE / 2)
            .map(|n| {
                if n == 0 {
                    return 0.0;
                }
                let x = n as f64 * PI;
                (match kind {
                    1 => 2.0 / x * (1.0 - (-1f64).powi(n as i32)),
                    2 => -(-1f64).powi(n as i32) * 2.0 / x,
                    _ => 8.0 * (x / 2.0).sin() / (x * x),
                }) as f32
            })
            .collect();
        Wave::new(vec![0.0; TABLE / 2], imag, true)
    }

    fn build(&self, range: usize) -> Vec<f32> {
        let partials = ((TABLE / 2) as f64 * (-(range as f64) / 3.0).exp2()) as usize;
        let mut re = vec![0.0; TABLE];
        let mut im = vec![0.0; TABLE];
        for k in 1..self.real.len().min(partials + 1) {
            re[k] = (self.real[k] * self.scale) as f64;
            im[k] = (-self.imag.get(k).copied().unwrap_or(0.0) * self.scale) as f64;
        }
        Fft::new(TABLE).run(&mut re, &mut im, true);
        re.into_iter().map(|v| v as f32).collect()
    }

    /// The table for a fundamental of `freq` Hz.
    pub fn table(&mut self, freq: f64, sr: f64) -> &[f32] {
        let max = (sr / 2.0 / freq.abs().max(1e-3)).floor().max(0.0);
        let range = (((TABLE / 2) as f64 / max).log2() * 3.0).ceil().clamp(0.0, (RANGES - 1) as f64) as usize;
        if self.tables[range].is_empty() {
            self.tables[range] = self.build(range);
        }
        &self.tables[range]
    }
}

/// Equal-power gains for a position `x` in 0 (left) ..= 1 (right).
pub fn equal_power(x: f64) -> (f64, f64) {
    let (s, c) = (x * std::f64::consts::FRAC_PI_2).sin_cos();
    (c, s)
}

pub type Vec3 = [f64; 3];

fn dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(a: Vec3) -> Vec3 {
    let l = dot(a, a).sqrt();
    if l == 0.0 { a } else { [a[0] / l, a[1] / l, a[2] / l] }
}

/// Azimuth of `source` seen by the listener, degrees in -180..=180 (PannerNode, "Azimuth and
/// Elevation"), folded to -90..=90 for equal-power panning.
pub fn azimuth(source: Vec3, listener: Vec3, forward: Vec3, up: Vec3) -> f64 {
    let s = unit(sub(source, listener));
    let right = unit(cross(forward, up));
    if s == [0.0; 3] || right == [0.0; 3] {
        return 0.0;
    }
    let ahead = unit(forward);
    let up = cross(right, ahead);
    let d = dot(s, up);
    let p = unit(sub(s, [up[0] * d, up[1] * d, up[2] * d]));
    let mut az = dot(p, right).clamp(-1.0, 1.0).acos().to_degrees();
    if dot(p, ahead) < 0.0 {
        az = 360.0 - az;
    }
    az = if az <= 270.0 { 90.0 - az } else { 450.0 - az };
    if az < -90.0 {
        -180.0 - az
    } else if az > 90.0 {
        180.0 - az
    } else {
        az
    }
}

/// Distance gain; `model` indexes DistanceModelType (linear, inverse, exponential).
pub fn distance_gain(model: u8, d: f64, reference: f64, max: f64, rolloff: f64) -> f64 {
    match model {
        0 => {
            let (lo, hi) = (reference.min(max), reference.max(max));
            let f = rolloff.clamp(0.0, 1.0);
            if lo == hi {
                return 1.0 - f;
            }
            1.0 - f * (d.clamp(lo, hi) - lo) / (hi - lo)
        }
        _ if reference == 0.0 => 0.0,
        1 => reference / (reference + rolloff * (d.max(reference) - reference)),
        _ => (d.max(reference) / reference).powf(-rolloff),
    }
}

/// Gain of a directional source: `inner`/`outer` cone angles in degrees.
pub fn cone_gain(source: Vec3, listener: Vec3, orientation: Vec3, inner: f64, outer: f64, outer_gain: f64) -> f64 {
    if orientation == [0.0; 3] || (inner == 360.0 && outer == 360.0) {
        return 1.0;
    }
    let angle = dot(unit(sub(listener, source)), unit(orientation)).clamp(-1.0, 1.0).acos().to_degrees().abs();
    let (lo, hi) = (inner.abs() / 2.0, outer.abs() / 2.0);
    if angle <= lo {
        1.0
    } else if angle >= hi {
        outer_gain
    } else {
        let x = (angle - lo) / (hi - lo);
        (1.0 - x) + outer_gain * x
    }
}
