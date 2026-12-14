//! Process metrics for the bench suites: (private, resident) memory, CPU time, a process
//! tree's totals (the Edge comparison), the file system of a folder.

pub use imp::*;

#[cfg(windows)]
mod imp {
    use crate::ms;
    use std::path::Path;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::System::WindowsProgramming::QueryProcessCycleTime;


    /// (private bytes, working set) of a process.
    fn proc_mem(h: HANDLE) -> (usize, usize) {
        let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        let ok = unsafe { K32GetProcessMemoryInfo(h, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) };
        if ok == 0 { (0, 0) } else { (c.PrivateUsage, c.WorkingSetSize) }
    }

    fn cycles(h: HANDLE) -> u64 {
        let mut c = 0u64;
        unsafe { QueryProcessCycleTime(h, &mut c) };
        c
    }

    /// CPU time of a process in ms. GetProcessTimes only moves in 15.6 ms ticks (useless for a
    /// mostly idle process over a few seconds), so this counts CPU cycles (QueryProcessCycleTime,
    /// constant-rate reference cycles) and converts with a rate measured once by busy-spinning.
    fn proc_cpu(h: HANDLE) -> f64 {
        static PER_MS: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
        let per_ms = *PER_MS.get_or_init(|| {
            let me = unsafe { GetCurrentProcess() };
            let (c0, t0) = (cycles(me), Instant::now());
            while t0.elapsed() < Duration::from_millis(100) {
                std::hint::spin_loop();
            }
            (cycles(me) - c0) as f64 / ms(t0)
        });
        cycles(h) as f64 / per_ms
    }

    pub fn self_mem() -> (usize, usize) {
        proc_mem(unsafe { GetCurrentProcess() })
    }

    pub fn self_cpu() -> f64 {
        proc_cpu(unsafe { GetCurrentProcess() })
    }

    /// `root` and all its descendants (by parent pid).
    fn process_tree(root: u32) -> Vec<u32> {
        let mut all = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut e) != 0 {
                loop {
                    all.push((e.th32ProcessID, e.th32ParentProcessID));
                    if Process32NextW(snap, &mut e) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
        let mut tree = vec![root];
        let mut i = 0;
        while i < tree.len() {
            let p = tree[i];
            tree.extend(all.iter().filter(|(c, pp)| *pp == p && *c != p).map(|(c, _)| *c));
            i += 1;
        }
        tree
    }

    /// Sum of (private, working set, cpu ms) over a process tree.
    pub fn tree_stats(root: u32) -> (usize, usize, f64, usize) {
        let pids = process_tree(root);
        let (mut p, mut w, mut c) = (0, 0, 0.0);
        for &pid in &pids {
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if h.is_null() {
                continue;
            }
            let (pp, ww) = proc_mem(h);
            p += pp;
            w += ww;
            c += proc_cpu(h);
            unsafe { CloseHandle(h) };
        }
        (p, w, c, pids.len())
    }

    pub fn fs_name(path: &Path) -> String {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
        let root: Vec<u16> = format!("{}\\", &path.display().to_string()[..2]).encode_utf16().chain([0]).collect();
        let mut name = [0u16; 64];
        let ok = unsafe { GetVolumeInformationW(root.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), name.as_mut_ptr(), 64) };
        if ok == 0 {
            return "?".into();
        }
        let n = name.iter().position(|&c| c == 0).unwrap_or(0);
        String::from_utf16_lossy(&name[..n])
    }
}

/// Linux: /proc. "Private" is RssAnon (resident anonymous memory; Windows reports private
/// commit, which also counts untouched commitments), resident is VmRSS. CPU: this process's
/// CPU clock (ns), or utime + stime of /proc/<pid>/stat (clock ticks) for other processes.
#[cfg(target_os = "linux")]
mod imp {
    use std::path::Path;

    fn status_kb(pid: &str, field: &str) -> usize {
        let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        s.lines().find_map(|l| l.strip_prefix(field)?.trim().strip_suffix("kB")?.trim().parse().ok()).unwrap_or(0)
    }

    fn mem(pid: &str) -> (usize, usize) {
        (status_kb(pid, "RssAnon:") << 10, status_kb(pid, "VmRSS:") << 10)
    }

    pub fn self_mem() -> (usize, usize) {
        mem("self")
    }

    pub fn self_cpu() -> f64 {
        blitz_arena::common::process_cpu_ms()
    }

    /// (ppid, cpu ms) from /proc/<pid>/stat (fields after the parenthesised name).
    fn stat(pid: u32) -> Option<(u32, f64)> {
        let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let f: Vec<&str> = s.rsplit_once(')')?.1.split_whitespace().collect();
        // Safety: sysconf only reads a constant.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let ticks = f.get(11)?.parse::<f64>().ok()? + f.get(12)?.parse::<f64>().ok()?;
        Some((f.get(1)?.parse().ok()?, ticks * 1000.0 / hz))
    }

    /// Sum of (private, resident, cpu ms, processes) over `root` and its descendants.
    pub fn tree_stats(root: u32) -> (usize, usize, f64, usize) {
        let all: Vec<(u32, u32, f64)> = std::fs::read_dir("/proc")
            .map(|d| d.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok()).filter_map(|p| stat(p).map(|(pp, c)| (p, pp, c))).collect())
            .unwrap_or_default();
        let mut tree = vec![root];
        let mut i = 0;
        while i < tree.len() {
            let p = tree[i];
            tree.extend(all.iter().filter(|(c, pp, _)| *pp == p && *c != p).map(|(c, _, _)| *c));
            i += 1;
        }
        let (mut p, mut w, mut c) = (0, 0, 0.0);
        for &pid in &tree {
            let (pp, ww) = mem(&pid.to_string());
            p += pp;
            w += ww;
            c += all.iter().find(|e| e.0 == pid).map_or(0.0, |e| e.2);
        }
        (p, w, c, tree.len())
    }

    /// File system type of the folder (statfs magic).
    pub fn fs_name(path: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        // The folder may not exist yet: its nearest existing ancestor is on the same mount.
        let path = path.ancestors().find(|p| p.exists()).unwrap_or(path);
        let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return "?".into() };
        // Safety: statfs fills `s`.
        let mut s: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 {
            return "?".into();
        }
        match s.f_type as u32 {
            0xEF53 => "ext4".into(),
            0x5846_5342 => "xfs".into(),
            0x9123_683E => "btrfs".into(),
            0x0102_1994 => "tmpfs".into(),
            0x2011_BAB0 => "exfat".into(),
            0x7366_746E => "ntfs3".into(),
            0x794C_7630 => "overlay".into(),
            t => format!("{t:#x}"),
        }
    }
}
