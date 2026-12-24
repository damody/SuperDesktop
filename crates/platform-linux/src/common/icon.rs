//! Linux counterpart of `platform-win::common::icon`: freedesktop icon-theme
//! lookup with an owned RGBA boundary.

use std::path::Path;

use shell_provider_protocol::IconData;

use super::start_search::desktop_entry;
use crate::icon_theme;

const MAX_ICON_EDGE: u32 = 256;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bc7Icon {
    pub width: u32,
    pub height: u32,
    pub padded_width: u32,
    pub padded_height: u32,
    pub row_pitch: u32,
    pub blocks: Vec<u8>,
}

pub fn valid_icon_data(icon: &IconData) -> bool {
    icon.width > 0
        && icon.height > 0
        && icon.width <= MAX_ICON_EDGE
        && icon.height <= MAX_ICON_EDGE
        && icon
            .width
            .checked_mul(icon.height)
            .and_then(|pixels| pixels.checked_mul(4))
            .is_some_and(|length| length as usize == icon.rgba.len())
}

/// BC7 GPU compression is a Windows icon-cache optimization (intel_tex_2's
/// Linux kernels need libstdc++ at link time). Callers fall back to plain
/// RGBA uploads when this returns `None`.
pub fn encode_bc7(icon: &IconData) -> Option<Bc7Icon> {
    let _ = icon;
    None
}

pub fn with_shell_icon_apartment<T>(load: impl FnOnce() -> T) -> T {
    load()
}

/// Same as [`shell_icon_for_path`]; icons here carry no shortcut badge.
pub fn plain_shell_icon_for_path(path: &Path, edge: u32) -> Option<IconData> {
    shell_icon_for_path(path, edge)
}

/// Icon for a filesystem item: `.desktop` files use their `Icon=`, folders
/// and files use the theme's place/MIME icons.
pub fn shell_icon_for_path(path: &Path, edge: u32) -> Option<IconData> {
    let edge = edge.clamp(1, MAX_ICON_EDGE);
    if path.extension().is_some_and(|extension| extension == "desktop")
        && let Some(entry) = desktop_entry::DesktopEntry::load(path)
        && let Some(icon) = entry.icon.as_deref().and_then(|name| icon_theme::load_named(&[name], edge))
    {
        return Some(icon);
    }
    if let Some(entry) = desktop_entry::entry_for_executable(path)
        && let Some(icon) = entry.icon.as_deref().and_then(|name| icon_theme::load_named(&[name], edge))
    {
        return Some(icon);
    }
    let names = icon_names_for_path(path);
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    icon_theme::load_named(&names, edge)
}

/// Theme icon names to try for a path, most specific first.
pub(crate) fn icon_names_for_path(path: &Path) -> Vec<String> {
    if path.is_dir() {
        let mut names = Vec::new();
        if let Some(special) = super::start_search::special_folder_icon(path) {
            names.push(special.to_owned());
        }
        names.extend(["folder".to_owned(), "inode-directory".to_owned()]);
        return names;
    }
    let mut names = Vec::new();
    let mime = mime_for_path(path);
    if let Some(mime) = mime {
        names.push(mime.replace('/', "-"));
        if let Some((major, _)) = mime.split_once('/') {
            names.push(format!("{major}-x-generic"));
        }
    }
    if crate::util::is_executable(path) {
        names.push("application-x-executable".to_owned());
    }
    names.push("text-x-generic".to_owned());
    names.push("application-x-generic".to_owned());
    names
}

/// Small extension table for common types; enough to choose an icon.
pub(crate) fn mime_for_path(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "txt" | "log" | "md" | "ini" | "cfg" | "conf" => "text/plain",
        "rs" | "c" | "h" | "cpp" | "py" | "js" | "ts" | "sh" | "toml" | "json" | "yaml" | "yml" | "xml" => "text/x-script",
        "html" | "htm" => "text/html",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "xz" | "zst" | "bz2" | "7z" | "rar" | "tar" => "application/x-compressed-tar",
        "mp3" | "flac" | "ogg" | "wav" | "m4a" => "audio/x-generic",
        "mp4" | "mkv" | "webm" | "avi" | "mov" => "video/x-generic",
        "deb" => "application/vnd.debian.binary-package",
        "odt" | "doc" | "docx" => "x-office-document",
        "ods" | "xls" | "xlsx" => "x-office-spreadsheet",
        "odp" | "ppt" | "pptx" => "x-office-presentation",
        _ => return None,
    })
}

/// Task icon: the window's own pixels (`_NET_WM_ICON` / compositor), then
/// the owning application's `.desktop` icon, then the executable's icon.
pub fn window_icon(hwnd_identity: isize, executable: Option<&Path>, edge: u32) -> Option<IconData> {
    let edge = edge.clamp(1, MAX_ICON_EDGE);
    if let Some(executable) = executable
        && executable.extension().is_some_and(|extension| extension == "desktop")
        && let Some(icon) = shell_icon_for_path(executable, edge)
    {
        return Some(icon);
    }
    super::taskbar::window_icon_pixels(hwnd_identity, edge)
        .or_else(|| executable.and_then(|path| shell_icon_for_path(path, edge)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bc7_is_not_used_on_linux() {
        let icon = IconData { width: 4, height: 4, rgba: vec![255; 64] };
        assert!(valid_icon_data(&icon));
        assert!(encode_bc7(&icon).is_none());
    }

    #[test]
    fn rejects_inconsistent_icon_buffers() {
        assert!(!valid_icon_data(&IconData { width: 2, height: 2, rgba: vec![0; 3] }));
        assert!(!valid_icon_data(&IconData { width: 0, height: 2, rgba: Vec::new() }));
    }

    #[test]
    fn file_icon_names_follow_mime_then_generic() {
        let names = icon_names_for_path(Path::new("/tmp/report.pdf"));
        assert_eq!(names[0], "application-pdf");
        assert!(names.contains(&"text-x-generic".to_owned()));
        assert!(icon_names_for_path(Path::new("/")).contains(&"folder".to_owned()));
    }
}
