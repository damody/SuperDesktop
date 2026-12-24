//! Bounded local providers for the owned SuperDesktop Start surface.

mod packaged;
pub(super) use packaged::packaged_window_icon;
pub use packaged::{activate_packaged_application, packaged_application_icon, packaged_applications};

use std::cell::OnceCell;
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf, Prefix};

use shell_provider_protocol::{
    CommandDescriptor, CommandId, CommandRisk, SearchCategory, SearchProvider, SearchQuery,
    SearchResult, rank_search_results,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Profile,
};
use windows::core::GUID;

const FILE_ROOTS: [(GUID, &str); 3] = [
    (FOLDERID_Desktop, "Desktop"),
    (FOLDERID_Documents, "Documents"),
    (FOLDERID_Downloads, "Downloads"),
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
    continue_search: impl FnMut() -> bool,
) -> Vec<SearchResult> {
    let extensions = ["lnk", "url", "appref-ms", "exe"];
    bounded_results(
        query,
        roots,
        SearchLimits {
            max_results: limit,
            ..SearchLimits::default()
        },
        continue_search,
        |path, directory| {
            let supported = path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| extensions.contains(&value.to_ascii_lowercase().as_str()));
            (!directory && supported)
                .then(|| result_for_path(path, SearchCategory::Application, false))
        },
    )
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

/// Recognizes a launcher path without touching the filesystem.
pub fn explicit_launcher_path(input: &str) -> Option<&Path> {
    let text = input.trim();
    let text = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .unwrap_or(text);
    let path = Path::new(text);
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    if !path.is_absolute() || !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return None;
    }
    Some(path)
}

/// Resolves a path explicitly entered in the desktop launcher.
pub fn resolve_launcher_path(input: &str) -> Option<SearchResult> {
    let path = explicit_launcher_path(input)?;
    let metadata = fs::symlink_metadata(path).ok()?;
    use std::os::windows::fs::MetadataExt;
    if metadata.file_attributes() & 0x400 != 0 {
        return None;
    }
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
        id: format!("{identity}:{}", canonical.to_lowercase()),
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
    Some(result_for_path(
        Path::new(path),
        SearchCategory::File,
        directory,
    ))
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

pub fn settings_catalog() -> Vec<SearchResult> {
    [
        (
            "settings:display",
            "Display settings",
            "ms-settings:display",
        ),
        (
            "settings:network",
            "Network & Internet",
            "ms-settings:network",
        ),
        (
            "settings:personalization",
            "Personalization",
            "ms-settings:personalization",
        ),
        ("settings:apps", "Apps", "ms-settings:appsfeatures"),
        ("settings:accounts", "Accounts", "ms-settings:yourinfo"),
        (
            "settings:time",
            "Time & language",
            "ms-settings:dateandtime",
        ),
        (
            "settings:accessibility",
            "Ease of Access",
            "ms-settings:easeofaccess",
        ),
        (
            "settings:update",
            "Update & Security",
            "ms-settings:windowsupdate",
        ),
    ]
    .into_iter()
    .map(|(id, title, uri)| SearchResult {
        id: id.into(),
        title: title.into(),
        subtitle: Some("Settings".into()),
        category: SearchCategory::Setting,
        score_milli: 0,
        activation: activation(format!("settings:{uri}")),
    })
    .collect()
}

pub fn default_application_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(program_data) = std::env::var_os("ProgramData") {
        roots.push(PathBuf::from(program_data).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Some(app_data) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(app_data).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    roots
}

pub fn default_file_roots() -> Vec<PathBuf> {
    let (profile, use_known_folders) = file_root_profile();
    preferred_file_roots(profile.as_deref(), use_known_folders, |id| {
        super::desktop::known_folder(id).ok()
    })
}

/// Resolves one of the named file-search roots as a folder launcher result.
pub fn known_launcher_folder(name: &str) -> Option<SearchResult> {
    let (id, name) = FILE_ROOTS.iter().find(|(_, folder)| *folder == name)?;
    let (profile, use_known_folders) = file_root_profile();
    let root = preferred_file_root(profile.as_deref(), use_known_folders, |id| {
        super::desktop::known_folder(id).ok()
    }, id, name)?;
    launcher_folder_result(&root)
}

fn launcher_folder_result(root: &Path) -> Option<SearchResult> {
    let root = root.canonicalize().ok()?;
    root.to_str()?;
    root.is_dir()
        .then(|| result_for_path(&root, SearchCategory::File, true))
}

fn file_root_profile() -> (Option<PathBuf>, bool) {
    let profile = search_profile();
    let use_known_folders = profile.as_deref().is_none_or(|profile| {
        super::desktop::known_folder(&FOLDERID_Profile)
            .is_ok_and(|actual| same_search_root(profile, &actual))
    });
    (profile, use_known_folders)
}

fn search_profile() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn same_search_root(left: &Path, right: &Path) -> bool {
    left == right || left.as_os_str().eq_ignore_ascii_case(right.as_os_str())
}

fn preferred_file_roots(
    profile: Option<&Path>,
    use_known_folders: bool,
    mut known_folder: impl FnMut(&GUID) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut roots = Vec::<PathBuf>::with_capacity(FILE_ROOTS.len());
    for (id, name) in FILE_ROOTS {
        if let Some(root) = preferred_file_root(profile, use_known_folders, &mut known_folder, &id, name)
            && !roots.iter().any(|previous| same_search_root(previous, &root))
        {
            roots.push(root);
        }
    }
    roots
}

fn preferred_file_root(
    profile: Option<&Path>,
    use_known_folders: bool,
    mut known_folder: impl FnMut(&GUID) -> Option<PathBuf>,
    id: &GUID,
    name: &str,
) -> Option<PathBuf> {
    // A distinct USERPROFILE stays isolated from the user's Windows folders.
    use_known_folders
        .then(|| known_folder(id))
        .flatten()
        .filter(|path| path.is_absolute())
        .or_else(|| profile.map(|path| path.join(name)))
}

fn legacy_file_roots(profile: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    FILE_ROOTS
        .into_iter()
        .map(|(_, name)| profile.join(name))
}

/// Rehydrates saved files from the admitted roots and saved local folders.
pub fn restore_persisted_result(id: &str) -> Option<SearchResult> {
    restore_persisted_results(std::iter::once(id)).next()
}

pub fn restore_persisted_results<'a>(
    ids: impl IntoIterator<Item = &'a str>,
) -> impl Iterator<Item = SearchResult> {
    restore_persisted_results_with(ids, canonical_file_roots)
}

fn restore_persisted_results_with<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    canonical_roots: impl Fn() -> Vec<PathBuf>,
) -> impl Iterator<Item = SearchResult> {
    let roots = OnceCell::new();
    ids.into_iter().filter_map(move |id| {
        restore_persisted_path(id, || roots.get_or_init(&canonical_roots).as_slice())
    })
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
    let canonical = path.canonicalize().ok()?;
    if !canonical.is_file() || !canonical_roots().iter().any(|root| canonical.starts_with(root)) {
        return None;
    }
    Some(result_for_path(&canonical, SearchCategory::File, false))
}

fn canonical_file_roots() -> Vec<PathBuf> {
    let mut roots = default_file_roots();
    if let Some(profile) = search_profile() {
        roots.extend(legacy_file_roots(&profile));
    }
    roots.into_iter().filter_map(|root| root.canonicalize().ok()).collect()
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
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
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
        id: format!("{identity}:{}", path_text.to_lowercase()),
        title,
        subtitle: path
            .parent()
            .map(|value| displayed_path(&value.to_string_lossy())),
        category,
        score_milli: 0,
        activation: activation(format!("{command}:{path_text}")),
    }
}

/// Canonical paths carry a prefix that users do not write.
fn displayed_path(path: &str) -> String {
    if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{share}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn windows_redirected_documents_are_searched_and_profile_overrides_stay_isolated() {
        let root = std::env::temp_dir().join(format!(
            "superdesktop-known-folders-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root).unwrap();
        let redirected = root.join("同步文件 & [測試]");
        let override_profile = root.join("測試設定檔");
        fs::create_dir(&redirected).unwrap();
        fs::create_dir(&override_profile).unwrap();
        let file = redirected.join("會議記錄.txt");
        fs::write(&file, b"fixture").unwrap();

        let known_folder = |id: &GUID| {
            (*id == FOLDERID_Documents || *id == FOLDERID_Downloads).then(|| redirected.clone())
        };
        let roots = preferred_file_roots(Some(&override_profile), true, known_folder);
        assert_eq!(roots, vec![override_profile.join("Desktop"), redirected.clone()]);
        let shortcut = launcher_folder_result(&roots[1]).unwrap();
        assert_eq!(
            shortcut.activation.id.0,
            format!("folder:{}", redirected.canonicalize().unwrap().display()),
        );
        let result = search_files("會議", &roots, SearchLimits::default(), || true);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].activation.id.0, format!("open:{}", file.canonicalize().unwrap().display()));

        let roots = preferred_file_roots(Some(&override_profile), false, |_| {
            panic!("a separate profile must not query Windows known folders")
        });
        assert_eq!(roots, legacy_file_roots(&override_profile).collect::<Vec<_>>());
        assert!(search_files("會議", &roots, SearchLimits::default(), || true).is_empty());
        fs::remove_file(file).unwrap();
        fs::remove_dir(redirected).unwrap();
        fs::remove_dir(override_profile).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn launcher_resolves_explicit_local_folders_and_files() {
        let directory = std::env::temp_dir().join(format!(
            "SuperDesktop 資料 {}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let file = directory.join("測試資料.txt");
        fs::write(&file, b"fixture").unwrap();
        let quoted_directory = format!("\"{}\\\"", directory.display());
        let folder_result = resolve_launcher_path(&quoted_directory).unwrap();
        let file_result = resolve_launcher_path(file.to_str().unwrap()).unwrap();
        let restored_folder = restore_persisted_result(&folder_result.id).unwrap();
        assert_eq!(restored_folder.id, folder_result.id);
        assert_eq!(
            restored_folder.activation.id.0.to_lowercase(),
            folder_result.activation.id.0.to_lowercase()
        );
        fs::remove_file(&file).unwrap();
        fs::remove_dir(&directory).unwrap();
        assert!(folder_result.activation.id.0.starts_with("folder:"));
        assert!(file_result.activation.id.0.starts_with("open:"));
        assert!(resolve_launcher_path(file.to_str().unwrap()).is_none());
        assert!(restore_persisted_result(&folder_result.id).is_none());
        assert!(resolve_launcher_path(r"C:relative.txt").is_none());
        assert!(resolve_launcher_path(r"\\server\share\file.txt").is_none());
        assert!(resolve_launcher_path(r"\\.\NUL").is_none());
    }

    #[test]
    fn providers_are_bounded_cancellable_and_stable() {
        let root = std::env::temp_dir().join(format!(
            "superdesktop-search-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("Alpha.lnk"), b"fixture").unwrap();
        fs::write(root.join("nested").join("Alpha.txt"), b"fixture").unwrap();
        fs::write(root.join("Alpha.readme"), b"not an application").unwrap();
        assert_eq!(
            discover_applications(std::slice::from_ref(&root), 10).len(),
            1
        );
        let found = search_files(
            "alpha",
            std::slice::from_ref(&root),
            SearchLimits {
                max_results: 1,
                max_depth: 4,
                max_visited: 10,
            },
            || true,
        );
        assert_eq!(found.len(), 1);
        let applications = search_applications("alpha", std::slice::from_ref(&root), 1);
        assert_eq!(applications[0].title, "Alpha");
        assert!(
            search_files(
                "alpha",
                std::slice::from_ref(&root),
                SearchLimits::default(),
                || false
            )
            .is_empty()
        );
        for index in 0..20 {
            fs::write(root.join(format!("A{index:02}.lnk")), b"fixture").unwrap();
        }
        fs::write(root.join("Snow Shot.lnk"), b"fixture").unwrap();
        let applications = search_applications("snow shot", std::slice::from_ref(&root), 1);
        assert_eq!(applications.len(), 1);
        assert_eq!(applications[0].title, "Snow Shot");
        assert!(is_path_within(
            &root.join("Alpha.lnk"),
            std::slice::from_ref(&root)
        ));
        assert!(!settings_catalog().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restoring_recent_files_checks_shared_roots_once_and_rejects_other_files() {
        let root = std::env::temp_dir().join(format!(
            "superdesktop-recent-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let documents = root.join("文件");
        fs::create_dir_all(&documents).unwrap();
        let first = documents.join("第一份.txt");
        let second = documents.join("第二份.txt");
        let outside = root.join("其它文件.txt");
        for file in [&first, &second, &outside] {
            fs::write(file, b"fixture").unwrap();
        }
        let ids = [&first, &outside, &second].map(|file| {
            resolve_launcher_path(file.to_str().unwrap()).unwrap().id
        });
        let loads = std::cell::Cell::new(0);
        let restored = restore_persisted_results_with(ids.iter().map(String::as_str), || {
            loads.set(loads.get() + 1);
            vec![documents.canonicalize().unwrap()]
        })
        .map(|item| item.title)
        .collect::<Vec<_>>();
        for file in [first, second, outside] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(documents).unwrap();
        fs::remove_dir(root).unwrap();
        assert_eq!(loads.get(), 1);
        assert_eq!(restored, ["第一份.txt", "第二份.txt"]);
    }

    #[test]
    fn result_locations_omit_the_canonical_path_prefix() {
        for (path, location) in [
            (r"\\?\C:\Program Files\Blender", r"C:\Program Files"),
            (r"\\?\UNC\server\share\folder\Blender", r"\\server\share\folder"),
            (r"C:\Tools\Blender", r"C:\Tools"),
        ] {
            let result = result_for_path(Path::new(path), SearchCategory::File, true);
            assert_eq!(result.subtitle.as_deref(), Some(location));
            assert_eq!(result.activation.id.0, format!("folder:{path}"));
        }
    }

    #[test]
    fn file_search_returns_folders_and_preserves_names_for_launch() {
        let root = std::env::temp_dir().join(format!(
            "superdesktop-search-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let folder = root.join("報告 Q1.2026");
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("報告 Summary.PDF");
        fs::write(&file, b"fixture").unwrap();
        let results = search_files(
            " 報告 ",
            std::slice::from_ref(&root),
            SearchLimits::default(),
            || true,
        );
        assert_eq!(results.len(), 2);
        let directory = &results[0];
        assert_eq!(directory.title, "報告 Q1.2026");
        assert_eq!(
            directory.activation.id.0,
            format!("folder:{}", folder.canonicalize().unwrap().display())
        );
        let restored = restore_persisted_result(&directory.id).unwrap();
        assert_eq!(restored.id, directory.id);
        assert_eq!(restored.title, directory.title);
        let document = &results[1];
        assert_eq!(document.title, "報告 Summary.PDF");
        assert_eq!(
            document.activation.id.0,
            format!("open:{}", file.canonicalize().unwrap().display())
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn installed_ditto_and_snow_shot_shortcuts_are_found_when_present() {
        let roots = default_application_roots();
        for title in ["Ditto", "Snow Shot"] {
            let installed = roots.iter().any(|root| {
                !bounded_results(
                    &title.to_lowercase(),
                    std::slice::from_ref(root),
                    SearchLimits::default(),
                    || true,
                    |path, directory| {
                        (!directory && path.extension().is_some_and(|ext| ext == "lnk"))
                            .then(|| result_for_path(path, SearchCategory::Application, false))
                    },
                )
                .is_empty()
            });
            if installed {
                let results = search_applications(title, &roots, 10);
                assert!(
                    results
                        .iter()
                        .any(|result| result.title.eq_ignore_ascii_case(title)),
                    "installed {title} shortcut was not searchable"
                );
            }
        }
    }
}
