//! Script cache: every new document evaluates the same ~450 KB of boot scripts
//! (jsdom::ensure_ctx), and a reload runs the same page scripts again. The first time, a
//! script is compiled to a stencil whose XDR encoding (JS::EncodeStencil) is kept on the
//! system heap, keyed by name and source hash; later documents of this process decode it
//! (JS::DecodeStencil) instead of parsing. Boot scripts from 4 KB, page scripts from 16 KB
//! (encoding costs a little on the first load). Decoding copies
//! (borrowBuffer off), so the stencil, its ScriptSource (the source text is kept: lazy inner
//! functions are compiled from it on first call) and the scripts live in the tab's arena
//! like parsed ones: nothing in an arena points at the cache, and a revived tab never needs
//! it. The XDR header carries SpiderMonkey's build id; a mismatch fails the decode, which
//! falls back to a parse. Numbers: tasks/boot-fast.md.

use super::*;
use mozjs::jsapi::JS::{FrontendContext, Stencil, TranscodeResult};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;

/// Smallest boot script / page script worth a cache entry.
const MIN_BOOT: usize = 4 << 10;
const MIN_PAGE: usize = 16 << 10;
/// XDR bytes kept per process. ponytail: dropped all at once when full; LRU if pages churn it.
const CAP: usize = 64 << 20;

/// `mozilla::Vector<uint8_t, 0, MallocAllocPolicy>` (JS::TranscodeBuffer). Empty state:
/// begin = `sizeof(T)` (Vector.h CRAndStorage<0>::storage), no capacity. The trailing word is
/// DEBUG builds' mReserved; release SpiderMonkey ignores it.
#[repr(C)]
struct TranscodeBuffer {
    begin: *mut u8,
    len: usize,
    cap: usize,
    reserved: usize,
}

unsafe extern "C" {
    // Not in mozjs_sys's bindings (bindgen blocklist: TranscodeBuffer is a template).
    #[cfg_attr(
        windows,
        link_name = "?EncodeStencil@JS@@YA?AW4TranscodeResult@1@PEAVFrontendContext@js@@PEAUInitialStencilAndDelazifications@frontend@4@AEAV?$Vector@E$0A@VMallocAllocPolicy@mozilla@@@mozilla@@@Z"
    )]
    #[cfg_attr(not(windows), link_name = "_ZN2JS13EncodeStencilEPN2js15FrontendContextEPNS0_8frontend32InitialStencilAndDelazificationsERN7mozilla6VectorIhLm0ENS6_17MallocAllocPolicyEEE")]
    fn encode_stencil(fc: *mut FrontendContext, stencil: *mut Stencil, buf: *mut TranscodeBuffer) -> TranscodeResult;
}

struct Cache {
    /// Name + source hash -> XDR bytes.
    map: HashMap<u64, Box<[u8]>>,
    bytes: usize,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// Bytes of XDR held by the cache (diagnostics).
pub(super) fn bytes() -> usize {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |c| c.bytes)
}

fn key(src: &str, file: &str) -> u64 {
    // DefaultHasher::new is SipHash with fixed keys: no allocation, no process-random seed.
    let mut h = std::hash::DefaultHasher::new();
    file.hash(&mut h);
    src.hash(&mut h);
    h.finish()
}

/// Evaluate a script through the cache; None when it does not apply (small script) or
/// failed before running anything (caller parses as usual). Some(ok) once the script ran.
pub(super) unsafe fn eval(cx: *mut JSContext, src: &str, file: &str) -> Option<bool> {
    let min = if file.starts_with("sarko:") { MIN_BOOT } else { MIN_PAGE };
    if src.len() < min || !crate::boot::cache_on("st") {
        return None;
    }
    let k = key(src, file);
    unsafe {
        let opts = CompileOptionsWrapper::new(&wrap(cx), cstr(file), 1);
        // The lock is held while decoding from the entry (no allocation, no page code).
        let decoded = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|c| c.map.get(&k)).map(|b| decode(cx, b));
        let stencil = match decoded {
            Some(s) => s?,
            None => compile(cx, opts.ptr, src, k)?,
        };
        let ro = &(*opts.ptr)._base;
        let iopts = mozjs::jsapi::JS::InstantiateOptions {
            skipFilenameValidation: ro.skipFilenameValidation_,
            hideScriptFromDebugger: ro.hideScriptFromDebugger_,
            deferDebugMetadata: ro.deferDebugMetadata_,
            eagerDelazificationStrategy_: ro.eagerDelazificationStrategy_,
            eagerBaselineStrategy_: ro.eagerBaselineStrategy_,
        };
        rooted!(in(cx) let script = mozjs::jsapi::InstantiateGlobalStencil(cx, &iopts, stencil, null_mut()));
        mozjs::jsapi::StencilRelease(stencil);
        if script.get().is_null() {
            return Some(false);
        }
        rooted!(in(cx) let mut rval = UndefinedValue());
        Some(mozjs::jsapi::JS_ExecuteScript(cx, script.handle().into(), rval.handle_mut().into()))
    }
}

unsafe fn decode(cx: *mut JSContext, bytes: &[u8]) -> Option<*mut Stencil> {
    // Safety: plain data options (no introducer), the range covers `bytes`, which outlive
    // the call; decoding copies everything it keeps (borrowBuffer off).
    unsafe {
        let opts: mozjs::jsapi::JS::ReadOnlyDecodeOptions = std::mem::zeroed();
        let start = bytes.as_ptr() as *mut u8;
        let range = mozjs::jsapi::JS::TranscodeRange {
            _phantom_0: Default::default(),
            mStart: mozjs::jsapi::mozilla::RangedPtr { _phantom_0: Default::default(), mPtr: start },
            mEnd: mozjs::jsapi::mozilla::RangedPtr { _phantom_0: Default::default(), mPtr: start.add(bytes.len()) },
        };
        let mut out: *mut Stencil = null_mut();
        let r = mozjs::jsapi::DecodeStencil(cx, &opts, &range, &mut out);
        if r != TranscodeResult::Ok || out.is_null() {
            mozjs::jsapi::JS_ClearPendingException(cx);
            return None;
        }
        Some(out)
    }
}

/// Parse to a stencil (as Evaluate would) and keep its encoding for the next documents.
unsafe fn compile(cx: *mut JSContext, opts: *const mozjs::jsapi::JS::ReadOnlyCompileOptions, src: &str, k: u64) -> Option<*mut Stencil> {
    unsafe {
        let fc = mozjs::jsapi::JS::NewFrontendContext(std::ptr::null());
        if fc.is_null() {
            return None;
        }
        // The page thread's quota for the engine (js_sm::new_context), from here.
        mozjs::jsapi::JS::SetNativeStackQuota(fc, mozjs::jsapi::JS::ThreadStackQuotaForSize(8 << 20));
        let owning = mozjs::glue::OwningCompileOptions_for_fc(fc, opts);
        let mut source = transform_str_to_source_text(src);
        let mut out = std::mem::MaybeUninit::<mozjs::jsapi::already_AddRefed<Stencil>>::uninit();
        let stencil = if owning.is_null() {
            null_mut()
        } else {
            mozjs::glue::CompileGlobalScriptToStencil_C(fc, &(*owning)._base, &mut source, out.as_mut_ptr());
            out.assume_init().mRawPtr
        };
        if !stencil.is_null() {
            let mut buf = TranscodeBuffer { begin: std::mem::size_of::<u8>() as *mut u8, len: 0, cap: 0, reserved: 0 };
            if encode_stencil(fc, stencil, &mut buf) == TranscodeResult::Ok && buf.len > 0 {
                let bytes = std::slice::from_raw_parts(buf.begin, buf.len);
                arena::outside(|| {
                    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    let c = g.get_or_insert_with(|| Cache { map: HashMap::new(), bytes: 0 });
                    if c.bytes + bytes.len() > CAP {
                        c.map.clear();
                        c.bytes = 0;
                    }
                    c.bytes += bytes.len();
                    c.map.insert(k, bytes.into());
                });
            }
            if buf.cap > 0 {
                // The vector's buffer came from SpiderMonkey's malloc (hooked: this arena).
                mozjs::jsapi::JS_free(cx, buf.begin as *mut c_void);
            }
        }
        if !owning.is_null() {
            mozjs::jsapi::DeleteOwningCompileOptions(owning);
        }
        // Parse errors: nothing ran; the caller's Evaluate reports them as usual.
        mozjs::jsapi::JS::DestroyFrontendContext(fc);
        if stencil.is_null() { None } else { Some(stencil) }
    }
}
