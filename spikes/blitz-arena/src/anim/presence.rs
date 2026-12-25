//! What the OS says about who sees the window and how much energy to spend (anim/throttle.rs).
//! When unsure every query says "visible, not saving": a frozen window on screen is worse than
//! wasted frames.
//!
//! Windows: covered by other windows, cloaked (another virtual desktop), display off, session
//! locked, energy saver. macOS (NSWindow.occlusionState, NSProcessInfo.isLowPowerModeEnabled)
//! and Linux (Wayland frame callbacks, power-profiles-daemon) are not asked yet.
//!
//! Hibernation: process-global OS state only; nothing here reaches an arena.

pub use os::{energy_saver, hidden};

#[cfg(not(windows))]
mod os {
    pub fn hidden(_hwnd: usize) -> bool {
        false
    }
    pub fn energy_saver() -> bool {
        false
    }
}

#[cfg(windows)]
mod os {
    use std::sync::Once;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, CombineRgn, CreateRectRgn, CreateRectRgnIndirect, DeleteObject, GetWindowRgnBox, NULLREGION, RGN_DIFF};
    use windows_sys::Win32::System::Power::{DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, GetSystemPowerStatus, POWERBROADCAST_SETTING, PowerSettingRegisterNotification, SYSTEM_POWER_STATUS};
    use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_SWITCHDESKTOP, OpenInputDesktop};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, GWL_EXSTYLE, GW_HWNDPREV, GetClientRect, GetWindow, GetWindowLongW, IsIconic, IsWindowVisible, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TRANSPARENT};

    static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn power_event(_ctx: *const core::ffi::c_void, _kind: u32, setting: *const core::ffi::c_void) -> u32 {
        // SAFETY: for a power setting notification `setting` is a POWERBROADCAST_SETTING whose
        // data starts with the display state (0 off, 1 on, 2 dimmed).
        if let Some(s) = unsafe { (setting as *const POWERBROADCAST_SETTING).as_ref() } {
            DISPLAY_OFF.store(s.Data[0] == 0, Ordering::Relaxed);
        }
        0
    }

    fn watch_display() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            const GUID_CONSOLE_DISPLAY_STATE: windows_sys::core::GUID = windows_sys::core::GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);
            // Lives as long as the process (never unregistered).
            let params = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(power_event), Context: std::ptr::null_mut() }));
            let mut handle = std::ptr::null_mut();
            // SAFETY: `params` is leaked, so it outlives the registration.
            unsafe { PowerSettingRegisterNotification(&GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_CALLBACK, params as *mut _ as *mut _, &mut handle) };
        });
    }

    fn locked() -> bool {
        // SAFETY: the handle is closed again; the input desktop of a locked session refuses us.
        unsafe {
            let d = OpenInputDesktop(0, 0, DESKTOP_SWITCHDESKTOP);
            if d.is_null() {
                return true;
            }
            CloseDesktop(d);
        }
        false
    }

    fn attribute<T: Default>(hwnd: HWND, attribute: i32) -> T {
        let mut v = T::default();
        // SAFETY: `v` has the size passed; a failure leaves the default.
        unsafe { DwmGetWindowAttribute(hwnd, attribute as u32, &mut v as *mut T as *mut _, std::mem::size_of::<T>() as u32) };
        v
    }

    /// Opaque windows above `hwnd` leave none of its client area.
    fn covered(hwnd: HWND) -> bool {
        // SAFETY: window queries on handles that may go stale (they then answer nothing); the
        // regions are deleted below.
        unsafe {
            let (mut r, mut origin) = (RECT::default(), POINT::default());
            if GetClientRect(hwnd, &mut r) == 0 || ClientToScreen(hwnd, &mut origin) == 0 || r.right <= 0 || r.bottom <= 0 {
                return false;
            }
            let left = CreateRectRgn(origin.x, origin.y, origin.x + r.right, origin.y + r.bottom);
            let scratch = CreateRectRgn(0, 0, 0, 0);
            let (mut above, mut none) = (GetWindow(hwnd, GW_HWNDPREV), false);
            // Bounded: the z-order can change under the walk.
            for _ in 0..1000 {
                if above.is_null() || none {
                    break;
                }
                let w = above;
                above = GetWindow(w, GW_HWNDPREV);
                // Invisible, see-through, click-through and shaped windows cover nothing.
                if IsWindowVisible(w) == 0
                    || IsIconic(w) != 0
                    || GetWindowLongW(w, GWL_EXSTYLE) as u32 & (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP) != 0
                    || attribute::<u32>(w, DWMWA_CLOAKED) != 0
                    || GetWindowRgnBox(w, &mut RECT::default()) != 0
                {
                    continue;
                }
                // The visible frame, without the invisible resize borders.
                let b: Bounds = attribute(w, DWMWA_EXTENDED_FRAME_BOUNDS);
                let cover = CreateRectRgnIndirect(&b.0);
                none = CombineRgn(scratch, left, cover, RGN_DIFF) == NULLREGION;
                CombineRgn(left, scratch, std::ptr::null_mut(), windows_sys::Win32::Graphics::Gdi::RGN_COPY);
                DeleteObject(cover);
            }
            DeleteObject(left);
            DeleteObject(scratch);
            none
        }
    }

    #[derive(Default)]
    struct Bounds(RECT);

    /// Nobody can see the window `hwnd` (minimized is asked separately).
    pub fn hidden(hwnd: usize) -> bool {
        watch_display();
        DISPLAY_OFF.load(Ordering::Relaxed) || attribute::<u32>(hwnd as HWND, DWMWA_CLOAKED) != 0 || locked() || covered(hwnd as HWND)
    }

    /// Energy saver is on (the user's choice; running on battery alone is not).
    pub fn energy_saver() -> bool {
        let mut s = SYSTEM_POWER_STATUS::default();
        // SAFETY: FFI with a correctly sized out struct.
        unsafe { GetSystemPowerStatus(&mut s) != 0 && s.SystemStatusFlag == 1 }
    }
}
