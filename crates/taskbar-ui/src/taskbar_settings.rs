use std::{
    cell::Cell,
    collections::BTreeSet,
    rc::Rc,
    time::{Duration, Instant},
};

use explorer_i18n::{AppLocale, Catalog, FluentArgs};
use platform_win::common::appearance::DesktopAppearance;
use gpui::{
    Context, FocusHandle, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Subscription, Toggled, Window, canvas, div, point,
    prelude::FluentBuilder as _, px, rgb,
};
use settings_store::{
    EmptyAreaAction, SettingsV1, TaskGroupClick, TaskMiddleClick, TaskRightClick, TaskbarAlignment,
    TaskbarEdge, TaskbarSearchMode, TaskbarSettings, TaskbarWheel, ThemePreference,
};

/// Resolves the active SuperDesktop UI locale.
///
/// Order: valid `SUPERDESKTOP_LOCALE` → `settings_locale` `Some` → Windows negotiate → `En`.
#[must_use]
pub fn resolve_desktop_locale(
    env_override: Option<&str>,
    settings_locale: Option<AppLocale>,
    windows_tag: Option<&str>,
) -> AppLocale {
    if let Some(raw) = env_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(locale) = AppLocale::from_bcp47(raw) {
            return locale;
        }
    }
    if let Some(locale) = settings_locale {
        return locale;
    }
    windows_tag
        .map(AppLocale::negotiate)
        .unwrap_or(AppLocale::En)
}

fn active_catalog(settings_locale: Option<AppLocale>) -> Catalog {
    let env_override = std::env::var("SUPERDESKTOP_LOCALE").ok();
    let windows_tag = platform_win::common::taskbar_status::user_locale_name();
    Catalog::new(resolve_desktop_locale(
        env_override.as_deref(),
        settings_locale,
        windows_tag.as_deref(),
    ))
}

fn persisted_settings_locale() -> Option<AppLocale> {
    let (mut store, target) =
        platform_win::common::settings_file::production_settings_store().ok()?;
    store.load(&target).ok()?.settings.locale
}

const LIVE_CATALOG_REFRESH: Duration = Duration::from_millis(500);

thread_local! {
    static LIVE_CATALOG: Cell<Option<(Instant, Catalog)>> = const { Cell::new(None) };
}

fn catalog_at(
    cache: &Cell<Option<(Instant, Catalog)>>,
    now: Instant,
    resolve: impl FnOnce() -> Catalog,
) -> Catalog {
    if let Some((loaded, catalog)) = cache.get()
        && now.saturating_duration_since(loaded) < LIVE_CATALOG_REFRESH
    {
        return catalog;
    }
    let catalog = resolve();
    cache.set(Some((now, catalog)));
    catalog
}

/// Makes the next `live_desktop_catalog` call read the settings again.
pub fn reset_live_desktop_catalog() {
    LIVE_CATALOG.with(|cache| cache.set(None));
}

/// Env override, then persisted SuperDesktop settings, then Windows, then En.
#[must_use]
pub fn live_desktop_catalog() -> Catalog {
    if let Ok(value) = std::env::var("SUPERDESKTOP_LOCALE")
        && let Some(locale) = AppLocale::from_bcp47(value.trim())
    {
        return Catalog::new(locale);
    }
    // Start and taskbar render more often than their settings change.
    LIVE_CATALOG.with(|cache| {
        catalog_at(cache, Instant::now(), || {
            let locale = persisted_settings_locale();
            let windows_tag = locale.is_none()
                .then(platform_win::common::taskbar_status::user_locale_name)
                .flatten();
            Catalog::new(resolve_desktop_locale(None, locale, windows_tag.as_deref()))
        })
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CommandSurfaceTokens {
    pub background: u32,
    pub foreground: u32,
    pub border: u32,
    pub selected: u32,
    pub selected_foreground: u32,
    pub destructive: u32,
}

impl CommandSurfaceTokens {
    pub fn current(window: &Window) -> Self {
        let theme = crate::desktop_appearance(window.appearance());
        let high_contrast = theme == DesktopAppearance::HighContrast;
        let dark = theme == DesktopAppearance::Dark;
        Self {
            background: if high_contrast {
                0x000000
            } else if dark {
                0x252525
            } else {
                0xf9f9f9
            },
            foreground: if dark || high_contrast {
                0xffffff
            } else {
                0x1b1b1b
            },
            border: if high_contrast {
                0xffffff
            } else if dark {
                0x454545
            } else {
                0xe0e0e0
            },
            selected: if high_contrast {
                0xffff00
            } else if dark {
                0x3b3b3b
            } else {
                0xe9e9e9
            },
            selected_foreground: if high_contrast {
                0x000000
            } else if dark {
                0xffffff
            } else {
                0x1b1b1b
            },
            destructive: if high_contrast { 0xff00ff } else { 0xc42b1c },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TaskbarSettingsLayout {
    pub outer_padding: f32,
    pub content_width: f32,
    pub bottom_padding: f32,
}

impl TaskbarSettingsLayout {
    pub fn for_width(width: f32) -> Self {
        let width = width.max(1.0);
        let outer_padding = if width < 720.0 { 16.0 } else { 32.0 };
        Self {
            outer_padding,
            content_width: (width - outer_padding * 2.0).clamp(1.0, 1000.0),
            bottom_padding: 48.0,
        }
    }
}

pub(crate) const SETTINGS_SCROLLBAR_TRACK_TOP: f32 = 8.0;
const SETTINGS_SCROLLBAR_TRACK_BOTTOM: f32 = 8.0;
const SETTINGS_SCROLLBAR_MIN_THUMB: f32 = 48.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TaskbarSettingsScrollbarGeometry {
    pub(crate) track_height: f32,
    pub(crate) thumb_height: f32,
    pub(crate) thumb_top: f32,
    progress: f32,
    max_offset: f32,
}

pub(crate) fn taskbar_settings_scrollbar_geometry(
    viewport_height: f32,
    max_offset: f32,
    offset_y: f32,
) -> Option<TaskbarSettingsScrollbarGeometry> {
    let max_offset = max_offset.max(0.0);
    let track_height =
        (viewport_height - SETTINGS_SCROLLBAR_TRACK_TOP - SETTINGS_SCROLLBAR_TRACK_BOTTOM).max(0.0);
    if max_offset <= f32::EPSILON || track_height <= SETTINGS_SCROLLBAR_MIN_THUMB {
        return None;
    }
    let content_height = viewport_height + max_offset;
    let thumb_height = (track_height * viewport_height / content_height)
        .clamp(SETTINGS_SCROLLBAR_MIN_THUMB, track_height);
    let movable_height = (track_height - thumb_height).max(0.0);
    let progress = (-offset_y / max_offset).clamp(0.0, 1.0);
    Some(TaskbarSettingsScrollbarGeometry {
        track_height,
        thumb_height,
        thumb_top: progress * movable_height,
        progress,
        max_offset,
    })
}

pub(crate) fn taskbar_settings_offset_for_thumb(
    geometry: TaskbarSettingsScrollbarGeometry,
    thumb_top: f32,
) -> f32 {
    let movable_height = (geometry.track_height - geometry.thumb_height).max(0.0);
    if movable_height <= f32::EPSILON {
        return 0.0;
    }
    -geometry.max_offset * (thumb_top / movable_height).clamp(0.0, 1.0)
}

fn scroll_settings_page(scroll: &ScrollHandle, direction: f32) {
    let page = scroll.bounds().size.height * 0.8;
    let offset = (scroll.offset().y + page * direction).clamp(-scroll.max_offset().y, px(0.0));
    scroll.set_offset(point(px(0.0), offset));
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TaskbarSettingsTokens {
    pub background: u32,
    pub card: u32,
    pub foreground: u32,
    pub secondary: u32,
    pub border: u32,
    pub focus: u32,
    pub switch_on: u32,
    pub switch_off: u32,
    pub card_radius: u8,
    pub section_height: u8,
    pub row_height: u8,
}

impl TaskbarSettingsTokens {
    pub fn current(window: &Window) -> Self {
        let theme = crate::desktop_appearance(window.appearance());
        Self::for_theme(
            theme == DesktopAppearance::Dark,
            theme == DesktopAppearance::HighContrast,
        )
    }

    pub const fn for_theme(dark: bool, high_contrast: bool) -> Self {
        Self {
            background: if high_contrast {
                0x000000
            } else if dark {
                0x202020
            } else {
                0xf3f3f3
            },
            card: if high_contrast {
                0x000000
            } else if dark {
                0x2b2b2b
            } else {
                0xfbfbfb
            },
            foreground: if dark || high_contrast {
                0xffffff
            } else {
                0x1b1b1b
            },
            secondary: if dark || high_contrast {
                0xc8c8c8
            } else {
                0x626262
            },
            border: if high_contrast {
                0xffffff
            } else if dark {
                0x454545
            } else {
                0xe0e0e0
            },
            focus: if high_contrast { 0xffff00 } else { 0x0067c0 },
            switch_on: if high_contrast { 0xffff00 } else { 0x0067c0 },
            switch_off: if high_contrast {
                0x000000
            } else if dark {
                0x6b6b6b
            } else {
                0x8a8a8a
            },
            card_radius: 8,
            section_height: 64,
            row_height: 56,
        }
    }
}

const fn setting_glyph(id: TaskbarSettingId) -> &'static str {
    match id {
        TaskbarSettingId::Search => "⌕",
        TaskbarSettingId::TaskView => "▣",
        TaskbarSettingId::StartCategories => "▦",
        TaskbarSettingId::LauncherShortcut => "⌨",
        TaskbarSettingId::Language => "文",
        TaskbarSettingId::Theme => "◐",
        TaskbarSettingId::HighContrast => "◩",
        TaskbarSettingId::ReduceMotion => "◌",
        TaskbarSettingId::KeepWindowsDesktopInPreview => "▣",
        TaskbarSettingId::Widgets => "▦",
        TaskbarSettingId::PenMenu => "✎",
        TaskbarSettingId::TouchKeyboard => "⌨",
        TaskbarSettingId::OtherTrayIcons => "⋯",
        TaskbarSettingId::Alignment => "↔",
        TaskbarSettingId::Edge => "↕",
        TaskbarSettingId::Labels => "Aa",
        TaskbarSettingId::CombineGroups => "▤",
        TaskbarSettingId::Previews => "▧",
        TaskbarSettingId::AllMonitors => "▣",
        TaskbarSettingId::WindowsOnCurrentMonitor => "▥",
        TaskbarSettingId::Locked => "◇",
        TaskbarSettingId::Rows => "≡",
        TaskbarSettingId::AutoHide => "↕",
        TaskbarSettingId::DateTime => "◷",
        TaskbarSettingId::Notifications => "♧",
        TaskbarSettingId::MiddleClick => "◉",
        TaskbarSettingId::RightClick => "☰",
        TaskbarSettingId::GroupClick => "❐",
        TaskbarSettingId::PinnedDoubleClick => "◎",
        TaskbarSettingId::Wheel => "↕",
        TaskbarSettingId::WheelSkipsMinimized => "▁",
        TaskbarSettingId::EmptyDoubleClick => "▭",
        TaskbarSettingId::EmptyMiddleClick => "▭",
        TaskbarSettingId::ShowStartButton => "⊞",
        TaskbarSettingId::ShowDesktopCorner => "▕",
        TaskbarSettingId::ClockSeconds => "◷",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskbarContextCommand {
    CycleSearchMode,
    ToggleTaskView,
    CascadeWindows,
    StackWindows,
    SideBySideWindows,
    ShowDesktop,
    ToggleLockTaskbar,
    OpenTaskManager,
    OpenSystemPerformance,
    OpenTaskbarSettings,
    ReturnToDefaultExplorer,
    RestoreWindowsTaskbar,
    ClosePreview,
}

/// Selects the last command of the taskbar context menu.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TaskbarSessionMode {
    #[default]
    Shell,
    Taskbar,
    Preview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskbarContextEffect {
    Command(TaskbarContextCommand),
    Dismiss,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskbarContextModel {
    selected: usize,
    mode: TaskbarSessionMode,
}

impl TaskbarContextModel {
    pub const COMMANDS: [TaskbarContextCommand; 11] = [
        TaskbarContextCommand::OpenTaskbarSettings,
        TaskbarContextCommand::CycleSearchMode,
        TaskbarContextCommand::ToggleTaskView,
        TaskbarContextCommand::CascadeWindows,
        TaskbarContextCommand::StackWindows,
        TaskbarContextCommand::SideBySideWindows,
        TaskbarContextCommand::ShowDesktop,
        TaskbarContextCommand::OpenTaskManager,
        TaskbarContextCommand::OpenSystemPerformance,
        TaskbarContextCommand::ToggleLockTaskbar,
        TaskbarContextCommand::ReturnToDefaultExplorer,
    ];

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn move_selection(&mut self, delta: i32) {
        self.selected =
            (self.selected as i32 + delta).rem_euclid(Self::COMMANDS.len() as i32) as usize;
    }

    fn commands(&self) -> [TaskbarContextCommand; Self::COMMANDS.len()] {
        let mut commands = Self::COMMANDS;
        *commands
            .last_mut()
            .expect("taskbar context has a session action") = match self.mode {
            TaskbarSessionMode::Shell => TaskbarContextCommand::ReturnToDefaultExplorer,
            TaskbarSessionMode::Taskbar => TaskbarContextCommand::RestoreWindowsTaskbar,
            TaskbarSessionMode::Preview => TaskbarContextCommand::ClosePreview,
        };
        commands
    }

    pub fn activate(&self) -> TaskbarContextEffect {
        TaskbarContextEffect::Command(self.commands()[self.selected])
    }
}

pub type TaskbarContextAction = Rc<dyn Fn(TaskbarContextCommand, &mut gpui::App)>;
pub type TaskbarSurfaceDismiss = Rc<dyn Fn(&mut Window, &mut gpui::App)>;

pub struct TaskbarContextView {
    pub model: TaskbarContextModel,
    pub locked: bool,
    pub search_mode: TaskbarSearchMode,
    pub show_task_view: bool,
    catalog: Catalog,
    action: TaskbarContextAction,
    dismiss: TaskbarSurfaceDismiss,
    focus: FocusHandle,
    _activation_subscription: Subscription,
}

impl TaskbarContextView {
    pub fn new(
        locked: bool,
        search_mode: TaskbarSearchMode,
        show_task_view: bool,
        action: TaskbarContextAction,
        dismiss: TaskbarSurfaceDismiss,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let activation_subscription = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                let dismiss = this.dismiss.clone();
                dismiss(window, cx);
            }
        });
        Self {
            model: TaskbarContextModel::default(),
            locked,
            search_mode,
            show_task_view,
            catalog: active_catalog(None),
            action,
            dismiss,
            focus: cx.focus_handle(),
            _activation_subscription: activation_subscription,
        }
    }

    pub fn with_catalog(mut self, catalog: Catalog) -> Self {
        self.catalog = catalog;
        self
    }
}

impl TaskbarContextView {
    pub fn with_session_mode(mut self, mode: TaskbarSessionMode) -> Self {
        self.model.mode = mode;
        self
    }
}

impl Render for TaskbarContextView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.focus(&self.focus, cx);
        let tokens = CommandSurfaceTokens::current(window);
        let action_for_key = self.action.clone();
        let dismiss_for_key = self.dismiss.clone();
        div()
            .id("owned-taskbar-context-menu")
            .role(gpui::Role::Menu)
            .aria_label("Taskbar context menu")
            .tab_index(0)
            .track_focus(&self.focus)
            .absolute()
            .left_0()
            .top_0()
            .w(px(220.))
            .h(px(crate::WindowsGuiMetrics::TASKBAR_CONTEXT_HEIGHT))
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(tokens.border))
            .bg(rgb(tokens.background))
            .text_color(rgb(tokens.foreground))
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "up" => this.model.move_selection(-1),
                        "down" => this.model.move_selection(1),
                        "enter" | "space" => {
                            let TaskbarContextEffect::Command(command) = this.model.activate()
                            else {
                                return;
                            };
                            action_for_key(command, cx);
                            dismiss_for_key(window, cx);
                        }
                        "escape" => dismiss_for_key(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .children(self.model.commands().into_iter().enumerate().map(
                |(index, command)| {
                    let action = self.action.clone();
                    let dismiss = self.dismiss.clone();
                    let icon = match command {
                        TaskbarContextCommand::CycleSearchMode => "⌕",
                        TaskbarContextCommand::ToggleTaskView => "▣",
                        TaskbarContextCommand::CascadeWindows => "❐",
                        TaskbarContextCommand::StackWindows => "▤",
                        TaskbarContextCommand::SideBySideWindows => "▥",
                        TaskbarContextCommand::ShowDesktop => "▭",
                        TaskbarContextCommand::ToggleLockTaskbar => {
                            if self.locked {
                                "✓"
                            } else {
                                ""
                            }
                        }
                        TaskbarContextCommand::OpenTaskManager => "▥",
                        TaskbarContextCommand::OpenSystemPerformance => "▤",
                        TaskbarContextCommand::OpenTaskbarSettings => "⚙",
                        TaskbarContextCommand::ReturnToDefaultExplorer
                        | TaskbarContextCommand::RestoreWindowsTaskbar => "↩",
                        TaskbarContextCommand::ClosePreview => "×",
                    };
                    let label = taskbar_context_label(command, self.search_mode, self.catalog);
                    let checked =
                        taskbar_context_checked(command, self.locked, self.show_task_view);
                    div()
                        .id(format!("taskbar-context-{command:?}"))
                        .role(gpui::Role::MenuItem)
                        .aria_label(if let Some(checked) = checked {
                            format!(
                                "{label}, {}",
                                if checked { "checked" } else { "not checked" }
                            )
                        } else {
                            label.clone()
                        })
                        .aria_selected(checked.unwrap_or(false))
                        .tab_index(0)
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .cursor_pointer()
                        .when(self.model.selected() == index, |element| {
                            element
                                .bg(rgb(tokens.selected))
                                .text_color(rgb(tokens.selected_foreground))
                        })
                        .on_click(cx.listener(move |_, _, window, cx| {
                            action(command, cx);
                            dismiss(window, cx);
                        }))
                        .child(div().w(px(16.)).flex_none().child(icon))
                        .child(label)
                },
            ))
    }
}

fn taskbar_context_checked(
    command: TaskbarContextCommand,
    locked: bool,
    show_task_view: bool,
) -> Option<bool> {
    match command {
        TaskbarContextCommand::ToggleTaskView => Some(show_task_view),
        TaskbarContextCommand::ToggleLockTaskbar => Some(locked),
        _ => None,
    }
}

fn taskbar_context_label(
    command: TaskbarContextCommand,
    search_mode: TaskbarSearchMode,
    catalog: Catalog,
) -> String {
    match command {
        TaskbarContextCommand::CycleSearchMode => {
            let mode = match search_mode {
                TaskbarSearchMode::Hidden => catalog.t("desktop-value-hidden"),
                TaskbarSearchMode::Icon => catalog.t("desktop-value-search-icon"),
                TaskbarSearchMode::Box => catalog.t("desktop-value-search-box"),
            };
            let mut args = FluentArgs::new();
            args.set("mode", mode);
            catalog.t_args("desktop-context-search", &args)
        }
        TaskbarContextCommand::ToggleTaskView => catalog.t("desktop-context-task-view"),
        TaskbarContextCommand::CascadeWindows => catalog.t("desktop-context-cascade-windows"),
        TaskbarContextCommand::StackWindows => catalog.t("desktop-context-stack-windows"),
        TaskbarContextCommand::SideBySideWindows => catalog.t("desktop-context-side-by-side-windows"),
        TaskbarContextCommand::ShowDesktop => catalog.t("desktop-context-show-desktop"),
        TaskbarContextCommand::OpenTaskManager => catalog.t("desktop-context-task-manager"),
        TaskbarContextCommand::OpenSystemPerformance => catalog.t("desktop-performance-title"),
        TaskbarContextCommand::ToggleLockTaskbar => catalog.t("desktop-context-lock-taskbar"),
        TaskbarContextCommand::OpenTaskbarSettings => catalog.t("desktop-context-taskbar-settings"),
        TaskbarContextCommand::ReturnToDefaultExplorer => {
            catalog.t("desktop-context-return-explorer")
        }
        TaskbarContextCommand::RestoreWindowsTaskbar => {
            catalog.t("desktop-context-restore-taskbar")
        }
        TaskbarContextCommand::ClosePreview => catalog.t("desktop-context-close-preview"),
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum TaskbarSettingsSection {
    Items,
    Appearance,
    SystemTray,
    OtherTray,
    Behaviors,
    Mouse,
    Related,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskbarSettingId {
    Search,
    LauncherShortcut,
    KeepWindowsDesktopInPreview,
    Language,
    Theme,
    HighContrast,
    ReduceMotion,
    TaskView,
    StartCategories,
    Widgets,
    Labels,
    CombineGroups,
    Previews,
    AllMonitors,
    WindowsOnCurrentMonitor,
    Locked,
    Rows,
    Alignment,
    Edge,
    PenMenu,
    TouchKeyboard,
    AutoHide,
    OtherTrayIcons,
    DateTime,
    Notifications,
    MiddleClick,
    RightClick,
    GroupClick,
    PinnedDoubleClick,
    Wheel,
    WheelSkipsMinimized,
    EmptyDoubleClick,
    EmptyMiddleClick,
    ShowStartButton,
    ShowDesktopCorner,
    ClockSeconds,
}

impl TaskbarSettingId {
    const fn is_switch(self) -> bool {
        matches!(
            self,
            Self::LauncherShortcut
                | Self::KeepWindowsDesktopInPreview
                | Self::HighContrast
                | Self::ReduceMotion
                | Self::TaskView
                | Self::StartCategories
                | Self::Widgets
                | Self::Labels
                | Self::CombineGroups
                | Self::Previews
                | Self::AllMonitors
                | Self::WindowsOnCurrentMonitor
                | Self::Locked
                | Self::PenMenu
                | Self::AutoHide
                | Self::PinnedDoubleClick
                | Self::WheelSkipsMinimized
                | Self::ShowStartButton
                | Self::ShowDesktopCorner
                | Self::ClockSeconds
        )
    }

    /// The stored names of the choices this setting offers, for settings that show every
    /// choice at once instead of stepping through them.
    fn choices(self) -> Vec<&'static str> {
        match self {
            Self::MiddleClick => TaskMiddleClick::ALL.iter().map(|choice| choice.as_str()).collect(),
            Self::RightClick => TaskRightClick::ALL.iter().map(|choice| choice.as_str()).collect(),
            Self::GroupClick => TaskGroupClick::ALL.iter().map(|choice| choice.as_str()).collect(),
            Self::Wheel => TaskbarWheel::ALL.iter().map(|choice| choice.as_str()).collect(),
            Self::EmptyDoubleClick => EmptyAreaAction::ALL.iter().map(|choice| choice.as_str()).collect(),
            Self::EmptyMiddleClick => EmptyAreaAction::ALL.iter().map(|choice| choice.as_str()).collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskbarSettingRow {
    pub id: TaskbarSettingId,
    pub section: TaskbarSettingsSection,
    pub title: &'static str,
    pub description: &'static str,
    pub value: String,
    pub enabled: bool,
    pub unavailable_reason: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskbarSettingsEffect {
    Save {
        candidate: TaskbarSettings,
        base_revision: u64,
    },
    SaveAppearance {
        theme: ThemePreference,
        high_contrast: bool,
        base_revision: u64,
    },
    SaveReduceMotion {
        value: bool,
        base_revision: u64,
    },
    SaveLocale {
        locale: Option<AppLocale>,
        base_revision: u64,
    },
    OpenOtherTrayIcons,
    OpenRelated(TaskbarSettingId),
}

impl TaskbarSettingsEffect {
    pub fn apply_to(self, settings: &mut SettingsV1) -> Result<(), &'static str> {
        let base_revision = match &self {
            Self::Save { base_revision, .. }
            | Self::SaveAppearance { base_revision, .. }
            | Self::SaveReduceMotion { base_revision, .. }
            | Self::SaveLocale { base_revision, .. } => *base_revision,
            _ => return Err("Expected a settings change"),
        };
        if settings.revision != base_revision {
            return Err("Settings changed in another window; reopen Taskbar settings");
        }
        match self {
            Self::Save { candidate, .. } => {
                if !(1..=3).contains(&candidate.rows) {
                    return Err("Invalid taskbar row count");
                }
                settings.taskbar = candidate;
            }
            Self::SaveAppearance { theme, high_contrast, .. } => {
                settings.theme = theme;
                settings.accessibility.high_contrast = high_contrast;
            }
            Self::SaveReduceMotion { value, .. } => {
                settings.accessibility.reduce_motion = value;
            }
            Self::SaveLocale { locale, .. } => settings.locale = locale,
            _ => return Err("Expected a settings change"),
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskbarSettingsModel {
    authoritative: TaskbarSettings,
    theme: ThemePreference,
    high_contrast: bool,
    reduce_motion: bool,
    locale: Option<AppLocale>,
    revision: u64,
    expanded: BTreeSet<TaskbarSettingsSection>,
    error: Option<String>,
}

impl TaskbarSettingsModel {
    pub fn new(authoritative: TaskbarSettings, revision: u64) -> Self {
        Self {
            authoritative,
            theme: ThemePreference::System,
            high_contrast: false,
            reduce_motion: false,
            locale: None,
            revision,
            expanded: [
                TaskbarSettingsSection::Items,
                TaskbarSettingsSection::Appearance,
                TaskbarSettingsSection::SystemTray,
                TaskbarSettingsSection::OtherTray,
                TaskbarSettingsSection::Behaviors,
                TaskbarSettingsSection::Mouse,
                TaskbarSettingsSection::Related,
            ]
            .into_iter()
            .collect(),
            error: None,
        }
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }
    pub fn settings(&self) -> &TaskbarSettings {
        &self.authoritative
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn expanded(&self, section: TaskbarSettingsSection) -> bool {
        self.expanded.contains(&section)
    }

    pub fn toggle_section(&mut self, section: TaskbarSettingsSection) {
        if !self.expanded.remove(&section) {
            self.expanded.insert(section);
        }
    }

    pub fn rows(&self) -> Vec<TaskbarSettingRow> {
        let s = &self.authoritative;
        let tweaks = &s.tweaks;
        vec![
            row(
                TaskbarSettingId::Search,
                TaskbarSettingsSection::Items,
                "Search",
                "Show or hide the Search control",
                match s.search_mode {
                    TaskbarSearchMode::Hidden => "Hidden",
                    TaskbarSearchMode::Icon => "Search icon only",
                    TaskbarSearchMode::Box => "Search box",
                },
                true,
                None,
            ),
            row(
                TaskbarSettingId::TaskView,
                TaskbarSettingsSection::Items,
                "Task View",
                "Show the Task View button",
                on_off(s.show_task_view),
                true,
                None,
            ),
            row(
                TaskbarSettingId::Widgets,
                TaskbarSettingsSection::Items,
                "Widgets",
                "Show the Widgets button",
                "Off",
                false,
                Some("Widgets are not yet owned by SuperDesktop"),
            ),
            row(
                TaskbarSettingId::StartCategories,
                TaskbarSettingsSection::Items,
                "Start app categories",
                "Show application groups on the Start home page",
                on_off(s.start_categories),
                true,
                None,
            ),
            row(
                TaskbarSettingId::LauncherShortcut,
                TaskbarSettingsSection::Items,
                "Launcher shortcut",
                "Press Ctrl+Alt+Space to focus Start search while SuperDesktop is the Windows shell",
                on_off(s.launcher_shortcut_enabled),
                true,
                None,
            ),
            row(
                TaskbarSettingId::Language,
                TaskbarSettingsSection::Appearance,
                "Language",
                "Language preferences",
                self.locale.map_or("Auto", AppLocale::native_name),
                true,
                None,
            ),
            row(
                TaskbarSettingId::Theme,
                TaskbarSettingsSection::Appearance,
                "Theme",
                "Choose whether SuperDesktop follows the Windows theme or uses light or dark colors",
                match self.theme {
                    ThemePreference::System => "Follow Windows",
                    ThemePreference::Light => "Light",
                    ThemePreference::Dark => "Dark",
                },
                true,
                None,
            ),
            row(
                TaskbarSettingId::HighContrast,
                TaskbarSettingsSection::Appearance,
                "High contrast",
                "Always use high contrast colors in SuperDesktop",
                on_off(self.high_contrast),
                true,
                None,
            ),
            row(
                TaskbarSettingId::ReduceMotion,
                TaskbarSettingsSection::Appearance,
                "Reduce motion",
                "Keep taskbar attention and indeterminate progress indicators steady",
                on_off(self.reduce_motion),
                true,
                None,
            ),
            row(
                TaskbarSettingId::KeepWindowsDesktopInPreview,
                TaskbarSettingsSection::Appearance,
                "Keep the Windows desktop in preview",
                "Use Windows desktop icons and wallpaper when you next open the SuperDesktop preview",
                on_off(s.keep_windows_desktop_in_preview),
                true,
                None,
            ),
            row(
                TaskbarSettingId::PenMenu,
                TaskbarSettingsSection::SystemTray,
                "Pen menu",
                "Show the pen menu icon when a pen is in use",
                "Off",
                false,
                Some("Pen menu ownership is unavailable"),
            ),
            row(
                TaskbarSettingId::TouchKeyboard,
                TaskbarSettingsSection::SystemTray,
                "Touch keyboard",
                "Show the touch keyboard icon",
                "Never",
                false,
                Some("Touch keyboard ownership is unavailable"),
            ),
            row(
                TaskbarSettingId::OtherTrayIcons,
                TaskbarSettingsSection::OtherTray,
                "Other system tray icons",
                "Choose icons shown in the overflow",
                "Open",
                true,
                None,
            ),
            row(
                TaskbarSettingId::Alignment,
                TaskbarSettingsSection::Behaviors,
                "Taskbar alignment",
                "Choose where taskbar buttons and Start appear",
                match s.alignment {
                    TaskbarAlignment::Left => "Left",
                    TaskbarAlignment::Center => "Center",
                },
                true,
                None,
            ),
            row(
                TaskbarSettingId::Edge,
                TaskbarSettingsSection::Behaviors,
                "Taskbar position",
                "Place the taskbar at the top or bottom of the display",
                match s.edge {
                    TaskbarEdge::Top => "Top",
                    TaskbarEdge::Bottom => "Bottom",
                },
                true,
                None,
            ),
            row(
                TaskbarSettingId::Labels,
                TaskbarSettingsSection::Behaviors,
                "Show labels",
                "Show readable application labels",
                on_off(s.show_labels),
                true,
                None,
            ),
            row(
                TaskbarSettingId::CombineGroups,
                TaskbarSettingsSection::Behaviors,
                "Combine taskbar buttons",
                "Group windows from the same application",
                on_off(s.combine_groups),
                true,
                None,
            ),
            row(
                TaskbarSettingId::Previews,
                TaskbarSettingsSection::Behaviors,
                "Window previews",
                "Show thumbnail previews on hover",
                on_off(s.previews_enabled),
                true,
                None,
            ),
            row(
                TaskbarSettingId::AllMonitors,
                TaskbarSettingsSection::Behaviors,
                "Show on all displays",
                "Display the taskbar on every monitor",
                on_off(s.all_monitors),
                true,
                None,
            ),
            row(
                TaskbarSettingId::WindowsOnCurrentMonitor,
                TaskbarSettingsSection::Behaviors,
                "Show only this display's windows",
                "Each taskbar shows the windows on its own display",
                on_off(s.windows_on_current_monitor),
                s.all_monitors,
                None,
            ),
            row(
                TaskbarSettingId::Locked,
                TaskbarSettingsSection::Behaviors,
                "Lock the taskbar",
                "Prevent changing the taskbar height",
                on_off(s.locked),
                true,
                None,
            ),
            row(
                TaskbarSettingId::Rows,
                TaskbarSettingsSection::Behaviors,
                "Taskbar rows",
                "Choose one, two, or three task rows",
                match s.rows {
                    1 => "1 row",
                    3 => "3 rows",
                    _ => "2 rows",
                },
                true,
                None,
            ),
            row(
                TaskbarSettingId::AutoHide,
                TaskbarSettingsSection::Behaviors,
                "Automatically hide the taskbar",
                "Hide until the pointer reaches the screen edge",
                on_off(s.auto_hide),
                true,
                None,
            ),
            row(
                TaskbarSettingId::MiddleClick,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                tweaks.middle_click.as_str(),
                true,
                None,
            ),
            row(
                TaskbarSettingId::RightClick,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                tweaks.right_click.as_str(),
                true,
                None,
            ),
            row(
                TaskbarSettingId::GroupClick,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                tweaks.group_click.as_str(),
                true,
                None,
            ),
            row(
                TaskbarSettingId::PinnedDoubleClick,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                on_off(tweaks.pinned_double_click),
                true,
                None,
            ),
            row(
                TaskbarSettingId::Wheel,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                tweaks.wheel.as_str(),
                true,
                None,
            ),
            row(
                TaskbarSettingId::WheelSkipsMinimized,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                on_off(tweaks.wheel_skips_minimized),
                tweaks.wheel == TaskbarWheel::SwitchWindows,
                None,
            ),
            row(
                TaskbarSettingId::EmptyDoubleClick,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                tweaks.empty_double_click.as_str(),
                true,
                None,
            ),
            row(
                TaskbarSettingId::EmptyMiddleClick,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                tweaks.empty_middle_click.as_str(),
                true,
                None,
            ),
            row(
                TaskbarSettingId::ShowStartButton,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                on_off(tweaks.show_start_button),
                true,
                None,
            ),
            row(
                TaskbarSettingId::ShowDesktopCorner,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                on_off(tweaks.show_desktop_corner),
                true,
                None,
            ),
            row(
                TaskbarSettingId::ClockSeconds,
                TaskbarSettingsSection::Mouse,
                "",
                "",
                on_off(tweaks.clock_seconds),
                true,
                None,
            ),
            row(
                TaskbarSettingId::DateTime,
                TaskbarSettingsSection::Related,
                "Date & time",
                "Time zone, clock and calendar",
                "Open",
                true,
                None,
            ),
            row(
                TaskbarSettingId::Notifications,
                TaskbarSettingsSection::Related,
                "Notifications",
                "App and system alerts",
                "Open",
                true,
                None,
            ),
        ]
        .into_iter()
        .filter(|row| self.expanded(row.section))
        .collect()
    }

    /// Selects one of `TaskbarSettingId::choices`.
    pub fn choose(&self, id: TaskbarSettingId, index: usize) -> Option<TaskbarSettingsEffect> {
        let mut candidate = self.authoritative.clone();
        let tweaks = &mut candidate.tweaks;
        match id {
            TaskbarSettingId::MiddleClick => tweaks.middle_click = *TaskMiddleClick::ALL.get(index)?,
            TaskbarSettingId::RightClick => tweaks.right_click = *TaskRightClick::ALL.get(index)?,
            TaskbarSettingId::GroupClick => tweaks.group_click = *TaskGroupClick::ALL.get(index)?,
            TaskbarSettingId::Wheel => tweaks.wheel = *TaskbarWheel::ALL.get(index)?,
            TaskbarSettingId::EmptyDoubleClick => tweaks.empty_double_click = *EmptyAreaAction::ALL.get(index)?,
            TaskbarSettingId::EmptyMiddleClick => tweaks.empty_middle_click = *EmptyAreaAction::ALL.get(index)?,
            _ => return None,
        }
        Some(TaskbarSettingsEffect::Save {
            candidate,
            base_revision: self.revision,
        })
    }

    pub fn activate(&self, id: TaskbarSettingId) -> Option<TaskbarSettingsEffect> {
        let row = self.rows().into_iter().find(|row| row.id == id)?;
        if !row.enabled {
            return None;
        }
        if id == TaskbarSettingId::OtherTrayIcons {
            return Some(TaskbarSettingsEffect::OpenOtherTrayIcons);
        }
        if matches!(
            id,
            TaskbarSettingId::DateTime | TaskbarSettingId::Notifications
        ) {
            return Some(TaskbarSettingsEffect::OpenRelated(id));
        }
        if id == TaskbarSettingId::Language {
            return Some(TaskbarSettingsEffect::SaveLocale {
                locale: next_locale(self.locale),
                base_revision: self.revision,
            });
        }
        if id == TaskbarSettingId::ReduceMotion {
            return Some(TaskbarSettingsEffect::SaveReduceMotion {
                value: !self.reduce_motion,
                base_revision: self.revision,
            });
        }
        if matches!(id, TaskbarSettingId::Theme | TaskbarSettingId::HighContrast) {
            let (theme, high_contrast) = match id {
                TaskbarSettingId::Theme => (match self.theme {
                    ThemePreference::System => ThemePreference::Light,
                    ThemePreference::Light => ThemePreference::Dark,
                    ThemePreference::Dark => ThemePreference::System,
                }, self.high_contrast),
                _ => (self.theme, !self.high_contrast),
            };
            return Some(TaskbarSettingsEffect::SaveAppearance {
                theme,
                high_contrast,
                base_revision: self.revision,
            });
        }
        let mut candidate = self.authoritative.clone();
        match id {
            TaskbarSettingId::Search => {
                candidate.search_mode = match candidate.search_mode {
                    TaskbarSearchMode::Hidden => TaskbarSearchMode::Icon,
                    TaskbarSearchMode::Icon => TaskbarSearchMode::Box,
                    TaskbarSearchMode::Box => TaskbarSearchMode::Hidden,
                }
            }
            TaskbarSettingId::TaskView => candidate.show_task_view = !candidate.show_task_view,
            TaskbarSettingId::StartCategories => {
                candidate.start_categories = !candidate.start_categories;
            }
            TaskbarSettingId::LauncherShortcut => {
                candidate.launcher_shortcut_enabled = !candidate.launcher_shortcut_enabled;
            }
            TaskbarSettingId::KeepWindowsDesktopInPreview => {
                candidate.keep_windows_desktop_in_preview = !candidate.keep_windows_desktop_in_preview;
            }
            TaskbarSettingId::Labels => candidate.show_labels = !candidate.show_labels,
            TaskbarSettingId::CombineGroups => candidate.combine_groups = !candidate.combine_groups,
            TaskbarSettingId::Previews => candidate.previews_enabled = !candidate.previews_enabled,
            TaskbarSettingId::AllMonitors => candidate.all_monitors = !candidate.all_monitors,
            TaskbarSettingId::WindowsOnCurrentMonitor => {
                candidate.windows_on_current_monitor = !candidate.windows_on_current_monitor;
            }
            TaskbarSettingId::Locked => candidate.locked = !candidate.locked,
            TaskbarSettingId::AutoHide => candidate.auto_hide = !candidate.auto_hide,
            TaskbarSettingId::PinnedDoubleClick => candidate.tweaks.pinned_double_click = !candidate.tweaks.pinned_double_click,
            TaskbarSettingId::WheelSkipsMinimized => candidate.tweaks.wheel_skips_minimized = !candidate.tweaks.wheel_skips_minimized,
            TaskbarSettingId::ShowStartButton => candidate.tweaks.show_start_button = !candidate.tweaks.show_start_button,
            TaskbarSettingId::ShowDesktopCorner => candidate.tweaks.show_desktop_corner = !candidate.tweaks.show_desktop_corner,
            TaskbarSettingId::ClockSeconds => candidate.tweaks.clock_seconds = !candidate.tweaks.clock_seconds,
            TaskbarSettingId::Rows => {
                candidate.rows = if candidate.rows >= 3 {
                    1
                } else {
                    candidate.rows + 1
                }
            }
            TaskbarSettingId::Edge => {
                candidate.edge = TaskbarEdge::from_top(candidate.edge == TaskbarEdge::Bottom);
            }
            TaskbarSettingId::Alignment => {
                candidate.alignment = match candidate.alignment {
                    TaskbarAlignment::Left => TaskbarAlignment::Center,
                    TaskbarAlignment::Center => TaskbarAlignment::Left,
                }
            }
            _ => return None,
        }
        (1..=3)
            .contains(&candidate.rows)
            .then_some(TaskbarSettingsEffect::Save {
                candidate,
                base_revision: self.revision,
            })
    }

    pub fn apply_saved(&mut self, settings: TaskbarSettings, revision: u64) {
        self.authoritative = settings;
        self.revision = revision;
        self.error = None;
    }

    fn apply_document(&mut self, settings: SettingsV1) {
        self.theme = settings.theme;
        self.high_contrast = settings.accessibility.high_contrast;
        self.reduce_motion = settings.accessibility.reduce_motion;
        self.locale = settings.locale;
        self.apply_saved(settings.taskbar, settings.revision);
    }

    pub fn reject(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
    }
}

/// Built-in interface languages, in the order the Language setting cycles
/// through; `None` follows the system language.
const INTERFACE_LOCALES: [AppLocale; 3] = [AppLocale::ZhTw, AppLocale::ZhCn, AppLocale::En];

fn next_locale(current: Option<AppLocale>) -> Option<AppLocale> {
    match current {
        None => Some(INTERFACE_LOCALES[0]),
        Some(locale) => INTERFACE_LOCALES
            .iter()
            .position(|candidate| *candidate == locale)
            .and_then(|index| INTERFACE_LOCALES.get(index + 1).copied()),
    }
}

fn row(
    id: TaskbarSettingId,
    section: TaskbarSettingsSection,
    title: &'static str,
    description: &'static str,
    value: &str,
    enabled: bool,
    unavailable_reason: Option<&'static str>,
) -> TaskbarSettingRow {
    TaskbarSettingRow {
        id,
        section,
        title,
        description,
        value: value.to_owned(),
        enabled,
        unavailable_reason,
    }
}

const fn on_off(value: bool) -> &'static str {
    if value { "On" } else { "Off" }
}

fn localized_row(row: &TaskbarSettingRow, catalog: Catalog) -> (String, String, String) {
    let title = match row.id {
        TaskbarSettingId::Search => catalog.t("desktop-setting-search"),
        TaskbarSettingId::TaskView => catalog.t("desktop-setting-task-view"),
        TaskbarSettingId::StartCategories => catalog.t("desktop-setting-start-categories"),
        TaskbarSettingId::LauncherShortcut => catalog.t("desktop-setting-launcher-shortcut"),
        TaskbarSettingId::KeepWindowsDesktopInPreview => catalog.t("desktop-setting-keep-windows-desktop-preview"),
        TaskbarSettingId::Language => catalog.t("settings-language"),
        TaskbarSettingId::Theme => catalog.t("desktop-setting-theme"),
        TaskbarSettingId::HighContrast => catalog.t("desktop-setting-high-contrast"),
        TaskbarSettingId::ReduceMotion => catalog.t("desktop-setting-reduce-motion"),
        TaskbarSettingId::Widgets => catalog.t("desktop-setting-widgets"),
        TaskbarSettingId::PenMenu => catalog.t("desktop-setting-pen-menu"),
        TaskbarSettingId::TouchKeyboard => catalog.t("desktop-setting-touch-keyboard"),
        TaskbarSettingId::OtherTrayIcons => catalog.t("desktop-setting-other-tray"),
        TaskbarSettingId::Alignment => catalog.t("desktop-setting-alignment"),
        TaskbarSettingId::Edge => catalog.t("desktop-setting-taskbar-edge"),
        TaskbarSettingId::Labels => catalog.t("desktop-setting-labels"),
        TaskbarSettingId::CombineGroups => catalog.t("desktop-setting-combine"),
        TaskbarSettingId::Previews => catalog.t("desktop-setting-previews"),
        TaskbarSettingId::AllMonitors => catalog.t("desktop-setting-all-monitors"),
        TaskbarSettingId::WindowsOnCurrentMonitor => catalog.t("desktop-setting-windows-current-monitor"),
        TaskbarSettingId::Locked => catalog.t("desktop-setting-locked"),
        TaskbarSettingId::Rows => catalog.t("desktop-setting-rows"),
        TaskbarSettingId::AutoHide => catalog.t("desktop-setting-autohide"),
        TaskbarSettingId::DateTime => catalog.t("desktop-setting-datetime"),
        TaskbarSettingId::Notifications => catalog.t("desktop-setting-notifications"),
        TaskbarSettingId::MiddleClick => catalog.t("desktop-tweak-middle-click"),
        TaskbarSettingId::RightClick => catalog.t("desktop-tweak-right-click"),
        TaskbarSettingId::GroupClick => catalog.t("desktop-tweak-group-click"),
        TaskbarSettingId::PinnedDoubleClick => catalog.t("desktop-tweak-pinned-double-click"),
        TaskbarSettingId::Wheel => catalog.t("desktop-tweak-wheel"),
        TaskbarSettingId::WheelSkipsMinimized => catalog.t("desktop-tweak-wheel-skip-minimized"),
        TaskbarSettingId::EmptyDoubleClick => catalog.t("desktop-tweak-empty-double-click"),
        TaskbarSettingId::EmptyMiddleClick => catalog.t("desktop-tweak-empty-middle-click"),
        TaskbarSettingId::ShowStartButton => catalog.t("desktop-tweak-show-start-button"),
        TaskbarSettingId::ShowDesktopCorner => catalog.t("desktop-tweak-show-desktop-corner"),
        TaskbarSettingId::ClockSeconds => catalog.t("desktop-tweak-clock-seconds"),
    };
    let description = match row.id {
        TaskbarSettingId::Search => catalog.t("desktop-setting-search-help"),
        TaskbarSettingId::TaskView => catalog.t("desktop-setting-task-view-help"),
        TaskbarSettingId::StartCategories => catalog.t("desktop-setting-start-categories-help"),
        TaskbarSettingId::LauncherShortcut => catalog.t("desktop-setting-launcher-shortcut-help"),
        TaskbarSettingId::KeepWindowsDesktopInPreview => catalog.t("desktop-setting-keep-windows-desktop-preview-help"),
        TaskbarSettingId::Language => catalog.t("desktop-language-preferences"),
        TaskbarSettingId::Theme => catalog.t("desktop-setting-theme-help"),
        TaskbarSettingId::HighContrast => catalog.t("desktop-setting-high-contrast-help"),
        TaskbarSettingId::ReduceMotion => catalog.t("desktop-setting-reduce-motion-help"),
        TaskbarSettingId::Widgets => catalog.t("desktop-setting-widgets-help"),
        TaskbarSettingId::PenMenu => catalog.t("desktop-setting-pen-menu-help"),
        TaskbarSettingId::TouchKeyboard => catalog.t("desktop-setting-touch-keyboard-help"),
        TaskbarSettingId::OtherTrayIcons => catalog.t("desktop-setting-other-tray-help"),
        TaskbarSettingId::Alignment => catalog.t("desktop-setting-alignment-help"),
        TaskbarSettingId::Edge => catalog.t("desktop-setting-taskbar-edge-help"),
        TaskbarSettingId::Labels => catalog.t("desktop-setting-labels-help"),
        TaskbarSettingId::CombineGroups => catalog.t("desktop-setting-combine-help"),
        TaskbarSettingId::Previews => catalog.t("desktop-setting-previews-help"),
        TaskbarSettingId::AllMonitors => catalog.t("desktop-setting-all-monitors-help"),
        TaskbarSettingId::WindowsOnCurrentMonitor => catalog.t("desktop-setting-windows-current-monitor-help"),
        TaskbarSettingId::Locked => catalog.t("desktop-setting-locked-help"),
        TaskbarSettingId::Rows => catalog.t("desktop-setting-rows-help"),
        TaskbarSettingId::AutoHide => catalog.t("desktop-setting-autohide-help"),
        TaskbarSettingId::DateTime => catalog.t("desktop-setting-datetime-help"),
        TaskbarSettingId::Notifications => catalog.t("desktop-setting-notifications-help"),
        TaskbarSettingId::MiddleClick => catalog.t("desktop-tweak-middle-click-help"),
        TaskbarSettingId::RightClick => catalog.t("desktop-tweak-right-click-help"),
        TaskbarSettingId::Wheel => catalog.t("desktop-tweak-wheel-help"),
        TaskbarSettingId::GroupClick
        | TaskbarSettingId::PinnedDoubleClick
        | TaskbarSettingId::WheelSkipsMinimized
        | TaskbarSettingId::EmptyDoubleClick
        | TaskbarSettingId::EmptyMiddleClick
        | TaskbarSettingId::ShowStartButton
        | TaskbarSettingId::ShowDesktopCorner
        | TaskbarSettingId::ClockSeconds => String::new(),
    };
    let value = match row.value.as_str() {
        "Auto" if row.id == TaskbarSettingId::Language => {
            let system = resolve_desktop_locale(
                None,
                None,
                platform_win::common::taskbar_status::user_locale_name().as_deref(),
            );
            let mut args = FluentArgs::new();
            args.set("name", system.native_name());
            catalog.t_args("language-auto", &args)
        }
        "On" => catalog.t("desktop-value-on"),
        "Off" => catalog.t("desktop-value-off"),
        "Follow Windows" => catalog.t("desktop-value-follow-windows"),
        "Light" => catalog.t("desktop-value-light"),
        "Dark" => catalog.t("desktop-value-dark"),
        "Hidden" => catalog.t("desktop-value-hidden"),
        "Search icon only" => catalog.t("desktop-value-search-icon"),
        "Search box" => catalog.t("desktop-value-search-box"),
        "Left" => catalog.t("desktop-value-left"),
        "Center" => catalog.t("desktop-value-center"),
        "Top" => catalog.t("desktop-setting-value-top"),
        "Bottom" => catalog.t("desktop-setting-value-bottom"),
        "Never" => catalog.t("desktop-value-never"),
        "Open" => catalog.t("desktop-value-open"),
        "1 row" => catalog.t("desktop-value-1-row"),
        "2 rows" => catalog.t("desktop-value-2-rows"),
        "3 rows" => catalog.t("desktop-value-3-rows"),
        choice if !row.id.choices().is_empty() => localized_choice(choice, catalog),
        other => other.to_owned(),
    };
    (title, description, value)
}

fn localized_choice(choice: &str, catalog: Catalog) -> String {
    catalog.t(match choice {
        "new_instance" => "desktop-choice-new-instance",
        "activate" => "desktop-choice-activate",
        "minimize" => "desktop-choice-minimize",
        "close" => "desktop-choice-close",
        "jump_list" => "desktop-choice-jump-list",
        "window_menu" => "desktop-choice-window-menu",
        "previews" => "desktop-choice-previews",
        "cycle" => "desktop-choice-cycle",
        "last_window" => "desktop-choice-last-window",
        "switch_windows" => "desktop-choice-switch-windows",
        "minimize_restore" => "desktop-choice-minimize-restore",
        "volume" => "desktop-volume",
        "show_desktop" => "desktop-context-show-desktop",
        "task_view" => "desktop-setting-task-view",
        "start" => "desktop-start",
        "task_manager" => "desktop-context-task-manager",
        "toggle_mute" => "desktop-choice-toggle-mute",
        "toggle_auto_hide" => "desktop-choice-toggle-auto-hide",
        _ => "desktop-choice-nothing",
    })
}

pub type TaskbarSettingsAction =
    Rc<dyn Fn(TaskbarSettingsEffect, &mut gpui::App) -> Result<SettingsV1, String>>;

pub struct TaskbarSettingsView {
    pub model: TaskbarSettingsModel,
    catalog: Catalog,
    action: TaskbarSettingsAction,
    dismiss: TaskbarSurfaceDismiss,
    focus: FocusHandle,
    scroll: ScrollHandle,
    scrollbar_drag_position: Option<Pixels>,
    scrollbar_geometry_refreshes: u8,
}

impl TaskbarSettingsView {
    pub fn new(
        settings: SettingsV1,
        action: TaskbarSettingsAction,
        dismiss: TaskbarSurfaceDismiss,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut model = TaskbarSettingsModel::new(settings.taskbar.clone(), settings.revision);
        model.apply_document(settings);
        Self {
            model,
            catalog: active_catalog(None),
            action,
            dismiss,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            scrollbar_drag_position: None,
            scrollbar_geometry_refreshes: 0,
        }
    }

    pub fn with_catalog(mut self, catalog: Catalog) -> Self {
        self.catalog = catalog;
        self
    }

    fn apply(&mut self, effect: TaskbarSettingsEffect, cx: &mut Context<Self>) {
        match (self.action)(effect, cx) {
            Ok(settings) => {
                if self.model.locale != settings.locale {
                    self.catalog = active_catalog(settings.locale);
                }
                self.model.apply_document(settings);
            }
            Err(error) => self.model.reject(error),
        }
    }

    fn render_scrollbar(
        &mut self,
        tokens: TaskbarSettingsTokens,
        catalog: Catalog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let dismiss = self.dismiss.clone();
        let close = div()
            .id("taskbar-settings-close")
            .role(gpui::Role::Button)
            .aria_label(catalog.t("desktop-close-taskbar-settings"))
            .tab_index(0)
            .absolute()
            .top(px(-38.0))
            .right(px(20.0))
            .w(px(36.0))
            .h(px(36.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(22.0))
            .cursor_pointer()
            .hover(move |style| style.bg(rgb(tokens.border)))
            .active(move |style| style.bg(rgb(tokens.secondary)))
            .focus_visible(move |style| style.border_2().border_color(rgb(tokens.focus)))
            .on_click(cx.listener(move |_, _, window, cx| dismiss(window, cx)))
            .child("×");
        let overlay = div()
            .id("taskbar-settings-fixed-overlay")
            .absolute()
            .inset_0()
            .child(close);
        let bounds = self.scroll.bounds();
        let geometry = taskbar_settings_scrollbar_geometry(
            bounds.size.height.as_f32(),
            self.scroll.max_offset().y.as_f32(),
            self.scroll.offset().y.as_f32(),
        );
        let Some(geometry) = geometry else {
            if self.scrollbar_geometry_refreshes < 3 {
                self.scrollbar_geometry_refreshes += 1;
                let entity = cx.entity();
                window.on_next_frame(move |_, cx| cx.notify(entity.entity_id()));
            }
            return overlay;
        };
        self.scrollbar_geometry_refreshes = 3;
        let entity = cx.entity();
        let scroll_handle = self.scroll.clone();
        let track_scroll = self.scroll.clone();
        let track_origin_y = bounds.origin.y + px(SETTINGS_SCROLLBAR_TRACK_TOP);
        let thumb_top = px(geometry.thumb_top);
        let thumb_height = px(geometry.thumb_height);
        let scrollbar_value = f64::from(geometry.progress * 100.0);

        overlay.child(
            div()
                .id("taskbar-settings-scrollbar")
                .role(gpui::Role::ScrollBar)
                .aria_label(catalog.t("desktop-taskbar-settings-scrollbar"))
                .aria_min_numeric_value(0.0)
                .aria_max_numeric_value(100.0)
                .aria_numeric_value(scrollbar_value)
                .tab_index(0)
                .absolute()
                .top(px(SETTINGS_SCROLLBAR_TRACK_TOP))
                .right(px(4.0))
                .bottom(px(SETTINGS_SCROLLBAR_TRACK_BOTTOM))
                .w(px(12.0))
                .rounded_full()
                .bg(rgb(tokens.border))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                        let track_y = event.position.y - track_origin_y;
                        let direction = if track_y < thumb_top {
                            1.0
                        } else if track_y > thumb_top + thumb_height {
                            -1.0
                        } else {
                            return;
                        };
                        scroll_settings_page(&track_scroll, direction);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .id("taskbar-settings-scrollbar-thumb")
                        .absolute()
                        .top(thumb_top)
                        .left(px(2.0))
                        .right(px(2.0))
                        .h(thumb_height)
                        .rounded_full()
                        .cursor_pointer()
                        .bg(rgb(tokens.secondary))
                        .hover(move |style| style.bg(rgb(tokens.foreground)))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |thumb_bounds, _, window, _| {
                                    window.on_mouse_event({
                                        let entity = entity.clone();
                                        move |event: &MouseDownEvent, _, _, cx| {
                                            if event.button == MouseButton::Left
                                                && thumb_bounds.contains(&event.position)
                                            {
                                                entity.update(cx, |this, _| {
                                                    this.scrollbar_drag_position = Some(
                                                        event.position.y - thumb_bounds.origin.y,
                                                    );
                                                });
                                            }
                                        }
                                    });
                                    window.on_mouse_event({
                                        let entity = entity.clone();
                                        move |_: &MouseUpEvent, _, _, cx| {
                                            entity.update(cx, |this, _| {
                                                this.scrollbar_drag_position = None;
                                            });
                                        }
                                    });
                                    window.on_mouse_event(
                                        move |event: &MouseMoveEvent, _, _, cx| {
                                            if !event.dragging() {
                                                return;
                                            }
                                            let Some(drag_position) =
                                                entity.read(cx).scrollbar_drag_position
                                            else {
                                                return;
                                            };
                                            let thumb_top =
                                                event.position.y - track_origin_y - drag_position;
                                            let offset_y = taskbar_settings_offset_for_thumb(
                                                geometry,
                                                thumb_top.as_f32(),
                                            );
                                            scroll_handle.set_offset(point(px(0.0), px(offset_y)));
                                            cx.notify(entity.entity_id());
                                        },
                                    );
                                },
                            )
                            .size_full(),
                        ),
                ),
        )
    }
}

impl Render for TaskbarSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if window.focused(cx).is_none() {
            window.focus(&self.focus, cx);
        }
        let tokens = TaskbarSettingsTokens::current(window);
        let background = tokens.background;
        let card = tokens.card;
        let foreground = tokens.foreground;
        let secondary = tokens.secondary;
        let border = tokens.border;
        let focus = tokens.focus;
        let layout = TaskbarSettingsLayout::for_width(window.bounds().size.width.as_f32());
        let catalog = self.catalog;
        let value_on = catalog.t("desktop-value-on");
        let dismiss_for_key = self.dismiss.clone();
        let scroll_for_key = self.scroll.clone();
        let rows = self.model.rows();
        let sections = [
            (
                TaskbarSettingsSection::Items,
                catalog.t("desktop-taskbar-items"),
                catalog.t("desktop-taskbar-items-help"),
            ),
            (
                TaskbarSettingsSection::Appearance,
                catalog.t("desktop-appearance"),
                catalog.t("desktop-appearance-help"),
            ),
            (
                TaskbarSettingsSection::SystemTray,
                catalog.t("desktop-system-tray-icons"),
                catalog.t("desktop-system-tray-icons-help"),
            ),
            (
                TaskbarSettingsSection::OtherTray,
                catalog.t("desktop-other-tray-icons"),
                catalog.t("desktop-other-tray-icons-help"),
            ),
            (
                TaskbarSettingsSection::Behaviors,
                catalog.t("desktop-taskbar-behaviors"),
                catalog.t("desktop-taskbar-behaviors-help"),
            ),
            (
                TaskbarSettingsSection::Mouse,
                catalog.t("desktop-taskbar-mouse"),
                catalog.t("desktop-taskbar-mouse-help"),
            ),
            (
                TaskbarSettingsSection::Related,
                catalog.t("desktop-related-settings"),
                catalog.t("desktop-related-settings-help"),
            ),
        ];
        let scrollbar = self.render_scrollbar(tokens, catalog, window, cx);
        div()
            .id("owned-taskbar-settings")
            .role(gpui::Role::Dialog)
            .aria_label(catalog.t("desktop-personalization-taskbar"))
            .tab_group()
            .track_focus(&self.focus)
            .absolute()
            .left_0()
            .top_0()
            .w_full()
            .h_full()
            .relative()
            .bg(rgb(background))
            .text_color(rgb(foreground))
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(move |_, event: &gpui::KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "up" => window.focus_prev(cx),
                    "down" => window.focus_next(cx),
                    "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    "pageup" => scroll_settings_page(&scroll_for_key, 1.0),
                    "pagedown" => scroll_settings_page(&scroll_for_key, -1.0),
                    "home" => scroll_for_key.set_offset(point(px(0.0), px(0.0))),
                    "end" => scroll_for_key.set_offset(point(
                        px(0.0),
                        -scroll_for_key.max_offset().y,
                    )),
                    "escape" => dismiss_for_key(window, cx),
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                div()
                    .id("taskbar-settings-window-chrome")
                    .w_full()
                    .h(px(40.0))
                    .flex_none(),
            )
            .child(
                div()
                    .id("taskbar-settings-scroll-body")
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("taskbar-settings-scroll-viewport")
                            .size_full()
                            .p(px(layout.outer_padding))
                            .pt(px(0.0))
                            .pr(px(layout.outer_padding + 20.0))
                            .pb(px(layout.bottom_padding))
                            .scrollbar_width(px(12.0))
                            .overflow_x_hidden()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(
                    div().w(px(layout.content_width)).min_w_0().flex_none().flex().flex_col().gap(px(16.))
                    .child(div().flex_none().text_size(px(14.)).text_color(rgb(secondary)).child(catalog.t("desktop-personalization-breadcrumb")))
                    .child(div().flex_none().text_size(px(28.)).child(catalog.t("desktop-taskbar")))
                    .child(
                        div().flex_none().p(px(16.)).rounded(px(tokens.card_radius as f32)).border_1().border_color(rgb(border)).bg(rgb(card))
                            .flex().items_center().gap(px(12.)).child("ⓘ").child(div().flex_1().min_w_0().whitespace_normal().child(catalog.t("desktop-inbox-surfaces-notice"))),
                    )
                    .when_some(self.model.error().map(str::to_owned), |element, error| {
                        element.child(div().id("taskbar-settings-error").role(gpui::Role::Alert).aria_label(error.clone()).flex_none().p(px(12.)).rounded(px(8.)).bg(rgb(0x5c1a1a)).text_color(rgb(0xffffff)).child(error))
                    })
                    .children(sections.into_iter().map(|(section, title, description)| {
                        let expanded = self.model.expanded(section);
                        div().w_full().min_w_0().flex_none().rounded(px(tokens.card_radius as f32)).border_1().border_color(rgb(border)).bg(rgb(card)).overflow_hidden().flex().flex_col()
                            .child(
                                div().id(format!("taskbar-settings-section-{section:?}")).role(gpui::Role::Button).aria_label(format!("{title}, {}", if expanded { "expanded" } else { "collapsed" })).tab_index(0)
                                    .h(px(tokens.section_height as f32)).px(px(16.)).flex().items_center().cursor_pointer()
                                    .focus_visible(move |style| style.border_2().border_color(rgb(focus)))
                                    .on_click(cx.listener(move |this, _, _, cx| { this.model.toggle_section(section); cx.notify(); }))
                                    .child(div().flex_1().flex().flex_col().child(title).child(div().text_size(px(12.)).text_color(rgb(secondary)).child(description)))
                                    .child(if expanded { "⌃" } else { "⌄" }),
                            )
                            .when(expanded, |element| element.children(rows.iter().filter(|row| row.section == section).map(|row| {
                                let enabled = row.enabled;
                                let id = row.id;
                                let (title, description, value) = localized_row(row, catalog);
                                let is_switch = id.is_switch();
                                let switch_on = value == value_on;
                                let description = match row.unavailable_reason {
                                    Some("Widgets are not yet owned by SuperDesktop") => {
                                        catalog.t("desktop-widgets-unavailable")
                                    }
                                    Some("Pen menu ownership is unavailable") => {
                                        catalog.t("desktop-pen-unavailable")
                                    }
                                    Some("Touch keyboard ownership is unavailable") => {
                                        catalog.t("desktop-touch-keyboard-unavailable")
                                    }
                                    _ => description,
                                };
                                let choices = id.choices();
                                if !choices.is_empty() {
                                    // Every choice is visible, so none has to be stepped through.
                                    let current = row.value.clone();
                                    return div().id(format!("taskbar-setting-{id:?}")).role(gpui::Role::Group).aria_label(format!("{title}, {value}"))
                                        .min_h(px(tokens.row_height as f32)).px(px(16.)).py(px(10.)).border_t_1().border_color(rgb(border)).flex().items_start().gap(px(16.))
                                        .child(div().w(px(32.)).flex_none().text_size(px(18.)).text_color(rgb(secondary)).child(setting_glyph(id)))
                                        .child(
                                            div().flex_1().min_w_0().flex().flex_col().gap(px(6.)).child(title)
                                                .when(!description.is_empty(), |element| element.child(div().min_w_0().whitespace_normal().text_size(px(12.)).text_color(rgb(secondary)).child(description)))
                                                .child(div().flex().flex_wrap().gap(px(8.)).children(choices.into_iter().enumerate().map(|(index, choice)| {
                                                    let label = localized_choice(choice, catalog);
                                                    let selected = choice == current;
                                                    let on_text = if tokens.switch_on == 0xffff00 { 0x000000 } else { 0xffffff };
                                                    div().id(format!("taskbar-setting-{id:?}-{choice}")).role(gpui::Role::RadioButton).aria_label(label.clone()).aria_toggled(Toggled::from(selected)).tab_index(0)
                                                        .px(px(12.)).py(px(5.)).rounded(px(6.)).border_1().cursor_pointer().text_size(px(13.))
                                                        .border_color(rgb(if selected { tokens.switch_on } else { border }))
                                                        .when(selected, |element| element.bg(rgb(tokens.switch_on)).text_color(rgb(on_text)))
                                                        .when(!selected, |element| element.hover(move |style| style.bg(rgb(border))))
                                                        .focus_visible(move |style| style.border_color(rgb(focus)))
                                                        .on_click(cx.listener(move |this, _, _, cx| { if let Some(effect) = this.model.choose(id, index) { this.apply(effect, cx); } cx.notify(); }))
                                                        .child(label)
                                                }))),
                                        );
                                }
                                let aria = if let Some(reason) = row.unavailable_reason { format!("{title}, unavailable: {reason}") } else { format!("{title}, {value}") };
                                div().id(format!("taskbar-setting-{id:?}")).role(if is_switch { gpui::Role::CheckBox } else { gpui::Role::Button }).aria_label(aria)
                                    .when(enabled, |element| element.tab_index(0))
                                    .when(is_switch, |element| element.aria_toggled(Toggled::from(switch_on)))
                                    .min_h(px(tokens.row_height as f32)).px(px(16.)).py(px(10.)).border_t_1().border_color(rgb(border)).flex().items_center().gap(px(16.))
                                    .focus_visible(move |style| style.border_2().border_color(rgb(focus)))
                                    .when(!enabled, |element| element.opacity(0.5))
                                    .when(enabled, |element| element.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| { if let Some(effect) = this.model.activate(id) { this.apply(effect, cx); } cx.notify(); })))
                                    .child(div().w(px(32.)).flex_none().text_size(px(18.)).text_color(rgb(secondary)).child(setting_glyph(id)))
                                    .child(div().flex_1().min_w_0().flex().flex_col().child(title).when(!description.is_empty(), |element| element.child(div().min_w_0().whitespace_normal().text_size(px(12.)).text_color(rgb(secondary)).child(description))))
                                    .child(
                                        div().flex_none()
                                            .when(is_switch, |element| element.w(px(44.)).h(px(24.)).p(px(3.)).rounded_full().border_1().border_color(rgb(if switch_on { tokens.switch_on } else { border })).bg(rgb(if switch_on { tokens.switch_on } else { tokens.switch_off })).flex().items_center().when(switch_on, |element| element.justify_end()).child(div().w(px(18.)).h(px(18.)).rounded_full().bg(rgb(if switch_on && tokens.switch_on == 0xffff00 { 0x000000 } else { 0xffffff }))))
                                            .when(!is_switch, |element| element.px(px(10.)).py(px(6.)).rounded(px(6.)).border_1().border_color(rgb(border)).child(value)),
                                    )
                            })))
                    }))
                )
                    )
                    .child(scrollbar),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip_isolates(value: &str) -> String {
        value
            .chars()
            .filter(|ch| !matches!(*ch, '\u{2066}' | '\u{2067}' | '\u{2068}' | '\u{2069}'))
            .collect()
    }

    #[test]
    fn context_navigation_wraps_and_emits_one_typed_command() {
        let mut model = TaskbarContextModel::default();
        assert_eq!(
            model.activate(),
            TaskbarContextEffect::Command(TaskbarContextCommand::OpenTaskbarSettings)
        );
        model.move_selection(-1);
        assert_eq!(
            model.activate(),
            TaskbarContextEffect::Command(TaskbarContextCommand::ReturnToDefaultExplorer)
        );
        model.move_selection(1);
        assert_eq!(model.selected(), 0);
        assert_eq!(TaskbarContextModel::COMMANDS.len(), 11);
        assert_eq!(
            TaskbarContextModel::COMMANDS[0],
            TaskbarContextCommand::OpenTaskbarSettings
        );
        assert_eq!(
            TaskbarContextModel::COMMANDS[9],
            TaskbarContextCommand::ToggleLockTaskbar
        );
        assert_eq!(
            TaskbarContextModel::COMMANDS[10],
            TaskbarContextCommand::ReturnToDefaultExplorer
        );
    }

    #[test]
    fn preview_context_closes_the_preview_through_keyboard_and_pointer_commands() {
        let mut model = TaskbarContextModel {
            mode: TaskbarSessionMode::Taskbar,
            ..Default::default()
        };
        assert_eq!(
            model.commands().last(),
            Some(&TaskbarContextCommand::RestoreWindowsTaskbar)
        );
        model.mode = TaskbarSessionMode::Preview;
        model.move_selection(-1);
        assert_eq!(
            model.activate(),
            TaskbarContextEffect::Command(TaskbarContextCommand::ClosePreview)
        );
        assert!(!model.commands().contains(&TaskbarContextCommand::ReturnToDefaultExplorer));
        assert_eq!(model.commands().last(), Some(&TaskbarContextCommand::ClosePreview));
    }

    #[test]
    fn context_menu_observes_window_deactivation_without_descendant_focus_hooks() {
        let source = include_str!("taskbar_settings.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "_activation_subscription: Subscription",
            "cx.observe_window_activation(window",
            "if !window.is_window_active()",
            "let dismiss = this.dismiss.clone()",
            "dismiss(window, cx)",
        ] {
            assert!(production.contains(required), "missing {required}");
        }
        assert!(!production.contains("cx.on_focus_out"));
        assert!(!production.contains("cx.on_blur"));
    }

    #[test]
    fn context_labels_and_checked_states_are_truthful_in_both_locales() {
        let en = Catalog::new(AppLocale::En);
        let zh = Catalog::new(AppLocale::ZhTw);
        assert_eq!(
            strip_isolates(&taskbar_context_label(
                TaskbarContextCommand::CycleSearchMode,
                TaskbarSearchMode::Icon,
                en,
            )),
            "Search: Search icon only"
        );
        assert_eq!(
            strip_isolates(&taskbar_context_label(
                TaskbarContextCommand::CycleSearchMode,
                TaskbarSearchMode::Box,
                zh,
            )),
            "搜尋：搜尋方塊"
        );
        assert_eq!(
            taskbar_context_label(
                TaskbarContextCommand::ToggleTaskView,
                TaskbarSearchMode::Hidden,
                zh,
            ),
            "顯示工作檢視按鈕"
        );
        assert_eq!(
            taskbar_context_checked(TaskbarContextCommand::ToggleTaskView, false, true),
            Some(true)
        );
        assert_eq!(
            taskbar_context_checked(TaskbarContextCommand::ToggleLockTaskbar, false, true),
            Some(false)
        );
        assert_eq!(
            taskbar_context_checked(TaskbarContextCommand::ShowDesktop, false, true),
            None
        );
    }

    #[test]
    fn language_setting_cycles_built_in_locales_and_saves() {
        assert_eq!(super::next_locale(None), Some(AppLocale::ZhTw));
        assert_eq!(super::next_locale(Some(AppLocale::ZhTw)), Some(AppLocale::ZhCn));
        assert_eq!(super::next_locale(Some(AppLocale::ZhCn)), Some(AppLocale::En));
        assert_eq!(super::next_locale(Some(AppLocale::En)), None);
        assert_eq!(super::next_locale(Some(AppLocale::Ja)), None);

        let mut settings = SettingsV1::default();
        let mut model = TaskbarSettingsModel::new(TaskbarSettings::default(), settings.revision);
        let effect = model.activate(TaskbarSettingId::Language).unwrap();
        effect.apply_to(&mut settings).unwrap();
        assert_eq!(settings.locale, Some(AppLocale::ZhTw));
        model.apply_document(settings);
        let row = model
            .rows()
            .into_iter()
            .find(|row| row.id == TaskbarSettingId::Language)
            .unwrap();
        assert_eq!(localized_row(&row, Catalog::new(AppLocale::ZhTw)).2, "繁體中文");
        assert_eq!(localized_row(&row, Catalog::new(AppLocale::ZhCn)).0, "语言");
    }

    #[test]
    fn resolve_desktop_locale_prefers_env_then_settings_then_windows() {
        assert_eq!(
            resolve_desktop_locale(Some("zh-CN"), Some(AppLocale::Ru), Some("ja")),
            AppLocale::ZhCn
        );
        assert_eq!(
            resolve_desktop_locale(None, Some(AppLocale::Ru), Some("ja")),
            AppLocale::Ru
        );
        assert_eq!(
            resolve_desktop_locale(None, None, Some("zh-HK")),
            AppLocale::ZhTw
        );
        assert_eq!(
            resolve_desktop_locale(Some("klingon"), None, Some("ja")),
            AppLocale::Ja
        );
    }

    #[test]
    fn live_catalog_reuses_recent_settings_and_refreshes_after_expiry() {
        let cache = Cell::new(None);
        let now = Instant::now();
        let original = catalog_at(&cache, now, || Catalog::new(AppLocale::ZhTw));
        let cached = catalog_at(&cache, now + LIVE_CATALOG_REFRESH / 2, || {
            panic!("a render should reuse the settings locale while it is fresh")
        });
        assert_eq!(cached.locale(), original.locale());
        let refreshed = catalog_at(&cache, now + LIVE_CATALOG_REFRESH, || Catalog::new(AppLocale::Ja));
        assert_eq!(refreshed.locale(), AppLocale::Ja);
    }

    #[test]
    fn leftover_surfaces_read_persisted_settings_locale() {
        assert!(include_str!("taskbar_settings.rs").contains("persisted_settings_locale()"));
        for source in [
            include_str!("start.rs"),
            include_str!("notification_overflow.rs"),
            include_str!("system_control_context.rs"),
            include_str!("view.rs"),
        ] {
            assert!(
                source.contains("live_desktop_catalog"),
                "leftover surface must use live_desktop_catalog"
            );
        }
    }

    #[test]
    fn settings_model_changes_only_supported_fields_and_reconciles_revision() {
        let settings = TaskbarSettings::default();
        let mut model = TaskbarSettingsModel::new(settings.clone(), 7);
        assert_eq!(model.activate(TaskbarSettingId::Widgets), None);
        let Some(TaskbarSettingsEffect::Save {
            candidate,
            base_revision,
        }) = model.activate(TaskbarSettingId::Search)
        else {
            panic!("save effect")
        };
        assert_eq!(base_revision, 7);
        assert_eq!(candidate.search_mode, TaskbarSearchMode::Icon);
        assert_eq!(candidate.rows, settings.rows);
        assert_eq!(candidate.locked, settings.locked);
        model.apply_saved(candidate.clone(), 8);
        assert_eq!(model.settings(), &candidate);
        assert_eq!(model.revision(), 8);

        let Some(TaskbarSettingsEffect::Save {
            candidate: unlocked,
            base_revision: 8,
        }) = model.activate(TaskbarSettingId::Locked)
        else {
            panic!("lock save effect")
        };
        assert!(!unlocked.locked);
        assert_eq!(unlocked.rows, candidate.rows);

        model.apply_saved(unlocked, 9);
        let Some(TaskbarSettingsEffect::Save {
            candidate: auto_hidden,
            base_revision: 9,
        }) = model.activate(TaskbarSettingId::AutoHide)
        else {
            panic!("auto-hide save effect")
        };
        assert!(auto_hidden.auto_hide);
        assert!(!auto_hidden.locked);
        let authoritative_before_failure = model.settings().clone();
        let revision_before_failure = model.revision();
        model.reject("simulated atomic save failure");
        assert_eq!(model.settings(), &authoritative_before_failure);
        assert_eq!(model.revision(), revision_before_failure);
        assert_eq!(model.error(), Some("simulated atomic save failure"));
    }

    #[test]
    fn current_display_filter_is_optional_and_preserved_when_disabling_secondary_taskbars() {
        let mut model = TaskbarSettingsModel::new(TaskbarSettings::default(), 1);
        let row = model.rows().into_iter()
            .find(|row| row.id == TaskbarSettingId::WindowsOnCurrentMonitor).unwrap();
        assert_eq!(localized_row(&row, Catalog::new(AppLocale::ZhTw)).0, "只顯示此螢幕的視窗");
        let Some(TaskbarSettingsEffect::Save { candidate, base_revision: 1 }) =
            model.activate(TaskbarSettingId::WindowsOnCurrentMonitor)
        else {
            panic!("monitor filter save effect");
        };
        assert!(candidate.windows_on_current_monitor);
        model.apply_saved(candidate, 2);
        let Some(TaskbarSettingsEffect::Save { candidate, base_revision: 2 }) =
            model.activate(TaskbarSettingId::AllMonitors)
        else {
            panic!("all monitors save effect");
        };
        assert!(!candidate.all_monitors);
        assert!(candidate.windows_on_current_monitor);
        model.apply_saved(candidate, 3);
        assert_eq!(model.activate(TaskbarSettingId::WindowsOnCurrentMonitor), None);
    }

    #[test]
    fn preview_desktop_setting_preserves_other_settings_when_toggled() {
        let mut settings = SettingsV1::default();
        settings.taskbar.edge = TaskbarEdge::Top;
        let mut model = TaskbarSettingsModel::new(settings.taskbar.clone(), settings.revision);
        let id = TaskbarSettingId::KeepWindowsDesktopInPreview;
        let row = model.rows().into_iter().find(|row| row.id == id).unwrap();
        assert_eq!(localized_row(&row, Catalog::new(AppLocale::ZhTw)).0, "試用時保留 Windows 桌面");
        assert!(!settings.taskbar.keep_windows_desktop_in_preview);
        for enabled in [true, false] {
            model.activate(id).unwrap().apply_to(&mut settings).unwrap();
            assert_eq!(settings.taskbar.keep_windows_desktop_in_preview, enabled);
            assert_eq!(settings.taskbar.edge, TaskbarEdge::Top);
            model.apply_document(settings.clone());
        }
    }

    #[test]
    fn alignment_defaults_left_toggles_both_directions_and_describes_start() {
        let mut model = TaskbarSettingsModel::new(TaskbarSettings::default(), 12);
        assert_eq!(model.settings().alignment, TaskbarAlignment::Left);
        let row = model
            .rows()
            .into_iter()
            .find(|row| row.id == TaskbarSettingId::Alignment)
            .expect("alignment row");
        assert_eq!(row.value, "Left");
        assert_eq!(
            localized_row(&row, Catalog::new(AppLocale::En)).1,
            "Choose where taskbar buttons and Start appear"
        );
        assert_eq!(
            localized_row(&row, Catalog::new(AppLocale::ZhTw)).1,
            "選擇工作列按鈕與開始選單的顯示位置"
        );

        let Some(TaskbarSettingsEffect::Save {
            candidate: centered,
            base_revision: 12,
        }) = model.activate(TaskbarSettingId::Alignment)
        else {
            panic!("center alignment save effect")
        };
        assert_eq!(centered.alignment, TaskbarAlignment::Center);
        model.apply_saved(centered, 13);

        let Some(TaskbarSettingsEffect::Save {
            candidate: left,
            base_revision: 13,
        }) = model.activate(TaskbarSettingId::Alignment)
        else {
            panic!("left alignment save effect")
        };
        assert_eq!(left.alignment, TaskbarAlignment::Left);
    }

    #[test]
    fn unsupported_rows_explain_unavailability_and_never_mutate() {
        let model = TaskbarSettingsModel::new(TaskbarSettings::default(), 1);
        for id in [
            TaskbarSettingId::Widgets,
            TaskbarSettingId::PenMenu,
            TaskbarSettingId::TouchKeyboard,
        ] {
            let row = model.rows().into_iter().find(|row| row.id == id).unwrap();
            assert!(!row.enabled);
            assert!(row.unavailable_reason.is_some());
            assert_eq!(model.activate(id), None);
        }

        let auto_hide = model
            .rows()
            .into_iter()
            .find(|row| row.id == TaskbarSettingId::AutoHide)
            .unwrap();
        assert!(auto_hide.enabled);
        assert_eq!(auto_hide.value, "Off");
        assert_eq!(auto_hide.unavailable_reason, None);
    }

    #[test]
    fn start_categories_can_be_changed_from_taskbar_settings() {
        let mut model = TaskbarSettingsModel::new(TaskbarSettings::default(), 1);
        let Some(TaskbarSettingsEffect::Save {
            candidate,
            base_revision,
        }) = model.activate(TaskbarSettingId::StartCategories)
        else {
            panic!("expected a save effect");
        };
        assert_eq!(base_revision, 1);
        assert!(!candidate.start_categories);
        model.apply_saved(candidate, 2);
        assert_eq!(
            model
                .rows()
                .into_iter()
                .find(|row| row.id == TaskbarSettingId::StartCategories)
                .unwrap()
                .value,
            "Off"
        );
    }

    #[test]
    fn mouse_choices_are_all_offered_named_and_saved() {
        let mut model = TaskbarSettingsModel::new(TaskbarSettings::default(), 1);
        let zh = Catalog::new(AppLocale::ZhTw);
        let middle = TaskbarSettingId::MiddleClick;
        assert_eq!(
            middle.choices().into_iter().map(|choice| localized_choice(choice, zh)).collect::<Vec<_>>(),
            ["開啟新視窗", "切換到視窗", "最小化", "關閉視窗", "不做任何事"]
        );
        let Some(TaskbarSettingsEffect::Save { candidate, base_revision: 1 }) = model.choose(middle, 3) else {
            panic!("expected a save effect");
        };
        assert_eq!(candidate.tweaks.middle_click, TaskMiddleClick::Close);
        assert_eq!(model.choose(middle, 5), None);
        model.apply_saved(candidate, 2);

        // Skipping minimized windows only matters while the wheel switches windows.
        let skip = TaskbarSettingId::WheelSkipsMinimized;
        assert_eq!(model.activate(skip), None);
        let Some(TaskbarSettingsEffect::Save { candidate, .. }) = model.choose(TaskbarSettingId::Wheel, 1) else {
            panic!("expected a save effect");
        };
        model.apply_saved(candidate, 3);
        assert!(model.activate(skip).is_some());

        for row in model.rows().iter().filter(|row| row.section == TaskbarSettingsSection::Mouse) {
            let (title, _, value) = localized_row(row, zh);
            assert!(!title.starts_with("desktop-") && !value.starts_with("desktop-"), "{title} {value}");
        }
    }

    #[test]
    fn launcher_shortcut_is_saved_as_an_opt_in() {
        let mut model = TaskbarSettingsModel::new(TaskbarSettings::default(), 1);
        let Some(TaskbarSettingsEffect::Save {
            candidate,
            base_revision,
        }) = model.activate(TaskbarSettingId::LauncherShortcut)
        else {
            panic!("expected a save effect");
        };
        assert_eq!(base_revision, 1);
        assert!(candidate.launcher_shortcut_enabled);
        model.apply_saved(candidate, 2);
        assert_eq!(
            model
                .rows()
                .into_iter()
                .find(|row| row.id == TaskbarSettingId::LauncherShortcut)
                .unwrap()
                .value,
            "On"
        );
    }

    #[test]
    fn appearance_controls_cycle_and_save_only_their_fields() {
        let mut settings = SettingsV1::default();
        settings.revision = 9;
        settings.taskbar.rows = 3;
        settings.accessibility.reduce_motion = true;
        let original = settings.clone();
        let mut model = TaskbarSettingsModel::new(settings.taskbar.clone(), settings.revision);

        for (theme, label) in [
            (ThemePreference::Light, "淺色"),
            (ThemePreference::Dark, "深色"),
            (ThemePreference::System, "跟隨 Windows"),
        ] {
            let effect = model.activate(TaskbarSettingId::Theme).unwrap();
            let mut stale_target = settings.clone();
            stale_target.revision += 1;
            assert!(effect.clone().apply_to(&mut stale_target).is_err());
            assert_eq!(stale_target.theme, settings.theme);
            effect.apply_to(&mut settings).unwrap();
            assert_eq!(settings.theme, theme);
            settings.revision += 1;
            model.apply_document(settings.clone());
            let row = model.rows().into_iter().find(|row| row.id == TaskbarSettingId::Theme).unwrap();
            assert_eq!(localized_row(&row, Catalog::new(AppLocale::ZhTw)).2, label);
        }

        model.activate(TaskbarSettingId::HighContrast).unwrap().apply_to(&mut settings).unwrap();
        assert!(settings.accessibility.high_contrast);
        assert!(settings.accessibility.reduce_motion);
        assert_eq!(settings.taskbar, original.taskbar);
        assert_eq!(settings.theme, original.theme);
        model.apply_document(settings.clone());
        let id = TaskbarSettingId::ReduceMotion;
        let row = model.rows().into_iter().find(|row| row.id == id).unwrap();
        assert_eq!(localized_row(&row, Catalog::new(AppLocale::ZhTw)).0, "減少動態效果");
        for enabled in [false, true] {
            model.activate(id).unwrap().apply_to(&mut settings).unwrap();
            assert_eq!(settings.accessibility.reduce_motion, enabled);
            assert!(settings.accessibility.high_contrast);
            assert_eq!(settings.taskbar, original.taskbar);
            model.apply_document(settings.clone());
        }
    }

    #[test]
    fn geometry_source_contract_uses_windows11_dimensions_and_accessibility() {
        let source = include_str!("taskbar_settings.rs");
        for token in [
            ".w(px(16.))",
            ".h(px(32.))",
            ".rounded(px(8.))",
            ".shadow_lg()",
            "Role::Menu",
            "Role::Dialog",
            "Role::Alert",
            "Role::CheckBox",
            "aria_toggled",
            ".w_full()",
            ".h_full()",
            ".justify_center()",
            ".overflow_y_scroll()",
            ".focus_visible(move |style|",
        ] {
            assert!(source.contains(token), "missing {token}");
        }
    }

    #[test]
    fn responsive_layout_uses_compact_padding_and_bounded_centered_content() {
        let compact = TaskbarSettingsLayout::for_width(640.0);
        assert_eq!(compact.outer_padding, 16.0);
        assert_eq!(compact.content_width, 608.0);
        assert_eq!(compact.bottom_padding, 48.0);
        let normal = TaskbarSettingsLayout::for_width(1100.0);
        assert_eq!(normal.outer_padding, 32.0);
        assert_eq!(normal.content_width, 1000.0);
        let wide = TaskbarSettingsLayout::for_width(2200.0);
        assert_eq!(wide.content_width, 1000.0);
    }

    #[test]
    fn settings_scrollbar_geometry_is_bounded_and_handles_fit_without_division() {
        assert_eq!(taskbar_settings_scrollbar_geometry(860.0, 0.0, 0.0), None);
        assert_eq!(taskbar_settings_scrollbar_geometry(48.0, 200.0, 0.0), None);

        let top = taskbar_settings_scrollbar_geometry(860.0, 1_000.0, 0.0).unwrap();
        assert_eq!(top.progress, 0.0);
        assert_eq!(top.thumb_top, 0.0);
        assert!(top.thumb_height >= SETTINGS_SCROLLBAR_MIN_THUMB);
        assert!(top.thumb_height <= top.track_height);

        let middle = taskbar_settings_scrollbar_geometry(860.0, 1_000.0, -500.0).unwrap();
        assert!((middle.progress - 0.5).abs() < f32::EPSILON);
        assert!(middle.thumb_top > 0.0);
        assert!(middle.thumb_top < middle.track_height - middle.thumb_height);

        let bottom = taskbar_settings_scrollbar_geometry(860.0, 1_000.0, -2_000.0).unwrap();
        assert_eq!(bottom.progress, 1.0);
        assert_eq!(bottom.thumb_top, bottom.track_height - bottom.thumb_height);
        assert_eq!(taskbar_settings_offset_for_thumb(bottom, -100.0), 0.0);
        assert_eq!(
            taskbar_settings_offset_for_thumb(bottom, bottom.track_height * 2.0),
            -1_000.0
        );
    }

    #[test]
    fn settings_window_chrome_source_tracks_scroll_and_uses_shared_dismissal() {
        let source = include_str!("taskbar_settings.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "scroll: ScrollHandle",
            "scrollbar_drag_position: Option<Pixels>",
            ".track_scroll(&self.scroll)",
            "taskbar-settings-scrollbar",
            "taskbar-settings-scrollbar-thumb",
            "Role::ScrollBar",
            ".aria_min_numeric_value(0.0)",
            ".aria_max_numeric_value(100.0)",
            "taskbar-settings-close",
            "Role::Button",
            "taskbar-settings-fixed-overlay",
            "dismiss(window, cx)",
            ".scrollbar_width(px(12.0))",
            "taskbar_settings_offset_for_thumb",
        ] {
            assert!(production.contains(required), "missing {required}");
        }
        assert!(!production.contains("TitlebarOptions"));
    }

    #[test]
    fn settings_tokens_keep_geometry_stable_and_high_contrast_explicit() {
        let light = TaskbarSettingsTokens::for_theme(false, false);
        let dark = TaskbarSettingsTokens::for_theme(true, false);
        let contrast = TaskbarSettingsTokens::for_theme(false, true);
        for value in [light, dark, contrast] {
            assert_eq!(value.card_radius, 8);
            assert_eq!(value.section_height, 64);
            assert_eq!(value.row_height, 56);
        }
        assert_ne!(light.background, dark.background);
        assert_eq!(contrast.border, 0xffffff);
        assert_eq!(contrast.focus, 0xffff00);
        assert_eq!(contrast.switch_on, 0xffff00);
    }
}
