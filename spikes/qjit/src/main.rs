//! quickjs-jit spike: interpreter vs JIT benchmarks, and a hibernation-fit prototype
//! (flush all JIT state, keep running, re-JIT). See tasks/quickjs-jit.md.
//!
//!   qjit-spike bench <js-dir>   Octane subset, repo microbenchmarks, bundle parse/run
//!   qjit-spike flush <js-dir>   JIT -> detach (simulated hibernate) -> interpret -> re-attach

use rquickjs::{allocator::Allocator, convert::Coerced, Context, Runtime};
use rquickjs_jit::{Jit, JitConfig};
use std::{
    alloc::{alloc, dealloc, Layout},
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};

// ---------- engine ----------

struct Engine {
    jit: Option<Jit>, // dropped first: detaches the backend before the runtime goes away
    ctx: Context,
    rt: Runtime,
}

impl Engine {
    fn new(jit: bool, track: bool) -> Engine {
        let rt = if track { Runtime::new_with_alloc(Tracker).unwrap() } else { Runtime::new().unwrap() };
        let ctx = Context::full(&rt).unwrap();
        let jit = jit.then(|| Jit::attach(&rt, JitConfig::default()).expect("jit attach"));
        let e = Engine { jit, ctx, rt };
        e.eval("globalThis.self = globalThis; globalThis.console = { log() {}, warn() {}, error() {}, info() {} }; 0");
        e
    }

    fn eval(&self, src: &str) -> String {
        // Sloppy-mode global eval, like a <script> (rquickjs defaults to strict).
        let mut o = rquickjs::context::EvalOptions::default();
        o.strict = false;
        self.ctx.with(|ctx| match ctx.eval_with_options::<Coerced<String>, _>(src, o) {
            Ok(s) => s.0,
            Err(_) => {
                let e = ctx.catch();
                let msg: Coerced<String> = e.get().unwrap_or(Coerced(String::from("?")));
                panic!("JS error: {}", msg.0)
            }
        })
    }

    fn set_str(&self, name: &str, val: &str) {
        self.ctx.with(|ctx| ctx.globals().set(name, val).unwrap());
    }

    fn poll(&self) {
        if let Some(j) = &self.jit {
            j.poll();
        }
    }

    fn native_entries(&self) -> u64 {
        self.jit.as_ref().map_or(0, |j| j.metrics().native_entries)
    }
}

fn read(dir: &Path, f: &str) -> String {
    std::fs::read_to_string(dir.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"))
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

// ---------- bench ----------

const OCTANE: &[&str] = &["richards", "deltablue", "raytrace", "navier-stokes", "crypto", "splay"];
const MICRO: &[&str] =
    &["scalar-loop", "property-heavy", "objects-polymorphic", "calls-closures", "methods-dynamic", "strings-json"];

const OCTANE_DRIVER: &str = r#"
var __r = [];
BenchmarkSuite.RunSuites({
  NotifyResult: function (n, s) { __r.push(s); },
  NotifyError: function (n, e) { throw new Error(n + ': ' + e); },
  NotifyScore: function (s) {}
});
__r.join(' ')
"#;

const REACT_APP: &str = r#"
function App(n) {
  var rows = [];
  for (var i = 0; i < n; i++)
    rows.push(React.createElement('tr', { key: i, className: i % 2 ? 'odd' : 'even' },
      React.createElement('td', null, 'Row ' + i),
      React.createElement('td', { style: { width: i % 50 } }, String(i * i))));
  return React.createElement('table', null, React.createElement('tbody', null, rows));
}
"#;

fn octane(dir: &Path) {
    println!("## Octane subset (score, higher is better; Octane's own 1 s timing loop)");
    println!("| benchmark | quickjs-ng 0.16 interp | quickjs-jit | ratio |");
    for b in OCTANE {
        let mut s = [0.0; 2];
        for (i, jit) in [false, true].into_iter().enumerate() {
            let e = Engine::new(jit, false);
            e.eval(&octane_base(dir));
            e.eval(&read(dir, &format!("{b}.js")));
            s[i] = e.eval(OCTANE_DRIVER).split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(f64::NAN);
        }
        println!("| {b} | {:.0} | {:.0} | {:.2}x |", s[0], s[1], s[1] / s[0]);
    }

}

fn micro() {
    let spike_js = Path::new(env!("CARGO_MANIFEST_DIR")).join("js");
    println!("\n## Repo microbenchmarks (ms per 10 x workload(2000,0); 64 warm batches, median of 16)");
    println!("| workload | interp ms | jit ms | speedup |");
    for b in MICRO {
        let mut t = [0.0; 2];
        for (i, jit) in [false, true].into_iter().enumerate() {
            let e = Engine::new(jit, false);
            e.eval(&read(&spike_js, &format!("{b}.js")));
            let batch = "for (var __i = 0; __i < 10; __i++) workload(2000, 0, globalThis.workloadArgument); 0";
            for _ in 0..64 {
                e.eval(batch);
                e.poll();
            }
            t[i] = median((0..16).map(|_| { let s = Instant::now(); e.eval(batch); let d = ms(s); e.poll(); d }).collect());
        }
        println!("| {b} | {:.3} | {:.3} | {:.1}x |", t[0], t[1], t[0] / t[1]);
    }

}

fn bundles(dir: &Path) {
    println!("\n## Realistic bundles (ms, median of 5 fresh runtimes)");
    println!("| phase | interp | jit |");
    let rows: &[(&str, &dyn Fn(&Engine) -> f64)] = &[
        ("three.min.js 670 KB: compile only (new Function)", &|e| {
            e.set_str("SRC", &read(dir, "three.js"));
            let s = Instant::now();
            e.eval("new Function(SRC), 0");
            ms(s)
        }),
        ("three.min.js 670 KB: parse + top-level run", &|e| {
            let src = read(dir, "three.js");
            let s = Instant::now();
            e.eval(&src);
            ms(s)
        }),
        ("react + react-dom-server 46 KB: parse + run", &|e| {
            let src = read(dir, "react.js") + "\n" + &read(dir, "react-dom-server.js");
            let s = Instant::now();
            e.eval(&src);
            ms(s)
        }),
        ("React renderToString 1000-row table, 1st call", &|e| {
            e.eval(&(read(dir, "react.js") + "\n" + &read(dir, "react-dom-server.js") + REACT_APP));
            let s = Instant::now();
            e.eval("ReactDOMServer.renderToString(App(1000)).length");
            ms(s)
        }),
        ("React renderToString 1000 rows, 30 calls (warm)", &|e| {
            e.eval(&(read(dir, "react.js") + "\n" + &read(dir, "react-dom-server.js") + REACT_APP));
            for _ in 0..10 {
                e.eval("ReactDOMServer.renderToString(App(1000)).length");
                e.poll();
            }
            let s = Instant::now();
            e.eval("var n = 0; for (var k = 0; k < 30; k++) n += ReactDOMServer.renderToString(App(1000)).length; n");
            ms(s)
        }),
    ];
    for (name, f) in rows {
        let r: Vec<f64> = [false, true]
            .into_iter()
            .map(|jit| median((0..5).map(|_| f(&Engine::new(jit, false))).collect()))
            .collect();
        println!("| {name} | {:.1} | {:.1} |", r[0], r[1]);
    }
    let e = Engine::new(true, false);
    e.eval(&(read(dir, "react.js") + "\n" + &read(dir, "react-dom-server.js") + REACT_APP));
    for _ in 0..40 {
        e.eval("ReactDOMServer.renderToString(App(1000)).length");
        e.poll();
    }
    println!("\nReact warm JIT metrics: {:?}", e.jit.as_ref().unwrap().metrics());
}

// ---------- flush prototype ----------

/// System-malloc wrapper that records every live JS-heap block, so the whole heap can be
/// scanned for pointers (stand-in for sarko's arena audit).
struct Tracker;
static LIVE: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
const HDR: usize = 16;

unsafe impl Allocator for Tracker {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        unsafe {
            let p = alloc(Layout::from_size_align(size + HDR, 16).unwrap());
            if p.is_null() {
                return p;
            }
            *(p as *mut usize) = size;
            LIVE.lock().unwrap().insert(p as usize + HDR, size);
            p.add(HDR)
        }
    }
    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        let n = count.checked_mul(size).unwrap();
        let p = self.alloc(n);
        if !p.is_null() {
            unsafe { p.write_bytes(0, n) };
        }
        p
    }
    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        unsafe {
            let size = Self::usable_size(ptr);
            LIVE.lock().unwrap().remove(&(ptr as usize));
            dealloc(ptr.sub(HDR), Layout::from_size_align(size + HDR, 16).unwrap());
        }
    }
    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        if ptr.is_null() {
            return self.alloc(new_size);
        }
        let q = self.alloc(new_size);
        if !q.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(ptr, q, Self::usable_size(ptr).min(new_size));
                self.dealloc(ptr);
            }
        }
        q
    }
    unsafe fn usable_size(ptr: *mut u8) -> usize {
        unsafe { *(ptr.sub(HDR) as *const usize) }
    }
}

/// Committed private executable regions of this process (JIT code; images are MEM_IMAGE).
fn exec_regions() -> Vec<(usize, usize)> {
    use windows_sys::Win32::System::Memory::*;
    let mut out = vec![];
    let mut addr = 0x10000usize;
    while addr < 0x7fff_ffff_0000 {
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(addr as _, &mut mbi, std::mem::size_of_val(&mbi)) } == 0 {
            break;
        }
        let (base, size) = (mbi.BaseAddress as usize, mbi.RegionSize);
        if mbi.State == MEM_COMMIT && mbi.Type == MEM_PRIVATE && mbi.Protect & 0xF0 != 0 {
            out.push((base, size));
        }
        addr = base + size;
    }
    out
}

/// Region type (MEM_IMAGE / MEM_PRIVATE / MEM_MAPPED) if `v` is committed memory.
fn committed(v: usize) -> Option<u32> {
    use windows_sys::Win32::System::Memory::*;
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { VirtualQuery(v as _, &mut mbi, std::mem::size_of_val(&mbi)) != 0 };
    (ok && mbi.State == MEM_COMMIT).then_some(mbi.Type)
}

#[derive(Debug, Default)]
struct Scan {
    blocks: usize,
    bytes: usize,
    exec_regions: usize,
    exec_bytes: usize,
    to_jit_code: usize,
    to_other_outside: usize,
    /// outside hits by region type: (MEM_IMAGE of another module, MEM_PRIVATE, MEM_MAPPED)
    outside_image_private_mapped: (usize, usize, usize),
}

/// Scan every live JS-heap word: pointers into JIT code, and pointers to committed memory
/// that is neither the JS heap nor this exe image (Rust heap, stacks, ...).
fn scan() -> Scan {
    let image = unsafe {
        // PE: e_lfanew at 0x3c; OptionalHeader at +0x18; SizeOfImage at OptionalHeader+56.
        let base = scan_image_base();
        let nt = base + *((base + 0x3c) as *const u32) as usize;
        (base, base + *((nt + 0x18 + 56) as *const u32) as usize)
    };
    let regions = exec_regions();
    let live = LIVE.lock().unwrap();
    let in_heap = |v: usize| live.range(..=v).next_back().is_some_and(|(&b, &s)| v < b + s.max(1));
    let mut s = Scan {
        exec_regions: regions.len(),
        exec_bytes: regions.iter().map(|r| r.1).sum(),
        ..Default::default()
    };
    for (&b, &size) in live.iter() {
        s.blocks += 1;
        s.bytes += size;
        for off in (0..size / 8 * 8).step_by(8) {
            let v = unsafe { *((b + off) as *const usize) };
            if !(0x10000..0x7fff_ffff_ffff).contains(&v) {
                continue;
            }
            if regions.iter().any(|&(rb, rs)| v >= rb && v < rb + rs) {
                s.to_jit_code += 1;
            } else if !in_heap(v) && !(v >= image.0 && v < image.1) {
                use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_PRIVATE};
                match committed(v) {
                    None => {}
                    Some(t) => {
                        s.to_other_outside += 1;
                        let c = &mut s.outside_image_private_mapped;
                        if t == MEM_IMAGE { c.0 += 1 } else if t == MEM_PRIVATE { c.1 += 1 } else { c.2 += 1 }
                    }
                }
            }
        }
    }
    s
}

fn scan_image_base() -> usize {
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> usize;
    }
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

const FLUSH_WORK: &str = r#"
(function () {
  for (var i = 0; i < 60; i++) runRichards();   // self-checking: throws on wrong result
  for (var i = 0; i < 60; i++) deltaBlue();      // self-checking
  var acc = 0;
  for (var j = 0; j < 20000; j++) acc = (acc + hot(j)) | 0;
  return acc;
})()
"#;

fn flush(dir: &Path) {
    let mut e = Engine::new(true, true);
    println!("  fresh runtime+context: {:?}", scan());
    e.eval(&octane_base(dir));
    e.eval(&read(dir, "richards.js"));
    e.eval(&read(dir, "deltablue.js"));
    e.eval("function hot(x) { var s = 0; for (var k = 0; k < 50; k++) s = (s + x * k) & 0xffff; return s; }");

    let step = |e: &Engine, label: &str| {
        let t = Instant::now();
        let mut r = String::new();
        for _ in 0..5 {
            r = e.eval(FLUSH_WORK);
            e.poll();
        }
        println!("{label}: result={r} time={:.0} ms native_entries={}", ms(t), e.native_entries());
        r
    };

    let r1 = step(&e, "1 JIT attached     ");
    let m = e.jit.as_ref().unwrap().metrics();
    println!("  installed={} code_bytes={} tier2_entries={}", m.installed, m.code_bytes, m.tier2_entries);
    println!("  heap scan with JIT live:  {:?}", scan());

    // Simulated hibernate: detach the backend (JS_SetJitBackend(rt, NULL, NULL)) at an idle
    // point. This releases the cached entry handle, the fast-entry state pointer and the
    // backend opaque, and frees all code pages.
    let t = Instant::now();
    e.jit = None;
    println!("  detach (flush) took {:.2} ms", ms(t));
    e.rt.run_gc();
    println!("  heap scan after detach:   {:?}", scan());

    let r2 = step(&e, "2 detached (interp)");
    // Simulated revive in a new process: attach a fresh backend; everything starts cold.
    let t = Instant::now();
    e.jit = Some(Jit::attach(&e.rt, JitConfig::default()).unwrap());
    println!("  re-attach took {:.2} ms", ms(t));
    let r3 = step(&e, "3 re-attached JIT  ");
    assert!(r1 == r2 && r2 == r3, "results diverged");
    assert!(e.native_entries() > 0, "no native entries after re-attach");
    println!("OK: same results across JIT -> flush -> interpreter -> re-JIT");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = PathBuf::from(args.get(2).cloned().unwrap_or_else(|| "../../.verify/qjit-js".into()));
    let cmd = args.get(1).cloned().unwrap_or_default();
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || match cmd.as_str() {
            "bench" => { octane(&dir); micro(); bundles(&dir) }
            "octane" => octane(&dir),
            "micro" => micro(),
            "bundles" => bundles(&dir),
            "flush" => flush(&dir),
            _ => eprintln!("usage: qjit-spike bench|octane|micro|bundles|flush <js-dir>"),
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Octane's base.js assigns performance.now, which is read-only in quickjs-ng; give it a
/// plain object so it falls back to Date.
fn octane_base(dir: &Path) -> String {
    "Object.defineProperty(globalThis, 'performance', { value: {}, writable: true, configurable: true });\n"
        .to_string()
        + &read(dir, "base.js")
}
