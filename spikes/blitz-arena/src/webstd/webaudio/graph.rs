//! The audio graph of one context: connections, processing order, channel mixing and the
//! render loop.

use super::nodes::{self, Block, Kind};
use super::param::Param;
use super::Q;

/// One quantum of a signal, a block per channel.
pub type Bus = Vec<[f32; Q]>;

/// `bus` as `channels` silent channels.
pub fn resize(bus: &mut Bus, channels: usize) {
    bus.clear();
    bus.resize(channels, [0.0; Q]);
}

/// Add `src` into `dst` with the up- and down-mixing rules of the specification.
pub fn mix(dst: &mut Bus, src: &Bus, discrete: bool) {
    let shape = (src.len(), dst.len(), discrete);
    let mut add = |d: usize, s: usize, gain: f32| {
        for i in 0..Q {
            dst[d][i] += src[s][i] * gain;
        }
    };
    const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let paths: &[(usize, usize, f32)] = match shape {
        (1, 2, false) | (1, 4, false) => &[(0, 0, 1.0), (1, 0, 1.0)],
        (1, 6, false) => &[(2, 0, 1.0)],
        (2, 1, false) => &[(0, 0, 0.5), (0, 1, 0.5)],
        (4, 1, false) => &[(0, 0, 0.25), (0, 1, 0.25), (0, 2, 0.25), (0, 3, 0.25)],
        (6, 1, false) => &[(0, 0, H), (0, 1, H), (0, 2, 1.0), (0, 4, 0.5), (0, 5, 0.5)],
        (4, 2, false) => &[(0, 0, 0.5), (0, 2, 0.5), (1, 1, 0.5), (1, 3, 0.5)],
        (6, 2, false) => &[(0, 0, 1.0), (0, 2, H), (0, 4, H), (1, 1, 1.0), (1, 2, H), (1, 5, H)],
        (6, 4, false) => &[(0, 0, 1.0), (0, 2, H), (1, 1, 1.0), (1, 2, H), (2, 4, 1.0), (3, 5, 1.0)],
        (4, 6, false) => &[(0, 0, 1.0), (1, 1, 1.0), (4, 2, 1.0), (5, 3, 1.0)],
        (s, d, _) => {
            for c in 0..s.min(d) {
                add(c, c, 1.0);
            }
            return;
        }
    };
    for &(d, s, g) in paths {
        add(d, s, g);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Max,
    ClampedMax,
    Explicit,
}

pub struct Node {
    pub kind: Kind,
    pub params: Vec<Param>,
    pub channels: usize,
    pub mode: Mode,
    pub discrete: bool,
    /// Per input: (source node, output).
    pub inputs: Vec<Vec<(usize, usize)>>,
    /// Connections into params: (param, source node, output).
    pub pins: Vec<(usize, usize, usize)>,
    pub outs: Vec<Bus>,
    ins: Vec<Bus>,
    values: Vec<[f32; Q]>,
    /// Part of a cycle without a DelayNode: silent.
    muted: bool,
    /// A DelayNode in a cycle: read in order, written after all nodes.
    split: bool,
    /// The page holds no reference any more.
    pub released: bool,
    /// Freed: the slot is reused by the next node.
    dead: bool,
    /// Frames since a released node lost its last input (its tail).
    quiet: u64,
}

impl Node {
    pub fn new(kind: Kind, inputs: usize, outputs: usize, channels: usize, mode: Mode, discrete: bool, params: Vec<Param>) -> Node {
        Node { kind, params, channels, mode, discrete, inputs: vec![Vec::new(); inputs], pins: Vec::new(), outs: vec![vec![[0.0; Q]]; outputs.max(1)], ins: vec![Vec::new(); inputs], values: Vec::new(), muted: false, split: false, released: false, dead: false, quiet: 0 }
    }
}

pub struct Graph {
    pub sr: f64,
    pub length: usize,
    pub frame: u64,
    /// Node 0 is the destination, node 1 the listener.
    pub nodes: Vec<Node>,
    order: Vec<usize>,
    pub dirty: bool,
    /// The rendered signal, a buffer per destination channel.
    pub output: Vec<Vec<f32>>,
    listener: Bus,
    listener_varies: bool,
    /// Sum of the signals connected to one param.
    sum: Bus,
    free: Vec<usize>,
    /// Real-time contexts: the interleaved blocks not yet handed to the device.
    pub live: Option<Live>,
}

/// Pacing of a real-time context.
#[derive(Default)]
pub struct Live {
    pub block: Vec<f32>,
    /// Page time (ms) of the last pump or idle advance; None after a suspension.
    pub clock: Option<f64>,
    /// Frames to keep queued; grows after underruns.
    pub lookahead: f64,
    /// Frames queued when no device reports it (consumed by the clock).
    pub queued: f64,
    /// Frames of silent output since the last audible quantum.
    pub silent: u64,
}

/// Longest time a released node may ring after its input went away (delay lines add their own).
const TAIL_SECONDS: f64 = 3.0;

/// Strongly connected components of `0..n`, each after the ones it depends on (Tarjan,
/// iterative: a chain of thousands of nodes must not overflow the stack).
fn components(n: usize, deps: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let (mut index, mut low, mut on) = (vec![usize::MAX; n], vec![0; n], vec![false; n]);
    let (mut stack, mut work, mut out) = (Vec::new(), Vec::new(), Vec::new());
    let mut next = 0;
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        work.push((root, 0));
        while let Some(&(v, i)) = work.last() {
            if i == 0 && index[v] == usize::MAX {
                (index[v], low[v], on[v]) = (next, next, true);
                next += 1;
                stack.push(v);
            }
            if let Some(&w) = deps[v].get(i) {
                work.last_mut().expect("non-empty").1 += 1;
                if index[w] == usize::MAX {
                    work.push((w, 0));
                } else if on[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == index[v] {
                let at = stack.iter().rposition(|&x| x == v).expect("on the stack");
                let group: Vec<usize> = stack.split_off(at);
                for &x in &group {
                    on[x] = false;
                }
                out.push(group);
            }
        }
    }
    out
}

impl Graph {
    pub fn new(channels: usize, length: usize, sr: f64) -> Graph {
        Graph { sr, length, frame: 0, nodes: Vec::new(), order: Vec::new(), dirty: true, output: vec![vec![0.0; length]; channels], listener: Vec::new(), listener_varies: false, sum: Vec::new(), free: Vec::new(), live: None }
    }

    pub fn add(&mut self, node: Node) -> usize {
        self.dirty = true;
        match self.free.pop() {
            Some(i) => {
                self.nodes[i] = node;
                i
            }
            None => {
                self.nodes.push(node);
                self.nodes.len() - 1
            }
        }
    }

    /// Free the nodes the page dropped that can produce nothing any more, `frames` after the
    /// last call. A game makes a source (and often a gain) per sound effect.
    pub fn collect(&mut self, frames: u64) {
        for i in 2..self.nodes.len() {
            let node = &mut self.nodes[i];
            if node.dead || !node.released {
                continue;
            }
            let gone = match node.kind.sched() {
                Some(s) => s.done(),
                None => {
                    if node.inputs.iter().all(Vec::is_empty) && node.pins.is_empty() {
                        node.quiet += frames.max(1);
                    } else {
                        node.quiet = 0;
                    }
                    let tail = match &node.kind {
                        Kind::Delay(d) => TAIL_SECONDS + d.max,
                        _ => TAIL_SECONDS,
                    };
                    node.quiet as f64 > tail * self.sr
                }
            };
            if !gone {
                continue;
            }
            self.nodes[i] = Node::new(Kind::Gain, 0, 0, 1, Mode::Max, false, Vec::new());
            self.nodes[i].dead = true;
            for other in &mut self.nodes {
                for input in &mut other.inputs {
                    input.retain(|c| c.0 != i);
                }
                other.pins.retain(|c| c.1 != i);
            }
            self.free.push(i);
            self.dirty = true;
        }
    }

    /// Something is scheduled, or the output was audible within the tails of the graph.
    pub fn active(&mut self) -> bool {
        let scheduled = self.nodes.iter_mut().any(|n| n.kind.sched().is_some_and(|s| s.pending()));
        let longest = self.nodes.iter().filter_map(|n| if let Kind::Delay(d) = &n.kind { Some(d.max) } else { None }).fold(0.0, f64::max);
        scheduled || self.live.as_ref().is_some_and(|l| (l.silent as f64) < (1.0 + longest) * self.sr)
    }

    fn sort(&mut self) {
        let n = self.nodes.len();
        let deps = |split: &[bool]| -> Vec<Vec<usize>> {
            self.nodes
                .iter()
                .enumerate()
                .map(|(i, node)| {
                    let mut d: Vec<usize> = node.pins.iter().map(|p| p.1).collect();
                    if !split[i] {
                        d.extend(node.inputs.iter().flatten().map(|c| c.0));
                    }
                    if matches!(node.kind, Kind::Panner(_)) {
                        d.push(1);
                    }
                    d
                })
                .collect()
        };
        let cyclic = |group: &[usize], d: &[Vec<usize>]| group.len() > 1 || d[group[0]].contains(&group[0]);
        let mut split = vec![false; n];
        let first = deps(&split);
        for group in components(n, &first) {
            if cyclic(&group, &first) {
                for &i in &group {
                    split[i] = matches!(self.nodes[i].kind, Kind::Delay(_));
                }
            }
        }
        let second = deps(&split);
        let mut order = Vec::with_capacity(n);
        let mut muted = vec![false; n];
        for group in components(n, &second) {
            if cyclic(&group, &second) {
                for &i in &group {
                    muted[i] = true;
                }
            }
            order.extend(group.into_iter().filter(|&i| !self.nodes[i].dead));
        }
        for (i, node) in self.nodes.iter_mut().enumerate() {
            (node.split, node.muted) = (split[i], muted[i]);
        }
        self.order = order;
        self.dirty = false;
    }

    /// Mix the connected outputs into the node's inputs.
    fn gather(&self, node: &Node, ins: &mut [Bus]) {
        for (input, bus) in node.inputs.iter().zip(ins) {
            let widest = input.iter().map(|&(s, o)| self.nodes[s].outs[o].len()).max().unwrap_or(1);
            let channels = match node.mode {
                Mode::Max => widest,
                Mode::ClampedMax => widest.min(node.channels),
                Mode::Explicit => node.channels,
            };
            resize(bus, channels);
            for &(s, o) in input {
                mix(bus, &self.nodes[s].outs[o], node.discrete);
            }
        }
    }

    /// Run node `i`; true when it is a source that just finished.
    fn run(&mut self, i: usize) -> bool {
        if self.nodes[i].muted {
            for o in &mut self.nodes[i].outs {
                resize(o, 1);
            }
            return false;
        }
        let (mut ins, mut values) = (std::mem::take(&mut self.nodes[i].ins), std::mem::take(&mut self.nodes[i].values));
        let split = self.nodes[i].split;
        if !split {
            self.gather(&self.nodes[i], &mut ins);
        }
        let mut varies = matches!(self.nodes[i].kind, Kind::Panner(_)) && self.listener_varies;
        values.resize(self.nodes[i].params.len(), [0.0; Q]);
        let mut sum = std::mem::take(&mut self.sum);
        for (p, value) in values.iter_mut().enumerate() {
            sum.clear();
            for &(_, s, o) in self.nodes[i].pins.iter().filter(|c| c.0 == p) {
                if sum.is_empty() {
                    resize(&mut sum, 1);
                }
                mix(&mut sum, &self.nodes[s].outs[o], false);
            }
            varies |= self.nodes[i].params[p].compute(self.frame, self.sr, sum.first(), value);
        }
        self.sum = sum;
        let (frame, sr) = (self.frame, self.sr);
        let node = &mut self.nodes[i];
        let ended = if let Kind::Delay(d) = &mut node.kind {
            if !split {
                d.write(&ins[0], node.discrete, sr);
            }
            d.read(&values[0], split, &mut node.outs[0], sr);
            if !split {
                d.advance(sr);
            }
            false
        } else {
            let block = Block { inputs: &ins, params: &values, varies, discrete: node.discrete, listener: &self.listener, frame, sr };
            nodes::process(&mut node.kind, block, &mut node.outs)
        };
        if i == 1 {
            self.listener.clone_from(&node.outs[0]);
            self.listener_varies = varies;
        }
        (node.ins, node.values) = (ins, values);
        ended
    }

    fn quantum(&mut self, ended: &mut Vec<usize>) {
        if self.dirty {
            self.sort();
        }
        for k in 0..self.order.len() {
            let i = self.order[k];
            if self.run(i) {
                // A source cannot play twice: its samples are not needed any more.
                if let Kind::Source(s) = &mut self.nodes[i].kind {
                    s.data = Vec::new();
                }
                ended.push(i);
            }
        }
        for i in 0..self.nodes.len() {
            if self.nodes[i].split && !self.nodes[i].muted {
                let mut ins = std::mem::take(&mut self.nodes[i].ins);
                self.gather(&self.nodes[i], &mut ins);
                let node = &mut self.nodes[i];
                if let Kind::Delay(d) = &mut node.kind {
                    d.write(&ins[0], node.discrete, self.sr);
                    d.advance(self.sr);
                }
                node.ins = ins;
            }
        }
        let at = self.frame as usize;
        if let Some(signal) = self.nodes.first().map(|d| &d.outs[0]) {
            for (out, block) in self.output.iter_mut().zip(signal) {
                let n = Q.min(self.length.saturating_sub(at));
                out[at.min(self.length)..][..n].copy_from_slice(&block[..n]);
            }
        }
        if let (Some(live), Some(signal)) = (&mut self.live, self.nodes.first().map(|d| &d.outs[0])) {
            let mut audible = false;
            for i in 0..Q {
                for c in signal {
                    let v = if c[i].is_finite() { c[i].clamp(-1.0, 1.0) } else { 0.0 };
                    audible |= v.abs() > 1e-6;
                    live.block.push(v);
                }
            }
            live.silent = if audible { 0 } else { live.silent.saturating_add(Q as u64) };
        }
        self.frame += Q as u64;
    }

    /// Render whole quanta until `frame >= until`, stopping early after a quantum in which
    /// sources finished (their `ended` events are due). Returns those nodes.
    pub fn render(&mut self, until: u64) -> Vec<usize> {
        let mut ended = Vec::new();
        while self.frame < until && ended.is_empty() {
            self.quantum(&mut ended);
        }
        ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, channels: usize, params: Vec<Param>) -> Node {
        Node::new(Kind::new(name).unwrap(), 1, 1, channels, Mode::Max, false, params)
    }

    /// Constant source -> gain -> destination, with a delayed feedback loop on the gain.
    #[test]
    fn renders_a_cycle_through_a_delay() {
        let mut g = Graph::new(1, 4 * Q, 48000.0);
        g.nodes.push(node("destination", 1, Vec::new()));
        g.nodes.push(node("listener", 1, Vec::new()));
        g.nodes.push(node("constant", 1, vec![Param::new(1.0, -10.0, 10.0, false)]));
        g.nodes.push(node("gain", 1, vec![Param::new(0.5, -10.0, 10.0, false)]));
        g.nodes.push(node("delay", 1, vec![Param::new(0.0, 0.0, 1.0, false)]));
        if let Kind::Delay(d) = &mut g.nodes[4].kind {
            d.max = 1.0;
        }
        g.nodes[2].kind.sched().unwrap().start = Some(0.0);
        g.nodes[3].inputs[0] = vec![(2, 0), (4, 0)];
        g.nodes[4].inputs[0] = vec![(3, 0)];
        g.nodes[0].inputs[0] = vec![(3, 0)];
        assert!(g.render(4 * Q as u64).is_empty());
        // The loop adds half of the previous quantum each time.
        let out = &g.output[0];
        assert_eq!([out[0], out[Q], out[2 * Q]], [0.5, 0.75, 0.875]);
    }
}
