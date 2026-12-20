//! Linux counterpart of `platform-win::common::settings_file`.
//!
//! Settings live in `$XDG_CONFIG_HOME/superdesktop/settings.json`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use settings_store::{AtomicSettingsFileSystem, FixtureRootGuard, SettingsStore, StoreError};

use crate::util;

#[derive(Default)]
pub struct NativeSettingsFileSystem;

impl AtomicSettingsFileSystem for NativeSettingsFileSystem {
    fn read(&mut self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    fn write_temp_synced(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    fn atomic_replace(&mut self, temporary: &Path, target: &Path) -> io::Result<()> {
        // rename(2) atomically replaces the target on the same file system.
        fs::rename(temporary, target)
    }

    fn sync_parent(&mut self, parent: &Path) -> io::Result<()> {
        File::open(parent)?.sync_all()
    }

    fn quarantine(&mut self, source: &Path, destination: &Path) -> io::Result<()> {
        fs::rename(source, destination)
    }
}

pub fn production_settings_store()
-> Result<(SettingsStore<NativeSettingsFileSystem>, PathBuf), StoreError> {
    let config = util::config_home()
        .ok_or_else(|| StoreError::Io(io::Error::new(io::ErrorKind::NotFound, "XDG_CONFIG_HOME")))?;
    let root = config.join("superdesktop");
    fs::create_dir_all(&root).map_err(StoreError::Io)?;
    let guard = FixtureRootGuard::new(&root)?;
    let target = guard.root().join("settings.json");
    Ok((SettingsStore::new(NativeSettingsFileSystem, guard), target))
}
