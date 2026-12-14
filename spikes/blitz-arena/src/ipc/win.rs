//! Win32 plumbing for the process model: anonymous pipes, a shared-memory frame section, child
//! processes that inherit exactly the handles they are given, and the sandbox (restricted
//! token at low integrity, job object, AppContainer). Hand-declared FFI: the crate's
//! windows-sys feature set has no Win32_Security, and adding features would rebuild every
//! dependent of windows-sys for all agents.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

pub type Handle = *mut c_void;

#[repr(C)]
struct SecurityAttributes {
    len: u32,
    sd: *mut c_void,
    inherit: i32,
}

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    pos_size_chars_fill: [u32; 7],
    flags: u32,
    show_window: u16,
    cb_reserved2: u16,
    reserved2: *mut u8,
    std_input: Handle,
    std_output: Handle,
    std_error: Handle,
}

#[repr(C)]
struct StartupInfoExW {
    si: StartupInfoW,
    attrs: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
struct ProcessInformation {
    process: usize,
    thread: usize,
    pid: u32,
    tid: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: u32,
}

#[repr(C)]
struct SecurityCapabilities {
    app_container_sid: *mut c_void,
    capabilities: *mut SidAndAttributes,
    count: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Default)]
struct BasicLimit {
    per_process_user_time: i64,
    per_job_user_time: i64,
    flags: u32,
    min_ws: usize,
    max_ws: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct ExtendedLimit {
    basic: BasicLimit,
    io: [u64; 6],
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    cb: u32,
    page_faults: u32,
    peak_ws: usize,
    ws: usize,
    quota: [usize; 4],
    pagefile: usize,
    peak_pagefile: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreatePipe(r: *mut Handle, w: *mut Handle, sa: *const SecurityAttributes, size: u32) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
    fn DuplicateHandle(sp: Handle, s: Handle, tp: Handle, t: *mut Handle, access: u32, inherit: i32, opts: u32) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn GetStdHandle(n: u32) -> Handle;
    fn CreateFileMappingW(f: Handle, sa: *mut c_void, prot: u32, hi: u32, lo: u32, name: *const u16) -> Handle;
    fn MapViewOfFile(m: Handle, access: u32, hi: u32, lo: u32, len: usize) -> *mut c_void;
    fn UnmapViewOfFile(p: *const c_void) -> i32;
    fn InitializeProcThreadAttributeList(list: *mut c_void, count: u32, flags: u32, size: *mut usize) -> i32;
    fn UpdateProcThreadAttribute(list: *mut c_void, flags: u32, attr: usize, val: *const c_void, size: usize, prev: *mut c_void, ret: *mut usize) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn CreateProcessW(app: *const u16, cmd: *mut u16, pa: *const c_void, ta: *const c_void, inherit: i32, flags: u32, env: *const c_void, dir: *const u16, si: *const StartupInfoExW, pi: *mut ProcessInformation) -> i32;
    fn ResumeThread(h: Handle) -> u32;
    fn TerminateProcess(h: Handle, code: u32) -> i32;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
    fn CreateJobObjectW(sa: *const c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: u32, info: *const c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, p: Handle) -> i32;
    fn LocalFree(p: *mut c_void) -> *mut c_void;
    fn K32GetProcessMemoryInfo(p: Handle, c: *mut MemoryCounters, cb: u32) -> i32;
    fn SetErrorMode(mode: u32) -> u32;
}

/// No Windows Error Reporting dialog when this process faults: a crashed content process
/// must end at once so the broker sees it (the job's DIE_ON_UNHANDLED_EXCEPTION does the
/// same for sandboxed processes).
pub fn quiet_crashes() {
    // SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX
    unsafe { SetErrorMode(0x0001 | 0x0002 | 0x8000) };
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(p: Handle, access: u32, t: *mut Handle) -> i32;
    fn CreateRestrictedToken(t: Handle, flags: u32, nd: u32, disable: *const SidAndAttributes, np: u32, privs: *const c_void, nr: u32, restrict: *const SidAndAttributes, out: *mut Handle) -> i32;
    fn GetTokenInformation(t: Handle, class: u32, buf: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn SetTokenInformation(t: Handle, class: u32, buf: *const c_void, len: u32) -> i32;
    fn GetLengthSid(sid: *mut c_void) -> u32;
    fn ConvertSidToStringSidW(sid: *mut c_void, s: *mut *mut u16) -> i32;
    fn ConvertStringSidToSidW(s: *const u16, sid: *mut *mut c_void) -> i32;
    fn CreateProcessAsUserW(t: Handle, app: *const u16, cmd: *mut u16, pa: *const c_void, ta: *const c_void, inherit: i32, flags: u32, env: *const c_void, dir: *const u16, si: *const StartupInfoExW, pi: *mut ProcessInformation) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(s: *const u16, rev: u32, sd: *mut *mut c_void, len: *mut u32) -> i32;
    fn GetSecurityDescriptorSacl(sd: *mut c_void, present: *mut i32, acl: *mut *mut c_void, defaulted: *mut i32) -> i32;
    fn SetNamedSecurityInfoW(name: *const u16, kind: u32, info: u32, owner: *mut c_void, group: *mut c_void, dacl: *mut c_void, sacl: *mut c_void) -> u32;
}

#[link(name = "userenv")]
unsafe extern "system" {
    fn CreateAppContainerProfile(name: *const u16, display: *const u16, desc: *const u16, caps: *const SidAndAttributes, n: u32, sid: *mut *mut c_void) -> i32;
    fn DeriveAppContainerSidFromAppContainerName(name: *const u16, sid: *mut *mut c_void) -> i32;
}

const HANDLE_FLAG_INHERIT: u32 = 1;
const DUPLICATE_SAME_ACCESS: u32 = 2;
const PAGE_READWRITE: u32 = 4;
const FILE_MAP_WRITE: u32 = 2;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const CREATE_SUSPENDED: u32 = 4;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const STARTF_USESTDHANDLES: u32 = 0x100;
const ATTR_HANDLE_LIST: usize = 0x0002_0002;
const ATTR_SECURITY_CAPABILITIES: usize = 0x0002_0009;
const ATTR_MITIGATION_POLICY: usize = 0x0002_0007;
/// PROCESS_CREATION_MITIGATION_POLICY_FORCE_RELOCATE_IMAGES_ALWAYS_OFF
const FORCE_RELOCATE_IMAGES_ALWAYS_OFF: u64 = 0x2 << 8;
const TOKEN_ASSIGN_PRIMARY: u32 = 1;
const TOKEN_DUPLICATE: u32 = 2;
const TOKEN_QUERY: u32 = 8;
const TOKEN_ADJUST_DEFAULT: u32 = 0x80;
const TOKEN_USER: u32 = 1;
const TOKEN_GROUPS: u32 = 2;
const TOKEN_OWNER: u32 = 4;
const TOKEN_INTEGRITY_LEVEL: u32 = 25;
const DISABLE_MAX_PRIVILEGE: u32 = 1;
const SE_GROUP_INTEGRITY: u32 = 0x20;
const SE_GROUP_LOGON_ID: u32 = 0xC000_0000;
const JOB_EXTENDED_LIMITS: u32 = 9;
const JOB_UI_RESTRICTIONS: u32 = 4;
const LIMIT_ACTIVE_PROCESS: u32 = 0x8;
const LIMIT_PROCESS_MEMORY: u32 = 0x100;
const LIMIT_DIE_ON_UNHANDLED_EXCEPTION: u32 = 0x400;
const LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
/// HANDLES | READCLIPBOARD | WRITECLIPBOARD | SYSTEMPARAMETERS | DISPLAYSETTINGS |
/// GLOBALATOMS | DESKTOP | EXITWINDOWS.
const UILIMIT_ALL: u32 = 0xFF;
const STILL_ACTIVE: u32 = 259;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn last_err(what: &str) -> io::Error {
    io::Error::other(format!("{what}: {}", io::Error::last_os_error()))
}

/// An owned kernel handle.
pub struct Owned(pub Handle);

impl Owned {
    fn check(h: Handle, what: &str) -> io::Result<Owned> {
        if h.is_null() || h as isize == -1 { Err(last_err(what)) } else { Ok(Owned(h)) }
    }
    pub fn into_raw(self) -> Handle {
        let h = self.0;
        std::mem::forget(self);
        h
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// The handle as a File (pipe ends).
pub fn into_file(h: Owned) -> std::fs::File {
    use std::os::windows::io::FromRawHandle;
    // Safety: ownership moves to the File.
    unsafe { std::fs::File::from_raw_handle(h.into_raw()) }
}

// Safety: kernel handles are process-wide values, usable from any thread.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

/// Anonymous pipe; `inherit_read` picks which end the child gets (the other end is
/// non-inheritable). Returns (read, write).
pub fn pipe(inherit_read: bool) -> io::Result<(Owned, Owned)> {
    let sa = SecurityAttributes { len: std::mem::size_of::<SecurityAttributes>() as u32, sd: std::ptr::null_mut(), inherit: 1 };
    let (mut r, mut w) = (std::ptr::null_mut(), std::ptr::null_mut());
    if unsafe { CreatePipe(&mut r, &mut w, &sa, 1 << 16) } == 0 {
        return Err(last_err("CreatePipe"));
    }
    let (r, w) = (Owned(r), Owned(w));
    let mine = if inherit_read { &w } else { &r };
    unsafe { SetHandleInformation(mine.0, HANDLE_FLAG_INHERIT, 0) };
    Ok((r, w))
}

/// Pagefile-backed section of `len` bytes (inheritable handle) mapped read-write here.
pub struct Section {
    pub handle: Owned,
    pub ptr: *mut u8,
    pub len: usize,
}

// Safety: the view stays mapped for the Section's lifetime; access is coordinated by the
// request/response protocol (the writer finishes before it sends Frame).
unsafe impl Send for Section {}
unsafe impl Sync for Section {}

impl Section {
    pub fn create(len: usize) -> io::Result<Section> {
        let sa = SecurityAttributes { len: std::mem::size_of::<SecurityAttributes>() as u32, sd: std::ptr::null_mut(), inherit: 1 };
        let h = unsafe { CreateFileMappingW(-1isize as Handle, &sa as *const _ as *mut c_void, PAGE_READWRITE, (len >> 32) as u32, len as u32, std::ptr::null()) };
        Section::map(Owned::check(h, "CreateFileMapping")?, len)
    }
    /// Map a section handle received from the broker.
    pub fn map(handle: Owned, len: usize) -> io::Result<Section> {
        let ptr = unsafe { MapViewOfFile(handle.0, FILE_MAP_WRITE, 0, 0, len) } as *mut u8;
        if ptr.is_null() {
            return Err(last_err("MapViewOfFile"));
        }
        Ok(Section { handle, ptr, len })
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        unsafe { UnmapViewOfFile(self.ptr as *const c_void) };
    }
}

/// How a content process is confined.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sandbox {
    None,
    /// Restricted token (no privileges, every group but Everyone/Users/logon deny-only), low
    /// integrity, job object (one process, UI restrictions, kill on broker exit).
    Restricted,
    /// `Restricted` plus restricting SIDs (Everyone, Users, RESTRICTED, logon): a second
    /// access check that the user's own profile folders fail.
    Limited,
    /// AppContainer (no capabilities: no network, no user files) plus the job object.
    AppContainer,
}

impl Sandbox {
    pub fn parse(s: &str) -> Option<Sandbox> {
        Some(match s {
            "none" => Sandbox::None,
            "restricted" => Sandbox::Restricted,
            "limited" => Sandbox::Limited,
            "appcontainer" => Sandbox::AppContainer,
            _ => return None,
        })
    }
}

pub const APP_CONTAINER: &str = "sarko.content";

pub struct Child {
    pub process: Owned,
    /// Job object (None without a sandbox). Closing it kills the process.
    pub job: Option<Owned>,
    pub pid: u32,
}

/// Start `exe args` suspended, confine it, resume it. `inherit` are the only handles the
/// child receives; its stdout/stderr go to this process's stderr.
pub fn spawn(exe: &Path, args: &[String], inherit: &[Handle], sandbox: Sandbox, memory_limit: usize) -> io::Result<Child> {
    let cmd = format!("\"{}\" {}", exe.display(), args.join(" "));
    let cmd = cmd.as_str();
    unsafe {
        let me = GetCurrentProcess();
        let mut err: Handle = std::ptr::null_mut();
        let stderr = GetStdHandle(-12i32 as u32);
        let err = if !stderr.is_null() && stderr as isize != -1 && DuplicateHandle(me, stderr, me, &mut err, 0, 1, DUPLICATE_SAME_ACCESS) != 0 { Some(Owned(err)) } else { None };
        let mut handles: Vec<Handle> = inherit.to_vec();
        handles.extend(err.as_ref().map(|e| e.0));

        let mut caps_sid: *mut c_void = std::ptr::null_mut();
        let ac = sandbox == Sandbox::AppContainer;
        if ac {
            caps_sid = app_container_sid()?;
        }
        let mut size = 0usize;
        let nattr = 2 + ac as u32;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), nattr, 0, &mut size);
        let mut list = vec![0u64; size.div_ceil(8)];
        let lp = list.as_mut_ptr() as *mut c_void;
        if InitializeProcThreadAttributeList(lp, nattr, 0, &mut size) == 0 {
            return Err(last_err("InitializeProcThreadAttributeList"));
        }
        struct ListGuard(*mut c_void);
        impl Drop for ListGuard {
            fn drop(&mut self) {
                unsafe { DeleteProcThreadAttributeList(self.0) };
            }
        }
        let _guard = ListGuard(lp);
        if UpdateProcThreadAttribute(lp, 0, ATTR_HANDLE_LIST, handles.as_ptr() as _, handles.len() * 8, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            return Err(last_err("handle list"));
        }
        // Snapshots hold raw code pointers, so the exe must load at its linked base. AppContainer
        // processes are relocated even with this set (see process-model.md); kept for systems
        // with mandatory ASLR switched on.
        let mitigation: u64 = FORCE_RELOCATE_IMAGES_ALWAYS_OFF;
        if UpdateProcThreadAttribute(lp, 0, ATTR_MITIGATION_POLICY, &mitigation as *const _ as _, 8, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            return Err(last_err("mitigation policy"));
        }
        let caps = SecurityCapabilities { app_container_sid: caps_sid, capabilities: std::ptr::null_mut(), count: 0, reserved: 0 };
        if ac && UpdateProcThreadAttribute(lp, 0, ATTR_SECURITY_CAPABILITIES, &caps as *const _ as _, std::mem::size_of::<SecurityCapabilities>(), std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            return Err(last_err("security capabilities"));
        }
        let e = err.as_ref().map_or(std::ptr::null_mut(), |e| e.0);
        let si = StartupInfoExW {
            si: StartupInfoW {
                cb: std::mem::size_of::<StartupInfoExW>() as u32,
                reserved: std::ptr::null_mut(),
                desktop: std::ptr::null_mut(),
                title: std::ptr::null_mut(),
                pos_size_chars_fill: [0; 7],
                flags: STARTF_USESTDHANDLES,
                show_window: 0,
                cb_reserved2: 0,
                reserved2: std::ptr::null_mut(),
                std_input: std::ptr::null_mut(),
                std_output: e,
                std_error: e,
            },
            attrs: lp,
        };
        let mut cmdw = wide(cmd);
        let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW;
        let mut pi = ProcessInformation::default();
        let (nw, nv): (*const u16, *const c_void) = (std::ptr::null(), std::ptr::null());
        let ok = match sandbox {
            Sandbox::Restricted | Sandbox::Limited => {
                let token = restricted_token(sandbox == Sandbox::Limited)?;
                CreateProcessAsUserW(token.0, nw, cmdw.as_mut_ptr(), nv, nv, 1, flags, nv, nw, &si, &mut pi)
            }
            _ => CreateProcessW(nw, cmdw.as_mut_ptr(), nv, nv, 1, flags, nv, nw, &si, &mut pi),
        };
        if ac {
            LocalFree(caps_sid);
        }
        if ok == 0 {
            return Err(last_err("CreateProcess"));
        }
        let process = Owned(pi.process as Handle);
        let thread = Owned(pi.thread as Handle);
        let job = if sandbox == Sandbox::None { None } else { Some(confine(&process, memory_limit)?) };
        ResumeThread(thread.0);
        Ok(Child { process, job, pid: pi.pid })
    }
}

fn confine(process: &Owned, memory_limit: usize) -> io::Result<Owned> {
    unsafe {
        let job = Owned::check(CreateJobObjectW(std::ptr::null(), std::ptr::null()), "CreateJobObject")?;
        let mut lim = ExtendedLimit::default();
        lim.basic.flags = LIMIT_ACTIVE_PROCESS | LIMIT_KILL_ON_JOB_CLOSE | LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        lim.basic.active_process_limit = 1;
        if memory_limit > 0 {
            lim.basic.flags |= LIMIT_PROCESS_MEMORY;
            lim.process_memory_limit = memory_limit;
        }
        if SetInformationJobObject(job.0, JOB_EXTENDED_LIMITS, &lim as *const _ as _, std::mem::size_of::<ExtendedLimit>() as u32) == 0 {
            return Err(last_err("job limits"));
        }
        let ui = UILIMIT_ALL;
        if SetInformationJobObject(job.0, JOB_UI_RESTRICTIONS, &ui as *const _ as _, 4) == 0 {
            return Err(last_err("job UI limits"));
        }
        if AssignProcessToJobObject(job.0, process.0) == 0 {
            TerminateProcess(process.0, 1);
            return Err(last_err("AssignProcessToJobObject"));
        }
        Ok(job)
    }
}

fn sid_string(sid: *mut c_void) -> String {
    unsafe {
        let mut s: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut s) == 0 {
            return String::new();
        }
        let n = (0..).take_while(|&i| *s.add(i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s as _);
        out
    }
}

/// SIDs from strings; freed with LocalFree by the caller (leaked here: a handful per spawn).
fn sid(s: &str) -> io::Result<*mut c_void> {
    let mut p = std::ptr::null_mut();
    if unsafe { ConvertStringSidToSidW(wide(s).as_ptr(), &mut p) } == 0 {
        return Err(last_err("ConvertStringSidToSid"));
    }
    Ok(p)
}

/// This process's token minus privileges, with every group except Everyone, Users,
/// Authenticated Users, Interactive and the logon session made deny-only, at low integrity.
fn restricted_token(limited: bool) -> io::Result<Owned> {
    const KEEP: [&str; 4] = ["S-1-1-0", "S-1-5-32-545", "S-1-5-11", "S-1-5-4"];
    unsafe {
        let mut t = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT, &mut t) == 0 {
            return Err(last_err("OpenProcessToken"));
        }
        let me = Owned(t);
        let mut len = 0u32;
        GetTokenInformation(me.0, TOKEN_GROUPS, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        if GetTokenInformation(me.0, TOKEN_GROUPS, buf.as_mut_ptr() as _, len, &mut len) == 0 {
            return Err(last_err("GetTokenInformation"));
        }
        let count = *(buf.as_ptr() as *const u32) as usize;
        let groups = std::slice::from_raw_parts((buf.as_ptr() as *const u8).add(8) as *const SidAndAttributes, count);
        let mut logon = None;
        let disable: Vec<SidAndAttributes> = groups
            .iter()
            .filter(|g| {
                if g.attributes & SE_GROUP_LOGON_ID == SE_GROUP_LOGON_ID {
                    logon = Some(**g);
                    return false;
                }
                g.attributes & SE_GROUP_INTEGRITY == 0 && !KEEP.contains(&sid_string(g.sid).as_str())
            })
            .map(|g| SidAndAttributes { sid: g.sid, attributes: 0 })
            .collect();
        let mut restrict = Vec::new();
        if limited {
            for s in ["S-1-1-0", "S-1-5-32-545", "S-1-5-12"] {
                restrict.push(SidAndAttributes { sid: sid(s)?, attributes: 0 });
            }
            restrict.extend(logon.map(|l| SidAndAttributes { sid: l.sid, attributes: 0 }));
        }
        let mut out = std::ptr::null_mut();
        if CreateRestrictedToken(me.0, DISABLE_MAX_PRIVILEGE, disable.len() as u32, disable.as_ptr(), 0, std::ptr::null(), restrict.len() as u32, restrict.as_ptr(), &mut out) == 0 {
            return Err(last_err("CreateRestrictedToken"));
        }
        let token = Owned(out);
        // An elevated admin's default owner is Administrators, which is deny-only now: new
        // files could not be created (access denied on NTFS). Own them as the user instead.
        let mut ulen = 0u32;
        GetTokenInformation(me.0, TOKEN_USER, std::ptr::null_mut(), 0, &mut ulen);
        let mut user = vec![0u64; (ulen as usize).div_ceil(8)];
        if GetTokenInformation(me.0, TOKEN_USER, user.as_mut_ptr() as _, ulen, &mut ulen) == 0 {
            return Err(last_err("token user"));
        }
        // TOKEN_USER starts with the user's SID pointer; TOKEN_OWNER is that one pointer.
        if SetTokenInformation(token.0, TOKEN_OWNER, user.as_ptr() as _, 8) == 0 {
            return Err(last_err("token owner"));
        }
        let low = sid("S-1-16-4096")?;
        let label = SidAndAttributes { sid: low, attributes: SE_GROUP_INTEGRITY };
        let ok = SetTokenInformation(token.0, TOKEN_INTEGRITY_LEVEL, &label as *const _ as _, 16 + GetLengthSid(low));
        LocalFree(low);
        if ok == 0 {
            return Err(last_err("low integrity"));
        }
        Ok(token)
    }
}

fn app_container_sid() -> io::Result<*mut c_void> {
    let name = wide(APP_CONTAINER);
    let mut sid = std::ptr::null_mut();
    unsafe {
        let hr = CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), std::ptr::null(), 0, &mut sid);
        if hr == 0x800700B7u32 as i32 {
            // Already exists.
            let hr = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid);
            if hr != 0 {
                return Err(io::Error::other(format!("DeriveAppContainerSid: {hr:#x}")));
            }
        } else if hr != 0 {
            return Err(io::Error::other(format!("CreateAppContainerProfile: {hr:#x}")));
        }
    }
    Ok(sid)
}

/// String form of the content AppContainer's SID (for ACL grants).
pub fn app_container_sid_string() -> io::Result<String> {
    let s = app_container_sid()?;
    let out = sid_string(s);
    unsafe { LocalFree(s) };
    Ok(out)
}

/// Folder an AppContainer process may write: %LOCALAPPDATA%\Packages\<name>\AC.
pub fn app_container_folder() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("Packages").join(APP_CONTAINER).join("AC"))
}

/// Give `dir` (and what is created in it) a low mandatory label so a low-integrity content
/// process may write there. Measured: enough under %USERPROFILE%\AppData\LocalLow, not
/// under AppData\Local (still access denied there; see process-model.md). Fails on volumes without security (exFAT, FAT): there every
/// process may write anyway.
pub fn label_low(dir: &Path) -> io::Result<()> {
    unsafe {
        let mut sd = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(wide("S:(ML;OICI;NW;;;LW)").as_ptr(), 1, &mut sd, std::ptr::null_mut()) == 0 {
            return Err(last_err("label SDDL"));
        }
        let (mut present, mut defaulted, mut sacl) = (0, 0, std::ptr::null_mut());
        GetSecurityDescriptorSacl(sd, &mut present, &mut sacl, &mut defaulted);
        let name: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let rc = SetNamedSecurityInfoW(name.as_ptr(), 1, 0x10, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), sacl);
        LocalFree(sd);
        if rc != 0 {
            return Err(io::Error::other(format!("SetNamedSecurityInfo: {}", io::Error::from_raw_os_error(rc as i32))));
        }
    }
    Ok(())
}

impl Child {
    /// Exit code if the process has ended.
    pub fn exit_code(&self) -> Option<u32> {
        let mut c = 0;
        unsafe { GetExitCodeProcess(self.process.0, &mut c) };
        (c != STILL_ACTIVE).then_some(c)
    }
    pub fn wait(&self, ms: u32) -> Option<u32> {
        unsafe { WaitForSingleObject(self.process.0, ms) };
        self.exit_code()
    }
    pub fn kill(&self) {
        unsafe { TerminateProcess(self.process.0, 1) };
    }
    /// (working set, private commit) in bytes; zeros once the process has exited.
    pub fn memory(&self) -> (usize, usize) {
        if self.exit_code().is_some() {
            return (0, 0);
        }
        process_memory(self.process.0)
    }
}

pub fn process_memory(p: Handle) -> (usize, usize) {
    let mut c = MemoryCounters { cb: std::mem::size_of::<MemoryCounters>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(p, &mut c, c.cb) };
    (c.ws, c.pagefile)
}

pub fn self_memory() -> (usize, usize) {
    process_memory(unsafe { GetCurrentProcess() })
}
