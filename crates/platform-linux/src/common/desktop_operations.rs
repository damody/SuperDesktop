//! Linux counterpart of `platform-win::common::desktop_operations`: admitted
//! filesystem effects used by the desktop operation controller.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::util;


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CollisionPolicy {
    Fail,
    Replace,
    Rename,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferTerminal {
    Completed,
    Cancelled,
}

#[derive(Debug)]
pub enum FileOperationError {
    OutsideAllowedRoot,
    InvalidName,
    Collision,
    UnsupportedItem,
    RecycleFailed(i32),
    Io(io::Error),
}

impl From<io::Error> for FileOperationError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// POSIX names: anything but `/` and NUL, not `.`/`..`, at most 255 bytes.
pub fn validate_filename(name: &str) -> Result<(), FileOperationError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.len() > 255
        || trimmed.chars().any(|value| value == '/' || value == '\0')
    {
        return Err(FileOperationError::InvalidName);
    }
    Ok(())
}

pub fn admit_existing(
    path: &Path,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, FileOperationError> {
    let canonical = path.canonicalize()?;
    let admitted = allowed_roots.iter().any(|root| {
        root.canonicalize()
            .is_ok_and(|root| canonical.starts_with(root))
    });
    if admitted {
        Ok(canonical)
    } else {
        Err(FileOperationError::OutsideAllowedRoot)
    }
}

fn admit_existing_item(
    path: &Path,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, FileOperationError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err(FileOperationError::UnsupportedItem);
    }
    admit_existing(path, allowed_roots)
}

pub fn rename_item(
    source: &Path,
    new_name: &str,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, FileOperationError> {
    validate_filename(new_name)?;
    let source = admit_existing_item(source, allowed_roots)?;
    let destination = source
        .parent()
        .ok_or(FileOperationError::UnsupportedItem)?
        .join(new_name);
    if destination.exists() {
        return Err(FileOperationError::Collision);
    }
    fs::rename(&source, &destination)?;
    Ok(destination)
}

pub fn create_directory(
    parent: &Path,
    requested_name: &str,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, FileOperationError> {
    validate_filename(requested_name)?;
    let parent = admit_existing(parent, allowed_roots)?;
    let destination = resolve_destination(&parent.join(requested_name), CollisionPolicy::Rename)?;
    fs::create_dir(&destination)?;
    Ok(destination)
}

/// Moves the item to the freedesktop trash (`gio trash`), so Files can
/// restore it.
pub fn recycle_item(path: &Path, allowed_roots: &[PathBuf]) -> Result<(), FileOperationError> {
    let path = admit_existing_item(path, allowed_roots)?;
    if util::which("gio").is_none() {
        return Err(FileOperationError::RecycleFailed(-1));
    }
    let status = std::process::Command::new("gio")
        .arg("trash")
        .arg("--")
        .arg(&path)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(FileOperationError::RecycleFailed(status.code().unwrap_or(-1)))
    }
}

pub fn permanent_delete(
    path: &Path,
    allowed_roots: &[PathBuf],
    explicitly_allowed: bool,
) -> Result<(), FileOperationError> {
    if !explicitly_allowed {
        return Err(FileOperationError::UnsupportedItem);
    }
    let path = admit_existing_item(path, allowed_roots)?;
    if path.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Requires an explicit, default-no confirmation before the caller may select
/// `PermanentExplicit`. The dialog owns no mutation authority itself.
pub fn confirm_permanent_delete(display_name: &str) -> bool {
    let _ = Duration::ZERO;
    if display_name.trim().is_empty() || display_name.contains('\0') {
        return false;
    }
    util::confirm(
        "Delete permanently",
        &format!("Permanently delete \"{display_name}\"? This cannot be undone."),
    )
}

pub fn copy_file_cancellable(
    source: &Path,
    destination: &Path,
    allowed_roots: &[PathBuf],
    collision: CollisionPolicy,
    mut continue_copy: impl FnMut(u64, u64) -> bool,
) -> Result<(PathBuf, TransferTerminal), FileOperationError> {
    let source = admit_existing_item(source, allowed_roots)?;
    let source_metadata = fs::symlink_metadata(&source)?;
    if source_metadata.file_type().is_symlink() || is_reparse_point(&source_metadata) {
        return Err(FileOperationError::UnsupportedItem);
    }
    let destination_parent = destination
        .parent()
        .ok_or(FileOperationError::UnsupportedItem)?;
    let parent = admit_existing(destination_parent, allowed_roots)?;
    let requested_name = destination
        .file_name()
        .ok_or(FileOperationError::InvalidName)?;
    validate_filename(&requested_name.to_string_lossy())?;
    if parent.starts_with(&source) {
        return Err(FileOperationError::UnsupportedItem);
    }
    let destination = resolve_destination(&parent.join(requested_name), collision)?;
    if source_metadata.is_file() {
        return copy_regular_file(
            &source,
            &destination,
            source_metadata.len(),
            &mut continue_copy,
        );
    }
    if !source_metadata.is_dir() {
        return Err(FileOperationError::UnsupportedItem);
    }

    let entries = collect_copy_entries(&source)?;
    let total = entries
        .iter()
        .map(|entry| entry.bytes)
        .try_fold(0u64, u64::checked_add)
        .ok_or(FileOperationError::UnsupportedItem)?;
    if !continue_copy(0, total) {
        return Ok((destination, TransferTerminal::Cancelled));
    }
    fs::create_dir(&destination)?;
    let result = copy_directory_entries(&destination, &entries, total, &mut continue_copy);
    match result {
        Ok(terminal) => Ok((destination, terminal)),
        Err(error) => {
            let _ = fs::remove_dir_all(&destination);
            Err(error)
        }
    }
}

#[derive(Debug)]
struct CopyEntry {
    source: PathBuf,
    canonical_source: PathBuf,
    relative: PathBuf,
    directory: bool,
    bytes: u64,
}

fn collect_copy_entries(source: &Path) -> Result<Vec<CopyEntry>, FileOperationError> {
    fn visit(
        root: &Path,
        directory: &Path,
        output: &mut Vec<CopyEntry>,
    ) -> Result<(), FileOperationError> {
        let mut children = fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
        children.sort_by_key(std::fs::DirEntry::file_name);
        for child in children {
            let path = child.path();
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
                return Err(FileOperationError::UnsupportedItem);
            }
            let canonical_source = path.canonicalize()?;
            if !canonical_source.starts_with(root) {
                return Err(FileOperationError::OutsideAllowedRoot);
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|_| FileOperationError::OutsideAllowedRoot)?
                .to_path_buf();
            if metadata.is_dir() {
                output.push(CopyEntry {
                    source: path.clone(),
                    canonical_source,
                    relative,
                    directory: true,
                    bytes: 0,
                });
                visit(root, &path, output)?;
            } else if metadata.is_file() {
                output.push(CopyEntry {
                    source: path,
                    canonical_source,
                    relative,
                    directory: false,
                    bytes: metadata.len(),
                });
            } else {
                return Err(FileOperationError::UnsupportedItem);
            }
        }
        Ok(())
    }
    let mut output = Vec::new();
    visit(source, source, &mut output)?;
    Ok(output)
}

fn copy_directory_entries(
    destination: &Path,
    entries: &[CopyEntry],
    total: u64,
    continue_copy: &mut impl FnMut(u64, u64) -> bool,
) -> Result<TransferTerminal, FileOperationError> {
    let mut copied = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    for entry in entries {
        revalidate_copy_entry(entry)?;
        let target = destination.join(&entry.relative);
        if entry.directory {
            fs::create_dir(&target)?;
            continue;
        }
        if !continue_copy(copied, total) {
            fs::remove_dir_all(destination)?;
            return Ok(TransferTerminal::Cancelled);
        }
        let mut input = File::open(&entry.source)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        loop {
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read])?;
            copied = copied.saturating_add(read as u64);
            if !continue_copy(copied, total) {
                drop(output);
                fs::remove_dir_all(destination)?;
                return Ok(TransferTerminal::Cancelled);
            }
        }
        output.sync_all()?;
    }
    Ok(TransferTerminal::Completed)
}

fn revalidate_copy_entry(entry: &CopyEntry) -> Result<(), FileOperationError> {
    let metadata = fs::symlink_metadata(&entry.source)?;
    if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err(FileOperationError::UnsupportedItem);
    }
    if metadata.is_dir() != entry.directory
        || (!entry.directory && (!metadata.is_file() || metadata.len() != entry.bytes))
        || entry.source.canonicalize()? != entry.canonical_source
    {
        return Err(FileOperationError::UnsupportedItem);
    }
    Ok(())
}

fn copy_regular_file(
    source: &Path,
    destination: &Path,
    total: u64,
    continue_copy: &mut impl FnMut(u64, u64) -> bool,
) -> Result<(PathBuf, TransferTerminal), FileOperationError> {
    if !continue_copy(0, total) {
        return Ok((destination.to_path_buf(), TransferTerminal::Cancelled));
    }
    let result = (|| {
        let mut input = File::open(source)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        let mut copied = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read])?;
            copied = copied.saturating_add(read as u64);
            if !continue_copy(copied, total) {
                return Ok(TransferTerminal::Cancelled);
            }
        }
        output.sync_all()?;
        Ok(TransferTerminal::Completed)
    })();
    match result {
        Ok(TransferTerminal::Completed) => {
            Ok((destination.to_path_buf(), TransferTerminal::Completed))
        }
        Ok(TransferTerminal::Cancelled) => {
            let _ = fs::remove_file(destination);
            Ok((destination.to_path_buf(), TransferTerminal::Cancelled))
        }
        Err(error) => {
            let _ = fs::remove_file(destination);
            Err(error)
        }
    }
}

/// Linux has no reparse points; symbolic links are rejected separately.
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    let _ = metadata;
    false
}

pub fn move_item(
    source: &Path,
    destination: &Path,
    allowed_roots: &[PathBuf],
    collision: CollisionPolicy,
) -> Result<PathBuf, FileOperationError> {
    let source = admit_existing_item(source, allowed_roots)?;
    let parent = admit_existing(
        destination
            .parent()
            .ok_or(FileOperationError::UnsupportedItem)?,
        allowed_roots,
    )?;
    let name = destination
        .file_name()
        .ok_or(FileOperationError::InvalidName)?;
    validate_filename(&name.to_string_lossy())?;
    let destination = resolve_destination(&parent.join(name), collision)?;
    fs::rename(source, &destination)?;
    Ok(destination)
}

fn resolve_destination(
    path: &Path,
    collision: CollisionPolicy,
) -> Result<PathBuf, FileOperationError> {
    if !path.exists() {
        return Ok(path.to_owned());
    }
    match collision {
        CollisionPolicy::Fail => Err(FileOperationError::Collision),
        CollisionPolicy::Replace => {
            let metadata = fs::symlink_metadata(path)?;
            if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
                return Err(FileOperationError::UnsupportedItem);
            }
            if metadata.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
            Ok(path.to_owned())
        }
        CollisionPolicy::Rename => {
            let parent = path.parent().ok_or(FileOperationError::UnsupportedItem)?;
            let stem = path
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("item");
            let extension = path.extension().and_then(|value| value.to_str());
            for index in 2..=10_000 {
                let name = match extension {
                    Some(extension) => format!("{stem} ({index}).{extension}"),
                    None => format!("{stem} ({index})"),
                };
                let candidate = parent.join(name);
                if !candidate.exists() {
                    return Ok(candidate);
                }
            }
            Err(FileOperationError::Collision)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink as symlink_file;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

    fn fixture() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "superdesktop-file-ops-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn rename_copy_collision_cancel_and_delete_are_admitted() {
        let root = fixture();
        let source = root.join("source.txt");
        let folder = create_directory(&root, "New folder", std::slice::from_ref(&root)).unwrap();
        let renamed_folder =
            create_directory(&root, "New folder", std::slice::from_ref(&root)).unwrap();
        assert_ne!(folder, renamed_folder);
        fs::write(&source, vec![7u8; 200_000]).unwrap();
        let renamed = rename_item(&source, "renamed.txt", std::slice::from_ref(&root)).unwrap();
        let copy = root.join("copy.txt");
        let (_, terminal) = copy_file_cancellable(
            &renamed,
            &copy,
            std::slice::from_ref(&root),
            CollisionPolicy::Fail,
            |copied, _| copied == 0,
        )
        .unwrap();
        assert_eq!(terminal, TransferTerminal::Cancelled);
        assert!(!copy.exists());
        fs::write(&copy, b"collision").unwrap();
        assert!(matches!(
            copy_file_cancellable(
                &renamed,
                &copy,
                std::slice::from_ref(&root),
                CollisionPolicy::Fail,
                |_, _| true
            ),
            Err(FileOperationError::Collision)
        ));
        assert!(permanent_delete(&renamed, std::slice::from_ref(&root), false).is_err());
        permanent_delete(&renamed, std::slice::from_ref(&root), true).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_names_and_outside_roots_fail_closed() {
        assert!(validate_filename("a/b.txt").is_err());
        assert!(validate_filename("..").is_err());
        assert!(validate_filename("CON.txt").is_ok());
        assert!(!confirm_permanent_delete(""));
        assert!(!confirm_permanent_delete("bad\0name"));
        let root = fixture();
        assert!(admit_existing(Path::new("C:\\Windows"), std::slice::from_ref(&root)).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recursive_directory_copy_reports_aggregate_progress_and_rolls_back_cancel() {
        let root = fixture();
        let source = root.join("source-folder");
        fs::create_dir_all(source.join("nested/empty")).unwrap();
        fs::write(source.join("first.bin"), vec![1u8; 90_000]).unwrap();
        fs::write(source.join("nested/second.bin"), vec![2u8; 80_000]).unwrap();

        let cancelled = root.join("cancelled-folder");
        let mut observed_total = 0;
        let (_, terminal) = copy_file_cancellable(
            &source,
            &cancelled,
            std::slice::from_ref(&root),
            CollisionPolicy::Fail,
            |copied, total| {
                observed_total = total;
                copied < 100_000
            },
        )
        .unwrap();
        assert_eq!(terminal, TransferTerminal::Cancelled);
        assert_eq!(observed_total, 170_000);
        assert!(!cancelled.exists());
        assert!(source.join("nested/second.bin").exists());

        let copied = root.join("copied-folder");
        let (_, terminal) = copy_file_cancellable(
            &source,
            &copied,
            std::slice::from_ref(&root),
            CollisionPolicy::Fail,
            |_, _| true,
        )
        .unwrap();
        assert_eq!(terminal, TransferTerminal::Completed);
        assert_eq!(
            fs::read(copied.join("first.bin")).unwrap(),
            vec![1u8; 90_000]
        );
        assert_eq!(
            fs::read(copied.join("nested/second.bin")).unwrap(),
            vec![2u8; 80_000]
        );
        assert!(copied.join("nested/empty").is_dir());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reparse_items_and_replace_destinations_never_mutate_their_targets() {
        let root = fixture();
        let target = root.join("target.txt");
        let link = root.join("link.txt");
        fs::write(&target, b"target").unwrap();
        if symlink_file(&target, &link).is_err() {
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let roots = std::slice::from_ref(&root);

        assert!(matches!(
            rename_item(&link, "renamed.txt", roots),
            Err(FileOperationError::UnsupportedItem)
        ));
        assert!(matches!(
            copy_file_cancellable(
                &link,
                &root.join("copy.txt"),
                roots,
                CollisionPolicy::Fail,
                |_, _| true
            ),
            Err(FileOperationError::UnsupportedItem)
        ));
        assert!(matches!(
            move_item(&link, &root.join("moved.txt"), roots, CollisionPolicy::Fail),
            Err(FileOperationError::UnsupportedItem)
        ));
        assert!(matches!(
            recycle_item(&link, roots),
            Err(FileOperationError::UnsupportedItem)
        ));
        assert!(matches!(
            permanent_delete(&link, roots, true),
            Err(FileOperationError::UnsupportedItem)
        ));

        let source = root.join("source.txt");
        fs::write(&source, b"source").unwrap();
        assert!(matches!(
            copy_file_cancellable(&source, &link, roots, CollisionPolicy::Replace, |_, _| true),
            Err(FileOperationError::UnsupportedItem)
        ));
        assert_eq!(fs::read(&target).unwrap(), b"target");
        assert!(link.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
