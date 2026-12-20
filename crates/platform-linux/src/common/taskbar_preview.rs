//! Linux counterpart of `platform-win::common::taskbar_preview`.
//!
//! There is no compositor thumbnail API comparable to DWM: live previews
//! report `CompositionDisabled`, so the taskbar shows icon and title cards.

pub const PREVIEW_DEADLINE_MS: u64 = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewUnavailable {
    InvalidWindow,
    RetiredWindow,
    CompositionDisabled,
    DeadlineExpired,
    ProbeFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewAdmission {
    Available { hwnd_value: isize },
    Unavailable(PreviewUnavailable),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThumbnailRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub fn aspect_fit_thumbnail_rect(
    source_width: i32,
    source_height: i32,
    container: ThumbnailRect,
) -> Option<ThumbnailRect> {
    let container_width = container.right.checked_sub(container.left)?;
    let container_height = container.bottom.checked_sub(container.top)?;
    if source_width <= 0 || source_height <= 0 || container_width <= 0 || container_height <= 0 {
        return None;
    }
    let scale = (f64::from(container_width) / f64::from(source_width))
        .min(f64::from(container_height) / f64::from(source_height));
    let width = (f64::from(source_width) * scale)
        .round()
        .clamp(1.0, f64::from(container_width)) as i32;
    let height = (f64::from(source_height) * scale)
        .round()
        .clamp(1.0, f64::from(container_height)) as i32;
    let left = container.left + (container_width - width) / 2;
    let top = container.top + (container_height - height) / 2;
    Some(ThumbnailRect {
        left,
        top,
        right: left + width,
        bottom: top + height,
    })
}

#[derive(Debug)]
pub struct LiveThumbnail {
    _source: isize,
}

impl LiveThumbnail {
    pub fn register(destination: isize, source: isize) -> Result<Self, PreviewUnavailable> {
        let _ = (destination, source);
        Err(PreviewUnavailable::CompositionDisabled)
    }

    pub fn update_destination(&self, container: ThumbnailRect) -> Result<(), PreviewUnavailable> {
        let _ = container;
        Err(PreviewUnavailable::CompositionDisabled)
    }
}

pub fn source_client_size(source: isize) -> Result<(i32, i32), PreviewUnavailable> {
    let window = crate::x11::window_id(source).map_err(|_| PreviewUnavailable::InvalidWindow)?;
    let rect = crate::x11::connection()
        .map_err(|_| PreviewUnavailable::ProbeFailed)?
        .geometry(window)
        .map_err(|_| PreviewUnavailable::RetiredWindow)?;
    Ok((rect.width, rect.height))
}

pub fn admit_live_preview(
    hwnd_value: isize,
    retired: bool,
    requested_at_ms: u64,
    now_ms: u64,
) -> PreviewAdmission {
    if hwnd_value == 0 {
        return PreviewAdmission::Unavailable(PreviewUnavailable::InvalidWindow);
    }
    if retired {
        return PreviewAdmission::Unavailable(PreviewUnavailable::RetiredWindow);
    }
    if now_ms.saturating_sub(requested_at_ms) > PREVIEW_DEADLINE_MS {
        return PreviewAdmission::Unavailable(PreviewUnavailable::DeadlineExpired);
    }
    PreviewAdmission::Unavailable(PreviewUnavailable::CompositionDisabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_degrade_to_composition_disabled() {
        assert_eq!(admit_live_preview(0, false, 0, 0), PreviewAdmission::Unavailable(PreviewUnavailable::InvalidWindow));
        assert_eq!(admit_live_preview(5, false, 0, 10), PreviewAdmission::Unavailable(PreviewUnavailable::CompositionDisabled));
        assert_eq!(admit_live_preview(5, false, 0, 1_000), PreviewAdmission::Unavailable(PreviewUnavailable::DeadlineExpired));
    }

    #[test]
    fn aspect_fit_centers_inside_container() {
        let fitted = aspect_fit_thumbnail_rect(200, 100, ThumbnailRect { left: 0, top: 0, right: 100, bottom: 100 }).unwrap();
        assert_eq!(fitted, ThumbnailRect { left: 0, top: 25, right: 100, bottom: 75 });
    }
}
