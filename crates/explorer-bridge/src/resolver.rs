use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutableCandidate {
    Setting,
    DeveloperRelease,
    Adjacent,
    Installed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedExecutable {
    pub path: PathBuf,
    pub candidate: ExecutableCandidate,
    pub identity: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolverTrace {
    pub selected: Option<ExecutableCandidate>,
    pub decisions: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ExecutableResolver {
    pub setting: Option<PathBuf>,
    pub developer_release: PathBuf,
    pub adjacent: PathBuf,
}

impl ExecutableResolver {
    pub fn resolve(&self) -> Result<(ResolvedExecutable, ResolverTrace), ResolverTrace> {
        self.resolve_with_installations(std::iter::empty())
    }

    pub fn resolve_with_installations(
        &self,
        installed: impl IntoIterator<Item = PathBuf>,
    ) -> Result<(ResolvedExecutable, ResolverTrace), ResolverTrace> {
        let candidates = [
            self.setting
                .as_ref()
                .map(|path| (ExecutableCandidate::Setting, path)),
            Some((
                ExecutableCandidate::DeveloperRelease,
                &self.developer_release,
            )),
            Some((ExecutableCandidate::Adjacent, &self.adjacent)),
        ];
        let mut trace = ResolverTrace {
            selected: None,
            decisions: Vec::new(),
        };
        let direct = candidates
            .into_iter()
            .flatten()
            .find_map(|(candidate, path)| try_candidate(candidate, path, &mut trace));
        let selected = direct.or_else(|| {
            installed.into_iter().find_map(|path| {
                try_candidate(ExecutableCandidate::Installed, &path, &mut trace)
            })
        });
        match selected {
            Some(executable) => Ok((executable, trace)),
            None => Err(trace),
        }
    }
}

fn try_candidate(
    candidate: ExecutableCandidate,
    path: &Path,
    trace: &mut ResolverTrace,
) -> Option<ResolvedExecutable> {
    match validate(path) {
        Ok((path, identity)) => {
            trace.selected = Some(candidate);
            trace
                .decisions
                .push(format!("{candidate:?}:accepted:{}", redact(&path)));
            Some(ResolvedExecutable {
                path,
                candidate,
                identity,
            })
        }
        Err(reason) => {
            trace
                .decisions
                .push(format!("{candidate:?}:rejected:{reason}:{}", redact(path)));
            None
        }
    }
}

fn validate(path: &Path) -> Result<(PathBuf, String), &'static str> {
    if !path.is_absolute() {
        return Err("not-absolute");
    }
    #[cfg(windows)]
    let metadata = fs::symlink_metadata(path).map_err(|_| "missing")?;
    // Linux installs usually expose the program through a symlink
    // (`/usr/bin/superexplorer`); identity uses the canonical target.
    #[cfg(not(windows))]
    let metadata = fs::metadata(path).map_err(|_| "missing")?;
    if !metadata.is_file() {
        return Err("not-regular-file");
    }
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&metadata) & 0x400 != 0 {
        return Err("reparse-point");
    }
    #[cfg(not(windows))]
    if std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 == 0 {
        return Err("not-executable");
    }
    let canonical = path.canonicalize().map_err(|_| "canonicalize")?;
    let identity = identity_from(&canonical, &metadata);
    Ok((canonical, identity))
}

pub(crate) fn executable_identity(path: &Path) -> Result<String, &'static str> {
    validate(path).map(|(_, identity)| identity)
}

fn identity_from(canonical: &Path, metadata: &fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!(
        "exe:{}:{}:{modified}",
        metadata.len(),
        canonical.to_string_lossy().to_ascii_lowercase()
    )
}

pub fn redact(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("<redacted>{}{name}", std::path::MAIN_SEPARATOR))
        .unwrap_or_else(|| "<redacted>".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    /// Candidates must be executable on Unix; Windows has no mode bits.
    fn executable(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _ = path;
    }
    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!(
            "superdesktop-resolver-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }
    #[test]
    fn priority_is_setting_then_developer_then_adjacent() {
        let root = temp();
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let setting = root.join("setting.exe");
        let developer = root.join("developer.exe");
        fs::File::create(&setting).unwrap().write_all(b"x").unwrap();
        fs::File::create(&developer)
            .unwrap()
            .write_all(b"x")
            .unwrap();
        executable(&setting);
        executable(&developer);
        let resolver = ExecutableResolver {
            setting: Some(setting.clone()),
            developer_release: developer,
            adjacent: root.join("adjacent.exe"),
        };
        let (resolved, trace) = resolver.resolve().unwrap();
        assert_eq!(resolved.path, setting.canonicalize().unwrap());
        assert_eq!(trace.selected, Some(ExecutableCandidate::Setting));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn missing_directory_relative_and_path_substitution_fail_closed() {
        let root = temp();
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let resolver = ExecutableResolver {
            setting: Some(PathBuf::from("SuperExplorer.exe")),
            developer_release: root.clone(),
            adjacent: root.join("missing.exe"),
        };
        let trace = resolver.resolve().unwrap_err();
        assert!(
            trace
                .decisions
                .iter()
                .any(|decision| decision.contains("not-absolute"))
        );
        assert!(
            trace
                .decisions
                .iter()
                .any(|decision| decision.contains("not-regular-file"))
        );
        assert!(
            trace
                .decisions
                .iter()
                .all(|decision| !decision.contains(&root.to_string_lossy().to_string()))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn registered_candidates_are_lazy_and_skip_invalid_installations() {
        let root = temp();
        fs::create_dir(&root).unwrap();
        let adjacent = root.join("adjacent.exe");
        let installed = root.join("SuperExplorer.exe");
        let resolver = ExecutableResolver {
            setting: None,
            developer_release: root.join("developer.exe"),
            adjacent: adjacent.clone(),
        };
        fs::write(&adjacent, b"adjacent").unwrap();
        fs::write(&installed, b"installed").unwrap();
        executable(&adjacent);
        executable(&installed);
        let (resolved, _) = resolver.resolve_with_installations(
            std::iter::from_fn(|| -> Option<PathBuf> { panic!("local executable takes precedence") }),
        ).unwrap();
        assert_eq!(resolved.candidate, ExecutableCandidate::Adjacent);

        fs::remove_file(adjacent).unwrap();
        let (resolved, trace) = resolver
            .resolve_with_installations([root.join("stale/SuperExplorer.exe"), installed.clone()])
            .unwrap();
        assert_eq!(trace.selected, Some(ExecutableCandidate::Installed));
        let location = root.join("下載 & [測試]");
        fs::create_dir(&location).unwrap();
        let spec = crate::build_folder_launch(&resolved, &location).unwrap();
        assert_eq!(spec.application, installed.canonicalize().unwrap());
        assert_eq!(
            spec.child_environment[std::ffi::OsStr::new(crate::command::INITIAL_PATH_ENV)],
            location.canonicalize().unwrap().into_os_string(),
        );
        fs::remove_dir(location).unwrap();
        fs::remove_file(installed).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
