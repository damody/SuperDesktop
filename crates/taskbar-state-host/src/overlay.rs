//! Overlay icons that applications place over their taskbar buttons.

use std::{collections::BTreeSet, ffi::c_void, mem::size_of, ptr};

use shell_provider_protocol::{IconData, MAX_OVERLAY_EDGE, MAX_OVERLAY_IMAGES, TaskbarOverlayIcon};
use windows::{
    Win32::{
        Foundation::{HANDLE, LPARAM, RECT},
        Graphics::{
            Gdi::{
                BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject,
                EnumDisplayMonitors, GetDC, GetDIBits, GetObjectW, HBITMAP, HDC, HMONITOR,
                ReleaseDC,
            },
            Imaging::{
                CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
                WICBitmapInterpolationModeFant,
            },
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery},
        },
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::{
                CopyIcon, CopyImage, DestroyIcon, GetIconInfo, HICON, ICONINFO, IMAGE_FLAGS,
                IMAGE_ICON,
            },
        },
    },
    core::BOOL,
};

/// Edge of an overlay on a taskbar button, in device-independent pixels.
const OVERLAY_EDGE_DIP: u32 = 16;
const MAX_DESCRIPTION_UNITS: usize = 512;

/// A private copy, because the application destroys its icon after the call.
pub struct OverlayIcon {
    handle: isize,
    pub description: String,
    sequence: u64,
}

impl OverlayIcon {
    pub fn copy(icon: HICON, description: String, sequence: u64) -> Option<Self> {
        // SAFETY: icon handles are valid in the whole session. The copy belongs
        // to this value.
        let copy = unsafe { CopyIcon(icon) }.ok()?;
        Some(Self {
            handle: copy.0 as isize,
            description,
            sequence,
        })
    }

    pub fn render(&self, edges: &BTreeSet<u32>) -> Option<TaskbarOverlayIcon> {
        let images = edges
            .iter()
            .filter_map(|&edge| render_icon(HICON(self.handle as *mut c_void), edge))
            .collect::<Vec<_>>();
        (!images.is_empty()).then(|| TaskbarOverlayIcon {
            images,
            description: self.description.clone(),
            sequence: self.sequence,
        })
    }
}

impl Drop for OverlayIcon {
    fn drop(&mut self) {
        // SAFETY: this value owns the copied icon.
        let _ = unsafe { DestroyIcon(HICON(self.handle as *mut c_void)) };
    }
}

unsafe extern "system" fn collect_edge(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    edges: LPARAM,
) -> BOOL {
    let (mut dpi, mut dpi_y) = (0, 0);
    // SAFETY: `edges` is the set borrowed by `monitor_edges` for this enumeration.
    unsafe {
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y).is_ok() {
            (*(edges.0 as *mut BTreeSet<u32>)).insert(overlay_edge(dpi));
        }
    }
    BOOL(1)
}

fn overlay_edge(dpi: u32) -> u32 {
    ((OVERLAY_EDGE_DIP * dpi + 48) / 96).clamp(OVERLAY_EDGE_DIP, MAX_OVERLAY_EDGE)
}

/// Pixel edges that the connected displays need.
pub fn monitor_edges() -> BTreeSet<u32> {
    let mut edges = BTreeSet::new();
    // SAFETY: the callback only uses the set during this call.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_edge),
            LPARAM(&raw mut edges as isize),
        )
    };
    if edges.is_empty() {
        edges.insert(OVERLAY_EDGE_DIP);
    }
    while edges.len() > MAX_OVERLAY_IMAGES {
        edges.pop_first();
    }
    edges
}

struct IconBitmaps(ICONINFO);

impl IconBitmaps {
    fn of(icon: HICON) -> Option<Self> {
        let mut info = ICONINFO::default();
        // SAFETY: writable output; both bitmaps belong to the returned value.
        unsafe { GetIconInfo(icon, &mut info) }.ok()?;
        Some(Self(info))
    }
}

impl Drop for IconBitmaps {
    fn drop(&mut self) {
        for bitmap in [self.0.hbmColor, self.0.hbmMask] {
            if !bitmap.is_invalid() {
                // SAFETY: GetIconInfo gave this value ownership of the bitmaps.
                let _ = unsafe { DeleteObject(bitmap.into()) };
            }
        }
    }
}

fn bitmap_bits(bitmap: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..BITMAPINFOHEADER::default()
        },
        ..BITMAPINFO::default()
    };
    let mut bits = vec![0_u8; width as usize * height as usize * 4];
    // SAFETY: the buffer holds exactly the requested 32-bit rows.
    let rows = unsafe {
        let dc = GetDC(None);
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            Some(bits.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        rows
    };
    (rows == height).then_some(bits)
}

/// Straight-alpha BGRA pixels in the icon's own size.
fn icon_bits(icon: HICON) -> Option<(i32, i32, Vec<u8>)> {
    let bitmaps = IconBitmaps::of(icon)?;
    let color = bitmaps.0.hbmColor;
    if color.is_invalid() {
        return None;
    }
    let mut size = BITMAP::default();
    // SAFETY: the output matches the requested structure.
    if unsafe {
        GetObjectW(
            color.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut size).cast()),
        )
    } == 0
        || !(1..=512).contains(&size.bmWidth)
        || !(1..=512).contains(&size.bmHeight)
    {
        return None;
    }
    let (width, height) = (size.bmWidth, size.bmHeight);
    let mut bits = bitmap_bits(color, width, height)?;
    if bits.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        // Old icons keep their transparency in the mask: black means visible.
        let mask = bitmap_bits(bitmaps.0.hbmMask, width, height)?;
        for (pixel, mask) in bits.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
            pixel[3] = if mask[0] == 0 { 255 } else { 0 };
        }
    }
    Some((width, height, bits))
}

/// Keeps COM available on the calling thread.
struct Apartment(bool);

impl Apartment {
    fn enter() -> Self {
        // SAFETY: balanced on the same thread when the value is dropped.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful initialization above.
            unsafe { CoUninitialize() };
        }
    }
}

fn scale_down(width: i32, height: i32, bits: &[u8], edge: u32) -> Option<Vec<u8>> {
    let _apartment = Apartment::enter();
    let mut scaled = vec![0_u8; edge as usize * edge as usize * 4];
    // SAFETY: WIC copies the source; both buffers match the given strides.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let source = factory
            .CreateBitmapFromMemory(
                width as u32,
                height as u32,
                &GUID_WICPixelFormat32bppBGRA,
                width as u32 * 4,
                bits,
            )
            .ok()?;
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&source, edge, edge, WICBitmapInterpolationModeFant)
            .ok()?;
        scaler.CopyPixels(ptr::null(), edge * 4, &mut scaled).ok()?;
    }
    Some(scaled)
}

/// Windows enlarges a small overlay with `CopyImage` and reduces a large one
/// with the WIC Fant filter. The same calls give the same pixels.
fn render_icon(icon: HICON, edge: u32) -> Option<IconData> {
    let (width, height, bits) = icon_bits(icon)?;
    let target = edge as i32;
    let mut pixels = if (width, height) == (target, target) {
        bits
    } else if width > target || height > target {
        scale_down(width, height, &bits, edge)?
    } else {
        // SAFETY: the enlarged copy is destroyed after its pixels are read.
        unsafe {
            let copy = CopyImage(HANDLE(icon.0), IMAGE_ICON, target, target, IMAGE_FLAGS(0)).ok()?;
            let copy = HICON(copy.0);
            let enlarged = icon_bits(copy);
            let _ = DestroyIcon(copy);
            enlarged
                .filter(|(width, height, _)| (*width, *height) == (target, target))?
                .2
        }
    };
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(IconData {
        width: edge,
        height: edge,
        rgba: pixels,
    })
}

#[link(name = "shlwapi")]
unsafe extern "system" {
    fn SHLockShared(data: *mut c_void, process_id: u32) -> *mut c_void;
    fn SHUnlockShared(data: *mut c_void) -> i32;
}

/// Copies the description that the application shares with the taskbar.
pub fn shared_description(handle: isize, process_id: u32) -> String {
    if handle == 0 || process_id == 0 {
        return String::new();
    }
    // SAFETY: the sender waits during this call, and the read stays inside the
    // mapped view that VirtualQuery reports.
    unsafe {
        let data = SHLockShared(handle as *mut c_void, process_id);
        if data.is_null() {
            return String::new();
        }
        let mut region = MEMORY_BASIC_INFORMATION::default();
        let queried = VirtualQuery(
            Some(data),
            &mut region,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        );
        let available = if queried == 0 {
            0
        } else {
            (region.BaseAddress as usize + region.RegionSize).saturating_sub(data as usize) / 2
        };
        let units = (0..available.min(MAX_DESCRIPTION_UNITS))
            .map(|index| data.cast::<u16>().add(index).read_unaligned())
            .take_while(|unit| *unit != 0)
            .collect::<Vec<_>>();
        SHUnlockShared(data);
        String::from_utf16_lossy(&units)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateIcon, IDI_ERROR, LoadIconW};

    #[test]
    fn overlay_edges_follow_the_display_scale() {
        assert_eq!(
            [96, 120, 144, 168, 192, 288].map(overlay_edge),
            [16, 20, 24, 28, 32, 48]
        );
        assert!(!monitor_edges().is_empty());
    }

    #[test]
    fn overlay_is_rendered_for_every_requested_edge() {
        // SAFETY: shared system icon.
        let icon = unsafe { LoadIconW(None, IDI_ERROR) }.unwrap();
        let overlay = OverlayIcon::copy(icon, "error".into(), 3).unwrap();
        let rendered = overlay.render(&BTreeSet::from([16, 20, 64])).unwrap();
        assert_eq!(
            rendered.images.iter().map(|image| image.width).collect::<Vec<_>>(),
            [16, 20, 64]
        );
        for image in &rendered.images {
            let middle = ((image.width / 2) * image.width + image.width / 2) as usize * 4;
            assert_eq!(image.rgba[3], 0, "the corner stays transparent");
            // CopyImage can lose one step of alpha when it enlarges an icon.
            assert!(image.rgba[middle + 3] >= 250, "{}: {}", image.width, image.rgba[middle + 3]);
        }
        assert_eq!((rendered.description.as_str(), rendered.sequence), ("error", 3));
    }

    #[test]
    fn old_icon_takes_its_transparency_from_the_mask() {
        let mut mask = [0_u8; 32];
        mask[..2].fill(0xff);
        let color = [0x40_u8; 16 * 16 * 4]
            .chunks_exact(4)
            .flat_map(|_| [10, 20, 30, 0])
            .collect::<Vec<u8>>();
        // SAFETY: both buffers cover a 16x16 icon.
        let icon =
            unsafe { CreateIcon(None, 16, 16, 1, 32, mask.as_ptr(), color.as_ptr()) }.unwrap();
        let image = render_icon(icon, 16).unwrap();
        // SAFETY: this test owns the icon.
        unsafe { DestroyIcon(icon) }.unwrap();
        assert_eq!(image.rgba[3], 0);
        assert_eq!(&image.rgba[16 * 4..16 * 4 + 4], &[30, 20, 10, 255]);
    }
}
