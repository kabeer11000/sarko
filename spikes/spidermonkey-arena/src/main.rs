//! S3.2b spike: can SpiderMonkey (mozjs, prebuilt) live in a sarko arena and survive a
//! revive in another process?
//! Modes:
//!   sm-arena run [--jit] [--same]   parent: JS_Init + runtime + script inside an arena,
//!                                   hibernate, spawn a child (--same: revive in-process)
//!   sm-arena child <snap> <jit|jitless>
//!   sm-arena bench <dir> <workload> [--jitless]   S3.2c benchmark (src/bench.rs)
//!   sm-arena tabs                   S3.2c multi-runtime prototype (feature `patched`, untested)
//!   run also takes --heap N, --dir D, --keep (snapshot size / location experiments)
//! Child-side fixes can be switched off to show what each one is for:
//!   SMA_NO_STATICS (keep the child's own JS_Init statics), SMA_NO_TLS (no TlsContext etc.),
//!   SMA_NO_EXEC (do not restore JIT code pages); SMA_CHILD_CALLBACK gives the child's own
//!   JS_Init state a helper-thread callback (use with SMA_NO_STATICS); SMA_ADOPT_EXEC adopts
//!   only the JIT pool bookkeeping (execMemory).

#[path = "../../../src/arena.rs"]
mod arena;
mod bench;
mod hooks;
mod statics;
#[cfg(feature = "patched")]
mod tabs;

use mozjs::jsapi::{Heap, JSObject, JSTracer, OnNewGlobalHookOption};
use mozjs::jsval::UndefinedValue;
use mozjs::rooted;
use mozjs::rust::{evaluate_script, CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

#[global_allocator]
static GLOBAL: hooks::LockedRouter = hooks::LockedRouter;

const SCRIPT: &str = r#"
var counter = 0;
var tier = 'n/a';
const m = new Map();
for (let i = 0; i < 1000; i++) m.set('k' + i, { i, sq: i * i });
function makeAdder(x) { return y => x + y + counter++; }
const add5 = makeAdder(5);
class P { constructor(n) { this.n = n } greet() { return 'hi ' + this.n } }
globalThis.p = new P('parent');
function hot(n) {
  let s = 0;
  for (let i = 0; i < n; i++) s = (s + i * i) % 1000003;
  if (typeof inIon === 'function') tier = 'ion=' + inIon() + ' jit=' + inJit();
  return s;
}
globalThis.ballast = [];
function grow(mb) { for (let i = 0; i < mb * 4000; i++) ballast.push({ i, s: 'b' + i, a: [i, i + 1] }); }
globalThis.ping = function () { return m.size + ballast.length; };
globalThis.probe = function () {
  return [add5(10), m.get('k77').sq, m.size, p.greet(), counter, hot(2000000), tier].join(',');
};
"#;

/// Everything the child needs, allocated inside the arena; its address is the arena root.
struct Root {
    _engine: JSEngine,
    rt: Runtime,
    global: Box<Heap<*mut JSObject>>,
}

unsafe extern "C" {
    #[link_name = "?SetHelperThreadTaskCallback@JS@@YAXP6AXPEAVHelperThreadTask@1@@Z_K2@Z"]
    fn set_helper_thread_task_callback(cb: unsafe extern "C" fn(*mut c_void), threads: usize, stack: usize);
    #[link_name = "?RunHelperThreadTask@JS@@YAXPEAVHelperThreadTask@1@@Z"]
    fn run_helper_thread_task(task: *mut c_void);
    #[link_name = "?DefineTestingFunctions@js@@YA_NPEAUJSContext@@V?$Handle@PEAVJSObject@@@JS@@_N2@Z"]
    fn define_testing_functions(cx: *mut mozjs::jsapi::JSContext, obj: mozjs::jsapi::JS::Handle<*mut JSObject>, fuzzing_safe: bool, disable_oom: bool) -> bool;
}

// ---------------------------------------------------------------------------------------
// Helper threads: SpiderMonkey hands every background task (off-thread Ion compiles, GC
// sweeping/decommit, ...) to the embedder. One worker, allocating in the tab's arena.

static QUEUE: Mutex<VecDeque<usize>> = Mutex::new(VecDeque::new());
static WAKE: Condvar = Condvar::new();
static INFLIGHT: AtomicUsize = AtomicUsize::new(0);
static TASKS_RUN: AtomicUsize = AtomicUsize::new(0);
static WORKER_SLOT: AtomicUsize = AtomicUsize::new(hooks::NONE);
/// Tasks whose object lives in the worker's slot vs elsewhere: can a multi-tab embedder
/// route a task to its tab's arena by the task's address alone (no SpiderMonkey patch)?
static ROUTE_BY_ADDRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TASKS_IN_SLOT: AtomicUsize = AtomicUsize::new(0);
static TASKS_ELSEWHERE: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn dispatch(task: *mut c_void) {
    INFLIGHT.fetch_add(1, SeqCst);
    let here = arena::slot_of(task as usize).is_some() && arena::slot_of(task as usize) == Some(WORKER_SLOT.load(SeqCst));
    if here { &TASKS_IN_SLOT } else { &TASKS_ELSEWHERE }.fetch_add(1, SeqCst);
    arena::outside(|| QUEUE.lock().unwrap().push_back(task as usize));
    WAKE.notify_one();
}

fn start_worker() {
    arena::outside(|| {
        std::thread::spawn(|| {
            loop {
                let task = {
                    let mut q = QUEUE.lock().unwrap();
                    loop {
                        if let Some(t) = q.pop_front() {
                            break t;
                        }
                        q = WAKE.wait(q).unwrap();
                    }
                };
                // Multi-tab: a task object lives in its runtime's arena, so its address names
                // the tab (checked by the TASKS_IN_SLOT counters).
                let slot = if ROUTE_BY_ADDRESS.load(SeqCst) { arena::slot_of(task).unwrap_or(hooks::NONE) } else { WORKER_SLOT.load(SeqCst) };
                #[cfg(feature = "patched")]
                let _tab = tabs::TaskScope::enter(slot);
                arena::with_slot(slot, || unsafe { run_helper_thread_task(task as *mut c_void) });
                TASKS_RUN.fetch_add(1, SeqCst);
                INFLIGHT.fetch_sub(1, SeqCst);
            }
        });
    });
}

fn drain() {
    while INFLIGHT.load(SeqCst) != 0 {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

// ---------------------------------------------------------------------------------------

unsafe extern "C" fn trace_root(trc: *mut JSTracer, data: *mut c_void) {
    use mozjs::gc::Traceable;
    unsafe { (*(data as *const Heap<*mut JSObject>)).trace(trc) };
}

fn eval(root: &mut Root, code: &str) -> String {
    let rt = &mut root.rt;
    rooted!(&in(rt.cx()) let global = root.global.get());
    rooted!(&in(rt.cx()) let mut rval = UndefinedValue());
    let opts = CompileOptionsWrapper::new(rt.cx_no_gc(), c"probe.js".to_owned(), 1);
    if evaluate_script(rt.cx(), global.handle(), code, rval.handle_mut(), opts).is_err() {
        return "<threw>".into();
    }
    let v = rval.get();
    if v.is_string() {
        unsafe { mozjs::conversions::jsstr_to_string(rt.cx_no_gc(), std::ptr::NonNull::new(v.to_string()).unwrap()) }
    } else if v.is_number() {
        v.to_number().to_string()
    } else {
        "<non-string>".into()
    }
}

fn timed_probe(root: &mut Root, tag: &str) {
    let t = Instant::now();
    let out = eval(root, "probe()");
    println!("{tag}: {out}  ({:.1} ms)", t.elapsed().as_secs_f64() * 1e3);
}

fn gc(root: &mut Root) {
    unsafe { mozjs::jsapi::JS_GC(root.rt.cx().raw_cx(), mozjs::jsapi::GCReason::API) };
    drain();
}

/// Build the tab: runtime, global (rooted through an extra-roots tracer), script.
fn build(engine: JSEngine) -> Box<Root> {
    let rt = Runtime::new(engine.handle());
    let mut root = Box::new(Root { _engine: engine, rt, global: Box::new(Heap::default()) });
    let cx = unsafe { root.rt.cx().raw_cx() };
    let options = RealmOptions::default();
    let g = unsafe { mozjs::jsapi::JS_NewGlobalObject(cx, &SIMPLE_GLOBAL_CLASS, std::ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*options) };
    root.global.set(g);
    let heap = &*root.global as *const Heap<*mut JSObject> as *mut c_void;
    unsafe { mozjs::jsapi::JS_AddExtraGCRootsTracer(cx, Some(trace_root), heap) };
    unsafe {
        let realm = mozjs::jsapi::JS::EnterRealm(cx, g);
        define_testing_functions(cx, root.global.handle(), true, true);
        mozjs::jsapi::JS::LeaveRealm(cx, realm);
    }
    let r = eval(&mut root, SCRIPT);
    assert_ne!(r, "<threw>", "setup script threw");
    root
}

// ---------------------------------------------------------------------------------------
// Memory reporting

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualQuery(addr: usize, info: *mut [usize; 6], len: usize) -> usize;
    fn VirtualAlloc(addr: usize, size: usize, kind: u32, protect: u32) -> usize;
    fn VirtualProtect(addr: usize, size: usize, protect: u32, old: *mut u32) -> i32;
}

/// Committed, accessible regions in [base, base+size): (addr, len, protect).
fn regions(base: usize, size: usize) -> Vec<(usize, usize, u32)> {
    let mut out = Vec::new();
    let mut at = base;
    while at < base + size {
        let mut mi = [0usize; 6];
        if unsafe { VirtualQuery(at, &mut mi, 48) } == 0 {
            break;
        }
        let (state, protect) = (mi[4] as u32, (mi[4] >> 32) as u32);
        let end = (mi[0] + mi[3]).min(base + size);
        if state == 0x1000 && protect & 0x101 == 0 {
            out.push((at, end - at, protect));
        }
        at = end;
    }
    out
}

fn exec_committed() -> usize {
    regions(hooks::EXEC_PIN, hooks::EXEC_SIZE).iter().map(|r| r.1).sum()
}

/// Save the JIT pool's committed pages (code) to a sidecar file.
fn save_exec(path: &std::path::Path) -> usize {
    let mut buf: Vec<u8> = Vec::new();
    for (a, len, p) in regions(hooks::EXEC_PIN, hooks::EXEC_SIZE) {
        buf.extend((a as u64).to_le_bytes());
        buf.extend((len as u64).to_le_bytes());
        buf.extend((p as u64).to_le_bytes());
        buf.extend_from_slice(unsafe { std::slice::from_raw_parts(a as *const u8, len) });
    }
    std::fs::write(path, &buf).unwrap();
    buf.len()
}

/// Restore JIT pages into the child's pinned pool. The first page (unwind record, already
/// registered with RtlAddGrowableFunctionTable by the child's own JS_Init) is kept.
fn load_exec(buf: &[u8]) -> usize {
    let w = |i: usize| u64::from_le_bytes(buf[i..i + 8].try_into().unwrap()) as usize;
    let (mut i, mut n) = (0, 0);
    while i < buf.len() {
        let (mut a, mut len, p) = (w(i), w(i + 8), w(i + 16) as u32);
        i += 24;
        let mut src = i;
        i += len;
        if a == hooks::EXEC_PIN {
            if len <= 4096 {
                continue;
            }
            (a, len, src) = (a + 4096, len - 4096, src + 4096);
        }
        unsafe {
            VirtualAlloc(a, len, 0x1000, 0x04);
            std::ptr::copy_nonoverlapping(buf[src..].as_ptr(), a as *mut u8, len);
            let mut old = 0;
            VirtualProtect(a, len, p, &mut old);
        }
        n += len;
    }
    n
}

fn os_threads() -> usize {
    #[repr(C)]
    struct ThreadEntry32 { size: u32, usage: u32, tid: u32, owner: u32, base_pri: i32, delta_pri: i32, flags: u32 }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Thread32First(h: *mut c_void, e: *mut ThreadEntry32) -> i32;
        fn Thread32Next(h: *mut c_void, e: *mut ThreadEntry32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    let me = std::process::id();
    let mut n = 0;
    unsafe {
        let h = CreateToolhelp32Snapshot(0x4, 0);
        let mut e: ThreadEntry32 = std::mem::zeroed();
        e.size = std::mem::size_of::<ThreadEntry32>() as u32;
        let mut ok = Thread32First(h, &mut e);
        while ok != 0 {
            n += (e.owner == me) as usize;
            ok = Thread32Next(h, &mut e);
        }
        CloseHandle(h);
    }
    n
}

fn print_counters(tag: &str) {
    println!(
        "{tag}: GC pages carved into arena {} KB in {} reservations, page reservations outside {} ({} KB), exec pool pinned {}x, committed JIT pages {} KB, C mallocs in arena {}, outside {}, helper tasks run {} (task object in the tab's slot {}, elsewhere {})",
        hooks::PAGES_CARVED.load(SeqCst) / 1024,
        hooks::CARVED_N.load(SeqCst),
        hooks::PAGES_OUTSIDE.load(SeqCst),
        hooks::BYTES_OUTSIDE.load(SeqCst) / 1024,
        hooks::EXEC_PINNED.load(SeqCst),
        exec_committed() / 1024,
        hooks::MALLOC_IN.load(SeqCst),
        hooks::MALLOC_OUT.load(SeqCst),
        TASKS_RUN.load(SeqCst),
        TASKS_IN_SLOT.load(SeqCst),
        TASKS_ELSEWHERE.load(SeqCst),
    );
}

fn print_audit(a: &arena::Arena) {
    let r = a.audit();
    println!("audit: counts {:?}, noise {}", r.counts, r.noise);
    let mut t: Vec<_> = r.targets.iter().collect();
    t.sort_by(|x, y| y.1.cmp(x.1));
    for (k, v) in t.iter().take(12) {
        println!("  {v:6}  {k}");
    }
}

/// Print the faulting address and a symbolised stack on a crash (no debugger needed).
fn install_crash_reporter() {
    #[repr(C)]
    struct ExceptionRecord { code: u32, flags: u32, rec: usize, addr: usize, n: u32, info: [usize; 15] }
    #[repr(C)]
    struct Pointers { rec: *const ExceptionRecord, ctx: *const c_void }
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

fn snap_path(name: &str) -> std::path::PathBuf {
    std::env::current_exe().unwrap().with_file_name(name)
}

// ---------------------------------------------------------------------------------------

fn arg_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn gc_bytes(root: &mut Root) -> usize {
    unsafe { mozjs::jsapi::JS_GetGCParameter(root.rt.cx().raw_cx(), mozjs::jsapi::JSGCParamKey::JSGC_BYTES) as usize }
}

fn run(jit: bool) {
    let args: Vec<String> = std::env::args().collect();
    let heap_mb: usize = arg_value(&args, "--heap").and_then(|s| s.parse().ok()).unwrap_or(0);
    let keep = args.iter().any(|a| a == "--keep");
    let hooked = hooks::install();
    install_crash_reporter();
    println!("hooked imports: {hooked:?}");
    let threads0 = os_threads();
    start_worker();
    let a = arena::Arena::create().unwrap();
    hooks::CAPTURE.store(a.slot(), SeqCst);
    WORKER_SLOT.store(a.slot(), SeqCst);
    if !jit {
        unsafe { mozjs::jsapi::JS::DisableJitBackend() };
    }
    let t0 = Instant::now();
    // SMA_INIT_OUTSIDE: the multi-tab layout. JS_Init and a second, unrelated runtime on
    // another thread live outside any arena; only this tab's runtime is in the slot.
    let outside_init = std::env::var_os("SMA_INIT_OUTSIDE").is_some();
    let early = outside_init.then(|| {
        hooks::CAPTURE.store(hooks::NONE, SeqCst);
        let e = JSEngine::init().expect("JS_Init");
        unsafe { set_helper_thread_task_callback(dispatch, 1, 8 << 20) };
        let h = e.handle();
        std::thread::spawn(move || {
            let mut other = Runtime::new(h);
            let cx = unsafe { other.cx().raw_cx() };
            let g = unsafe { mozjs::jsapi::JS_NewGlobalObject(cx, &SIMPLE_GLOBAL_CLASS, std::ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*RealmOptions::default()) };
            rooted!(in(cx) let g = g);
            rooted!(in(cx) let mut rval = UndefinedValue());
            let opts = CompileOptionsWrapper::new(other.cx_no_gc(), c"other.js".to_owned(), 1);
            evaluate_script(other.cx(), g.handle(), "var o = []; for (let i = 0; i < 1e5; i++) o.push({i}); o.length", rval.handle_mut(), opts).unwrap();
            println!("other runtime (thread 2, outside arenas): {}", rval.get().to_number());
            std::mem::forget(other);
        })
        .join()
        .unwrap();
        hooks::CAPTURE.store(a.slot(), SeqCst);
        e
    });
    let root = a.enter(|| {
        // Default: JS_Init inside the arena, so its process singletons live in the slot too.
        let engine = early.unwrap_or_else(|| JSEngine::init().expect("JS_Init"));
        if !outside_init {
            unsafe { set_helper_thread_task_callback(dispatch, 1, 8 << 20) };
        }
        let mut root = build(engine);
        println!("setup (JS_Init + runtime + global + script) {:.1} ms", t0.elapsed().as_secs_f64() * 1e3);
        if heap_mb > 0 {
            let t = Instant::now();
            eval(&mut root, &format!("grow({heap_mb}); 0"));
            println!("grow({heap_mb}) {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
        }
        timed_probe(&mut root, "parent probe");
        if jit {
            for _ in 0..20 {
                eval(&mut root, "probe()");
            }
            timed_probe(&mut root, "parent probe after warmup");
        }
        gc(&mut root);
        timed_probe(&mut root, "parent probe after GC");
        if jit {
            // A GC discards Ion code; warm up again so the snapshot holds live Ion code.
            for _ in 0..25 {
                eval(&mut root, "probe()");
            }
            timed_probe(&mut root, "parent probe before hibernate");
        }
        Box::into_raw(root)
    });
    drain();
    println!("GC heap (JSGC_BYTES) {} KB", gc_bytes(unsafe { &mut *root }) / 1024);
    a.set_root(root as usize);
    println!("threads: {threads0} before SpiderMonkey, {} now (1 is our helper worker)", os_threads());
    print_counters("parent");
    print_audit(&a);
    println!("arena used (bump top) {} KB", a.used() / 1024);

    let path = match arg_value(&args, "--dir") {
        Some(d) => {
            std::fs::create_dir_all(d).unwrap();
            std::path::Path::new(d).join("sm-arena.snap")
        }
        None => snap_path("sm-arena.snap"),
    };
    let layout = statics::layout(&statics::map_path());
    let st = statics::capture(&layout);
    println!(
        "SpiderMonkey statics: {} symbols in map, {} data ranges {} bytes, {} TLS ranges; {} words point into the arena",
        layout.sm_symbols,
        layout.data.len(),
        layout.data.iter().map(|r| r.len).sum::<usize>(),
        layout.tls.len(),
        statics::pointers_into(&st, a.slot()),
    );
    std::fs::write(path.with_extension("statics"), &st).unwrap();
    // Process singletons a tab may reference (first word of each static).
    for name in [
        "?singleton_@SharedImmutableStringsCache@js@@0V12@A",
        "?gHelperThreadState@js@@3PEAVGlobalHelperThreadState@1@EA",
        "?instance@DateTimeInfo@js@@0PEAV?$ExclusiveData@VDateTimeInfo@js@@@2@EA",
    ] {
        if let Some(r) = statics::symbol(&statics::map_path(), name) {
            println!("  static {} = {:#x}", &name[1..name.find('@').unwrap()], unsafe { *(r.addr as *const usize) });
        }
    }
    let audit = a.audit();
    for (off, v, _) in audit.samples.iter().filter(|s| s.2 == "heap") {
        println!("  arena+{off:#x} -> heap {v:#x}");
    }
    if jit {
        println!("JIT pool: saved {} KB of committed pages", save_exec(&path.with_extension("exec")) / 1024);
    }
    hooks::CAPTURE.store(hooks::NONE, SeqCst);
    let t = Instant::now();
    let h = a.hibernate(&path).unwrap();
    println!(
        "hibernate {:.1} ms, snapshot file {} KB (v3: stored chunks only) at {}",
        t.elapsed().as_secs_f64() * 1e3,
        std::fs::metadata(&path).unwrap().len() / 1024,
        path.display()
    );
    if std::env::args().any(|a| a == "--same") {
        let t = Instant::now();
        let a = h.revive(&path).unwrap();
        println!("same-process revive {:.3} ms", t.elapsed().as_secs_f64() * 1e3);
        hooks::CAPTURE.store(a.slot(), SeqCst);
        let root = unsafe { &mut *(a.root() as *mut Root) };
        a.enter(|| {
            timed_probe(root, "same-process probe");
            gc(root);
            timed_probe(root, "same-process probe after full GC");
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
    if !keep {
        for ext in ["snap", "statics", "exec"] {
            let _ = std::fs::remove_file(path.with_extension(ext));
        }
    }
    // The parent's SpiderMonkey statics point into the unmapped slot: skip atexit destructors.
    exit_now();
}

fn child(path: &str, jit: bool) {
    hooks::install();
    install_crash_reporter();
    let flag = |k: &str| std::env::var_os(k).is_some();
    let path = std::path::Path::new(path);
    start_worker();
    // ponytail: the map is parsed at runtime (excluded from timings); production would
    // generate the static address list at build time.
    let layout = statics::layout(&statics::map_path());
    let st = std::fs::read(path.with_extension("statics")).unwrap();
    let exec_file = if jit && !flag("SMA_NO_EXEC") { std::fs::read(path.with_extension("exec")).ok() } else { None };
    let t_total = Instant::now();
    let t = Instant::now();
    let a = arena::Hibernated::open(path).unwrap().revive(path).unwrap();
    let revive_ms = t.elapsed().as_secs_f64() * 1e3;
    hooks::CAPTURE.store(a.slot(), SeqCst);
    WORKER_SLOT.store(a.slot(), SeqCst);
    // Fresh process-wide init (outside the arena), then adopt the parent's SpiderMonkey world.
    let t = Instant::now();
    if !jit {
        unsafe { mozjs::jsapi::JS::DisableJitBackend() };
    }
    hooks::CAPTURE.store(hooks::NONE, SeqCst);
    assert!(unsafe { mozjs::jsapi::glue::JS_Init() }, "child JS_Init");
    if flag("SMA_CHILD_CALLBACK") {
        // The child's own helper-thread state, for runs that keep its statics (SMA_NO_STATICS).
        unsafe { set_helper_thread_task_callback(dispatch, 1, 8 << 20) };
        // Helper-thread state initialises lazily in JS_NewContext: create an unrelated
        // runtime on another thread (a second "tab" of this process, outside any arena).
        std::thread::spawn(|| arena::outside(|| unsafe {
            let cx = mozjs::jsapi::JS_NewContext(32 << 20, std::ptr::null_mut());
            assert!(!cx.is_null());
        }))
        .join()
        .unwrap();
    }
    hooks::CAPTURE.store(a.slot(), SeqCst);
    let init_ms = t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    let exec = exec_file.as_deref().map_or(0, load_exec);
    let adopted = statics::restore(&layout, &st, !flag("SMA_NO_STATICS"), !flag("SMA_NO_TLS"));
    if flag("SMA_ADOPT_EXEC") {
        // Only the JIT pool bookkeeping (page bitmap) of the parent, nothing else.
        let r = statics::symbol(&statics::map_path(), "execMemory").expect("execMemory in map");
        println!("child: adopted execMemory only: {} bytes", statics::restore_range(&st, r));
    }
    println!(
        "child: revive {revive_ms:.3} ms, own JS_Init {init_ms:.1} ms, adopt {adopted} bytes of statics/TLS + {} KB JIT pages in {:.1} ms",
        exec / 1024,
        t.elapsed().as_secs_f64() * 1e3
    );
    let root = unsafe { &mut *(a.root() as *mut Root) };
    let exec_before = exec_committed();
    a.enter(|| {
        let r = eval(root, "ping()");
        println!("child: revive-to-first-call {:.3} ms (revive + JS_Init + adopt + ping() = {r})", t_total.elapsed().as_secs_f64() * 1e3);
        timed_probe(root, "child probe");
        println!("child: JIT pages committed before/after first probe: {} / {} KB", exec_before / 1024, exec_committed() / 1024);
        timed_probe(root, "child probe again");
        gc(root);
        timed_probe(root, "child probe after full GC");
        for _ in 0..5 {
            eval(root, "for (let i = 0; i < 20000; i++) m.set('x' + i, {i}); m.size");
            gc(root);
        }
        timed_probe(root, "child probe after 5 alloc+GC rounds");
    });
    print_counters("child");
    println!("child threads {}", os_threads());
    println!("CHILD OK");
    std::mem::forget(a);
    exit_now();
}

/// Leave without CRT atexit destructors (ExitProcess still runs them via ucrtbase detach): SpiderMonkey's static destructors would run on
/// the adopted (parent's) state, e.g. wasm's typeIdSet, and crash at exit.
fn exit_now() -> ! {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn TerminateProcess(p: isize, code: u32) -> i32;
    }
    unsafe { TerminateProcess(-1, 0) };
    unreachable!()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("run") => run(args.iter().any(|a| a == "--jit")),
        Some("child") => child(&args[2], args[3] == "jit"),
        #[cfg(feature = "patched")]
        Some("tabs") => tabs::run(),
        #[cfg(feature = "patched")]
        Some("tabs-child") => tabs::child(&args[2]),
        Some("bench") => bench::run(&args[2], &args[3], args.iter().any(|a| a == "--jitless")),
        _ => eprintln!("usage: sm-arena run [--jit] [--same] | child <snap> <jit|jitless>"),
    }
}
