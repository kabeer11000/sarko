//! The content loop's sleep: until `ring` or a time, to within a millisecond. A channel's
//! `recv_timeout` rounds up to Windows' 15.6 ms tick, so page timers ran up to 15 ms late and
//! animation frames at 32 fps.

use std::time::Duration;

#[cfg(windows)]
pub struct Bell {
    /// Auto-reset event and high-resolution timer (null: none, the plain timeout is used). Never
    /// closed: one Bell per process.
    event: usize,
    timer: usize,
}

#[cfg(windows)]
impl Bell {
    pub fn new() -> Bell {
        use windows_sys::Win32::System::Threading::{CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, TIMER_ALL_ACCESS};
        // SAFETY: FFI without pointers to our memory.
        unsafe {
            Bell {
                event: CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize,
                timer: CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) as usize,
            }
        }
    }

    /// From any thread: end the `wait` that runs, or the next one.
    pub fn ring(&self) {
        // SAFETY: our live event.
        unsafe { windows_sys::Win32::System::Threading::SetEvent(self.event as _) };
    }

    /// None: until `ring`.
    pub fn wait(&self, d: Option<Duration>) {
        use windows_sys::Win32::System::Threading::{INFINITE, SetWaitableTimer, WaitForMultipleObjects};
        let handles = [self.event as _, self.timer as _];
        let due = -(d.map_or(0, |d| d.as_nanos().div_ceil(100).min(i64::MAX as u128) as i64)); // relative, 100 ns units
        // SAFETY: live handles; `due` outlives the call.
        unsafe {
            let timed = d.is_some() && self.timer != 0 && SetWaitableTimer(self.timer as _, &due, 0, None, std::ptr::null(), 0) != 0;
            let ms = if timed { INFINITE } else { d.map_or(INFINITE, |d| d.as_millis().min(INFINITE as u128 - 1) as u32) };
            WaitForMultipleObjects(1 + timed as u32, handles.as_ptr(), 0, ms);
        }
    }
}

#[cfg(not(windows))]
#[derive(Default)]
pub struct Bell(std::sync::Mutex<bool>, std::sync::Condvar);

#[cfg(not(windows))]
impl Bell {
    pub fn new() -> Bell {
        Bell::default()
    }

    /// From any thread: end the `wait` that runs, or the next one.
    pub fn ring(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.1.notify_one();
    }

    /// None: until `ring`.
    pub fn wait(&self, d: Option<Duration>) {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut g = match d {
            Some(d) => self.1.wait_timeout_while(g, d, |r| !*r).unwrap_or_else(|e| e.into_inner()).0,
            None => self.1.wait_while(g, |r| !*r).unwrap_or_else(|e| e.into_inner()),
        };
        *g = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn waits_precisely_and_wakes() {
        let b = std::sync::Arc::new(Bell::new());
        let t = Instant::now();
        (0..20).for_each(|_| b.wait(Some(Duration::from_millis(5))));
        let each = t.elapsed().as_secs_f64() * 1000.0 / 20.0;
        assert!((4.9..10.0).contains(&each), "{each} ms for 5 ms"); // 15.6 on the system tick
        b.ring(); // before the wait: not lost
        b.wait(None);
        let c = b.clone();
        std::thread::spawn(move || c.ring());
        b.wait(None);
    }
}
