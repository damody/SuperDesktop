//! XDG Desktop Entry parsing, discovery and launching.
//!
//! Implements the parts of the Desktop Entry Specification a launcher needs:
//! localized keys, `NoDisplay`/`Hidden`, `OnlyShowIn`/`NotShowIn`, `TryExec`,
//! the `Exec` quoting rules and field codes, and `[Desktop Action …]` groups.
//! Desktop file IDs follow the spec (`applications/` relative path with `/`
//! replaced by `-`); earlier data directories override later ones.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::util;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopAction {
    pub id: String,
    pub name: String,
    pub exec: Option<String>,
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopEntry {
    /// Desktop file ID, e.g. `org.gnome.Nautilus.desktop`.
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub categories: Vec<String>,
    pub icon: Option<String>,
    pub exec: Option<String>,
    pub try_exec: Option<String>,
    pub path_directory: Option<PathBuf>,
    pub terminal: bool,
    pub no_display: bool,
    pub hidden: bool,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    pub startup_wm_class: Option<String>,
    pub actions: Vec<DesktopAction>,
    pub is_application: bool,
}

/// Parsed groups: group name -> key -> value. Localized keys keep their
/// `[locale]` suffix in the key.
fn parse_groups(text: &str) -> BTreeMap<String, HashMap<String, String>> {
    let mut groups = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(group) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            current = Some(group.to_owned());
            groups.entry(group.to_owned()).or_insert_with(HashMap::new);
            continue;
        }
        let (Some(group), Some((key, value))) = (current.as_ref(), line.split_once('=')) else {
            continue;
        };
        groups
            .get_mut(group)
            .map(|keys: &mut HashMap<String, String>| {
                keys.entry(key.trim().to_owned()).or_insert_with(|| unescape(value.trim()))
            });
    }
    groups
}

/// `\s \n \t \r \\` escapes of string values.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Locale candidates in spec order for `lang_COUNTRY.ENCODING@MODIFIER`:
/// `lang_COUNTRY@MODIFIER`, `lang_COUNTRY`, `lang@MODIFIER`, `lang`.
pub(crate) fn locale_candidates(locale: &str) -> Vec<String> {
    let (base, modifier) = match locale.split_once('@') {
        Some((base, modifier)) => (base, Some(modifier)),
        None => (locale, None),
    };
    let base = base.split('.').next().unwrap_or(base);
    if base.is_empty() || base == "C" || base == "POSIX" {
        return Vec::new();
    }
    let (lang, country) = match base.split_once('_') {
        Some((lang, country)) => (lang, Some(country)),
        None => (base, None),
    };
    let mut out = Vec::new();
    if let (Some(country), Some(modifier)) = (country, modifier) {
        out.push(format!("{lang}_{country}@{modifier}"));
    }
    if let Some(country) = country {
        out.push(format!("{lang}_{country}"));
    }
    if let Some(modifier) = modifier {
        out.push(format!("{lang}@{modifier}"));
    }
    out.push(lang.to_owned());
    out
}

/// Locales for `Name[...]` and friends: the interface language chosen in
/// SuperDesktop settings, otherwise the session locale.
fn current_locales() -> Vec<String> {
    static CACHE: Mutex<Option<(Instant, Vec<String>)>> = Mutex::new(None);
    if let Ok(cache) = CACHE.lock()
        && let Some((stamp, locales)) = cache.as_ref()
        && stamp.elapsed() < Duration::from_secs(1)
    {
        return locales.clone();
    }
    let configured = std::env::var("SUPERDESKTOP_LOCALE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            let (mut store, target) = crate::common::settings_file::production_settings_store().ok()?;
            Some(store.load(&target).ok()?.settings.locale?.bcp47().to_owned())
        })
        .map(|tag| tag.trim().replace('-', "_"));
    let locales = configured
        .or_else(|| {
            ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .filter_map(|name| std::env::var(name).ok())
                .find(|value| !value.is_empty())
        })
        .map(|value| locale_candidates(&value))
        .unwrap_or_default();
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some((Instant::now(), locales.clone()));
    }
    locales
}

fn localized(keys: &HashMap<String, String>, key: &str, locales: &[String]) -> Option<String> {
    locales
        .iter()
        .find_map(|locale| keys.get(&format!("{key}[{locale}]")))
        .or_else(|| keys.get(key))
        .filter(|value| !value.is_empty())
        .cloned()
}

fn list(value: Option<&String>) -> Vec<String> {
    value
        .map(|value| {
            value
                .split(';')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

impl DesktopEntry {
    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let id = path.file_name()?.to_string_lossy().into_owned();
        Self::parse(&text, id, path, &current_locales())
    }

    pub fn parse(text: &str, id: String, path: &Path, locales: &[String]) -> Option<Self> {
        let groups = parse_groups(text);
        let keys = groups.get("Desktop Entry")?;
        let truthy = |key: &str| keys.get(key).is_some_and(|value| value == "true");
        let kind = keys.get("Type").map(String::as_str).unwrap_or("Application");
        let actions = list(keys.get("Actions"))
            .into_iter()
            .filter_map(|action| {
                let group = groups.get(&format!("Desktop Action {action}"))?;
                Some(DesktopAction {
                    name: localized(group, "Name", locales)?,
                    exec: group.get("Exec").cloned(),
                    icon: group.get("Icon").cloned(),
                    id: action,
                })
            })
            .collect();
        Some(Self {
            id,
            path: path.to_owned(),
            name: localized(keys, "Name", locales)?,
            generic_name: localized(keys, "GenericName", locales),
            comment: localized(keys, "Comment", locales),
            keywords: list(localized(keys, "Keywords", locales).as_ref()),
            categories: list(keys.get("Categories")),
            icon: keys.get("Icon").cloned().filter(|value| !value.is_empty()),
            exec: keys.get("Exec").cloned().filter(|value| !value.is_empty()),
            try_exec: keys.get("TryExec").cloned().filter(|value| !value.is_empty()),
            path_directory: keys.get("Path").map(PathBuf::from).filter(|path| path.is_absolute()),
            terminal: truthy("Terminal"),
            no_display: truthy("NoDisplay"),
            hidden: truthy("Hidden"),
            only_show_in: list(keys.get("OnlyShowIn")),
            not_show_in: list(keys.get("NotShowIn")),
            startup_wm_class: keys.get("StartupWMClass").cloned().filter(|value| !value.is_empty()),
            actions,
            is_application: kind == "Application",
        })
    }

    /// Whether a launcher should list this entry in `desktops`
    /// (`XDG_CURRENT_DESKTOP` components).
    pub fn should_show(&self, desktops: &[String]) -> bool {
        if !self.is_application || self.no_display || self.hidden || self.exec.is_none() {
            return false;
        }
        if !self.only_show_in.is_empty()
            && !self.only_show_in.iter().any(|desktop| desktops.contains(desktop))
        {
            return false;
        }
        if self.not_show_in.iter().any(|desktop| desktops.contains(desktop)) {
            return false;
        }
        self.try_exec.as_deref().is_none_or(executable_exists)
    }

    /// The program named by `Exec`, as written (may be relative to `PATH`).
    pub fn exec_program(&self) -> Option<String> {
        split_exec(self.exec.as_deref()?)?.into_iter().next()
    }

    /// Command line for launching with optional files/URIs.
    pub fn command_line(&self, files: &[PathBuf]) -> Option<Vec<String>> {
        expand_exec(self.exec.as_deref()?, files, self)
    }

    pub fn launch(&self, files: &[PathBuf]) -> std::io::Result<()> {
        self.launch_exec(self.exec.as_deref(), files)
    }

    pub fn launch_action(&self, action: &str) -> std::io::Result<()> {
        let action = self
            .actions
            .iter()
            .find(|candidate| candidate.id == action)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "desktop action"))?;
        self.launch_exec(action.exec.as_deref(), &[])
    }

    fn launch_exec(&self, exec: Option<&str>, files: &[PathBuf]) -> std::io::Result<()> {
        let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "Exec");
        let mut argv = expand_exec(exec.ok_or_else(invalid)?, files, self).ok_or_else(invalid)?;
        if self.terminal {
            argv = terminal_command(argv);
        }
        let (program, arguments) = argv.split_first().ok_or_else(invalid)?;
        let mut command = crate::util::gui_command_from(program, Some(&self.path));
        command
            .args(arguments)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // Let the app know which desktop file launched it (GIO does the same).
            .env("GIO_LAUNCHED_DESKTOP_FILE", &self.path)
            .env("GIO_LAUNCHED_DESKTOP_FILE_PID", std::process::id().to_string());
        if let Some(directory) = &self.path_directory {
            command.current_dir(directory);
        } else if let Some(home) = util::home_dir() {
            command.current_dir(home);
        }
        let mut child = command.spawn()?;
        std::thread::Builder::new()
            .name("superdesktop-reap".into())
            .spawn(move || {
                let _ = child.wait();
            })?;
        Ok(())
    }
}

fn executable_exists(program: &str) -> bool {
    let path = Path::new(program);
    if path.is_absolute() {
        util::is_executable(path)
    } else {
        util::which(program).is_some()
    }
}

/// Splits an `Exec` value into arguments using the spec's quoting rules:
/// double-quoted arguments may escape `"`, `` ` ``, `$` and `\`.
pub fn split_exec(exec: &str) -> Option<Vec<String>> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut in_argument = false;
    let mut chars = exec.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_argument = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => current.push(chars.next()?),
                        other => current.push(other),
                    }
                }
            }
            ' ' | '\t' => {
                if in_argument {
                    arguments.push(std::mem::take(&mut current));
                    in_argument = false;
                }
            }
            other => {
                in_argument = true;
                current.push(other);
            }
        }
    }
    if in_argument {
        arguments.push(current);
    }
    Some(arguments)
}

/// Expands field codes. `%f`/`%u` take the first file, `%F`/`%U` all files;
/// `%i` becomes `--icon <Icon>`, `%c` the name, `%k` the desktop file path.
/// Deprecated codes are dropped.
pub fn expand_exec(exec: &str, files: &[PathBuf], entry: &DesktopEntry) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for argument in split_exec(exec)? {
        match argument.as_str() {
            "%f" | "%u" => out.extend(files.first().map(|file| file.to_string_lossy().into_owned())),
            "%F" | "%U" => out.extend(files.iter().map(|file| file.to_string_lossy().into_owned())),
            "%i" => {
                if let Some(icon) = &entry.icon {
                    out.push("--icon".into());
                    out.push(icon.clone());
                }
            }
            _ => {
                let mut expanded = String::new();
                let mut chars = argument.chars();
                while let Some(ch) = chars.next() {
                    if ch != '%' {
                        expanded.push(ch);
                        continue;
                    }
                    match chars.next() {
                        Some('%') => expanded.push('%'),
                        Some('c') => expanded.push_str(&entry.name),
                        Some('k') => expanded.push_str(&entry.path.to_string_lossy()),
                        Some('f' | 'u') => {
                            if let Some(file) = files.first() {
                                expanded.push_str(&file.to_string_lossy());
                            }
                        }
                        // %F %U %i inside a word, and deprecated %d %D %n %N %v %m.
                        _ => {}
                    }
                }
                if !expanded.is_empty() {
                    out.push(expanded);
                }
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Wraps a command for a terminal emulator (`Terminal=true`).
fn terminal_command(argv: Vec<String>) -> Vec<String> {
    for (terminal, flag) in [
        ("x-terminal-emulator", "-e"),
        ("gnome-terminal", "--"),
        ("kgx", "--"),
        ("ptyxis", "--"),
        ("konsole", "-e"),
        ("xterm", "-e"),
    ] {
        if util::which(terminal).is_some() {
            let mut wrapped = vec![terminal.to_owned(), flag.to_owned()];
            wrapped.extend(argv);
            return wrapped;
        }
    }
    argv
}

/// `applications` directories in precedence order (user first).
pub fn application_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(data) = util::data_home() {
        directories.push(data.join("applications"));
    }
    for directory in util::data_dirs() {
        directories.push(directory.join("applications"));
    }
    // Flatpak and Snap exports, in case XDG_DATA_DIRS does not list them.
    for extra in [
        "/var/lib/flatpak/exports/share/applications",
        "/var/lib/snapd/desktop/applications",
    ] {
        directories.push(PathBuf::from(extra));
    }
    if let Some(data) = util::data_home() {
        directories.push(data.join("flatpak/exports/share/applications"));
    }
    let mut seen = std::collections::HashSet::new();
    directories.retain(|directory| directory.is_dir() && seen.insert(directory.clone()));
    directories
}

/// All entries with unique desktop IDs (earlier directories win), including
/// hidden ones so overrides with `Hidden=true` mask system entries.
pub fn scan(directories: &[PathBuf]) -> Vec<DesktopEntry> {
    let locales = current_locales();
    let mut by_id = BTreeMap::<String, DesktopEntry>::new();
    for directory in directories {
        let mut stack = vec![directory.clone()];
        while let Some(current) = stack.pop() {
            let Ok(children) = std::fs::read_dir(&current) else {
                continue;
            };
            for child in children.flatten() {
                let path = child.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|extension| extension != "desktop") {
                    continue;
                }
                let Ok(relative) = path.strip_prefix(directory) else {
                    continue;
                };
                let id = relative.to_string_lossy().replace('/', "-");
                if by_id.contains_key(&id) {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(&path)
                    && let Some(entry) = DesktopEntry::parse(&text, id.clone(), &path, &locales)
                {
                    by_id.insert(id, entry);
                }
            }
        }
    }
    by_id.into_values().collect()
}

pub fn current_desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|desktop| !desktop.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Visible applications, cached for a few seconds so typing in Start does
/// not rescan the disk for every keystroke.
pub fn visible_applications() -> Vec<DesktopEntry> {
    static CACHE: Mutex<Option<(Instant, Vec<String>, Vec<DesktopEntry>)>> = Mutex::new(None);
    let locales = current_locales();
    if let Ok(cache) = CACHE.lock()
        && let Some((stamp, cached_locales, entries)) = cache.as_ref()
        && stamp.elapsed() < Duration::from_secs(10)
        && *cached_locales == locales
    {
        return entries.clone();
    }
    let desktops = current_desktops();
    let entries = scan(&application_directories())
        .into_iter()
        .filter(|entry| entry.should_show(&desktops))
        .collect::<Vec<_>>();
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some((Instant::now(), locales, entries.clone()));
    }
    entries
}

/// Finds an entry by desktop ID, `.desktop` path, or executable path.
pub fn find_entry(identity: &str) -> Option<DesktopEntry> {
    let path = Path::new(identity);
    if path.is_absolute() && path.extension().is_some_and(|extension| extension == "desktop") {
        return DesktopEntry::load(path);
    }
    if path.is_absolute() {
        return entry_for_executable(path);
    }
    let id = if identity.ends_with(".desktop") {
        identity.to_owned()
    } else {
        format!("{identity}.desktop")
    };
    application_directories().into_iter().find_map(|directory| {
        let candidate = directory.join(id.replace('-', "/"));
        let direct = directory.join(&id);
        [direct, candidate]
            .into_iter()
            .find(|candidate| candidate.is_file())
            .and_then(|candidate| DesktopEntry::load(&candidate))
    })
}

/// The visible entry whose `Exec` program resolves to `executable`.
pub fn entry_for_executable(executable: &Path) -> Option<DesktopEntry> {
    let target = executable.canonicalize().ok()?;
    let name = target.file_name()?.to_string_lossy().into_owned();
    let entries = visible_applications();
    entries
        .iter()
        .find(|entry| {
            entry.exec_program().is_some_and(|program| {
                let resolved = if Path::new(&program).is_absolute() {
                    Some(PathBuf::from(&program))
                } else {
                    util::which(&program)
                };
                resolved.and_then(|path| path.canonicalize().ok()).as_ref() == Some(&target)
            })
        })
        .or_else(|| {
            entries.iter().find(|entry| {
                entry.exec_program().is_some_and(|program| {
                    Path::new(&program).file_name().is_some_and(|file| file.to_string_lossy() == name)
                })
            })
        })
        .cloned()
}

/// Matches a window's `WM_CLASS`/app id to an entry: `StartupWMClass`, then
/// desktop ID, then executable name (all case-insensitive).
pub fn entry_for_window_class(class: &str) -> Option<DesktopEntry> {
    let class = class.trim();
    if class.is_empty() {
        return None;
    }
    let lower = class.to_lowercase();
    let entries = visible_applications();
    entries
        .iter()
        .find(|entry| {
            entry
                .startup_wm_class
                .as_deref()
                .is_some_and(|value| value.eq_ignore_ascii_case(class))
        })
        .or_else(|| {
            entries.iter().find(|entry| {
                entry
                    .id
                    .strip_suffix(".desktop")
                    .is_some_and(|id| id.to_lowercase() == lower || id.to_lowercase().ends_with(&format!(".{lower}")))
            })
        })
        .or_else(|| {
            entries.iter().find(|entry| {
                entry.exec_program().is_some_and(|program| {
                    Path::new(&program)
                        .file_name()
                        .is_some_and(|file| file.to_string_lossy().to_lowercase() == lower)
                })
            })
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[Desktop Entry]
Type=Application
Name=Files
Name[zh_TW]=檔案
GenericName=File Manager
Keywords=folder;manager;
Exec=nautilus --new-window %U
Icon=org.gnome.Nautilus
Terminal=false
Categories=GNOME;Utility;Core;
StartupWMClass=org.gnome.Nautilus
Actions=new-window;

[Desktop Action new-window]
Name=New Window
Name[zh_TW]=新增視窗
Exec=nautilus --new-window
"#;

    fn sample(locales: &[&str]) -> DesktopEntry {
        let locales = locales.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>();
        DesktopEntry::parse(SAMPLE, "org.gnome.Nautilus.desktop".into(), Path::new("/x/org.gnome.Nautilus.desktop"), &locales).unwrap()
    }

    #[test]
    fn parses_localized_names_lists_and_actions() {
        let entry = sample(&["zh_TW", "zh"]);
        assert_eq!(entry.name, "檔案");
        assert_eq!(entry.keywords, vec!["folder", "manager"]);
        assert_eq!(entry.actions.len(), 1);
        assert_eq!(entry.actions[0].name, "新增視窗");
        assert_eq!(sample(&[]).name, "Files");
        assert_eq!(entry.exec_program().as_deref(), Some("nautilus"));
    }

    #[test]
    fn locale_candidates_follow_spec_order() {
        assert_eq!(
            locale_candidates("sr_YU.UTF-8@Latn"),
            vec!["sr_YU@Latn", "sr_YU", "sr@Latn", "sr"]
        );
        assert!(locale_candidates("C.UTF-8").is_empty());
    }

    #[test]
    fn exec_quoting_and_field_codes() {
        let entry = sample(&[]);
        assert_eq!(
            split_exec(r#"sh -c "echo \"hi\" \$HOME" 'x'"#).unwrap(),
            vec!["sh", "-c", "echo \"hi\" $HOME", "'x'"]
        );
        assert_eq!(
            expand_exec("app %U --name=%c %i %d", &[PathBuf::from("/a"), PathBuf::from("/b")], &entry).unwrap(),
            vec!["app", "/a", "/b", "--name=Files", "--icon", "org.gnome.Nautilus"]
        );
        assert_eq!(expand_exec("app %f", &[], &entry).unwrap(), vec!["app"]);
        assert_eq!(expand_exec("app 100%%", &[], &entry).unwrap(), vec!["app", "100%"]);
        assert!(split_exec("app \"unterminated").is_none());
    }

    #[test]
    fn visibility_rules() {
        let mut entry = sample(&[]);
        let gnome = vec!["GNOME".to_owned()];
        assert!(entry.should_show(&gnome) || util::which("nautilus").is_none());
        entry.try_exec = None;
        entry.only_show_in = vec!["KDE".into()];
        assert!(!entry.should_show(&gnome));
        entry.only_show_in.clear();
        entry.not_show_in = vec!["GNOME".into()];
        assert!(!entry.should_show(&gnome));
        entry.not_show_in.clear();
        entry.no_display = true;
        assert!(!entry.should_show(&gnome));
    }

    #[test]
    fn scan_uses_spec_ids_and_first_directory_wins() {
        let root = std::env::temp_dir().join(format!("sd-desktop-scan-{}", std::process::id()));
        let user = root.join("user");
        let system = root.join("system");
        std::fs::create_dir_all(user.join("vendor")).unwrap();
        std::fs::create_dir_all(&system).unwrap();
        std::fs::write(system.join("a.desktop"), "[Desktop Entry]\nName=System A\nExec=true\n").unwrap();
        std::fs::write(user.join("a.desktop"), "[Desktop Entry]\nName=User A\nExec=true\n").unwrap();
        std::fs::write(user.join("vendor/b.desktop"), "[Desktop Entry]\nName=B\nExec=true\n").unwrap();
        let entries = scan(&[user, system]);
        let names = entries.iter().map(|entry| (entry.id.as_str(), entry.name.as_str())).collect::<Vec<_>>();
        assert_eq!(names, vec![("a.desktop", "User A"), ("vendor-b.desktop", "B")]);
        let _ = std::fs::remove_dir_all(root);
    }
}
