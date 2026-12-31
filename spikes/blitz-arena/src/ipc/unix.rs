//! Linux plumbing for the process model, same API as win.rs: pipes, a shared-memory frame
//! section (memfd), child processes that inherit exactly the descriptors they are given, file
//! descriptors passed at run time (SCM_RIGHTS), and the sandbox.
//!
//! Sandbox (every mode but `None`; Linux has one level): user/PID/network/IPC namespaces at
//! spawn, Landlock and a seccomp allowlist once the content process is initialised
//! (linux_sandbox.rs, tasks/sandbox.md); `PR_SET_PDEATHSIG` = SIGKILL, so content processes die
//! with the broker (the Windows job's kill-on-close). Memory cap: ponytail, none yet (a cgroup;
//! RLIMIT_AS would count the 64 reserved arena slots).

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
    // ponytail: no sections after spawn (WebGL payloads go through the pipe): descriptors come
    // on one socket in send order, and a snapshot file may be on its way to another thread.
    // Tag them to lift it.
    pub fn take(_token: u64, _len: usize) -> io::Result<Section> {
        Err(io::ErrorKind::Unsupported.into())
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

pub struct Child {
    proc: Mutex<std::process::Child>,
    /// Always None on Linux (no job object): dropping the broker side kills the process.
    pub job: Option<Owned>,
    /// The process the broker started. Sandboxed, that is the waiter outside the PID
    /// namespace; the content process is its only child.
    pub pid: u32,
    /// Our end of the socket that carries descriptors (`send_file`).
    files: Owned,
}

/// Environment variable naming the content process's end of the descriptor socket.
const FILE_FD_ENV: &str = "SARKO_FILE_FD";
/// Set for sandboxed content processes: `lockdown` confines them after init.
const CONFINED_ENV: &str = "SARKO_CONFINED";

/// Start `exe args`; `inherit` are the only descriptors the child receives (at the same
/// numbers); its stdout and stderr go to this process's stderr.
pub fn spawn(exe: &Path, args: &[String], inherit: &[Handle], sandbox: Sandbox, _memory_limit: usize) -> io::Result<Child> {
    let mut cmd = std::process::Command::new(exe);
    let err = io::stderr().as_fd().try_clone_to_owned()?;
    cmd.args(args).stdin(std::process::Stdio::null()).stdout(err.try_clone()?).stderr(err);
    let mut pair = [0; 2];
    // Safety: fills `pair`; both ends close-on-exec, the child's is kept open below.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr()) } != 0 {
        return Err(last_err("socketpair"));
    }
    let (files, theirs) = (Owned(pair[0]), Owned(pair[1]));
    cmd.env(FILE_FD_ENV, theirs.0.to_string());
    let confine = sandbox != Sandbox::None;
    if confine {
        cmd.env(CONFINED_ENV, "1");
    } else {
        cmd.env_remove(CONFINED_ENV);
    }
    let mut keep: Vec<Handle> = inherit.to_vec();
    keep.push(theirs.0);
    // Safety: runs in the forked child before exec; only async-signal-safe calls (fcntl,
    // prctl, unshare, fork, waitpid, _exit) on memory prepared before the fork.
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
                super::linux_sandbox::enter_namespaces()?;
            }
            Ok(())
        });
    }
    let c = cmd.spawn()?;
    drop(theirs);
    Ok(Child { pid: c.id(), proc: Mutex::new(c), job: None, files })
}

/// Read-write, as the arena's snapshot code expects (`create`: a new, empty file; else an
/// existing snapshot to revive and maybe rewrite in place).
/// A new snapshot file in `dir` for a content process (`op::SNAP_FILE`), unlinked at once:
/// the descriptor keeps it until the last one (and mapping) closes, also after a crash.
pub fn open_scratch_snapshot(dir: &Path) -> io::Result<File> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("bf-{}-{n}.snap", std::process::id()));
    let f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(f)
}

pub fn open_snapshot(path: &Path, create: bool) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true);
    if create {
        o.create(true).truncate(true);
    }
    o.open(path)
}

/// The descriptor the broker sent with `Child::send_file` (the token is unused on Linux: the
/// descriptor arrives on the socket named by SARKO_FILE_FD, in send order).
pub fn take_file(_token: u64) -> io::Result<File> {
    let fd: RawFd = std::env::var(FILE_FD_ENV).ok().and_then(|v| v.parse().ok()).ok_or_else(|| io::Error::other("no descriptor socket"))?;
    // Safety: recvmsg into buffers sized for one byte and one descriptor.
    unsafe {
        let mut byte = 0u8;
        let mut iov = libc::iovec { iov_base: &mut byte as *mut u8 as _, iov_len: 1 };
        let mut cbuf = [0u64; 8];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as _;
        msg.msg_controllen = std::mem::size_of_val(&cbuf) as _;
        if libc::recvmsg(fd, &mut msg, libc::MSG_CMSG_CLOEXEC) < 0 {
            return Err(last_err("recvmsg"));
        }
        let c = libc::CMSG_FIRSTHDR(&msg);
        if c.is_null() || (*c).cmsg_level != libc::SOL_SOCKET || (*c).cmsg_type != libc::SCM_RIGHTS {
            return Err(io::Error::other("no descriptor received"));
        }
        let got = std::ptr::read_unaligned(libc::CMSG_DATA(c) as *const RawFd);
        Ok(File::from_raw_fd(got))
    }
}

/// Confine this content process if its broker asked for it (linux_sandbox.rs). Returns a
/// summary for the probe ("" unconfined).
pub fn lockdown() -> String {
    if std::env::var_os(CONFINED_ENV).is_none() {
        return String::new();
    }
    super::linux_sandbox::lockdown()
}

pub fn probe_os() -> Vec<(&'static str, bool)> {
    super::linux_sandbox::probe()
}

impl Child {
    pub fn share(&self, _s: &Section) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Pass a duplicate of `f` to the process (received by `take_file`); returns 0.
    pub fn send_file(&self, f: &File) -> io::Result<u64> {
        use std::os::fd::AsRawFd;
        // Safety: sendmsg with one byte and one SCM_RIGHTS descriptor in a buffer sized for it.
        unsafe {
            let mut byte = 0u8;
            let mut iov = libc::iovec { iov_base: &mut byte as *mut u8 as _, iov_len: 1 };
            let mut cbuf = [0u64; 8];
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cbuf.as_mut_ptr() as _;
            msg.msg_controllen = libc::CMSG_SPACE(4) as _;
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(4) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(c) as *mut RawFd, f.as_raw_fd());
            if libc::sendmsg(self.files.0, &msg, 0) < 0 {
                return Err(last_err("sendmsg"));
            }
        }
        Ok(0)
    }

    /// The content process: the waiter's only child when sandboxed, else the process itself.
    fn content_pid(&self) -> u32 {
        let kids = std::fs::read_to_string(format!("/proc/{0}/task/{0}/children", self.pid)).unwrap_or_default();
        kids.split_whitespace().next().and_then(|p| p.parse().ok()).unwrap_or(self.pid)
    }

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
        statm(&format!("/proc/{}/statm", self.content_pid()))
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

/// No AppContainer on Linux; Landlock grants the exe itself (linux_sandbox.rs).
/// Windows only (ipc/win.rs): ELF images load at their linked address (non-PIE) here.
pub fn pin_image(_exe: &Path) {}

pub fn grant_app_container(_exe: &Path) -> io::Result<()> {
    Ok(())
}
