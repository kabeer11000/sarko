//! Linux half of statics.rs. The exe is linked with `-Map` (spikes/blitz-arena/build.rs);
//! the map lists every input section with its address, size and object file. SpiderMonkey's
//! state is the input sections of mozjs objects placed in the writable output sections
//! (.data, .bss) and the TLS template (.tdata, .tbss; built with -fdata-sections, so one
//! variable per section). Addresses are link-time constants (non-PIE exe). A TLS address in
//! the map is an offset from the PT_TLS segment start; the calling thread's copy of that
//! segment comes from `dl_iterate_phdr` (`dlpi_tls_data`).
//!
//! Map format: mold's (run.sh and the release build link with mold). Columns: VMA (0x hex,
//! 18 wide), size and align (decimal, 11 and 6 wide), then the output section name, an input
//! section `<file>(<member>):(<name>)` or a symbol, indented by 1, 9 and 17 spaces.
// ponytail: mold maps only; a GNU ld map ("No SpiderMonkey sections") needs its own parser.

use super::{is_sm, map_path, Layout, Range};

/// Output sections whose mozjs input sections form the world.
const WORLD: [&str; 4] = [".data", ".bss", ".tdata", ".tbss"];

/// Process state inside mozjs objects, not engine state: never saved or loaded with a world,
/// so the live process's values stay (the world audit found each of these holding a libc or
/// libstdc++ address, which moves per exec):
/// - wasm trap handlers: installed once per process with sigaction (the install state says so
///   for every later world); the previous handlers hold libc's signal restorer.
/// - mozglue's environment interposers (getenv/setenv for the whole process): a mutex and
///   libc functions found with dlsym.
/// - `DW.ref.*`: the C++ personality routine's address, relocated at load time.
/// - ICU's caches of the POSIX locale and time zone (putil.cpp): getenv/setlocale/tzname
///   results, i.e. environment strings on the initial stack or libc memory.
const PROCESS: [&str; 9] = [
    "sPrevSEGVHandler",
    "sPrevWasmTrapHandler",
    "sPrevSIGBUSHandler",
    "sEagerInstallState",
    "sLazyInstallState",
    ".DW.ref.",
    "(Unified_cpp_mozglue_interposers",
    "uprv_getPOSIXIDFor",
    "gTimeZoneBufferPtr",
];

/// The exe file's modification time (ns) and size: a new link changes them. (An ELF has no
/// link timestamp; the anchor address in the cache is checked as well.)
/// Non-PIE exe: map addresses are runtime addresses (offsets from 0).
pub(super) fn image_base() -> usize {
    0
}

pub(super) fn image_key() -> (u64, u64) {
    let m = std::env::current_exe().and_then(std::fs::metadata);
    let mtime = m.as_ref().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    (mtime.map_or(0, |d| d.as_nanos() as u64), m.map_or(0, |m| m.len()))
}

/// Parse the map. `anchor` is (symbol, runtime address) of a SpiderMonkey C symbol, used to
/// reject a map that belongs to another build.
pub(super) fn parse_map(anchor: (&str, usize)) -> Result<Layout, String> {
    use std::io::BufRead;
    let path = map_path().ok_or("no linker map next to the exe (link with -Map, build.rs)")?;
    let file = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let tls_start = tls_segment().ok_or("no PT_TLS segment")?;
    let (mut data, mut tls, mut found) = (Vec::new(), Vec::new(), 0);
    let mut out = String::new();
    for line in std::io::BufReader::with_capacity(1 << 20, file).lines() {
        let Ok(line) = line else { continue };
        let mut t = line.split_ascii_whitespace();
        let (Some(va), Some(size), Some(_align)) = (t.next(), t.next(), t.next()) else { continue };
        let (Some(Ok(va)), Ok(size)) = (va.strip_prefix("0x").map(|v| usize::from_str_radix(v, 16)), size.parse::<usize>()) else { continue };
        let rest = line.get(35..).unwrap_or("");
        let name = rest.trim_start();
        match rest.len() - name.len() {
            1 => out = name.to_string(),
            9 if size > 0 && WORLD.contains(&out.as_str()) => {
                // `<dir>/<archive>(<member>):(<section>)`: owned by the archive or member name.
                let file = name.rsplit_once(":(").map_or(name, |f| f.0);
                let (archive, member) = file.split_once('(').unwrap_or((file, ""));
                let archive = archive.rsplit('/').next().unwrap_or(archive);
                if (is_sm(archive) || is_sm(member)) && !PROCESS.iter().any(|p| name.contains(p)) {
                    let r = Range { addr: va, len: size };
                    if out.starts_with(".t") { tls.push(Range { addr: va - tls_start, ..r }) } else { data.push(r) }
                }
            }
            n if n > 9 && name == anchor.0 => found = va,
            _ => {}
        }
    }
    if found != anchor.1 {
        return Err(format!("{} does not match this exe ({} at {found:#x}, runs at {:#x})", path.display(), anchor.0, anchor.1));
    }
    if data.is_empty() || tls.is_empty() {
        return Err(format!("{}: no SpiderMonkey sections (not a mold map?)", path.display()));
    }
    Ok(Layout { data: merged(data), tls: merged(tls), tls_key: 0 })
}

/// Merge ranges that touch or overlap, in address order.
fn merged(mut v: Vec<Range>) -> Vec<Range> {
    v.sort_by_key(|r| r.addr);
    let mut out: Vec<Range> = Vec::new();
    for r in v {
        match out.last_mut() {
            Some(l) if l.addr + l.len >= r.addr => l.len = l.len.max(r.addr + r.len - l.addr),
            _ => out.push(r),
        }
    }
    out
}

/// (PT_TLS p_vaddr, this thread's copy of it) for the main program.
fn main_tls() -> (usize, usize) {
    unsafe extern "C" fn cb(info: *mut libc::dl_phdr_info, _: usize, data: *mut libc::c_void) -> libc::c_int {
        // Safety: the loader passes a valid info; the first module is the main program.
        unsafe {
            let info = &*info;
            let phdrs = std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize);
            let seg = phdrs.iter().find(|p| p.p_type == libc::PT_TLS).map_or(0, |p| p.p_vaddr as usize);
            *(data as *mut (usize, usize)) = (seg, info.dlpi_tls_data as usize);
        }
        1 // stop after the main program
    }
    let mut r = (0usize, 0usize);
    // Safety: the callback writes only `r`.
    unsafe { libc::dl_iterate_phdr(Some(cb), &mut r as *mut _ as *mut libc::c_void) };
    r
}

fn tls_segment() -> Option<usize> {
    Some(main_tls().0).filter(|&a| a != 0)
}

/// This thread's TLS block of the exe (the start of its PT_TLS copy).
/// The symbol at or below `va` (audit diagnostics). ponytail: not parsed from mold's map yet.
pub(super) fn symbol_at(_va: usize) -> Option<(String, usize)> {
    None
}

pub(super) fn tls_block(_key: usize) -> usize {
    main_tls().1
}

/// Audit: does a world word point at memory that another process would not have at the same
/// address? Everything mapped except the exe image and the pinned regions: heap, stacks,
/// and shared libraries (randomised per exec on Linux, unlike DLLs per boot on Windows).
pub(super) struct Private {
    maps: Vec<(usize, usize, [u8; 4], bool, String)>,
}

impl Private {
    pub(super) fn new() -> Private {
        Private { maps: crate::arena::proc_maps(0, usize::MAX) }
    }

    pub(super) fn check(&mut self, v: usize) -> Option<&'static str> {
        unsafe extern "C" {
            static __executable_start: u8;
            static _end: u8;
        }
        let exe = &raw const __executable_start as usize..&raw const _end as usize;
        // The pinned page-thread stack and font pack lie below the arena slots (common.rs).
        if exe.contains(&v) || (crate::common::PAGE_STACK..crate::arena::BASE).contains(&v) {
            return None;
        }
        let i = self.maps.partition_point(|m| m.1 <= v);
        let (_, _, _, file, path) = self.maps.get(i).filter(|m| m.0 <= v)?;
        Some(match path.as_str() {
            "[stack]" => "stack",
            p if p.starts_with("[v") => "vdso",
            p if *file && (p.ends_with(".so") || p.contains(".so.")) => "shared-library",
            _ if *file => "file",
            _ => "heap",
        })
    }
}
