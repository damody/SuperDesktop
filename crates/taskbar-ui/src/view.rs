use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext, Context, CursorStyle, FocusHandle, InteractiveElement, IntoElement,
    MouseButton, ObjectFit, ParentElement, Render, RenderImage, ResizeEdge,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, div, img,
    prelude::FluentBuilder as _, px, rgb,
};

use explorer_i18n::{Catalog, FluentArgs};

use crate::assets::symbol;
use crate::{
    AccessibleTask, NotificationAccessibleNode, NotificationAreaModel, NotificationPlacement,
    StatusRegion, SystemControlContextKind, SystemFlyoutKind, SystemStatusAction, TaskBadge, TaskOverlay,
    TaskVisualState, TaskbarLayout, WindowsGuiMetrics,
    taskbar_settings::{live_desktop_catalog, resolve_desktop_locale},
};
use settings_store::{
    EmptyAreaAction, TaskMiddleClick, TaskRightClick, TaskbarAlignment, TaskbarSearchMode,
    TaskbarTweaks, TaskbarWheel,
};
use shell_provider_protocol::{
    IconData, IconKey, NotificationEventKind, StatusAvailability, SystemStatusSnapshot,
};

thread_local! {
    static ICON_RENDER_CACHE: RefCell<IconRenderCache> = const { RefCell::new(IconRenderCache::new()) };
}

const ICON_RENDER_CACHE_LIMIT: usize = 2_048;
const ICON_RENDER_CACHE_BYTES: usize = 16 * 1024 * 1024;
const SHOW_DESKTOP_CORNER_WIDTH: f32 = 8.0;
const CLOCK_CONTROL_WIDTH: f32 = 112.0;
const INPUT_CONTROL_WIDTH: f32 = 28.0;
/// Network, volume, input language, clock and the show-desktop corner.
const SYSTEM_STATUS_WIDTH: f32 = WindowsGuiMetrics::TRAY_TARGET_WIDTH * 2.0
    + INPUT_CONTROL_WIDTH
    + CLOCK_CONTROL_WIDTH
    + SHOW_DESKTOP_CORNER_WIDTH;

struct IconRenderCache {
    entries: VecDeque<(u64, IconData, Arc<RenderImage>)>,
    raster_bytes: usize,
}

impl IconRenderCache {
    const fn new() -> Self {
        Self { entries: VecDeque::new(), raster_bytes: 0 }
    }

    fn insert(&mut self, key: u64, icon: &IconData, image: &Arc<RenderImage>) {
        // Account for the source pixels and an uncompressed rendered copy.
        let bytes = icon.rgba.len() * 2;
        if bytes > ICON_RENDER_CACHE_BYTES {
            return;
        }
        while self.entries.len() >= ICON_RENDER_CACHE_LIMIT
            || self.raster_bytes > ICON_RENDER_CACHE_BYTES - bytes
        {
            let Some((_, evicted, _)) = self.entries.pop_front() else { break };
            self.raster_bytes -= evicted.rgba.len() * 2;
        }
        self.raster_bytes += bytes;
        self.entries.push_back((key, icon.clone(), Arc::clone(image)));
    }
}

fn icon_hash(icon: &IconData) -> u64 {
    let mut hasher = DefaultHasher::new();
    icon.width.hash(&mut hasher);
    icon.height.hash(&mut hasher);
    icon.rgba.hash(&mut hasher);
    hasher.finish()
}

fn bc7_render_image(icon: &IconData) -> Option<Arc<RenderImage>> {
    let raster = platform_win::common::icon::encode_bc7(icon)?;
    RenderImage::new_bc7_srgb(gpui::CompressedRaster {
        kind: gpui::CompressedRasterKind::Icon,
        width: raster.width,
        height: raster.height,
        padded_width: raster.padded_width,
        padded_height: raster.padded_height,
        row_pitch: raster.row_pitch,
        blocks: Arc::from(raster.blocks),
    })
    .map(Arc::new)
}

fn uncached_icon_render_image(icon: &IconData) -> Option<Arc<RenderImage>> {
    if !platform_win::common::icon::valid_icon_data(icon) {
        return None;
    }
    if (icon.width > 64 || icon.height > 64)
        && gpui::compressed_gpu_cache_stats().0.supported == Some(true)
        && let Some(image) = bc7_render_image(icon)
    {
        return Some(image);
    }
    // GPUI's RenderImage upload contract is BGRA on Windows even though the
    // backing image crate type is named RgbaImage.
    let mut bgra = icon.rgba.clone();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(icon.width, icon.height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Applications leave different transparent margins around their icons. Drawing
/// only the visible square makes every taskbar icon the same size.
fn visible_square(icon: &IconData) -> Option<IconData> {
    const VISIBLE_ALPHA: u8 = 24;
    let (width, height) = (icon.width as usize, icon.height as usize);
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for (index, pixel) in icon.rgba.chunks_exact(4).enumerate() {
        if pixel[3] >= VISIBLE_ALPHA {
            let (x, y) = (index % width, index / width);
            left = left.min(x);
            right = right.max(x + 1);
            top = top.min(y);
            bottom = bottom.max(y + 1);
        }
    }
    let longest = right.checked_sub(left)?.max(bottom.checked_sub(top)?);
    // A tiny symbol would only become blurred when it is enlarged further.
    let edge = longest.max(width.max(height) / 2);
    if longest == 0 || (edge == width && edge == height) {
        return None;
    }
    let (visible_width, visible_height) = (right - left, bottom - top);
    let (offset_x, offset_y) = ((edge - visible_width) / 2, (edge - visible_height) / 2);
    let mut rgba = vec![0_u8; edge * edge * 4];
    for row in 0..visible_height {
        let source = ((top + row) * width + left) * 4;
        let target = ((offset_y + row) * edge + offset_x) * 4;
        rgba[target..target + visible_width * 4]
            .copy_from_slice(&icon.rgba[source..source + visible_width * 4]);
    }
    Some(IconData {
        width: edge as u32,
        height: edge as u32,
        rgba,
    })
}

/// Renders an icon at the uniform visible size of the taskbar.
pub(crate) fn taskbar_icon_image(icon: &IconData) -> Option<Arc<RenderImage>> {
    cached_icon_image(icon, true)
}

pub(crate) fn icon_render_image(icon: &IconData) -> Option<Arc<RenderImage>> {
    cached_icon_image(icon, false)
}

fn cached_icon_image(icon: &IconData, uniform: bool) -> Option<Arc<RenderImage>> {
    if !platform_win::common::icon::valid_icon_data(icon) {
        return None;
    }
    // Both variants of the same source share one cache.
    let key = icon_hash(icon) ^ if uniform { u64::MAX } else { 0 };
    ICON_RENDER_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((_, _, image)) = cache
            .entries
            .iter()
            .find(|(candidate_key, candidate, _)| *candidate_key == key && candidate == icon)
        {
            return Some(Arc::clone(image));
        }
        let visible = uniform.then(|| visible_square(icon)).flatten();
        let image = uncached_icon_render_image(visible.as_ref().unwrap_or(icon))?;
        cache.insert(key, icon, &image);
        Some(image)
    })
}

/// Edge of a badge and its distance from the upper left corner of the icon,
/// measured on the Windows taskbar.
const BADGE_EDGE: f32 = 16.0;
const BADGE_OFFSET: f32 = 10.0;
/// Horizontal and vertical distance of the icon from the button corner.
const TASK_ICON_INSET: f32 = 8.0;
const BADGE_SYMBOL_FONT: &str = "Segoe Fluent Icons";

/// The image that needs no scaling at this display scale, or the next larger one.
fn badge_image(images: &[IconData], scale: f32) -> Option<&IconData> {
    let edge = (BADGE_EDGE * scale).round() as u32;
    images
        .iter()
        .filter(|image| image.width >= edge)
        .min_by_key(|image| image.width)
        .or_else(|| images.iter().max_by_key(|image| image.width))
}

/// Windows rounds the badge position down to a whole pixel.
fn badge_position(scale: f32) -> f32 {
    TASK_ICON_INSET + (BADGE_OFFSET * scale).floor() / scale
}

/// Text or symbol color that stays readable on the badge fill.
fn badge_text_color(fill: u32) -> u32 {
    let channel = |shift: u32| f32::from((fill >> shift & 0xff) as u8);
    let brightness = 0.299 * channel(16) + 0.587 * channel(8) + 0.114 * channel(0);
    if brightness > 140.0 { 0x000000 } else { 0xffffff }
}

fn task_badge(
    badge: &TaskBadge,
    fill: Option<u32>,
    scale: f32,
    task_width: f32,
    tokens: TaskbarChromeTokens,
) -> gpui::Div {
    let position = badge_position(scale);
    let (text, symbol) = match badge {
        TaskBadge::Icon { images, .. } => {
            let image = badge_image(images, scale).and_then(icon_render_image);
            return div()
                .absolute()
                .left(px(position))
                .top(px(position))
                .size(px(BADGE_EDGE))
                .when_some(image, |element, image| {
                    element.child(img(image).size(px(BADGE_EDGE)).flex_none())
                });
        }
        TaskBadge::Count(count) => (TaskBadge::count_text(*count), false),
        TaskBadge::Symbol(symbol) => (TaskBadge::symbol_glyph(*symbol).to_owned(), true),
    };
    let fill = fill.unwrap_or(tokens.focus);
    // A wide count grows to the left, so the right edge stays in place.
    div()
        .absolute()
        .right(px(task_width - position - BADGE_EDGE))
        .top(px(position))
        .h(px(BADGE_EDGE))
        .min_w(px(BADGE_EDGE))
        .px(px(if text.chars().count() > 1 { 3.0 } else { 0.0 }))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(fill))
        .text_color(rgb(badge_text_color(fill)))
        .text_size(px(if symbol { 9.0 } else { 10.0 }))
        .line_height(px(BADGE_EDGE))
        .when(symbol, |element| element.font_family(BADGE_SYMBOL_FONT))
        .child(text)
}

fn task_display_label(
    name: &str,
    group_size: usize,
    show_labels: bool,
    has_real_icon: bool,
    catalog: Catalog,
) -> String {
    if !show_labels && has_real_icon {
        return String::new();
    }
    let name = if name.trim().is_empty() {
        catalog.t("desktop-untitled")
    } else {
        name.to_owned()
    };
    if group_size > 1 {
        format!("{name} ({group_size})")
    } else {
        name
    }
}

fn adaptive_labeled_task_width(
    window_width: f32,
    left_reserved: f32,
    right_reserved: f32,
    task_count: usize,
    rows: u8,
) -> f32 {
    if task_count == 0 {
        return 160.0;
    }
    let columns = task_count.div_ceil(usize::from(rows.clamp(1, 3))).max(1) as f32;
    ((window_width - left_reserved - right_reserved).max(0.0) / columns)
        .clamp(WindowsGuiMetrics::PRIMARY_TARGET_WIDTH, 160.0)
}

fn toggled_system_flyout(
    current: Option<SystemFlyoutKind>,
    requested: SystemFlyoutKind,
) -> Option<SystemFlyoutKind> {
    (current != Some(requested)).then_some(requested)
}

fn clock_accessible_label(status: &StatusRegion, rows: u8) -> String {
    if rows >= 3 {
        format!("{} {} {}", status.time, status.weekday, status.date)
    } else {
        format!("{} {}", status.time, status.date)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TaskbarChromeTokens {
    panel: u32,
    border: u32,
    text: u32,
    secondary_text: u32,
    hover: u32,
    pressed: u32,
    focus: u32,
    active: u32,
    attention: u32,
}

/// Keeps a control's text label for accessibility without drawing it.
#[cfg(windows)]
fn hide_label_text<E: Styled>(element: E) -> E {
    element.text_size(px(0.))
}

/// gpui's Linux text system rasterizes a zero-size font as a solid block, so
/// the hidden label uses a transparent one-pixel font there.
#[cfg(not(windows))]
fn hide_label_text<E: Styled>(element: E) -> E {
    element.text_size(px(1.)).text_color(gpui::transparent_black())
}

impl TaskbarChromeTokens {
    fn new(theme: Option<&str>) -> Self {
        match theme {
            Some("high-contrast") => Self {
                panel: 0x000000,
                border: 0xffffff,
                text: 0xffffff,
                secondary_text: 0xffffff,
                hover: 0x1f1f1f,
                pressed: 0x333333,
                focus: 0xffff00,
                active: 0x000000,
                attention: 0x000000,
            },
            Some("dark") => Self {
                panel: 0x202020,
                border: 0x454545,
                text: 0xffffff,
                secondary_text: 0xcacaca,
                hover: 0x323232,
                pressed: 0x3e3e3e,
                focus: 0x60cdff,
                active: 0x292929,
                attention: 0x5c4700,
            },
            _ => Self {
                panel: 0xf3f3f3,
                border: 0xd8d8d8,
                text: 0x202020,
                secondary_text: 0x616161,
                hover: 0xe5e5e5,
                pressed: 0xd7d7d7,
                focus: 0x0067c0,
                active: 0xe9e9e9,
                attention: 0xffd28a,
            },
        }
    }
}

fn taskbar_catalog(locale: Option<&str>) -> Catalog {
    Catalog::new(resolve_desktop_locale(locale, None, locale))
}

fn taskbar_search_label(catalog: Catalog) -> String {
    catalog.t("desktop-setting-search")
}

/// Windows draws a single ideograph as large as an icon and an abbreviation as text.
fn input_language_text_size(language: &crate::ProviderState<String>) -> f32 {
    match language {
        crate::ProviderState::Available(value)
            if compact_input_language(value).chars().count() == 1 =>
        {
            WindowsGuiMetrics::TRAY_ICON_EDGE
        }
        _ => 11.0,
    }
}

fn compact_input_language(locale: &str) -> String {
    let normalized = locale.trim().replace('_', "-").to_ascii_lowercase();
    if normalized.starts_with("zh-") || normalized == "zh" {
        return "中".into();
    }
    if normalized.starts_with("en-") || normalized == "en" {
        return "ENG".into();
    }
    normalized
        .split('-')
        .next()
        .filter(|value| !value.is_empty())
        .unwrap_or("?")
        .chars()
        .take(3)
        .flat_map(char::to_uppercase)
        .collect()
}

pub struct TaskbarView {
    pub accessible_root_name: String,
    pub layout: TaskbarLayout,
    pub tasks: Vec<AccessibleTask>,
    pub status: StatusRegion,
    pub system_snapshot: Option<SystemStatusSnapshot>,
    pub system_flyout: Option<SystemFlyoutKind>,
    pub notification_area: NotificationAreaModel,
    pub overlays: BTreeMap<String, TaskOverlay>,
    pub reduce_motion: bool,
    pub show_labels: bool,
    pub search_mode: TaskbarSearchMode,
    pub show_task_view: bool,
    pub alignment: TaskbarAlignment,
    pub locked: bool,
    pub tweaks: TaskbarTweaks,
    pub callbacks: Option<TaskbarCallbacks>,
    pub keyboard_focus: Option<FocusHandle>,
    pub resize_subscription: Option<Subscription>,
    pub last_wheel: Rc<Cell<Option<Instant>>>,
}

/// Admits one step per turn of the wheel, however many events the turn is split into.
fn wheel_step(last: &Cell<Option<Instant>>) -> bool {
    let now = Instant::now();
    if last.get().is_some_and(|last| now.duration_since(last) < WHEEL_STEP) {
        return false;
    }
    last.set(Some(now));
    true
}

pub type TaskCallback = Rc<dyn Fn(&str, &mut App)>;
pub type TaskFileDropCallback = Rc<dyn Fn(&str, &[std::path::PathBuf], &mut App)>;
pub type TaskPrimaryCallback = Rc<dyn Fn(&str, bool, bool, &mut App)>;
pub type TaskHoverCallback = Rc<dyn Fn(&str, bool, &mut App)>;
pub type NotificationCallback = Rc<dyn Fn(&IconKey, NotificationEventKind)>;
pub type NotificationOverflowCallback = Rc<dyn Fn(Vec<NotificationAccessibleNode>, &mut App)>;
pub type SystemStatusCallback = Rc<dyn Fn(SystemStatusAction, &mut App)>;
pub type SystemFlyoutCallback = Rc<dyn Fn(SystemFlyoutKind, &mut App)>;
pub type SystemControlContextCallback =
    Rc<dyn Fn(SystemControlContextKind, gpui::Point<gpui::Pixels>, &mut App)>;
pub type TaskbarBackgroundContextCallback = Rc<dyn Fn(gpui::Point<gpui::Pixels>, &mut App)>;
pub type TaskbarResizeCallback = Rc<dyn Fn(u8, &mut Window, &mut App) -> bool>;
/// Puts the first task right before the second, or right after it when the flag is set. Both
/// are stable task ids. Returns the stable ids of every task button in their new order, or
/// `None` when the task already is in that place.
pub type TaskbarReorderCallback = Rc<dyn Fn(&str, &str, bool) -> Option<Vec<String>>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskGesture {
    /// Ctrl+Shift+click.
    NewInstanceElevated,
    /// Shift+right-click.
    WindowMenu,
    /// Dragged files entered or left the button.
    DragEnter,
    DragLeave,
    /// Middle click or wheel, as chosen in the settings.
    Activate,
    Minimize,
    Close,
}

/// Something the pointer did on the taskbar outside a single task button.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskbarAreaGesture {
    Empty(EmptyAreaAction),
    /// The wheel moved to the next or the previous window.
    SwitchWindow { forward: bool },
}
pub type TaskbarAreaCallback = Rc<dyn Fn(TaskbarAreaGesture, &mut App)>;

/// Wheel events closer together than this belong to the same turn of the wheel.
const WHEEL_STEP: Duration = Duration::from_millis(70);

/// Drops the seconds from a clock text such as "上午 10:28:06" or "03:30:23 PM".
fn clock_without_seconds(time: &str) -> String {
    let Some(last) = time.rfind(':').filter(|last| time[..*last].contains(':')) else {
        return time.to_owned();
    };
    let rest = time[last + 1..].trim_start_matches(|digit: char| digit.is_ascii_digit());
    format!("{}{rest}", &time[..last])
}

pub type TaskGestureCallback = Rc<dyn Fn(&str, TaskGesture, &mut App)>;

fn taskbar_rows_for_logical_height(height: f32) -> u8 {
    ((height / WindowsGuiMetrics::TASKBAR_ROW_HEIGHT).round() as i32).clamp(1, 3) as u8
}

struct NotificationTooltip {
    text: String,
}

impl Render for NotificationTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x20242b))
            .text_color(rgb(0xffffff))
            .child(self.text.clone())
    }
}

#[derive(Clone)]
struct TaskbarTaskDrag {
    stable_id: String,
    name: String,
    icon: Option<Arc<RenderImage>>,
    tokens: TaskbarChromeTokens,
}

impl Render for TaskbarTaskDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(40.))
            .max_w(px(240.))
            .overflow_hidden()
            .rounded_md()
            .border_1()
            .border_color(rgb(self.tokens.border))
            .bg(rgb(self.tokens.panel))
            .text_color(rgb(self.tokens.text))
            .when_some(self.icon.clone(), |element, icon| {
                element.child(img(icon).size(px(24.)).flex_none().object_fit(ObjectFit::Contain))
            })
            .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(self.name.clone()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LauncherInvocation {
    ToggleStart,
    FocusSearch,
}

#[derive(Clone)]
pub struct TaskbarCallbacks {
    pub start: Rc<dyn Fn(LauncherInvocation, &mut App)>,
    pub show_desktop: Rc<dyn Fn(&mut App)>,
    pub task_view: Rc<dyn Fn(&mut App)>,
    pub task: TaskPrimaryCallback,
    pub launch_task: TaskCallback,
    pub open_task_files: Option<TaskFileDropCallback>,
    pub task_hover: TaskHoverCallback,
    pub task_context: TaskCallback,
    pub reorder_task: Option<TaskbarReorderCallback>,
    pub task_gesture: Option<TaskGestureCallback>,
    pub area_gesture: Option<TaskbarAreaCallback>,
    pub start_context: Option<Rc<dyn Fn(&mut App)>>,
    pub taskbar_context: TaskbarBackgroundContextCallback,
    pub resize_rows: TaskbarResizeCallback,
    pub notification: NotificationCallback,
    pub notification_overflow: NotificationOverflowCallback,
    pub system_status: SystemStatusCallback,
    pub system_flyout: SystemFlyoutCallback,
    pub system_context: SystemControlContextCallback,
    pub rendered: Rc<dyn Fn()>,
}

impl TaskbarView {
    /// Shows the task buttons in `order` right away, ahead of the next task snapshot.
    pub fn show_task_order(&mut self, order: &[String]) {
        self.tasks.sort_by_cached_key(|task| {
            order
                .iter()
                .position(|stable_id| *stable_id == task.stable_id)
                .unwrap_or(usize::MAX)
        });
    }

    pub fn attach_resize_observer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(callback) = self
            .callbacks
            .as_ref()
            .map(|callbacks| Rc::clone(&callbacks.resize_rows))
        else {
            return;
        };
        self.resize_subscription =
            Some(cx.observe_window_bounds(window, move |this, window, cx| {
                if this.locked {
                    return;
                }
                let rows = taskbar_rows_for_logical_height(window.bounds().size.height.as_f32());
                if rows != this.layout.rows.get() {
                    let _ = callback(rows, window, cx);
                }
            }));
    }
}

impl Render for TaskbarView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let bar_height = px(self.layout.height / window.scale_factor());
        let start = self.callbacks.as_ref().map(|value| Rc::clone(&value.start));
        let show_desktop = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.show_desktop));
        let task_view = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.task_view));
        let task_callback = self.callbacks.as_ref().map(|value| Rc::clone(&value.task));
        let launch_task = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.launch_task));
        let open_task_files = self.callbacks.as_ref().and_then(|value| value.open_task_files.clone());
        let task_hover_callback = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.task_hover));
        let task_context_callback = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.task_context));
        let reorder_task = self.callbacks.as_ref().and_then(|value| value.reorder_task.clone());
        let reorder_view = _cx.entity().downgrade();
        let task_gesture = self.callbacks.as_ref().and_then(|value| value.task_gesture.clone());
        let start_context = self.callbacks.as_ref().and_then(|value| value.start_context.clone());
        let tweaks = self.tweaks;
        let area_gesture = self.callbacks.as_ref().and_then(|callbacks| {
            let outside = callbacks.area_gesture.clone()?;
            let start = Rc::clone(&callbacks.start);
            let show_desktop = Rc::clone(&callbacks.show_desktop);
            let task_view = Rc::clone(&callbacks.task_view);
            let system_status = Rc::clone(&callbacks.system_status);
            let muted = match &self.status.core.muted {
                crate::ProviderState::Available(muted) => Some(*muted),
                crate::ProviderState::Unavailable(_) => None,
            };
            Some(Rc::new(move |gesture, cx: &mut App| match gesture {
                TaskbarAreaGesture::Empty(EmptyAreaAction::Start) => {
                    start(LauncherInvocation::ToggleStart, cx);
                }
                TaskbarAreaGesture::Empty(EmptyAreaAction::ShowDesktop) => show_desktop(cx),
                TaskbarAreaGesture::Empty(EmptyAreaAction::TaskView) => task_view(cx),
                TaskbarAreaGesture::Empty(EmptyAreaAction::ToggleMute) => {
                    if let Some(muted) = muted {
                        system_status(SystemStatusAction::SetMute(!muted), cx);
                    }
                }
                other => outside(other, cx),
            }) as TaskbarAreaCallback)
        });
        // Set by a task button before the strip behind it sees the same press.
        let task_pressed = Rc::new(Cell::new(false));
        let last_wheel = Rc::clone(&self.last_wheel);
        let wheel_volume = match &self.status.core.volume {
            crate::ProviderState::Available(volume) => Some(*volume),
            crate::ProviderState::Unavailable(_) => None,
        }
        .zip(self.callbacks.as_ref().map(|value| Rc::clone(&value.system_status)));
        let strip_volume = wheel_volume.clone();
        let task_wheel = Rc::clone(&self.last_wheel);
        let taskbar_context_callback = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.taskbar_context));
        let taskbar_context_key_callback = taskbar_context_callback.clone();
        let overlays = self.overlays.clone();
        let show_labels = self.show_labels;
        let search_mode = self.search_mode;
        let show_task_view = self.show_task_view;
        let alignment = self.alignment;
        let notification_callback = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.notification));
        let notification_overflow_callback = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.notification_overflow));
        let system_status_callback = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.system_status));
        let system_flyout_callback = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.system_flyout));
        let system_context_callback = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.system_context));
        let network_flyout_callback = system_flyout_callback.clone();
        let volume_flyout_callback = system_flyout_callback.clone();
        let input_flyout_callback = system_flyout_callback.clone();
        let volume_context_callback = system_context_callback.clone();
        let input_context_callback = system_context_callback;
        let calendar_flyout_callback = system_flyout_callback;
        let volume_callback = system_status_callback.clone();
        let mute_callback = system_status_callback.clone();
        let input_callback = system_status_callback.clone();
        let system_snapshot = self.system_snapshot.as_ref();
        // Product composition opens the flyout in its own popup window. Keep
        // the inline branch disabled so the taskbar HWND never clips it.
        let system_flyout: Option<SystemFlyoutKind> = None;
        let search_callback = start.clone();
        let task_view_key = task_view.clone();
        let keyboard_focus = self.keyboard_focus.clone();
        let dismiss_focus = self.keyboard_focus.clone();
        let overflow_open = false;
        let visible_notifications = self
            .notification_area
            .accessible_nodes_at(NotificationPlacement::Visible);
        let notification_area_reserved_width = self.notification_area.visible().len() as f32
            * WindowsGuiMetrics::TRAY_TARGET_WIDTH
            + WindowsGuiMetrics::TRAY_TARGET_WIDTH;
        let theme = crate::desktop_appearance(window.appearance());
        let high_contrast = theme == platform_win::common::appearance::DesktopAppearance::HighContrast;
        let tokens = TaskbarChromeTokens::new(Some(theme.as_str()));
        let catalog = live_desktop_catalog();
        let search_label = taskbar_search_label(catalog);
        let reduced_motion = self.reduce_motion;
        let search_width = match search_mode {
            TaskbarSearchMode::Hidden => 0.0,
            TaskbarSearchMode::Icon => WindowsGuiMetrics::PRIMARY_TARGET_WIDTH,
            TaskbarSearchMode::Box => 168.0,
        };
        let taskbar_rows = self.layout.rows.get();
        let left_reserved = if tweaks.show_start_button { WindowsGuiMetrics::PRIMARY_TARGET_WIDTH } else { 0.0 }
            + search_width
            + if show_task_view {
                WindowsGuiMetrics::PRIMARY_TARGET_WIDTH
            } else {
                0.0
            };
        let right_reserved = SYSTEM_STATUS_WIDTH + notification_area_reserved_width;
        let adaptive_task_slots = self.tasks.len();
        let adaptive_task_width = adaptive_labeled_task_width(
            window.bounds().size.width.as_f32(),
            left_reserved,
            right_reserved,
            adaptive_task_slots,
            taskbar_rows,
        );
        let start_color = if high_contrast {
            rgb(0xffff00)
        } else {
            rgb(tokens.text)
        };
        if let Some(rendered) = self
            .callbacks
            .as_ref()
            .map(|value| Rc::clone(&value.rendered))
        {
            rendered();
        }
        div()
            .id("supertaskbar-root")
            .role(gpui::Role::List)
            .aria_label(self.accessible_root_name.clone())
            .tab_index(0)
            .when(open_task_files.is_some(), |element| {
                element
                    .on_drag_move::<gpui::ExternalPaths>(|event, _, cx| {
                        event.drag(cx).set_negotiated_effect(gpui::ExternalDropEffect::None);
                    })
                    .on_drop(|paths: &gpui::ExternalPaths, _, _| {
                        paths.set_negotiated_effect(gpui::ExternalDropEffect::None);
                    })
            })
            .when_some(keyboard_focus, |element, focus| element.track_focus(&focus))
            .on_mouse_up(gpui::MouseButton::Right, move |event, _, cx| {
                if let Some(callback) = &taskbar_context_callback {
                    callback(event.position, cx);
                    cx.stop_propagation();
                }
            })
            .on_key_down(_cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && this.system_flyout.take().is_some() {
                    if let Some(focus) = &dismiss_focus {
                        window.focus(focus, cx);
                    }
                    cx.notify();
                    return;
                }
                if event.keystroke.key == "f10" && event.keystroke.modifiers.shift {
                    if let Some(callback) = &taskbar_context_key_callback {
                        callback(gpui::point(px(68.0), px(20.0)), cx);
                    }
                    return;
                }
                if event.keystroke.key == "tab"
                    && event.keystroke.modifiers.platform
                    && let Some(callback) = &task_view_key
                {
                    callback(cx);
                }
            }))
            .size_full()
            .flex()
            .flex_row()
            .items_stretch()
            .bg(rgb(tokens.panel))
            .border_t_1()
            .border_color(rgb(tokens.border))
            .text_color(rgb(tokens.text))
            .text_size(px(13.))
            .when(!self.locked, |root| {
                root.child(
                    div()
                        .id("taskbar-resize-strip")
                        .role(gpui::Role::Button)
                        .aria_label(catalog.t("desktop-resize-taskbar-height"))
                        .absolute()
                        .left_0()
                        .right_0()
                        .top_0()
                        .h(px(12.))
                        .cursor(CursorStyle::ResizeUpDown)
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.start_window_resize(ResizeEdge::Top);
                            cx.stop_propagation();
                        }),
                )
            })
            .child(
                div()
                    .id("notification-area")
                    .role(gpui::Role::Group)
                    .aria_label(catalog.t("desktop-notification-area"))
                    .h(bar_height)
                    .absolute()
                    .right(px(SYSTEM_STATUS_WIDTH))
                    .flex()
                    .items_center()
                    .children(visible_notifications.map(|node| {
                        let callback = notification_callback.clone();
                        let context_callback = notification_callback.clone();
                        let key = node.key.clone();
                        let context_key = node.key.clone();
                        let tooltip = node.name.clone();
                        let icon = node.icon.as_ref().and_then(icon_render_image);
                        let has_native_icon = icon.is_some();
                        div()
                            .id(node.stable_id)
                            .role(gpui::Role::Button)
                            .aria_label(node.name.clone())
                            .tooltip(move |_, cx| {
                                let text = tooltip.clone();
                                cx.new(|_| NotificationTooltip { text }).into()
                            })
                            .tab_index(0)
                            .w(px(WindowsGuiMetrics::TRAY_TARGET_WIDTH))
                            .h(px(36.))
                            .rounded_md()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(node.focused, |element| element.bg(rgb(0x285b8f)))
                            .hover(move |style| style.bg(rgb(tokens.hover)))
                            .active(move |style| style.bg(rgb(tokens.pressed)))
                            .focus_visible(move |style| {
                                style.border_2().border_color(rgb(tokens.focus))
                            })
                            .on_click(move |_, _, _| {
                                if let Some(callback) = &callback {
                                    callback(&key, NotificationEventKind::Activate);
                                }
                            })
                            .on_mouse_down(gpui::MouseButton::Right, move |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_mouse_up(gpui::MouseButton::Right, move |_, _, cx| {
                                if let Some(callback) = &context_callback {
                                    callback(&context_key, NotificationEventKind::Context);
                                }
                                cx.stop_propagation();
                            })
                            .when_some(icon, |element, image| {
                                element.child(
                                    img(image)
                                        .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                        .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                        .object_fit(ObjectFit::Contain),
                                )
                            })
                            .when(!has_native_icon, |element| element.child("•"))
                    }))
                    .child(
                        div()
                                .id("notification-overflow-control")
                                .role(gpui::Role::Button)
                                .aria_label(catalog.t("desktop-show-all-tray-icons"))
                                .tab_index(0)
                                .w(px(WindowsGuiMetrics::TRAY_TARGET_WIDTH))
                                .h(px(36.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .map(hide_label_text)
                                .hover(move |style| style.bg(rgb(tokens.hover)))
                                .active(move |style| style.bg(rgb(tokens.pressed)))
                                .focus_visible(move |style| {
                                    style.border_2().border_color(rgb(tokens.focus))
                                })
                                .on_click(_cx.listener(move |this, _, _, cx| {
                                    if let Some(callback) = &notification_overflow_callback {
                                        callback(this.notification_area.accessible_nodes(), cx);
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    symbol("taskbar/chevron-up.svg")
                                        .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                        .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                        .text_color(rgb(tokens.text)),
                                )
                                .child("⌃"),
                    )
                    .when(overflow_open, |area| {
                        let overflow_notifications = self
                            .notification_area
                            .accessible_nodes_at(NotificationPlacement::Overflow);
                        area.child(
                            div()
                                .id("notification-overflow")
                                .role(gpui::Role::Dialog)
                                .aria_label("Hidden notification icons")
                                .absolute()
                                .bottom(bar_height)
                                .right_0()
                                .p_2()
                                .flex()
                                .flex_wrap()
                                .w(px(220.))
                                .bg(rgb(0x20242b))
                                .children(overflow_notifications.map(|node| {
                                    let callback = notification_callback.clone();
                                    let key = node.key.clone();
                                    let icon = node.icon.as_ref().and_then(icon_render_image);
                                    let has_native_icon = icon.is_some();
                                    div()
                                        .id(node.stable_id)
                                        .role(gpui::Role::Button)
                                        .aria_label(node.name.clone())
                                        .tab_index(0)
                                        .w(px(40.))
                                        .h(px(40.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_click(move |_, _, _| {
                                            if let Some(callback) = &callback {
                                                callback(&key, NotificationEventKind::Activate);
                                            }
                                        })
                                        .when_some(icon, |element, image| {
                                            element.child(
                                                img(image)
                                                    .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                                    .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                                    .object_fit(ObjectFit::Contain),
                                            )
                                        })
                                        .when(!has_native_icon, |element| element.child("•"))
                                })),
                        )
                    }),
            )
            .when(tweaks.show_start_button, |root| root.child(
                div()
                    .id("start-control")
                    .role(gpui::Role::Button)
                    .aria_label(catalog.t("desktop-start"))
                    .tab_index(0)
                    .w(px(44.))
                    .h(bar_height)
                    .flex_none()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(tokens.hover)))
                    .active(move |style| style.bg(rgb(tokens.pressed)))
                    .focus_visible(move |style| {
                        style.border_2().border_color(rgb(tokens.focus))
                    })
                    .on_click(move |_, _, cx| {
                        if let Some(callback) = &start {
                            callback(LauncherInvocation::ToggleStart, cx);
                        }
                    })
                    .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(gpui::MouseButton::Right, move |_, _, cx| {
                        if let Some(callback) = &start_context {
                            callback(cx);
                        }
                        cx.stop_propagation();
                    })
                    .child(
                        symbol("taskbar/windows-start.svg")
                            .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                            .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                            .text_color(start_color),
                    ),
            ))
            .when(search_mode != TaskbarSearchMode::Hidden, |element| {
                let search = search_callback.clone();
                element.child(
                    div()
                        .id("taskbar-search-control")
                        .role(gpui::Role::Button)
                        .aria_label(search_label.clone())
                        .tab_index(0)
                        .h(bar_height)
                        .w(px(if search_mode == TaskbarSearchMode::Box {
                            168.0
                        } else {
                            WindowsGuiMetrics::PRIMARY_TARGET_WIDTH
                        }))
                        .px(px(12.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .hover(move |style| style.bg(rgb(tokens.hover)))
                        .active(move |style| style.bg(rgb(tokens.pressed)))
                        .focus_visible(move |style| {
                            style.border_2().border_color(rgb(tokens.focus))
                        })
                        .on_click(move |_, _, cx| {
                            if let Some(callback) = &search {
                                callback(LauncherInvocation::FocusSearch, cx);
                            }
                        })
                        .child(
                            symbol("taskbar/search.svg")
                                .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                .flex_none()
                                .text_color(rgb(tokens.text)),
                        )
                        .when(search_mode == TaskbarSearchMode::Box, |element| element.child(search_label)),
                )
            })
            .when(show_task_view, |element| element.child(
                div()
                    .id("task-view-control")
                    .role(gpui::Role::Button)
                    .aria_label(catalog.t("desktop-setting-task-view"))
                    .tab_index(0)
                    .w(px(44.))
                    .h(bar_height)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(tokens.hover)))
                    .active(move |style| style.bg(rgb(tokens.pressed)))
                    .focus_visible(move |style| {
                        style.border_2().border_color(rgb(tokens.focus))
                    })
                    .on_click(move |_, _, cx| {
                        if let Some(callback) = &task_view {
                            callback(cx);
                        }
                    })
                    .child(
                        symbol("taskbar/task-view.svg")
                            .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                            .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                            .text_color(rgb(tokens.text)),
                    ),
            ))
            .child(
                div()
                    .id("taskbar-task-strip")
                    .h(bar_height)
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .flex_wrap()
                    .pr(px(notification_area_reserved_width))
                    .when_some(area_gesture, |strip, gesture| {
                        // The tray icons float above the end of this strip.
                        let strip_end = window.bounds().size.width - px(right_reserved);
                        let empty_press = {
                            let task_pressed = Rc::clone(&task_pressed);
                            move |event: &gpui::MouseDownEvent| {
                                !task_pressed.replace(false) && event.position.x < strip_end
                            }
                        };
                        let double = (gesture.clone(), empty_press.clone());
                        let middle = (gesture.clone(), empty_press);
                        strip
                            .on_mouse_down(gpui::MouseButton::Left, move |event, _, cx| {
                                if (double.1)(event)
                                    && event.click_count == 2
                                    && tweaks.empty_double_click != EmptyAreaAction::Nothing
                                {
                                    (double.0)(TaskbarAreaGesture::Empty(tweaks.empty_double_click), cx);
                                }
                            })
                            .on_mouse_down(gpui::MouseButton::Middle, move |event, _, cx| {
                                if (middle.1)(event) && tweaks.empty_middle_click != EmptyAreaAction::Nothing {
                                    (middle.0)(TaskbarAreaGesture::Empty(tweaks.empty_middle_click), cx);
                                }
                            })
                            .on_scroll_wheel(move |event, _, cx| {
                                let turned = event.delta.pixel_delta(px(20.)).y.as_f32();
                                if turned == 0.0 || event.position.x >= strip_end {
                                    return;
                                }
                                match (tweaks.wheel, &strip_volume) {
                                    (TaskbarWheel::Volume, Some((volume, callback))) => {
                                        let next = if turned > 0.0 {
                                            volume.saturating_add(2).min(100)
                                        } else {
                                            volume.saturating_sub(2)
                                        };
                                        callback(SystemStatusAction::SetVolume(next), cx);
                                    }
                                    (TaskbarWheel::SwitchWindows, _) if wheel_step(&last_wheel) => {
                                        gesture(TaskbarAreaGesture::SwitchWindow { forward: turned < 0.0 }, cx);
                                    }
                                    _ => {}
                                }
                            })
                    })
                    .when(alignment == TaskbarAlignment::Left, |element| element.content_start())
                    .when(alignment == TaskbarAlignment::Center, |element| element.content_center())
                    .items_start()
                    .overflow_hidden()
                    .children(self.tasks.iter().map(move |task| {
                        let callback = task_callback.clone();
                        let context_callback = task_context_callback.clone();
                        let key_context_callback = task_context_callback.clone();
                        let hover_callback = task_hover_callback.clone();
                        let stable_id = task.stable_id.clone();
                        let launch_task = launch_task.clone();
                        let launch_target = task.launch_target.clone();
                        #[cfg(windows)]
                        let file_drop = launch_target.clone().filter(|path| {
                            platform_win::common::desktop::is_taskbar_file_drop_application(std::path::Path::new(path))
                        }).zip(open_task_files.clone());
                        let context_stable_id = stable_id.clone();
                        let key_context_stable_id = stable_id.clone();
                        let hover_stable_id = stable_id.clone();
                        let available = task.available;
                        let observed_active = task.active;
                        let observed_minimized = task.minimized;
                        let drag_hover_callback = hover_callback.clone();
                        let drag_stable_id = stable_id.clone();
                        let overlay =
                            overlays
                                .get(&task.stable_id)
                                .cloned()
                                .unwrap_or_else(|| TaskOverlay {
                                    attention: task.attention,
                                    ..TaskOverlay::default()
                                });
                        let visual = TaskVisualState::compose(
                            available,
                            task.active,
                            task.minimized,
                            task.group_size,
                            &overlay,
                            high_contrast,
                            reduced_motion,
                        );
                        let state = if !available {
                            "unavailable".to_owned()
                        } else if task.attention {
                            "attention".to_owned()
                        } else if task.group_size > 1 {
                            format!("group:{}", task.group_size)
                        } else if task.group_size == 0 {
                            "pinned".to_owned()
                        } else if task.active {
                            "active".to_owned()
                        } else if task.minimized {
                            "minimized".to_owned()
                        } else {
                            "available".to_owned()
                        };
                        let accessible_name = if visual.accessibility_suffix.is_empty() {
                            format!("{} [{state}]", task.name)
                        } else {
                            format!("{} [{state}, {}]", task.name, visual.accessibility_suffix)
                        };
                        let icon = task.icon.as_ref().and_then(taskbar_icon_image);
                        let display_name = task_display_label(
                            &task.name,
                            task.group_size,
                            show_labels,
                            icon.is_some(),
                            catalog,
                        );
                        // Keep pointer targets in place while native icons load.
                        let task_width = if show_labels {
                            adaptive_task_width
                        } else {
                            WindowsGuiMetrics::PRIMARY_TARGET_WIDTH
                        };
                        let indicator_width =
                            visual.indicator_width_for(show_labels, task_width);
                        let reorder = reorder_task.clone().filter(|_| available);
                        let reorder_view = reorder_view.clone();
                        let click_gesture = task_gesture.clone();
                        let menu_gesture = task_gesture.clone();
                        let drag_gesture = task_gesture.clone().filter(|_| available && task.group_size != 0);
                        let gesture_id = stable_id.clone();
                        let middle_launch = launch_target.clone().zip(launch_task.clone());
                        let middle_gesture = task_gesture.clone();
                        let middle_id = stable_id.clone();
                        let wheel_gesture = task_gesture.clone().filter(|_| {
                            tweaks.wheel == TaskbarWheel::MinimizeRestore && task.group_size != 0
                        });
                        let wheel_id = stable_id.clone();
                        let wheel_last = Rc::clone(&task_wheel);
                        let pressed = [Rc::clone(&task_pressed), Rc::clone(&task_pressed)];
                        let single_window = task.group_size == 1;
                        let needs_double_click = task.group_size == 0 && tweaks.pinned_double_click;
                        div()
                            .id(task.stable_id.clone())
                            .role(gpui::Role::Button)
                            .aria_label(accessible_name)
                            .tab_index(0)
                            .w(px(task_width))
                            .h(px(40.))
                            .flex_none()
                            .px_2()
                            .relative()
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .hover(move |style| style.bg(rgb(tokens.hover)))
                            .active(move |style| style.bg(rgb(tokens.pressed)))
                            .focus_visible(move |style| {
                                style.border_2().border_color(rgb(tokens.focus))
                            })
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .when(task.active && !visual.attention_surface, |element| {
                                element.bg(rgb(tokens.active))
                            })
                            .when(visual.attention_surface, |element| {
                                element.bg(rgb(tokens.attention))
                            })
                            .when_some(visual.progress_color, |element, color| {
                                let fraction = visual.progress_fraction.unwrap_or(0.0);
                                let width = if visual.progress_indeterminate && !reduced_motion { 42.0_f32.min(task_width) } else { task_width * fraction };
                                let left = if visual.progress_indeterminate && !reduced_motion { (task_width - width) * visual.progress_offset } else { 0.0 };
                                element.child(
                                    div()
                                        .absolute()
                                        .left(px(left))
                                        .top_0()
                                        .bottom_0()
                                        .w(px(width))
                                        .bg(rgb(color))
                                        .opacity(if high_contrast { 1.0 } else { 0.34 }),
                                )
                            })
                            .when(!available, |element| element.opacity(0.55))
                            .map(|element| {
                                let [left, middle] = pressed;
                                element
                                    .on_mouse_down(gpui::MouseButton::Left, move |_, _, _| left.set(true))
                                    .on_mouse_down(gpui::MouseButton::Middle, move |_, _, _| middle.set(true))
                            })
                            .when_some(wheel_gesture, move |element, gesture| {
                                element.on_scroll_wheel(move |event, _, cx| {
                                    let turned = event.delta.pixel_delta(px(20.)).y.as_f32();
                                    if turned != 0.0 && wheel_step(&wheel_last) {
                                        let gesture_kind = if turned > 0.0 { TaskGesture::Activate } else { TaskGesture::Minimize };
                                        gesture(&wheel_id, gesture_kind, cx);
                                    }
                                    cx.stop_propagation();
                                })
                            })
                            .when(available, move |element| {
                                element
                                    .on_click(move |event, _, cx| {
                                        if event.modifiers().shift && event.modifiers().control {
                                            if let Some(gesture) = &click_gesture {
                                                gesture(&stable_id, TaskGesture::NewInstanceElevated, cx);
                                            }
                                        } else if event.modifiers().shift {
                                            if let (Some(path), Some(launch)) = (&launch_target, &launch_task) {
                                                launch(path, cx);
                                            }
                                        } else if needs_double_click && event.click_count() < 2 {
                                        } else if let Some(callback) = &callback {
                                            callback(
                                                &stable_id,
                                                observed_active,
                                                observed_minimized,
                                                cx,
                                            );
                                        }
                                    })
                                    .on_key_down(move |event, _, cx| {
                                        if event.keystroke.key == "f10"
                                            && event.keystroke.modifiers.shift
                                            && let Some(callback) = &key_context_callback
                                        {
                                            callback(&key_context_stable_id, cx);
                                            cx.stop_propagation();
                                        }
                                    })
                                    .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_up(gpui::MouseButton::Right, move |event, _, cx| {
                                        let prefers_menu = tweaks.right_click == TaskRightClick::WindowMenu;
                                        // Only a button for one window has a window menu to prefer.
                                        let window_menu = if event.modifiers.shift {
                                            !prefers_menu
                                        } else {
                                            prefers_menu && single_window
                                        };
                                        if window_menu && let Some(gesture) = &menu_gesture {
                                            gesture(&context_stable_id, TaskGesture::WindowMenu, cx);
                                        } else if let Some(callback) = &context_callback {
                                            callback(&context_stable_id, cx);
                                        }
                                        cx.stop_propagation();
                                    })
                                    .on_mouse_up(gpui::MouseButton::Middle, move |_, _, cx| {
                                        let kind = match tweaks.middle_click {
                                            TaskMiddleClick::NewInstance => {
                                                if let Some((path, launch)) = &middle_launch {
                                                    launch(path, cx);
                                                }
                                                None
                                            }
                                            TaskMiddleClick::Activate => Some(TaskGesture::Activate),
                                            TaskMiddleClick::Minimize => Some(TaskGesture::Minimize),
                                            TaskMiddleClick::Close => Some(TaskGesture::Close),
                                            TaskMiddleClick::Nothing => None,
                                        };
                                        if let Some((kind, gesture)) = kind.zip(middle_gesture.as_ref()) {
                                            gesture(&middle_id, kind, cx);
                                        }
                                        cx.stop_propagation();
                                    })
                                    .on_hover(move |&hovered, _, cx| {
                                        if (!hovered || !cx.has_active_drag())
                                            && let Some(callback) = &hover_callback
                                        {
                                            callback(&hover_stable_id, hovered, cx);
                                        }
                                    })
                            })
                            .map(|element| {
                                #[cfg(windows)]
                                let element = element.when_some(file_drop.filter(|_| available), |element, (target, open)| {
                                    element
                                        .on_drag_move::<gpui::ExternalPaths>(|event, _, cx| {
                                            if event.bounds.contains(&event.event.position) {
                                                let _ = accept_task_file_drop(event.drag(cx));
                                            }
                                        })
                                        .on_drop(move |paths: &gpui::ExternalPaths, _, cx| {
                                            if accept_task_file_drop(paths) {
                                                open(&target, paths.paths(), cx);
                                            }
                                        })
                                });
                                element
                            })
                            .when_some(drag_gesture, |element, gesture| {
                                // Files held over a button bring its window forward.
                                element.on_drag_move::<gpui::ExternalPaths>(move |event, _, cx| {
                                    let inside = event.bounds.contains(&event.event.position);
                                    gesture(
                                        &gesture_id,
                                        if inside { TaskGesture::DragEnter } else { TaskGesture::DragLeave },
                                        cx,
                                    );
                                })
                            })
                            .when_some(reorder, |element, reorder| {
                                let source = TaskbarTaskDrag {
                                    stable_id: task.stable_id.clone(),
                                    name: task.name.clone(),
                                    icon: icon.clone(),
                                    tokens,
                                };
                                let target = task.stable_id.clone();
                                element
                                    .on_drag(source, move |data: &TaskbarTaskDrag, _, _, cx| {
                                        if let Some(callback) = &drag_hover_callback {
                                            callback(&drag_stable_id, false, cx);
                                        }
                                        cx.new(|_| data.clone())
                                    })
                                    // Buttons change places while the pointer moves, as in Windows:
                                    // the dragged one goes to the side of this button that the
                                    // pointer is on, so crossing its middle swaps the two.
                                    .on_drag_move::<TaskbarTaskDrag>(move |event, _, cx| {
                                        let position = event.event.position;
                                        if !event.bounds.contains(&position) {
                                            return;
                                        }
                                        let source = event.drag(cx).stable_id.clone();
                                        if source == target {
                                            return;
                                        }
                                        let after = position.x > event.bounds.center().x;
                                        if let Some(order) = reorder(&source, &target, after) {
                                            let _ = reorder_view.update(cx, |view, cx| {
                                                view.show_task_order(&order);
                                                cx.notify();
                                            });
                                        }
                                    })
                            })
                            .when_some(icon, |element, icon| {
                                element.child(
                                    img(icon)
                                        .w(px(WindowsGuiMetrics::TASK_ICON_EDGE))
                                        .h(px(WindowsGuiMetrics::TASK_ICON_EDGE))
                                        .mr_2()
                                        .flex_none()
                                        .object_fit(ObjectFit::Contain),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(display_name),
                            )
                            .when_some(overlay.badge.as_ref(), |element, badge| {
                                element.child(task_badge(
                                    badge,
                                    overlay.badge_fill,
                                    window.scale_factor(),
                                    task_width,
                                    tokens,
                                ))
                            })
                            .when(task.group_size != 0, |element| {
                                element.child(
                                    div()
                                        .absolute()
                                        .left(px((task_width - indicator_width) / 2.0))
                                        .bottom_0()
                                        .w(px(indicator_width))
                                        .h(px(visual.indicator_height))
                                        .rounded_full()
                                        .bg(rgb(visual.indicator_color))
                                        .opacity(visual.indicator_opacity),
                                )
                            })
                            .when(visual.second_indicator, |element| {
                                element.child(
                                    div()
                                        .absolute()
                                        .left(px((task_width - indicator_width) / 2.0 + 2.0))
                                        .bottom(px(4.))
                                        .w(px((indicator_width - 4.0).max(6.0)))
                                        .h(px(1.))
                                        .rounded_full()
                                        .bg(rgb(visual.indicator_color))
                                        .opacity(visual.indicator_opacity),
                                )
                            })
                    })),
            )
            .child(
                div()
                    .ml_auto()
                    .id("system-status-region")
                    .role(gpui::Role::Group)
                    .aria_label(catalog.t("desktop-system-status"))
                    .w(px(SYSTEM_STATUS_WIDTH))
                    .h(bar_height)
                    .flex_none()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        div()
                            .id("network-power-control")
                            .role(gpui::Role::Button)
                            .aria_label(match &self.status.core.network {
                                crate::ProviderState::Available(value) => {
                                    format!("Network {value}")
                                }
                                crate::ProviderState::Unavailable(reason) => {
                                    format!("Network unavailable {reason}")
                                }
                            })
                            .tab_index(0)
                            .w(px(WindowsGuiMetrics::TRAY_TARGET_WIDTH))
                            .h(px(36.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .map(hide_label_text)
                            .cursor_pointer()
                            .hover(move |style| style.bg(rgb(tokens.hover)))
                            .active(move |style| style.bg(rgb(tokens.pressed)))
                            .focus_visible(move |style| {
                                style.border_2().border_color(rgb(tokens.focus))
                            })
                            .on_click(_cx.listener(move |this, _, _, cx| {
                                this.system_flyout = toggled_system_flyout(
                                    this.system_flyout,
                                    SystemFlyoutKind::NetworkPower,
                                );
                                if let Some(callback) = &network_flyout_callback {
                                    callback(SystemFlyoutKind::NetworkPower, cx);
                                }
                                cx.notify();
                            }))
                            .child(
                                symbol("taskbar/network-status.svg")
                                    .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                    .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                    .text_color(rgb(tokens.text)),
                            )
                            .child(match &self.status.core.network {
                                crate::ProviderState::Available(_) => {
                                    catalog.t("desktop-network-label")
                                }
                                crate::ProviderState::Unavailable(_) => {
                                    catalog.t("desktop-network-dash")
                                }
                            }),
                    )
                    .child(
                        div()
                            .id("volume-control")
                            .role(gpui::Role::Button)
                            .aria_label(match (&self.status.core.volume, &self.status.core.muted) {
                                (crate::ProviderState::Available(volume), crate::ProviderState::Available(true)) => {
                                    let mut args = FluentArgs::new();
                                    args.set("volume", *volume);
                                    catalog.t_args("desktop-volume-percent-muted", &args)
                                }
                                (crate::ProviderState::Available(volume), _) => {
                                    let mut args = FluentArgs::new();
                                    args.set("volume", *volume);
                                    catalog.t_args("desktop-volume-percent-aria", &args)
                                }
                                _ => catalog.t("desktop-volume-unavailable"),
                            })
                            .tab_index(0)
                            .w(px(WindowsGuiMetrics::TRAY_TARGET_WIDTH))
                            .h(px(36.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .map(hide_label_text)
                            .cursor_pointer()
                            .hover(move |style| style.bg(rgb(tokens.hover)))
                            .active(move |style| style.bg(rgb(tokens.pressed)))
                            .focus_visible(move |style| {
                                style.border_2().border_color(rgb(tokens.focus))
                            })
                            .on_click(_cx.listener(move |this, _, _, cx| {
                                this.system_flyout = toggled_system_flyout(
                                    this.system_flyout,
                                    SystemFlyoutKind::Volume,
                                );
                                if let Some(callback) = &volume_flyout_callback {
                                    callback(SystemFlyoutKind::Volume, cx);
                                }
                                cx.notify();
                            }))
                            .when_some(wheel_volume, |element, (volume, callback)| {
                                element.on_scroll_wheel(move |event, _, cx| {
                                    let turned = event.delta.pixel_delta(px(20.)).y.as_f32();
                                    let next = if turned > 0.0 {
                                        volume.saturating_add(2).min(100)
                                    } else if turned < 0.0 {
                                        volume.saturating_sub(2)
                                    } else {
                                        return;
                                    };
                                    callback(SystemStatusAction::SetVolume(next), cx);
                                    cx.stop_propagation();
                                })
                            })
                            .on_mouse_down(gpui::MouseButton::Right, move |event, _, cx| {
                                if let Some(callback) = &volume_context_callback {
                                    callback(SystemControlContextKind::Volume, event.position, cx);
                                    cx.stop_propagation();
                                }
                            })
                            .on_mouse_up(gpui::MouseButton::Right, move |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                symbol("taskbar/volume-status.svg")
                                    .w(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                    .h(px(WindowsGuiMetrics::TRAY_ICON_EDGE))
                                    .text_color(rgb(tokens.text)),
                            )
                            .child(match (&self.status.core.volume, &self.status.core.muted) {
                                (crate::ProviderState::Available(volume), crate::ProviderState::Available(true)) => {
                                    let mut args = FluentArgs::new();
                                    args.set("volume", *volume);
                                    catalog.t_args("desktop-muted-volume", &args)
                                }
                                (crate::ProviderState::Available(volume), _) => {
                                    let mut args = FluentArgs::new();
                                    args.set("volume", *volume);
                                    catalog.t_args("desktop-volume-percent", &args)
                                }
                                _ => catalog.t("desktop-volume-dash"),
                            }),
                    )
                    .child(
                        div()
                            .id("input-language-control")
                            .role(gpui::Role::Button)
                            .aria_label(match &self.status.core.input_language {
                                crate::ProviderState::Available(value) => {
                                    let mut args = FluentArgs::new();
                                    args.set("value", value.clone());
                                    catalog.t_args("desktop-input-language", &args)
                                }
                                crate::ProviderState::Unavailable(reason) => {
                                    let mut args = FluentArgs::new();
                                    args.set("reason", *reason);
                                    catalog.t_args("desktop-input-language-unavailable", &args)
                                }
                            })
                            .tab_index(0)
                            .w(px(INPUT_CONTROL_WIDTH))
                            .h(px(36.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(input_language_text_size(&self.status.core.input_language)))
                            .cursor_pointer()
                            .hover(move |style| style.bg(rgb(tokens.hover)))
                            .active(move |style| style.bg(rgb(tokens.pressed)))
                            .focus_visible(move |style| {
                                style.border_2().border_color(rgb(tokens.focus))
                            })
                            .on_click(_cx.listener(move |this, _, _, cx| {
                                this.system_flyout = toggled_system_flyout(
                                    this.system_flyout,
                                    SystemFlyoutKind::Input,
                                );
                                if let Some(callback) = &input_flyout_callback {
                                    callback(SystemFlyoutKind::Input, cx);
                                }
                                cx.notify();
                            }))
                            .on_mouse_down(gpui::MouseButton::Right, move |event, _, cx| {
                                if let Some(callback) = &input_context_callback {
                                    callback(SystemControlContextKind::Input, event.position, cx);
                                    cx.stop_propagation();
                                }
                            })
                            .on_mouse_up(gpui::MouseButton::Right, move |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(match &self.status.core.input_language {
                                crate::ProviderState::Available(value) => compact_input_language(value),
                                crate::ProviderState::Unavailable(_) => "Input —".into(),
                            }),
                    )
                    .child(
                        div()
                            .id("clock-calendar-control")
                            .role(gpui::Role::Button)
                            .aria_label(clock_accessible_label(&self.status, taskbar_rows))
                            .tab_index(0)
                            .w(px(CLOCK_CONTROL_WIDTH))
                            .h(bar_height)
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |style| style.bg(rgb(tokens.hover)))
                            .active(move |style| style.bg(rgb(tokens.pressed)))
                            .focus_visible(move |style| {
                                style.border_2().border_color(rgb(tokens.focus))
                            })
                            .on_click(_cx.listener(move |this, _, _, cx| {
                                this.system_flyout = toggled_system_flyout(
                                    this.system_flyout,
                                    SystemFlyoutKind::Calendar,
                                );
                                if let Some(callback) = &calendar_flyout_callback {
                                    callback(SystemFlyoutKind::Calendar, cx);
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .whitespace_nowrap()
                                    .text_size(px(12.))
                                    .child(if tweaks.clock_seconds {
                                        self.status.time.clone()
                                    } else {
                                        clock_without_seconds(&self.status.time)
                                    }),
                            )
                            .when(taskbar_rows >= 3, |clock| {
                                clock.child(
                                    div()
                                        .w_full()
                                        .text_center()
                                        .whitespace_nowrap()
                                        .text_size(px(11.))
                                        .text_color(rgb(tokens.secondary_text))
                                        .child(self.status.weekday.clone()),
                                )
                            })
                            .child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .whitespace_nowrap()
                                    .text_size(px(11.))
                                    .text_color(rgb(tokens.secondary_text))
                                    .child(self.status.date.clone()),
                            ),
                    )
                    .when(tweaks.show_desktop_corner, |region| region.child(
                        div()
                            .id("show-desktop-corner")
                            .role(gpui::Role::Button)
                            .aria_label(catalog.t("desktop-show-desktop"))
                            .tab_index(0)
                            .w(px(SHOW_DESKTOP_CORNER_WIDTH))
                            .h(bar_height)
                            .flex_none()
                            .relative()
                            .cursor_pointer()
                            .border_l_1()
                            .border_color(rgb(tokens.border))
                            .hover(move |style| {
                                style.bg(rgb(tokens.hover)).border_color(rgb(tokens.focus))
                            })
                            .active(move |style| style.bg(rgb(tokens.pressed)))
                            .focus_visible(move |style| {
                                style.border_2().border_color(rgb(tokens.focus))
                            })
                            .on_click(_cx.listener(move |_, _, _, cx| {
                                if let Some(callback) = &show_desktop {
                                    callback(cx);
                                }
                            })),
                    ))
                    .when_some(system_flyout, |region, flyout| {
                        region.child(
                            div()
                                .id("system-status-flyout")
                                .role(gpui::Role::Dialog)
                                .aria_label(match flyout {
                                    SystemFlyoutKind::Input => catalog.t("desktop-input-languages"),
                                    SystemFlyoutKind::Volume => catalog.t("desktop-volume"),
                                    SystemFlyoutKind::NetworkPower => {
                                        catalog.t("desktop-network-and-power")
                                    }
                                    SystemFlyoutKind::Calendar => catalog.t("desktop-calendar"),
                                })
                                .absolute()
                                .right_0()
                                .bottom(bar_height)
                                .w(px(360.))
                                .p_3()
                                .rounded_md()
                                .bg(rgb(0xf3f6fb))
                                .shadow_lg()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .children(match flyout {
                                    SystemFlyoutKind::Input => system_snapshot
                                        .and_then(|snapshot| match &snapshot.input {
                                            StatusAvailability::Available(input) => Some(
                                                input.profiles
                                                    .iter()
                                                    .map(|profile| {
                                                        let callback = input_callback.clone();
                                                        let id = profile.id.clone();
                                                        div()
                                                            .id(format!("input-profile-{}", profile.id))
                                                            .role(gpui::Role::Button)
                                                            .aria_label(format!(
                                                                "{}{}",
                                                                profile.display_name,
                                                                if profile.id == input.active_profile_id {
                                                                    " active"
                                                                } else {
                                                                    ""
                                                                }
                                                            ))
                                                            .tab_index(0)
                                                            .p_2()
                                                            .rounded_md()
                                                            .when(
                                                                profile.id == input.active_profile_id,
                                                                |element| element.bg(rgb(0xd6e8ff)),
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                if let Some(callback) = &callback {
                                                                    callback(SystemStatusAction::ActivateInputProfile(id.clone()), cx);
                                                                }
                                                            })
                                                            .child(profile.display_name.clone())
                                                    })
                                                    .collect::<Vec<_>>(),
                                            ),
                                            _ => None,
                                        })
                                        .unwrap_or_else(|| {
                                            vec![div()
                                                .id("input-profiles-unavailable")
                                                .child("Input profiles unavailable")]
                                        }),
                                    SystemFlyoutKind::Volume => {
                                        match (&self.status.core.volume, &self.status.core.muted) {
                                            (crate::ProviderState::Available(current), crate::ProviderState::Available(muted)) => {
                                                let current = *current;
                                                let muted = *muted;
                                                let lower_callback = volume_callback.clone();
                                                let higher_callback = volume_callback.clone();
                                                let mute_callback = mute_callback.clone();
                                                vec![
                                                    div().id("volume-value").child(format!("Volume {current}%")),
                                                    div().id("volume-actions").flex().gap_2()
                                                        .child(div().id("volume-lower").role(gpui::Role::Button).aria_label("Lower volume").tab_index(0).p_2().on_click(move |_,_,cx| { if let Some(callback)=&lower_callback { callback(SystemStatusAction::SetVolume(current.saturating_sub(10)), cx); } }).child("-"))
                                                        .child(div().id("volume-mute").role(gpui::Role::Button).aria_label(if muted {"Unmute"} else {"Mute"}).tab_index(0).p_2().on_click(move |_,_,cx| { if let Some(callback)=&mute_callback { callback(SystemStatusAction::SetMute(!muted), cx); } }).child(if muted {"Unmute"} else {"Mute"}))
                                                        .child(div().id("volume-higher").role(gpui::Role::Button).aria_label("Raise volume").tab_index(0).p_2().on_click(move |_,_,cx| { if let Some(callback)=&higher_callback { callback(SystemStatusAction::SetVolume(current.saturating_add(10).min(100)), cx); } }).child("+")),
                                                ]
                                            }
                                            _ => vec![div().id("volume-unavailable").child("Volume unavailable")],
                                        }
                                    }
                                    SystemFlyoutKind::NetworkPower => vec![
                                        div().id("network-value").child(match &self.status.core.network { crate::ProviderState::Available(value)=>format!("Network: {value}"), crate::ProviderState::Unavailable(_)=>"Network unavailable".into() }),
                                        div().id("power-value").child(match &self.status.core.battery { crate::ProviderState::Available(value)=>format!("Battery: {value}%"), crate::ProviderState::Unavailable(_)=>"Battery not present or unavailable".into() }),
                                    ],
                                    SystemFlyoutKind::Calendar => vec![
                                        div().id("calendar-value").child(format!("{} {}", self.status.date, self.status.time)),
                                        div().id("calendar-zone").child(system_snapshot.and_then(|snapshot| match &snapshot.clock { StatusAvailability::Available(clock)=>Some(format!("{} · {}",clock.locale,clock.time_zone)), _=>None }).unwrap_or_else(|| catalog.t("desktop-calendar-provider-unavailable"))),
                                    ],
                                }),
                        )
                    }),
            )
    }
}

#[cfg(windows)]
fn accept_task_file_drop(paths: &gpui::ExternalPaths) -> bool {
    let metadata = paths.drop_metadata();
    // The target opens the original paths. Reporting Move lets a native source remove them.
    let accepted = metadata.allowed.copy && !metadata.right_button
        && !paths.paths().is_empty() && paths.paths().iter().all(|path| path.is_absolute());
    paths.set_negotiated_effect(if accepted {
        gpui::ExternalDropEffect::Copy
    } else {
        gpui::ExternalDropEffect::None
    });
    accepted
}

#[cfg(test)]
fn tests_icon(width: u32, height: u32) -> IconData {
    IconData { width, height, rgba: vec![0; (width * height * 4) as usize] }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn task_file_drop_requires_copy_and_real_paths() {
        use gpui::{ExternalDropEffect, ExternalDropEffects, ExternalDropMetadata, ExternalPaths};
        use std::path::PathBuf;

        let metadata = ExternalDropMetadata {
            allowed: ExternalDropEffects { copy: true, move_item: true, link: false },
            negotiated: ExternalDropEffect::Move,
            ..Default::default()
        };
        let paths = ExternalPaths::with_metadata([PathBuf::from(r"C:\資料\file name.txt")].into_iter().collect(), metadata);
        assert!(super::accept_task_file_drop(&paths));
        assert_eq!(paths.drop_metadata().negotiated, ExternalDropEffect::Copy);

        paths.update_drop_metadata(ExternalDropMetadata {
            allowed: ExternalDropEffects { copy: false, ..metadata.allowed },
            ..metadata
        });
        assert!(!super::accept_task_file_drop(&paths));
        assert_eq!(paths.drop_metadata().negotiated, ExternalDropEffect::None);
        assert!(!super::accept_task_file_drop(&ExternalPaths::with_metadata(Default::default(), metadata)));
    }

    use super::{
        CLOCK_CONTROL_WIDTH, SHOW_DESKTOP_CORNER_WIDTH, TaskbarChromeTokens,
        adaptive_labeled_task_width, bc7_render_image, clock_accessible_label,
        compact_input_language, icon_render_image, task_display_label, taskbar_catalog,
        taskbar_rows_for_logical_height, taskbar_search_label, toggled_system_flyout,
        uncached_icon_render_image,
    };
    use explorer_i18n::{AppLocale, Catalog};
    use crate::{
        CoreStatus, ProviderState, StatusRegion, SystemFlyoutKind, TestClock,
    };
    use shell_provider_protocol::IconData;

    #[test]
    fn no_icon_always_uses_readable_english_and_traditional_chinese_labels() {
        let en = Catalog::new(AppLocale::En);
        let zh = Catalog::new(AppLocale::ZhTw);
        assert_eq!(task_display_label("Discord", 1, true, false, en), "Discord");
        assert_eq!(
            task_display_label("工作管理員", 1, false, false, zh),
            "工作管理員"
        );
        assert_eq!(
            task_display_label("瀏覽器", 3, false, false, zh),
            "瀏覽器 (3)"
        );
        assert_eq!(task_display_label("", 1, false, false, en), "Untitled");
        assert_eq!(task_display_label("", 1, false, false, zh), "未命名");
    }

    #[test]
    fn labels_can_only_be_hidden_when_a_real_icon_exists() {
        let en = Catalog::new(AppLocale::En);
        assert_eq!(task_display_label("Discord", 1, false, true, en), "");
        assert_eq!(task_display_label("Discord", 1, true, true, en), "Discord");
    }

    #[test]
    fn system_flyouts_are_exclusive_and_rapid_switches_are_deterministic() {
        let current = toggled_system_flyout(None, SystemFlyoutKind::Input);
        assert_eq!(current, Some(SystemFlyoutKind::Input));
        let current = toggled_system_flyout(current, SystemFlyoutKind::Volume);
        assert_eq!(current, Some(SystemFlyoutKind::Volume));
        assert_eq!(
            toggled_system_flyout(current, SystemFlyoutKind::Volume),
            None
        );
    }

    #[test]
    fn taskbar_buttons_let_gpui_dispatch_keyboard_clicks_once() {
        let source = include_str!("view.rs");
        for (start, end) in [
            ("start-control", "taskbar-search-control"),
            ("taskbar-search-control", "task-view-control"),
            ("network-power-control", "volume-control"),
            ("volume-control", "input-language-control"),
            ("input-language-control", "clock-calendar-control"),
            ("clock-calendar-control", "show-desktop-corner"),
        ] {
            let control = source
                .split_once(&format!(".id(\"{start}\")"))
                .and_then(|(_, tail)| tail.split_once(&format!(".id(\"{end}\")")))
                .map(|(control, _)| control)
                .expect(start);
            assert_eq!(control.matches(".on_click(").count(), 1, "{start}");
            assert!(!control.contains(".on_key_down"), "{start}");
        }
    }

    #[test]
    fn child_right_click_routes_are_exact_and_stop_background_propagation() {
        let source = include_str!("view.rs");
        let visible_notification = source
            .split(".children(visible_notifications")
            .nth(1)
            .and_then(|tail| tail.split("notification-overflow-control").next())
            .expect("visible notification block");
        let task_buttons = source
            .split(".children(self.tasks.iter()")
            .nth(1)
            .and_then(|tail| tail.split("system-status-region").next())
            .expect("task button block");
        let volume = source
            .split(".id(\"volume-control\")")
            .nth(1)
            .and_then(|tail| tail.split(".id(\"input-language-control\")").next())
            .expect("volume block");
        let input = source
            .split(".id(\"input-language-control\")")
            .nth(1)
            .and_then(|tail| tail.split(".id(\"clock-calendar-control\")").next())
            .expect("input block");
        for (name, block, action) in [
            (
                "notification",
                visible_notification,
                "NotificationEventKind::Context",
            ),
            ("task", task_buttons, "callback(&context_stable_id, cx)"),
            ("volume", volume, "SystemControlContextKind::Volume"),
            ("input", input, "SystemControlContextKind::Input"),
        ] {
            assert!(
                block.contains(".on_mouse_up(gpui::MouseButton::Right"),
                "{name} does not own right mouse-up"
            );
            assert!(
                block.contains(action),
                "{name} emits the wrong context action"
            );
            assert!(
                block.contains("cx.stop_propagation()"),
                "{name} can fall through to the taskbar background"
            );
        }
        assert!(!volume.contains("SystemControlContextKind::Input"));
        assert!(!input.contains("SystemControlContextKind::Volume"));
    }

    #[test]
    fn clock_width_rows_alignment_and_accessible_order_match_windows() {
        let status = StatusRegion::new(
            TestClock {
                year: 2026,
                month: 8,
                day: 19,
                hour: 15,
                minute: 30,
                second: 23,
            },
            Catalog::new(AppLocale::ZhTw),
            CoreStatus {
                network: ProviderState::Unavailable("fixture"),
                volume: ProviderState::Unavailable("fixture"),
                muted: ProviderState::Unavailable("fixture"),
                input_language: ProviderState::Unavailable("fixture"),
                battery: ProviderState::Unavailable("fixture"),
                notifications: ProviderState::Unavailable("fixture"),
            },
        );
        assert_eq!(CLOCK_CONTROL_WIDTH, 112.0);
        assert_eq!(
            clock_accessible_label(&status, 3),
            "下午 03:30:23 星期三 2026/8/19"
        );
        assert_eq!(
            clock_accessible_label(&status, 1),
            "下午 03:30:23 2026/8/19"
        );
        assert_eq!(
            clock_accessible_label(&status, 2),
            clock_accessible_label(&status, 1)
        );
        let source = include_str!("view.rs");
        for required in [
            "CLOCK_CONTROL_WIDTH: f32 = 112.0",
            "taskbar_rows >= 3",
            ".w_full()",
            ".text_center()",
            ".whitespace_nowrap()",
            "clock_accessible_label(&self.status, taskbar_rows)",
            "+ CLOCK_CONTROL_WIDTH",
        ] {
            assert!(
                source.contains(required),
                "missing clock contract: {required}"
            );
        }
    }

    #[test]
    fn system_status_source_contract_keeps_accessible_owned_controls_and_safe_unavailable_ui() {
        let source = include_str!("view.rs");
        for required in [
            "network-power-control",
            "volume-control",
            "input-language-control",
            "clock-calendar-control",
            "system-status-flyout",
            "SystemStatusAction::ActivateInputProfile",
            "SystemStatusAction::SetVolume",
            "SystemStatusAction::SetMute",
            "volume-unavailable",
            "event.keystroke.key == \"escape\"",
        ] {
            assert!(
                source.contains(required),
                "missing system UI contract: {required}"
            );
        }
    }

    #[test]
    fn show_desktop_corner_is_exact_owned_accessible_and_full_height() {
        assert_eq!(SHOW_DESKTOP_CORNER_WIDTH, 8.0);
        let source = include_str!("view.rs");
        for required in [
            "show-desktop-corner",
            "顯示桌面",
            "Show desktop",
            ".role(gpui::Role::Button)",
            ".w(px(SHOW_DESKTOP_CORNER_WIDTH))",
            ".h(bar_height)",
            ".border_l_1()",
            "callback(cx)",
        ] {
            assert!(
                source.contains(required),
                "missing show desktop UI contract: {required}"
            );
        }
        let corner = source
            .split("show-desktop-corner")
            .nth(1)
            .and_then(|tail| tail.split("system-status-flyout").next())
            .expect("show desktop render source");
        assert!(!corner.contains("border_b_1"));
        assert!(!corner.contains("Shell_TrayWnd"));
        assert!(!corner.contains(".on_key_down"));
    }

    #[test]
    fn task_visual_source_contract_uses_windows_indicators_and_background_progress() {
        let source = include_str!("view.rs");
        for required in [
            "TaskVisualState::compose",
            "(task_width - indicator_width) / 2.0",
            "visual.second_indicator",
            "visual.progress_fraction",
            "visual.progress_indeterminate",
            "visual.attention_surface",
            "visual.accessibility_suffix",
        ] {
            assert!(
                source.contains(required),
                "missing visual-state contract: {required}"
            );
        }
        let task_render = source
            .split("TaskVisualState::compose")
            .nth(1)
            .and_then(|tail| tail.split("system-status-region").next())
            .expect("task visual render source");
        assert!(!task_render.contains(".border_b_1()"));
    }

    #[test]
    fn taskbar_chrome_tokens_and_compact_locale_labels_are_deterministic() {
        let light = TaskbarChromeTokens::new(Some("light"));
        let dark = TaskbarChromeTokens::new(Some("dark"));
        let contrast = TaskbarChromeTokens::new(Some("high-contrast"));
        assert_ne!(light.panel, light.hover);
        assert_ne!(light.hover, light.pressed);
        assert_eq!(dark.panel, 0x202020);
        assert_eq!(dark.text, 0xffffff);
        assert_ne!(dark.hover, dark.pressed);
        assert_eq!(contrast.panel, 0x000000);
        assert_eq!(contrast.border, 0xffffff);
        assert_eq!(contrast.focus, 0xffff00);
        assert_eq!(
            taskbar_search_label(taskbar_catalog(Some("zh-TW"))),
            "搜尋"
        );
        assert_eq!(
            taskbar_search_label(taskbar_catalog(Some("en-US"))),
            "Search"
        );
        assert_eq!(compact_input_language("zh-TW"), "中");
        assert_eq!(compact_input_language("zh_CN"), "中");
        assert_eq!(compact_input_language("en-US"), "ENG");
        assert_eq!(compact_input_language("ja-JP"), "JA");
        assert_eq!(compact_input_language(""), "?");
    }

    #[test]
    fn taskbar_chrome_source_uses_shared_interaction_and_system_geometry() {
        let source = include_str!("view.rs");
        for required in [
            "TaskbarChromeTokens::new",
            ".hover(move |style|",
            ".active(move |style|",
            ".focus_visible(move |style|",
            ".w(px(SYSTEM_STATUS_WIDTH))",
            "notification_area_reserved_width",
            ".pr(px(notification_area_reserved_width))",
            "compact_input_language(value)",
            ".text_size(px(12.))",
            ".text_size(px(11.))",
        ] {
            assert!(
                source.contains(required),
                "missing taskbar chrome: {required}"
            );
        }
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(!production.contains("superexplorer-fixed-entry"));
        assert!(!production.contains("fixed_entry_indicator_width"));
    }

    #[test]
    fn tray_show_all_control_is_unconditional_complete_and_theme_aware() {
        let source = include_str!("view.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        let start = production
            .find(".id(\"notification-overflow-control\")")
            .expect("show-all control");
        let end = production[start..]
            .find(".when(overflow_open")
            .map(|offset| start + offset)
            .expect("inline overflow boundary");
        let control = &production[start..end];
        for required in [
            "self.notification_area.visible().len() as f32",
            ".aria_label(catalog.t(\"desktop-show-all-tray-icons\"))",
            "callback(this.notification_area.accessible_nodes(), cx)",
            ".text_color(rgb(tokens.text))",
        ] {
            assert!(production.contains(required), "missing {required}");
        }
        for (locale, label) in [
            (AppLocale::En, "Show all tray icons"),
            (AppLocale::ZhTw, "顯示所有系統匣圖示"),
        ] {
            assert_eq!(Catalog::new(locale).t("desktop-show-all-tray-icons"), label);
        }
        assert!(!production.contains("when(has_overflow"));
        assert!(!control.contains("NotificationPlacement::Overflow"));
        assert!(!control.contains(".on_key_down"));
        assert!(production.contains(".on_mouse_up(gpui::MouseButton::Right"));
        assert_eq!(
            control
                .matches("callback(this.notification_area.accessible_nodes(), cx)")
                .count(),
            1,
            "GPUI click dispatch handles pointer and keyboard activation together"
        );
    }

    #[test]
    fn taskbar_resize_quantization_lock_strip_and_continuous_rows_are_deterministic() {
        assert_eq!(taskbar_rows_for_logical_height(1.0), 1);
        assert_eq!(taskbar_rows_for_logical_height(59.9), 1);
        assert_eq!(taskbar_rows_for_logical_height(60.0), 2);
        assert_eq!(taskbar_rows_for_logical_height(99.9), 2);
        assert_eq!(taskbar_rows_for_logical_height(100.0), 3);
        assert_eq!(taskbar_rows_for_logical_height(10_000.0), 3);
        let source = include_str!("view.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "taskbar-resize-strip",
            "CursorStyle::ResizeUpDown",
            "ResizeEdge::Top",
            ".h(px(12.))",
            "attach_resize_observer",
            "if this.locked",
            ".border_t_1()",
        ] {
            assert!(
                source.contains(required),
                "missing resize contract: {required}"
            );
        }
        assert!(!production.contains("(1..row_count)"));
        assert!(!production.contains("40.0 * f32::from(row)"));
    }

    #[test]
    fn task_icon_pixels_are_validated_as_rgba() {
        let image = icon_render_image(&IconData {
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
        })
        .unwrap();
        assert_eq!(image.as_bytes(0), Some([0, 0, 255, 255].as_slice()));
        assert!(
            icon_render_image(&IconData {
                width: 1,
                height: 1,
                rgba: vec![0; 3],
            })
            .is_none()
        );
    }

    #[test]
    fn render_cache_evicts_large_icon_history_by_raster_bytes() {
        use super::{ICON_RENDER_CACHE, ICON_RENDER_CACHE_BYTES, IconRenderCache};

        ICON_RENDER_CACHE.with(|cache| *cache.borrow_mut() = IconRenderCache::new());
        let make_icon = |pixel| IconData {
            width: 256,
            height: 256,
            rgba: vec![pixel; 256 * 256 * 4],
        };
        let first = icon_render_image(&make_icon(0)).unwrap();
        let first_weak = std::sync::Arc::downgrade(&first);
        drop(first);
        let capacity = ICON_RENDER_CACHE_BYTES / (256 * 256 * 4 * 2);
        for pixel in 1..=capacity {
            icon_render_image(&make_icon(pixel as u8)).unwrap();
        }
        assert!(first_weak.upgrade().is_none());
        ICON_RENDER_CACHE.with(|cache| {
            let cache = cache.borrow();
            assert_eq!(cache.entries.len(), capacity);
            assert_eq!(cache.raster_bytes, ICON_RENDER_CACHE_BYTES);
        });
    }

    #[test]
    fn small_task_icons_keep_lossless_bgra_pixels_and_alpha() {
        let mut rgba = vec![0_u8; 64 * 64 * 4];
        rgba[..8].copy_from_slice(&[1, 2, 3, 4, 250, 128, 64, 32]);
        let image = uncached_icon_render_image(&IconData {
            width: 64,
            height: 64,
            rgba,
        })
        .expect("valid lossless task icon");
        assert!(image.compressed_raster().is_none());
        assert_eq!(
            &image.as_bytes(0).expect("lossless bytes")[..8],
            &[3, 2, 1, 4, 64, 128, 250, 32]
        );
        assert_eq!(crate::WindowsGuiMetrics::TASK_ICON_EDGE, 24.0);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "BC7 icon encoding is Windows-only")]
    fn bc7_task_icon_payload_is_directly_renderable() {
        let icon = IconData {
            width: 4,
            height: 4,
            rgba: vec![255; 4 * 4 * 4],
        };
        let image = bc7_render_image(&icon).unwrap();
        assert!(image.compressed_raster().is_some());
        assert_eq!(image.as_bytes(0).unwrap().len(), 16);
    }

    #[test]
    fn task_label_source_contract_keeps_truthful_fallback_and_ellipsis_container() {
        let source = include_str!("view.rs");
        let forbidden = ["task.name", ".chars()", ".next()"].concat();
        assert!(!source.contains(&forbidden));
        for required in [
            "task.icon.as_ref().and_then(taskbar_icon_image)",
            ".w(px(WindowsGuiMetrics::TASK_ICON_EDGE))",
            ".flex_1()",
            ".min_w_0()",
            ".overflow_hidden()",
            ".whitespace_nowrap()",
            ".text_ellipsis()",
        ] {
            assert!(
                source.contains(required),
                "missing label contract: {required}"
            );
        }
        let lines = source.lines().map(str::trim).collect::<Vec<_>>();
        assert!(lines.windows(6).any(|lines| lines == [
            ".h(bar_height)",
            ".flex_1()",
            ".min_w_0()",
            ".flex()",
            ".flex_col()",
            ".flex_wrap()",
        ]));
    }

    #[test]
    fn badge_matches_the_measured_windows_geometry() {
        // At 125 percent Windows draws a 20-pixel badge 12 pixels into a 30-pixel icon.
        for (scale, pixels) in [(1.0, 10.0), (1.25, 12.0), (1.5, 15.0), (1.75, 17.0), (2.0, 20.0)] {
            let offset = (super::badge_position(scale) - super::TASK_ICON_INSET) * scale;
            assert!((offset - pixels).abs() < 0.001, "{scale}: {offset}");
        }
        let images = [16, 20, 32].map(|edge| crate::view::tests_icon(edge, edge));
        let width = |scale| super::badge_image(&images, scale).unwrap().width;
        assert_eq!([1.0, 1.25, 1.5, 2.0, 3.0].map(width), [16, 20, 32, 32, 32]);
        assert!(super::badge_image(&[], 1.0).is_none());
        assert_eq!(super::badge_text_color(0x60cdff), 0x000000);
        assert_eq!(super::badge_text_color(0x0067c0), 0xffffff);
    }

    #[test]
    fn taskbar_icons_share_one_visible_size() {
        let mut icon = crate::view::tests_icon(8, 8);
        for y in 2..6 {
            for x in 1..7 {
                icon.rgba[(y * 8 + x) * 4 + 3] = 255;
            }
        }
        let square = super::visible_square(&icon).unwrap();
        assert_eq!((square.width, square.height), (6, 6));
        let visible = |x: usize, y: usize| square.rgba[(y * 6 + x) * 4 + 3] != 0;
        assert!(!visible(0, 0) && visible(0, 1) && visible(5, 4) && !visible(5, 5));
        // An empty or already full icon is drawn unchanged.
        assert!(super::visible_square(&crate::view::tests_icon(8, 8)).is_none());
        let mut full = crate::view::tests_icon(4, 4);
        full.rgba.fill(255);
        assert!(super::visible_square(&full).is_none());
        // A tiny symbol is enlarged at most twice.
        let mut dot = crate::view::tests_icon(8, 8);
        dot.rgba[3] = 255;
        assert_eq!(super::visible_square(&dot).unwrap().width, 4);
    }

    #[test]
    fn clock_seconds_can_be_dropped_from_either_side_of_the_day_period() {
        assert_eq!(super::clock_without_seconds("上午 10:28:06"), "上午 10:28");
        assert_eq!(super::clock_without_seconds("03:30:23 PM"), "03:30 PM");
        assert_eq!(super::clock_without_seconds("03:30 PM"), "03:30 PM");
        assert_eq!(super::clock_without_seconds("—"), "—");
    }

    #[test]
    fn one_turn_of_the_wheel_is_one_step() {
        let last = super::Cell::new(None);
        assert!(super::wheel_step(&last));
        assert!(!super::wheel_step(&last));
        last.set(last.get().and_then(|at: super::Instant| at.checked_sub(super::WHEEL_STEP)));
        assert!(super::wheel_step(&last));
    }

    #[test]
    fn adaptive_task_width_shrinks_before_overflow_and_respects_rows() {
        assert_eq!(
            adaptive_labeled_task_width(2400.0, 204.0, 300.0, 4, 1),
            160.0
        );
        let crowded = adaptive_labeled_task_width(1920.0, 204.0, 510.0, 10, 1);
        assert!((crowded - 120.6).abs() < 0.01);
        assert_eq!(
            adaptive_labeled_task_width(800.0, 204.0, 510.0, 10, 1),
            44.0
        );
        assert_eq!(
            adaptive_labeled_task_width(1920.0, 204.0, 510.0, 10, 2),
            160.0
        );
        let twelve_tasks = adaptive_labeled_task_width(1920.0, 44.0, 510.0, 12, 1);
        let thirteen_tasks = adaptive_labeled_task_width(1920.0, 44.0, 510.0, 13, 1);
        assert!(thirteen_tasks < twelve_tasks);
        let source = include_str!("view.rs");
        for required in [
            "adaptive_labeled_task_width(",
            "left_reserved",
            "right_reserved",
            "adaptive_task_slots",
            "let adaptive_task_slots = self.tasks.len()",
            "WindowsGuiMetrics::PRIMARY_TARGET_WIDTH",
        ] {
            assert!(source.contains(required), "missing {required}");
        }
    }
}
