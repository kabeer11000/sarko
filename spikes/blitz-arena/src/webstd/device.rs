//! Device facts web APIs report (recaptcha stream, tasks/recaptcha.md): the machine's real
//! values, read from the OS when asked. JS side: webstd/device.js; navigator.deviceMemory is
//! handed over at boot (jsdom.rs navigator_globals).
//!
//! Ops (recaptcha range 1210..=1219; 1210 is innerText):
//! 1211 battery() -> [charging 0/1, level 0..1, chargingTime s, dischargingTime s] (-1 = Infinity)
//! 1212 storageEstimate(page url) -> [usage bytes, quota bytes]

use crate::engine::Root;
use crate::js::{Arg, Ret};

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let _ = p;
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        1211 => Ret::List(battery().to_vec()),
        1212 => {
            let usage = crate::web::store::usage(arg(0).str()) as f64;
            Ret::List(vec![usage, quota_bytes() as f64])
        }
        _ => Ret::Throw(format!("unknown device op {op}")),
    }
}

/// navigator.deviceMemory (Device Memory API): the physical RAM in GiB as Chromium
/// approximates it (the nearer power of two, clamped to 0.25..=8; the spec leaves the bounds
/// to the implementation, and the coarse value limits fingerprinting).
pub fn device_memory_gib() -> f64 {
    clamp_gib(physical_ram_bytes())
}

fn clamp_gib(bytes: u64) -> f64 {
    if bytes == 0 {
        return 8.0; // unknown: Chromium's upper bound
    }
    let gib = bytes as f64 / (1u64 << 30) as f64;
    // A machine sold as 16 GB shows slightly less (reserved memory): the nearer of the powers
    // of two around it (ties go down), as Chromium approximates it, then clamped.
    let lower = 2f64.powf(gib.log2().floor());
    let p = if gib - lower <= 2.0 * lower - gib { lower } else { 2.0 * lower };
    p.clamp(0.25, 8.0)
}

/// Battery Status API values from the OS power status. A machine without a battery reports
/// what browsers report for one on mains power: charging, full, chargingTime 0.
fn battery() -> [f64; 4] {
    battery_of(power_status())
}

/// (AC line 0 off / 1 on / 255 unknown, battery flag (128 = none), percent (255 = unknown),
/// seconds left (u32::MAX = unknown)).
fn battery_of((ac, flag, percent, left): (u8, u8, u8, u32)) -> [f64; 4] {
    const INF: f64 = -1.0;
    if flag & 128 != 0 || flag == 255 {
        return [1.0, 1.0, 0.0, INF];
    }
    let level = if percent <= 100 { f64::from(percent) / 100.0 } else { 1.0 };
    let charging = ac != 0; // unknown counts as mains, like a desktop
    let charging_time = if charging && level >= 1.0 { 0.0 } else { INF }; // the OS gives no time to full
    let discharging_time = if !charging && left != u32::MAX { f64::from(left) } else { INF };
    [f64::from(u8::from(charging)), level, charging_time, discharging_time]
}

/// StorageManager.estimate() quota: Chromium grants an origin 60% of the disk holding the
/// profile (a best-effort bucket); the exact figure is per implementation.
fn quota_bytes() -> u64 {
    disk_total_bytes(&crate::engine::data_dir()) / 10 * 6
}

#[cfg(windows)]
fn physical_ram_bytes() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // Safety: a zeroed MEMORYSTATUSEX is a valid value (plain integers).
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // Safety: m is a properly sized MEMORYSTATUSEX with dwLength set, as the API requires.
    if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 { m.ullTotalPhys } else { 0 }
}

#[cfg(windows)]
fn power_status() -> (u8, u8, u8, u32) {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // Safety: a zeroed SYSTEM_POWER_STATUS is a valid value (plain integers).
    let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // Safety: s is a valid out pointer for the call.
    if unsafe { GetSystemPowerStatus(&mut s) } == 0 {
        return (1, 128, 255, u32::MAX);
    }
    (s.ACLineStatus, s.BatteryFlag, s.BatteryLifePercent, s.BatteryLifeTime)
}

#[cfg(windows)]
fn disk_total_bytes(dir: &std::path::Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // Safety: wide is NUL-terminated; the three out pointers are valid u64s.
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) } != 0 { total } else { 0 }
}

#[cfg(not(windows))]
fn physical_ram_bytes() -> u64 {
    0
}

#[cfg(not(windows))]
fn power_status() -> (u8, u8, u8, u32) {
    (1, 128, 255, u32::MAX)
}

#[cfg(not(windows))]
fn disk_total_bytes(_: &std::path::Path) -> u64 {
    0
}

#[test]
fn device_memory_rounds_and_clamps() {
    const G: u64 = 1 << 30;
    assert_eq!(clamp_gib(0), 8.0);
    assert_eq!(clamp_gib(G / 8), 0.25);
    assert_eq!(clamp_gib(G * 3 / 2 + 1), 2.0);
    assert_eq!(clamp_gib(G * 3), 2.0); // a tie goes down
    assert_eq!(clamp_gib(G * 15 + G / 2), 8.0); // a 16 GB machine
    assert_eq!(clamp_gib(G * 4 - G / 5), 4.0); // 4 GB less reserved memory
    assert_eq!(clamp_gib(G * 64), 8.0);
}

#[test]
fn battery_values() {
    assert_eq!(battery_of((1, 128, 255, u32::MAX)), [1.0, 1.0, 0.0, -1.0]); // desktop
    assert_eq!(battery_of((0, 1, 80, 3600)), [0.0, 0.8, -1.0, 3600.0]); // on battery
    assert_eq!(battery_of((1, 8, 100, u32::MAX)), [1.0, 1.0, 0.0, -1.0]); // plugged, full
    assert_eq!(battery_of((1, 8, 40, u32::MAX)), [1.0, 0.4, -1.0, -1.0]); // charging
}
