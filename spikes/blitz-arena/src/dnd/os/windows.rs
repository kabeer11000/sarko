//! OLE drag and drop with other applications on Windows (outside every arena: COM objects on
//! the system heap, rebuilt by registering again).
//!
//! Drops in: an `IDropTarget` on the browser window.
//!
//! OLE calls it on the window's thread while the message loop runs (inside minifb's update),
//! where the App is not reachable: the callbacks read what the drag carries (CF_HDROP file
//! paths, CF_UNICODETEXT) and queue `OsEvent`s that `dnd::os_tick` replays through the page
//! on the next frame. The effect reported back to the source is the page's operation at the
//! last processed dragover (one frame behind, as in Chromium's async renderer replies).
//!
//! Drags out: a page drag whose pointer leaves the window becomes an OLE drag (`drag_out`:
//! DoDragDrop with a shell data object carrying CF_UNICODETEXT and, for links,
//! UniformResourceLocatorW). DoDragDrop is modal until the drop; our own drop target only
//! queues while it runs, so dropping back on this window gives "none".

use super::{OS_OP, OsEvent, Out, os_push};
use crate::input::Mods;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use windows::Win32::Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HGLOBAL, HWND, POINTL, S_OK};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{DROPEFFECT, DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::SHCreateDataObject;
use windows_core::{BOOL, HRESULT, Ref, implement};

/// Runs `drag_out` on the window's thread, where that is not the engine's (the browser sets it).
pub static VIA_WINDOW_THREAD: std::sync::OnceLock<fn(&Out) -> u8> = std::sync::OnceLock::new();
/// The browser window (0 until `register`).
static HWND_: AtomicUsize = AtomicUsize::new(0);

const CF_UNICODETEXT: u16 = 13;
const CF_HDROP: u16 = 15;

/// Make `hwnd` (the browser window) accept drops. Call once, on the window's thread.
pub fn register(hwnd: usize) {
    // SAFETY: plain OLE calls on the window's thread; OLE keeps its own reference to the target.
    if !ole_init() {
        return;
    }
    unsafe {
        HWND_.store(hwnd, Relaxed);
        let target: IDropTarget = Target { hwnd }.into();
        if let Err(e) = RegisterDragDrop(HWND(hwnd as *mut _), &target) {
            log::warn!(target: "dnd", "RegisterDragDrop failed ({e})");
        }
    }
}

/// OLE on this thread (once is enough; repeats are counted by OLE). False if it is unavailable.
pub fn ole_init() -> bool {
    // SAFETY: plain OLE call on the calling thread.
    match unsafe { OleInitialize(None) } {
        Ok(()) => true,
        Err(e) => {
            // RPC_E_CHANGED_MODE: the thread joined the multithreaded apartment first.
            log::warn!(target: "dnd", "OleInitialize failed ({e}); drag and drop with other applications is off");
            false
        }
    }
}

#[implement(IDropTarget)]
struct Target {
    hwnd: usize,
}

impl Target {
    /// Screen point to client device pixels.
    fn client(&self, pt: &POINTL) -> (f32, f32) {
        let mut p = windows_sys::Win32::Foundation::POINT { x: pt.x, y: pt.y };
        // SAFETY: hwnd is the live window OLE calls us for.
        unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(self.hwnd as _, &mut p) };
        (p.x as f32, p.y as f32)
    }
}

fn mods(k: MODIFIERKEYS_FLAGS) -> Mods {
    Mods { ctrl: k.0 & MK_CONTROL.0 != 0, shift: k.0 & MK_SHIFT.0 != 0, alt: k.0 & 0x20 != 0 } // MK_ALT
}

/// The page's operation, limited to what the source allows (`effect` holds its allowed set).
fn report(effect: *mut DROPEFFECT) {
    let op = match OS_OP.load(Relaxed) {
        1 => 1u32, // DROPEFFECT_COPY
        2 => 2,    // DROPEFFECT_MOVE
        3 => 4,    // DROPEFFECT_LINK
        _ => 0,
    };
    if !effect.is_null() {
        // SAFETY: OLE passes a valid in/out pointer.
        unsafe { (*effect).0 &= op };
    }
}

/// The bytes of clipboard format `cf` in an HGLOBAL, if the data object has it.
fn global(obj: &IDataObject, cf: u16) -> Option<Vec<u8>> {
    let fmt = FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    // SAFETY: GetData hands us a medium we own and release; the HGLOBAL is locked while read.
    unsafe {
        let mut m = obj.GetData(&fmt).ok()?;
        let h = m.u.hGlobal.0;
        let p = windows_sys::Win32::System::Memory::GlobalLock(h) as *const u8;
        let out = (!p.is_null()).then(|| std::slice::from_raw_parts(p, windows_sys::Win32::System::Memory::GlobalSize(h)).to_vec());
        if !p.is_null() {
            windows_sys::Win32::System::Memory::GlobalUnlock(h);
        }
        ReleaseStgMedium(&mut m);
        out
    }
}

fn wide(b: &[u8]) -> Vec<u16> {
    b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

/// CF_HDROP: a DROPFILES header (offset of the list at 0, wide flag at 16), then
/// NUL-separated paths ending in an empty one.
fn files(obj: &IDataObject) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let Some(b) = global(obj, CF_HDROP).filter(|b| b.len() >= 20) else { return Vec::new() };
    let off = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    let is_wide = u32::from_le_bytes([b[16], b[17], b[18], b[19]]) != 0;
    let list = b.get(off..).unwrap_or_default();
    let names: Vec<PathBuf> = if is_wide {
        wide(list).split(|&c| c == 0).take_while(|s| !s.is_empty()).map(|s| PathBuf::from(std::ffi::OsString::from_wide(s))).collect()
    } else {
        list.split(|&c| c == 0).take_while(|s| !s.is_empty()).map(|s| PathBuf::from(String::from_utf8_lossy(s).into_owned())).collect()
    };
    names.into_iter().filter(|p| p.is_file()).collect()
}

fn text(obj: &IDataObject) -> Option<String> {
    let w = wide(&global(obj, CF_UNICODETEXT)?);
    let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    Some(String::from_utf16_lossy(&w[..n]).replace("\r\n", "\n"))
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, pdataobj: Ref<IDataObject>, grfkeystate: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let obj = pdataobj.ok()?;
        let (x, y) = self.client(pt);
        OS_OP.store(0, Relaxed);
        os_push(OsEvent::Enter { files: files(obj), text: text(obj), x, y, mods: mods(grfkeystate) });
        report(pdweffect);
        Ok(())
    }

    fn DragOver(&self, grfkeystate: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let (x, y) = self.client(pt);
        os_push(OsEvent::Over { x, y, mods: mods(grfkeystate) });
        report(pdweffect);
        Ok(())
    }

    fn DragLeave(&self) -> windows_core::Result<()> {
        os_push(OsEvent::Leave);
        Ok(())
    }

    fn Drop(&self, _pdataobj: Ref<IDataObject>, grfkeystate: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let (x, y) = self.client(pt);
        os_push(OsEvent::Drop { x, y, mods: mods(grfkeystate) });
        report(pdweffect);
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// Drags out.

/// Whether the cursor is outside the browser window's client area (false without a window).
pub fn cursor_outside() -> bool {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos};
    let hwnd = HWND_.load(Relaxed);
    if hwnd == 0 {
        return false;
    }
    let (mut p, mut r) = (POINT { x: 0, y: 0 }, RECT { left: 0, top: 0, right: 0, bottom: 0 });
    // SAFETY: plain Win32 queries on our live window.
    unsafe {
        if GetCursorPos(&mut p) == 0 || GetClientRect(hwnd as _, &mut r) == 0 {
            return false;
        }
        windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd as _, &mut p);
    }
    p.x < r.left || p.y < r.top || p.x >= r.right || p.y >= r.bottom
}

/// A shell data object with what a page drag offers: CF_UNICODETEXT and UniformResourceLocatorW.
pub fn data_object(out: &Out) -> Option<IDataObject> {
    // SAFETY: SHCreateDataObject returns an owned object; SetData takes ownership of each
    // HGLOBAL (fRelease = true), which is only written while locked.
    unsafe {
        let obj: IDataObject = SHCreateDataObject(None, None, None::<&IDataObject>).ok()?;
        let put = |cf: u16, s: &str| {
            use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
            let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
            let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
            let p = if h.is_null() { std::ptr::null_mut() } else { GlobalLock(h) as *mut u16 };
            if p.is_null() {
                return;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            GlobalUnlock(h);
            let fmt = FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
            let med = STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: HGLOBAL(h) }, pUnkForRelease: std::mem::ManuallyDrop::new(None) };
            let _ = obj.SetData(&fmt, &med, true);
        };
        if let Some(t) = out.text.as_deref() {
            put(CF_UNICODETEXT, &t.replace('\n', "\r\n"));
        }
        if let Some(u) = out.url.as_deref() {
            let name: Vec<u16> = "UniformResourceLocatorW".encode_utf16().chain(Some(0)).collect();
            let cf = windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(name.as_ptr());
            if cf != 0 {
                put(cf as u16, u);
            }
        }
        Some(obj)
    }
}

/// CF_UNICODETEXT of a data object (selftest round trip).
pub fn text_of(obj: &IDataObject) -> Option<String> {
    text(obj)
}

#[implement(IDropSource)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if grfkeystate.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Hand a page drag that left the window to the OS; returns when it is dropped or cancelled
/// with the operation the target performed (0 none, 1 copy, 2 move, 3 link).
pub fn drag_out(out: &Out) -> u8 {
    // DoDragDrop captures the mouse, so it runs on the window's thread.
    if let Some(via) = VIA_WINDOW_THREAD.get() {
        // SAFETY: plain queries; a zero handle gives thread 0.
        let window = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(HWND_.load(Relaxed) as _, std::ptr::null_mut()) };
        if window != 0 && window != unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() } {
            return via(out);
        }
    }
    let Some(obj) = data_object(out) else { return 0 };
    let src: IDropSource = Source.into();
    let mut eff = DROPEFFECT(0);
    // SAFETY: both objects live across the modal call.
    let hr = unsafe { DoDragDrop(&obj, &src, DROPEFFECT(out.allowed as u32), &mut eff) };
    if hr != DRAGDROP_S_DROP {
        return 0;
    }
    match eff.0 & out.allowed as u32 {
        e if e & 2 != 0 => 2,
        e if e & 1 != 0 => 1,
        e if e & 4 != 0 => 3,
        _ => 0,
    }
}
