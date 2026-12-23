//! Per-user install without an installer program: a release `sarko.exe` started from anywhere
//! else (Downloads, an unzipped folder) copies itself to `%LOCALAPPDATA%\Programs\sarko`,
//! adds Start menu and desktop shortcuts and an "Installed apps" entry (HKCU, no admin), starts
//! the installed copy and exits. Starting a newer download again replaces the installed exe
//! (also while it runs: update::swap_in). `sarko.exe --uninstall` (the Installed apps entry)
//! removes all of it except the profile.
//!
//! Development builds (no update::TAG), test modes, `--portable` and SARKO_PORTABLE=1 run in
//! place. The profile folder (engine::data_dir) does not depend on where the exe is, so
//! installed and portable runs share it.
//! ponytail: Windows only; Linux/macOS run in place until there are packages for them.

#[cfg(windows)]
pub use imp::{run, set_version};

/// Nothing to install outside Windows: run in place.
#[cfg(not(windows))]
pub fn run(_data: &std::path::Path) -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_version(_tag: &str) {}

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\sarko";

    fn install_dir() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("sarko"))
    }

    fn runs_from_install_dir() -> bool {
        let (Ok(me), Some(dir)) = (std::env::current_exe(), install_dir()) else { return false };
        let canon = |p: &Path| p.canonicalize().ok();
        me.parent().and_then(canon).is_some_and(|p| canon(&dir) == Some(p))
    }

    fn message(text: &str, error: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONINFORMATION, MessageBoxW};
        let msg: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let title: Vec<u16> = "sarko".encode_utf16().chain([0]).collect();
        // SAFETY: both strings are NUL-terminated UTF-16 and outlive the call.
        unsafe { MessageBoxW(std::ptr::null_mut(), msg.as_ptr(), title.as_ptr(), if error { MB_ICONERROR } else { MB_ICONINFORMATION }) };
    }

    fn hidden(cmd: &mut Command) -> Result<(), String> {
        let out = cmd.creation_flags(CREATE_NO_WINDOW).output().map_err(|e| e.to_string())?;
        if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
    }

    /// Single-quoted PowerShell string.
    fn ps(s: &Path) -> String {
        format!("'{}'", s.display().to_string().replace('\'', "''"))
    }

    fn shortcut_paths() -> Vec<PathBuf> {
        let mut v = Vec::new();
        if let Some(a) = std::env::var_os("APPDATA") {
            v.push(PathBuf::from(a).join(r"Microsoft\Windows\Start Menu\Programs\sarko.lnk"));
        }
        if let Some(u) = std::env::var_os("USERPROFILE") {
            v.push(PathBuf::from(u).join(r"Desktop\sarko.lnk"));
        }
        v
    }

    fn shortcuts(exe: &Path, dir: &Path) -> Result<(), String> {
        let mut script = String::from("$w = New-Object -ComObject WScript.Shell; ");
        for lnk in shortcut_paths() {
            // CreateShortcut fails when the folder is missing (a new profile's Start Menu).
            if let Some(d) = lnk.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            script +=&format!("$s = $w.CreateShortcut({}); $s.TargetPath = {}; $s.WorkingDirectory = {}; $s.Description = 'sarko browser'; $s.Save(); ", ps(&lnk), ps(exe), ps(dir));
        }
        hidden(Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]))
    }

    fn register(exe: &Path, dir: &Path) -> Result<(), String> {
        let exe_s = exe.display().to_string();
        let values = [
            ("DisplayName", "REG_SZ", "sarko".to_string()),
            ("DisplayVersion", "REG_SZ", crate::update::version().to_string()),
            ("Publisher", "REG_SZ", "sarko".to_string()),
            ("DisplayIcon", "REG_SZ", exe_s.clone()),
            ("InstallLocation", "REG_SZ", dir.display().to_string()),
            ("UninstallString", "REG_SZ", format!("\"{exe_s}\" --uninstall")),
            ("NoModify", "REG_DWORD", "1".to_string()),
            ("NoRepair", "REG_DWORD", "1".to_string()),
        ];
        for (name, kind, data) in values {
            hidden(Command::new("reg").args(["add", UNINSTALL_KEY, "/v", name, "/t", kind, "/d", &data, "/f"]))?;
        }
        Ok(())
    }

    fn install(from: &Path, dir: &Path) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let exe = dir.join("sarko.exe");
        let new = dir.join("sarko.exe.new");
        std::fs::copy(from, &new).map_err(|e| format!("copy to {}: {e}", dir.display()))?;
        crate::update::swap_in(&new, &exe).map_err(|e| format!("replace {}: {e}", exe.display()))?;
        // Shortcuts and the Installed apps entry are conveniences: sarko still runs without them.
        if let Err(e) = shortcuts(&exe, dir) {
            log::warn!(target: "update", "install: shortcuts: {e}");
        }
        if let Err(e) = register(&exe, dir) {
            log::warn!(target: "update", "install: Installed apps entry: {e}");
        }
        Ok(exe)
    }

    fn uninstall(data: &Path) {
        for lnk in shortcut_paths() {
            let _ = std::fs::remove_file(lnk);
        }
        let _ = hidden(Command::new("reg").args(["delete", UNINSTALL_KEY, "/f"]));
        if let Some(dir) = install_dir().filter(|d| d.join("sarko.exe").exists()) {
            // This exe is one of the files: a detached cmd removes the folder once it exited.
            let _ = Command::new("cmd").raw_arg(format!("/c ping -n 4 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display())).creation_flags(CREATE_NO_WINDOW).spawn();
        }
        message(&format!("sarko was removed.\n\nYour browsing data (tabs, logins, history) is kept in\n{}\nDelete that folder to remove it too.", data.display()), false);
    }

    /// After a self-update of the installed copy: the Installed apps entry shows the new tag.
    pub fn set_version(tag: &str) {
        if runs_from_install_dir() && let Err(e) = hidden(Command::new("reg").args(["add", UNINSTALL_KEY, "/v", "DisplayVersion", "/t", "REG_SZ", "/d", tag, "/f"])) {
            log::warn!(target: "update", "Installed apps version: {e}");
        }
    }

    /// Before the profile is locked: install or uninstall when that is what this start is for.
    /// True when the process should exit now (the installed copy was started, or uninstalled).
    pub fn run(data: &Path) -> bool {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|a| a == "--uninstall") {
            uninstall(data);
            return true;
        }
        if crate::update::TAG.is_none() || args.iter().any(|a| a == "--portable") || std::env::var("SARKO_PORTABLE").as_deref() == Ok("1") {
            return false;
        }
        let (Ok(me), Some(dir)) = (std::env::current_exe(), install_dir()) else { return false };
        if runs_from_install_dir() {
            return false;
        }
        match install(&me, &dir) {
            Ok(exe) => match Command::new(&exe).args(&args).current_dir(&dir).spawn() {
                Ok(_) => true,
                Err(e) => {
                    message(&format!("sarko was installed to {} but did not start: {e}", dir.display()), true);
                    true
                }
            },
            Err(e) => {
                log::error!(target: "update", "install failed: {e}");
                message(&format!("sarko could not install itself ({e}).\nIt runs from this folder instead."), true);
                false
            }
        }
    }
}
