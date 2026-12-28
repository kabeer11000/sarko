//! One SpiderMonkey "world" per tab. SpiderMonkey keeps process-wide state (JS_Init state,
//! the JIT pool bookkeeping, helper-thread state, the source-text cache, thread-locals); the
//! prebuilt library cannot give each runtime its own. So every tab runs its own JS_Init inside
//! its arena (all of that state then points into the tab), and the live statics + page-thread
//! TLS words are swapped when another tab's JS runs (`enter`). A tab's world is saved into
//! its arena at `freeze`, so it hibernates with the tab and is adopted wholesale on revive,
//! after a fresh JS_Init of this process has redone the OS-level registrations (the JIT
//! pool's unwind table). Process per tab means one world and no swapping; several tabs per
//! process (the browser today) swap at each switch (49 KB copy, background tasks drained).
//!
//! Helper threads: SpiderMonkey hands every background task (GC sweeping/decommit, off-thread
//! Ion compiles, source compression) to HELPERS workers we own, which run it inside the arena
//! of the world that queued it. Tasks keep running after an engine entry returns (beside the
//! page thread's layout and paint); they are drained before anything else could see their
//! world or arena change: a world switch or creation (`park`), `freeze`, and every arena
//! snapshot, reset or unmap (`arena::set_quiesce`).

use super::{hooks, statics};
use crate::arena;
use mozjs::jsapi::JSContext;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};

/// Arena user word holding the slot's `SmTab`.
const WORD: usize = 4;
const NONE: usize = usize::MAX;

/// SpiderMonkey state of one tab, in its arena.
pub struct SmTab {
    pub cx: *mut JSContext,
    pub pages: Box<hooks::Pages>,
    /// The tab's world while it is not live (`statics::Layout::save` format).
    world: Box<[u64]>,
    /// JIT code pool reserved in this slot by the tab's JS_Init.
    pool: usize,
    /// The world was saved for hibernation: adopt it through the revive path.
    frozen: bool,
}

struct Process {
    layout: statics::Layout,
    /// SpiderMonkey's statics before any JS_Init: the base of every new world.
    pristine: Box<[u64]>,
}

static PROCESS: OnceLock<Process> = OnceLock::new();
/// Pointers out of saved worlds found by the freeze audit (`SARKO_SM_AUDIT=1`).
static AUDIT_HITS: AtomicUsize = AtomicUsize::new(0);

/// Total of `SARKO_SM_AUDIT` hits so far: world words pointing into this process's private
/// memory outside arenas (they would dangle after a revive in another process).
pub fn world_audit_hits() -> usize {
    AUDIT_HITS.load(SeqCst)
}

/// Slot whose world is live in the statics, or NONE.
static CURRENT: AtomicUsize = AtomicUsize::new(NONE);

unsafe extern "C" {
    #[cfg_attr(windows, link_name = "?SetHelperThreadTaskCallback@JS@@YAXP6AXPEAVHelperThreadTask@1@@Z_K2@Z")]
    #[cfg_attr(not(windows), link_name = "_ZN2JS27SetHelperThreadTaskCallbackEPFvPNS_16HelperThreadTaskEEmm")]
    fn set_helper_thread_task_callback(cb: unsafe extern "C" fn(*mut c_void), threads: usize, stack: usize);
    #[cfg_attr(windows, link_name = "?RunHelperThreadTask@JS@@YAXPEAVHelperThreadTask@1@@Z")]
    #[cfg_attr(not(windows), link_name = "_ZN2JS19RunHelperThreadTaskEPNS_16HelperThreadTaskE")]
    fn run_helper_thread_task(task: *mut c_void);
}

/// A SpiderMonkey symbol and its address here: the linker map must agree (statics::layout).
/// mold writes demangled C++ names into its map, so Linux anchors on a C symbol.
fn anchor() -> (&'static str, usize) {
    #[cfg(windows)]
    return ("?SetHelperThreadTaskCallback@JS@@YAXP6AXPEAVHelperThreadTask@1@@Z_K2@Z", set_helper_thread_task_callback as *const () as usize);
    #[cfg(not(windows))]
    return ("gMozCrashReason", &raw const gMozCrashReason as usize);
}

/// The slot's SpiderMonkey state, if it has any. The slot must be mapped.
pub fn tab(slot: usize) -> Option<&'static mut SmTab> {
    let w = *arena::user_word(slot, WORD);
    // Safety: the word is only ever set to a live SmTab allocated in this arena.
    (w != 0).then(|| unsafe { &mut *(w as *mut SmTab) })
}

#[cfg(not(windows))]
fn mapped(slot: usize) -> bool {
    let mut v = 0u8;
    // Safety: mincore only reads the address-space layout (ENOMEM: the page is unmapped).
    unsafe { libc::mincore((arena::BASE + slot * arena::SLOT_SIZE) as _, 1, &mut v) == 0 }
}

#[cfg(windows)]
fn mapped(slot: usize) -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualQuery(addr: usize, info: *mut [usize; 6], len: usize) -> usize;
    }
    let mut mi = [0usize; 6];
    // Safety: VirtualQuery only reads the address-space layout.
    let ok = unsafe { VirtualQuery(arena::BASE + slot * arena::SLOT_SIZE, &mut mi, 48) } != 0;
    ok && mi[4] as u32 == 0x1000 // MEM_COMMIT: the header page is there
}

/// Where in its slot's JIT code pool `addr` is, if it is in one. For crash reports: touches
/// nothing that is not mapped.
pub fn jit_offset(addr: usize) -> Option<usize> {
    let slot = arena::slot_of(addr).filter(|&slot| mapped(slot))?;
    let pool = tab(slot)?.pool;
    (pool != 0 && (pool..pool + hooks::EXEC_SIZE).contains(&addr)).then(|| addr - pool)
}

/// Self-hosted code XDR (`InitSelfHostedCode` writer output) for this exe, on the system heap;
/// worlds copy it into their arena (see `create`). Nothing in an arena points here.
static SELF_HOSTED: Mutex<Option<Box<[u8]>>> = Mutex::new(None);

pub(super) fn self_hosted_bytes() -> usize {
    SELF_HOSTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |b| b.len())
}

/// `mozilla::Span<const uint8_t>` as bindgen passes it: [length, pointer] (extent base first).
fn span(b: &[u8]) -> mozjs::jsapi::JS::SelfHostedCache {
    // Safety: the opaque array is exactly the Span's two words.
    unsafe { std::mem::transmute::<[u64; 2], mozjs::jsapi::JS::SelfHostedCache>([b.len() as u64, b.as_ptr() as u64]) }
}

unsafe extern "C" fn keep_self_hosted(_cx: *mut JSContext, cache: mozjs::jsapi::JS::SelfHostedCache) -> bool {
    // Safety: the span is valid for this call (InitSelfHostedCode contract).
    let [len, ptr] = unsafe { std::mem::transmute::<mozjs::jsapi::JS::SelfHostedCache, [u64; 2]>(cache) };
    arena::outside(|| {
        let bytes: Box<[u8]> = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) }.into();
        *SELF_HOSTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(bytes);
    });
    true
}

/// XDR build id. The caches holding XDR live only as long as this process, so any constant
/// works. ponytail: if XDR goes to disk, use the exe's build id (arena::build_id).
unsafe extern "C" fn xdr_build_id(v: *mut mozjs::jsapi::JS::BuildIdCharVector) -> bool {
    const ID: &[u8] = b"sarko-xdr-1";
    // Safety: `v` is the vector SpiderMonkey passed; the glue appends to it.
    unsafe { mozjs::glue::SetBuildId(v, ID.as_ptr() as *const std::ffi::c_char, ID.len()) }
}

/// Process start-up: hooks, statics layout and helper worker before any tab needs them.
pub fn prewarm() {
    process();
}

/// Background workers (SpiderMonkey's helper thread count). More than one enables off-thread
/// source compression and lets GC tasks and Ion compiles run side by side. Fixed: the count is
/// part of each world (saved with the tab), so every process must use the same. Never below
/// two: an asynchronous WebAssembly compile runs as a helper task that waits for the tier
/// compiles it queues, so one thread would wait forever (and the page thread with it).
const HELPERS: usize = 3;

fn process() -> &'static Process {
    PROCESS.get_or_init(|| {
        arena::outside(|| {
            let hooked = hooks::install();
            // XDR (self-hosted cache, boot stencils) stamps and checks a build id through this
            // op; unset, encoding calls a null pointer. Set before the pristine statics are
            // taken, so every world has it (a pointer into the exe image).
            // Safety: plain setter of a SpiderMonkey static, before any JS_Init.
            unsafe { mozjs::jsapi::JS::SetProcessBuildIdOp(Some(xdr_build_id)) };
            // WebAssembly memories: with "huge memory" each one reserves 8 GiB+ of address space
            // to drop bounds checks; carved from the tab's arena slot that fails ("out of
            // memory" for any WebAssembly.Memory). Bounded reservations live in the slot and are
            // saved with the tab like the rest of its heap. Before the pristine statics.
            // (JS::Prefs wasm_disable_huge_memory, read by ConfigureHugeMemory in each JS_Init.)
            // Safety: a plain startup pref static, written before any JS_Init.
            unsafe { mozjs::jsapi::JS::Prefs_wasm_disable_huge_memory_ = true };
            assert!(hooked.iter().any(|h| h == "malloc") && hooked.iter().any(|h| h == "VirtualAlloc" || h == "mmap"), "SpiderMonkey hooks: {hooked:?}");
            let layout = statics::layout(anchor()).unwrap_or_else(|e| panic!("SpiderMonkey statics: {e}"));
            let mut pristine = vec![0u64; layout.words()].into_boxed_slice();
            layout.save(&mut pristine);
            (0..HELPERS).for_each(|_| start_worker());
            arena::set_quiesce(drain_slot);
            install_crash_reporter();
            Process { layout, pristine }
        })
    })
}

/// Committed bytes of the slot's JIT code pool (diagnostics: a revived tab that runs its old
/// Ion code commits no new pages).
#[cfg(not(windows))]
pub fn jit_code_bytes(slot: usize) -> usize {
    let Some(t) = tab(slot).filter(|t| t.pool != 0) else { return 0 };
    let (lo, hi) = (t.pool, t.pool + hooks::EXEC_SIZE);
    let maps = arena::outside(|| arena::proc_maps(lo, hi));
    maps.iter().filter(|m| &m.2[..3] != b"---").map(|m| m.1.min(hi) - m.0.max(lo)).sum()
}

/// Committed bytes of the slot's JIT code pool (diagnostics: a revived tab that runs its old
/// Ion code commits no new pages).
#[cfg(windows)]
pub fn jit_code_bytes(slot: usize) -> usize {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualQuery(addr: usize, info: *mut [usize; 6], len: usize) -> usize;
    }
    let Some(t) = tab(slot).filter(|t| t.pool != 0) else { return 0 };
    let (mut at, end, mut n) = (t.pool, t.pool + hooks::EXEC_SIZE, 0);
    while at < end {
        let mut mi = [0usize; 6];
        // Safety: VirtualQuery only reads the address-space layout.
        if unsafe { VirtualQuery(at, &mut mi, 48) } == 0 {
            break;
        }
        let next = (mi[0] + mi[3]).min(end);
        if mi[4] as u32 == 0x1000 && (mi[4] >> 32) as u32 & 0x01 == 0 {
            n += next - at; // committed and accessible
        }
        at = next;
    }
    n
}

/// Bytes of SpiderMonkey statics swapped per world (diagnostics).
pub fn world_bytes() -> usize {
    process().layout.data_bytes()
}

thread_local! {
    /// This is the page thread: the one whose thread-locals the worlds swap.
    static PAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// No world is live and the arena of the last one may go: leave no pointer into it in the
/// statics. SpiderMonkey's fault handler reads its wasm code map on every access violation and
/// faulted itself on one in an unmapped arena, which hid the real crash.
fn unload() {
    debug_assert_eq!(CURRENT.load(SeqCst), NONE);
    let pr = process();
    pr.layout.load(&pr.pristine);
}

/// Save the live world into its tab (if that tab is still mapped and not frozen).
fn park() {
    drain();
    let cur = CURRENT.swap(NONE, SeqCst);
    if cur != NONE && mapped(cur) {
        if let Some(t) = tab(cur).filter(|t| !t.frozen) {
            process().layout.save(&mut t.world);
        }
    }
}

/// Create the slot's world: JS_Init and a JSContext, inside the slot. Returns the context.
pub fn create(slot: usize) -> *mut JSContext {
    let pr = process();
    PAGE.with(|p| p.set(true));
    park();
    pr.layout.load(&pr.pristine);
    CURRENT.store(slot, SeqCst);
    arena::with_slot(slot, || {
        let t = Box::new(SmTab {
            cx: std::ptr::null_mut(),
            pages: hooks::Pages::new_boxed(),
            world: vec![0u64; pr.layout.words()].into_boxed_slice(),
            pool: 0,
            frozen: false,
        });
        *arena::user_word(slot, WORD) = Box::into_raw(t) as usize;
        let t = tab(slot).unwrap();
        // Safety: pristine statics (never initialised) are live; hooks are installed.
        unsafe {
            let t0 = std::time::Instant::now();
            assert!(mozjs::jsapi::glue::JS_Init(), "JS_Init");
            set_helper_thread_task_callback(dispatch, HELPERS, 8 << 20);
            let cx = mozjs::jsapi::JS_NewContext(33 << 20, std::ptr::null_mut());
            assert!(!cx.is_null(), "JS_NewContext");
            // Promise jobs: SpiderMonkey's own queue, drained by the backend (js::RunJobs).
            // Must precede self-hosting init.
            assert!(mozjs::jsapi::UseInternalJobQueues(cx), "UseInternalJobQueues");
            crate::boot::sub("js-init", t0);
            let t1 = std::time::Instant::now();
            // Self-hosted code from the XDR the first world of this process wrote (parsing it
            // is ~half of a world's set-up). SpiderMonkey borrows the buffer for the
            // runtime's life, so each world gets its own copy in its arena: the stencil then
            // points only into the tab, also after a revive in another process.
            let cached = if !crate::boot::cache_on("sh") { None } else { SELF_HOSTED.lock().unwrap_or_else(|e| e.into_inner()).as_deref().map(|b| Box::leak(b.to_vec().into_boxed_slice()) as &[u8]) };
            let (cache, writer) = match cached {
                Some(b) => (span(b), None),
                None if !crate::boot::cache_on("sh") => (span(&[]), None),
                None => (span(&[]), Some(keep_self_hosted as unsafe extern "C" fn(*mut JSContext, mozjs::jsapi::JS::SelfHostedCache) -> bool)),
            };
            assert!(mozjs::jsapi::InitSelfHostedCode(cx, cache, writer), "InitSelfHostedCode");
            crate::boot::sub("self-hosted", t1);
            t.cx = cx;
        }
        t.pool = hooks::LAST_POOL.load(SeqCst);
        t.cx
    })
}

/// Make the slot's world live. The slot must have one (`create`).
pub fn enter(slot: usize) {
    let t = tab(slot).expect("slot has no SpiderMonkey world");
    if t.frozen {
        revive(slot, t);
    } else if CURRENT.load(SeqCst) != slot {
        park();
        process().layout.load(&t.world);
        CURRENT.store(slot, SeqCst);
    }
}

unsafe extern "C" {
    /// js::wasm::EnsureEagerProcessSignalHandlers (C++ name: no C API). SpiderMonkey installs
    /// the handler of WebAssembly traps and interrupts when a context is created.
    #[cfg_attr(windows, link_name = "?EnsureEagerProcessSignalHandlers@wasm@js@@YAXXZ")]
    #[cfg_attr(not(windows), link_name = "_ZN2js4wasm32EnsureEagerProcessSignalHandlersEv")]
    fn install_wasm_handlers();
}

/// First use after a revive (any process): a fresh JS_Init on pristine statics re-registers
/// the pool's unwind table (its first page is already in the slot), then the tab's own
/// world is adopted.
fn revive(slot: usize, t: &mut SmTab) {
    let pr = process();
    PAGE.with(|p| p.set(true));
    park();
    pr.layout.load(&pr.pristine);
    hooks::REVIVE_POOL.store(t.pool, SeqCst);
    // Outside the arena: this JS_Init's own allocations are garbage once the world is adopted.
    // ponytail: leaks a few KB of system heap per revive; JS_ShutDown is not usable on adopted state.
    let ok = arena::outside(|| unsafe { mozjs::jsapi::glue::JS_Init() });
    hooks::REVIVE_POOL.store(0, SeqCst);
    assert!(ok, "JS_Init on revive");
    // A process that only revives tabs creates no context, and the tab's statics say the
    // handler is installed: without this, a wasm trap there kills the browser. On pristine
    // statics, so it installs.
    static HANDLERS: std::sync::Once = std::sync::Once::new();
    // Safety: no arguments; SpiderMonkey is initialised and its statics are pristine.
    HANDLERS.call_once(|| arena::outside(|| unsafe { install_wasm_handlers() }));
    pr.layout.load(&t.world);
    t.frozen = false;
    CURRENT.store(slot, SeqCst);
}

/// Quiesce before hibernation: no background task in flight, the world saved in the arena.
pub fn freeze(slot: usize) {
    enter(slot);
    drain();
    let t = tab(slot).unwrap();
    process().layout.save(&mut t.world);
    if std::env::var_os("SARKO_SM_AUDIT").is_some() {
        let hits = arena::outside(|| process().layout.audit(&t.world, &process().pristine));
        AUDIT_HITS.fetch_add(hits, SeqCst);
        // The audit's filters (alignment, known numeric fields) must not hide a real pointer.
        if !arena::outside(|| process().layout.audit_catches_planted(&t.world, &process().pristine, hits)) {
            log::error!(target: "js", "SM WORLD audit self-check FAILED: a planted heap pointer was not counted");
            AUDIT_HITS.fetch_add(1, SeqCst);
        }
    }
    t.frozen = true;
    CURRENT.store(NONE, SeqCst);
    unload();
}

// ---------------------------------------------------------------------------------------
// Helper worker


enum Task {
    /// A SpiderMonkey helper task.
    Sm(usize),
    /// Work of our own that runs in the live world (stencil.rs off-thread compile).
    Job(Box<dyn FnOnce() + Send>),
}

struct Queue {
    tasks: VecDeque<(Task, usize)>, // (task, slot)
    inflight: usize,
    /// Slots of the queued and running `Task::Job`s.
    jobs: Vec<usize>,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { tasks: VecDeque::new(), inflight: 0, jobs: Vec::new() });
static WAKE: Condvar = Condvar::new();
static IDLE: Condvar = Condvar::new();

fn lock() -> std::sync::MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Called by SpiderMonkey (any thread) for each background task of the live world.
unsafe extern "C" fn dispatch(task: *mut c_void) {
    push(Task::Sm(task as usize), CURRENT.load(SeqCst));
}

/// Run `job` on a helper thread, allocating in `slot`, whose world must be live: like any
/// background task it is waited for before that world is parked, frozen or its arena goes.
/// `job` must be boxed on the system heap.
pub(super) fn push_job(slot: usize, job: Box<dyn FnOnce() + Send>) {
    debug_assert_eq!(CURRENT.load(SeqCst), slot);
    push(Task::Job(job), slot);
}

fn push(task: Task, slot: usize) {
    arena::outside(|| {
        let mut q = lock();
        q.inflight += 1;
        if matches!(task, Task::Job(_)) {
            q.jobs.push(slot);
        }
        q.tasks.push_back((task, slot));
    });
    WAKE.notify_one();
}

fn start_worker() {
    let spawned = std::thread::Builder::new().name("sm-helper".into()).stack_size(8 << 20).spawn(|| {
        loop {
            let (task, slot) = {
                let mut q = lock();
                loop {
                    if let Some(t) = q.tasks.pop_front() {
                        break t;
                    }
                    q = WAKE.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };
            // Safety: the task belongs to the world of `slot`, which stays live and mapped until
            // the page thread has drained (it drains before switching worlds, freezing, or
            // snapshotting, resetting or unmapping any arena).
            let job = matches!(task, Task::Job(_));
            arena::with_slot(slot, || match task {
                Task::Sm(t) => unsafe { run_helper_thread_task(t as *mut c_void) },
                Task::Job(job) => job(),
            });
            let mut q = lock();
            q.inflight -= 1;
            if job && let Some(i) = q.jobs.iter().position(|&s| s == slot) {
                q.jobs.swap_remove(i);
            }
            IDLE.notify_all();
        }
    });
    spawned.expect("SpiderMonkey helper thread");
}

/// Page-thread waits in `drain` that found work in flight: (count, total ns). Diagnostics.
pub static DRAIN_WAITS: [std::sync::atomic::AtomicU64; 2] = [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// Wait until no background task is queued or running.
pub fn drain() {
    drain_except(|_| false);
}

/// The arena's quiesce hook, before `slot` is snapshotted or unmapped: a compile running in
/// another tab's arena (a navigation releases the old page while the new one's bundle
/// compiles) is not waited for. SpiderMonkey's own tasks all are.
fn drain_slot(slot: usize) {
    drain_except(|s| s != slot);
    // Inside an engine entry the world stays: its code is on the stack.
    if CURRENT.load(SeqCst) == slot && PAGE.with(|p| p.get()) && super::DEPTH.with(|d| d.get()) == 0 {
        park();
        unload();
    }
}

fn drain_except(skip: impl Fn(usize) -> bool) {
    let mut q = lock();
    let busy = |q: &Queue| q.inflight > q.jobs.iter().filter(|&&s| skip(s)).count();
    if !busy(&q) {
        return;
    }
    let t0 = std::time::Instant::now();
    while busy(&q) {
        q = IDLE.wait(q).unwrap_or_else(|e| e.into_inner());
    }
    DRAIN_WAITS[0].fetch_add(1, SeqCst);
    DRAIN_WAITS[1].fetch_add(t0.elapsed().as_nanos() as u64, SeqCst);
}

unsafe extern "C" {
    /// Set by MOZ_CRASH / MOZ_RELEASE_ASSERT before they trap.
    static gMozCrashReason: *const std::ffi::c_char;
}

fn crash_reason() -> String {
    // Safety: the reason is a static string or null.
    let reason = unsafe { gMozCrashReason };
    if reason.is_null() { "-".into() } else { unsafe { std::ffi::CStr::from_ptr(reason) }.to_string_lossy().into_owned() }
}

/// Print the signal, fault address, MOZ_CRASH reason and a stack on a fatal signal (MOZ_CRASH
/// writes to a null address). SpiderMonkey's own handlers (wasm, JIT faults), installed later,
/// chain to this one for faults that are not theirs.
#[cfg(not(windows))]
fn install_crash_reporter() {
    unsafe extern "C" fn on_signal(sig: libc::c_int, info: *mut libc::siginfo_t, _ctx: *mut c_void) {
        arena::outside(|| {
            // Safety: the kernel passes a valid siginfo.
            let addr = unsafe { (*info).si_addr() } as usize;
            // ponytail: no code address (it is in the per-CPU ucontext); the backtrace has it.
            crate::logging::fault::record(&format!("signal-{sig}"), addr, crate::logging::fault::Access::None, 0);
            crate::logging::crash_line(&format!("CRASH signal {sig} at {addr:#x}, MOZ_CRASH reason: {}, live world slot {}", crash_reason(), CURRENT.load(SeqCst) as isize));
            crate::logging::crash_line(&crate::logging::short_backtrace());
        });
        // Safety: back to the default action; returning re-runs the fault, which then ends the
        // process with the original signal.
        unsafe { libc::signal(sig, libc::SIG_DFL) };
    }
    for sig in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGTRAP, libc::SIGFPE, libc::SIGABRT] {
        // Safety: installs a process-wide handler that only reads and prints.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

/// Print the trap code, address, MOZ_CRASH reason and a stack on an unhandled exception
/// (a SpiderMonkey release assert is a breakpoint trap with no other output).
#[cfg(windows)]
fn install_crash_reporter() {
    #[repr(C)]
    struct Record {
        code: u32,
        flags: u32,
        rec: usize,
        addr: usize,
        n: u32,
        info: [usize; 15],
    }
    #[repr(C)]
    struct Pointers {
        rec: *const Record,
        ctx: *const c_void,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetUnhandledExceptionFilter(f: unsafe extern "system" fn(*const Pointers) -> i32) -> usize;
        fn RtlCaptureStackBackTrace(skip: u32, n: u32, frames: *mut usize, hash: *mut u32) -> u16;
    }
    unsafe extern "system" fn filter(p: *const Pointers) -> i32 {
        arena::outside(|| {
            // Safety: the OS passes valid exception pointers; the reason is a static string or null.
            let r = unsafe { &*(*p).rec };
            crate::logging::fault::record(&format!("{:#010x}", r.code), r.addr, crate::logging::fault::Access::of(r.code, r.info[0]), r.info[1]);
            crate::logging::crash_line(&format!("CRASH code {:#x} at {:#x}, info {:#x} {:#x}, MOZ_CRASH reason: {}, live world slot {}", r.code, r.addr, r.info[0], r.info[1], crash_reason(), CURRENT.load(SeqCst) as isize));
            // Raw return addresses: release builds have no PDB, so symbol names in the backtrace
            // are nearest exports; resolve these against the exe's linker map instead.
            let mut frames = [0usize; 64];
            // Safety: writes at most 64 entries into `frames`.
            let n = unsafe { RtlCaptureStackBackTrace(0, 64, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
            let list: Vec<String> = frames[..n].iter().map(|f| format!("{f:#x}")).collect();
            crate::logging::crash_line(&format!("CRASH frames {}", list.join(" ")));
            // The faulting thread's stack: words that look like exe code addresses (the caller
            // of a null call, JIT exits). CONTEXT.Rsp is at 0x98 on x64.
            // Safety: the OS context is valid; the top of a live stack is readable.
            let rsp = unsafe { *((*p).ctx as *const u8).add(0x98).cast::<usize>() };
            let words = unsafe { std::slice::from_raw_parts(rsp as *const usize, 256) };
            let img = crate::arena::image();
            let code: Vec<String> = words.iter().filter(|&&w| (img.0..img.1).contains(&w)).take(24).map(|w| format!("{w:#x}")).collect();
            crate::logging::crash_line(&format!("CRASH stack {}", code.join(" ")));
            crate::logging::crash_line(&crate::logging::short_backtrace());
        });
        // The browser's filter was replaced by this one: it tells the user, and lets Windows
        // write its own report.
        match PREVIOUS.load(SeqCst) {
            0 => 1, // EXCEPTION_EXECUTE_HANDLER: terminate
            // Safety: a filter some code of this process installed before us.
            f => unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*const Pointers) -> i32>(f)(p) },
        }
    }
    static PREVIOUS: AtomicUsize = AtomicUsize::new(0);
    // Safety: installs a process-wide filter that only reads and prints.
    PREVIOUS.store(unsafe { SetUnhandledExceptionFilter(filter) }, SeqCst);
}

impl super::SpiderMonkey {
    /// The realm whose code is running (js::caller); null outside an engine entry.
    pub fn caller(&self) -> *mut crate::js::Context {
        let Some(t) = arena::current_slot().filter(|_| super::DEPTH.with(|d| d.get()) > 0).and_then(tab) else { return std::ptr::null_mut() };
        // Safety: inside an engine entry (DEPTH) the slot's JSContext is live; a realm's private is
        // its SmCtx (new_context).
        unsafe { mozjs::jsapi::JS::GetRealmPrivate(mozjs::jsapi::JS::GetCurrentRealmOrNull(t.cx)) as *mut crate::js::Context }
    }
}
