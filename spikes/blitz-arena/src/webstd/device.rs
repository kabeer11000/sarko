//! Device facts web APIs report (recaptcha stream, tasks/recaptcha.md): the machine's real
//! values, read from the OS at the time a context boots.

/// navigator.deviceMemory (Device Memory API): the physical RAM in GiB, rounded down to a power
/// of two and clamped to 0.25..=8 as Chromium reports it (the spec leaves the bounds to the
/// implementation; the coarse value limits fingerprinting).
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

#[cfg(windows)]
fn physical_ram_bytes() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // Safety: m is a properly sized MEMORYSTATUSEX with dwLength set, as the API requires.
    if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 { m.ullTotalPhys } else { 0 }
}

#[cfg(not(windows))]
fn physical_ram_bytes() -> u64 {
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
