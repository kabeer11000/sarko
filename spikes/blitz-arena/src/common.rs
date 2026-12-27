//! Shared by the spike, the preview and the browser: pinned font pack and pack-backed font
//! context.

/// Pinned read-only pack: system font files mapped read-only at fixed addresses, identical in
/// every process, so arena pointers into font data stay valid across processes (like the exe
/// image). File mappings are shared by the OS page cache, so N processes cost one copy.
pub mod pack {
    #[cfg(windows)]
    use std::ffi::c_void;
    #[cfg(windows)]
    use std::os::windows::io::AsRawHandle;

    pub const PACK_BASE: usize = 0x0F00_0000_0000;
    /// Append only: the index of a file fixes its address in every saved snapshot.
    pub const FILES: [&str; 49] = [
        "segoeui.ttf",
        "segoeuib.ttf",
        "segoeuii.ttf",
        "arial.ttf",
        "arialbd.ttf",
        "times.ttf",
        "consola.ttf",
        "seguiemj.ttf",
        // Missing faces of the families above (otherwise bold/italic are synthesised).
        "segoeuiz.ttf",
        "seguisb.ttf",
        "ariali.ttf",
        "arialbi.ttf",
        "timesbd.ttf",
        "timesi.ttf",
        "timesbi.ttf",
        "consolab.ttf",
        "consolai.ttf",
        // Symbols fallback (arrows, geometric shapes, dingbats).
        "seguisym.ttf",
        // Core web fonts named in site stylesheets.
        "verdana.ttf",
        "verdanab.ttf",
        "verdanai.ttf",
        "verdanaz.ttf",
        "georgia.ttf",
        "georgiab.ttf",
        "georgiai.ttf",
        "georgiaz.ttf",
        "tahoma.ttf",
        "tahomabd.ttf",
        "cour.ttf",
        "courbd.ttf",
        "couri.ttf",
        "courbi.ttf",
        "trebuc.ttf",
        "trebucbd.ttf",
        "trebucit.ttf",
        "trebucbi.ttf",
        "calibri.ttf",
        "calibrib.ttf",
        "calibrii.ttf",
        "calibriz.ttf",
        "comic.ttf",
        "comicbd.ttf",
        "impact.ttf",
        "segoeuisl.ttf",
        // Per-script fallbacks (pack_font_ctx sets them; no system font lookup).
        "msyh.ttc",
        "YuGothR.ttc",
        "malgun.ttf",
        "Nirmala.ttc",
        "ebrima.ttf",
    ];

    /// Where the font for pack entry `name` lives on this OS. Linux: a metric-compatible free font
    /// (fonts-liberation, fonts-dejavu, fonts-noto-*) stands in under the Windows name, so the
    /// family table of `pack_font_ctx` applies unchanged. Unlisted entries stay empty slots.
    #[cfg(windows)]
    fn path(name: &str) -> Option<String> {
        Some(std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into()) + r"\Fonts\" + name)
    }

    #[cfg(not(windows))]
    fn path(name: &str) -> Option<String> {
        // ponytail: fixed Debian/Ubuntu paths; resolve through fontconfig when other distros matter.
        let file = match name {
            "arial.ttf" | "segoeui.ttf" | "verdana.ttf" | "tahoma.ttf" | "trebuc.ttf" | "calibri.ttf" => "truetype/liberation/LiberationSans-Regular.ttf",
            "arialbd.ttf" | "segoeuib.ttf" | "verdanab.ttf" | "tahomabd.ttf" | "trebucbd.ttf" | "calibrib.ttf" => "truetype/liberation/LiberationSans-Bold.ttf",
            "ariali.ttf" | "segoeuii.ttf" | "verdanai.ttf" | "trebucit.ttf" | "calibrii.ttf" => "truetype/liberation/LiberationSans-Italic.ttf",
            "arialbi.ttf" | "segoeuiz.ttf" | "verdanaz.ttf" | "trebucbi.ttf" | "calibriz.ttf" => "truetype/liberation/LiberationSans-BoldItalic.ttf",
            "times.ttf" | "georgia.ttf" => "truetype/liberation/LiberationSerif-Regular.ttf",
            "timesbd.ttf" | "georgiab.ttf" => "truetype/liberation/LiberationSerif-Bold.ttf",
            "timesi.ttf" | "georgiai.ttf" => "truetype/liberation/LiberationSerif-Italic.ttf",
            "timesbi.ttf" | "georgiaz.ttf" => "truetype/liberation/LiberationSerif-BoldItalic.ttf",
            "consola.ttf" | "cour.ttf" => "truetype/liberation/LiberationMono-Regular.ttf",
            "consolab.ttf" | "courbd.ttf" => "truetype/liberation/LiberationMono-Bold.ttf",
            "consolai.ttf" | "couri.ttf" => "truetype/liberation/LiberationMono-Italic.ttf",
            "courbi.ttf" => "truetype/liberation/LiberationMono-BoldItalic.ttf",
            "seguiemj.ttf" => "truetype/noto/NotoColorEmoji.ttf",
            "seguisym.ttf" => "truetype/dejavu/DejaVuSans.ttf",
            "msyh.ttc" => "opentype/noto/NotoSansCJK-Regular.ttc",
            "Nirmala.ttc" => "truetype/noto/NotoSansDevanagari-Regular.ttf",
            "ebrima.ttf" => "truetype/noto/NotoSansEthiopic-Regular.ttf",
            _ => return None,
        };
        Some(format!("/usr/share/fonts/{file}"))
    }

    /// Map a font file read-only at exactly `at`; panics if the address is taken (a pinned
    /// region must be identical in every process).
    #[cfg(windows)]
    unsafe fn map_at(f: &std::fs::File, at: usize, name: &str) {
        unsafe {
            let m = CreateFileMappingW(f.as_raw_handle() as _, std::ptr::null_mut(), 0x02, 0, 0, std::ptr::null());
            let p = MapViewOfFileEx(m, 0x0004, 0, 0, 0, at as *mut c_void) as usize;
            assert_eq!(p, at, "cannot map {name} at its pinned address");
        }
    }

    #[cfg(unix)]
    unsafe fn map_at(f: &std::fs::File, at: usize, name: &str) {
        use std::os::fd::AsRawFd;
        let len = f.metadata().map(|m| m.len() as usize).unwrap_or(0);
        // NOREPLACE: never clobber an existing mapping; checked because old kernels ignore it.
        let flags = libc::MAP_PRIVATE | libc::MAP_FIXED_NOREPLACE;
        let p = unsafe { libc::mmap(at as *mut libc::c_void, len, libc::PROT_READ, flags, f.as_raw_fd(), 0) } as usize;
        assert_eq!(p, at, "cannot map {name} at its pinned address");
    }

    #[cfg(windows)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(f: *mut c_void, a: *mut c_void, p: u32, hi: u32, lo: u32, n: *const u16) -> *mut c_void;
        fn MapViewOfFileEx(m: *mut c_void, access: u32, hi: u32, lo: u32, len: usize, base: *mut c_void) -> *mut c_void;
    }

    /// Map every available font in FILES; missing files keep their slot so addresses of the
    /// others never shift. Returns (file name, bytes).
    pub fn map() -> Vec<(&'static str, &'static [u8])> {
        use std::hash::{Hash, Hasher};
        let mut fp = std::collections::hash_map::DefaultHasher::new();
        let mut at = PACK_BASE;
        let mut out = Vec::new();
        for name in FILES {
            let slot = 32 << 20; // fixed 32 MiB per font keeps addresses independent of sizes
            if let Some(Ok(f)) = path(name).map(std::fs::File::open) {
                let meta = f.metadata().ok();
                let len = meta.as_ref().map_or(0, |m| m.len() as usize);
                (name, len, meta.and_then(|m| m.modified().ok())).hash(&mut fp);
                if len > 0 && len <= slot {
                    // Safety: the pack range is reserved for these mappings, never unmapped.
                    unsafe {
                        map_at(&f, at, name);
                        out.push((name, std::slice::from_raw_parts(at as *const u8, len)));
                    }
                    std::mem::forget(f); // the mapping keeps the file referenced; never unmapped
                }
            }
            at += slot;
        }
        FINGERPRINT.store(fp.finish() as usize, std::sync::atomic::Ordering::Relaxed);
        out
    }

    /// Which font files `map` pinned (name, size, modified time). Tabs point into them, so a
    /// font update (Windows Update replacing arial.ttf) must not revive old snapshots.
    pub fn fingerprint() -> usize {
        FINGERPRINT.load(std::sync::atomic::Ordering::Relaxed)
    }

    static FINGERPRINT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    pub struct Bytes(pub &'static [u8]);
    impl AsRef<[u8]> for Bytes {
        fn as_ref(&self) -> &[u8] {
            self.0
        }
    }
}

/// Font context backed only by the pinned pack (no DirectWrite, no per-process mappings).
/// Must be built inside the arena that will own it.
pub fn pack_font_ctx(files: &[(&'static str, &'static [u8])]) -> parley::FontContext {
    use fontique::{Blob, Collection, CollectionOptions, GenericFamily, SourceCache};
    use std::sync::Arc;
    let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    let mut fam = |prefix: &str| -> Vec<fontique::FamilyId> {
        let mut ids = Vec::new();
        for (name, bytes) in files.iter().filter(|(n, _)| n.starts_with(prefix)) {
            let _ = name;
            for (id, _) in collection.register_fonts(Blob::new(Arc::new(pack::Bytes(bytes))), None) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        ids
    };
    // Registration order is the order families are tried; generic families follow Edge's
    // Windows defaults (sans-serif Arial, serif Times New Roman, monospace Consolas,
    // system-ui Segoe UI, cursive Comic Sans MS, fantasy Impact).
    let segoe = fam("segoeui");
    let arial = fam("arial");
    let times = fam("times");
    let mono = fam("consola");
    let emoji = fam("seguiemj");
    let symbol = fam("seguisym");
    let cursive = fam("comic");
    let fantasy = fam("impact");
    for other in ["seguisb", "verdana", "georgia", "tahoma", "cour", "trebuc", "calibri"] {
        fam(other);
    }
    let (yahei, yugoth) = (fam("msyh"), fam("YuGoth"));
    let han = [yahei.as_slice(), &yugoth].concat();
    let japanese = [yugoth.as_slice(), &yahei].concat();
    let korean = fam("malgun");
    let indic = fam("Nirmala");
    let ethiopic = fam("ebrima");
    let tail: Vec<_> = emoji.iter().chain(symbol.iter()).copied().collect();
    let with = |first: &[&[fontique::FamilyId]]| first.iter().flat_map(|v| v.iter()).chain(tail.iter()).copied().collect::<Vec<_>>();
    collection.set_generic_families(GenericFamily::SansSerif, with(&[&arial, &segoe]).into_iter());
    collection.set_generic_families(GenericFamily::SystemUi, with(&[&segoe, &arial]).into_iter());
    collection.set_generic_families(GenericFamily::UiSansSerif, with(&[&segoe, &arial]).into_iter());
    collection.set_generic_families(GenericFamily::Serif, with(&[&times, &segoe]).into_iter());
    collection.set_generic_families(GenericFamily::UiSerif, with(&[&times, &segoe]).into_iter());
    collection.set_generic_families(GenericFamily::Monospace, with(&[&mono, &segoe]).into_iter());
    collection.set_generic_families(GenericFamily::UiMonospace, with(&[&mono, &segoe]).into_iter());
    collection.set_generic_families(GenericFamily::Cursive, with(&[&cursive, &segoe]).into_iter());
    collection.set_generic_families(GenericFamily::Fantasy, with(&[&fantasy, &segoe]).into_iter());
    collection.set_generic_families(GenericFamily::Emoji, emoji.clone().into_iter());
    // Script fallbacks: what to use when no family in the CSS stack has the glyph. Without
    // them, text in a script the stack's fonts lack (CJK on w3.org) renders as tofu.
    let general = with(&[&segoe, &arial]);
    let scripts: [(&[u8; 4], &[fontique::FamilyId]); 23] = [
        (b"Hani", &han),
        (b"Bopo", &han),
        (b"Hira", &japanese),
        (b"Kana", &japanese),
        (b"Hang", &korean),
        (b"Deva", &indic),
        (b"Beng", &indic),
        (b"Guru", &indic),
        (b"Gujr", &indic),
        (b"Orya", &indic),
        (b"Taml", &indic),
        (b"Telu", &indic),
        (b"Knda", &indic),
        (b"Mlym", &indic),
        (b"Sinh", &indic),
        (b"Ethi", &ethiopic),
        (b"Latn", &general),
        (b"Grek", &general),
        (b"Cyrl", &general),
        (b"Arab", &general),
        (b"Hebr", &general),
        (b"Zyyy", &general),
        (b"Zinh", &general),
    ];
    for (tag, families) in scripts {
        collection.set_fallbacks(fontique::Script::from_bytes(*tag), families.iter().copied());
    }
    parley::FontContext { collection, source_cache: SourceCache::new(Default::default()) }
}

/// CPU time (user + kernel) this process has used, in milliseconds.
pub fn process_cpu_ms() -> f64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut a, mut b, mut k, mut u) = (z(), z(), z(), z());
        // SAFETY: plain out-parameters for the current process.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) };
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e4;
        t(k) + t(u)
    }
    #[cfg(unix)]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: plain out-parameter.
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
        ts.tv_sec as f64 * 1e3 + ts.tv_nsec as f64 / 1e6
    }
}

/// The exe selftests run their cross-process halves in: `SARKO_CHILD_EXE` (a copy of this exe,
/// which Windows loads at another ASLR base: the reboot stand-in, tasks/aslr.md), else this exe.
pub fn child_exe() -> std::path::PathBuf {
    std::env::var_os("SARKO_CHILD_EXE").map(std::path::PathBuf::from).unwrap_or_else(|| std::env::current_exe().expect("current exe"))
}

/// What a revived tab's pointers into pinned memory assume: the statics arena's layout (its
/// used bytes) and the font files of the pack (`pack::fingerprint`). A tab made under another
/// one reloads from its URL (engine `adopt`).
pub fn statics_fp(statics: &crate::arena::Arena) -> usize {
    statics.used() ^ pack::fingerprint().rotate_left(17)
}

/// Pinned stack of the page thread (32 MiB, just below the font pack): the same address in
/// every process, which SpiderMonkey's saved stack limit needs.
pub const PAGE_STACK: usize = 0x0E00_0000_0000;

/// Run the browser's page thread `f`; false if it panicked. SpiderMonkey stores an absolute
/// stack limit in each tab's JSContext (JS_SetNativeStackQuota), so the page thread's stack
/// must sit at the same address in every process: PAGE_STACK. Linux: a thread whose stack is mapped
/// there (glibc puts its TLS block there too); Windows: below.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn on_page_thread(f: fn()) -> bool {
    std::panic::catch_unwind(|| early(f)).is_ok()
}

/// Windows: ASLR moves the main thread's stack per process and CreateThread takes no stack
/// address, so the main thread switches onto a 32 MiB stack pinned at PAGE_STACK for `f` and
/// back. The TEB's stack bounds follow (SpiderMonkey reads StackBase for its limit; SEH
/// dispatch checks frames against them). Only the top is committed, above a guard page: the
/// kernel grows the stack from there as it does for any thread (committing all of it cost
/// every process 32 MB), and the reserved bytes below catch an overflow. Falls back to the main stack if the
/// address is taken (revived tabs then see a stale stack limit; tasks/aslr.md).
#[cfg(windows)]
#[repr(C)]
struct Fault {
    /// EXCEPTION_RECORD and CONTEXT.
    record: *const [usize; 6],
    context: *const u8,
}

/// The switched stack has no path back to the thread's start frame, so Windows never reaches the
/// unhandled-exception filter for a fault on the page thread: an access violation or a stack
/// overflow (deep DOM recursion) ended the browser without a line anywhere. This is the only
/// record of one. A vectored handler added last sees what SpiderMonkey's JIT handlers did not
/// take; a fault some system DLL handles itself would be logged too, hence "fault".
#[cfg(windows)]
unsafe extern "system" fn log_page_fault(p: *const Fault) -> i32 {
    static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    const CONTINUE_SEARCH: i32 = 0;
    // Safety: the OS passes valid exception pointers; CONTEXT.Rsp is at 0x98 on x64.
    let (code, addr, access, info, rsp) = unsafe {
        let r = *(*p).record;
        (r[0] as u32, r[2], r[4], r[5], *(*p).context.add(0x98).cast::<usize>())
    };
    // Access violation, unreadable file page, illegal instruction, divide by zero, stack
    // overflow, breakpoint (a release assert).
    if !matches!(code, 0xc000_0005 | 0xc000_0006 | 0x8000_0003 | 0xc000_001d | 0xc000_0094 | 0xc000_00fd) || !(PAGE_STACK - (64 << 10)..PAGE_STACK + (32 << 20)).contains(&rsp) || SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 4 {
        return CONTINUE_SEARCH;
    }
    crate::logging::fault::record(&format!("{code:#010x}"), addr, crate::logging::fault::Access::of(code, access), info);
    crate::arena::outside(|| {
        // Return addresses into the exe, for the linker map (release builds have no PDB).
        let img = crate::arena::image();
        let top = (PAGE_STACK + (32 << 20) - rsp.max(PAGE_STACK)) / 8;
        // Safety: the live part of the page stack, from the faulting rsp towards its top.
        let words = unsafe { std::slice::from_raw_parts(rsp.max(PAGE_STACK) as *const usize, top.min(512)) };
        let code_words: Vec<String> = words.iter().filter(|&&w| (img.0..img.1).contains(&w)).take(32).map(|w| format!("{w:#x}")).collect();
        crate::logging::crash_line(&format!("CRASH fault {code:#x} at {addr:#x}, address {info:#x}, image {:#x}, stack {}", img.0, code_words.join(" ")));
    });
    CONTINUE_SEARCH
}

#[cfg(windows)]
pub fn on_page_thread(f: fn()) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetThreadStackGuarantee(bytes: *mut u32) -> i32;
        fn AddVectoredExceptionHandler(first: u32, f: unsafe extern "system" fn(*const Fault) -> i32) -> usize;
    }
    const SIZE: usize = 32 << 20;
    const GUARD: usize = 64 << 10;
    static F: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();
    static OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn tramp() {
        // Room for the unhandled-exception filter to write its lines after a stack overflow
        // (deep DOM recursion); without it the process just vanishes.
        let mut room: u32 = 128 << 10;
        // Safety: sets this thread's guarantee; `room` is a live in/out parameter.
        unsafe { SetThreadStackGuarantee(&mut room) };
        let f = *F.get().expect("page thread fn");
        OK.store(std::panic::catch_unwind(|| early(f)).is_ok(), std::sync::atomic::Ordering::SeqCst);
    }
    let lo = PAGE_STACK;
    // Committed at the start; the guard page sits right below.
    const INIT: usize = 256 << 10;
    let low = lo + SIZE - INIT;
    // Safety: reserve and commit fresh memory at a fixed address nothing else uses; a taken
    // address makes VirtualAlloc fail (null), never clobber.
    let mapped = unsafe {
        !VirtualAlloc((lo - GUARD) as _, SIZE + GUARD, MEM_RESERVE, PAGE_NOACCESS).is_null() && !VirtualAlloc(low as _, INIT, MEM_COMMIT, PAGE_READWRITE).is_null()
            && !VirtualAlloc((low - 4096) as _, 4096, MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD).is_null()
    };
    if !mapped {
        return std::panic::catch_unwind(|| early(f)).is_ok();
    }
    let _ = F.set(f);
    // Safety: the handler only reads the exception and writes log lines.
    unsafe { AddVectoredExceptionHandler(0, log_page_fault) };
    let hi = lo + SIZE;
    let top = hi - 64; // 16-aligned, with room for the callee's shadow space
    // Safety: switches rsp to our stack (committed top, guard below) and the TIB bounds (gs:[8] StackBase,
    // gs:[0x10] StackLimit, TEB+0x1478 DeallocationStack) to match, calls `tramp`, and
    // restores all four from callee-saved registers. `tramp` never unwinds (catch_unwind).
    unsafe {
        std::arch::asm!(
            "mov r12, rsp",
            "mov r13, gs:[0x8]",
            "mov r14, gs:[0x10]",
            "mov r15, gs:[0x1478]",
            "mov gs:[0x8], {hi}",
            "mov gs:[0x10], {lo}",
            "mov gs:[0x1478], {dealloc}",
            "mov rsp, {top}",
            "call {f}",
            "mov rsp, r12",
            "mov gs:[0x8], r13",
            "mov gs:[0x10], r14",
            "mov gs:[0x1478], r15",
            hi = in(reg) hi,
            lo = in(reg) low,
            dealloc = in(reg) lo - GUARD,
            top = in(reg) top,
            f = in(reg) tramp as extern "C" fn(),
            out("r12") _, out("r13") _, out("r14") _, out("r15") _,
            clobber_abi("C"),
        );
    }
    OK.load(std::sync::atomic::Ordering::SeqCst)
}

/// Flags every binary understands, before its own `run`. `--write-smlayout`: parse the linker
/// map and write the SpiderMonkey statics layout cache, for scripts/embed-smlayout.py.
fn early(f: fn()) {
    if std::env::var("SARKO_ARENA_DECOMMIT").as_deref() == Ok("0") {
        crate::arena::set_decommit(false); // A/B: freed large blocks stay committed
    }
    if std::env::args().nth(1).as_deref() == Some("--write-smlayout") {
        crate::js_sm::prewarm();
        std::process::exit(0);
    }
    f()
}

/// Linux: see above.
#[cfg(target_os = "linux")]
pub fn on_page_thread(f: fn()) -> bool {
    const SIZE: usize = 32 << 20;
    extern "C" fn start(arg: *mut libc::c_void) -> *mut libc::c_void {
        // Safety: `arg` is the `fn()` passed to pthread_create below.
        let f: fn() = unsafe { std::mem::transmute(arg) };
        std::panic::catch_unwind(|| early(f)).is_ok() as usize as *mut libc::c_void
    }
    // Safety: maps fresh memory at an address nothing else uses (NOREPLACE fails rather
    // than clobber), then hands it to a thread we join before returning.
    unsafe {
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_STACK | libc::MAP_FIXED_NOREPLACE;
        let p = libc::mmap(PAGE_STACK as _, SIZE, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0);
        assert!(p as usize == PAGE_STACK, "page thread stack at {PAGE_STACK:#x}: {}", std::io::Error::last_os_error());
        libc::mprotect(p, 4096, libc::PROT_NONE); // guard page
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        libc::pthread_attr_init(&mut attr);
        libc::pthread_attr_setstack(&mut attr, p, SIZE);
        let mut t: libc::pthread_t = 0;
        assert_eq!(libc::pthread_create(&mut t, &attr, start, f as *mut libc::c_void), 0, "page thread");
        let mut ret = std::ptr::null_mut();
        libc::pthread_join(t, &mut ret);
        ret as usize == 1
    }
}

/// Report the primary monitor (size and work area, physical pixels) to the engine for
/// `window.screen` and `device-width` media queries (blitz_dom::SARKO_SCREEN). Called by the
/// windowed apps; sandboxed content processes must not (user32 under win32k lockdown) and use
/// the viewport instead.
#[cfg(windows)]
pub fn report_screen() {
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
    // Safety: plain user32 queries into a local, correctly sized MONITORINFO.
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if mon.is_null() || GetMonitorInfoW(mon, &mut mi) == 0 {
            return;
        }
        let (m, w) = (mi.rcMonitor, mi.rcWork);
        for (slot, v) in blitz_dom::SARKO_SCREEN.iter().zip([m.right - m.left, m.bottom - m.top, w.right - w.left, w.bottom - w.top]) {
            slot.store(v.max(0) as u32, Relaxed);
        }
    }
}

#[cfg(not(windows))]
pub fn report_screen() {}

/// Load address of the exe image (snapshots need its linked base in every process).
#[cfg(windows)]
pub fn exe_base() -> usize {
    // Safety: the exe's own module handle.
    unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize }
}

/// Load address of the exe image (snapshots need its linked base in every process).
#[cfg(unix)]
pub fn exe_base() -> usize {
    unsafe extern "C" {
        static __executable_start: u8;
    }
    &raw const __executable_start as usize
}

/// browser.exe and sarko_content.exe are GUI-subsystem exes in release builds: started from
/// Explorer or a shortcut they open no console window. Started from a terminal they attach to
/// its console so stdout and stderr still show there. Handles the parent already gave us
/// (`> file 2>&1`, pipes of scripts and of selftest parents) are kept as they are.
#[cfg(windows)]
pub fn attach_console() {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    // SAFETY: plain Win32 calls on this process's standard handles; the console handle is
    // process-lifetime and never closed.
    unsafe {
        let missing = |id| {
            let h = GetStdHandle(id);
            h.is_null() || h == INVALID_HANDLE_VALUE
        };
        let ids = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
        if !ids.iter().any(|&id| missing(id)) || AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        let name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
        let con = CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
        if con == INVALID_HANDLE_VALUE {
            return;
        }
        for id in ids {
            if missing(id) {
                SetStdHandle(id, con);
            }
        }
    }
}

#[cfg(not(windows))]
pub fn attach_console() {}

/// Milliseconds since this process was created (the OS creation time, so exe loading and
/// static initialisation count too): startup timings in the log and telemetry.
pub fn since_process_start_ms() -> f64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut a, mut b, mut c, mut now) = (z(), z(), z(), z(), z());
        // SAFETY: GetCurrentProcess is a pseudo-handle; all out-pointers outlive the calls.
        unsafe {
            GetProcessTimes(GetCurrentProcess(), &mut created, &mut a, &mut b, &mut c);
            GetSystemTimeAsFileTime(&mut now);
        }
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 10_000.0;
        t(now) - t(created)
    }
    #[cfg(not(windows))]
    {
        static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        T0.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0
    }
}
