//! Linux counterpart of `platform-win::common::taskbar_badge`. Packaged Windows
//! applications and their badges do not exist here.

pub fn window_application_id(_hwnd_identity: isize) -> Option<String> {
    None
}

pub fn accent_fill(_dark: bool) -> Option<u32> {
    None
}
