//! Taskbar symbols compiled into the executable.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString, Svg, svg};

macro_rules! symbols {
    ($($name:literal),+ $(,)?) => {
        const SYMBOLS: &[(&str, &[u8])] =
            &[$((concat!("taskbar/", $name), include_bytes!(concat!("../assets/", $name)))),+];
    };
}

symbols!(
    "chevron-up.svg",
    "network-status.svg",
    "search.svg",
    "task-view.svg",
    "volume-status.svg",
    "windows-start.svg",
);

/// Serves the embedded symbols, so an installed copy needs no source files.
pub struct TaskbarAssets;

impl AssetSource for TaskbarAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(SYMBOLS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(SYMBOLS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}

pub(crate) fn symbol(path: &'static str) -> Svg {
    svg().path(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_symbol_used_by_the_taskbar_is_embedded() {
        for source in [include_str!("view.rs"), include_str!("system_flyout.rs")] {
            let production = source.split("#[cfg(test)]").next().unwrap_or(source);
            assert!(!production.contains("external_path"));
            for path in production.split("symbol(\"").skip(1) {
                let path = path.split('"').next().unwrap_or_default();
                let bytes = TaskbarAssets.load(path).unwrap();
                assert!(bytes.is_some_and(|bytes| bytes.starts_with(b"<svg")), "{path}");
            }
        }
        assert!(TaskbarAssets.load("taskbar/missing.svg").unwrap().is_none());
        assert_eq!(TaskbarAssets.list("taskbar/").unwrap().len(), SYMBOLS.len());
    }
}
