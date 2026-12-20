//! freedesktop icon-theme lookup and rasterization to owned RGBA pixels.
//!
//! Follows the Icon Theme Specification closely enough for application,
//! place and MIME icons: the current theme (GNOME `icon-theme` setting), its
//! `Inherits` chain, then `hicolor`, then `/usr/share/pixmaps`. PNG and SVG
//! files are supported; XPM is ignored.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use shell_provider_protocol::IconData;

use crate::util;

const MAX_EDGE: u32 = 256;

/// Base directories that contain icon themes.
fn base_directories() -> &'static [PathBuf] {
    static BASES: OnceLock<Vec<PathBuf>> = OnceLock::new();
    BASES.get_or_init(|| {
        let mut bases = Vec::new();
        if let Some(home) = util::home_dir() {
            bases.push(home.join(".icons"));
        }
        if let Some(data) = util::data_home() {
            bases.push(data.join("icons"));
        }
        bases.extend(util::data_dirs().into_iter().map(|directory| directory.join("icons")));
        bases.retain(|base| base.is_dir());
        bases
    })
}

fn current_theme() -> &'static str {
    static THEME: OnceLock<String> = OnceLock::new();
    THEME.get_or_init(|| {
        std::env::var("SUPERDESKTOP_ICON_THEME")
            .ok()
            .or_else(|| {
                util::output_with_timeout(
                    "gsettings",
                    ["get", "org.gnome.desktop.interface", "icon-theme"],
                    Duration::from_millis(500),
                )
            })
            .map(|value| value.trim().trim_matches('\'').to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "Adwaita".to_owned())
    })
}

/// Theme search order: current theme, its parents, then hicolor.
fn theme_chain() -> &'static [String] {
    static CHAIN: OnceLock<Vec<String>> = OnceLock::new();
    CHAIN.get_or_init(|| {
        let mut chain = Vec::new();
        let mut pending = vec![current_theme().to_owned()];
        let mut seen = HashSet::new();
        while let Some(theme) = pending.pop() {
            if !seen.insert(theme.clone()) {
                continue;
            }
            let parents = base_directories()
                .iter()
                .map(|base| base.join(&theme).join("index.theme"))
                .find_map(|index| std::fs::read_to_string(index).ok())
                .map(|index| inherits(&index))
                .unwrap_or_default();
            chain.push(theme);
            pending.extend(parents.into_iter().rev());
        }
        for fallback in ["Adwaita", "hicolor"] {
            if !chain.iter().any(|theme| theme == fallback) {
                chain.push(fallback.to_owned());
            }
        }
        chain
    })
}

fn inherits(index: &str) -> Vec<String> {
    index
        .lines()
        .find_map(|line| line.trim().strip_prefix("Inherits="))
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Finds the best file for `name` near `size` pixels. `name` may also be an
/// absolute path, as `.desktop` files allow.
pub(crate) fn lookup(name: &str, size: u32) -> Option<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_owned());
    }
    let name = name
        .strip_suffix(".png")
        .or_else(|| name.strip_suffix(".svg"))
        .unwrap_or(name);
    for theme in theme_chain() {
        for base in base_directories() {
            let root = base.join(theme);
            if root.is_dir()
                && let Some(found) = lookup_in_theme(&root, name, size)
            {
                return Some(found);
            }
        }
    }
    ["/usr/share/pixmaps", "/usr/local/share/pixmaps"]
        .iter()
        .flat_map(|directory| {
            ["png", "svg"].map(|extension| Path::new(directory).join(format!("{name}.{extension}")))
        })
        .find(|candidate| candidate.is_file())
}

/// Scans the theme's size directories without parsing every index entry:
/// prefers the exact size, then the smallest larger size, then scalable,
/// then the largest smaller size.
fn lookup_in_theme(root: &Path, name: &str, size: u32) -> Option<PathBuf> {
    let mut best: Option<(u32, PathBuf)> = None;
    let Ok(size_directories) = std::fs::read_dir(root) else {
        return None;
    };
    for size_directory in size_directories.flatten() {
        let label = size_directory.file_name().to_string_lossy().into_owned();
        let Some(rank) = size_rank(&label, size) else {
            continue;
        };
        if best.as_ref().is_some_and(|(best_rank, _)| *best_rank <= rank) {
            continue;
        }
        let Ok(contexts) = std::fs::read_dir(size_directory.path()) else {
            continue;
        };
        for context in contexts.flatten() {
            let found = ["png", "svg"]
                .into_iter()
                .map(|extension| context.path().join(format!("{name}.{extension}")))
                .find(|candidate| candidate.is_file());
            if let Some(found) = found {
                best = Some((rank, found));
                break;
            }
        }
    }
    best.map(|(_, path)| path)
}

/// Lower is better. Handles `48x48`, `48x48@2`, `scalable` and `symbolic`.
fn size_rank(label: &str, wanted: u32) -> Option<u32> {
    if label == "scalable" {
        return Some(10_000);
    }
    if label == "symbolic" {
        return Some(30_000);
    }
    let (dimensions, scale) = label.split_once('@').unwrap_or((label, "1"));
    let (width, height) = dimensions.split_once('x')?;
    let width: u32 = width.parse().ok()?;
    if height.parse::<u32>().ok()? != width {
        return None;
    }
    let scale: u32 = scale.parse().unwrap_or(1).max(1);
    let effective = width * scale;
    Some(if effective == wanted {
        0
    } else if effective > wanted {
        effective - wanted
    } else {
        20_000 + (wanted - effective)
    })
}

/// Loads a PNG or SVG icon file scaled to fit `edge`×`edge`.
pub(crate) fn load(path: &Path, edge: u32) -> Option<IconData> {
    let edge = edge.clamp(1, MAX_EDGE);
    let bytes = std::fs::read(path).ok()?;
    let is_svg = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("svg") || extension.eq_ignore_ascii_case("svgz"));
    if is_svg { rasterize_svg(&bytes, edge) } else { decode_raster(&bytes, edge) }
}

/// Looks up and loads `name`, trying each fallback name in order.
pub(crate) fn load_named(names: &[&str], edge: u32) -> Option<IconData> {
    names
        .iter()
        .filter_map(|name| lookup(name, edge))
        .find_map(|path| load(&path, edge))
}

fn decode_raster(bytes: &[u8], edge: u32) -> Option<IconData> {
    let image = image::load_from_memory(bytes).ok()?.into_rgba8();
    let image = if image.width() > edge || image.height() > edge {
        image::imageops::resize(&image, edge, edge, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    Some(IconData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    })
}

fn rasterize_svg(bytes: &[u8], edge: u32) -> Option<IconData> {
    let tree = resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = edge as f32 / size.width().max(size.height()).max(1.0);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(edge, edge)?;
    let offset_x = (edge as f32 - size.width() * scale) / 2.0;
    let offset_y = (edge as f32 - size.height() * scale) / 2.0;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, offset_x, offset_y),
        &mut pixmap.as_mut(),
    );
    let mut rgba = pixmap.take();
    // tiny-skia stores premultiplied alpha.
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = pixel[3] as u32;
        if alpha > 0 && alpha < 255 {
            for channel in &mut pixel[..3] {
                *channel = ((*channel as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Some(IconData {
        width: edge,
        height: edge,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_rank_prefers_exact_then_larger_then_scalable() {
        assert_eq!(size_rank("48x48", 48), Some(0));
        assert!(size_rank("64x64", 48).unwrap() < size_rank("scalable", 48).unwrap());
        assert!(size_rank("scalable", 48).unwrap() < size_rank("32x32", 48).unwrap());
        assert_eq!(size_rank("24x24@2", 48), Some(0));
        assert_eq!(size_rank("apps", 48), None);
    }

    #[test]
    fn inherits_lists_parents_in_order() {
        assert_eq!(
            inherits("[Icon Theme]\nName=Yaru\nInherits=Humanity,hicolor\n"),
            vec!["Humanity".to_owned(), "hicolor".to_owned()]
        );
    }

    #[test]
    fn svg_rasterizes_to_requested_edge() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#ff0000"/></svg>"##;
        let icon = rasterize_svg(svg, 32).unwrap();
        assert_eq!((icon.width, icon.height), (32, 32));
        assert_eq!(&icon.rgba[..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn png_decodes_and_shrinks() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 255, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let icon = decode_raster(&png, 32).unwrap();
        assert_eq!((icon.width, icon.height), (32, 32));
    }

    #[test]
    fn installed_theme_has_a_folder_icon() {
        // Every Ubuntu desktop ships Adwaita or hicolor folder icons.
        if base_directories().is_empty() {
            return;
        }
        assert!(load_named(&["folder", "inode-directory"], 48).is_some());
    }
}
