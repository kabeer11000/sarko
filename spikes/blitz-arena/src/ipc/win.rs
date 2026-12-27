//! Win32 plumbing for the process model: anonymous pipes, a shared-memory frame section, child
//! processes that inherit exactly the handles they are given, and the sandbox (tasks/sandbox.md):
//! AppContainer token without capabilities (or a restricted low-integrity token), job object,
//! process mitigation policies incl. win32k lockdown, no child processes. Hand-declared FFI: the
//! crate's windows-sys feature set has no Win32_Security, and adding features would rebuild every
//! dependent of windows-sys for all agents.

use std::ffi::c_void;
use std::io;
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

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessMitigationPolicy(p: Handle, policy: u32, buf: *mut u32, len: usize) -> i32;
}

/// Whether this process runs under the win32k lockdown. COM (ole32 needs user32 and gdi32)
/// cannot load there: the delay-load faults and ends the process.
pub fn com_blocked() -> bool {
    const PROCESS_SYSTEM_CALL_DISABLE_POLICY: u32 = 4;
    let mut flags = 0u32;
    // Safety: the pseudo handle -1 is this process; the policy is one DWORD of flags.
    let ok = unsafe { GetProcessMitigationPolicy(-1isize as Handle, PROCESS_SYSTEM_CALL_DISABLE_POLICY, &mut flags, 4) };
    ok != 0 && flags & 1 != 0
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
const ATTR_MITIGATION_POLICY: usize = 0x0002_0007;
const ATTR_CHILD_PROCESS_POLICY: usize = 0x0002_000E;
/// PROCESS_CREATION_CHILD_PROCESS_RESTRICTED
const CHILD_PROCESS_RESTRICTED: u32 = 1;
/// PROCESS_CREATION_MITIGATION_POLICY_FORCE_RELOCATE_IMAGES_ALWAYS_OFF
const FORCE_RELOCATE_IMAGES_ALWAYS_OFF: u64 = 0x2 << 8;
/// PROCESS_CREATION_MITIGATION_POLICY_* ALWAYS_ON bits for sandboxed processes: terminate on
/// heap corruption, strict handle checks, no legacy extension points (AppInit DLLs, hooks), no
/// non-system fonts through GDI, no images from remote shares or with a low mandatory label.
/// Not set: PROHIBIT_DYNAMIC_CODE (SpiderMonkey's JIT writes code), CONTROL_FLOW_GUARD (not
/// built with /guard:cf), BLOCK_NON_MICROSOFT_BINARIES (the exe itself and the VC++ runtime).
const MITIGATIONS: u64 = 1 << 12 | 1 << 24 | 1 << 32 | 1 << 48 | 1 << 52 | 1 << 56;
/// PROCESS_CREATION_MITIGATION_POLICY_WIN32K_SYSTEM_CALL_DISABLE_ALWAYS_ON: no window manager or
/// GDI system calls (the content exe delay-loads user32 and friends, see build.rs).
const WIN32K_LOCKDOWN: u64 = 1 << 28;
/// ProcessAccessToken (NtSetInformationProcess)
const PROCESS_ACCESS_TOKEN: u32 = 9;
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
    /// integrity, job object (one process, UI restrictions, kill on broker exit), mitigations.
    Restricted,
    /// AppContainer (lowbox) token without capabilities derived from the restricted token: no
    /// network, no user files or registry; plus the job and mitigations of `Restricted`.
    AppContainer,
}

impl Sandbox {
    pub fn parse(s: &str) -> Option<Sandbox> {
        Some(match s {
            "none" => Sandbox::None,
            "restricted" => Sandbox::Restricted,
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
/// child receives; its stdout/stderr go to this process's stderr if a file or pipe.
pub fn spawn(exe: &Path, args: &[String], inherit: &[Handle], sandbox: Sandbox, memory_limit: usize) -> io::Result<Child> {
    let cmd = format!("\"{}\" {}", exe.display(), args.join(" "));
    let cmd = cmd.as_str();
    unsafe {
        let me = GetCurrentProcess();
        let mut err: Handle = std::ptr::null_mut();
        let mut stderr = GetStdHandle(-12i32 as u32);
        // Only a file or pipe can be handed on. With no stderr (started from Explorer) or a
        // console (attach_console) a content process never got ready: it gets the null device.
        let usable = matches!(windows_sys::Win32::Storage::FileSystem::GetFileType(stderr as _), 1 | 3);
        let nul = (!usable).then(|| std::fs::File::options().write(true).open("NUL")).transpose()?;
        if let Some(n) = &nul {
            stderr = std::os::windows::io::AsRawHandle::as_raw_handle(n) as Handle;
        }
        let err = if !stderr.is_null() && stderr as isize != -1 && DuplicateHandle(me, stderr, me, &mut err, 0, 1, DUPLICATE_SAME_ACCESS) != 0 { Some(Owned(err)) } else { None };
        let mut handles: Vec<Handle> = inherit.to_vec();
        handles.extend(err.as_ref().map(|e| e.0));

        let confined = sandbox != Sandbox::None;
        let mut size = 0usize;
        let nattr = 2 + (sandbox == Sandbox::AppContainer) as u32;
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
        // Snapshots hold raw code pointers, so the exe must load at its linked base (kept for
        // systems with mandatory ASLR switched on). A GPU renderer inside the content process
        // (SARKO_RENDER=gpu, diagnostics only) needs win32k.
        let mut mitigation: u64 = FORCE_RELOCATE_IMAGES_ALWAYS_OFF;
        if confined {
            mitigation |= MITIGATIONS;
            if std::env::var("SARKO_RENDER").as_deref() != Ok("gpu") {
                mitigation |= WIN32K_LOCKDOWN;
            }
        }
        if UpdateProcThreadAttribute(lp, 0, ATTR_MITIGATION_POLICY, &mitigation as *const _ as _, 8, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            return Err(last_err("mitigation policy"));
        }
        // No child processes (the job's one-process limit also stops them). AppContainer only:
        // with the restricted token, process start fails in DLL init (0xc0000142) under it.
        let child_policy = CHILD_PROCESS_RESTRICTED;
        if sandbox == Sandbox::AppContainer && UpdateProcThreadAttribute(lp, 0, ATTR_CHILD_PROCESS_POLICY, &child_policy as *const _ as _, 4, std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            return Err(last_err("child process policy"));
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
            Sandbox::Restricted => CreateProcessAsUserW(restricted_token()?.0, nw, cmdw.as_mut_ptr(), nv, nv, 1, flags, nv, nw, &si, &mut pi),
            // Windows relocates every image of a process created with an AppContainer token,
            // ignoring /DYNAMICBASE:NO and FORCE_RELOCATE_IMAGES_ALWAYS_OFF (and refuses a
            // /FIXED image). So the process is created suspended with this process's token,
            // which maps the exe at its linked base, and gets the lowbox token before its first
            // instruction runs. Allowed without privileges: the lowbox token is a filtered
            // child of ours.
            Sandbox::AppContainer | Sandbox::None => CreateProcessW(nw, cmdw.as_mut_ptr(), nv, nv, 1, flags, nv, nw, &si, &mut pi),
        };
        if ok == 0 {
            return Err(last_err("CreateProcess"));
        }
        let process = Owned(pi.process as Handle);
        let thread = Owned(pi.thread as Handle);
        if sandbox == Sandbox::AppContainer {
            let token = lowbox_token()?;
            let info: [Handle; 2] = [token.0, std::ptr::null_mut()]; // PROCESS_ACCESS_TOKEN {token, thread}
            let st = NtSetInformationProcess(process.0, PROCESS_ACCESS_TOKEN, info.as_ptr() as _, 16);
            if st != 0 {
                TerminateProcess(process.0, 1);
                return Err(io::Error::other(format!("AppContainer token: NTSTATUS {st:#x}")));
            }
        }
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
fn restricted_token() -> io::Result<Owned> {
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
        let disable: Vec<SidAndAttributes> = groups
            .iter()
            .filter(|g| g.attributes & SE_GROUP_LOGON_ID != SE_GROUP_LOGON_ID && g.attributes & SE_GROUP_INTEGRITY == 0 && !KEEP.contains(&sid_string(g.sid).as_str()))
            .map(|g| SidAndAttributes { sid: g.sid, attributes: 0 })
            .collect();
        let mut out = std::ptr::null_mut();
        if CreateRestrictedToken(me.0, DISABLE_MAX_PRIVILEGE, disable.len() as u32, disable.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null(), &mut out) == 0 {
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

#[repr(C)]
struct ObjectAttributes {
    len: u32,
    root: Handle,
    name: *const c_void,
    attributes: u32,
    sd: *const c_void,
    qos: *const c_void,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateLowBoxToken(out: *mut Handle, existing: Handle, access: u32, oa: *const ObjectAttributes, sid: *mut c_void, ncaps: u32, caps: *const SidAndAttributes, nhandles: u32, handles: *const Handle) -> i32;
    fn NtSetInformationProcess(p: Handle, class: u32, info: *const c_void, len: u32) -> i32;
}

/// AppContainer (lowbox) token for `APP_CONTAINER` with no capabilities, derived from the
/// restricted token (so the user's groups stay deny-only and no privileges are left).
fn lowbox_token() -> io::Result<Owned> {
    const TOKEN_ALL_ACCESS: u32 = 0xF01FF;
    let base = restricted_token()?;
    let sid = app_container_sid()?;
    let oa = ObjectAttributes { len: std::mem::size_of::<ObjectAttributes>() as u32, root: std::ptr::null_mut(), name: std::ptr::null(), attributes: 0, sd: std::ptr::null(), qos: std::ptr::null() };
    let mut out = std::ptr::null_mut();
    // Safety: plain FFI; `sid` is freed after the call, `out` is owned on success.
    let st = unsafe { NtCreateLowBoxToken(&mut out, base.0, TOKEN_ALL_ACCESS, &oa, sid, 0, std::ptr::null(), 0, std::ptr::null()) };
    unsafe { LocalFree(sid) };
    if st != 0 {
        return Err(io::Error::other(format!("NtCreateLowBoxToken: NTSTATUS {st:#x}")));
    }
    Ok(Owned(out))
}

/// The content AppContainer's SID (freed with LocalFree). The profile (named-object folder,
/// registry entry) is created once per broker; later calls only derive the SID (cheap).
fn app_container_sid() -> io::Result<*mut c_void> {
    static PROFILE: std::sync::Once = std::sync::Once::new();
    let name = wide(APP_CONTAINER);
    let mut sid = std::ptr::null_mut();
    // Safety: plain FFI; the SIDs are freed by LocalFree (here or by the caller).
    unsafe {
        PROFILE.call_once(|| {
            // Fails with "already exists" after the first run: fine.
            if CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), std::ptr::null(), 0, &mut sid) == 0 {
                LocalFree(sid);
            }
        });
        let hr = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid);
        if hr != 0 {
            return Err(io::Error::other(format!("DeriveAppContainerSid: {hr:#x}")));
        }
    }
    Ok(sid)
}

/// Let the content AppContainer read and run the exe's folder (the exe, its linker map and
/// SpiderMonkey layout cache). NTFS folders outside Program Files do not grant "ALL APPLICATION
/// PACKAGES"; exFAT has no ACLs (icacls fails, nothing to grant). ponytail: icacls per start
/// (tens of ms, process mode only); an installer grant makes this a no-op.
/// Keep the content exe's image section alive for this broker's life: Windows relocates an
/// exe once per image section (ASLR), and a section nothing maps can be dropped between two
/// content processes, which then load at different bases, so every revive in a new process
/// would rebase its snapshot (src/arena_rebase.rs; tasks/aslr.md). A mapping without running
/// it (DONT_RESOLVE_DLL_REFERENCES) holds the section; it is never freed.
pub fn pin_image(exe: &Path) {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: Handle, flags: u32) -> Handle;
    }
    const DONT_RESOLVE_DLL_REFERENCES: u32 = 1;
    let w: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    // Safety: a NUL-terminated path; the image is mapped, not run (no entry point, no imports).
    if unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES) }.is_null() {
        log::info!(target: "process", "pinning {}: {}", exe.display(), io::Error::last_os_error());
    }
}

pub fn grant_app_container(dir: &Path) -> io::Result<()> {
    let s = app_container_sid()?;
    let sid = sid_string(s);
    unsafe { LocalFree(s) };
    // No console window flashing up from a GUI-subsystem parent.
    let out = std::os::windows::process::CommandExt::creation_flags(&mut std::process::Command::new("icacls"), CREATE_NO_WINDOW).arg(dir).arg("/grant").arg(format!("*{sid}:(OI)(CI)RX")).output()?;
    if out.status.success() { Ok(()) } else { Err(io::Error::other(format!("icacls {}: {}", dir.display(), String::from_utf8_lossy(&out.stdout).trim()))) }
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

impl Child {
    /// Duplicate `f` into the child; the returned value is the child's handle (for `take_file`
    /// there). The broker opens snapshot files: the sandboxed content process cannot.
    pub fn send_file(&self, f: &std::fs::File) -> io::Result<u64> {
        use std::os::windows::io::AsRawHandle;
        let mut out: Handle = std::ptr::null_mut();
        // Safety: both process handles are valid; `out` is only meaningful in the child.
        if unsafe { DuplicateHandle(GetCurrentProcess(), f.as_raw_handle() as Handle, self.process.0, &mut out, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            return Err(last_err("DuplicateHandle"));
        }
        Ok(out as u64)
    }
}

/// The file behind a handle value the broker sent (`Child::send_file`).
pub fn take_file(token: u64) -> io::Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    if token == 0 {
        return Err(io::Error::other("no file handle"));
    }
    // Safety: the broker duplicated this handle into this process for us alone; strict handle
    // checks (mitigation) turn a bogus value into a fault instead of a stray handle.
    Ok(unsafe { std::fs::File::from_raw_handle(token as usize as Handle) })
}

/// Linux confines the content process from inside (Landlock, seccomp); on Windows the broker
/// applies the whole sandbox at spawn.
pub fn lockdown() -> String {
    String::new()
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegOpenKeyExW(key: isize, sub: *const u16, opts: u32, access: u32, out: *mut isize) -> i32;
    fn RegCreateKeyExW(key: isize, sub: *const u16, res: u32, class: *const u16, opts: u32, access: u32, sa: *const c_void, out: *mut isize, disp: *mut u32) -> i32;
    fn RegDeleteKeyW(key: isize, sub: *const u16) -> i32;
    fn RegCloseKey(key: isize) -> i32;
}

/// Platform part of the sandbox probe (content.rs `probe`): the user's registry hive.
pub fn probe_os() -> Vec<(&'static str, bool)> {
    const HKCU: isize = 0x8000_0001u32 as i32 as isize;
    const KEY_READ: u32 = 0x20019;
    const KEY_WRITE: u32 = 0x20006;
    let mut k = 0isize;
    // Safety: plain registry calls; opened keys are closed.
    let read = unsafe { RegOpenKeyExW(HKCU, wide("Environment").as_ptr(), 0, KEY_READ, &mut k) } == 0;
    if read {
        unsafe { RegCloseKey(k) };
    }
    let name = wide(r"Software\sarko-probe");
    let write = unsafe { RegCreateKeyExW(HKCU, name.as_ptr(), 0, std::ptr::null(), 0, KEY_WRITE, std::ptr::null(), &mut k, std::ptr::null_mut()) } == 0;
    if write {
        unsafe {
            RegCloseKey(k);
            RegDeleteKeyW(HKCU, name.as_ptr());
        }
    }
    vec![("read HKCU Environment", read), ("write HKCU", write)]
}

/// Open a snapshot for a content process with read, write and execute access (the writer
/// maps it; revived JIT code runs from the copy-on-write view; an in-place rewrite writes it):
/// `create` = a new, empty file to hibernate into, else an existing snapshot to revive.
/// A new, unnamed-to-anyone snapshot file in `dir` for a content process (`op::SNAP_FILE`):
/// opened delete-on-close, so it goes when the last handle (and mapping) closes, also after a
/// crash. Access as `open_snapshot` (revived JIT pages run from the copy-on-write view).
pub fn open_scratch_snapshot(dir: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const GENERIC_EXECUTE: u32 = 0x2000_0000;
    const DELETE: u32 = 0x0001_0000;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const SHARE_ALL: u32 = 7; // read, write, delete
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("bf-{}-{n}.snap", std::process::id()));
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | GENERIC_EXECUTE | DELETE)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

pub fn open_snapshot(path: &Path, create: bool) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const GENERIC_EXECUTE: u32 = 0x2000_0000;
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).access_mode(GENERIC_READ | GENERIC_WRITE | GENERIC_EXECUTE);
    if create {
        o.create(true).truncate(true);
    }
    o.open(path)
}
