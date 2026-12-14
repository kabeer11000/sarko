//! Drops from other applications on Windows: an OLE `IDropTarget` on the browser window
//! (outside every arena: a COM object on the system heap, rebuilt by registering again).
//!
//! OLE calls it on the window's thread while the message loop runs (inside minifb's update),
//! where the App is not reachable: the callbacks read what the drag carries (CF_HDROP file
//! paths, CF_UNICODETEXT) and queue `OsEvent`s that `dnd::os_tick` replays through the page
//! on the next frame. The effect reported back to the source is the page's operation at the
//! last processed dragover (one frame behind, as in Chromium's async renderer replies).
//! ponytail: drop target only; dragging out of the page to other applications (IDropSource
//! with DoDragDrop) is not done.

use super::{OS_OP, OsEvent, os_push};
use crate::input::Mods;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{DROPEFFECT, IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows_core::{Ref, implement};

const CF_UNICODETEXT: u16 = 13;
const CF_HDROP: u16 = 15;

/// Make `hwnd` (the browser window) accept drops. Call once, on the window's thread.
pub fn register(hwnd: usize) {
    // SAFETY: plain OLE calls on the window's thread; OLE keeps its own reference to the target.
    unsafe {
        if let Err(e) = OleInitialize(None) {
            // RPC_E_CHANGED_MODE: the thread joined the multithreaded apartment first.
            eprintln!("dnd: OleInitialize failed ({e}); drops from other applications are off");
            return;
        }
        let target: IDropTarget = Target { hwnd }.into();
        if let Err(e) = RegisterDragDrop(HWND(hwnd as *mut _), &target) {
            eprintln!("dnd: RegisterDragDrop failed ({e})");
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
