//! AudioParam: the automation timeline and its evaluation (Web Audio 1.0, "Computation of
//! Value"). The timeline is compacted as time advances: `events[0]` is the running segment and
//! `v0` the value it started from, so evaluating a sample is O(1).

use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Set,
    Lin,
    Exp,
    Target,
    Curve,
}

#[derive(Clone)]
pub struct Event {
    pub kind: Kind,
    /// Start time; for ramps the end time.
    pub time: f64,
    /// Value, or the target of `Target`.
    pub value: f64,
    /// Time constant of `Target`; duration of `Curve`.
    pub extra: f64,
    pub curve: Vec<f32>,
    /// Ramps: the value aimed at; `extra` is the time it would be reached. They differ from
    /// `value` and `time` after cancelAndHoldAtTime cut the ramp short.
    pub aim: f64,
    /// `Curve`: end of the event (shorter than `time + extra` after cancelAndHoldAtTime).
    pub end: f64,
}

impl Event {
    fn ramp(&self) -> bool {
        matches!(self.kind, Kind::Lin | Kind::Exp)
    }

    /// Value of this segment at `t >= time`, having started from `v0`.
    fn at(&self, v0: f64, t: f64) -> f64 {
        match self.kind {
            Kind::Set | Kind::Lin | Kind::Exp => self.value,
            Kind::Target if self.extra == 0.0 => self.value,
            Kind::Target => self.value + (v0 - self.value) * (-(t - self.time) / self.extra).exp(),
            Kind::Curve => {
                let n = self.curve.len();
                let pos = (n - 1) as f64 / self.extra * (t.min(self.end) - self.time);
                let k = (pos.max(0.0) as usize).min(n - 1);
                if k + 1 >= n {
                    return self.curve[n - 1] as f64;
                }
                let (a, b) = (self.curve[k] as f64, self.curve[k + 1] as f64);
                a + (b - a) * (pos - k as f64)
            }
        }
    }
}

pub struct Param {
    /// [[current value]]: the intrinsic value at the start of the last quantum (or as set).
    pub value: f64,
    pub default: f32,
    pub min: f32,
    pub max: f32,
    pub k_rate: bool,
    events: VecDeque<Event>,
    v0: f64,
}

impl Param {
    pub fn new(default: f32, min: f32, max: f32, k_rate: bool) -> Param {
        Param { value: default as f64, default, min, max, k_rate, events: VecDeque::new(), v0: default as f64 }
    }

    pub fn automated(&self) -> bool {
        !self.events.is_empty()
    }

    /// Intrinsic value at `t`; `t` never goes backwards between calls.
    pub fn eval(&mut self, t: f64) -> f64 {
        while self.events.len() > 1 && self.events[1].time <= t {
            let at = self.events[1].time;
            self.v0 = if self.events[0].time <= at { self.events[0].at(self.v0, at) } else { self.value };
            self.events.pop_front();
        }
        let Some(e) = self.events.front() else { return self.value };
        if e.time > t {
            return self.value;
        }
        match self.events.get(1) {
            Some(next) if next.ramp() => {
                let (t0, v0) = match e.kind {
                    Kind::Target => (e.time, self.v0),
                    Kind::Curve => (e.end, e.at(self.v0, e.end)),
                    _ => (e.time, e.value),
                };
                if t < t0 {
                    // Still inside the curve that precedes the ramp.
                    return e.at(self.v0, t);
                }
                let x = (t - t0) / (next.extra - t0);
                match next.kind {
                    Kind::Lin => v0 + (next.aim - v0) * x,
                    _ if v0 == 0.0 || v0 * next.aim < 0.0 => v0,
                    _ => v0 * (next.aim / v0).powf(x),
                }
            }
            _ => e.at(self.v0, t),
        }
    }

    /// Insert an automation event at or after `now`; false when it overlaps a value curve.
    pub fn insert(&mut self, mut ev: Event, now: f64) -> bool {
        // Drop what is over, so a context that renders nothing does not collect events.
        self.eval(now);
        ev.time = ev.time.max(now);
        ev.end = ev.time + if ev.kind == Kind::Curve { ev.extra } else { 0.0 };
        let overlaps = self.events.iter().any(|e| {
            (e.kind == Kind::Curve && ev.time >= e.time && ev.time < e.end) || (ev.kind == Kind::Curve && e.time > ev.time && e.time < ev.end)
        });
        if overlaps {
            return false;
        }
        if ev.ramp() {
            (ev.extra, ev.aim) = (ev.time, ev.value);
        }
        // A ramp with nothing before it starts from the current value, now.
        if ev.ramp() && self.events.is_empty() {
            self.events.push_back(Event { kind: Kind::Set, time: now, value: self.value, extra: 0.0, curve: Vec::new(), aim: 0.0, end: now });
        }
        // After the events of the same time; only a repeated setValueAtTime is redundant.
        let i = self.events.partition_point(|e| e.time <= ev.time);
        match i.checked_sub(1).map(|p| &mut self.events[p]) {
            Some(last) if last.time == ev.time && last.kind == Kind::Set && ev.kind == Kind::Set => *last = ev,
            _ => {
                if i == 0 {
                    self.v0 = self.value;
                }
                self.events.insert(i, ev);
            }
        }
        true
    }

    /// The `value` setter: the current value, and a setValueAtTime at `now`.
    pub fn set(&mut self, v: f64, now: f64) -> bool {
        self.value = v;
        self.insert(Event { kind: Kind::Set, time: now, value: v, extra: 0.0, curve: Vec::new(), aim: 0.0, end: now }, now)
    }

    pub fn cancel(&mut self, at: f64) {
        self.events.retain(|e| e.time < at && !(e.kind == Kind::Curve && e.end > at));
    }

    pub fn cancel_and_hold(&mut self, at: f64) {
        let next = self.events.partition_point(|e| e.time <= at);
        let held = {
            let mut probe = Param { events: self.events.clone(), ..*self };
            // Held at single precision, as the output computes it.
            probe.eval(at) as f32 as f64
        };
        let ramp = self.events.get(next).filter(|e| e.ramp()).cloned();
        let prev = next.checked_sub(1).map(|i| (i, self.events[i].kind, self.events[i].end));
        self.events.truncate(next);
        let hold = |events: &mut VecDeque<Event>, kind| events.push_back(Event { kind, time: at, value: held, extra: 0.0, curve: Vec::new(), aim: 0.0, end: at });
        match (ramp, prev) {
            // A curve that would start now has not started.
            (None, Some((i, Kind::Curve, _))) if self.events[i].time == at => self.events.truncate(i),
            (Some(cut), _) => self.events.push_back(Event { time: at, value: held, end: at, ..cut }),
            (None, Some((_, Kind::Target, _))) => hold(&mut self.events, Kind::Set),
            (None, Some((i, Kind::Curve, end))) if at < end => {
                self.events[i].end = at;
                hold(&mut self.events, Kind::Set);
            }
            _ => {}
        }
    }

    /// Computed values for one quantum starting at `frame`, with the summed audio-rate input.
    /// None when the value is constant over the quantum (then it is `out[0]`).
    pub fn compute(&mut self, frame: u64, sr: f64, input: Option<&[f32; super::Q]>, out: &mut [f32; super::Q]) -> bool {
        let (default, min, max) = (self.default, self.min, self.max);
        let limit = move |v: f32| if v.is_nan() { default } else { v.clamp(min, max) };
        let first = self.eval(frame as f64 / sr);
        let varies = !self.k_rate && (self.automated() || input.is_some());
        if varies {
            for (i, o) in out.iter_mut().enumerate() {
                let v = self.eval((frame + i as u64) as f64 / sr) as f32;
                *o = limit(v + input.map_or(0.0, |b| b[i]));
            }
        } else {
            out.fill(limit(first as f32 + input.map_or(0.0, |b| b[0])));
        }
        self.value = first;
        varies
    }
}
