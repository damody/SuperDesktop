//! Lookups for the badges of packaged applications on taskbar buttons.

use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, PROPERTYKEY},
        Storage::Packaging::Appx::GetApplicationUserModelId,
        System::{
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW},
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::{
            Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow},
            WindowsAndMessaging::GetWindowThreadProcessId,
        },
    },
    core::{GUID, PWSTR, w},
};

const APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

/// Application identity of a window: its own setting, or else the package of its process.
pub fn window_application_id(hwnd_identity: isize) -> Option<String> {
    let hwnd = HWND(hwnd_identity as *mut _);
    // SAFETY: read-only query; the returned objects are owned by this call.
    let explicit = unsafe {
        SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd)
            .and_then(|store| store.GetValue(&APP_USER_MODEL_ID))
    }
    .ok()
    .map(|value| value.to_string())
    .filter(|value| !value.is_empty());
    explicit.or_else(|| process_application_id(hwnd))
}

fn process_application_id(hwnd: HWND) -> Option<String> {
    let mut process_id = 0;
    let mut buffer = [0_u16; 130];
    let mut length = buffer.len() as u32;
    // SAFETY: limited query handle, closed below; the length matches the buffer.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut process_id));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
        let result = GetApplicationUserModelId(
            process,
            &mut length,
            Some(PWSTR(buffer.as_mut_ptr())),
        );
        let _ = CloseHandle(process);
        result.ok().ok()?;
    }
    let text = buffer.get(..(length as usize).checked_sub(1)?)?;
    (!text.is_empty()).then(|| String::from_utf16_lossy(text))
}

/// Accent color of the user as `0xRRGGBB`, in the shade Windows uses for filled
/// controls: a lighter one on dark surfaces and a darker one on light surfaces.
pub fn accent_fill(dark: bool) -> Option<u32> {
    let mut palette = [0_u8; 32];
    let mut bytes = palette.len() as u32;
    // SAFETY: the output buffer has the announced size.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
            w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(palette.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .ok()
    .ok()?;
    if bytes as usize != palette.len() {
        return None;
    }
    // Light 3, light 2, light 1, accent, dark 1, dark 2, dark 3, complement.
    let shade = if dark { 1 } else { 4 } * 4;
    let [red, green, blue] = [palette[shade], palette[shade + 1], palette[shade + 2]].map(u32::from);
    Some(red << 16 | green << 8 | blue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_windows_have_no_application() {
        assert_eq!(window_application_id(0), None);
        assert_eq!(window_application_id(1), None);
    }
}
