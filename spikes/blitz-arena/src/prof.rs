//! Native sampling profiler for one thread (Windows x64). `Prof::start()` samples the calling
//! thread about every millisecond from a helper thread (suspend, read the context, walk the
//! stack with the x64 unwind tables, resume); `finish(path)` writes one line per sample with
//! the return addresses, innermost first, in hex, after a `base <hex>` line with the exe's load
//! address. scripts/perf/prof.py symbolizes them with the exe's linker map and prints
//! self and inclusive tops. Used by bench `--only cmp` with SARKO_PROF=<dir> (tasks/perf2.md).
//!
//! The helper thread never allocates while the target is suspended (the target may hold the
//! heap lock): the sample buffer is reserved up front. It is a diagnostic tool, not a gate.
//! ponytail: RtlLookupFunctionEntry takes the dynamic-function-table lock; a target suspended
//! while registering JIT code there would deadlock the sampler. Not seen; switch to ETW if it is.

#[cfg(all(windows, target_arch = "x86_64"))]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::{GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, CONTEXT, CONTEXT_FULL_AMD64, UNW_FLAG_NHANDLER};
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME};

    const DEPTH: usize = 48;
    const MAX_SAMPLES: usize = 200_000;

    #[must_use = "the sampler thread runs until finish()"]
    pub struct Prof {
        stop: Arc<AtomicBool>,
        worker: JoinHandle<Vec<[u64; DEPTH]>>,
    }

    struct Thread(HANDLE);
    // SAFETY: a thread handle may be used from any thread.
    unsafe impl Send for Thread {}

    /// One stack of the suspended thread `h` into `out` (zero-terminated).
    ///
    /// SAFETY: `h` is suspended. Frames are read from its stack: only the leaf frame may lack
    /// unwind info (its return address is at rsp); deeper frames without it end the walk.
    unsafe fn walk(h: HANDLE, out: &mut [u64; DEPTH]) -> bool {
        // GetThreadContext needs a 16-byte aligned CONTEXT; windows-sys does not align it.
        #[repr(C, align(16))]
        struct Aligned(CONTEXT);
        let mut c: Aligned = std::mem::zeroed();
        let ctx = &mut c.0;
        ctx.ContextFlags = CONTEXT_FULL_AMD64;
        if GetThreadContext(h, ctx) == 0 {
            return false;
        }
        let top = ctx.Rsp;
        for (i, slot) in out.iter_mut().enumerate() {
            let pc = ctx.Rip;
            *slot = pc;
            if pc == 0 {
                break;
            }
            let mut base = 0u64;
            let f = RtlLookupFunctionEntry(pc, &mut base, std::ptr::null_mut());
            if f.is_null() {
                if i > 0 {
                    break;
                }
                ctx.Rip = *(ctx.Rsp as *const u64);
                ctx.Rsp += 8;
            } else {
                let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
                RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, pc, f, ctx, &mut data, &mut frame, std::ptr::null_mut());
            }
            // Stay inside the target's stack (8 MB above where the walk started).
            if ctx.Rsp < top || ctx.Rsp > top + (8 << 20) {
                break;
            }
        }
        true
    }

    impl Prof {
        /// Start sampling the calling thread.
        pub fn start() -> Option<Prof> {
            Self::start_after(Duration::ZERO)
        }

        /// Sample the calling thread from `delay` on (a page's idle phase after its load).
        pub fn start_after(delay: Duration) -> Option<Prof> {
            // SAFETY: plain Win32 calls on this thread's id.
            let h = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, GetCurrentThreadId()) };
            if h.is_null() {
                return None;
            }
            let (stop, t) = (Arc::new(AtomicBool::new(false)), Thread(h));
            let s = stop.clone();
            let worker = std::thread::spawn(move || {
                let t = t;
                let mut v: Vec<[u64; DEPTH]> = Vec::with_capacity(MAX_SAMPLES);
                let mut st = [0u64; DEPTH];
                let mut fails = 0u32;
                std::thread::sleep(delay);
                while !s.load(Relaxed) && v.len() < MAX_SAMPLES {
                    std::thread::sleep(Duration::from_millis(1));
                    st.fill(0);
                    // SAFETY: suspended between Suspend and Resume; nothing here allocates.
                    let ok = unsafe {
                        if SuspendThread(t.0) == u32::MAX {
                            log::warn!(target: "prof", "SuspendThread: {}", std::io::Error::last_os_error());
                            break;
                        }
                        let ok = walk(t.0, &mut st);
                        ResumeThread(t.0);
                        ok
                    };
                    if ok {
                        v.push(st);
                    } else {
                        fails += 1;
                    }
                }
                if fails > 0 {
                    log::warn!(target: "prof", "{fails} samples failed (GetThreadContext: {})", std::io::Error::last_os_error());
                }
                // SAFETY: our own handle.
                unsafe { CloseHandle(t.0) };
                v
            });
            Some(Prof { stop, worker })
        }

        /// Stop and write the samples to `path`.
        pub fn finish(self, path: &std::path::Path) -> std::io::Result<usize> {
            use std::io::Write;
            self.stop.store(true, Relaxed);
            let v = self.worker.join().unwrap_or_default();
            let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
            // The exe's load address (ASLR), for prof.py to map samples onto the linker map.
            // SAFETY: a null name asks for the calling process's exe module.
            let exe = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) };
            writeln!(f, "base {:x}", exe as usize)?;
            for s in &v {
                let line: Vec<String> = s.iter().take_while(|&&a| a != 0).map(|a| format!("{a:x}")).collect();
                writeln!(f, "{}", line.join(" "))?;
            }
            Ok(v.len())
        }
    }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
mod imp {
    pub struct Prof;
    impl Prof {
        pub fn start() -> Option<Prof> {
            None
        }
        pub fn start_after(_: std::time::Duration) -> Option<Prof> {
            None
        }
        pub fn finish(self, _: &std::path::Path) -> std::io::Result<usize> {
            Ok(0)
        }
    }
}

pub use imp::Prof;
