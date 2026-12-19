//! Documented `IVirtualDesktopManager` adapter with owned results.

use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, GetShellWindow, IsWindow};
use windows::core::GUID;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VirtualDesktopCapabilities {
    pub query_window: bool,
    pub move_window: bool,
    pub enumerate: bool,
    pub switch: bool,
    pub create: bool,
    pub remove: bool,
    pub rename: bool,
}

impl VirtualDesktopCapabilities {
    pub const UNAVAILABLE: Self = Self {
        query_window: false,
        move_window: false,
        enumerate: false,
        switch: false,
        create: false,
        remove: false,
        rename: false,
    };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VirtualDesktopError {
    InvalidWindow,
    RetiredWindow,
    ManagerUnavailable(String),
    OperationFailed(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VirtualDesktopMembership {
    pub desktop_id: u128,
    pub on_current_desktop: bool,
}

/// Reuse the documented COM manager for a single observation on its calling thread.
pub struct VirtualDesktopObserver(IVirtualDesktopManager);

impl VirtualDesktopObserver {
    pub fn connect() -> Result<Self, VirtualDesktopError> {
        manager().map(Self)
    }

    pub const fn capabilities(&self) -> VirtualDesktopCapabilities {
        VirtualDesktopCapabilities {
            query_window: true,
            move_window: true,
            ..VirtualDesktopCapabilities::UNAVAILABLE
        }
    }

    pub fn membership(
        &self,
        hwnd_value: isize,
    ) -> Result<VirtualDesktopMembership, VirtualDesktopError> {
        let hwnd = admitted_window(hwnd_value, false)?;
        if unsafe { hwnd == GetDesktopWindow() || hwnd == GetShellWindow() } {
            return Err(VirtualDesktopError::InvalidWindow);
        }
        // SAFETY: both methods read one live, top-level window on this COM apartment.
        unsafe {
            let desktop_id = self
                .0
                .GetWindowDesktopId(hwnd)
                .map_err(operation_failed)?
                .to_u128();
            let on_current_desktop = self
                .0
                .IsWindowOnCurrentVirtualDesktop(hwnd)
                .map_err(operation_failed)?
                .as_bool();
            Ok(VirtualDesktopMembership {
                desktop_id,
                on_current_desktop,
            })
        }
    }
}

pub fn probe_capabilities() -> VirtualDesktopCapabilities {
    VirtualDesktopObserver::connect().map_or(VirtualDesktopCapabilities::UNAVAILABLE, |observer| {
        observer.capabilities()
    })
}

fn operation_failed(error: windows::core::Error) -> VirtualDesktopError {
    VirtualDesktopError::OperationFailed(error.to_string())
}

pub fn is_window_on_current_desktop(
    hwnd_value: isize,
    retired: bool,
) -> Result<bool, VirtualDesktopError> {
    let hwnd = admitted_window(hwnd_value, retired)?;
    let manager = manager()?;
    // SAFETY: The admitted HWND is observation-only and the COM interface owns
    // its own lifetime. No native pointer escapes this function.
    unsafe { manager.IsWindowOnCurrentVirtualDesktop(hwnd) }
        .map(|value| value.as_bool())
        .map_err(operation_failed)
}

pub fn window_desktop_id(hwnd_value: isize, retired: bool) -> Result<u128, VirtualDesktopError> {
    let hwnd = admitted_window(hwnd_value, retired)?;
    let manager = manager()?;
    unsafe { manager.GetWindowDesktopId(hwnd) }
        .map(|id| id.to_u128())
        .map_err(operation_failed)
}

pub fn move_window_to_desktop(
    hwnd_value: isize,
    retired: bool,
    desktop_id: u128,
) -> Result<(), VirtualDesktopError> {
    let hwnd = admitted_window(hwnd_value, retired)?;
    let manager = manager()?;
    let desktop_id = GUID::from_u128(desktop_id);
    unsafe { manager.MoveWindowToDesktop(hwnd, &desktop_id) }.map_err(operation_failed)
}

fn manager() -> Result<IVirtualDesktopManager, VirtualDesktopError> {
    unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }
        .map_err(|error| VirtualDesktopError::ManagerUnavailable(error.to_string()))
}

fn admitted_window(hwnd_value: isize, retired: bool) -> Result<HWND, VirtualDesktopError> {
    if retired {
        return Err(VirtualDesktopError::RetiredWindow);
    }
    let hwnd = HWND(hwnd_value as *mut c_void);
    if unsafe { IsWindow(Some(hwnd)).as_bool() } {
        Ok(hwnd)
    } else {
        Err(VirtualDesktopError::InvalidWindow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_and_retired_windows_fail_before_com() {
        assert_eq!(
            window_desktop_id(0, false),
            Err(VirtualDesktopError::InvalidWindow)
        );
        assert_eq!(
            move_window_to_desktop(1, true, 1),
            Err(VirtualDesktopError::RetiredWindow)
        );
        let capabilities = probe_capabilities();
        assert!(
            !capabilities.enumerate
                && !capabilities.switch
                && !capabilities.create
                && !capabilities.remove
                && !capabilities.rename
        );
    }

    #[test]
    #[ignore = "queries a real window on the interactive Windows virtual desktop"]
    fn native_observer_reports_membership_of_an_owned_window() {
        use std::time::{Duration, Instant};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .expect("initialize test COM apartment");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                w!("STATIC"),
                w!("Desktop membership fixture"),
                WS_OVERLAPPEDWINDOW,
                40,
                40,
                120,
                40,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create isolated window");
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let observation = VirtualDesktopObserver::connect().and_then(|observer| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let mut message = MSG::default();
                while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
                let result = observer.membership(hwnd.0 as isize);
                if result.is_ok() || Instant::now() >= deadline {
                    break result;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        unsafe { DestroyWindow(hwnd) }.unwrap();
        unsafe { CoUninitialize() };
        let membership = observation.expect("Windows reports native membership");
        assert!(membership.on_current_desktop);
        println!("Windows reported desktop {:032x}", membership.desktop_id);
    }
}
