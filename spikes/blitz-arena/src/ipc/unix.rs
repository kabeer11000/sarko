//! Linux plumbing for the process model, same API as win.rs: pipes, a shared-memory frame
//! section (memfd), child processes that inherit exactly the descriptors they are given, and
//! the sandbox.
//!
//! Sandbox (every mode but `None`; Linux has one level today):
//! - `PR_SET_NO_NEW_PRIVS` (no setuid gains; required for an unprivileged seccomp filter),
//! - a seccomp filter: `socket()` only for AF_UNIX (EPERM otherwise). The content process has
//!   no network of its own (net requests go through the broker), so this costs nothing,
//! - `PR_SET_PDEATHSIG` = SIGKILL: the content process dies with the broker (the Windows job's
//!   kill-on-close).
//!
//! ponytail: no filesystem confinement yet. Next: Landlock (unprivileged, kernel 5.13+): read
//! the exe, its map/layout files, fonts and shared libraries, read-write only the tabs folder.
//! User/network namespaces are off by default for unprivileged processes on Ubuntu 24.04
//! (AppArmor `apparmor_restrict_unprivileged_userns`), so they cannot be the base. Memory cap:
//! a cgroup (RLIMIT_AS would count the 64 reserved arena slots).

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::sync::Mutex;

pub type Handle = RawFd;

fn last_err(what: &str) -> io::Error {
    io::Error::other(format!("{what}: {}", io::Error::last_os_error()))
}

/// An owned file descriptor.
pub struct Owned(pub Handle);

impl Owned {
    pub fn into_raw(self) -> Handle {
        let h = self.0;
        std::mem::forget(self);
        h
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // Safety: we own the descriptor.
        unsafe { libc::close(self.0) };
    }
}

/// The descriptor as a File (pipe ends).
pub fn into_file(h: Owned) -> File {
    // Safety: ownership moves to the File.
    unsafe { File::from_raw_fd(h.into_raw()) }
}

/// No crash dialog to suppress on Linux.
pub fn quiet_crashes() {}

/// Pipe; both ends close-on-exec (`spawn` hands the child its end). Returns (read, write).
pub fn pipe(_inherit_read: bool) -> io::Result<(Owned, Owned)> {
    let mut fds = [0; 2];
    // Safety: fills `fds`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(last_err("pipe2"));
    }
    Ok((Owned(fds[0]), Owned(fds[1])))
}

/// Shared memory of `len` bytes (a memfd) mapped read-write here.
pub struct Section {
    pub handle: Owned,
    pub ptr: *mut u8,
    pub len: usize,
}

// Safety: as on Windows; access is coordinated by the request/response protocol.
unsafe impl Send for Section {}
unsafe impl Sync for Section {}

impl Section {
    pub fn create(len: usize) -> io::Result<Section> {
        // Safety: plain system calls on a descriptor we own.
        unsafe {
            let fd = libc::memfd_create(c"sarko-frame".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(last_err("memfd_create"));
            }
            let h = Owned(fd);
            if libc::ftruncate(fd, len as libc::off_t) != 0 {
                return Err(last_err("ftruncate"));
            }
            Section::map(h, len)
        }
    }
    /// Map a section descriptor received from the broker.
    pub fn map(handle: Owned, len: usize) -> io::Result<Section> {
        // Safety: a shared file mapping of our descriptor; no fixed address.
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, handle.0, 0) };
        if p == libc::MAP_FAILED {
            return Err(last_err("mmap section"));
        }
        Ok(Section { handle, ptr: p as *mut u8, len })
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        // Safety: unmaps our own view.
        unsafe { libc::munmap(self.ptr as _, self.len) };
    }
}

/// How a content process is confined. The Windows levels parse; on Linux all but `None` get
/// the same confinement (module docs).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sandbox {
    None,
    Restricted,
    Limited,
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

pub struct Child {
    proc: Mutex<std::process::Child>,
    /// Always None on Linux (no job object): dropping the broker side kills the process.
    pub job: Option<Owned>,
    pub pid: u32,
}

/// The seccomp program: `socket(domain, ...)` fails with EPERM unless domain is AF_UNIX.
fn socket_filter() -> [libc::sock_filter; 8] {
    const LD_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
    const JEQ: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
    const RET: u16 = 0x06; // BPF_RET | BPF_K
    const ALLOW: u32 = 0x7fff_0000;
    const EPERM: u32 = 0x0005_0000 | libc::EPERM as u32;
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xC000_00B7;
    let f = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
    // Jumps are relative to the next instruction.
    [
        f(LD_ABS, 0, 0, 4),                    // 0: arch
        f(JEQ, 0, 4, ARCH),                    // 1: another ABI: deny (6)
        f(LD_ABS, 0, 0, 0),                    // 2: syscall number
        f(JEQ, 0, 3, libc::SYS_socket as u32), // 3: not socket(): allow (7)
        f(LD_ABS, 0, 0, 16),                   // 4: args[0] low word = domain
        f(JEQ, 1, 0, libc::AF_UNIX as u32),    // 5: AF_UNIX: allow (7), else deny (6)
        f(RET, 0, 0, EPERM),                   // 6
        f(RET, 0, 0, ALLOW),                   // 7
    ]
}

/// Start `exe args`; `inherit` are the only descriptors the child receives (at the same
/// numbers); its stdout and stderr go to this process's stderr.
pub fn spawn(exe: &Path, args: &[String], inherit: &[Handle], sandbox: Sandbox, _memory_limit: usize) -> io::Result<Child> {
    let mut cmd = std::process::Command::new(exe);
    let err = io::stderr().as_fd().try_clone_to_owned()?;
    cmd.args(args).stdin(std::process::Stdio::null()).stdout(err.try_clone()?).stderr(err);
    let keep: Vec<Handle> = inherit.to_vec();
    let filter = socket_filter();
    let confine = sandbox != Sandbox::None;
    // Safety: runs in the forked child before exec; only async-signal-safe calls (fcntl,
    // prctl) on memory prepared before the fork.
    unsafe {
        cmd.pre_exec(move || {
            for &fd in &keep {
                if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            if confine {
                let prog = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr() as *mut _ };
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                    || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const libc::sock_fprog) != 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let c = cmd.spawn()?;
    Ok(Child { pid: c.id(), proc: Mutex::new(c), job: None })
}

impl Child {
    /// Exit code if the process has ended (128 + signal when killed by one).
    pub fn exit_code(&self) -> Option<u32> {
        use std::os::unix::process::ExitStatusExt;
        let s = self.proc.lock().unwrap_or_else(|e| e.into_inner()).try_wait().ok()??;
        Some(s.code().map_or_else(|| 128 + s.signal().unwrap_or(0) as u32, |c| c as u32))
    }
    pub fn wait(&self, ms: u32) -> Option<u32> {
        let t0 = std::time::Instant::now();
        loop {
            if let Some(c) = self.exit_code() {
                return Some(c);
            }
            if t0.elapsed().as_millis() >= ms as u128 {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    pub fn kill(&self) {
        let _ = self.proc.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }
    /// (resident, private resident) in bytes; zeros once the process has exited.
    pub fn memory(&self) -> (usize, usize) {
        if self.exit_code().is_some() {
            return (0, 0);
        }
        statm(&format!("/proc/{}/statm", self.pid))
    }
}

/// (resident, resident minus shared) from a /proc statm file.
fn statm(path: &str) -> (usize, usize) {
    let s = std::fs::read_to_string(path).unwrap_or_default();
    let v: Vec<usize> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    let (res, shared) = (v.get(1).copied().unwrap_or(0), v.get(2).copied().unwrap_or(0));
    (res * 4096, res.saturating_sub(shared) * 4096)
}

pub fn self_memory() -> (usize, usize) {
    statm("/proc/self/statm")
}

/// No integrity labels on Linux: every folder the user can write stays writable.
pub fn label_low(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// No AppContainer on Linux.
pub fn app_container_folder() -> Option<std::path::PathBuf> {
    None
}

pub fn app_container_sid_string() -> io::Result<String> {
    Err(io::Error::other("no AppContainer on Linux"))
}
