use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use crate::ResolvedExecutable;

pub const INITIAL_PATH_ENV: &str = "EXPLORER_INITIAL_PATH";
pub const WIN_E_ENV: &str = "SUPEREXPLORER_WIN_E";
pub(crate) const REUSE_INITIAL_FOLDER_ENV: &str = "SUPEREXPLORER_REUSE_INITIAL_FOLDER";

/// Metadata of a launch target. Windows refuses reparse points; Linux
/// follows symbolic links (the target is canonicalized afterwards).
#[cfg(windows)]
fn target_metadata(path: &Path) -> Option<fs::Metadata> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    fs::symlink_metadata(path)
        .ok()
        .filter(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}

#[cfg(not(windows))]
fn target_metadata(path: &Path) -> Option<fs::Metadata> {
    fs::metadata(path).ok()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchSpec {
    pub application: PathBuf,
    pub executable_identity: String,
    pub arguments: Vec<OsString>,
    pub child_environment: BTreeMap<OsString, OsString>,
    pub display_name: &'static str,
    pub claims_this_pc: bool,
}

pub fn build_default_launch(executable: &ResolvedExecutable) -> LaunchSpec {
    LaunchSpec {
        application: executable.path.clone(),
        executable_identity: executable.identity.clone(),
        arguments: Vec::new(),
        child_environment: BTreeMap::new(),
        display_name: "SuperExplorer",
        claims_this_pc: false,
    }
}

pub fn build_win_e_launch(executable: &ResolvedExecutable) -> LaunchSpec {
    let mut child_environment = BTreeMap::new();
    child_environment.insert(OsString::from(WIN_E_ENV), OsString::from("1"));
    LaunchSpec {
        application: executable.path.clone(),
        executable_identity: executable.identity.clone(),
        arguments: Vec::new(),
        child_environment,
        display_name: "SuperExplorer",
        claims_this_pc: true,
    }
}

pub fn build_folder_launch(
    executable: &ResolvedExecutable,
    directory: &Path,
) -> Result<LaunchSpec, &'static str> {
    if !directory.is_absolute() {
        return Err("invalid-initial-directory");
    }
    let metadata = target_metadata(directory).ok_or("invalid-initial-directory")?;
    if !metadata.is_dir() {
        return Err("invalid-initial-directory");
    }
    let canonical = directory
        .canonicalize()
        .map_err(|_| "invalid-initial-directory")?;
    let mut child_environment = BTreeMap::new();
    child_environment.insert(OsString::from(INITIAL_PATH_ENV), canonical.into_os_string());
    child_environment.insert(
        OsString::from(REUSE_INITIAL_FOLDER_ENV),
        OsString::from("1"),
    );
    Ok(LaunchSpec {
        application: executable.path.clone(),
        executable_identity: executable.identity.clone(),
        arguments: Vec::new(),
        child_environment,
        display_name: "SuperExplorer",
        claims_this_pc: false,
    })
}

pub fn build_reveal_launch(
    executable: &ResolvedExecutable,
    file: &Path,
) -> Result<LaunchSpec, &'static str> {
    const INVALID_TARGET: &str = "invalid-reveal-file";
    if !file.is_absolute() {
        return Err(INVALID_TARGET);
    }
    let metadata = target_metadata(file).ok_or(INVALID_TARGET)?;
    if !metadata.is_file() {
        return Err(INVALID_TARGET);
    }
    let canonical = file.canonicalize().map_err(|_| INVALID_TARGET)?;
    Ok(LaunchSpec {
        // Pass the path separately using the existing SuperExplorer /select
        // route so Windows can quote Unicode and spaces without a shell.
        arguments: vec![OsString::from("/select,"), canonical.into_os_string()],
        ..build_default_launch(executable)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecutableCandidate;
    fn executable() -> ResolvedExecutable {
        ResolvedExecutable {
            path: PathBuf::from(r"C:\Program Files\SuperExplorer.exe"),
            candidate: ExecutableCandidate::Setting,
            identity: "id".into(),
        }
    }
    #[test]
    fn default_is_truthful_and_has_no_initial_path() {
        let spec = build_default_launch(&executable());
        assert!(spec.child_environment.is_empty());
        assert_eq!(spec.display_name, "SuperExplorer");
        assert!(!spec.claims_this_pc)
    }
    #[test]
    fn win_e_launch_opens_this_pc_in_a_new_process() {
        let spec = build_win_e_launch(&executable());
        assert_eq!(
            spec.child_environment.get(&OsString::from(WIN_E_ENV)),
            Some(&OsString::from("1"))
        );
        assert!(spec.claims_this_pc);
        assert!(
            spec.child_environment
                .get(&OsString::from(INITIAL_PATH_ENV))
                .is_none()
        );
    }
    #[test]
    fn unicode_space_and_special_folder_round_trip_without_parent_mutation() {
        let root = std::env::temp_dir().join(format!("橋 接 folder & [] {}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let before = std::env::var_os(INITIAL_PATH_ENV);
        let before_reuse = std::env::var_os(REUSE_INITIAL_FOLDER_ENV);
        let spec = build_folder_launch(&executable(), &root).unwrap();
        assert_eq!(
            spec.child_environment
                .get(&OsString::from(INITIAL_PATH_ENV)),
            Some(&root.canonicalize().unwrap().into_os_string())
        );
        assert_eq!(std::env::var_os(INITIAL_PATH_ENV), before);
        assert_eq!(
            spec.child_environment
                .get(&OsString::from(REUSE_INITIAL_FOLDER_ENV)),
            Some(&OsString::from("1"))
        );
        assert_eq!(std::env::var_os(REUSE_INITIAL_FOLDER_ENV), before_reuse);
        fs::remove_dir_all(root).unwrap()
    }
    #[test]
    fn relative_missing_and_regular_file_are_rejected_before_spawn() {
        let root = std::env::temp_dir().join(format!("bridge-invalid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file.txt");
        fs::write(&file, b"x").unwrap();
        for path in [PathBuf::from("relative"), root.join("missing"), file] {
            assert_eq!(
                build_folder_launch(&executable(), &path),
                Err("invalid-initial-directory")
            )
        }
        fs::remove_dir_all(root).unwrap()
    }

    #[test]
    fn reveal_passes_an_existing_file_as_a_separate_unicode_argument() {
        let root = std::env::temp_dir().join(format!("bridge-selection-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = root.join("報告 & [,] å.txt");
        fs::write(&file, "").unwrap();
        let spec = build_reveal_launch(&executable(), &file).unwrap();
        assert_eq!(
            spec.arguments,
            [
                OsString::from("/select,"),
                file.canonicalize().unwrap().into_os_string()
            ]
        );
        assert!(spec.child_environment.is_empty());
        assert_eq!(
            build_reveal_launch(&executable(), &root),
            Err("invalid-reveal-file")
        );
        fs::remove_file(&file).unwrap();
        assert_eq!(
            build_reveal_launch(&executable(), &file),
            Err("invalid-reveal-file")
        );
        assert_eq!(
            build_reveal_launch(&executable(), Path::new("relative.txt")),
            Err("invalid-reveal-file")
        );
        fs::remove_dir(root).unwrap();
    }
}
