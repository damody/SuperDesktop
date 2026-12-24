//! Owned Windows desktop namespace, association, and watcher callback adapters.

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY,
    RegGetValueW,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_PublicDesktop, IShellLinkDataList, IShellLinkW, KF_FLAG_DEFAULT,
    SEE_MASK_INVOKEIDLIST, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath,
    SLDF_HAS_DARWINID, SLDF_RUNAS_USER, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_BOTTOM, IsWindow,
    SHOW_WINDOW_CMD, SPI_GETDESKWALLPAPER, SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
    SystemParametersInfoW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{GUID, Interface, PCWSTR, w};

use super::ffi_boundary::{CallbackFence, CallbackResult};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopOrigin {
    User,
    Public,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedDesktopEntry {
    pub stable_identity: String,
    pub display_name: String,
    pub canonical_path: PathBuf,
    pub origin: DesktopOrigin,
    pub folder: bool,
    pub hidden: bool,
    pub system: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopPlatformError {
    KnownFolder(String),
    Enumeration(String),
    Identity(String),
    Association(String),
    Window(String),
    Wallpaper(String),
}

/// The first-party setup and NSIS releases register their installation
/// directories in different registry views.
pub fn registered_superexplorer_executables() -> impl Iterator<Item = PathBuf> {
    [RRF_SUBKEY_WOW6464KEY, RRF_SUBKEY_WOW6432KEY]
        .into_iter()
        .filter_map(|view| {
            let flags = RRF_RT_REG_SZ | view;
            let subkey = w!(r"Software\SuperExplorer");
            let name = w!("InstallDir");
            let mut bytes = 0u32;
            // SAFETY: this read-only lookup first measures the UTF-16 value.
            let status = unsafe {
                RegGetValueW(HKEY_LOCAL_MACHINE, subkey, name, flags, None, None, Some(&mut bytes))
            };
            if status.0 != 0
                || !(2..=65_536).contains(&bytes)
                || !bytes.is_multiple_of(2)
            {
                return None;
            }
            let mut buffer = vec![0u16; bytes as usize / 2];
            // SAFETY: the allocated buffer holds exactly the advertised byte capacity.
            let status = unsafe {
                RegGetValueW(
                    HKEY_LOCAL_MACHINE,
                    subkey,
                    name,
                    flags,
                    None,
                    Some(buffer.as_mut_ptr().cast()),
                    Some(&mut bytes),
                )
            };
            if status.0 != 0 || !bytes.is_multiple_of(2) {
                return None;
            }
            let value = buffer.get(..bytes as usize / 2)?.strip_suffix(&[0])?;
            if value.contains(&0) {
                return None;
            }
            let directory = PathBuf::from(std::ffi::OsString::from_wide(value));
            directory.is_absolute().then(|| directory.join("SuperExplorer.exe"))
        })
}

pub fn current_wallpaper_path() -> Result<PathBuf, DesktopPlatformError> {
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: The output buffer is writable for the declared UTF-16 capacity;
    // SPI_GETDESKWALLPAPER is an observation-only query.
    unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buffer.len() as u32,
            Some(buffer.as_mut_ptr().cast()),
            Default::default(),
        )
    }
    .map_err(|error| DesktopPlatformError::Wallpaper(error.to_string()))?;
    let length = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    let path = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]));
    if !path.is_file() {
        return Err(DesktopPlatformError::Wallpaper(
            "wallpaper-path-unavailable".into(),
        ));
    }
    Ok(path)
}

/// Applies the native portion of the desktop-surface contract to a GPUI-owned
/// HWND. Ownership and destruction remain with GPUI.
pub fn configure_and_show_desktop_window(
    hwnd_value: isize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<(), DesktopPlatformError> {
    let hwnd = HWND(hwnd_value as *mut c_void);
    let mut owner_pid = 0;
    // SAFETY: All operations are limited to a live HWND owned by this process.
    // The function changes styles/z-order but neither borrows nor destroys it.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err(DesktopPlatformError::Window("invalid-hwnd".into()));
        }
        GetWindowThreadProcessId(hwnd, Some(&mut owner_pid));
        if owner_pid != GetCurrentProcessId() {
            return Err(DesktopPlatformError::Window("foreign-hwnd".into()));
        }
        let existing = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let required = (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0 as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, existing | required);
        let applied = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if applied & required != required {
            return Err(DesktopPlatformError::Window(
                "desktop-window-style-not-applied".into(),
            ));
        }
        SetWindowPos(
            hwnd,
            Some(HWND_BOTTOM),
            left,
            top,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
        .map_err(|error| DesktopPlatformError::Window(error.to_string()))?;
    }
    Ok(())
}

pub fn enumerate_known_desktops() -> Result<Vec<OwnedDesktopEntry>, DesktopPlatformError> {
    let (user, public) = known_desktop_roots()?;
    let mut entries = enumerate_directory(&user, DesktopOrigin::User)?;
    entries.extend(enumerate_directory(&public, DesktopOrigin::Public)?);
    Ok(entries)
}

pub fn known_desktop_roots() -> Result<(PathBuf, PathBuf), DesktopPlatformError> {
    Ok((
        known_folder(&FOLDERID_Desktop)?,
        known_folder(&FOLDERID_PublicDesktop)?,
    ))
}

pub(super) fn known_folder(id: &GUID) -> Result<PathBuf, DesktopPlatformError> {
    // SAFETY: The GUID is a valid static known-folder identifier; the returned
    // CoTaskMem allocation is copied to Rust-owned text and freed exactly once.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)
            .map_err(|error| DesktopPlatformError::KnownFolder(error.to_string()))?;
        let result = path
            .to_string()
            .map(PathBuf::from)
            .map_err(|error| DesktopPlatformError::KnownFolder(error.to_string()));
        CoTaskMemFree(Some(path.0.cast::<c_void>()));
        result
    }
}

fn enumerate_directory(
    path: &Path,
    origin: DesktopOrigin,
) -> Result<Vec<OwnedDesktopEntry>, DesktopPlatformError> {
    let mut entries = Vec::new();
    let directory =
        fs::read_dir(path).map_err(|error| DesktopPlatformError::Enumeration(error.to_string()))?;
    for entry in directory {
        let entry = entry.map_err(|error| DesktopPlatformError::Enumeration(error.to_string()))?;
        let canonical_path = entry
            .path()
            .canonicalize()
            .map_err(|error| DesktopPlatformError::Enumeration(error.to_string()))?;
        let metadata = entry
            .metadata()
            .map_err(|error| DesktopPlatformError::Enumeration(error.to_string()))?;
        let attributes = std::os::windows::fs::MetadataExt::file_attributes(&metadata);
        entries.push(OwnedDesktopEntry {
            stable_identity: stable_file_identity(&canonical_path)?,
            display_name: entry.file_name().to_string_lossy().into_owned(),
            canonical_path,
            origin,
            folder: metadata.is_dir(),
            hidden: attributes & 0x2 != 0,
            system: attributes & 0x4 != 0,
        });
    }
    entries.sort_by(|left, right| left.stable_identity.cmp(&right.stable_identity));
    Ok(entries)
}

pub fn stable_file_identity(path: &Path) -> Result<String, DesktopPlatformError> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: The UTF-16 path is NUL-terminated and lives for the call. The
    // returned handle is closed exactly once after initialized metadata is read.
    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map_err(|error| DesktopPlatformError::Identity(error.to_string()))?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let result = GetFileInformationByHandle(handle, &mut info)
            .map(|()| {
                format!(
                    "winfile:{:08X}:{:08X}{:08X}",
                    info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
                )
            })
            .map_err(|error| DesktopPlatformError::Identity(error.to_string()));
        let _ = CloseHandle(handle);
        result
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssociationAdmission {
    Launched,
    ValidationFailed,
    LaunchFailed,
}

pub fn launch_association(path: &Path) -> Result<AssociationAdmission, DesktopPlatformError> {
    launch_association_with_show(path, SW_HIDE, false)
}

pub fn is_desktop_executable_path(path: &Path) -> bool {
    path.is_absolute()
        && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        && !path.as_os_str().encode_wide().any(|unit| unit == 0)
}

/// Resolves an application path to the same executable identity used by live taskbar windows.
pub fn taskbar_pin_target(source: &Path) -> Option<String> {
    let target = if is_desktop_executable_path(source) {
        source.to_owned()
    } else if source.is_absolute()
        && source.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
        && !source.as_os_str().encode_wide().any(|unit| unit == 0)
    {
        plain_shortcut_executable(source)?
    } else {
        return None;
    };
    let canonical = target.canonicalize().ok()?;
    if !is_desktop_executable_path(&canonical) || !canonical.is_file() {
        return None;
    }
    let wide = super::icon::shell_compatible_path(&canonical);
    let ordinary = String::from_utf16(&wide[..wide.len() - 1]).ok()?;
    if Path::new(&ordinary).is_absolute() {
        Some(ordinary)
    } else {
        canonical.into_os_string().into_string().ok()
    }
}

fn plain_shortcut_executable(source: &Path) -> Option<PathBuf> {
    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: balances the successful COM initialization on this thread.
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    // SAFETY: all shortcut COM interfaces are released before this apartment.
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if initialized.is_err() && initialized != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
        return None;
    }
    let _apartment = Apartment(initialized.is_ok());
    let source = super::icon::shell_compatible_path(source);
    // SAFETY: the supplied path and buffers stay live for the synchronous, read-only calls.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(PCWSTR(source.as_ptr()), STGM_READ).ok()?;
        let options: IShellLinkDataList = link.cast().ok()?;
        if options.GetFlags().ok()? & (SLDF_HAS_DARWINID.0 | SLDF_RUNAS_USER.0) as u32 != 0
            || link.GetShowCmd().ok()? != SW_SHOWNORMAL
        {
            return None;
        }
        let mut buffer = vec![0_u16; 32_768];
        link.GetArguments(&mut buffer).ok()?;
        if buffer[0] != 0 {
            return None;
        }
        link.GetPath(&mut buffer, std::ptr::null_mut(), 0).ok()?;
        let length = buffer.iter().position(|unit| *unit == 0)?;
        let target = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]));
        if !is_desktop_executable_path(&target) {
            return None;
        }
        buffer.fill(0);
        link.GetWorkingDirectory(&mut buffer).ok()?;
        if buffer[0] != 0 {
            let length = buffer.iter().position(|unit| *unit == 0)?;
            let directory = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]));
            let canonical = target.canonicalize().ok()?;
            let directory = directory.canonicalize().ok()?;
            if !canonical.parent()?.to_str()?.eq_ignore_ascii_case(directory.to_str()?) {
                return None;
            }
        }
        Some(target)
    }
}

pub fn launch_desktop_application(path: &Path) -> Result<AssociationAdmission, DesktopPlatformError> {
    if !is_desktop_executable_path(path) {
        return Ok(AssociationAdmission::ValidationFailed);
    }
    launch_association_with_show(path, SW_SHOWNORMAL, true)
}

/// Starts the application with the "Run as administrator" consent prompt.
pub fn launch_desktop_application_elevated(path: &Path) -> Result<AssociationAdmission, DesktopPlatformError> {
    if !is_desktop_executable_path(path) || !path.is_file() {
        return Ok(AssociationAdmission::ValidationFailed);
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| DesktopPlatformError::Association(error.to_string()))?;
    let file = super::icon::shell_compatible_path(&canonical);
    let directory = canonical.parent().map(super::icon::shell_compatible_path);
    let verb = windows::core::w!("runas");
    // SAFETY: every string is NUL-terminated and outlives the synchronous call.
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            lpVerb: verb,
            lpFile: PCWSTR(file.as_ptr()),
            lpDirectory: directory.as_ref().map_or(PCWSTR::null(), |path| PCWSTR(path.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // Declining the consent prompt is reported as a failed launch.
        Ok(if ShellExecuteExW(&mut info).is_ok() {
            AssociationAdmission::Launched
        } else {
            AssociationAdmission::LaunchFailed
        })
    }
}

pub fn is_taskbar_file_drop_application(path: &Path) -> bool {
    is_desktop_executable_path(path)
        && !path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
        && !path.components().any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"))
}

pub fn is_taskbar_file_manager(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("explorer.exe") || name.eq_ignore_ascii_case("SuperExplorer.exe")
    })
}

pub fn launch_desktop_application_with_paths(
    executable: &Path,
    paths: &[PathBuf],
) -> Result<AssociationAdmission, DesktopPlatformError> {
    if !is_taskbar_file_drop_application(executable) || !executable.is_file()
        || paths.is_empty() || paths.iter().any(|path| !path.is_absolute())
    {
        return Ok(AssociationAdmission::ValidationFailed);
    }
    let mut command = std::process::Command::new(executable);
    command.args(paths);
    if let Some(directory) = executable.parent() {
        command.current_dir(directory);
    }
    command.spawn().map_err(|error| DesktopPlatformError::Association(error.to_string()))?;
    Ok(AssociationAdmission::Launched)
}

fn launch_association_with_show(
    path: &Path,
    show: SHOW_WINDOW_CMD,
    application_directory: bool,
) -> Result<AssociationAdmission, DesktopPlatformError> {
    if !path.is_file() {
        return Ok(AssociationAdmission::ValidationFailed);
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| DesktopPlatformError::Association(error.to_string()))?;
    let wide: Vec<u16> = canonical.as_os_str().encode_wide().chain(Some(0)).collect();
    let directory = canonical.parent().filter(|_| application_directory)
        .map(super::icon::shell_compatible_path);
    // SAFETY: SHELLEXECUTEINFOW owns no borrowed data after the synchronous
    // admission call. lpFile is NUL-terminated and hProcess is closed once.
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpFile: PCWSTR(wide.as_ptr()),
            lpDirectory: directory.as_ref().map_or(PCWSTR::null(), |path| PCWSTR(path.as_ptr())),
            nShow: show.0,
            ..Default::default()
        };
        if let Err(error) = ShellExecuteExW(&mut info) {
            return if error.code().is_err() {
                Ok(AssociationAdmission::LaunchFailed)
            } else {
                Err(DesktopPlatformError::Association(error.to_string()))
            };
        }
        if info.hProcess != HANDLE::default() {
            let _ = CloseHandle(info.hProcess);
        }
        Ok(AssociationAdmission::Launched)
    }
}

pub fn show_properties(path: &Path) -> Result<(), DesktopPlatformError> {
    let canonical = path
        .canonicalize()
        .map_err(|error| DesktopPlatformError::Association(error.to_string()))?;
    let file = canonical
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let verb = "properties"
        .encode_utf16()
        .chain(Some(0))
        .collect::<Vec<_>>();
    // SAFETY: both UTF-16 strings are NUL-terminated and live through the
    // synchronous admission call. Explorer owns the resulting property sheet.
    unsafe {
        ShellExecuteExW(&mut SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        })
        .map_err(|error| DesktopPlatformError::Association(error.to_string()))
    }
}

pub fn launch_settings_uri(uri: &str) -> Result<(), DesktopPlatformError> {
    if !uri.starts_with("ms-settings:")
        || uri.contains('\0')
        || uri.chars().any(char::is_whitespace)
    {
        return Err(DesktopPlatformError::Association(
            "settings-uri-rejected".into(),
        ));
    }
    let uri = uri.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    // SAFETY: the allowlisted URI is NUL-terminated and remains live during
    // the synchronous shell admission call.
    unsafe {
        ShellExecuteExW(&mut SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            lpFile: PCWSTR(uri.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        })
        .map_err(|error| DesktopPlatformError::Association(error.to_string()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SystemSettingsPage {
    Network,
    Power,
}

impl SystemSettingsPage {
    pub const fn uri(self) -> &'static str {
        match self {
            Self::Network => "ms-settings:network-status",
            Self::Power => "ms-settings:powersleep",
        }
    }
}

pub fn open_date_time_settings() -> Result<(), DesktopPlatformError> {
    launch_settings_uri("ms-settings:dateandtime")
}

pub fn open_notifications_settings() -> Result<(), DesktopPlatformError> {
    launch_settings_uri("ms-settings:notifications")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedWatcherEvent {
    pub action: u32,
    pub identity: String,
}

pub fn invoke_watcher_callback(
    fence: &CallbackFence,
    action: u32,
    identity: &str,
) -> CallbackResult<OwnedWatcherEvent> {
    let owned = identity.to_owned();
    fence.invoke(|| OwnedWatcherEvent {
        action,
        identity: owned,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn known_desktop_enumeration_returns_owned_stable_values() {
        let entries = enumerate_known_desktops().unwrap();
        let identities: std::collections::BTreeSet<_> = entries
            .iter()
            .map(|entry| entry.stable_identity.clone())
            .collect();
        assert_eq!(identities.len(), entries.len());
        assert!(
            entries
                .iter()
                .all(|entry| entry.canonical_path.is_absolute())
        );
    }
    #[test]
    fn stable_file_identity_survives_rename() {
        let root =
            std::env::temp_dir().join(format!("superdesktop-identity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let before = root.join("before.txt");
        let after = root.join("after.txt");
        fs::write(&before, b"fixture").unwrap();
        let identity = stable_file_identity(&before).unwrap();
        fs::rename(&before, &after).unwrap();
        assert_eq!(stable_file_identity(&after).unwrap(), identity);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn watcher_callback_is_owned_and_no_unwind() {
        let fence = CallbackFence::default();
        assert_eq!(
            invoke_watcher_callback(&fence, 1, "identity"),
            CallbackResult::Returned(OwnedWatcherEvent {
                action: 1,
                identity: "identity".into()
            })
        );
    }
    #[test]
    fn association_rejects_non_file_without_spawning() {
        assert_eq!(
            launch_association(Path::new("Z:\\definitely-missing-superdesktop-file")),
            Ok(AssociationAdmission::ValidationFailed)
        );
    }

    #[test]
    fn taskbar_pin_accepts_plain_shortcut_but_preserves_shortcut_arguments() {
        std::thread::spawn(|| {
            let executable = std::env::current_exe().unwrap();
            let link_file = std::env::temp_dir().join(format!(
                "superdesktop-taskbar-pin-{}.lnk",
                std::process::id()
            ));
            let link_path = super::super::icon::shell_compatible_path(&link_file);
            let source_path = super::super::icon::shell_compatible_path(&executable);
            // SAFETY: this thread owns the MTA and every COM interface used below.
            unsafe {
                CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
                    .ok()
                    .unwrap();
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.SetPath(PCWSTR(source_path.as_ptr())).unwrap();
                link.SetShowCmd(SW_SHOWNORMAL).unwrap();
                let persist: IPersistFile = link.cast().unwrap();
                persist.Save(PCWSTR(link_path.as_ptr()), true).unwrap();
                let plain = taskbar_pin_target(&link_file);
                link.SetArguments(w!("--fixture")).unwrap();
                persist.Save(PCWSTR(link_path.as_ptr()), true).unwrap();
                let with_arguments = taskbar_pin_target(&link_file);
                drop(persist);
                drop(link);
                CoUninitialize();
                fs::remove_file(&link_file).unwrap();
                assert_eq!(plain, taskbar_pin_target(&executable));
                assert!(plain.is_some());
                assert!(with_arguments.is_none());
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn real_fixture_file_association_reaches_admission_and_executes_hidden() {
        let root =
            std::env::temp_dir().join(format!("superdesktop-association-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let marker = root.join("launched.txt");
        let script = root.join("launch.cmd");
        fs::write(
            &script,
            format!("@echo off\r\n>\"{}\" echo launched\r\n", marker.display()),
        )
        .unwrap();
        assert_eq!(
            launch_association(&script).unwrap(),
            AssociationAdmission::Launched
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(fs::read_to_string(&marker).unwrap().trim(), "launched");
        fs::remove_dir_all(root).unwrap();
    }
}
