//! What the content AppContainer may read of the files beside the exe: the exe itself, its
//! SpiderMonkey layout cache and its linker map (js_sm/statics.rs), each granted on the file,
//! only when missing. Never the folder: that would hand every file next to a portable exe
//! (Downloads, or a profile stored beside it) to a compromised page process.

use super::{app_container_sid, sid, sid_string, wide, LocalFree, CREATE_NO_WINDOW};
use std::ffi::c_void;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::Path;

/// FILE_GENERIC_READ, and with FILE_GENERIC_EXECUTE: what icacls stores for R and RX.
const R: u32 = 0x12_0089;
const RX: u32 = 0x12_00A9;
const ALLOW: u8 = 0;
const INHERIT_BOTH: u8 = 0x3; // OBJECT_INHERIT | CONTAINER_INHERIT
const INHERITED: u8 = 0x10;

#[repr(C)]
struct Acl {
    revision: u8,
    sbz1: u8,
    size: u16,
    count: u16,
    sbz2: u16,
}

/// ACCESS_ALLOWED_ACE (and the deny ACE, same layout).
#[repr(C)]
struct Ace {
    kind: u8,
    flags: u8,
    size: u16,
    mask: u32,
    sid_start: u32,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetNamedSecurityInfoW(name: *const u16, kind: u32, info: u32, owner: *mut *mut c_void, group: *mut *mut c_void, dacl: *mut *const Acl, sacl: *mut *const Acl, sd: *mut *mut c_void) -> u32;
    fn GetAce(acl: *const Acl, index: u32, ace: *mut *const Ace) -> i32;
    fn EqualSid(a: *mut c_void, b: *mut c_void) -> i32;
}

/// (ACE flags, mask) of every allow ACE for `who` on `path`. None: no DACL to speak of
/// (exFAT, FAT: everyone may read; nothing to grant or remove).
fn allows(path: &Path, who: *mut c_void) -> Option<Vec<(u8, u32)>> {
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 4;
    let name = wide(&path.to_string_lossy());
    let (mut dacl, mut sd) = (std::ptr::null::<Acl>(), std::ptr::null_mut());
    // Safety: a NUL-terminated name; `dacl` points into `sd`, which is freed after the walk,
    // and every ACE read is one GetAce returned.
    unsafe {
        let n = std::ptr::null_mut();
        if GetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, n, n, &mut dacl, std::ptr::null_mut(), &mut sd) != 0 {
            return None;
        }
        let out = (!dacl.is_null()).then(|| {
            (0..(*dacl).count as u32)
                .filter_map(|i| {
                    let mut ace = std::ptr::null::<Ace>();
                    let ok = GetAce(dacl, i, &mut ace) != 0 && (*ace).kind == ALLOW && EqualSid(std::ptr::addr_of!((*ace).sid_start) as *mut c_void, who) != 0;
                    ok.then(|| ((*ace).flags, (*ace).mask))
                })
                .collect()
        });
        LocalFree(sd);
        out
    }
}

/// The content AppContainer's SID as icacls prints it (selftests).
pub fn app_container_sid_string() -> io::Result<String> {
    let s = app_container_sid()?;
    let text = sid_string(s);
    // Safety: allocated for us, not used after this.
    unsafe { LocalFree(s) };
    Ok(text)
}

fn icacls(path: &Path, verb: &str, arg: &str) -> io::Result<()> {
    // No console window flashing up from a GUI-subsystem parent.
    let out = std::process::Command::new("icacls").creation_flags(CREATE_NO_WINDOW).arg(path).arg(verb).arg(arg).output()?;
    if out.status.success() { Ok(()) } else { Err(io::Error::other(format!("icacls {}: {}", path.display(), String::from_utf8_lossy(&out.stdout).trim()))) }
}

/// Let the content AppContainer run `exe` and read what it needs beside it. NTFS folders
/// outside Program Files do not grant "ALL APPLICATION PACKAGES"; exFAT has no ACLs.
///
/// Earlier builds granted the whole folder, inheritably. That ACE is removed: it is told apart
/// from anything a user or installer set by being exactly what sarko wrote (our own
/// AppContainer SID, explicit, inheritable to files and folders, read and execute).
pub fn grant_app_container(exe: &Path) -> io::Result<()> {
    let ours = app_container_sid()?;
    let text = sid_string(ours);
    let everyone = sid("S-1-15-2-1"); // ALL APPLICATION PACKAGES
    let run = || -> io::Result<()> {
        let beside = [(Some(exe.with_extension("smlayout")), R, "R"), (crate::js_sm::map_for(exe), R, "R")];
        let files: Vec<_> = std::iter::once((Some(exe.to_path_buf()), RX, "RX")).chain(beside).filter_map(|(f, mask, perm)| Some((f?, mask, perm))).collect();
        // The exe's folder, and `deps/` when the linker map is there (cargo builds): first,
        // so a grant inherited from it does not count below.
        for dir in files.iter().filter_map(|f| f.0.parent()).collect::<std::collections::BTreeSet<_>>() {
            let old = allows(dir, ours).unwrap_or_default();
            if old.iter().any(|&(flags, mask)| flags & (INHERIT_BOTH | INHERITED) == INHERIT_BOTH && mask == RX) {
                // Failing must not stop the file grants below.
                match icacls(dir, "/remove:g", &format!("*{text}")) {
                    Ok(()) => log::info!(target: "process", "removed the old sandbox grant on the whole folder {}", dir.display()),
                    Err(e) => log::warn!(target: "process", "the sandbox can still read all of {}: {e}", dir.display()),
                }
            }
        }
        for (file, mask, perm) in files {
            if !file.is_file() {
                continue;
            }
            let has = |who| allows(&file, who).map(|a| a.iter().any(|&(_, m)| m & mask == mask));
            let granted = has(ours) != Some(false) || everyone.as_ref().is_ok_and(|&e| has(e) == Some(true));
            if !granted {
                icacls(&file, "/grant", &format!("*{text}:{perm}"))?;
            }
        }
        Ok(())
    };
    let result = run();
    // Safety: both SIDs were allocated for us (LocalAlloc) and are not used after this.
    unsafe {
        LocalFree(ours);
        if let Ok(e) = everyone {
            LocalFree(e);
        }
    }
    result
}
