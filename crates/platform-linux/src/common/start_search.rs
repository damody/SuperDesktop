//! Linux counterpart of `platform-win::common::start_search`: bounded local
//! providers for the owned Start surface.
//!
//! Applications come from XDG desktop entries, files from the XDG user
//! directories, settings from GNOME Settings panels.

pub mod desktop_entry;

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use shell_provider_protocol::{
    CommandDescriptor, CommandId, CommandRisk, IconData, SearchCategory, SearchProvider,
    SearchQuery, SearchResult, rank_search_results,
};

use crate::util;

/// Named file-search roots, in display order.
const FILE_ROOTS: [(&str, &str); 3] = [
    ("XDG_DESKTOP_DIR", "Desktop"),
    ("XDG_DOCUMENTS_DIR", "Documents"),
    ("XDG_DOWNLOAD_DIR", "Downloads"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SearchLimits {
    pub max_results: usize,
    pub max_depth: usize,
    pub max_visited: usize,
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            max_results: 100,
            max_depth: 8,
            max_visited: 10_000,
        }
    }
}

/// Lists applications. `roots` are `applications` directories; an empty
/// slice means the standard XDG directories.
pub fn discover_applications(roots: &[PathBuf], limit: usize) -> Vec<SearchResult> {
    search_applications("", roots, limit)
}

pub fn search_applications(query: &str, roots: &[PathBuf], limit: usize) -> Vec<SearchResult> {
    search_applications_while(query, roots, limit, || true)
}

fn search_applications_while(
    query: &str,
    roots: &[PathBuf],
    limit: usize,
    mut continue_search: impl FnMut() -> bool,
) -> Vec<SearchResult> {
    let entries = if roots.is_empty() || *roots == default_application_roots() {
        desktop_entry::visible_applications()
    } else {
        let desktops = desktop_entry::current_desktops();
        desktop_entry::scan(roots)
            .into_iter()
            .filter(|entry| entry.should_show(&desktops))
            .collect()
    };
    let needle = query.trim().to_lowercase();
    let mut output = Vec::new();
    for entry in entries {
        if !continue_search() {
            return Vec::new();
        }
        if !needle.is_empty() && !application_matches(&entry, &needle) {
            continue;
        }
        output.push(application_result(&entry));
        if output.len() >= limit {
            break;
        }
    }
    output.sort_by(|left, right| left.title.to_lowercase().cmp(&right.title.to_lowercase()));
    output
}

fn application_matches(entry: &desktop_entry::DesktopEntry, needle: &str) -> bool {
    let contains = |value: &str| value.to_lowercase().contains(needle);
    contains(&entry.name)
        || entry.generic_name.as_deref().is_some_and(contains)
        || entry.keywords.iter().any(|keyword| contains(keyword))
        || entry.exec_program().is_some_and(|program| {
            Path::new(&program)
                .file_name()
                .is_some_and(|name| contains(&name.to_string_lossy()))
        })
}

fn application_result(entry: &desktop_entry::DesktopEntry) -> SearchResult {
    let path = entry.path.to_string_lossy();
    SearchResult {
        id: format!("path:{path}"),
        title: entry.name.clone(),
        subtitle: entry.generic_name.clone().or_else(|| entry.comment.clone()),
        category: SearchCategory::Application,
        score_milli: 0,
        activation: activation(format!("open:{path}")),
    }
}

pub fn search_files(
    query: &str,
    roots: &[PathBuf],
    limits: SearchLimits,
    continue_search: impl FnMut() -> bool,
) -> Vec<SearchResult> {
    bounded_results(query, roots, limits, continue_search, |path, directory| {
        Some(result_for_path(path, SearchCategory::File, directory))
    })
}

/// Recognizes a launcher path without touching the filesystem: an absolute
/// POSIX path, optionally quoted.
pub fn explicit_launcher_path(input: &str) -> Option<&Path> {
    let text = input.trim();
    let text = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .or_else(|| text.strip_prefix('\'').and_then(|text| text.strip_suffix('\'')))
        .unwrap_or(text);
    let path = Path::new(text);
    (path.is_absolute() && !text.contains('\0')).then_some(path)
}

/// Resolves a path explicitly entered in the desktop launcher.
pub fn resolve_launcher_path(input: &str) -> Option<SearchResult> {
    let path = explicit_launcher_path(input)?;
    let metadata = fs::metadata(path).ok()?;
    let canonical = path.canonicalize().ok()?;
    let (command, identity) = if metadata.is_dir() {
        ("folder", "folder")
    } else if metadata.is_file() {
        ("open", "path")
    } else {
        return None;
    };
    let canonical = canonical.to_str()?;
    Some(SearchResult {
        // POSIX paths are case-sensitive, so identities keep their case.
        id: format!("{identity}:{canonical}"),
        title: input.trim().into(),
        subtitle: None,
        category: SearchCategory::File,
        score_milli: 0,
        activation: activation(format!("{command}:{canonical}")),
    })
}

pub fn indexed_launcher_result(path: &Path) -> Option<SearchResult> {
    let resolved = resolve_launcher_path(path.to_str()?)?;
    let command = &resolved.activation.id.0;
    let (path, directory) = if let Some(path) = command.strip_prefix("folder:") {
        (path, true)
    } else {
        (command.strip_prefix("open:")?, false)
    };
    Some(result_for_path(Path::new(path), SearchCategory::File, directory))
}

pub fn search_provider(
    query: &SearchQuery,
    provider: SearchProvider,
    mut continue_search: impl FnMut() -> bool,
) -> Vec<SearchResult> {
    if !continue_search() {
        return Vec::new();
    }
    let mut results = match provider {
        SearchProvider::Applications => search_applications_while(
            &query.text,
            &default_application_roots(),
            query.max_results,
            &mut continue_search,
        ),
        SearchProvider::Settings => settings_catalog(),
        SearchProvider::Files => search_files(
            &query.text,
            &default_file_roots(),
            SearchLimits {
                max_results: query.max_results,
                ..SearchLimits::default()
            },
            &mut continue_search,
        ),
    };
    if !continue_search() {
        return Vec::new();
    }
    if provider == SearchProvider::Settings && !query.text.trim().is_empty() {
        let needle = query.text.to_lowercase();
        results.retain(|result| result.title.to_lowercase().contains(&needle));
    }
    rank_search_results(&query.text, &mut results, &BTreeMap::new());
    results.truncate(query.max_results);
    results
}

/// GNOME Settings panels. Activation ids are `settings:gnome-control-center:<panel>`
/// and are launched by `desktop::launch_settings_uri`.
pub fn settings_catalog() -> Vec<SearchResult> {
    [
        ("settings:display", "Display settings", "display"),
        ("settings:network", "Network & Internet", "network"),
        ("settings:wifi", "Wi-Fi", "wifi"),
        ("settings:personalization", "Appearance", "background"),
        ("settings:apps", "Apps", "applications"),
        ("settings:accounts", "Users", "system"),
        ("settings:time", "Date & time", "system"),
        ("settings:accessibility", "Accessibility", "universal-access"),
        ("settings:sound", "Sound", "sound"),
        ("settings:power", "Power", "power"),
        ("settings:bluetooth", "Bluetooth", "bluetooth"),
        ("settings:keyboard", "Keyboard", "keyboard"),
        ("settings:update", "Software & Updates", "software-updates"),
    ]
    .into_iter()
    .map(|(id, title, panel)| SearchResult {
        id: id.into(),
        title: title.into(),
        subtitle: Some("Settings".into()),
        category: SearchCategory::Setting,
        score_milli: 0,
        activation: activation(format!("settings:gnome-control-center:{panel}")),
    })
    .collect()
}

pub fn default_application_roots() -> Vec<PathBuf> {
    desktop_entry::application_directories()
}

pub fn default_file_roots() -> Vec<PathBuf> {
    let mut roots = Vec::<PathBuf>::with_capacity(FILE_ROOTS.len());
    for (key, name) in FILE_ROOTS {
        if let Some(root) = user_dir(key, name)
            && !roots.contains(&root)
        {
            roots.push(root);
        }
    }
    roots
}

/// Resolves one of the named file-search roots as a folder launcher result.
pub fn known_launcher_folder(name: &str) -> Option<SearchResult> {
    let (key, name) = FILE_ROOTS.iter().find(|(_, folder)| *folder == name)?;
    launcher_folder_result(&user_dir(key, name)?)
}

fn launcher_folder_result(root: &Path) -> Option<SearchResult> {
    let root = root.canonicalize().ok()?;
    root.to_str()?;
    root.is_dir()
        .then(|| result_for_path(&root, SearchCategory::File, true))
}

/// XDG user directory from `user-dirs.dirs`, falling back to `~/<fallback>`.
pub(crate) fn user_dir(key: &str, fallback: &str) -> Option<PathBuf> {
    let home = util::home_dir()?;
    let configured = util::config_home()
        .and_then(|config| fs::read_to_string(config.join("user-dirs.dirs")).ok())
        .and_then(|text| parse_user_dir(&text, key, &home));
    // A user-dirs entry equal to $HOME means "disabled"; keep the fallback.
    Some(configured.filter(|path| *path != home).unwrap_or_else(|| home.join(fallback)))
}

fn parse_user_dir(text: &str, key: &str, home: &Path) -> Option<PathBuf> {
    text.lines().find_map(|line| {
        let value = line.trim().strip_prefix(key)?.trim_start().strip_prefix('=')?;
        let value = value.trim().trim_matches('"');
        if let Some(rest) = value.strip_prefix("$HOME") {
            Some(home.join(rest.trim_start_matches('/')))
        } else {
            Path::new(value).is_absolute().then(|| PathBuf::from(value))
        }
    })
}

/// Theme icon names for the XDG special folders.
pub(crate) fn special_folder_icon(path: &Path) -> Option<&'static str> {
    let home = util::home_dir()?;
    if path == home {
        return Some("user-home");
    }
    [
        ("XDG_DESKTOP_DIR", "Desktop", "user-desktop"),
        ("XDG_DOCUMENTS_DIR", "Documents", "folder-documents"),
        ("XDG_DOWNLOAD_DIR", "Downloads", "folder-download"),
        ("XDG_MUSIC_DIR", "Music", "folder-music"),
        ("XDG_PICTURES_DIR", "Pictures", "folder-pictures"),
        ("XDG_VIDEOS_DIR", "Videos", "folder-videos"),
        ("XDG_PUBLICSHARE_DIR", "Public", "folder-publicshare"),
        ("XDG_TEMPLATES_DIR", "Templates", "folder-templates"),
    ]
    .into_iter()
    .find_map(|(key, fallback, icon)| (user_dir(key, fallback).as_deref() == Some(path)).then_some(icon))
}

/// Rehydrates saved files from the admitted roots and saved local folders.
pub fn restore_persisted_result(id: &str) -> Option<SearchResult> {
    restore_persisted_results(std::iter::once(id)).next()
}

/// Restores saved results, resolving the file roots at most once.
pub fn restore_persisted_results<'a>(
    ids: impl IntoIterator<Item = &'a str>,
) -> impl Iterator<Item = SearchResult> {
    restore_persisted_results_with(ids, canonical_file_roots)
}

fn restore_persisted_results_with<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    canonical_roots: impl Fn() -> Vec<PathBuf>,
) -> impl Iterator<Item = SearchResult> {
    let roots = std::cell::OnceCell::new();
    ids.into_iter().filter_map(move |id| {
        restore_persisted_path(id, || roots.get_or_init(&canonical_roots).as_slice())
    })
}

fn canonical_file_roots() -> Vec<PathBuf> {
    default_file_roots().into_iter().filter_map(|root| root.canonicalize().ok()).collect()
}

fn restore_persisted_path<'a>(
    id: &str,
    canonical_roots: impl FnOnce() -> &'a [PathBuf],
) -> Option<SearchResult> {
    if let Some(path) = id.strip_prefix("folder:") {
        let resolved = resolve_launcher_path(path).filter(|result| result.id == id)?;
        let path = Path::new(resolved.activation.id.0.strip_prefix("folder:")?);
        if path.file_name().is_some() {
            return Some(result_for_path(path, SearchCategory::File, true));
        }
        return Some(resolved);
    }
    let path = PathBuf::from(id.strip_prefix("path:")?);
    if path.extension().is_some_and(|extension| extension == "desktop") {
        let entry = desktop_entry::DesktopEntry::load(&path)?;
        return entry
            .should_show(&desktop_entry::current_desktops())
            .then(|| application_result(&entry));
    }
    let canonical = path.canonicalize().ok()?;
    if !canonical.is_file() || !canonical_roots().iter().any(|root| canonical.starts_with(root)) {
        return None;
    }
    Some(result_for_path(&canonical, SearchCategory::File, false))
}

fn bounded_results(
    query: &str,
    roots: &[PathBuf],
    limits: SearchLimits,
    mut continue_search: impl FnMut() -> bool,
    make_result: impl Fn(&Path, bool) -> Option<SearchResult>,
) -> Vec<SearchResult> {
    let query = query.trim().to_lowercase();
    let mut queue = VecDeque::new();
    for root in roots {
        if !continue_search() {
            return Vec::new();
        }
        if let Ok(root) = root.canonicalize() {
            queue.push_back((root, 0usize));
        }
    }
    let mut output = Vec::new();
    let mut visited = 0usize;
    while let Some((directory, depth)) = queue.pop_front() {
        if !continue_search() || visited >= limits.max_visited || output.len() >= limits.max_results
        {
            break;
        }
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if visited >= limits.max_visited || !continue_search() {
                break;
            }
            visited += 1;
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let directory = kind.is_dir();
            if kind.is_symlink() || (!directory && !kind.is_file()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            // Dot files and folders are hidden on Linux.
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if name.contains(&query)
                && let Some(result) = make_result(&path, directory)
            {
                output.push(result);
                if output.len() >= limits.max_results {
                    break;
                }
            }
            if depth < limits.max_depth && directory {
                queue.push_back((path, depth + 1));
            }
        }
    }
    if !continue_search() {
        return Vec::new();
    }
    output.sort_by(|left, right| left.id.cmp(&right.id));
    output
}

fn result_for_path(path: &Path, category: SearchCategory, directory: bool) -> SearchResult {
    let title = match category {
        SearchCategory::Application => path.file_stem().or_else(|| path.file_name()),
        _ => path.file_name(),
    }
    .unwrap_or_default()
    .to_string_lossy()
    .into_owned();
    let path_text = path.to_string_lossy();
    let identity = if directory { "folder" } else { "path" };
    let command = if directory { "folder" } else { "open" };
    SearchResult {
        id: format!("{identity}:{path_text}"),
        title,
        subtitle: path
            .parent()
            .map(|value| value.to_string_lossy().into_owned()),
        category,
        score_milli: 0,
        activation: activation(format!("{command}:{path_text}")),
    }
}

fn activation(id: String) -> CommandDescriptor {
    CommandDescriptor {
        id: CommandId(id),
        label: "Open".into(),
        enabled: true,
        risk: CommandRisk::Normal,
        children: Vec::new(),
    }
}

pub fn is_path_within(path: &Path, roots: &[PathBuf]) -> bool {
    path.canonicalize().is_ok_and(|path| {
        roots
            .iter()
            .any(|root| root.canonicalize().is_ok_and(|root| path.starts_with(root)))
    })
}

/// Windows Store packages have no Linux counterpart; Flatpak and Snap
/// applications export ordinary desktop entries and are listed above.
pub fn packaged_applications() -> Vec<SearchResult> {
    Vec::new()
}

pub fn activate_packaged_application(aumid: &str) -> bool {
    let _ = aumid;
    false
}

pub fn packaged_application_icon(aumid: &str, edge: u32) -> Option<IconData> {
    let _ = (aumid, edge);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restoring_recent_files_checks_shared_roots_once_and_rejects_other_files() {
        let root = std::env::temp_dir().join(format!("superdesktop-recent-{}", std::process::id()));
        let documents = root.join("文件");
        fs::create_dir_all(&documents).unwrap();
        let first = documents.join("第一份.txt");
        let second = documents.join("第二份.txt");
        let outside = root.join("其它文件.txt");
        for file in [&first, &second, &outside] {
            fs::write(file, b"fixture").unwrap();
        }
        let ids = [&first, &outside, &second].map(|file| resolve_launcher_path(file.to_str().unwrap()).unwrap().id);
        let loads = std::cell::Cell::new(0);
        let restored = restore_persisted_results_with(ids.iter().map(String::as_str), || {
            loads.set(loads.get() + 1);
            vec![documents.canonicalize().unwrap()]
        })
        .map(|item| item.title)
        .collect::<Vec<_>>();
        fs::remove_dir_all(root).unwrap();
        assert_eq!(loads.get(), 1);
        assert_eq!(restored, ["第一份.txt", "第二份.txt"]);
    }

    #[test]
    fn launcher_paths_are_absolute_posix_paths() {
        assert_eq!(explicit_launcher_path(" \"/tmp/a b\" "), Some(Path::new("/tmp/a b")));
        assert_eq!(explicit_launcher_path("'/etc'"), Some(Path::new("/etc")));
        assert_eq!(explicit_launcher_path("relative/path"), None);
        assert_eq!(explicit_launcher_path("C:\\Windows"), None);
        let folder = resolve_launcher_path("/tmp").unwrap();
        assert!(folder.activation.id.0.starts_with("folder:/"));
    }

    #[test]
    fn user_dirs_parse_home_relative_and_absolute_values() {
        let home = Path::new("/home/u");
        let text = "# comment\nXDG_DESKTOP_DIR=\"$HOME/桌面\"\nXDG_DOWNLOAD_DIR=\"/data/dl\"\n";
        assert_eq!(parse_user_dir(text, "XDG_DESKTOP_DIR", home), Some(PathBuf::from("/home/u/桌面")));
        assert_eq!(parse_user_dir(text, "XDG_DOWNLOAD_DIR", home), Some(PathBuf::from("/data/dl")));
        assert_eq!(parse_user_dir(text, "XDG_MUSIC_DIR", home), None);
    }

    #[test]
    fn file_search_skips_hidden_entries_and_honours_limits() {
        let root = std::env::temp_dir().join(format!("sd-file-search-{}", std::process::id()));
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join("report-a.txt"), b"a").unwrap();
        fs::write(root.join("sub/report-b.txt"), b"b").unwrap();
        fs::write(root.join(".hidden/report-c.txt"), b"c").unwrap();
        let results = search_files("REPORT", &[root.clone()], SearchLimits::default(), || true);
        let titles = results.iter().map(|result| result.title.as_str()).collect::<Vec<_>>();
        assert_eq!(titles.len(), 2);
        assert!(titles.contains(&"report-a.txt") && titles.contains(&"report-b.txt"));
        let limited = search_files("report", &[root.clone()], SearchLimits { max_results: 1, ..SearchLimits::default() }, || true);
        assert_eq!(limited.len(), 1);
        assert!(search_files("report", &[root.clone()], SearchLimits::default(), || false).is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn application_search_matches_names_keywords_and_programs() {
        let root = std::env::temp_dir().join(format!("sd-app-search-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("calc.desktop"),
            "[Desktop Entry]\nType=Application\nName=Calculator\nKeywords=math;sum;\nExec=sh -c true\n",
        )
        .unwrap();
        fs::write(
            root.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nNoDisplay=true\nExec=true\n",
        )
        .unwrap();
        let roots = [root.clone()];
        assert_eq!(search_applications("", &roots, 10).len(), 1);
        let by_keyword = search_applications("MATH", &roots, 10);
        assert_eq!(by_keyword[0].title, "Calculator");
        assert!(by_keyword[0].activation.id.0.starts_with("open:/"));
        assert_eq!(search_applications("sh", &roots, 10).len(), 1);
        assert!(search_applications("nothing", &roots, 10).is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn settings_catalog_targets_gnome_panels() {
        assert!(settings_catalog()
            .iter()
            .all(|result| result.activation.id.0.starts_with("settings:gnome-control-center:")));
    }
}
