//! Linux content-process sandbox (tasks/sandbox.md). Two stages:
//! - at spawn (`enter_namespaces`, in the forked child before exec): new user, PID, network
//!   and IPC namespaces, then a fork so the content process is PID 1 of its namespace (a PID
//!   namespace applies to children only). The process in between waits and passes the exit
//!   status on; the broker tracks it. Unprivileged: no uid map is written (Ubuntu's AppArmor
//!   refuses that, `apparmor_restrict_unprivileged_userns`), which also means the process
//!   cannot create files at all (EOVERFLOW): snapshots go through broker-opened descriptors.
//! - after init (`lockdown`, from the content process before it serves any page): Landlock
//!   (read-only system folders and the exe file, no writes anywhere, no TCP, no signals
//!   or abstract sockets outside the sandbox) and a seccomp-bpf allowlist, both for every
//!   thread (TSYNC). Init runs before: it maps fonts and may write the exe's SpiderMonkey
//!   layout cache (js_sm/statics.rs).

use std::io;

const NAMESPACES: i32 = libc::CLONE_NEWUSER | libc::CLONE_NEWPID | libc::CLONE_NEWNET | libc::CLONE_NEWIPC;

/// In the forked child, before exec: unshare namespaces and fork once more. Only
/// async-signal-safe calls (the broker may have threads). Namespaces the kernel refuses (user
/// namespaces disabled) are skipped: Landlock and seccomp still apply, and the probe shows it.
pub fn enter_namespaces() -> io::Result<()> {
    // Safety: plain system calls; after fork the parent only closes descriptors, waits and exits.
    unsafe {
        if libc::unshare(NAMESPACES) != 0 {
            return Ok(());
        }
        let pid = libc::fork();
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid > 0 {
            // The waiter: hold nothing of the child's (pipes, std's exec-error pipe), so EOFs
            // arrive when the content process ends; stderr stays for messages.
            libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
            let mut status = 0;
            while libc::waitpid(pid, &mut status, 0) < 0 && *libc::__errno_location() == libc::EINTR {}
            let code = if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) };
            libc::_exit(code);
        }
        // PID 1 of the new namespace: die with the waiter (which dies with the broker).
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[repr(C)]
struct RulesetAttr {
    fs: u64,
    net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneath {
    allowed: u64,
    fd: i32,
}

const LL_EXECUTE: u64 = 1;
const LL_READ_FILE: u64 = 1 << 2;
const LL_READ_DIR: u64 = 1 << 3;
const LL_NET_BIND_TCP: u64 = 1;
const LL_NET_CONNECT_TCP: u64 = 2;
const LL_SCOPE_ABSTRACT_UNIX: u64 = 1;
const LL_SCOPE_SIGNAL: u64 = 2;
const LL_RULE_PATH_BENEATH: i32 = 1;
const LL_RESTRICT_SELF_TSYNC: u32 = 1 << 3;

/// Landlock: read-only access below the system folders and to the exe file, nothing else
/// (not the exe's folder: a portable exe sits among the user's files). The layout cache and
/// linker map beside it are read at init, before this.
/// Returns the ABI version applied (0 = Landlock unavailable).
fn landlock() -> io::Result<i64> {
    // Safety: Landlock system calls with structs laid out as in linux/landlock.h; the
    // descriptors opened here are closed before returning.
    unsafe {
        let abi = libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<RulesetAttr>(), 0usize, 1u32);
        if abi < 1 {
            return Ok(0);
        }
        // Every file system right this ABI knows: REFER from 2, TRUNCATE from 3, IOCTL_DEV from 5.
        let fs = (1u64 << match abi { 1 => 13, 2 => 14, 3 | 4 => 15, _ => 16 }) - 1;
        let attr = RulesetAttr {
            fs,
            net: if abi >= 4 { LL_NET_BIND_TCP | LL_NET_CONNECT_TCP } else { 0 },
            scoped: if abi >= 6 { LL_SCOPE_ABSTRACT_UNIX | LL_SCOPE_SIGNAL } else { 0 },
        };
        let size = match abi { 1..=3 => 8, 4 | 5 => 16, _ => 24 };
        let rs = libc::syscall(libc::SYS_landlock_create_ruleset, &attr as *const RulesetAttr, size as usize, 0u32) as i32;
        if rs < 0 {
            return Err(io::Error::last_os_error());
        }
        let dirs = ["/usr", "/lib", "/lib64", "/etc", "/proc", "/sys", "/dev"].map(std::path::PathBuf::from);
        // A rule on a file may carry file rights only (READ_DIR there is EINVAL).
        let exe = std::env::current_exe().ok();
        let beneath = dirs.iter().map(|d| (d, LL_EXECUTE | LL_READ_FILE | LL_READ_DIR));
        for (d, allowed) in beneath.chain(exe.iter().map(|e| (e, LL_EXECUTE | LL_READ_FILE))) {
            let Ok(c) = std::ffi::CString::new(d.as_os_str().as_encoded_bytes()) else { continue };
            let fd = libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
            if fd < 0 {
                continue; // e.g. no /lib64
            }
            let rule = PathBeneath { allowed, fd };
            let r = libc::syscall(libc::SYS_landlock_add_rule, rs, LL_RULE_PATH_BENEATH, &rule as *const PathBeneath, 0u32);
            libc::close(fd);
            if r != 0 {
                let e = io::Error::last_os_error();
                libc::close(rs);
                return Err(e);
            }
        }
        // TSYNC (ABI 8): every thread, not only this one (init started some).
        let flags = if abi >= 8 { LL_RESTRICT_SELF_TSYNC } else { 0 };
        let r = libc::syscall(libc::SYS_landlock_restrict_self, rs, flags);
        libc::close(rs);
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(abi)
    }
}

/// System calls a content process makes after init (collected with strace over the content
/// selftest; tasks/sandbox.md). Everything else fails with ENOSYS, which library code treats
/// as "not supported" (glibc falls back from clone3 to clone this way). Not here on purpose:
/// socket/connect/bind (no network), execve, fork-style clone, ptrace, process_vm_*, mount,
/// unshare/setns, bpf, perf_event_open, keyctl, userfaultfd, io_uring.
const ALLOWED: &[i64] = &[
    libc::SYS_read, libc::SYS_write, libc::SYS_readv, libc::SYS_writev, libc::SYS_pread64, libc::SYS_pwrite64,
    libc::SYS_lseek, libc::SYS_close, libc::SYS_fstat, libc::SYS_newfstatat, libc::SYS_statx, libc::SYS_fcntl,
    libc::SYS_dup, libc::SYS_dup3, libc::SYS_openat, libc::SYS_getdents64, libc::SYS_readlink, libc::SYS_readlinkat,
    libc::SYS_access, libc::SYS_faccessat2, libc::SYS_ftruncate, libc::SYS_fsync, libc::SYS_fdatasync, libc::SYS_fallocate,
    libc::SYS_mmap, libc::SYS_munmap, libc::SYS_mprotect, libc::SYS_mremap, libc::SYS_madvise, libc::SYS_msync,
    libc::SYS_mincore, libc::SYS_brk, libc::SYS_membarrier,
    libc::SYS_futex, libc::SYS_set_robust_list, libc::SYS_rseq, libc::SYS_sched_yield, libc::SYS_sched_getaffinity,
    libc::SYS_sched_setaffinity, libc::SYS_getpriority, libc::SYS_setpriority,
    libc::SYS_clock_gettime, libc::SYS_clock_getres, libc::SYS_clock_nanosleep, libc::SYS_nanosleep, libc::SYS_gettimeofday,
    libc::SYS_getrandom, libc::SYS_rt_sigaction, libc::SYS_rt_sigprocmask, libc::SYS_rt_sigreturn, libc::SYS_sigaltstack,
    libc::SYS_restart_syscall, libc::SYS_exit, libc::SYS_exit_group, libc::SYS_getpid, libc::SYS_gettid, libc::SYS_getppid,
    libc::SYS_getuid, libc::SYS_geteuid, libc::SYS_getgid, libc::SYS_getegid, libc::SYS_tgkill, libc::SYS_tkill,
    libc::SYS_kill, libc::SYS_prctl, libc::SYS_arch_prctl, libc::SYS_set_tid_address, libc::SYS_poll, libc::SYS_ppoll,
    libc::SYS_pipe2, libc::SYS_eventfd2, libc::SYS_recvmsg, libc::SYS_sendmsg, libc::SYS_getcwd, libc::SYS_uname,
    libc::SYS_sysinfo, libc::SYS_getrusage, libc::SYS_times, libc::SYS_prlimit64, libc::SYS_ioctl,
];

/// seccomp-bpf allowlist for every thread. `clone` only for threads; `clone3` gets ENOSYS
/// (its flags live in memory the filter cannot read), so glibc uses clone.
fn seccomp() -> io::Result<()> {
    const LD_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
    const JEQ: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
    const JSET: u16 = 0x45; // BPF_JMP | BPF_JSET | BPF_K
    const RET: u16 = 0x06; // BPF_RET | BPF_K
    const ALLOW: u32 = 0x7fff_0000;
    const KILL: u32 = 0x8000_0000; // SECCOMP_RET_KILL_PROCESS
    const ENOSYS: u32 = 0x0005_0000 | libc::ENOSYS as u32;
    const EPERM: u32 = 0x0005_0000 | libc::EPERM as u32;
    const ARCH: u32 = 0xC000_003E; // AUDIT_ARCH_X86_64 (the allowlist uses x86_64 numbers)
    let f = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
    let n = ALLOWED.len();
    // Layout: [arch check][nr load][clone check][one JEQ per allowed nr][ENOSYS][ALLOW]
    // [clone block]. Jumps are relative to the next instruction and at most 255.
    assert!(n + 4 < 256, "seccomp allowlist too long for 8-bit jumps");
    let mut p = vec![
        f(LD_ABS, 0, 0, 4),                         // arch
        f(JEQ, 1, 0, ARCH),                          // another ABI: kill
        f(RET, 0, 0, KILL),
        f(LD_ABS, 0, 0, 0),                          // syscall number
        f(JEQ, (n + 2) as u8, 0, libc::SYS_clone as u32), // -> clone block
    ];
    for (i, &nr) in ALLOWED.iter().enumerate() {
        p.push(f(JEQ, (n - i) as u8, 0, nr as u32)); // -> ALLOW
    }
    p.push(f(RET, 0, 0, ENOSYS));
    p.push(f(RET, 0, 0, ALLOW));
    // clone block: args[0] (flags, low word) must contain CLONE_THREAD.
    p.push(f(LD_ABS, 0, 0, 16));
    p.push(f(JSET, 0, 1, libc::CLONE_THREAD as u32));
    p.push(f(RET, 0, 0, ALLOW));
    p.push(f(RET, 0, 0, EPERM));
    let prog = libc::sock_fprog { len: p.len() as u16, filter: p.as_mut_ptr() };
    // Safety: the program lives until the call returns (the kernel copies it).
    let r = unsafe { libc::syscall(libc::SYS_seccomp, 1u32 /* SET_MODE_FILTER */, 1u32 /* TSYNC */, &prog as *const libc::sock_fprog) };
    match r {
        0 => Ok(()),
        r if r > 0 => Err(io::Error::other(format!("seccomp TSYNC: thread {r} could not be synchronised"))),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Confine the calling process (all threads). Returns a summary for the probe. A failure is
/// fatal: a content process must never serve pages less confined than it was asked to be.
pub fn lockdown() -> String {
    // Safety: plain prctl.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        fatal("no_new_privs", io::Error::last_os_error());
    }
    let abi = landlock().unwrap_or_else(|e| fatal("landlock", e));
    if let Err(e) = seccomp() {
        fatal("seccomp", e);
    }
    // Safety: getpid has no preconditions.
    let ns = if unsafe { libc::getpid() } == 1 { "namespaces user+pid+net+ipc" } else { "no namespaces" };
    format!("{ns}, landlock abi {abi}, seccomp allowlist")
}

fn fatal(what: &str, e: io::Error) -> ! {
    log::error!(target: "process", "sandbox {what}: {e}");
    std::process::exit(3)
}

/// Platform part of the sandbox probe: other processes reachable by signals.
pub fn probe() -> Vec<(&'static str, bool)> {
    // Safety: signal 0 only checks permission; -1 = every process we may signal.
    let signal = unsafe { libc::kill(-1, 0) } == 0;
    vec![("signal other processes", signal)]
}
