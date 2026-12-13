//! V8 in a sarko arena, revived in another process (S3.1 spike, made production-shaped in
//! S3.2; see tasks/v8-arena.md). Process-per-tab: one process = one arena = one V8 world.
//! Modes:
//!   v8-arena run [--jit] [--dir D] [--heap MB] [--gc] [--same] [--keep]
//!                                 parent: build state in an arena, save the V8 world,
//!                                 hibernate to D, spawn a child that revives it
//!   v8-arena child <snap> <flags> child: revive, adopt the V8 world, call the parent's code
//!   v8-arena bench <js-dir> <workload> [--jitless]   V8 side of the QuickJS comparison
//!   v8-arena threads              OS threads, default vs single-threaded platform
//!   v8-arena snapshot <MB>        fallback: V8 startup snapshot of a context, timed
//!   v8-arena base                 where the exe and a stack local live

#[path = "../../../src/arena.rs"]
#[allow(dead_code, unused_mut)]
mod arena;
mod bench;
mod hooks;
mod pages;
mod world;

use std::time::Instant;

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

const SCRIPT: &str = r#"
var counter = 0;
const m = new Map();
for (let i = 0; i < 1000; i++) m.set('k' + i, { i, sq: i * i });
function makeAdder(x) { return y => x + y + counter++; }
const add5 = makeAdder(5);
class P { constructor(n) { this.n = n } greet() { return 'hi ' + this.n } }
globalThis.p = new P('parent');
function hot(n) { let s = 0; for (let i = 0; i < n; i++) s = (s + i * i) % 1000003; return s }
globalThis.ballast = [];
function grow(mb) { for (let i = 0; i < mb * 4000; i++) ballast.push({ i, s: 'b' + i, a: [i, i + 1] }); }
globalThis.probe = function () {
  return [add5(10), m.get('k77').sq, m.size, p.greet(), counter, hot(2000000), ballast.length].join(',');
};
"#;

/// Everything the child needs, allocated inside the arena; its address is the arena root.
struct Root {
    _platform: v8::SharedRef<v8::Platform>,
    isolate: v8::OwnedIsolate,
    context: v8::Global<v8::Context>,
    probe: v8::Global<v8::Function>,
}

fn flags(jit: bool) -> &'static str {
    if jit { "--single-threaded --allow-natives-syntax" } else { "--single-threaded --jitless --allow-natives-syntax" }
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

const OPT_STATUS: &str = "'hot status ' + %GetOptimizationStatus(hot).toString(2) + ' (bit 4 optimized, 5 maglev, 6 turbofan, 7 interpreted)'";

fn call_probe(isolate: &mut v8::Isolate, context: &v8::Global<v8::Context>, probe: &v8::Global<v8::Function>) -> String {
    v8::scope_with_context!(let scope, isolate, context);
    let f = v8::Local::new(scope, probe);
    let undefined = v8::undefined(scope).into();
    let r = f.call(scope, undefined, &[]).expect("probe threw");
    r.to_rust_string_lossy(scope)
}

fn arg_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn run(args: &[String]) {
    let jit = args.iter().any(|a| a == "--jit");
    let dir = arg_value(args, "--dir")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_exe().unwrap().parent().unwrap().to_path_buf());
    let heap_mb: usize = arg_value(args, "--heap").and_then(|s| s.parse().ok()).unwrap_or(0);
    println!("hooked imports: {}", hooks::install().len());
    install_crash_reporter();
    let a = arena::Arena::create().unwrap();
    pages::bind(a.slot());
    let t0 = Instant::now();
    let root = a.enter(|| {
        v8::V8::set_flags_from_string(flags(jit));
        let platform = v8::new_single_threaded_default_platform(false).make_shared();
        v8::V8::initialize_platform(platform.clone());
        pages::install();
        v8::V8::initialize();
        let mut isolate = v8::Isolate::new(Default::default());
        let (context, probe) = {
            v8::scope!(let scope, &mut isolate);
            let ctx = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, ctx);
            let src = v8::String::new(scope, &format!("{SCRIPT}\ngrow({heap_mb});")).unwrap();
            v8::Script::compile(scope, src, None).unwrap().run(scope).unwrap();
            let key = v8::String::new(scope, "probe").unwrap();
            let f = ctx.global(scope).get(scope, key.into()).unwrap();
            let f = v8::Local::<v8::Function>::try_from(f).unwrap();
            (v8::Global::new(scope, ctx), v8::Global::new(scope, f))
        };
        let mut root = Box::new(Root { _platform: platform, isolate, context, probe });
        let t = Instant::now();
        let out = call_probe(&mut root.isolate, &root.context, &root.probe);
        println!("parent probe: {out}  ({:.1} ms)", ms(t));
        if jit {
            for _ in 0..20 {
                call_probe(&mut root.isolate, &root.context, &root.probe);
            }
            let t = Instant::now();
            let out = call_probe(&mut root.isolate, &root.context, &root.probe);
            println!("parent probe after warmup: {out}  ({:.1} ms)", ms(t));
            println!("parent {}", bench::eval(&mut root.isolate, &root.context, OPT_STATUS));
        }
        if args.iter().any(|a| a == "--gc") {
            let t = Instant::now();
            root.isolate.low_memory_notification();
            println!("full GC before hibernate {:.1} ms", ms(t));
        }
        let hs = root.isolate.get_heap_statistics();
        println!("heap: used {} KB, total {} KB", hs.used_heap_size() / 1024, hs.total_heap_size() / 1024);
        unsafe { root.isolate.exit() };
        Box::into_raw(root)
    });
    a.set_root(root as usize);
    println!("setup {:.1} ms, threads {}", ms(t0), os_threads());
    print_counters("parent");
    let audit = a.audit();
    println!("audit: outside pointers {:?}, noise {}", audit.counts, audit.noise);
    for (k, v) in audit.targets.iter().take(10) {
        println!("  {v:5}  {k}");
    }
    let t = Instant::now();
    let rep = world::save(a.slot()).unwrap();
    println!("world saved in {:.1} ms: {rep:?}", ms(t));
    println!("arena top {} MB", a.used() >> 20);
    // From here on the parent must not touch V8: its statics point into the slot.
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("v8-arena.snap");
    let t = Instant::now();
    let h = a.hibernate(&path).unwrap();
    println!("hibernate {:.1} ms, snapshot file {} KB ({})", ms(t), std::fs::metadata(&path).unwrap().len() / 1024, path.display());
    if args.iter().any(|a| a == "--same") {
        // Control: revive in this process, where the V8 world is still in place.
        let t = Instant::now();
        let a = h.revive(&path).unwrap();
        println!("same-process revive {:.3} ms", ms(t));
        let root = unsafe { &mut *(a.root() as *mut Root) };
        a.enter(|| {
            unsafe { root.isolate.enter() };
            println!("same-process probe: {}", call_probe(&mut root.isolate, &root.context, &root.probe));
            root.isolate.low_memory_notification();
            println!("same-process probe after full GC: {}", call_probe(&mut root.isolate, &root.context, &root.probe));
        });
        std::mem::forget(a);
        return;
    }
    std::mem::forget(h);
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["child", path.to_str().unwrap(), if jit { "jit" } else { "jitless" }])
        .output()
        .unwrap();
    println!("---- child (exit {:?}) ----", out.status.code());
    print!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if !args.iter().any(|a| a == "--keep") {
        let _ = std::fs::remove_file(&path);
    }
}

fn print_counters(tag: &str) {
    use std::sync::atomic::Ordering::Relaxed;
    println!(
        "{tag}: page allocator net carved {} KB ({} reservations), pinned {} MB, VirtualAddressSpace carved {} KB, C mallocs in arena {}, outside {}",
        pages::CARVED_BYTES.load(Relaxed) / 1024,
        pages::CARVED_COUNT.load(Relaxed),
        pages::PINNED_BYTES.load(Relaxed) >> 20,
        hooks::VAS_CARVED.load(Relaxed) / 1024,
        hooks::MALLOC_IN.load(Relaxed),
        hooks::MALLOC_OUT.load(Relaxed),
    );
}

/// Print the faulting address and a symbolised stack on a crash (no debugger needed).
fn install_crash_reporter() {
    #[repr(C)]
    struct ExceptionRecord { code: u32, flags: u32, rec: usize, addr: usize, n: u32, info: [usize; 15] }
    #[repr(C)]
    struct Pointers { rec: *const ExceptionRecord, ctx: *const c_void }
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetUnhandledExceptionFilter(f: unsafe extern "system" fn(*const Pointers) -> i32) -> usize;
    }
    unsafe extern "system" fn filter(p: *const Pointers) -> i32 {
        arena::outside(|| {
            let r = unsafe { &*(*p).rec };
            eprintln!("CRASH code {:#x} at {:#x}, info {:#x} {:#x}", r.code, r.addr, r.info[0], r.info[1]);
            eprintln!("{}", std::backtrace::Backtrace::force_capture());
        });
        1
    }
    unsafe { SetUnhandledExceptionFilter(filter) };
}

fn child(path: &str, jit: bool) {
    hooks::install();
    install_crash_reporter();
    let path = std::path::Path::new(path);
    let t = Instant::now();
    let a = arena::Hibernated::open(path).unwrap().revive(path).unwrap();
    let revive = ms(t);
    pages::bind(a.slot());
    let t = Instant::now();
    let rep = world::adopt(a.slot()).unwrap();
    let adopt = ms(t);
    println!(
        "revive {revive:.3} ms, adopt V8 world {adopt:.3} ms: {} ranges, {} bytes, {} relocated, {} kept, {} ambiguous, pinned {} KB",
        rep.ranges, rep.bytes, rep.relocated, rep.kept, rep.ambiguous, rep.pinned_committed / 1024
    );
    for l in world::describe(&rep.ambiguous_at) {
        println!("  ambiguous (parent value taken): {l}");
    }
    let root = unsafe { &mut *(a.root() as *mut Root) };
    a.enter(|| {
        unsafe { root.isolate.enter() };
        if jit {
            println!("child before any call: {}", bench::eval(&mut root.isolate, &root.context, OPT_STATUS));
        }
        let t = Instant::now();
        let out = call_probe(&mut root.isolate, &root.context, &root.probe);
        println!("child probe: {out}  ({:.1} ms)", ms(t));
        let t = Instant::now();
        root.isolate.low_memory_notification();
        println!("child full GC {:.1} ms", ms(t));
        let out = call_probe(&mut root.isolate, &root.context, &root.probe);
        println!("child probe after full GC: {out}");
    });
    print_counters("child");
    println!("threads {}", os_threads());
    println!("CHILD OK");
    std::mem::forget(a); // process exit; unmapping would run V8 page hooks on a gone header
}

fn os_threads() -> usize {
    #[repr(C)]
    struct ThreadEntry32 { size: u32, usage: u32, tid: u32, owner: u32, base_pri: i32, delta_pri: i32, flags: u32 }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut std::ffi::c_void;
        fn Thread32First(h: *mut std::ffi::c_void, e: *mut ThreadEntry32) -> i32;
        fn Thread32Next(h: *mut std::ffi::c_void, e: *mut ThreadEntry32) -> i32;
        fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
    }
    let me = std::process::id();
    let mut n = 0;
    unsafe {
        let h = CreateToolhelp32Snapshot(0x4, 0);
        let mut e: ThreadEntry32 = std::mem::zeroed();
        e.size = std::mem::size_of::<ThreadEntry32>() as u32;
        let mut ok = Thread32First(h, &mut e);
        while ok != 0 {
            if e.owner == me {
                n += 1;
            }
            ok = Thread32Next(h, &mut e);
        }
        CloseHandle(h);
    }
    n
}

fn threads() {
    for single in [false, true] {
        let before = os_threads();
        // Separate processes: V8 can only be initialised once per process.
        if std::env::args().nth(2).as_deref() == Some(if single { "single" } else { "default" }) {
            if single {
                v8::V8::set_flags_from_string("--single-threaded");
            }
            let p = if single { v8::new_single_threaded_default_platform(false) } else { v8::new_default_platform(0, false) }.make_shared();
            v8::V8::initialize_platform(p);
            v8::V8::initialize();
            let mut iso = v8::Isolate::new(Default::default());
            {
                v8::scope!(let scope, &mut iso);
                let ctx = v8::Context::new(scope, Default::default());
                let scope = &mut v8::ContextScope::new(scope, ctx);
                let src = v8::String::new(scope, "let a=[];for(let i=0;i<3e5;i++)a.push({i});function f(x){return x*2} for(let i=0;i<1e5;i++)f(i); a.length").unwrap();
                v8::Script::compile(scope, src, None).unwrap().run(scope).unwrap();
            }
            iso.low_memory_notification();
            println!("{}: threads before V8 {before}, after isolate+GC+JIT {}", if single { "single-threaded" } else { "default platform" }, os_threads());
            return;
        }
    }
    for m in ["default", "single"] {
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["threads", m]).output().unwrap();
        print!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
}

fn snapshot(mb: usize) {
    v8::V8::set_flags_from_string("--single-threaded");
    v8::V8::initialize_platform(v8::new_single_threaded_default_platform(false).make_shared());
    v8::V8::initialize();
    // Build a realistic heap: many small objects, strings, arrays, closures, a Map.
    let src = format!(
        r#"
        globalThis.store = [];
        globalThis.index = new Map();
        let bytes = 0, i = 0;
        while (bytes < {mb} * 1024 * 1024) {{
          const o = {{ id: i, name: 'item-' + i, tags: ['a' + (i % 13), 'b' + (i % 7)], nested: {{ x: i * 1.5, y: [i, i + 1, i + 2] }} }};
          store.push(o); index.set(o.name, o);
          if (i % 100 === 0) store.push((n => () => n + i)(i));
          bytes += 260; i++;
        }}
        globalThis.probe = () => index.get('item-77').nested.y[2] + ',' + store.length;
        "#
    );
    let t = Instant::now();
    let mut creator = v8::Isolate::snapshot_creator(None, None);
    let used;
    {
        v8::scope!(let scope, &mut creator);
        let ctx = v8::Context::new(scope, Default::default());
        let scope = &mut v8::ContextScope::new(scope, ctx);
        let s = v8::String::new(scope, &src).unwrap();
        v8::Script::compile(scope, s, None).unwrap().run(scope).unwrap();
        scope.set_default_context(ctx);
        used = scope.get_heap_statistics().used_heap_size();
    }
    let build = t.elapsed();
    let t = Instant::now();
    let blob = creator.create_blob(v8::FunctionCodeHandling::Keep).unwrap();
    let ser = t.elapsed();
    println!("snapshot: heap used {} MB, build {:.0} ms, serialize {:.1} ms, blob {} MB", used >> 20, build.as_secs_f64() * 1e3, ser.as_secs_f64() * 1e3, blob.len() >> 20);
    let bytes: &'static [u8] = Vec::leak(blob.to_vec());
    for round in 0..3 {
        let t = Instant::now();
        let mut iso = v8::Isolate::new(v8::CreateParams::default().snapshot_blob(bytes.into()));
        let out = {
            v8::scope!(let scope, &mut iso);
            let ctx = v8::Context::new(scope, Default::default());
            let created = t.elapsed();
            let scope = &mut v8::ContextScope::new(scope, ctx);
            let s = v8::String::new(scope, "probe()").unwrap();
            let r = v8::Script::compile(scope, s, None).unwrap().run(scope).unwrap();
            format!("{} (isolate+context {:.1} ms)", r.to_rust_string_lossy(scope), created.as_secs_f64() * 1e3)
        };
        println!("deserialize round {round}: {:.1} ms total, probe {out}", t.elapsed().as_secs_f64() * 1e3);
    }
}

/// Cross-process revive test of the whole mechanism (pages, hooks, world adoption), jitless
/// and JIT: the child must see the parent's state, keep JIT code, and survive a full GC.
fn selftest() {
    let tmp = std::env::temp_dir().join(format!("v8-arena-test-{}", std::process::id()));
    for (flag, want_child, want_after_gc) in [
        (None, "16,5929,1000,hi parent,2,999912,4000", "17,5929,1000,hi parent,3,999912,4000"),
        (Some("--jit"), "37,5929,1000,hi parent,23,999912,4000", "38,5929,1000,hi parent,24,999912,4000"),
    ] {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["run", "--heap", "1", "--dir", tmp.to_str().unwrap()]);
        if let Some(f) = flag {
            cmd.arg(f);
        }
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        let ok = text.contains("CHILD OK")
            && text.contains(&format!("child probe: {want_child} "))
            && text.contains(&format!("child probe after full GC: {want_after_gc}"))
            && (flag.is_none() || text.contains("child before any call: hot status 101001"));
        println!("{} {}", if ok { "PASS" } else { "FAIL" }, flag.unwrap_or("--jitless"));
        if !ok {
            println!("{text}");
            std::process::exit(1);
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("base") => {
            let local = 0u8;
            println!("main at {:p}, stack local at {:p}", main as *const (), &local);
        }
        Some("threads") => threads(),
        Some("bench") => bench::run(&args[2], &args[3], args.iter().any(|a| a == "--jitless")),
        Some("run") => run(&args),
        Some("child") => child(&args[2], args[3] == "jit"),
        Some("test") => selftest(),
        Some("snapshot") => snapshot(args.get(2).and_then(|s| s.parse().ok()).unwrap_or(30)),
        _ => eprintln!("usage: v8-arena run [--jit] [--dir D] [--heap MB] [--same] [--keep] | bench <js-dir> <workload> [--jitless] | threads | snapshot <MB> | base"),
    }
}
