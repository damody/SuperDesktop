//! Linux counterpart of `platform-win::common::virtual_desktop` over EWMH
//! workspaces. Desktop ids are `workspace index + 1` (0 is never valid).

use crate::x11;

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

/// Sticky windows (`_NET_WM_DESKTOP = 0xFFFFFFFF`) belong to every workspace.
const ALL_DESKTOPS: u32 = u32::MAX;

pub struct VirtualDesktopObserver(&'static x11::X11);

impl VirtualDesktopObserver {
    pub fn connect() -> Result<Self, VirtualDesktopError> {
        let connection = x11::connection().map_err(VirtualDesktopError::ManagerUnavailable)?;
        connection
            .desktop_count()
            .filter(|count| *count > 0)
            .ok_or_else(|| VirtualDesktopError::ManagerUnavailable("no EWMH workspaces".into()))?;
        Ok(Self(connection))
    }

    pub const fn capabilities(&self) -> VirtualDesktopCapabilities {
        VirtualDesktopCapabilities {
            query_window: true,
            move_window: true,
            enumerate: true,
            switch: true,
            ..VirtualDesktopCapabilities::UNAVAILABLE
        }
    }

    pub fn membership(&self, hwnd_value: isize) -> Result<VirtualDesktopMembership, VirtualDesktopError> {
        let window = x11::window_id(hwnd_value).map_err(|_| VirtualDesktopError::InvalidWindow)?;
        self.0.geometry(window).map_err(|_| VirtualDesktopError::RetiredWindow)?;
        let current = self.0.current_desktop().unwrap_or(0);
        let desktop = self.0.desktop_of(window).unwrap_or(current);
        Ok(membership(desktop, current))
    }
}

fn membership(desktop: u32, current: u32) -> VirtualDesktopMembership {
    if desktop == ALL_DESKTOPS {
        return VirtualDesktopMembership {
            desktop_id: u128::from(current) + 1,
            on_current_desktop: true,
        };
    }
    VirtualDesktopMembership {
        desktop_id: u128::from(desktop) + 1,
        on_current_desktop: desktop == current,
    }
}

pub fn probe_capabilities() -> VirtualDesktopCapabilities {
    VirtualDesktopObserver::connect().map_or(VirtualDesktopCapabilities::UNAVAILABLE, |observer| {
        observer.capabilities()
    })
}

fn checked(hwnd_value: isize, retired: bool) -> Result<VirtualDesktopObserver, VirtualDesktopError> {
    if retired {
        return Err(VirtualDesktopError::RetiredWindow);
    }
    x11::window_id(hwnd_value).map_err(|_| VirtualDesktopError::InvalidWindow)?;
    VirtualDesktopObserver::connect()
}

pub fn is_window_on_current_desktop(hwnd_value: isize, retired: bool) -> Result<bool, VirtualDesktopError> {
    Ok(checked(hwnd_value, retired)?.membership(hwnd_value)?.on_current_desktop)
}

pub fn window_desktop_id(hwnd_value: isize, retired: bool) -> Result<u128, VirtualDesktopError> {
    Ok(checked(hwnd_value, retired)?.membership(hwnd_value)?.desktop_id)
}

pub fn move_window_to_desktop(
    hwnd_value: isize,
    retired: bool,
    desktop_id: u128,
) -> Result<(), VirtualDesktopError> {
    let observer = checked(hwnd_value, retired)?;
    let index = desktop_id
        .checked_sub(1)
        .and_then(|index| u32::try_from(index).ok())
        .filter(|index| observer.0.desktop_count().is_some_and(|count| *index < count))
        .ok_or_else(|| VirtualDesktopError::OperationFailed("unknown workspace".into()))?;
    let window = x11::window_id(hwnd_value).map_err(|_| VirtualDesktopError::InvalidWindow)?;
    observer
        .0
        .move_to_desktop(window, index)
        .map_err(VirtualDesktopError::OperationFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticky_windows_are_on_the_current_desktop() {
        assert_eq!(membership(ALL_DESKTOPS, 2), VirtualDesktopMembership { desktop_id: 3, on_current_desktop: true });
        assert_eq!(membership(0, 2), VirtualDesktopMembership { desktop_id: 1, on_current_desktop: false });
        assert!(move_window_to_desktop(1, true, 1).is_err());
    }
}
