//! Linux counterpart of `platform-win::common::desktop`: the XDG desktop
//! folder, associations through desktop entries and GIO, wallpaper and
//! settings pages from GNOME.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::ffi_boundary::{CallbackFence, CallbackResult};
use super::start_search::desktop_entry::{self, DesktopEntry};
use crate::{util, x11};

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

/// SuperExplorer installations: `$SUPEREXPLORER_PATH`, `PATH`, then the
/// package and tarball locations used by its Linux packaging.
pub fn registered_superexplorer_executables() -> impl Iterator<Item = PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("SUPEREXPLORER_PATH").map(PathBuf::from) {
        candidates.push(path);
    }
    candidates.extend(util::which("superexplorer"));
    candidates.extend(["/usr/bin/superexplorer", "/usr/local/bin/superexplorer", "/opt/superexplorer/bin/superexplorer"].map(PathBuf::from));
    if let Some(home) = util::home_dir() {
        candidates.push(home.join(".local/bin/superexplorer"));
        candidates.push(home.join(".local/opt/superexplorer/bin/superexplorer"));
    }
    let mut seen = Vec::new();
    candidates.retain(|candidate| {
        let keep = candidate.is_absolute() && util::is_executable(candidate) && !seen.contains(candidate);
        seen.push(candidate.clone());
        keep
    });
    candidates.into_iter()
}

/// GNOME background (`picture-uri-dark` when the dark style is active).
pub fn current_wallpaper_path() -> Result<PathBuf, DesktopPlatformError> {
    let gsettings = |schema: &str, key: &str| {
        util::output_with_timeout("gsettings", ["get", schema, key], Duration::from_millis(500))
            .map(|value| value.trim().trim_matches('\'').to_owned())
            .filter(|value| !value.is_empty())
    };
    let dark = gsettings("org.gnome.desktop.interface", "color-scheme").is_some_and(|scheme| scheme == "prefer-dark");
    let uri = (if dark { gsettings("org.gnome.desktop.background", "picture-uri-dark") } else { None })
        .or_else(|| gsettings("org.gnome.desktop.background", "picture-uri"))
        .ok_or_else(|| DesktopPlatformError::Wallpaper("no GNOME background is configured".into()))?;
    let path = file_uri_to_path(&uri).ok_or_else(|| DesktopPlatformError::Wallpaper(format!("unsupported background URI {uri}")))?;
    if path.is_file() {
        Ok(path)
    } else {
        Err(DesktopPlatformError::Wallpaper(format!("background {} is missing", path.display())))
    }
}

/// `file:///a%20b` → `/a b`; plain absolute paths pass through.
pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    if uri.starts_with('/') {
        return Some(PathBuf::from(uri));
    }
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&rest[index + 1..index + 3], 16)
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    use std::os::unix::ffi::OsStringExt;
    let path = PathBuf::from(std::ffi::OsString::from_vec(out));
    path.is_absolute().then_some(path)
}

/// Turns the GPUI window into the desktop-background window covering the
/// given physical rectangle.
pub fn configure_and_show_desktop_window(
    hwnd_value: isize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<(), DesktopPlatformError> {
    let window = x11::window_id(hwnd_value).map_err(DesktopPlatformError::Window)?;
    x11::connection()
        .and_then(|connection| connection.make_desktop(window, x11::Rect { x: left, y: top, width, height }))
        .map_err(DesktopPlatformError::Window)
}

pub fn enumerate_known_desktops() -> Result<Vec<OwnedDesktopEntry>, DesktopPlatformError> {
    let (user, public) = known_desktop_roots()?;
    let mut entries = enumerate_directory(&user, DesktopOrigin::User)?;
    if public != user && public.is_dir() {
        entries.extend(enumerate_directory(&public, DesktopOrigin::Public)?);
    }
    Ok(entries)
}

/// Linux has no shared public desktop; both roots are the user's XDG
/// desktop directory (created when missing).
pub fn known_desktop_roots() -> Result<(PathBuf, PathBuf), DesktopPlatformError> {
    let desktop = super::start_search::user_dir("XDG_DESKTOP_DIR", "Desktop")
        .ok_or_else(|| DesktopPlatformError::KnownFolder("HOME is not set".into()))?;
    fs::create_dir_all(&desktop).map_err(|error| DesktopPlatformError::KnownFolder(error.to_string()))?;
    Ok((desktop.clone(), desktop))
}

fn enumerate_directory(path: &Path, origin: DesktopOrigin) -> Result<Vec<OwnedDesktopEntry>, DesktopPlatformError> {
    let mut entries = Vec::new();
    let directory = fs::read_dir(path).map_err(|error| DesktopPlatformError::Enumeration(error.to_string()))?;
    for entry in directory {
        let entry = entry.map_err(|error| DesktopPlatformError::Enumeration(error.to_string()))?;
        // Dangling symlinks cannot be canonicalized; skip rather than fail.
        let Ok(canonical_path) = entry.path().canonicalize() else {
            continue;
        };
        let metadata = fs::metadata(&canonical_path).map_err(|error| DesktopPlatformError::Enumeration(error.to_string()))?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        entries.push(OwnedDesktopEntry {
            stable_identity: stable_file_identity(&canonical_path)?,
            display_name: file_name.clone(),
            canonical_path,
            origin,
            folder: metadata.is_dir(),
            hidden: file_name.starts_with('.'),
            system: false,
        });
    }
    entries.sort_by(|left, right| left.stable_identity.cmp(&right.stable_identity));
    Ok(entries)
}

pub fn stable_file_identity(path: &Path) -> Result<String, DesktopPlatformError> {
    let metadata = fs::metadata(path).map_err(|error| DesktopPlatformError::Identity(error.to_string()))?;
    Ok(format!("unixfile:{:016X}:{:016X}", metadata.dev(), metadata.ino()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssociationAdmission {
    Launched,
    ValidationFailed,
    LaunchFailed,
}

fn is_desktop_file(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "desktop")
}

/// Opens a path the way a file manager would: desktop entries launch their
/// application (`<entry>.desktop#<action>` launches an action), ELF
/// executables run, everything else goes to the default handler.
pub fn launch_association(path: &Path) -> Result<AssociationAdmission, DesktopPlatformError> {
    let text = path.to_string_lossy();
    if let Some((entry_path, action)) = text.rsplit_once(".desktop#") {
        let Some(entry) = DesktopEntry::load(Path::new(&format!("{entry_path}.desktop"))) else {
            return Ok(AssociationAdmission::ValidationFailed);
        };
        return Ok(match entry.launch_action(action) {
            Ok(()) => AssociationAdmission::Launched,
            Err(_) => AssociationAdmission::LaunchFailed,
        });
    }
    if !path.is_absolute() || !path.exists() {
        return Ok(AssociationAdmission::ValidationFailed);
    }
    if is_desktop_file(path) {
        let Some(entry) = DesktopEntry::load(path) else {
            return Ok(AssociationAdmission::ValidationFailed);
        };
        return Ok(match entry.launch(&[]) {
            Ok(()) => AssociationAdmission::Launched,
            Err(_) => AssociationAdmission::LaunchFailed,
        });
    }
    let launched = if path.is_file() && is_elf_executable(path) {
        util::spawn_detached(path, std::iter::empty::<&str>())
    } else if util::which("gio").is_some() {
        util::spawn_detached("gio", [std::ffi::OsStr::new("open"), path.as_os_str()])
    } else {
        util::spawn_detached("xdg-open", [path.as_os_str()])
    };
    Ok(if launched.is_ok() { AssociationAdmission::Launched } else { AssociationAdmission::LaunchFailed })
}

fn is_elf_executable(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    util::is_executable(path)
        && fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic)).is_ok()
        && magic == *b"\x7fELF"
}

/// Pinnable applications: desktop entries and executable files.
/// Desktop entries are recognized by name alone (like `.exe` on Windows), so a
/// pin survives its application being uninstalled; other files must be
/// executable.
pub fn is_desktop_executable_path(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    path.is_absolute()
        && !path.as_os_str().as_bytes().contains(&0)
        && (is_desktop_file(path) || (path.is_file() && util::is_executable(path)))
}

/// Resolves an application path to the identity live task windows report:
/// the desktop entry when one launches the executable, else the executable.
pub fn taskbar_pin_target(source: &Path) -> Option<String> {
    if !is_desktop_executable_path(source) {
        return None;
    }
    let canonical = source.canonicalize().ok()?;
    if is_desktop_file(&canonical) {
        return canonical.into_os_string().into_string().ok();
    }
    desktop_entry::entry_for_executable(&canonical)
        .map(|entry| entry.path)
        .unwrap_or(canonical)
        .into_os_string()
        .into_string()
        .ok()
}

pub fn launch_desktop_application(path: &Path) -> Result<AssociationAdmission, DesktopPlatformError> {
    if !is_desktop_executable_path(path) {
        return Ok(AssociationAdmission::ValidationFailed);
    }
    launch_association(path)
}

/// File properties through the FileManager1 interface (Nautilus, Nemo,
/// Dolphin implement it).
pub fn show_properties(path: &Path) -> Result<(), DesktopPlatformError> {
    let uri = path_to_file_uri(path);
    let ok = util::which("gdbus").is_some()
        && util::succeeds(
            "gdbus",
            [
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItemProperties",
                &format!("['{uri}']"),
                "",
            ],
            Duration::from_secs(5),
        );
    if ok {
        Ok(())
    } else {
        Err(DesktopPlatformError::Association("no file manager answered ShowItemProperties".into()))
    }
}

pub(crate) fn path_to_file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => uri.push(*byte as char),
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri
}

/// Opens a settings page. Accepts `gnome-control-center:<panel>` and the
/// Windows `ms-settings:` pages SuperDesktop uses (mapped to GNOME panels).
pub fn launch_settings_uri(uri: &str) -> Result<(), DesktopPlatformError> {
    let panel = settings_panel(uri).ok_or_else(|| DesktopPlatformError::Association(format!("unsupported settings page {uri}")))?;
    let program = util::which("gnome-control-center")
        .ok_or_else(|| DesktopPlatformError::Association("gnome-control-center is not installed".into()))?;
    let arguments: Vec<&str> = if panel.is_empty() { Vec::new() } else { vec![panel] };
    util::spawn_detached(program, arguments).map_err(|error| DesktopPlatformError::Association(error.to_string()))
}

pub(crate) fn settings_panel(uri: &str) -> Option<&str> {
    if let Some(panel) = uri.strip_prefix("gnome-control-center:") {
        return Some(panel);
    }
    let page = uri.strip_prefix("ms-settings:")?;
    Some(match page {
        "" => "",
        "network" | "network-status" | "network-ethernet" => "network",
        "network-wifi" => "wifi",
        "bluetooth" => "bluetooth",
        "display" => "display",
        "sound" | "apps-volume" => "sound",
        "powersleep" | "batterysaver" => "power",
        "notifications" => "notifications",
        "personalization" | "personalization-background" => "background",
        "colors" => "appearance",
        "appsfeatures" | "defaultapps" => "applications",
        "dateandtime" | "regionlanguage" | "yourinfo" | "about" => "system",
        "easeofaccess" => "universal-access",
        "keyboard" | "regionlanguage-languageoptions" => "keyboard",
        "privacy" => "privacy",
        "windowsupdate" => "system",
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SystemSettingsPage {
    Network,
    Power,
}

impl SystemSettingsPage {
    pub const fn uri(self) -> &'static str {
        match self {
            Self::Network => "gnome-control-center:network",
            Self::Power => "gnome-control-center:power",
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

    #[test]
    fn file_uris_round_trip() {
        let path = Path::new("/tmp/a b/測試.png");
        let uri = path_to_file_uri(path);
        assert!(uri.starts_with("file:///tmp/a%20b/"));
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(path));
        assert_eq!(file_uri_to_path("/plain").as_deref(), Some(Path::new("/plain")));
        assert_eq!(file_uri_to_path("https://x"), None);
    }

    #[test]
    fn windows_settings_pages_map_to_gnome_panels() {
        assert_eq!(settings_panel("ms-settings:network-status"), Some("network"));
        assert_eq!(settings_panel("ms-settings:apps-volume"), Some("sound"));
        assert_eq!(settings_panel("gnome-control-center:wifi"), Some("wifi"));
        assert_eq!(settings_panel("ms-settings:unknown-page"), None);
        assert_eq!(SystemSettingsPage::Power.uri(), "gnome-control-center:power");
    }

    #[test]
    fn executables_and_desktop_entries_are_pinnable() {
        assert!(is_desktop_executable_path(Path::new("/bin/sh")));
        assert!(!is_desktop_executable_path(Path::new("/etc/hostname")));
        assert!(!is_desktop_executable_path(Path::new("relative")));
        assert!(taskbar_pin_target(Path::new("/bin/sh")).is_some());
    }

    #[test]
    fn missing_paths_fail_validation() {
        assert_eq!(
            launch_association(Path::new("/definitely/missing/file")).unwrap(),
            AssociationAdmission::ValidationFailed
        );
        assert_eq!(
            launch_association(Path::new("/definitely/missing.desktop#new")).unwrap(),
            AssociationAdmission::ValidationFailed
        );
    }

    #[test]
    fn desktop_directory_enumerates_with_stable_identities() {
        let root = std::env::temp_dir().join(format!("sd-desktop-{}", std::process::id()));
        fs::create_dir_all(root.join("Folder")).unwrap();
        fs::write(root.join("note.txt"), b"x").unwrap();
        fs::write(root.join(".hidden"), b"x").unwrap();
        let entries = enumerate_directory(&root, DesktopOrigin::User).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries.iter().any(|entry| entry.folder && entry.display_name == "Folder"));
        assert!(entries.iter().any(|entry| entry.hidden));
        assert!(entries.iter().all(|entry| entry.stable_identity.starts_with("unixfile:")));
        let _ = fs::remove_dir_all(root);
    }
}
