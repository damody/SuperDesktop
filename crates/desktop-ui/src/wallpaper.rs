use std::{
    collections::{BTreeMap, VecDeque},
    io::{BufRead, Seek},
    path::Path,
    sync::Arc,
};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, imageops::FilterType};

use crate::LogicalRect;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum WallpaperMode {
    Fill,
    Fit,
    Stretch,
    Center,
    Tile,
    Span,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Placement {
    SolidFallback,
    Single(LogicalRect),
    Tiles(Vec<LogicalRect>),
    Span {
        virtual_rect: LogicalRect,
        visible_rect: LogicalRect,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WallpaperError {
    InvalidImageSize,
    InvalidViewport,
    CacheItemTooLarge,
}

pub fn wallpaper_placement(
    mode: WallpaperMode,
    image: ImageSize,
    viewport: LogicalRect,
    virtual_rect: LogicalRect,
) -> Result<Placement, WallpaperError> {
    if image.width == 0 || image.height == 0 {
        return Err(WallpaperError::InvalidImageSize);
    }
    if viewport.width() <= 0.0 || viewport.height() <= 0.0 {
        return Err(WallpaperError::InvalidViewport);
    }
    let iw = image.width as f32;
    let ih = image.height as f32;
    let vw = viewport.width();
    let vh = viewport.height();
    let centered = |width: f32, height: f32| LogicalRect {
        left: viewport.left + (vw - width) / 2.0,
        top: viewport.top + (vh - height) / 2.0,
        right: viewport.left + (vw + width) / 2.0,
        bottom: viewport.top + (vh + height) / 2.0,
    };
    Ok(match mode {
        WallpaperMode::Stretch => Placement::Single(viewport),
        WallpaperMode::Center => Placement::Single(centered(iw, ih)),
        WallpaperMode::Fit => {
            let scale = (vw / iw).min(vh / ih);
            Placement::Single(centered(iw * scale, ih * scale))
        }
        WallpaperMode::Fill => {
            let scale = (vw / iw).max(vh / ih);
            Placement::Single(centered(iw * scale, ih * scale))
        }
        WallpaperMode::Tile => {
            let mut tiles = Vec::new();
            let mut y = viewport.top;
            while y < viewport.bottom {
                let mut x = viewport.left;
                while x < viewport.right {
                    tiles.push(LogicalRect {
                        left: x,
                        top: y,
                        right: x + iw,
                        bottom: y + ih,
                    });
                    x += iw;
                }
                y += ih;
            }
            Placement::Tiles(tiles)
        }
        WallpaperMode::Span => Placement::Span {
            virtual_rect,
            visible_rect: viewport,
        },
    })
}

#[derive(Clone, Debug)]
struct CacheEntry<T> {
    value: T,
    bytes: usize,
}

#[derive(Clone, Debug)]
pub struct BoundedWallpaperCache<T> {
    max_entries: usize,
    max_bytes: usize,
    bytes: usize,
    entries: BTreeMap<String, CacheEntry<T>>,
    order: VecDeque<String>,
}

impl<T> BoundedWallpaperCache<T> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        assert!(max_entries > 0 && max_bytes > 0);
        Self {
            max_entries,
            max_bytes,
            bytes: 0,
            entries: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }
    pub fn insert(&mut self, key: String, value: T, bytes: usize) -> Result<(), WallpaperError> {
        if bytes > self.max_bytes {
            return Err(WallpaperError::CacheItemTooLarge);
        }
        self.invalidate(&key);
        while self.entries.len() >= self.max_entries
            || self.bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.bytes -= entry.bytes;
            }
        }
        self.bytes += bytes;
        self.order.push_back(key.clone());
        self.entries.insert(key, CacheEntry { value, bytes });
        Ok(())
    }
    pub fn get(&self, key: &str) -> Option<&T> {
        self.entries.get(key).map(|entry| &entry.value)
    }
    pub fn invalidate(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.bytes;
            self.order.retain(|existing| existing != key);
        }
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

pub struct PreparedWallpaper {
    pub original_size: ImageSize,
    pub render_size: ImageSize,
    pub image: Arc<gpui::RenderImage>,
}

/// Prepares one static raster for the largest physical viewport that will show it.
pub fn load_wallpaper_for_viewport(
    path: &Path,
    viewport: ImageSize,
) -> image::ImageResult<Option<PreparedWallpaper>> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    prepare_wallpaper(reader, viewport)
}

fn prepare_wallpaper<R: BufRead + Seek>(
    reader: ImageReader<R>,
    viewport: ImageSize,
) -> image::ImageResult<Option<PreparedWallpaper>> {
    // Keep the asset loader for formats it may animate or render as vectors.
    if !matches!(reader.format(), Some(ImageFormat::Jpeg | ImageFormat::Png)) {
        return Ok(None);
    }
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    let original_size = ImageSize { width, height };
    let render_size = wallpaper_cover_raster_size(original_size, viewport);
    if render_size == original_size {
        return Ok(None);
    }
    let mut pixels = DynamicImage::from_decoder(decoder)?
        .resize_exact(render_size.width, render_size.height, FilterType::Triangle)
        .into_rgba8();
    // GPUI's Windows polychrome atlas expects BGRA.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Some(PreparedWallpaper {
        original_size,
        render_size,
        image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(pixels)])),
    }))
}

fn wallpaper_cover_raster_size(original: ImageSize, viewport: ImageSize) -> ImageSize {
    if original.width == 0 || original.height == 0 || viewport.width == 0 || viewport.height == 0 {
        return original;
    }
    let scale = (f64::from(viewport.width) / f64::from(original.width))
        .max(f64::from(viewport.height) / f64::from(original.height))
        .min(1.0);
    ImageSize {
        width: (f64::from(original.width) * scale).ceil() as u32,
        height: (f64::from(original.height) * scale).ceil() as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_raster_fits_the_physical_cover_without_upscaling() {
        let source = ImageSize { width: 3840, height: 2160 };
        assert_eq!(
            wallpaper_cover_raster_size(source, ImageSize { width: 1920, height: 1080 }),
            ImageSize { width: 1920, height: 1080 },
        );
        assert_eq!(
            wallpaper_cover_raster_size(source, ImageSize { width: 1080, height: 1920 }),
            ImageSize { width: 3414, height: 1920 },
        );
        assert_eq!(
            wallpaper_cover_raster_size(source, ImageSize { width: 5120, height: 2880 }),
            source,
        );
    }

    #[test]
    fn raster_loader_resizes_static_images_and_keeps_small_assets_on_the_original_route() {
        use std::io::Cursor;

        let original = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            32, 16, image::Rgba([215, 33, 24, 255]),
        ));
        let mut bytes = Cursor::new(Vec::new());
        original.write_to(&mut bytes, ImageFormat::Png).unwrap();
        let bytes = bytes.into_inner();
        let read = || ImageReader::with_format(Cursor::new(bytes.as_slice()), ImageFormat::Png);
        let scaled = prepare_wallpaper(read(), ImageSize { width: 8, height: 8 })
            .unwrap().unwrap();
        assert_eq!(scaled.original_size, ImageSize { width: 32, height: 16 });
        assert_eq!(scaled.render_size, ImageSize { width: 16, height: 8 });
        assert!(prepare_wallpaper(read(), ImageSize { width: 32, height: 16 }).unwrap().is_none());
    }
    fn rect(w: f32, h: f32) -> LogicalRect {
        LogicalRect::new(0.0, 0.0, w, h).unwrap()
    }
    #[test]
    fn all_six_modes_have_deterministic_geometry() {
        let image = ImageSize {
            width: 100,
            height: 50,
        };
        let view = rect(200.0, 200.0);
        let virtual_rect = rect(400.0, 200.0);
        assert_eq!(
            wallpaper_placement(WallpaperMode::Stretch, image, view, virtual_rect).unwrap(),
            Placement::Single(view)
        );
        assert!(
            matches!(wallpaper_placement(WallpaperMode::Tile,image,view,virtual_rect).unwrap(),Placement::Tiles(ref tiles) if tiles.len()==8)
        );
        assert!(matches!(
            wallpaper_placement(WallpaperMode::Span, image, view, virtual_rect).unwrap(),
            Placement::Span { .. }
        ));
        for mode in [
            WallpaperMode::Fill,
            WallpaperMode::Fit,
            WallpaperMode::Center,
        ] {
            assert!(matches!(
                wallpaper_placement(mode, image, view, virtual_rect).unwrap(),
                Placement::Single(_)
            ));
        }
    }
    #[test]
    fn invalid_source_uses_semantic_fallback_and_cache_is_bounded() {
        assert_eq!(
            wallpaper_placement(
                WallpaperMode::Fill,
                ImageSize {
                    width: 0,
                    height: 1
                },
                rect(10.0, 10.0),
                rect(10.0, 10.0)
            ),
            Err(WallpaperError::InvalidImageSize)
        );
        let mut cache = BoundedWallpaperCache::new(2, 10);
        cache.insert("a".into(), 1, 4).unwrap();
        cache.insert("b".into(), 2, 4).unwrap();
        cache.insert("c".into(), 3, 4).unwrap();
        assert_eq!(cache.len(), 2);
        assert!(cache.bytes() <= 10);
        assert!(cache.get("a").is_none());
    }
}
