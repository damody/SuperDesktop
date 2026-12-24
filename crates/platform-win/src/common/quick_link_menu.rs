//! The menu that a right-click on the Start button opens. Windows keeps its
//! entries as shortcuts in the WinX folder of the user profile.

use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::PathBuf};

use windows::{
    Win32::{
        Foundation::{HWND, POINT},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
        },
        UI::{
            Shell::{SHFILEINFOW, SHGFI_DISPLAYNAME, SHGetFileInfoW, ShellExecuteW},
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow,
                GetCursorPos, MF_SEPARATOR, MF_STRING, PostMessageW, SW_SHOWNORMAL,
                SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
                TrackPopupMenu, WM_NULL, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{PCSTR, PCWSTR, w},
};

fn wide(path: &std::path::Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Shortcut groups from the top of the menu to its bottom.
fn quick_link_groups() -> Vec<Vec<PathBuf>> {
    let Ok(local) = super::desktop::known_folder(&windows::Win32::UI::Shell::FOLDERID_LocalAppData)
    else {
        return Vec::new();
    };
    let root = local.join(r"Microsoft\Windows\WinX");
    let shortcuts = |directory: &std::path::Path| {
        let mut entries = std::fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("lnk")))
            .collect::<Vec<_>>();
        // Windows lists every group from its last shortcut to its first.
        entries.sort();
        entries.reverse();
        entries
    };
    let mut groups = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    groups.sort();
    groups.reverse();
    groups
        .iter()
        .map(|group| shortcuts(group))
        .filter(|group| !group.is_empty())
        .collect()
}

fn display_name(path: &std::path::Path) -> String {
    let file = wide(path);
    let mut info = SHFILEINFOW::default();
    // SAFETY: the path is NUL-terminated and `info` has the declared size.
    let found = unsafe {
        SHGetFileInfoW(
            PCWSTR(file.as_ptr()),
            Default::default(),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        )
    };
    let length = info.szDisplayName.iter().position(|&unit| unit == 0).unwrap_or(0);
    if found != 0 && length != 0 {
        String::from_utf16_lossy(&info.szDisplayName[..length])
    } else {
        path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }
}

/// Reads the "Run as administrator" flag of a shortcut file.
fn runs_as_administrator(shortcut: &std::path::Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 22];
    std::fs::File::open(shortcut)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| header[21] & 0x20 != 0)
}

/// Lets the menu follow the dark theme of Windows where the system supports it.
fn allow_dark_menu() {
    type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
    // SAFETY: uxtheme stays loaded in every process with windows. Ordinal 135
    // has this signature since Windows 10 1903.
    unsafe {
        if let Ok(theme) = GetModuleHandleW(w!("uxtheme.dll"))
            && let Some(set_mode) = GetProcAddress(theme, PCSTR(135 as *const u8))
        {
            let set_mode: SetPreferredAppMode = std::mem::transmute(set_mode);
            set_mode(1);
        }
    }
}

/// Shows the menu at the pointer and opens the chosen entry.
pub fn show_quick_link_menu(administrator_suffix: &str) -> bool {
    let administrator_suffix = administrator_suffix.to_owned();
    let groups = quick_link_groups();
    if groups.is_empty() {
        return false;
    }
    std::thread::Builder::new()
        .name("superdesktop-quick-link-menu".into())
        .spawn(move || {
            // SAFETY: the menu, its owner window and COM belong to this thread
            // and are released before it ends.
            unsafe {
                let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
                allow_dark_menu();
                let entries = groups.iter().flatten().collect::<Vec<_>>();
                if let Ok(menu) = CreatePopupMenu() {
                    let mut id = 0usize;
                    for (index, group) in groups.iter().enumerate() {
                        if index != 0 {
                            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                        }
                        for shortcut in group {
                            id += 1;
                            let mut name = display_name(shortcut);
                            if runs_as_administrator(shortcut) {
                                name = format!("{name} {administrator_suffix}");
                            }
                            let name = name
                                .encode_utf16()
                                .chain(Some(0))
                                .collect::<Vec<_>>();
                            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(name.as_ptr()));
                        }
                    }
                    let mut point = POINT::default();
                    let _ = GetCursorPos(&mut point);
                    if let Ok(owner) = CreateWindowExW(
                        WS_EX_TOOLWINDOW,
                        w!("STATIC"),
                        PCWSTR::null(),
                        WS_POPUP,
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        None,
                        None,
                    ) {
                        // A menu closes on an outside click only for the foreground window.
                        let _ = SetForegroundWindow(owner);
                        let chosen = TrackPopupMenu(
                            menu,
                            TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                            point.x,
                            point.y,
                            None,
                            owner,
                            None,
                        )
                        .0 as usize;
                        let _ = PostMessageW(Some(owner), WM_NULL, Default::default(), Default::default());
                        if let Some(shortcut) = chosen.checked_sub(1).and_then(|index| entries.get(index)) {
                            let file = wide(shortcut);
                            ShellExecuteW(
                                Some(HWND(std::ptr::null_mut::<c_void>())),
                                w!("open"),
                                PCWSTR(file.as_ptr()),
                                PCWSTR::null(),
                                PCWSTR::null(),
                                SW_SHOWNORMAL,
                            );
                        }
                        let _ = DestroyWindow(owner);
                    }
                    let _ = DestroyMenu(menu);
                }
                if initialized {
                    CoUninitialize();
                }
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_run_from_the_last_folder_and_shortcut_to_the_first() {
        let groups = quick_link_groups();
        for group in &groups {
            assert!(group.windows(2).all(|pair| pair[0] > pair[1]));
            assert!(group.iter().all(|path| !display_name(path).is_empty()));
        }
        assert!(groups.windows(2).all(|pair| pair[0][0].parent() > pair[1][0].parent()));
    }
}
