use std::collections::BTreeMap;
use std::fmt;

use explorer_i18n::AppLocale;

use crate::json::{self, Value};

pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExecutionPreference {
    #[default]
    Preview,
    Shell,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeMode {
    Preview,
    Shell,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WallpaperMode {
    #[default]
    Fill,
    Fit,
    Stretch,
    Center,
    Tile,
    Span,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WallpaperSettings {
    pub source: Option<String>,
    pub mode: WallpaperMode,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopPosition {
    pub monitor_id: String,
    pub item_id: String,
    pub logical_x: i32,
    pub logical_y: i32,
    pub layout_revision: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DesktopSortKey {
    #[default]
    Name,
    Kind,
    Size,
    Modified,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DesktopSortDirection {
    #[default]
    Ascending,
    Descending,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DesktopSettings {
    pub sort_key: DesktopSortKey,
    pub sort_direction: DesktopSortDirection,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TaskbarSearchMode {
    #[default]
    Hidden,
    Icon,
    Box,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TaskbarAlignment {
    #[default]
    Left,
    Center,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TaskbarEdge {
    #[default]
    Bottom,
    Top,
}

impl TaskbarEdge {
    pub const fn from_top(top: bool) -> Self {
        if top { Self::Top } else { Self::Bottom }
    }
}

/// A named choice stored as text. Unknown text falls back to the default choice, which is
/// always the first one.
macro_rules! taskbar_choice {
    ($(#[$meta:meta])* $name:ident { $first:ident = $first_text:literal, $($other:ident = $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        pub enum $name {
            #[default]
            $first,
            $($other,)+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[Self::$first, $(Self::$other,)+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    Self::$first => $first_text,
                    $(Self::$other => $text,)+
                }
            }

            fn take(object: &mut BTreeMap<String, Value>, key: &str) -> Self {
                take_string(object, key)
                    .and_then(|text| Self::ALL.iter().copied().find(|choice| choice.as_str() == text))
                    .unwrap_or_default()
            }
        }
    };
}

taskbar_choice! {
    /// What a middle click on a task button does.
    TaskMiddleClick {
        NewInstance = "new_instance",
        Activate = "activate",
        Minimize = "minimize",
        Close = "close",
        Nothing = "nothing",
    }
}
taskbar_choice! {
    /// What a right click on a task button opens. Shift opens the other one.
    TaskRightClick {
        JumpList = "jump_list",
        WindowMenu = "window_menu",
    }
}
taskbar_choice! {
    /// What a left click on a button that stands for several windows does.
    TaskGroupClick {
        Previews = "previews",
        Cycle = "cycle",
        LastWindow = "last_window",
    }
}
taskbar_choice! {
    /// What the mouse wheel does over the task buttons.
    TaskbarWheel {
        Nothing = "nothing",
        SwitchWindows = "switch_windows",
        MinimizeRestore = "minimize_restore",
        Volume = "volume",
    }
}
taskbar_choice! {
    /// What a click on the empty part of the taskbar does.
    EmptyAreaAction {
        Nothing = "nothing",
        ShowDesktop = "show_desktop",
        TaskView = "task_view",
        Start = "start",
        TaskManager = "task_manager",
        ToggleMute = "toggle_mute",
        ToggleAutoHide = "toggle_auto_hide",
    }
}

/// Mouse behavior and small display choices, modelled on what 7+ Taskbar Tweaker offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaskbarTweaks {
    pub middle_click: TaskMiddleClick,
    pub right_click: TaskRightClick,
    pub group_click: TaskGroupClick,
    pub pinned_double_click: bool,
    pub wheel: TaskbarWheel,
    pub wheel_skips_minimized: bool,
    pub empty_double_click: EmptyAreaAction,
    pub empty_middle_click: EmptyAreaAction,
    pub show_start_button: bool,
    pub show_desktop_corner: bool,
    pub clock_seconds: bool,
}

impl Default for TaskbarTweaks {
    fn default() -> Self {
        Self {
            middle_click: TaskMiddleClick::default(),
            right_click: TaskRightClick::default(),
            group_click: TaskGroupClick::default(),
            pinned_double_click: false,
            wheel: TaskbarWheel::default(),
            wheel_skips_minimized: false,
            empty_double_click: EmptyAreaAction::default(),
            empty_middle_click: EmptyAreaAction::default(),
            show_start_button: true,
            show_desktop_corner: true,
            clock_seconds: true,
        }
    }
}

impl TaskbarTweaks {
    fn take(object: &mut BTreeMap<String, Value>) -> Self {
        let defaults = Self::default();
        Self {
            middle_click: TaskMiddleClick::take(object, "middle_click"),
            right_click: TaskRightClick::take(object, "right_click"),
            group_click: TaskGroupClick::take(object, "group_click"),
            pinned_double_click: take_bool(object, "pinned_double_click")
                .unwrap_or(defaults.pinned_double_click),
            wheel: TaskbarWheel::take(object, "wheel"),
            wheel_skips_minimized: take_bool(object, "wheel_skips_minimized")
                .unwrap_or(defaults.wheel_skips_minimized),
            empty_double_click: EmptyAreaAction::take(object, "empty_double_click"),
            empty_middle_click: EmptyAreaAction::take(object, "empty_middle_click"),
            show_start_button: take_bool(object, "show_start_button")
                .unwrap_or(defaults.show_start_button),
            show_desktop_corner: take_bool(object, "show_desktop_corner")
                .unwrap_or(defaults.show_desktop_corner),
            clock_seconds: take_bool(object, "clock_seconds").unwrap_or(defaults.clock_seconds),
        }
    }

    fn encode(&self) -> Value {
        let text = |value: &str| Value::String(value.into());
        Value::Object(BTreeMap::from([
            ("middle_click".into(), text(self.middle_click.as_str())),
            ("right_click".into(), text(self.right_click.as_str())),
            ("group_click".into(), text(self.group_click.as_str())),
            ("pinned_double_click".into(), Value::Bool(self.pinned_double_click)),
            ("wheel".into(), text(self.wheel.as_str())),
            ("wheel_skips_minimized".into(), Value::Bool(self.wheel_skips_minimized)),
            ("empty_double_click".into(), text(self.empty_double_click.as_str())),
            ("empty_middle_click".into(), text(self.empty_middle_click.as_str())),
            ("show_start_button".into(), Value::Bool(self.show_start_button)),
            ("show_desktop_corner".into(), Value::Bool(self.show_desktop_corner)),
            ("clock_seconds".into(), Value::Bool(self.clock_seconds)),
        ]))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskbarSettings {
    pub rows: u8,
    pub locked: bool,
    pub auto_hide: bool,
    pub pins: Vec<String>,
    pub combine_groups: bool,
    pub show_labels: bool,
    pub previews_enabled: bool,
    pub all_monitors: bool,
    pub windows_on_current_monitor: bool,
    pub search_mode: TaskbarSearchMode,
    pub launcher_shortcut_enabled: bool,
    pub keep_windows_desktop_in_preview: bool,
    pub show_task_view: bool,
    pub start_categories: bool,
    pub alignment: TaskbarAlignment,
    pub edge: TaskbarEdge,
    pub tweaks: TaskbarTweaks,
}

impl Default for TaskbarSettings {
    fn default() -> Self {
        Self {
            rows: 2,
            locked: true,
            auto_hide: false,
            pins: Vec::new(),
            combine_groups: false,
            show_labels: true,
            previews_enabled: true,
            all_monitors: true,
            windows_on_current_monitor: false,
            search_mode: TaskbarSearchMode::Hidden,
            launcher_shortcut_enabled: false,
            keep_windows_desktop_in_preview: false,
            show_task_view: true,
            start_categories: true,
            alignment: TaskbarAlignment::Left,
            edge: TaskbarEdge::Bottom,
            tweaks: TaskbarTweaks::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StartSettings {
    pub initialized: bool,
    pub pinned_ids: Vec<String>,
    pub recent_ids: Vec<String>,
    pub width_dip: Option<u16>,
    pub height_dip: Option<u16>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessibilitySettings {
    pub reduce_motion: bool,
    pub high_contrast: bool,
    pub text_scale_percent: u16,
}

impl Default for AccessibilitySettings {
    fn default() -> Self {
        Self {
            reduce_motion: false,
            high_contrast: false,
            text_scale_percent: 100,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsV1 {
    pub schema_version: u32,
    pub revision: u64,
    pub execution_preference: ExecutionPreference,
    pub taskbar: TaskbarSettings,
    pub start: StartSettings,
    pub wallpaper: WallpaperSettings,
    pub desktop: DesktopSettings,
    pub desktop_positions: Vec<DesktopPosition>,
    pub monitor_mapping: BTreeMap<String, String>,
    pub superexplorer_path: Option<String>,
    /// Explicit UI locale. `None` means follow the Windows display language.
    pub locale: Option<AppLocale>,
    pub theme: ThemePreference,
    pub accessibility: AccessibilitySettings,
    extensions: BTreeMap<String, Value>,
}

impl Default for SettingsV1 {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            revision: 0,
            execution_preference: ExecutionPreference::Preview,
            taskbar: TaskbarSettings::default(),
            start: StartSettings::default(),
            wallpaper: WallpaperSettings::default(),
            desktop: DesktopSettings::default(),
            desktop_positions: Vec::new(),
            monitor_mapping: BTreeMap::new(),
            superexplorer_path: None,
            locale: None,
            theme: ThemePreference::System,
            accessibility: AccessibilitySettings::default(),
            extensions: BTreeMap::new(),
        }
    }
}

impl SettingsV1 {
    pub fn effective_mode(&self, explicit_shell_opt_in: bool) -> RuntimeMode {
        if self.execution_preference == ExecutionPreference::Shell && explicit_shell_opt_in {
            RuntimeMode::Shell
        } else {
            RuntimeMode::Preview
        }
    }

    pub fn encode(&self) -> String {
        json::stringify(&self.to_value())
    }

    pub fn decode(input: &str) -> Result<DecodeOutcome, SettingsError> {
        let value = json::parse(input).map_err(SettingsError::MalformedJson)?;
        Self::from_value(value)
    }

    fn from_value(value: Value) -> Result<DecodeOutcome, SettingsError> {
        let Value::Object(mut object) = value else {
            return Err(SettingsError::InvalidStructure("root must be an object"));
        };
        let version = take_u64(&mut object, "schema_version").unwrap_or(0);
        if version > u64::from(SETTINGS_SCHEMA_VERSION) {
            return Err(SettingsError::UnsupportedFutureVersion(version));
        }
        let mut settings = SettingsV1::default();
        let mut corrections = Vec::new();
        settings.revision = take_u64(&mut object, "revision").unwrap_or(0);
        settings.execution_preference = take_string(&mut object, "execution_preference")
            .and_then(|value| match value.as_str() {
                "preview" => Some(ExecutionPreference::Preview),
                "shell" => Some(ExecutionPreference::Shell),
                _ => None,
            })
            .unwrap_or_default();
        if let Some(Value::Object(mut taskbar)) = object.remove("taskbar") {
            let rows = take_u64(&mut taskbar, "rows").unwrap_or(2);
            if (1..=3).contains(&rows) {
                settings.taskbar.rows = rows as u8;
            } else {
                corrections.push(SettingsCorrection::TaskbarRows);
            }
            settings.taskbar.locked = take_bool(&mut taskbar, "locked").unwrap_or(true);
            settings.taskbar.auto_hide = take_bool(&mut taskbar, "auto_hide").unwrap_or(false);
            settings.taskbar.pins = take_string_array(&mut taskbar, "pins").unwrap_or_default();
            settings.taskbar.combine_groups =
                take_bool(&mut taskbar, "combine_groups").unwrap_or(false);
            settings.taskbar.show_labels = take_bool(&mut taskbar, "show_labels").unwrap_or(true);
            settings.taskbar.previews_enabled =
                take_bool(&mut taskbar, "previews_enabled").unwrap_or(true);
            settings.taskbar.all_monitors = take_bool(&mut taskbar, "all_monitors").unwrap_or(true);
            settings.taskbar.edge = TaskbarEdge::from_top(
                take_string(&mut taskbar, "edge").as_deref() == Some("top"),
            );
            settings.taskbar.windows_on_current_monitor =
                take_bool(&mut taskbar, "windows_on_current_monitor").unwrap_or(false);
            settings.taskbar.search_mode = take_string(&mut taskbar, "search_mode")
                .and_then(|value| match value.as_str() {
                    "hidden" => Some(TaskbarSearchMode::Hidden),
                    "icon" => Some(TaskbarSearchMode::Icon),
                    "box" => Some(TaskbarSearchMode::Box),
                    _ => None,
                })
                .unwrap_or_default();
            settings.taskbar.show_task_view =
                take_bool(&mut taskbar, "show_task_view").unwrap_or(true);
            settings.taskbar.start_categories =
                take_bool(&mut taskbar, "start_categories").unwrap_or(true);
            settings.taskbar.launcher_shortcut_enabled =
                take_bool(&mut taskbar, "launcher_shortcut_enabled").unwrap_or(false);
            settings.taskbar.keep_windows_desktop_in_preview =
                take_bool(&mut taskbar, "keep_windows_desktop_in_preview").unwrap_or(false);
            settings.taskbar.alignment = take_string(&mut taskbar, "alignment")
                .and_then(|value| match value.as_str() {
                    "left" => Some(TaskbarAlignment::Left),
                    "center" => Some(TaskbarAlignment::Center),
                    _ => None,
                })
                .unwrap_or_default();
            if let Some(Value::Object(mut tweaks)) = taskbar.remove("tweaks") {
                settings.taskbar.tweaks = TaskbarTweaks::take(&mut tweaks);
            }
        }
        if let Some(Value::Object(mut start)) = object.remove("start") {
            settings.start.initialized = take_bool(&mut start, "initialized").unwrap_or(false);
            settings.start.pinned_ids =
                take_string_array(&mut start, "pinned_ids").unwrap_or_default();
            settings.start.recent_ids =
                take_string_array(&mut start, "recent_ids").unwrap_or_default();
            settings.start.width_dip = take_u64(&mut start, "width_dip")
                .and_then(|value| u16::try_from(value).ok())
                .filter(|value| *value > 0);
            settings.start.height_dip = take_u64(&mut start, "height_dip")
                .and_then(|value| u16::try_from(value).ok())
                .filter(|value| *value > 0);
        }
        if let Some(Value::Object(mut wallpaper)) = object.remove("wallpaper") {
            settings.wallpaper.source = take_optional_string(&mut wallpaper, "source");
            settings.wallpaper.mode = take_string(&mut wallpaper, "mode")
                .and_then(|value| wallpaper_mode(&value))
                .unwrap_or_default();
        }
        if let Some(Value::Object(mut desktop)) = object.remove("desktop") {
            settings.desktop.sort_key = take_string(&mut desktop, "sort_key")
                .and_then(|value| match value.as_str() {
                    "name" => Some(DesktopSortKey::Name),
                    "kind" => Some(DesktopSortKey::Kind),
                    "size" => Some(DesktopSortKey::Size),
                    "modified" => Some(DesktopSortKey::Modified),
                    _ => None,
                })
                .unwrap_or_default();
            settings.desktop.sort_direction = take_string(&mut desktop, "sort_direction")
                .and_then(|value| match value.as_str() {
                    "ascending" => Some(DesktopSortDirection::Ascending),
                    "descending" => Some(DesktopSortDirection::Descending),
                    _ => None,
                })
                .unwrap_or_default();
        }
        settings.desktop_positions = object
            .remove("desktop_positions")
            .and_then(positions)
            .unwrap_or_default();
        settings.monitor_mapping = object
            .remove("monitor_mapping")
            .and_then(string_map)
            .unwrap_or_default();
        settings.superexplorer_path = take_optional_string(&mut object, "superexplorer_path");
        settings.locale = match object.remove("locale") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => AppLocale::from_bcp47(&value),
            Some(_) => None,
        };
        settings.theme = take_string(&mut object, "theme")
            .and_then(|value| match value.as_str() {
                "system" => Some(ThemePreference::System),
                "light" => Some(ThemePreference::Light),
                "dark" => Some(ThemePreference::Dark),
                _ => None,
            })
            .unwrap_or_default();
        if let Some(Value::Object(mut accessibility)) = object.remove("accessibility") {
            settings.accessibility.reduce_motion =
                take_bool(&mut accessibility, "reduce_motion").unwrap_or(false);
            settings.accessibility.high_contrast =
                take_bool(&mut accessibility, "high_contrast").unwrap_or(false);
            let scale = take_u64(&mut accessibility, "text_scale_percent").unwrap_or(100);
            if (100..=225).contains(&scale) {
                settings.accessibility.text_scale_percent = scale as u16;
            } else {
                corrections.push(SettingsCorrection::TextScale);
            }
        }
        settings.extensions = object;
        if version == 0 {
            corrections.push(SettingsCorrection::MigratedV0);
        }
        settings.schema_version = SETTINGS_SCHEMA_VERSION;
        Ok(DecodeOutcome {
            settings,
            corrections,
        })
    }

    fn to_value(&self) -> Value {
        let mut root = self.extensions.clone();
        root.insert(
            "schema_version".into(),
            Value::Number(i64::from(self.schema_version)),
        );
        root.insert("revision".into(), Value::Number(self.revision as i64));
        root.insert(
            "execution_preference".into(),
            Value::String(
                match self.execution_preference {
                    ExecutionPreference::Preview => "preview",
                    ExecutionPreference::Shell => "shell",
                }
                .into(),
            ),
        );
        root.insert(
            "taskbar".into(),
            Value::Object(BTreeMap::from([
                (
                    "pins".into(),
                    Value::Array(
                        self.taskbar
                            .pins
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                ),
                ("rows".into(), Value::Number(i64::from(self.taskbar.rows))),
                ("locked".into(), Value::Bool(self.taskbar.locked)),
                ("auto_hide".into(), Value::Bool(self.taskbar.auto_hide)),
                (
                    "edge".into(),
                    Value::String(match self.taskbar.edge {
                        TaskbarEdge::Top => "top",
                        TaskbarEdge::Bottom => "bottom",
                    }.into()),
                ),
                (
                    "combine_groups".into(),
                    Value::Bool(self.taskbar.combine_groups),
                ),
                ("show_labels".into(), Value::Bool(self.taskbar.show_labels)),
                (
                    "previews_enabled".into(),
                    Value::Bool(self.taskbar.previews_enabled),
                ),
                (
                    "all_monitors".into(),
                    Value::Bool(self.taskbar.all_monitors),
                ),
                (
                    "windows_on_current_monitor".into(),
                    Value::Bool(self.taskbar.windows_on_current_monitor),
                ),
                (
                    "search_mode".into(),
                    Value::String(
                        match self.taskbar.search_mode {
                            TaskbarSearchMode::Hidden => "hidden",
                            TaskbarSearchMode::Icon => "icon",
                            TaskbarSearchMode::Box => "box",
                        }
                        .into(),
                    ),
                ),
                (
                    "show_task_view".into(),
                    Value::Bool(self.taskbar.show_task_view),
                ),
                (
                    "start_categories".into(),
                    Value::Bool(self.taskbar.start_categories),
                ),
                (
                    "launcher_shortcut_enabled".into(),
                    Value::Bool(self.taskbar.launcher_shortcut_enabled),
                ),
                (
                    "keep_windows_desktop_in_preview".into(),
                    Value::Bool(self.taskbar.keep_windows_desktop_in_preview),
                ),
                (
                    "alignment".into(),
                    Value::String(
                        match self.taskbar.alignment {
                            TaskbarAlignment::Left => "left",
                            TaskbarAlignment::Center => "center",
                        }
                        .into(),
                    ),
                ),
                ("tweaks".into(), self.taskbar.tweaks.encode()),
            ])),
        );
        root.insert(
            "start".into(),
            Value::Object(BTreeMap::from([
                ("initialized".into(), Value::Bool(self.start.initialized)),
                (
                    "pinned_ids".into(),
                    Value::Array(
                        self.start
                            .pinned_ids
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                ),
                (
                    "recent_ids".into(),
                    Value::Array(
                        self.start
                            .recent_ids
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                ),
                (
                    "width_dip".into(),
                    self.start
                        .width_dip
                        .map(|value| Value::Number(i64::from(value)))
                        .unwrap_or(Value::Null),
                ),
                (
                    "height_dip".into(),
                    self.start
                        .height_dip
                        .map(|value| Value::Number(i64::from(value)))
                        .unwrap_or(Value::Null),
                ),
            ])),
        );
        root.insert(
            "wallpaper".into(),
            Value::Object(BTreeMap::from([
                (
                    "mode".into(),
                    Value::String(wallpaper_mode_name(self.wallpaper.mode).into()),
                ),
                (
                    "source".into(),
                    self.wallpaper
                        .source
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                ),
            ])),
        );
        root.insert(
            "desktop_positions".into(),
            Value::Array(self.desktop_positions.iter().map(position_value).collect()),
        );
        root.insert(
            "desktop".into(),
            Value::Object(BTreeMap::from([
                (
                    "sort_key".into(),
                    Value::String(
                        match self.desktop.sort_key {
                            DesktopSortKey::Name => "name",
                            DesktopSortKey::Kind => "kind",
                            DesktopSortKey::Size => "size",
                            DesktopSortKey::Modified => "modified",
                        }
                        .into(),
                    ),
                ),
                (
                    "sort_direction".into(),
                    Value::String(
                        match self.desktop.sort_direction {
                            DesktopSortDirection::Ascending => "ascending",
                            DesktopSortDirection::Descending => "descending",
                        }
                        .into(),
                    ),
                ),
            ])),
        );
        root.insert(
            "monitor_mapping".into(),
            Value::Object(
                self.monitor_mapping
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                    .collect(),
            ),
        );
        root.insert(
            "superexplorer_path".into(),
            self.superexplorer_path
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        root.insert(
            "locale".into(),
            self.locale
                .map(|locale| Value::String(locale.bcp47().to_owned()))
                .unwrap_or(Value::Null),
        );
        root.insert(
            "theme".into(),
            Value::String(
                match self.theme {
                    ThemePreference::System => "system",
                    ThemePreference::Light => "light",
                    ThemePreference::Dark => "dark",
                }
                .into(),
            ),
        );
        root.insert(
            "accessibility".into(),
            Value::Object(BTreeMap::from([
                (
                    "high_contrast".into(),
                    Value::Bool(self.accessibility.high_contrast),
                ),
                (
                    "reduce_motion".into(),
                    Value::Bool(self.accessibility.reduce_motion),
                ),
                (
                    "text_scale_percent".into(),
                    Value::Number(i64::from(self.accessibility.text_scale_percent)),
                ),
            ])),
        );
        Value::Object(root)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodeOutcome {
    pub settings: SettingsV1,
    pub corrections: Vec<SettingsCorrection>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsCorrection {
    TaskbarRows,
    TextScale,
    MigratedV0,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsError {
    MalformedJson(String),
    InvalidStructure(&'static str),
    UnsupportedFutureVersion(u64),
}

impl fmt::Display for SettingsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedJson(error) => write!(formatter, "malformed JSON: {error}"),
            Self::InvalidStructure(error) => formatter.write_str(error),
            Self::UnsupportedFutureVersion(version) => {
                write!(formatter, "unsupported settings version {version}")
            }
        }
    }
}

impl std::error::Error for SettingsError {}

fn take_u64(object: &mut BTreeMap<String, Value>, key: &str) -> Option<u64> {
    match object.remove(key)? {
        Value::Number(value) => u64::try_from(value).ok(),
        _ => None,
    }
}
fn take_bool(object: &mut BTreeMap<String, Value>, key: &str) -> Option<bool> {
    match object.remove(key)? {
        Value::Bool(value) => Some(value),
        _ => None,
    }
}
fn take_string(object: &mut BTreeMap<String, Value>, key: &str) -> Option<String> {
    match object.remove(key)? {
        Value::String(value) => Some(value),
        _ => None,
    }
}
fn take_optional_string(object: &mut BTreeMap<String, Value>, key: &str) -> Option<String> {
    match object.remove(key)? {
        Value::String(value) => Some(value),
        Value::Null => None,
        _ => None,
    }
}
fn take_string_array(object: &mut BTreeMap<String, Value>, key: &str) -> Option<Vec<String>> {
    match object.remove(key)? {
        Value::Array(values) => values
            .into_iter()
            .map(|value| match value {
                Value::String(value) => Some(value),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}
fn string_map(value: Value) -> Option<BTreeMap<String, String>> {
    match value {
        Value::Object(values) => values
            .into_iter()
            .map(|(key, value)| match value {
                Value::String(value) => Some((key, value)),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

fn positions(value: Value) -> Option<Vec<DesktopPosition>> {
    let Value::Array(values) = value else {
        return None;
    };
    values
        .into_iter()
        .map(|value| {
            let Value::Object(mut object) = value else {
                return None;
            };
            Some(DesktopPosition {
                monitor_id: take_string(&mut object, "monitor_id")?,
                item_id: take_string(&mut object, "item_id")?,
                logical_x: i32::try_from(take_i64(&mut object, "logical_x")?).ok()?,
                logical_y: i32::try_from(take_i64(&mut object, "logical_y")?).ok()?,
                layout_revision: take_u64(&mut object, "layout_revision")?,
            })
        })
        .collect()
}

fn take_i64(object: &mut BTreeMap<String, Value>, key: &str) -> Option<i64> {
    match object.remove(key)? {
        Value::Number(value) => Some(value),
        _ => None,
    }
}
fn position_value(position: &DesktopPosition) -> Value {
    Value::Object(BTreeMap::from([
        ("item_id".into(), Value::String(position.item_id.clone())),
        (
            "layout_revision".into(),
            Value::Number(position.layout_revision as i64),
        ),
        (
            "logical_x".into(),
            Value::Number(i64::from(position.logical_x)),
        ),
        (
            "logical_y".into(),
            Value::Number(i64::from(position.logical_y)),
        ),
        (
            "monitor_id".into(),
            Value::String(position.monitor_id.clone()),
        ),
    ]))
}
fn wallpaper_mode(value: &str) -> Option<WallpaperMode> {
    match value {
        "fill" => Some(WallpaperMode::Fill),
        "fit" => Some(WallpaperMode::Fit),
        "stretch" => Some(WallpaperMode::Stretch),
        "center" => Some(WallpaperMode::Center),
        "tile" => Some(WallpaperMode::Tile),
        "span" => Some(WallpaperMode::Span),
        _ => None,
    }
}
fn wallpaper_mode_name(value: WallpaperMode) -> &'static str {
    match value {
        WallpaperMode::Fill => "fill",
        WallpaperMode::Fit => "fit",
        WallpaperMode::Stretch => "stretch",
        WallpaperMode::Center => "center",
        WallpaperMode::Tile => "tile",
        WallpaperMode::Span => "span",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taskbar_labels_default_to_readable_and_preserve_explicit_false() {
        let defaults = TaskbarSettings::default();
        assert!(defaults.show_labels);
        assert!(!defaults.combine_groups);

        let partial =
            SettingsV1::decode(r#"{"schema_version":1,"taskbar":{"rows":2,"pins":[]}}"#).unwrap();
        assert!(partial.settings.taskbar.show_labels);
        assert!(!partial.settings.taskbar.combine_groups);
        assert!(!partial.settings.taskbar.windows_on_current_monitor);

        let explicit_false = SettingsV1::decode(
            r#"{"schema_version":1,"taskbar":{"rows":2,"pins":[],"show_labels":false}}"#,
        )
        .unwrap();
        assert!(!explicit_false.settings.taskbar.show_labels);
        let round_trip = SettingsV1::decode(&explicit_false.settings.encode()).unwrap();
        assert!(!round_trip.settings.taskbar.show_labels);

        let explicit_grouping = SettingsV1::decode(
            r#"{"schema_version":1,"taskbar":{"rows":2,"pins":[],"combine_groups":true}}"#,
        )
        .unwrap();
        assert!(explicit_grouping.settings.taskbar.combine_groups);
        assert!(
            SettingsV1::decode(&explicit_grouping.settings.encode())
                .unwrap()
                .settings
                .taskbar
                .combine_groups
        );
    }

    #[test]
    fn taskbar_tweaks_default_to_windows_behavior_and_round_trip() {
        let defaults = SettingsV1::decode(r#"{"schema_version":1,"taskbar":{"rows":2}}"#)
            .unwrap()
            .settings;
        assert_eq!(defaults.taskbar.tweaks, TaskbarTweaks::default());

        let partial = SettingsV1::decode(
            r#"{"schema_version":1,"taskbar":{"tweaks":{"middle_click":"close","wheel":"warp","clock_seconds":false}}}"#,
        )
        .unwrap()
        .settings;
        assert_eq!(partial.taskbar.tweaks.middle_click, TaskMiddleClick::Close);
        assert_eq!(partial.taskbar.tweaks.wheel, TaskbarWheel::Nothing);
        assert!(!partial.taskbar.tweaks.clock_seconds);
        assert!(partial.taskbar.tweaks.show_start_button);

        let mut settings = SettingsV1::default();
        settings.taskbar.tweaks = TaskbarTweaks {
            middle_click: TaskMiddleClick::Minimize,
            right_click: TaskRightClick::WindowMenu,
            group_click: TaskGroupClick::LastWindow,
            pinned_double_click: true,
            wheel: TaskbarWheel::SwitchWindows,
            wheel_skips_minimized: true,
            empty_double_click: EmptyAreaAction::TaskManager,
            empty_middle_click: EmptyAreaAction::ToggleMute,
            show_start_button: false,
            show_desktop_corner: false,
            clock_seconds: false,
        };
        let restored = SettingsV1::decode(&settings.encode()).unwrap().settings;
        assert_eq!(restored.taskbar, settings.taskbar);
    }

    #[test]
    fn taskbar_monitor_filter_round_trips_even_with_only_the_primary_taskbar() {
        let settings = SettingsV1::decode(
            r#"{"schema_version":1,"taskbar":{"all_monitors":false,"windows_on_current_monitor":true}}"#,
        ).unwrap().settings;
        assert!(!settings.taskbar.all_monitors);
        assert!(settings.taskbar.windows_on_current_monitor);
        let restored = SettingsV1::decode(&settings.encode()).unwrap().settings;
        assert_eq!(restored.taskbar, settings.taskbar);
    }

    #[test]
    fn taskbar_context_fields_default_round_trip_and_isolate_invalid_enums() {
        let defaults =
            SettingsV1::decode(r#"{"schema_version":1,"taskbar":{"rows":2,"show_labels":false}}"#)
                .unwrap()
                .settings;
        assert_eq!(defaults.taskbar.search_mode, TaskbarSearchMode::Hidden);
        assert!(!defaults.taskbar.launcher_shortcut_enabled);
        assert!(!defaults.taskbar.keep_windows_desktop_in_preview);
        assert!(defaults.taskbar.show_task_view);
        assert_eq!(defaults.taskbar.alignment, TaskbarAlignment::Left);
        assert!(!defaults.taskbar.show_labels);
        assert!(defaults.taskbar.locked);
        assert!(!defaults.taskbar.auto_hide);
        assert_eq!(defaults.taskbar.edge, TaskbarEdge::Bottom);

        let configured = SettingsV1::decode(
            r#"{"schema_version":1,"taskbar":{"rows":3,"locked":false,"auto_hide":true,"edge":"top","search_mode":"box","launcher_shortcut_enabled":true,"keep_windows_desktop_in_preview":true,"show_task_view":false,"alignment":"center","combine_groups":true}}"#,
        )
        .unwrap()
        .settings;
        assert_eq!(configured.taskbar.search_mode, TaskbarSearchMode::Box);
        assert!(configured.taskbar.launcher_shortcut_enabled);
        assert!(configured.taskbar.keep_windows_desktop_in_preview);
        assert!(!configured.taskbar.show_task_view);
        assert_eq!(configured.taskbar.alignment, TaskbarAlignment::Center);
        assert!(!configured.taskbar.locked);
        assert!(configured.taskbar.auto_hide);
        assert_eq!(configured.taskbar.edge, TaskbarEdge::Top);
        assert_eq!(
            SettingsV1::decode(&configured.encode()).unwrap().settings,
            configured
        );

        let invalid = SettingsV1::decode(
            r#"{"schema_version":1,"taskbar":{"rows":1,"auto_hide":"future","search_mode":"future","show_task_view":false,"alignment":"diagonal","previews_enabled":false}}"#,
        )
        .unwrap()
        .settings;
        assert_eq!(invalid.taskbar.search_mode, TaskbarSearchMode::Hidden);
        assert_eq!(invalid.taskbar.alignment, TaskbarAlignment::Left);
        assert!(!invalid.taskbar.show_task_view);
        assert!(!invalid.taskbar.previews_enabled);
        assert_eq!(invalid.taskbar.rows, 1);
        assert!(invalid.taskbar.locked);
        assert!(!invalid.taskbar.auto_hide);
    }

    #[test]
    fn full_v1_round_trip_preserves_every_field_and_unknown_top_level() {
        let input = r#"{"accessibility":{"high_contrast":true,"reduce_motion":true,"text_scale_percent":150},"desktop_positions":[{"item_id":"item","layout_revision":3,"logical_x":-4,"logical_y":8,"monitor_id":"monitor"}],"execution_preference":"shell","future":{"kept":true},"monitor_mapping":{"old":"new"},"revision":9,"schema_version":1,"start":{"initialized":true,"pinned_ids":["app:a"],"recent_ids":["app:b"]},"superexplorer_path":"C:\\SuperExplorer.exe","taskbar":{"pins":["app"],"rows":3},"theme":"dark","wallpaper":{"mode":"span","source":"wall.jpg"}}"#;
        let decoded = SettingsV1::decode(input).unwrap();
        assert!(decoded.corrections.is_empty());
        assert_eq!(
            SettingsV1::decode(&decoded.settings.encode())
                .unwrap()
                .settings,
            decoded.settings
        );
        assert!(decoded.settings.encode().contains("\"future\""));
        assert_eq!(decoded.settings.start.pinned_ids, vec!["app:a"]);
        assert_eq!(decoded.settings.start.recent_ids, vec!["app:b"]);
        assert!(decoded.settings.start.initialized);
    }

    #[test]
    fn start_dimensions_are_optional_bounded_and_round_trip() {
        let legacy = SettingsV1::decode(
            r#"{"schema_version":1,"start":{"initialized":true,"pinned_ids":[],"recent_ids":[]}}"#,
        )
        .unwrap()
        .settings;
        assert_eq!(legacy.start.width_dip, None);
        assert_eq!(legacy.start.height_dip, None);
        assert!(legacy.encode().contains("\"width_dip\":null"));

        let configured = SettingsV1::decode(
            r#"{"schema_version":1,"future":{"kept":true},"start":{"width_dip":812,"height_dip":634}}"#,
        )
        .unwrap()
        .settings;
        assert_eq!(configured.start.width_dip, Some(812));
        assert_eq!(configured.start.height_dip, Some(634));
        let encoded = configured.encode();
        assert!(encoded.contains("\"future\""));
        assert_eq!(SettingsV1::decode(&encoded).unwrap().settings, configured);

        for invalid in [
            r#"{"schema_version":1,"start":{"width_dip":0,"height_dip":-1}}"#,
            r#"{"schema_version":1,"start":{"width_dip":70000,"height_dip":"large"}}"#,
        ] {
            let settings = SettingsV1::decode(invalid).unwrap().settings;
            assert_eq!(settings.start.width_dip, None);
            assert_eq!(settings.start.height_dip, None);
        }
    }

    #[test]
    fn shell_preference_never_bypasses_per_launch_opt_in() {
        let settings = SettingsV1 {
            execution_preference: ExecutionPreference::Shell,
            ..SettingsV1::default()
        };
        assert_eq!(settings.effective_mode(false), RuntimeMode::Preview);
        assert_eq!(settings.effective_mode(true), RuntimeMode::Shell);
    }

    #[test]
    fn desktop_sort_preference_round_trips_with_manual_positions() {
        let settings = SettingsV1 {
            desktop: DesktopSettings {
                sort_key: DesktopSortKey::Modified,
                sort_direction: DesktopSortDirection::Descending,
            },
            desktop_positions: vec![DesktopPosition {
                monitor_id: "display-1".into(),
                item_id: "desktop-item:a".into(),
                logical_x: 104,
                logical_y: 224,
                layout_revision: 8,
            }],
            ..SettingsV1::default()
        };
        let decoded = SettingsV1::decode(&settings.encode()).unwrap().settings;
        assert_eq!(decoded.desktop, settings.desktop);
        assert_eq!(decoded.desktop_positions, settings.desktop_positions);
    }

    #[test]
    fn invalid_independent_fields_fall_back_without_losing_others() {
        let input = r#"{"schema_version":1,"revision":7,"taskbar":{"rows":9,"pins":["kept"]},"accessibility":{"text_scale_percent":999}}"#;
        let decoded = SettingsV1::decode(input).unwrap();
        assert_eq!(decoded.settings.revision, 7);
        assert_eq!(decoded.settings.taskbar.rows, 2);
        assert_eq!(decoded.settings.taskbar.pins, vec!["kept"]);
        assert_eq!(
            decoded.corrections,
            vec![
                SettingsCorrection::TaskbarRows,
                SettingsCorrection::TextScale
            ]
        );
    }

    #[test]
    fn migrates_v0_and_refuses_future_version() {
        let migrated = SettingsV1::decode(r#"{"revision":2}"#).unwrap();
        assert_eq!(migrated.corrections, vec![SettingsCorrection::MigratedV0]);
        assert_eq!(
            SettingsV1::decode(r#"{"schema_version":2}"#),
            Err(SettingsError::UnsupportedFutureVersion(2))
        );
    }

    #[test]
    fn locale_option_round_trips_and_defaults_to_follow_windows() {
        let legacy = SettingsV1::decode(r#"{"schema_version":1,"taskbar":{"rows":2}}"#)
            .unwrap()
            .settings;
        assert_eq!(legacy.locale, None);
        assert!(legacy.encode().contains("\"locale\":null"));

        let configured =
            SettingsV1::decode(r#"{"schema_version":1,"locale":"zh-TW","taskbar":{"rows":2}}"#)
                .unwrap()
                .settings;
        assert_eq!(configured.locale, Some(AppLocale::ZhTw));
        let encoded = configured.encode();
        assert!(encoded.contains("\"locale\":\"zh-TW\""));
        assert_eq!(
            SettingsV1::decode(&encoded).unwrap().settings.locale,
            Some(AppLocale::ZhTw)
        );

        let invalid = SettingsV1::decode(r#"{"schema_version":1,"locale":"klingon"}"#)
            .unwrap()
            .settings;
        assert_eq!(invalid.locale, None);
    }
}
