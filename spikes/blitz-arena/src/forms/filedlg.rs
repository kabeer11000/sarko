//! The native "open file" dialog for <input type=file> (Windows IFileOpenDialog). Runs on its
//! own STA thread so the browser keeps painting; never touches an arena (COM objects and
//! paths live on the system heap, bytes are copied into the tab later by forms::tick).
//! ponytail: no `accept` filter and no owner window (the dialog is a top-level window);
//! pass the shell's HWND and COMDLG_FILTERSPEC from `accept` when the browser needs them.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

/// Start the dialog; the receiver yields the chosen paths (empty when cancelled).
pub fn open(multiple: bool) -> Receiver<Vec<PathBuf>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(pick(multiple));
    });
    rx
}

#[cfg(windows)]
fn pick(multiple: bool) -> Vec<PathBuf> {
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};
    let mut out = Vec::new();
    // SAFETY: plain COM calls on this thread's own STA; every returned PWSTR is freed with
    // CoTaskMemFree as the API requires.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut run = || -> windows::core::Result<()> {
            let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let mut opts = dlg.GetOptions()? | FOS_FORCEFILESYSTEM;
            if multiple {
                opts |= FOS_ALLOWMULTISELECT;
            }
            dlg.SetOptions(opts)?;
            dlg.Show(None)?; // Err when cancelled
            let items = dlg.GetResults()?;
            for i in 0..items.GetCount()? {
                let p = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                if let Ok(s) = p.to_string() {
                    out.push(PathBuf::from(s));
                }
                CoTaskMemFree(Some(p.0 as *const _));
            }
            Ok(())
        };
        let _ = run();
        if init.is_ok() {
            CoUninitialize();
        }
    }
    out
}

#[cfg(not(windows))]
fn pick(_: bool) -> Vec<PathBuf> {
    Vec::new()
}
