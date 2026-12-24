use platform_win::common::{
    appearance::DesktopAppearance,
    monitor_dpi_start::{StartHostProbe, invoke_start_host_controlled},
    start_search::{explicit_launcher_path, restore_persisted_results},
};
use shell_provider_protocol::{
    CommandDescriptor, SearchBatch, SearchProvider, SearchProviderState, SearchQuery, SearchResult,
    rank_search_results,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use futures::future::{Either, join_all, select};
use gpui::{
    Bounds, ContentMask, Context, DispatchPhase, ElementInputHandler, EntityInputHandler,
    FocusHandle, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, ParentElement, Pixels, Point, Render, RenderImage, ScrollHandle,
    ShapedLine, StatefulInteractiveElement, Styled, StyledImage, Subscription, Task, TextAlign,
    UTF16Selection, Window,
    anchored, canvas, div, fill, img, point, prelude::FluentBuilder as _, px, rgb, size,
};
use shell_provider_protocol::SearchCategory;

use explorer_i18n::{AppLocale, Catalog, FluentArgs};

use crate::view::icon_render_image;
use crate::{
    launcher_calculation::{COPY_CALCULATION_COMMAND, calculation_result},
    start_search::{SEARCH_DEBOUNCE, SEARCH_TIMEOUT, StartSearch, matching_packaged_apps},
    taskbar_settings::{
        SETTINGS_SCROLLBAR_TRACK_TOP, live_desktop_catalog, taskbar_settings_offset_for_thumb,
        taskbar_settings_scrollbar_geometry,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartFailure {
    Missing,
    Refused,
    StaleHost,
    UntrustedHost,
    ShellModeDeferred,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StartAvailability {
    Available {
        host_pid: u32,
        host_executable: String,
    },
    Unavailable(StartFailure),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StartEffect {
    Invoked { input_events: u32, restored: bool },
    OwnedOpened,
    Unavailable(StartFailure),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartSource {
    Pointer,
    Keyboard,
    Accessibility,
}

#[derive(Clone, Debug, Default)]
pub struct StartControl {
    last_identity: Option<(u32, String)>,
}

impl StartControl {
    pub const fn route(_source: StartSource) -> &'static str {
        "controlled-start-probe"
    }
    pub fn preview_probe_and_invoke(&mut self) -> (StartAvailability, StartEffect) {
        match invoke_start_host_controlled() {
            StartHostProbe::Available {
                host_pid,
                host_executable,
                input_events_sent,
                restored,
                ..
            } => {
                self.last_identity = Some((host_pid, host_executable.clone()));
                (
                    StartAvailability::Available {
                        host_pid,
                        host_executable,
                    },
                    StartEffect::Invoked {
                        input_events: input_events_sent,
                        restored,
                    },
                )
            }
            StartHostProbe::Unavailable { reason, .. } => {
                let failure = map_reason(reason);
                (
                    StartAvailability::Unavailable(failure),
                    StartEffect::Unavailable(failure),
                )
            }
        }
    }
    pub fn revalidate_observation(
        &mut self,
        pid: u32,
        executable: &str,
        trusted: bool,
    ) -> StartAvailability {
        if !trusted {
            return StartAvailability::Unavailable(StartFailure::UntrustedHost);
        }
        if let Some((old_pid, old_executable)) = &self.last_identity
            && (*old_pid != pid || old_executable != executable)
        {
            return StartAvailability::Unavailable(StartFailure::StaleHost);
        }
        self.last_identity = Some((pid, executable.into()));
        StartAvailability::Available {
            host_pid: pid,
            host_executable: executable.into(),
        }
    }
    pub const fn shell_mode_fixture() -> StartEffect {
        StartEffect::OwnedOpened
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartAccessibilityNode {
    pub stable_id: String,
    pub name: String,
    pub role: &'static str,
    pub focused: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StartSnapshot {
    pub initialized: bool,
    pub pinned_ids: Vec<String>,
    pub recent_ids: Vec<String>,
}

impl StartSnapshot {
    fn items_available(&self, catalog: &[SearchResult]) -> bool {
        self.pinned_ids.iter().chain(&self.recent_ids)
            .all(|id| catalog.iter().any(|item| item.id == *id))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StartPage {
    #[default]
    Home,
    AllApps,
    Category(StartAppCategory),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum StartAppCategory {
    Productivity,
    Development,
    Creativity,
    Games,
    Utilities,
    Other,
}

impl StartAppCategory {
    fn label(self, catalog: Catalog) -> String {
        catalog.t(match self {
            Self::Productivity => "desktop-start-group-productivity",
            Self::Development => "desktop-start-group-development",
            Self::Creativity => "desktop-start-group-creativity",
            Self::Games => "desktop-start-group-games",
            Self::Utilities => "desktop-start-group-utilities",
            Self::Other => "desktop-start-group-other",
        })
    }

    pub(crate) fn packaged_details(app: &SearchResult) -> Option<(Self, &'static str)> {
        let (family, _) = app.id.strip_prefix("packaged:")?.split_once('!')?;
        Some(match family {
            "microsoft.windowscalculator_8wekyb3d8bbwe" => (Self::Utilities, "Calculator"),
            "microsoft.windowsnotepad_8wekyb3d8bbwe" => (Self::Utilities, "Notepad"),
            "microsoft.windowsalarms_8wekyb3d8bbwe" => (Self::Utilities, "Windows Clock"),
            "microsoft.screensketch_8wekyb3d8bbwe" => (Self::Utilities, "Snipping Tool"),
            "windows.immersivecontrolpanel_cw5n1h2txyewy" => (Self::Utilities, "Settings"),
            "microsoft.windowsstore_8wekyb3d8bbwe" => (Self::Utilities, "Microsoft Store"),
            "microsoft.sechealthui_8wekyb3d8bbwe" => (Self::Utilities, "Windows Security"),
            "microsoft.gethelp_8wekyb3d8bbwe" => (Self::Utilities, "Get Help"),
            "microsoft.windowsfeedbackhub_8wekyb3d8bbwe" => (Self::Utilities, "Feedback Hub"),
            "microsoft.paint_8wekyb3d8bbwe" => (Self::Creativity, "Paint"),
            "microsoft.windows.photos_8wekyb3d8bbwe" => (Self::Creativity, "Microsoft Photos"),
            "microsoft.windowscamera_8wekyb3d8bbwe" => (Self::Creativity, "Windows Camera"),
            "microsoft.windowssoundrecorder_8wekyb3d8bbwe" => {
                (Self::Creativity, "Windows Sound Recorder")
            }
            "clipchamp.clipchamp_yxz26nhyzhsrt" => (Self::Creativity, "Microsoft Clipchamp"),
            "microsoft.windowsterminal_8wekyb3d8bbwe" => (Self::Development, "Windows Terminal"),
            "microsoft.windowsterminalpreview_8wekyb3d8bbwe" => {
                (Self::Development, "Windows Terminal Preview")
            }
            "microsoft.powershell_8wekyb3d8bbwe" => (Self::Development, "PowerShell"),
            "microsoft.gamingapp_8wekyb3d8bbwe" | "microsoft.xboxapp_8wekyb3d8bbwe" => {
                (Self::Games, "Xbox")
            }
            "microsoft.xboxgamingoverlay_8wekyb3d8bbwe" => (Self::Games, "Xbox Game Bar"),
            "microsoft.todos_8wekyb3d8bbwe" => (Self::Productivity, "Microsoft To Do"),
            "microsoft.microsoftstickynotes_8wekyb3d8bbwe" => (Self::Productivity, "Sticky Notes"),
            "microsoft.microsoftofficehub_8wekyb3d8bbwe" => {
                (Self::Productivity, "Microsoft 365 Copilot")
            }
            "microsoft.outlookforwindows_8wekyb3d8bbwe" => {
                (Self::Productivity, "Outlook for Windows")
            }
            "msteams_8wekyb3d8bbwe" => (Self::Productivity, "Microsoft Teams"),
            "microsoft.powerautomatedesktop_8wekyb3d8bbwe" => (Self::Productivity, "Power Automate"),
            _ => return None,
        })
    }

    fn classify(app: &SearchResult) -> Self {
        if let Some((category, _)) = Self::packaged_details(app) {
            return category;
        }
        let title = app.title.to_lowercase();
        let folder = app
            .subtitle
            .as_deref()
            .map(Path::new)
            .and_then(Path::file_name)
            .and_then(|part| part.to_str())
            .unwrap_or_default()
            .to_lowercase();
        let hints = format!("{title} {folder}");
        for (category, terms) in [
            (
                Self::Development,
                &[
                    "visual studio",
                    "vscode",
                    "vs code",
                    "jetbrains",
                    "git",
                    "docker",
                    "windows terminal",
                    "powershell",
                    "sdk",
                    "filezilla",
                    "development",
                    "終端機",
                ][..],
            ),
            (
                Self::Creativity,
                &[
                    "paint",
                    "blender",
                    "gimp",
                    "adobe",
                    "krita",
                    "audacity",
                    "inkscape",
                    "obs studio",
                    "clipchamp",
                    "photo",
                    "video editor",
                    "小畫家",
                    "錄音機",
                ][..],
            ),
            (
                Self::Games,
                &["steam", "xbox", "gaming", "games", "epic games", "遊戲"][..],
            ),
            (
                Self::Productivity,
                &[
                    "office",
                    "word",
                    "excel",
                    "outlook",
                    "powerpoint",
                    "notion",
                    "onenote",
                    "edge",
                    "firefox",
                    "chrome",
                    "libreoffice",
                    "obsidian",
                    "待辦事項",
                ][..],
            ),
            (
                Self::Utilities,
                &[
                    "tools",
                    "utility",
                    "accessories",
                    "calculator",
                    "notepad",
                    "explorer",
                    "settings",
                    "7-zip",
                    "control panel",
                    "system",
                    "設定",
                    "工具",
                    "小算盤",
                    "記事本",
                ][..],
            ),
        ] {
            if terms.iter().any(|term| hints.contains(term)) {
                return category;
            }
        }
        Self::Other
    }
}

const CATEGORY_PREVIEW_LIMIT: usize = 3;

#[derive(Clone, Debug, Default)]
struct ApplicationGroup {
    count: usize,
    preview_indices: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct StartModel {
    pub open: bool,
    pub query: String,
    pub composition: String,
    composition_replacement: Option<Range<usize>>,
    query_cursor: Option<usize>,
    query_selected_all: bool,
    pub page: StartPage,
    pub power_open: bool,
    pub generation: u64,
    pub focused_result: Option<usize>,
    /// The user chose the focused result with the keyboard.
    focus_moved: bool,
    pinned: Vec<SearchResult>,
    recent: Vec<SearchResult>,
    all_apps: Vec<SearchResult>,
    application_order: Vec<(usize, StartAppCategory)>,
    application_groups: BTreeMap<StartAppCategory, ApplicationGroup>,
    batches: BTreeMap<SearchProvider, Vec<SearchResult>>,
    states: BTreeMap<SearchProvider, SearchProviderState>,
    calculation: Option<SearchResult>,
    pending_query: Option<(Instant, SearchQuery)>,
}

impl StartModel {
    pub fn open(&mut self) {
        self.open = true;
        self.page = StartPage::Home;
        self.power_open = false;
        self.focused_result = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query_selected_all = false;
        self.query_cursor = None;
        self.composition.clear();
        self.composition_replacement = None;
        self.power_open = false;
        self.focused_result = None;
        self.pending_query = None;
    }

    pub fn show_home(&mut self) {
        self.page = StartPage::Home;
        self.power_open = false;
        self.focused_result = None;
    }

    pub fn show_all_apps(&mut self) {
        self.page = StartPage::AllApps;
        self.power_open = false;
        self.focused_result = (!self.application_order.is_empty()).then_some(0);
    }

    fn show_category(&mut self, category: StartAppCategory) {
        self.page = StartPage::Category(category);
        self.power_open = false;
        self.focused_result = (!self.results().is_empty()).then_some(0);
    }

    pub fn toggle_power(&mut self) {
        self.power_open = !self.power_open;
    }

    pub fn dismiss_power(&mut self) -> bool {
        std::mem::take(&mut self.power_open)
    }

    pub fn set_catalogs(
        &mut self,
        pinned: Vec<SearchResult>,
        recent: Vec<SearchResult>,
        all_apps: Vec<SearchResult>,
    ) {
        self.pinned = pinned;
        self.recent = recent;
        self.set_application_catalog(all_apps);
    }

    fn set_application_catalog(&mut self, all_apps: Vec<SearchResult>) {
        let mut application_order = all_apps
            .iter()
            .enumerate()
            .filter(|(_, item)| item.category == SearchCategory::Application)
            .map(|(index, item)| (index, StartAppCategory::classify(item)))
            .collect::<Vec<_>>();
        application_order.sort_by_cached_key(|&(index, _)| {
            let item = &all_apps[index];
            (item.title.to_lowercase(), item.id.as_str())
        });
        let mut groups = BTreeMap::<_, ApplicationGroup>::new();
        for &(index, category) in &application_order {
            let group = groups.entry(category).or_default();
            group.count += 1;
            if group.preview_indices.len() < CATEGORY_PREVIEW_LIMIT {
                group.preview_indices.push(index);
            }
        }
        self.all_apps = all_apps;
        self.application_order = application_order;
        self.application_groups = groups;
    }

    fn show_available_packaged_apps(&mut self, packaged: &[SearchResult]) {
        let focused_id = self.focused_result().map(|result| result.id);
        self.add_late_packaged_matches(packaged);
        // Categories can use the available apps while pins and history wait
        // for the complete catalogue.
        let mut catalog = std::mem::take(&mut self.all_apps);
        catalog.retain(|item| !item.id.starts_with("packaged:"));
        catalog.extend(packaged.iter().cloned());
        self.set_application_catalog(catalog);
        if !self.query.trim().is_empty() || self.page != StartPage::Home {
            self.reconcile_result_focus(focused_id);
        }
    }

    pub fn composition_changed(&mut self, value: impl Into<String>) {
        self.mark_query_text(None, &value.into());
    }

    fn mark_query_text(&mut self, range: Option<Range<usize>>, text: &str) {
        if text.is_empty() {
            self.finish_query_composition(Some(""));
            return;
        }
        if self.composition_replacement.is_none() {
            let range = self.take_query_edit_range(range);
            let start_byte = utf16_to_byte(&self.query, range.start);
            let end_byte = utf16_to_byte(&self.query, range.end).max(start_byte);
            self.composition_replacement = Some(
                self.query[..start_byte].encode_utf16().count()
                    ..self.query[..end_byte].encode_utf16().count(),
            );
        }
        self.composition.clear();
        self.composition.push_str(text);
    }

    fn displayed_query(&self) -> String {
        let mut displayed = self.query.clone();
        if let Some(range) = self.composition_replacement.clone() {
            replace_utf16(&mut displayed, range, &self.composition);
        }
        displayed
    }

    fn marked_query_range(&self) -> Option<Range<usize>> {
        let start = self.composition_replacement.as_ref()?.start;
        Some(start..start + self.composition.encode_utf16().count())
    }

    fn finish_query_composition(&mut self, replacement: Option<&str>) -> bool {
        let Some(range) = self.composition_replacement.take() else {
            return false;
        };
        let marked = std::mem::take(&mut self.composition);
        let text = replacement.unwrap_or(&marked);
        if text.is_empty() {
            self.query_selected_all = !self.query.is_empty()
                && range == (0..self.query.encode_utf16().count());
            return false;
        }
        self.replace_query_text(range, text);
        true
    }

    pub fn commit_text(&mut self, value: impl Into<String>, now: Instant) {
        self.query = value.into();
        self.query_cursor = None;
        self.schedule_query(now);
    }

    fn schedule_query(&mut self, now: Instant) {
        let query = self.refresh_query();
        if !query.providers.is_empty() {
            self.pending_query = Some((now + SEARCH_DEBOUNCE, query));
        }
    }

    pub fn take_debounced_query(&mut self, now: Instant) -> Option<SearchQuery> {
        let (due, _) = self.pending_query.as_ref()?;
        if now < *due {
            return None;
        }
        self.pending_query.take().map(|(_, query)| query)
    }

    pub fn commit_query(&mut self, value: impl Into<String>) -> SearchQuery {
        self.query = value.into();
        self.query_cursor = None;
        self.refresh_query()
    }

    fn refresh_query(&mut self) -> SearchQuery {
        self.pending_query = None;
        self.query_selected_all = false;
        self.generation = self.generation.saturating_add(1);
        self.composition.clear();
        self.composition_replacement = None;
        self.batches.clear();
        let input = self.query.trim();
        self.calculation = calculation_result(input);
        let providers = if input.is_empty() || input.starts_with('=') {
            Vec::new()
        } else if explicit_launcher_path(input).is_some() {
            vec![SearchProvider::Files]
        } else {
            vec![
                SearchProvider::Applications,
                SearchProvider::Files,
                SearchProvider::Settings,
            ]
        };
        self.states = providers
            .iter()
            .map(|&provider| (provider, SearchProviderState::Pending))
            .collect();
        self.focused_result = (!input.is_empty() && !self.results().is_empty()).then_some(0);
        self.focus_moved = false;
        SearchQuery {
            generation: self.generation,
            text: self.query.clone(),
            max_results: 100,
            providers,
        }
    }

    fn selected_query_range(&self) -> Option<Range<usize>> {
        self.query_selected_all
            .then(|| 0..self.query.encode_utf16().count())
    }

    fn take_query_edit_range(&mut self, range: Option<Range<usize>>) -> Range<usize> {
        let range = range
            .or_else(|| self.selected_query_range())
            .unwrap_or_else(|| {
                let cursor = self.query[..self.query_cursor()].encode_utf16().count();
                cursor..cursor
            });
        self.query_selected_all = false;
        range
    }

    fn query_cursor(&self) -> usize {
        self.query
            .floor_char_boundary(self.query_cursor.unwrap_or(self.query.len()))
    }

    fn set_query_cursor(&mut self, byte: usize) {
        use unicode_segmentation::UnicodeSegmentation as _;

        self.query_cursor = if byte >= self.query.len() {
            None
        } else {
            self.query
                .grapheme_indices(true)
                .map(|(index, _)| index)
                .find(|&boundary| boundary >= byte)
        };
        self.query_selected_all = false;
    }

    fn adjacent_query_boundary(&self, forward: bool) -> usize {
        use unicode_segmentation::UnicodeSegmentation as _;

        let cursor = self.query_cursor();
        let mut boundaries = self.query.grapheme_indices(true).map(|(index, _)| index);
        if forward {
            boundaries
                .find(|&boundary| boundary > cursor)
                .unwrap_or(self.query.len())
        } else {
            boundaries.rfind(|&boundary| boundary < cursor).unwrap_or(0)
        }
    }

    fn move_query_cursor(&mut self, forward: bool) {
        let cursor = if self.query_selected_all {
            if forward { self.query.len() } else { 0 }
        } else {
            self.adjacent_query_boundary(forward)
        };
        self.set_query_cursor(cursor);
    }

    fn replace_query_text(&mut self, range: Range<usize>, text: &str) {
        let start = utf16_to_byte(&self.query, range.start);
        let end = utf16_to_byte(&self.query, range.end).max(start);
        self.query.replace_range(start..end, text);
        self.set_query_cursor(start + text.len());
    }

    fn erase_query_grapheme(&mut self, forward: bool) -> bool {
        let range = if self.query_selected_all {
            0..self.query.len()
        } else {
            let cursor = self.query_cursor();
            let adjacent = self.adjacent_query_boundary(forward);
            cursor.min(adjacent)..cursor.max(adjacent)
        };
        if range.is_empty() {
            return false;
        }
        let start = range.start;
        self.query.replace_range(range, "");
        self.set_query_cursor(start);
        true
    }

    pub fn accept_batch(&mut self, mut batch: SearchBatch) -> bool {
        if !self.open
            || batch.generation != self.generation
            || !self.states.contains_key(&batch.provider)
        {
            return false;
        }
        let focused_id = self.focused_result().map(|result| result.id);
        if batch.provider != SearchProvider::Settings {
            rank_search_results(&self.query, &mut batch.results, &BTreeMap::new());
        }
        self.states.insert(batch.provider, batch.state);
        self.batches
            .entry(batch.provider)
            .or_default()
            .extend(batch.results);
        self.reconcile_result_focus(focused_id);
        // Files can arrive first. Enter must still open the application.
        if !self.focus_moved
            && self
                .focused_result()
                .is_some_and(|result| result.category != SearchCategory::Application)
            && self
                .results()
                .first()
                .is_some_and(|result| result.category == SearchCategory::Application)
        {
            self.focused_result = Some(0);
        }
        true
    }

    fn add_late_packaged_matches(&mut self, packaged: &[SearchResult]) {
        let provider = SearchProvider::Applications;
        if self.states.get(&provider) != Some(&SearchProviderState::TimedOut) {
            return;
        }
        let matches = matching_packaged_apps(&self.query, packaged)
            .filter(|app| {
                !self.batches.get(&provider).is_some_and(|existing| {
                    existing.iter().any(|result| result.id == app.id)
                })
            })
            .take(100)
            .collect::<Vec<_>>();
        if !matches.is_empty() {
            self.accept_batch(SearchBatch {
                generation: self.generation,
                provider,
                state: SearchProviderState::TimedOut,
                results: matches,
            });
        }
    }

    fn reconcile_result_focus(&mut self, focused_id: Option<String>) {
        let results = self.results();
        self.focused_result = focused_id
            .and_then(|id| results.iter().position(|result| result.id == id))
            .or_else(|| (!results.is_empty()).then_some(0));
    }

    pub fn results(&self) -> Vec<&SearchResult> {
        let input = self.query.trim();
        if input.is_empty() {
            return match self.page {
                StartPage::Home => self
                    .home_pins()
                    .into_iter()
                    .chain(self.recommendations())
                    .collect(),
                StartPage::AllApps => self.all_apps_results(),
                StartPage::Category(category) => self
                    .application_order
                    .iter()
                    .filter(|(_, group)| *group == category)
                    .map(|&(index, _)| &self.all_apps[index])
                    .collect(),
            };
        }
        if let Some(calculation) = self.calculation.as_ref() {
            return vec![calculation];
        }
        if input.starts_with('=') {
            return Vec::new();
        }
        let mut output: Vec<_> = self.batches.values().flatten().collect();
        output.sort_by(|left, right| {
            right
                .score_milli
                .cmp(&left.score_milli)
                .then_with(|| left.id.cmp(&right.id))
        });
        let query = input.to_lowercase();
        let mut seen = BTreeSet::new();
        let mut matches: Vec<_> = self
            .recent
            .iter()
            .filter(|item| {
                item.activation.enabled
                    && (item.title.to_lowercase().contains(&query)
                        || item
                            .subtitle
                            .as_ref()
                            .is_some_and(|subtitle| subtitle.to_lowercase().contains(&query)))
            })
            .take(6)
            .chain(output)
            .filter(|item| seen.insert(item.id.as_str()))
            .collect();
        // Applications precede files, folders and settings. The stable sort keeps
        // recent items and better matches first within each group.
        matches.sort_by_key(|item| item.category != SearchCategory::Application);
        matches.truncate(100);
        matches
    }

    pub fn home_pins(&self) -> Vec<&SearchResult> {
        let mut seen = BTreeSet::new();
        self.pinned
            .iter()
            .filter(|item| seen.insert(item.id.as_str()))
            .take(12)
            .collect()
    }

    pub fn recommendations(&self) -> Vec<&SearchResult> {
        let pinned = self
            .pinned
            .iter()
            .map(|item| item.id.as_str())
            .collect::<BTreeSet<_>>();
        let mut seen = BTreeSet::new();
        self.recent
            .iter()
            .filter(|item| !pinned.contains(item.id.as_str()))
            .filter(|item| seen.insert(item.id.as_str()))
            .take(6)
            .collect()
    }

    pub fn all_apps_results(&self) -> Vec<&SearchResult> {
        self.application_order
            .iter()
            .map(|&(index, _)| &self.all_apps[index])
            .collect()
    }

    pub fn move_focus(&mut self, delta: i32) {
        self.focus_moved = true;
        let length = self.results().len();
        if length == 0 {
            self.focused_result = None;
        } else {
            let current = self.focused_result.unwrap_or(0) as i32;
            self.focused_result = Some((current + delta).rem_euclid(length as i32) as usize);
        }
    }

    pub fn activate_focused(&self) -> Option<CommandDescriptor> {
        self.results()
            .get(self.focused_result?)
            .map(|result| result.activation.clone())
    }

    pub fn focused_result(&self) -> Option<SearchResult> {
        self.results()
            .get(self.focused_result?)
            .map(|item| (*item).clone())
    }

    pub fn record_recent(&mut self, item: SearchResult) {
        let item = self.with_catalog_app_name(item);
        self.recent.retain(|existing| existing.id != item.id);
        self.recent.insert(0, item);
        self.recent.truncate(20);
    }

    pub fn toggle_pin(&mut self, item: SearchResult) -> bool {
        if item.activation.id.0 == COPY_CALCULATION_COMMAND {
            return false;
        }
        if let Some(index) = self
            .pinned
            .iter()
            .position(|existing| existing.id == item.id)
        {
            self.pinned.remove(index);
            false
        } else {
            let item = self.with_catalog_app_name(item);
            self.pinned.push(item);
            true
        }
    }

    fn with_catalog_app_name(&self, mut item: SearchResult) -> SearchResult {
        if item.id.starts_with("packaged:") {
            if let Some(catalog_item) = self.all_apps.iter().find(|app| app.id == item.id) {
                return catalog_item.clone();
            }
            if let Some(localized_name) = item.subtitle.take() {
                item.title = localized_name;
            }
        }
        item
    }

    pub fn snapshot(&self) -> StartSnapshot {
        StartSnapshot {
            initialized: true,
            pinned_ids: self.pinned.iter().map(|item| item.id.clone()).collect(),
            recent_ids: self.recent.iter().map(|item| item.id.clone()).collect(),
        }
    }

    pub fn restore_snapshot(&mut self, snapshot: &StartSnapshot, catalog: &[SearchResult]) {
        let by_id: BTreeMap<_, _> = catalog
            .iter()
            .map(|item| (item.id.as_str(), item))
            .collect();
        self.pinned = snapshot
            .pinned_ids
            .iter()
            .filter_map(|id| by_id.get(id.as_str()).map(|item| (*item).clone()))
            .collect();
        self.recent = snapshot
            .recent_ids
            .iter()
            .filter_map(|id| by_id.get(id.as_str()).map(|item| (*item).clone()))
            .collect();
    }

    pub fn accessibility_nodes(&self) -> Vec<StartAccessibilityNode> {
        self.results()
            .iter()
            .enumerate()
            .map(|(index, result)| StartAccessibilityNode {
                stable_id: format!("start:result:{}", result.id),
                name: result.title.clone(),
                role: "listitem",
                focused: self.focused_result == Some(index),
            })
            .collect()
    }
}

pub type ActivationAction = Rc<dyn Fn(&CommandDescriptor)>;
pub type DismissAction = Rc<dyn Fn(&mut Window, &mut gpui::App)>;
pub type PersistStartAction = Rc<dyn Fn(&StartSnapshot)>;
pub type PowerAction = Rc<dyn Fn(StartPowerAction)>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartPowerAction {
    SignOut,
    Restart,
    ShutDown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct StartStrings {
    start: String,
    search_placeholder: String,
    pinned: String,
    all_apps: String,
    recommended: String,
    recent_empty: String,
    back_to_pinned: String,
    search_results: String,
    searching: String,
    search_partial: String,
    search_error: String,
    account_prefix: String,
    settings: String,
    power: String,
    footer_actions: String,
    power_options: String,
    sign_out: String,
    restart: String,
    shut_down: String,
    user_fallback: String,
}

impl StartStrings {
    fn from_catalog(catalog: Catalog) -> Self {
        Self {
            start: catalog.t("desktop-start"),
            search_placeholder: catalog.t("desktop-start-search-placeholder"),
            pinned: catalog.t("desktop-start-pinned"),
            all_apps: catalog.t("desktop-start-all-apps"),
            recommended: catalog.t("desktop-start-recommended"),
            recent_empty: catalog.t("desktop-start-recent-empty"),
            back_to_pinned: catalog.t("desktop-start-back-to-pinned"),
            search_results: catalog.t("desktop-start-search-results"),
            searching: catalog.t("busy-searching"),
            search_partial: catalog.t("status-search-partial"),
            search_error: catalog.t("status-search-error"),
            account_prefix: catalog.t("desktop-start-account"),
            settings: catalog.t("desktop-start-settings"),
            power: catalog.t("desktop-start-power"),
            footer_actions: catalog.t("desktop-start-footer-actions"),
            power_options: catalog.t("desktop-start-power-options"),
            sign_out: catalog.t("desktop-start-sign-out"),
            restart: catalog.t("desktop-start-restart"),
            shut_down: catalog.t("desktop-start-shut-down"),
            user_fallback: catalog.t("desktop-start-user-fallback"),
        }
    }

    fn from_locale(locale: Option<&str>) -> Self {
        let app = locale
            .and_then(AppLocale::from_bcp47)
            .unwrap_or(AppLocale::En);
        Self::from_catalog(Catalog::new(app))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StartVisualTokens {
    panel: u32,
    text: u32,
    secondary_text: u32,
    surface: u32,
    subtle_surface: u32,
    hover: u32,
    pressed: u32,
    border: u32,
    focus: u32,
}

const START_PANEL_PADDING: f32 = 16.0;
const START_BACK_HEADER_HEIGHT: f32 = 40.0;
const START_RESULT_MIN_HEIGHT: f32 = 50.0;

struct CatalogScrollAnchor {
    id: String,
    index: usize,
}

impl CatalogScrollAnchor {
    fn target_index(&self, results: &[SearchResult]) -> Option<usize> {
        results
            .iter()
            .position(|item| item.id == self.id)
            .filter(|&index| index != self.index)
    }
}

fn result_icon_range(count: usize, top_item: usize, viewport_height: f32) -> Range<usize> {
    let top_item = top_item.min(count.saturating_sub(1));
    let visible_rows = (viewport_height / START_RESULT_MIN_HEIGHT).ceil() as usize;
    let end = top_item.saturating_add(visible_rows).saturating_add(4).min(count);
    top_item.saturating_sub(2)..end
}

impl StartVisualTokens {
    const fn new(appearance: DesktopAppearance) -> Self {
        match appearance {
            DesktopAppearance::HighContrast => Self {
                panel: 0x000000,
                text: 0xffffff,
                secondary_text: 0xffffff,
                surface: 0x000000,
                subtle_surface: 0x000000,
                hover: 0x1f1f1f,
                pressed: 0x333333,
                border: 0xffffff,
                focus: 0xffff00,
            },
            DesktopAppearance::Dark => Self {
                panel: 0x202020,
                text: 0xffffff,
                secondary_text: 0xcacaca,
                surface: 0x2b2b2b,
                subtle_surface: 0x303030,
                hover: 0x393939,
                pressed: 0x484848,
                border: 0x454545,
                focus: 0x60cdff,
            },
            DesktopAppearance::Light => Self {
                panel: 0xf3f3f3,
                text: 0x202020,
                secondary_text: 0x616161,
                surface: 0xfbfbfb,
                subtle_surface: 0xe9e9e9,
                hover: 0xe5e5e5,
                pressed: 0xdadada,
                border: 0xd2d2d2,
                focus: 0x0067c0,
            },
        }
    }
}

fn start_scroll_area(
    content: gpui::Stateful<gpui::Div>,
    scroll: &ScrollHandle,
    drag: &Rc<Cell<Option<Pixels>>>,
    tokens: StartVisualTokens,
) -> gpui::Div {
    let scrollbar_width = px(16.0);
    let viewport = content
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .scrollbar_width(scrollbar_width)
        .track_scroll(scroll);
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .child(viewport)
        .child(desktop_scrollbar(scroll, drag, tokens.hover, tokens.secondary_text))
}

pub(crate) fn desktop_scrollbar(
    scroll: &ScrollHandle,
    drag: &Rc<Cell<Option<Pixels>>>,
    track_color: u32,
    thumb_color: u32,
) -> impl IntoElement {
    let scroll = scroll.clone();
    let drag = drag.clone();
    canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    // The viewport preceding this overlay has already measured and clamped its scroll.
                    let Some(geometry) = taskbar_settings_scrollbar_geometry(
                        bounds.size.height.as_f32(),
                        scroll.max_offset().y.as_f32(),
                        scroll.offset().y.as_f32(),
                    ) else {
                        drag.set(None);
                        return;
                    };
                    let track = Bounds {
                        origin: bounds.origin + point(px(2.0), px(SETTINGS_SCROLLBAR_TRACK_TOP)),
                        size: size(px(12.0), px(geometry.track_height)),
                    };
                    let thumb = Bounds {
                        origin: track.origin + point(px(2.0), px(geometry.thumb_top)),
                        size: size(px(8.0), px(geometry.thumb_height)),
                    };
                    window.paint_quad(fill(track, rgb(track_color)).corner_radii(px(6.0)));
                    window.paint_quad(
                        fill(thumb, rgb(thumb_color)).corner_radii(px(4.0)),
                    );

                    let view = window.current_view();
                    let set_position = move |y: Pixels, grab: Pixels| {
                        let thumb_top = y - track.origin.y - grab;
                        let offset = taskbar_settings_offset_for_thumb(geometry, thumb_top.as_f32());
                        scroll.set_offset(point(px(0.0), px(offset)));
                    };
                    let press_position = set_position.clone();
                    let press_drag = drag.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                            return;
                        }
                        if !track.contains(&event.position) {
                            press_drag.set(None);
                            return;
                        }
                        let on_thumb = thumb.contains(&event.position);
                        let grab = if on_thumb {
                            event.position.y - thumb.origin.y
                        } else {
                            thumb.size.height / 2.0
                        };
                        press_drag.set(Some(grab));
                        if !on_thumb {
                            press_position(event.position.y, grab);
                            cx.notify(view);
                        }
                        cx.stop_propagation();
                    });
                    let move_drag = drag.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture
                            && event.dragging()
                            && let Some(grab) = move_drag.get()
                        {
                            set_position(event.position.y, grab);
                            cx.notify(view);
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, _| {
                        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                            drag.set(None);
                        }
                    });
                },
            )
            .absolute()
            .right_0()
            .top_0()
            .bottom_0()
            .w(px(16.0))
}

pub struct StartActions {
    pub search: StartSearch,
    pub activate: ActivationAction,
    pub dismiss: DismissAction,
    pub persist: PersistStartAction,
    pub power: PowerAction,
    pub resize: Rc<dyn Fn(u16, u16) -> bool>,
    pub resize_limits: StartResizeLimits,
}

pub struct StartTaskbarPinActions {
    pub contains: Rc<dyn Fn(&str) -> bool>,
    pub set_pinned: Rc<dyn Fn(&str, bool)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StartResizeLimits {
    pub minimum_width: u16,
    pub minimum_height: u16,
    pub maximum_width: u16,
    pub maximum_height: u16,
}

impl StartResizeLimits {
    fn clamp(self, size: (u16, u16)) -> (u16, u16) {
        (
            size.0.clamp(self.minimum_width, self.maximum_width),
            size.1.clamp(self.minimum_height, self.maximum_height),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct StartResizePersistence {
    generation: u64,
    observed: Option<(u16, u16)>,
    persisted: Option<(u16, u16)>,
}

impl StartResizePersistence {
    fn initialize(&mut self, size: (u16, u16)) {
        self.observed = Some(size);
        self.persisted = Some(size);
    }

    fn observe(&mut self, size: (u16, u16)) -> Option<u64> {
        if self.observed == Some(size) {
            return None;
        }
        self.observed = Some(size);
        self.generation = self.generation.wrapping_add(1);
        Some(self.generation)
    }

    fn pending_for_generation(&self, generation: u64) -> Option<(u16, u16)> {
        (self.generation == generation)
            .then(|| self.pending())
            .flatten()
    }

    fn pending(&self) -> Option<(u16, u16)> {
        self.observed.filter(|size| Some(*size) != self.persisted)
    }

    fn mark_persisted(&mut self, size: (u16, u16)) {
        self.persisted = Some(size);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StartRenderProbe {
    #[default]
    Full,
    WithoutIcons,
    LoadIconsWithoutPainting,
    BackgroundOnly,
}

pub enum StartIconBatch {
    Requested(usize),
    Ready(usize),
}

struct SearchTextLayout {
    bounds: Bounds<Pixels>,
    origin_x: Pixels,
    line: ShapedLine,
}

pub struct StartView {
    pub model: StartModel,
    search: StartSearch,
    active_search: Option<ActiveSearch>,
    activate: ActivationAction,
    dismiss: DismissAction,
    persist: PersistStartAction,
    power: PowerAction,
    resize: Rc<dyn Fn(u16, u16) -> bool>,
    resize_limits: StartResizeLimits,
    focus: FocusHandle,
    item_menu_focus: FocusHandle,
    item_menu: Option<StartItemMenu>,
    taskbar_pin_actions: Option<StartTaskbarPinActions>,
    search_caret: Rc<Cell<Option<Bounds<Pixels>>>>,
    search_text_layout: Rc<RefCell<Option<SearchTextLayout>>>,
    composition_cursor: Option<usize>,
    home_scroll: ScrollHandle,
    results_scroll: ScrollHandle,
    catalog_scroll_anchor: Option<CatalogScrollAnchor>,
    scrollbar_drag: Rc<Cell<Option<Pixels>>>,
    icon_cache: BTreeMap<String, Option<Arc<RenderImage>>>,
    icon_load_active: bool,
    icon_batch_observer: Option<Rc<dyn Fn(StartIconBatch)>>,
    render_probe: StartRenderProbe,
    show_categories: bool,
    pending_catalog: Option<StartSnapshot>,
    classic_catalog_ready: bool,
    resize_state: StartResizePersistence,
    resize_save: Option<Task<()>>,
    resize_subscription: Option<Subscription>,
    activation_subscription: Option<Subscription>,
}

#[derive(Clone, Copy)]
enum StartItemAction {
    Pin,
    Reveal,
    TaskbarPin,
}

struct StartItemMenu {
    result: SearchResult,
    position: Point<Pixels>,
    actions: Vec<StartItemAction>,
    selected: usize,
    taskbar_probe: Option<Task<()>>,
    taskbar_pin: Option<(String, bool)>,
}

struct ActiveSearch {
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for ActiveSearch {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl StartView {
    pub fn search_results(&self) -> Vec<&SearchResult> {
        self.model.results()
    }

    pub fn ready_icon_count(&self) -> usize {
        self.icon_cache.values().filter(|icon| icon.is_some()).count()
    }

    pub fn new(
        catalogs: Vec<SearchResult>,
        snapshot: StartSnapshot,
        actions: StartActions,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut model = StartModel::default();
        model.open();
        Self::apply_catalog(&mut model, catalogs, &snapshot);
        Self {
            model,
            search: actions.search,
            active_search: None,
            activate: actions.activate,
            dismiss: actions.dismiss,
            persist: actions.persist,
            power: actions.power,
            resize: actions.resize,
            resize_limits: actions.resize_limits,
            focus: cx.focus_handle(),
            item_menu_focus: cx.focus_handle(),
            item_menu: None,
            taskbar_pin_actions: None,
            search_caret: Rc::default(),
            search_text_layout: Rc::default(),
            composition_cursor: None,
            home_scroll: ScrollHandle::new(),
            results_scroll: ScrollHandle::new(),
            catalog_scroll_anchor: None,
            scrollbar_drag: Rc::default(),
            icon_cache: BTreeMap::new(),
            icon_load_active: false,
            icon_batch_observer: None,
            render_probe: StartRenderProbe::Full,
            show_categories: true,
            pending_catalog: None,
            classic_catalog_ready: false,
            resize_state: StartResizePersistence::default(),
            resize_save: None,
            resize_subscription: None,
            activation_subscription: None,
        }
    }

    fn apply_catalog(
        model: &mut StartModel,
        catalogs: Vec<SearchResult>,
        snapshot: &StartSnapshot,
    ) {
        let mut default_pins = catalogs
            .iter()
            .filter(|item| item.category == SearchCategory::Application)
            .take(12)
            .cloned()
            .collect::<Vec<_>>();
        if default_pins.len() < 12 {
            let pinned = default_pins
                .iter()
                .map(|item| item.id.clone())
                .collect::<BTreeSet<_>>();
            default_pins.extend(
                catalogs
                    .iter()
                    .filter(|item| !pinned.contains(&item.id))
                    .take(12 - default_pins.len())
                    .cloned(),
            );
        }
        let recent = snapshot
            .recent_ids
            .iter()
            .filter_map(|id| catalogs.iter().find(|item| item.id == *id).cloned())
            .collect();
        if snapshot.initialized {
            let pins = snapshot
                .pinned_ids
                .iter()
                .filter_map(|id| catalogs.iter().find(|item| item.id == *id).cloned())
                .collect();
            model.set_catalogs(pins, recent, catalogs);
        } else {
            model.set_catalogs(default_pins, recent, catalogs);
        }
    }

    pub fn load_catalog(
        &mut self,
        snapshot: StartSnapshot,
        on_ready: impl FnOnce() + 'static,
        cx: &mut Context<Self>,
    ) {
        let has_cached_catalog = if let Some(catalog) = self.search.cached_home_catalog() {
            // Keep the previous entries visible while refreshing an expired catalog
            // or resolving saved paths that are missing from the cached sources.
            let ready = catalog.fresh && snapshot.items_available(&catalog.items);
            Self::apply_catalog(&mut self.model, catalog.items, &snapshot);
            if ready {
                self.classic_catalog_ready = true;
                on_ready();
                return;
            }
            true
        } else {
            false
        };
        self.pending_catalog = Some(snapshot.clone());
        let search = self.search.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let package_search = search.clone();
            let packaged = executor.spawn(async move { package_search.packaged_catalog().await });
            let classic = executor.spawn(async move {
                let mut catalog = search.settings_catalog();
                catalog.extend(search.application_catalog().await);
                let mut seen = catalog.iter().map(|item| item.id.as_str()).collect::<BTreeSet<_>>();
                let saved = snapshot.pinned_ids.iter().chain(&snapshot.recent_ids)
                    .map(String::as_str)
                    .filter(|id| seen.insert(*id));
                let restored = restore_persisted_results(saved).collect::<Vec<_>>();
                catalog.extend(restored);
                catalog
            });
            let (mut catalog, remaining_packages) = match select(classic, packaged).await {
                Either::Left((catalog, remaining)) => (catalog, Some(remaining)),
                Either::Right((packaged, remaining)) => {
                    if has_cached_catalog || !packaged.is_empty() {
                        this.update(cx, |this, cx| {
                            this.capture_catalog_scroll_anchor();
                            this.model.show_available_packaged_apps(&packaged);
                            cx.notify();
                        })
                        .ok();
                    }
                    let mut catalog = remaining.await;
                    catalog.extend(packaged);
                    (catalog, None)
                }
            };
            this.update(cx, |this, cx| {
                let focused_id = this.model.focused_result().map(|result| result.id);
                this.capture_catalog_scroll_anchor();
                if let Some(snapshot) = &this.pending_catalog {
                    if remaining_packages.is_some() && has_cached_catalog {
                        catalog.extend(
                            this.model.all_apps.iter()
                                .filter(|item| item.id.starts_with("packaged:"))
                                .cloned(),
                        );
                    }
                    Self::apply_catalog(&mut this.model, catalog, snapshot);
                }
                this.classic_catalog_ready = true;
                if remaining_packages.is_none() {
                    this.pending_catalog = None;
                }
                if !this.model.query.trim().is_empty() || this.model.page != StartPage::Home {
                    this.model.reconcile_result_focus(focused_id);
                }
                on_ready();
                cx.notify();
            })
            .ok();
            let Some(remaining_packages) = remaining_packages else {
                return;
            };
            let packaged = remaining_packages.await;
            this.update(cx, |this, cx| {
                let Some(snapshot) = this.pending_catalog.take() else {
                    return;
                };
                if has_cached_catalog || !packaged.is_empty() {
                    let focused_id = this.model.focused_result().map(|result| result.id);
                    this.capture_catalog_scroll_anchor();
                    this.model.add_late_packaged_matches(&packaged);
                    let mut catalog = std::mem::take(&mut this.model.all_apps);
                    catalog.retain(|item| !item.id.starts_with("packaged:"));
                    catalog.extend(packaged);
                    Self::apply_catalog(&mut this.model, catalog, &snapshot);
                    if !this.model.query.trim().is_empty() || this.model.page != StartPage::Home {
                        this.model.reconcile_result_focus(focused_id);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn logical_window_size(window: &Window) -> (u16, u16) {
        let size = window.bounds().size;
        (
            size.width.as_f32().round().clamp(1.0, f32::from(u16::MAX)) as u16,
            size.height.as_f32().round().clamp(1.0, f32::from(u16::MAX)) as u16,
        )
    }

    fn flush_resize(&mut self) -> bool {
        let Some(size) = self.resize_state.pending() else {
            return false;
        };
        if (self.resize)(size.0, size.1) {
            self.resize_state.mark_persisted(size);
            true
        } else {
            false
        }
    }

    pub fn flush_window_size(&mut self, window: &Window) -> bool {
        self.resize_save = None;
        self.resize_state
            .observe(self.resize_limits.clamp(Self::logical_window_size(window)));
        self.flush_resize()
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.item_menu = None;
        self.model.dismiss_power();
        window.activate_window();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn back_to_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.show_home();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn reset_results_scroll(&mut self) {
        self.results_scroll = ScrollHandle::new();
        self.catalog_scroll_anchor = None;
        self.scrollbar_drag.set(None);
    }

    fn capture_catalog_scroll_anchor(&mut self) {
        if self.catalog_scroll_anchor.is_some()
            || self.model.page == StartPage::Home
            || !self.model.query.trim().is_empty()
            || self.results_scroll.offset().y >= px(0.)
            || self.scrollbar_drag.get().is_some()
        {
            return;
        }
        let mut index = self.results_scroll.top_item();
        if self.results_scroll.bounds_for_item(index).is_some_and(|row| {
            row.bottom() + self.results_scroll.offset().y <= self.results_scroll.bounds().top()
        }) {
            index += 1;
        }
        if let Some(result) = self.model.results().get(index) {
            self.catalog_scroll_anchor = Some(CatalogScrollAnchor {
                id: result.id.clone(),
                index,
            });
        }
    }

    fn search_cursor_utf16(&self) -> usize {
        if let Some(marked) = self.model.marked_query_range() {
            marked.start + self.composition_cursor.unwrap_or(marked.len()).min(marked.len())
        } else {
            self.model.query[..self.model.query_cursor()].encode_utf16().count()
        }
    }

    fn search_byte_at_point(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.search_text_layout.borrow();
        let layout = layout.as_ref()?;
        layout
            .bounds
            .contains(&position)
            .then(|| layout.line.closest_index_for_x(position.x - layout.origin_x))
    }

    fn render_search_text(
        &self,
        placeholder: String,
        tokens: StartVisualTokens,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let text = self.model.displayed_query().replace(['\r', '\n'], " ");
        let empty = text.is_empty();
        let caret_index = utf16_to_byte(&text, self.search_cursor_utf16());
        let display = if empty { placeholder } else { text };
        let input_entity = cx.entity();
        let input_focus = self.focus.clone();
        let caret_bounds = self.search_caret.clone();
        let text_layout = self.search_text_layout.clone();
        let select_all = self.model.query_selected_all;
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let text_style = window.text_style();
                let font_size = text_style.font_size.to_pixels(window.rem_size());
                let focused = input_focus.is_focused(window) && window.is_window_active();
                let selection_visible = select_all && focused && !empty;
                let mut run = text_style.to_run(display.len());
                if selection_visible {
                    run.color = rgb(tokens.panel).into();
                }
                let line = window
                    .text_system()
                    .shape_line(display.into(), font_size, &[run], None);
                let line_height = window.line_height().min(bounds.size.height);
                let y = bounds.top() + (bounds.size.height - line_height) / 2.0;
                let width = px(1.5).min(bounds.size.width);
                let caret_x = if empty {
                    px(0.0)
                } else {
                    line.x_for_index(caret_index)
                };
                let available_width = bounds.size.width - width;
                let scroll_x = (caret_x - available_width).max(px(0.0));
                let caret = Bounds {
                    origin: point(bounds.left() + caret_x - scroll_x, y),
                    size: size(width, line_height),
                };
                caret_bounds.set(Some(caret));
                let origin_x = bounds.left() - scroll_x;
                window.handle_input(
                    &input_focus,
                    ElementInputHandler::new(bounds, input_entity),
                    cx,
                );
                let draw_caret = focused && !selection_visible;
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    if selection_visible {
                        let selection = Bounds {
                            origin: point(bounds.left(), y),
                            size: size(line.width.min(bounds.size.width), line_height),
                        };
                        window.paint_quad(fill(selection, rgb(tokens.focus)));
                    }
                    let placeholder_gap = if empty && draw_caret { px(3.0) } else { px(0.0) };
                    let origin = point(origin_x + placeholder_gap, y);
                    let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
                    if draw_caret {
                        window.paint_quad(fill(caret, rgb(tokens.text)));
                    }
                });
                *text_layout.borrow_mut() = (!empty).then_some(SearchTextLayout {
                    bounds,
                    origin_x,
                    line,
                });
            },
        )
        .flex_1()
        .min_w_0()
        .h_full()
    }

    pub fn with_categories(mut self, show_categories: bool) -> Self {
        self.show_categories = show_categories;
        self
    }

    pub fn with_icon_batch_observer(mut self, observer: Rc<dyn Fn(StartIconBatch)>) -> Self {
        self.icon_batch_observer = Some(observer);
        self
    }

    pub fn attach_resize_observers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self.resize_limits.clamp(Self::logical_window_size(window));
        self.resize_state.initialize(initial);
        self.resize_subscription = Some(cx.observe_window_bounds(window, |this, window, cx| {
            let raw_size = Self::logical_window_size(window);
            let size = this.resize_limits.clamp(raw_size);
            if size != raw_size {
                window.resize(gpui::size(px(f32::from(size.0)), px(f32::from(size.1))));
            }
            let Some(generation) = this.resize_state.observe(size) else {
                return;
            };
            let delay = cx.background_executor().timer(Duration::from_millis(250));
            this.resize_save = Some(cx.spawn(async move |this, cx| {
                delay.await;
                this.update(cx, |this, _| {
                    if this
                        .resize_state
                        .pending_for_generation(generation)
                        .is_some()
                    {
                        this.flush_resize();
                    }
                })
                .ok();
            }));
        }));
        self.activation_subscription =
            Some(cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.flush_window_size(window);
                    // Nothing on Linux closes the pop-up when another window
                    // takes focus, so it closes itself like the system flyouts.
                    if cfg!(target_os = "linux") {
                        let dismiss = this.dismiss.clone();
                        dismiss(window, cx);
                        return;
                    }
                }
                cx.notify();
            }));
    }

    fn close(&mut self) {
        self.item_menu = None;
        self.active_search = None;
        self.model.close();
    }

    fn can_pin(&self, result: &SearchResult) -> bool {
        self.classic_catalog_ready && result.activation.id.0 != COPY_CALCULATION_COMMAND
    }

    fn toggle_pin(&mut self, result: SearchResult) {
        if !self.can_pin(&result) {
            return;
        }
        let id = result.id.clone();
        if !self.model.toggle_pin(result)
            && let Some(pending) = &mut self.pending_catalog
        {
            pending.pinned_ids.retain(|saved| saved != &id);
        }
        self.persist_snapshot();
    }

    fn item_menu_listener(
        &self,
        result: &SearchResult,
        cx: &Context<Self>,
    ) -> impl Fn(&MouseUpEvent, &mut Window, &mut gpui::App) + 'static {
        let result = result.clone();
        cx.listener(move |this, event: &MouseUpEvent, window, cx| {
            let mut actions = Vec::new();
            if this.can_pin(&result) {
                actions.push(StartItemAction::Pin);
            }
            if reveal_path(&result).is_some() {
                actions.push(StartItemAction::Reveal);
            }
            if !actions.is_empty() {
                this.model.dismiss_power();
                this.item_menu = Some(StartItemMenu {
                    result: result.clone(),
                    position: event.position,
                    actions,
                    selected: 0,
                    taskbar_probe: None,
                    taskbar_pin: None,
                });
                this.probe_taskbar_pin(&result, cx);
                window.focus(&this.item_menu_focus, cx);
                cx.stop_propagation();
                cx.notify();
            }
        })
    }

    pub fn with_taskbar_pinning(mut self, actions: StartTaskbarPinActions) -> Self {
        self.taskbar_pin_actions = Some(actions);
        self
    }

    fn probe_taskbar_pin(&mut self, result: &SearchResult, cx: &mut Context<Self>) {
        let (Some(actions), Some(menu)) = (&self.taskbar_pin_actions, &mut self.item_menu) else {
            return;
        };
        let Some(path) = taskbar_pin_source(result) else {
            return;
        };
        let path = path.to_owned();
        let is_pinned = actions.contains.clone();
        let worker = cx.background_executor().spawn(async move {
            platform_win::common::desktop::taskbar_pin_target(&path)
        });
        menu.taskbar_probe = Some(cx.spawn(async move |this, cx| {
            if let Some(executable) = worker.await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(menu) = &mut this.item_menu {
                        let pinned = is_pinned(&executable);
                        menu.taskbar_pin = Some((executable, pinned));
                        menu.actions.push(StartItemAction::TaskbarPin);
                        cx.notify();
                    }
                });
            }
        }));
    }

    fn dismiss_item_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.item_menu = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn apply_item_menu(
        &mut self,
        action: StartItemAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.item_menu.take() else {
            return;
        };
        match action {
            StartItemAction::Pin => self.toggle_pin(menu.result),
            StartItemAction::TaskbarPin => {
                if let Some((executable, pinned)) = menu.taskbar_pin
                    && let Some(actions) = &self.taskbar_pin_actions
                {
                    (actions.set_pinned)(&executable, !pinned);
                }
            }
            StartItemAction::Reveal => {
                if let Some(command) = reveal_command(&menu.result) {
                    (self.activate)(&command);
                    self.close();
                    self.flush_window_size(window);
                    (self.dismiss)(window, cx);
                    return;
                }
            }
        }
        self.dismiss_item_menu(window, cx);
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composition_cursor = None;
        self.model.query.clear();
        self.model.query_cursor = None;
        self.schedule_search(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self.active_search = None;
        self.reset_results_scroll();
        self.model.schedule_query(Instant::now());
        let Some((due, _)) = self.model.pending_query else {
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let task_cancelled = Arc::clone(&cancelled);
        let search = self.search.clone();
        let task = cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            background
                .timer(due.saturating_duration_since(Instant::now()))
                .await;
            let Ok(Some(query)) = this.update(cx, |this, _| this.model.take_debounced_query(due))
            else {
                return;
            };
            let query = Arc::new(query);
            let deadline = Instant::now() + SEARCH_TIMEOUT;
            join_all(query.providers.iter().copied().map(|provider| {
                let query = Arc::clone(&query);
                let cancelled = Arc::clone(&task_cancelled);
                let search = &search;
                let background = &background;
                let this = this.clone();
                let cx = cx.clone();
                async move {
                    let publish = |batch| {
                        this.update(&mut cx.clone(), |this, cx| {
                            if this.model.accept_batch(batch) {
                                cx.notify();
                            }
                        })
                        .ok();
                    };
                    let batch = match provider {
                        SearchProvider::Files => search
                            .run_files(query, cancelled, deadline, background, &publish)
                            .await,
                        SearchProvider::Applications => search
                            .run_applications(query, cancelled, deadline, background, &publish)
                            .await,
                        SearchProvider::Settings => search
                            .run(query, provider, cancelled, deadline, background)
                            .await,
                    };
                    publish(batch);
                }
            }))
            .await;
        });
        self.active_search = Some(ActiveSearch {
            cancelled,
            _task: task,
        });
    }

    fn activate_result(&mut self, result: SearchResult, cx: &mut Context<Self>) {
        if result.activation.id.0 == COPY_CALCULATION_COMMAND {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(result.title));
            return;
        }
        (self.activate)(&result.activation);
        self.model.record_recent(result);
        self.persist_snapshot();
    }

    fn persist_snapshot(&mut self) {
        let mut snapshot = self.model.snapshot();
        if let Some(pending) = &mut self.pending_catalog {
            if self.classic_catalog_ready {
                for id in pending.pinned_ids.iter().filter(|id| id.starts_with("packaged:")) {
                    if !snapshot.pinned_ids.contains(id) {
                        snapshot.pinned_ids.push(id.clone());
                    }
                }
            } else {
                snapshot.initialized = pending.initialized;
                snapshot.pinned_ids.clone_from(&pending.pinned_ids);
            }
            for recent in &pending.recent_ids {
                if !snapshot.recent_ids.contains(recent) {
                    snapshot.recent_ids.push(recent.clone());
                }
            }
            snapshot.recent_ids.truncate(20);
            *pending = snapshot.clone();
        }
        (self.persist)(&snapshot);
    }

    pub fn with_render_probe(mut self, probe: StartRenderProbe) -> Self {
        self.render_probe = probe;
        self
    }

    fn render_icons_for<'a>(
        &mut self,
        results: impl IntoIterator<Item = &'a SearchResult>,
        cx: &mut Context<Self>,
    ) -> BTreeMap<String, Option<Arc<RenderImage>>> {
        if self.render_probe == StartRenderProbe::WithoutIcons {
            return BTreeMap::new();
        }
        let results = results.into_iter().collect::<Vec<_>>();
        if self.icon_cache.len() >= 256 {
            let live = results.iter().map(|result| result.id.as_str()).collect::<BTreeSet<_>>();
            self.icon_cache.retain(|id, _| live.contains(id.as_str()));
        }
        for result in &results {
            if result.category == SearchCategory::Application
                && !self.icon_cache.contains_key(&result.id)
                && let Some(icon) = self.search.cached_application_icon(&result.activation.id.0)
            {
                self.icon_cache.insert(result.id.clone(), icon);
            }
        }
        if !self.icon_load_active {
            let mut seen = BTreeSet::new();
            let pending = results
                .iter()
                .filter(|result| !self.icon_cache.contains_key(&result.id) && seen.insert(&result.id))
                .filter_map(|result| {
                    let source = StartIconSource::from_result(result)?;
                    let application = (result.category == SearchCategory::Application)
                        .then(|| result.activation.id.0.clone());
                    Some((result.id.clone(), application, source))
                })
                .take(12)
                .collect::<Vec<_>>();
            if !pending.is_empty() {
                if let Some(observer) = &self.icon_batch_observer {
                    observer(StartIconBatch::Requested(pending.len()));
                }
                self.icon_load_active = true;
                let executor = cx.background_executor().clone();
                let search = self.search.clone();
                cx.spawn(async move |this, cx| {
                    let icons = executor
                        .spawn(async move {
                            platform_win::common::icon::with_shell_icon_apartment(|| {
                                pending
                                    .into_iter()
                                    .map(|(id, application, source)| (id, application, source.load()))
                                    .collect::<Vec<_>>()
                            })
                        })
                        .await;
                    // Let a finished application batch warm the next menu even if this one closed.
                    let mut applications = Vec::new();
                    let mut local = Vec::new();
                    for (id, application, icon) in icons {
                        if let Some(application) = application {
                            applications.push((id, application, icon.as_ref().and_then(icon_render_image)));
                        } else {
                            local.push((id, icon));
                        }
                    }
                    search.cache_application_icons(applications.iter().map(|(_, application, icon)| {
                        (application.clone(), icon.clone())
                    }));
                    this.update(cx, |this, cx| {
                        this.icon_load_active = false;
                        this.icon_cache.extend(applications.into_iter().map(|(id, _, icon)| (id, icon)));
                        this.icon_cache.extend(local.into_iter().map(|(id, icon)| {
                            (id, icon.as_ref().and_then(icon_render_image))
                        }));
                        if this.render_probe == StartRenderProbe::LoadIconsWithoutPainting
                            && let Some(observer) = &this.icon_batch_observer
                        {
                            observer(StartIconBatch::Ready(this.ready_icon_count()));
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
        if self.render_probe == StartRenderProbe::LoadIconsWithoutPainting {
            return BTreeMap::new();
        }
        results
            .into_iter()
            .map(|result| {
                let icon = self.icon_cache.get(&result.id).cloned().flatten();
                (result.id.clone(), icon)
            })
            .collect()
    }

    fn render_windows11(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        if window.focused(cx).is_none() {
            window.focus(&self.focus, cx);
        }
        let query = self.model.query.clone();
        let query_active = !query.trim().is_empty();
        let home_active = !query_active && self.model.page == StartPage::Home;
        let all_apps_active = !query_active && !home_active;
        let catalog = live_desktop_catalog();
        let groups = if home_active && self.show_categories {
            self.model
                .application_groups
                .iter()
                .map(|(&category, group)| {
                    (
                        category,
                        group.count,
                        group.preview_indices.iter()
                            .map(|&index| self.model.all_apps[index].clone())
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let pins = self
            .model
            .home_pins()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let recommendations = self
            .model
            .recommendations()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let list_results = if query_active || all_apps_active {
            self.model
                .results()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut top_item = self.results_scroll.top_item();
        if let Some(index) = self
            .catalog_scroll_anchor
            .take()
            .filter(|_| self.scrollbar_drag.get().is_none())
            .and_then(|anchor| anchor.target_index(&list_results))
        {
            self.results_scroll.scroll_to_top_of_item(index);
            top_item = index;
        }
        let list_icon_range = result_icon_range(
            list_results.len(),
            top_item,
            window.viewport_size().height.as_f32(),
        );
        let focused_beyond_icon_range = self.model.focused_result
            .filter(|index| !list_icon_range.contains(index))
            .and_then(|index| list_results.get(index));
        let icons = self.render_icons_for(
            pins.iter()
                .chain(&recommendations)
                .filter(|_| home_active)
                .chain(focused_beyond_icon_range)
                .chain(&list_results[list_icon_range])
                .chain(groups.iter().flat_map(|(_, _, apps)| apps)),
            cx,
        );
        let focused_id = self.model.focused_result().map(|result| result.id);
        let dismiss_for_key = self.dismiss.clone();
        let account_activate = self.activate.clone();
        let power_open = self.model.power_open;
        let sign_out = self.power.clone();
        let restart = self.power.clone();
        let shut_down = self.power.clone();
        let strings = StartStrings::from_catalog(catalog);
        let search_status = if query_active {
            let mut states = self.model.states.values();
            if states
                .clone()
                .any(|state| matches!(state, SearchProviderState::Pending | SearchProviderState::Streaming))
            {
                Some(strings.searching.clone())
            } else if states.any(|state| {
                matches!(
                    state,
                    SearchProviderState::TimedOut
                        | SearchProviderState::Failed
                        | SearchProviderState::Unavailable
                )
            }) {
                let message = if list_results.is_empty() {
                    &strings.search_error
                } else {
                    &strings.search_partial
                };
                Some(message.trim_end_matches([' ', '·']).to_owned())
            } else if list_results.is_empty()
                && !self.model.states.is_empty()
                && self.model.states.values().all(|state| *state == SearchProviderState::Complete)
            {
                let mut args = FluentArgs::new();
                args.set("count", 0_i64);
                Some(catalog.t_args("status-item-count", &args))
            } else {
                None
            }
        } else {
            None
        };
        let tokens = StartVisualTokens::new(crate::desktop_appearance(window.appearance()));
        let account_name =
            std::env::var("USERNAME").unwrap_or_else(|_| strings.user_fallback.clone());
        let account_initial = account_name.chars().next().unwrap_or('U').to_string();

        div()
            .id("windows11-start-surface")
            .role(gpui::Role::Dialog)
            .aria_label(strings.start)
            .size_full()
            .p(px(START_PANEL_PADDING))
            .flex()
            .flex_col()
            .gap_3()
            .relative()
            .rounded(px(12.))
            .border_1()
            .border_color(rgb(tokens.border))
            .bg(rgb(tokens.panel))
            .text_color(rgb(tokens.text))
            .shadow_lg()
            .on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    if let Some(menu) = &mut this.item_menu {
                        match event.keystroke.key.as_str() {
                            "escape" => this.dismiss_item_menu(window, cx),
                            "enter" | "space" => {
                                let selected = menu.actions[menu.selected];
                                this.apply_item_menu(selected, window, cx);
                            }
                            "up" | "down" | "tab" => {
                                let count = menu.actions.len();
                                let reverse = event.keystroke.key == "up"
                                    || (event.keystroke.key == "tab" && event.keystroke.modifiers.shift);
                                menu.selected = (menu.selected + if reverse { count - 1 } else { 1 }) % count;
                                cx.notify();
                            }
                            _ => {}
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if this.focus.is_focused(window) && this.model.composition_replacement.is_some() {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            if !this.model.dismiss_power() {
                                this.close();
                                this.flush_window_size(window);
                                dismiss_for_key(window, cx);
                            }
                        }
                        "left" | "right" | "home" | "end"
                            if this.focus.is_focused(window)
                                && !this.model.query.is_empty()
                                && !event.keystroke.modifiers.modified() =>
                        {
                            match event.keystroke.key.as_str() {
                                "home" => this.model.set_query_cursor(0),
                                "end" => this.model.set_query_cursor(this.model.query.len()),
                                key => this.model.move_query_cursor(key == "right"),
                            }
                        }
                        "down" | "right" | "up" | "left" => {
                            let forward = matches!(event.keystroke.key.as_str(), "down" | "right");
                            this.model.move_focus(if forward { 1 } else { -1 });
                            if (!this.model.query.trim().is_empty() || this.model.page != StartPage::Home)
                                && let Some(index) = this.model.focused_result
                            {
                                this.results_scroll.scroll_to_item(index);
                            }
                        }
                        "enter" => {
                            if let Some(result) = this.model.focused_result() {
                                if event.keystroke.modifiers.control {
                                    let Some(reveal) = reveal_command(&result) else {
                                        return;
                                    };
                                    (this.activate)(&reveal);
                                } else {
                                    this.activate_result(result, cx);
                                }
                                this.close();
                                this.flush_window_size(window);
                                dismiss_for_key(window, cx);
                            }
                        }
                        "p" if event.keystroke.modifiers.control => {
                            if let Some(result) = this.model.focused_result() {
                                this.toggle_pin(result);
                            }
                        }
                        "a" if event.keystroke.modifiers.control
                            && !event.keystroke.modifiers.alt
                            && this.focus.is_focused(window)
                            && this.model.composition.is_empty() =>
                        {
                            this.model.query_selected_all = !this.model.query.is_empty();
                        }
                        "delete" | "backspace" if this.focus.is_focused(window)
                            && this.model.composition.is_empty() =>
                        {
                            if this.model.erase_query_grapheme(event.keystroke.key == "delete") {
                                this.schedule_search(cx);
                            }
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("start-search-input")
                    .role(gpui::Role::TextInput)
                    .aria_label(strings.search_placeholder.clone())
                    .track_focus(&self.focus)
                    .tab_index(0)
                    .h(px(44.))
                    .px_3()
                    .flex_none()
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .bg(rgb(tokens.surface))
                    .border_1()
                    .border_color(rgb(tokens.border))
                    .text_color(rgb(tokens.text))
                    .relative()
                    .hover(move |style| style.bg(rgb(tokens.hover)))
                    .focus_visible(move |style| style.border_2().border_color(rgb(tokens.focus)))
                    .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                        if this.model.composition_replacement.is_none()
                            && !event.is_right_click()
                            && let Some(byte) = event.mouse_position().and_then(|p| this.search_byte_at_point(p))
                        {
                            this.model.set_query_cursor(byte);
                            cx.notify();
                        } else if std::mem::take(&mut this.model.query_selected_all) {
                            cx.notify();
                        }
                        window.focus(&this.focus, cx);
                    }))
                    .child(div().mr_2().flex_none().text_size(px(16.)).child("⌕"))
                    .child(self.render_search_text(strings.search_placeholder, tokens, cx))
                    .when(!query.is_empty() || !self.model.composition.is_empty(), |input| {
                        input.child(
                            div()
                                .id("start-clear-search")
                                .role(gpui::Role::Button)
                                .aria_label(catalog.t("search-clear"))
                                .tab_index(0)
                                .ml_2()
                                .flex_none()
                                .size(px(32.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .hover(move |style| style.bg(rgb(tokens.hover)))
                                .active(move |style| style.bg(rgb(tokens.pressed)))
                                .focus_visible(move |style| style.border_2().border_color(rgb(tokens.focus)))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_search(window, cx);
                                    cx.stop_propagation();
                                }))
                                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                        this.clear_search(window, cx);
                                        cx.stop_propagation();
                                    }
                                }))
                                .child("×"),
                        )
                    }),
            )
            .when(home_active, |root| {
                root.child(
                    div()
                        .id("start-home")
                        .flex()
                        .flex_col()
                        .gap_3()
                        .when(!self.classic_catalog_ready, |element| {
                            element.child(div().text_size(px(12.)).child(catalog.t("desktop-start-loading-apps")))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(div().text_size(px(18.)).child(strings.pinned.clone()))
                                .child(
                                    div()
                                        .id("start-all-apps")
                                        .role(gpui::Role::Button)
                                        .aria_label(strings.all_apps.clone())
                                        .tab_index(0)
                                        .px_3()
                                        .py_1()
                                        .rounded_md()
                                        .bg(rgb(tokens.subtle_surface))
                                        .cursor_pointer()
                                        .hover(move |style| style.bg(rgb(tokens.hover)))
                                        .active(move |style| style.bg(rgb(tokens.pressed)))
                                        .focus_visible(move |style| {
                                            style.border_2().border_color(rgb(tokens.focus))
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.reset_results_scroll();
                                            this.model.show_all_apps();
                                            cx.notify();
                                        }))
                                        .child(format!("{}  ›", strings.all_apps)),
                                ),
                        )
                        .child(
                            div()
                                .id("start-pinned-grid")
                                .role(gpui::Role::List)
                                .aria_label(strings.pinned)
                                .flex()
                                .flex_wrap()
                                .children(pins.into_iter().map(|result| {
                                    let icon = icons.get(&result.id).cloned().flatten();
                                    let focused = focused_id.as_deref() == Some(result.id.as_str());
                                    let activate_result = result.clone();
                                    let dismiss = self.dismiss.clone();
                                    div()
                                        .id(format!("start:pinned:{}", result.id))
                                        .role(gpui::Role::ListItem)
                                        .aria_label(result.title.clone())
                                        .tab_index(0)
                                        .w(px(94.))
                                        .h(px(82.))
                                        .p_1()
                                        .rounded_md()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .justify_center()
                                        .gap_1()
                                        .cursor_pointer()
                                        .when(focused, |element| element.bg(rgb(tokens.hover)))
                                        .hover(move |style| style.bg(rgb(tokens.hover)))
                                        .active(move |style| style.bg(rgb(tokens.pressed)))
                                        .focus_visible(move |style| {
                                            style.border_2().border_color(rgb(tokens.focus))
                                        })
                                        .on_mouse_up(MouseButton::Right, self.item_menu_listener(&result, cx))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.activate_result(activate_result.clone(), cx);
                                            this.close();
                                            this.flush_window_size(window);
                                            dismiss(window, cx);
                                        }))
                                        .child(start_icon_tile(icon, result.category.clone(), 34.0, tokens))
                                        .child(
                                            div()
                                                .w_full()
                                                .text_center()
                                                .text_size(px(12.))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(result.title),
                                        )
                                })),
                        )
                        .child(div().text_size(px(18.)).child(strings.recommended.clone()))
                        .child(
                            div()
                                .id("start-recommended")
                                .role(gpui::Role::List)
                                .aria_label(strings.recommended.clone())
                                .flex()
                                .flex_wrap()
                                .when(recommendations.is_empty(), |element| {
                                    element.child(
                                        div()
                                            .py_3()
                                            .text_color(rgb(tokens.secondary_text))
                                            .child(strings.recent_empty),
                                    )
                                })
                                .children(recommendations.into_iter().map(|result| {
                                    let icon = icons.get(&result.id).cloned().flatten();
                                    let activate_result = result.clone();
                                    let dismiss = self.dismiss.clone();
                                    div()
                                        .id(format!("start:recommended:{}", result.id))
                                        .role(gpui::Role::ListItem)
                                        .aria_label(result.title.clone())
                                        .tab_index(0)
                                        .w(px(282.))
                                        .h(px(54.))
                                        .px_2()
                                        .rounded_md()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .cursor_pointer()
                                        .hover(move |style| style.bg(rgb(tokens.hover)))
                                        .active(move |style| style.bg(rgb(tokens.pressed)))
                                        .focus_visible(move |style| {
                                            style.border_2().border_color(rgb(tokens.focus))
                                        })
                                        .on_mouse_up(MouseButton::Right, self.item_menu_listener(&result, cx))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.activate_result(activate_result.clone(), cx);
                                            this.close();
                                            this.flush_window_size(window);
                                            dismiss(window, cx);
                                        }))
                                        .child(start_icon_tile(icon, result.category.clone(), 32.0, tokens))
                                        .child(
                                            div().min_w_0().flex_1().child(result.title).when_some(
                                                result.subtitle,
                                                |element, subtitle| {
                                                    element.child(
                                                        div()
                                                            .text_size(px(11.))
                                                            .text_color(rgb(tokens.secondary_text))
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .child(subtitle),
                                                    )
                                                },
                                            ),
                                        )
                                })),
                        )
                        .when(!groups.is_empty(), |element| {
                            element
                                .child(div().text_size(px(18.)).child(catalog.t("desktop-start-groups")))
                                .child(
                                    div().id("start-application-categories").flex().flex_wrap().gap_2()
                                        .children(groups.into_iter().map(|(category, count, apps)| {
                                            let label = category.label(catalog);
                                            div()
                                                .id(format!("start-app-category-{category:?}"))
                                                .role(gpui::Role::Button)
                                                .aria_label(label.clone())
                                                .tab_index(0)
                                                .w(px(226.))
                                                .min_h(px(70.))
                                                .px_3().py_2().rounded_md()
                                                .bg(rgb(tokens.subtle_surface))
                                                .hover(move |style| style.bg(rgb(tokens.hover)))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.reset_results_scroll();
                                                    this.model.show_category(category);
                                                    cx.notify();
                                                }))
                                                .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                                                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                                                        this.reset_results_scroll();
                                                        this.model.show_category(category);
                                                        cx.stop_propagation();
                                                        cx.notify();
                                                    }
                                                }))
                                                .child(div().flex().justify_between()
                                                    .child(label)
                                                    .child(div().text_color(rgb(tokens.secondary_text)).child(count.to_string())))
                                                .child(div().mt_1().flex().gap_2().children(apps.into_iter().map(|app| {
                                                    let icon = icons.get(&app.id).cloned().flatten();
                                                    start_icon_tile(icon, app.category, 24.0, tokens)
                                                })))
                                        }))
                                )
                        })
                        .map(|content| {
                            start_scroll_area(content, &self.home_scroll, &self.scrollbar_drag, tokens)
                        }),
                )
            })
            .when(!home_active, |root| {
                let title = if query_active {
                    strings.search_results.clone()
                } else if let StartPage::Category(category) = self.model.page {
                    category.label(catalog)
                } else {
                    strings.all_apps.clone()
                };
                let edge = px(START_PANEL_PADDING + 1.0);
                root.child(
                    div()
                        .id(if query_active {
                            "start-search-results"
                        } else {
                            "start-all-apps-page"
                        })
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .relative()
                        .child(
                            div()
                                .id(if all_apps_active {
                                    "start-back-home"
                                } else {
                                    "start-results-title"
                                })
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .when(all_apps_active, |header| {
                                    header
                                        .role(gpui::Role::Button)
                                        .aria_label(strings.back_to_pinned)
                                        .tab_index(0)
                                        .mx(-edge)
                                        .px(edge)
                                        .h(px(START_BACK_HEADER_HEIGHT))
                                        .rounded_md()
                                        .cursor_pointer()
                                        .hover(move |style| style.bg(rgb(tokens.hover)))
                                        .active(move |style| style.bg(rgb(tokens.pressed)))
                                        .focus_visible(move |style| {
                                            style.border_2().border_color(rgb(tokens.focus))
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.back_to_home(window, cx);
                                        }))
                                        .on_key_down(cx.listener(
                                            |this, event: &gpui::KeyDownEvent, window, cx| {
                                                if matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                ) {
                                                    this.back_to_home(window, cx);
                                                    cx.stop_propagation();
                                                }
                                            },
                                        ))
                                        .child(
                                            div()
                                                .px_2()
                                                .py_1()
                                                .rounded_md()
                                                .bg(rgb(tokens.subtle_surface))
                                                .child("‹"),
                                        )
                                })
                                .child(div().text_size(px(18.)).child(title)),
                        )
                        .when_some(search_status, |element, status| {
                            element.child(
                                div()
                                    .id("start-search-status")
                                    .role(gpui::Role::Status)
                                    .aria_label(status.clone())
                                    .text_size(px(12.))
                                    .text_color(rgb(tokens.secondary_text))
                                    .child(status),
                            )
                        })
                        .child(
                            div()
                                .id("start-mode-results")
                                .role(gpui::Role::List)
                                .aria_label(if query_active {
                                    strings.search_results.clone()
                                } else {
                                    strings.all_apps.clone()
                                })
                                .children(list_results.into_iter().map(|result| {
                                    let icon = icons.get(&result.id).cloned().flatten();
                                    let focused = focused_id.as_deref() == Some(result.id.as_str());
                                    let activate_result = result.clone();
                                    let dismiss = self.dismiss.clone();
                                    let subtitle =
                                        query_active.then(|| result.subtitle.clone()).flatten();
                                    div()
                                        .id(format!("start:list:{}", result.id))
                                        .role(gpui::Role::ListItem)
                                        .aria_label(result.title.clone())
                                        .tab_index(0)
                                        .min_h(px(START_RESULT_MIN_HEIGHT))
                                        .px_3()
                                        .py_1()
                                        .rounded_md()
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .cursor_pointer()
                                        .when(focused, |element| element.bg(rgb(tokens.hover)))
                                        .hover(move |style| style.bg(rgb(tokens.hover)))
                                        .active(move |style| style.bg(rgb(tokens.pressed)))
                                        .focus_visible(move |style| {
                                            style.border_2().border_color(rgb(tokens.focus))
                                        })
                                        .on_mouse_up(MouseButton::Right, self.item_menu_listener(&result, cx))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.activate_result(activate_result.clone(), cx);
                                            this.close();
                                            this.flush_window_size(window);
                                            dismiss(window, cx);
                                        }))
                                        .child(start_icon_tile(icon, result.category.clone(), 32.0, tokens))
                                        .child(
                                            div().min_w_0().flex_1().child(result.title).when_some(
                                                subtitle,
                                                |element, subtitle| {
                                                    element.child(
                                                        div()
                                                            .text_size(px(11.))
                                                            .text_color(rgb(tokens.secondary_text))
                                                            .overflow_hidden()
                                                            .whitespace_nowrap()
                                                            .text_ellipsis()
                                                            .child(subtitle),
                                                    )
                                                },
                                            ),
                                        )
                                }))
                                .map(|content| {
                                    start_scroll_area(
                                        content,
                                        &self.results_scroll,
                                        &self.scrollbar_drag,
                                        tokens,
                                    )
                                }),
                        )
                        .when(all_apps_active, |element| {
                            element.child(
                                div()
                                    .id("start-back-home-edge")
                                    .absolute()
                                    .top(px(START_BACK_HEADER_HEIGHT))
                                    .bottom_0()
                                    .left(-edge)
                                    .w(edge)
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(rgb(tokens.subtle_surface)))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.back_to_home(window, cx);
                                    })),
                            )
                        }),
                )
            })
            .child(
                div()
                    .id("start-footer")
                    .h(px(52.))
                    .px_2()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(rgb(tokens.border))
                    .child(
                        div()
                            .id("start-account")
                            .role(gpui::Role::Button)
                            .aria_label(format!(
                                "{} {account_name}",
                                strings.account_prefix.clone()
                            ))
                            .tab_index(0)
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap_2()
                            .hover(move |style| style.bg(rgb(tokens.hover)))
                            .active(move |style| style.bg(rgb(tokens.pressed)))
                            .focus_visible(move |style| {
                                style.border_2().border_color(rgb(tokens.focus))
                            })
                            .on_click(move |_, _, _| {
                                account_activate(&settings_command(
                                    "ms-settings:yourinfo",
                                    &strings.account_prefix,
                                ));
                            })
                            .child(
                                div()
                                    .w(px(28.))
                                    .h(px(28.))
                                    .rounded_full()
                                    .bg(rgb(tokens.subtle_surface))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(account_initial),
                            )
                            .child(account_name),
                    )
                    .child(
                        div()
                            .id("start-footer-actions")
                            .role(gpui::Role::Group)
                            .aria_label(strings.footer_actions)
                            .flex()
                            .child(
                                div()
                                    .id("start-power")
                                    .role(gpui::Role::Button)
                                    .aria_label(strings.power)
                                    .tab_index(0)
                                    .w(px(40.))
                                    .h(px(40.))
                                    .rounded_md()
                                    .bg(rgb(tokens.subtle_surface))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(rgb(tokens.hover)))
                                    .active(move |style| style.bg(rgb(tokens.pressed)))
                                    .focus_visible(move |style| {
                                        style.border_2().border_color(rgb(tokens.focus))
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.model.toggle_power();
                                        cx.notify();
                                    }))
                                    .child("⏻"),
                            ),
                    ),
            )
            .when(power_open, |root| {
                root.child(
                    div()
                        .id("start-power-menu")
                        .role(gpui::Role::Menu)
                        .aria_label(strings.power_options)
                        .absolute()
                        .right(px(16.))
                        .bottom(px(66.))
                        .w(px(190.))
                        .p_1()
                        .rounded_lg()
                        .bg(rgb(tokens.surface))
                        .border_1()
                        .border_color(rgb(tokens.border))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .child(power_menu_item(
                            "start-sign-out",
                            strings.sign_out,
                            tokens,
                            sign_out,
                            StartPowerAction::SignOut,
                            cx,
                        ))
                        .child(power_menu_item(
                            "start-restart",
                            strings.restart,
                            tokens,
                            restart,
                            StartPowerAction::Restart,
                            cx,
                        ))
                        .child(power_menu_item(
                            "start-shut-down",
                            strings.shut_down,
                            tokens,
                            shut_down,
                            StartPowerAction::ShutDown,
                            cx,
                        )),
                )
            })
            .when_some(self.item_menu.as_ref(), |root, menu| {
                let pinned = self.model.pinned.iter().any(|item| item.id == menu.result.id);
                root.child(
                    div()
                        .id("start-item-menu-scrim")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss_item_menu(window, cx);
                        }))
                        .on_mouse_up(MouseButton::Right, cx.listener(|this, _, window, cx| {
                            this.dismiss_item_menu(window, cx);
                        })),
                )
                .child(
                    anchored().position(menu.position).snap_to_window().child(
                        div()
                            .id("start-item-menu")
                            .role(gpui::Role::Menu)
                            .aria_label(menu.result.title.clone())
                            .track_focus(&self.item_menu_focus)
                            .occlude()
                            .p_1()
                            .rounded_lg()
                            .bg(rgb(tokens.surface))
                            .border_1()
                            .border_color(rgb(tokens.border))
                            .shadow_lg()
                            .flex()
                            .flex_col()
                            .children(menu.actions.iter().copied().enumerate().map(|(index, action)| {
                                let (id, key) = match action {
                                    StartItemAction::Pin if pinned => ("start-item-menu-pin", "desktop-start-unpin-item"),
                                    StartItemAction::Pin => ("start-item-menu-pin", "desktop-start-pin-item"),
                                    StartItemAction::Reveal => ("start-item-menu-reveal", "menu-open-file-location"),
                                    StartItemAction::TaskbarPin if menu.taskbar_pin.as_ref().is_some_and(|(_, pinned)| *pinned) => {
                                        ("start-item-menu-taskbar-pin", "desktop-taskbar-unpin-item")
                                    }
                                    StartItemAction::TaskbarPin => ("start-item-menu-taskbar-pin", "desktop-taskbar-pin-item"),
                                };
                                let label = catalog.t(key);
                                div()
                                    .id(id)
                                    .role(gpui::Role::MenuItem)
                                    .aria_label(label.clone())
                                    .w(px(180.))
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .when(index == menu.selected, |item| item.bg(rgb(tokens.hover)))
                                    .hover(move |style| style.bg(rgb(tokens.hover)))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_item_menu(action, window, cx);
                                    }))
                                    .child(label)
                            })),
                    ),
                )
            })
    }
}

fn result_path(result: &SearchResult) -> Option<&Path> {
    let activation = &result.activation.id.0;
    let path = activation
        .strip_prefix("open:")
        .or_else(|| activation.strip_prefix("folder:"))?;
    let path = Path::new(path);
    path.is_absolute().then_some(path)
}

#[cfg(windows)]
const PIN_SOURCE_EXTENSIONS: &[&str] = &["exe", "lnk"];
/// Linux applications are desktop entries.
#[cfg(not(windows))]
const PIN_SOURCE_EXTENSIONS: &[&str] = &["desktop"];

fn taskbar_pin_source(result: &SearchResult) -> Option<&Path> {
    if result.category != SearchCategory::Application || !result.activation.enabled {
        return None;
    }
    let path = Path::new(result.activation.id.0.strip_prefix("open:")?);
    let extension = path.extension()?;
    (path.is_absolute()
        && PIN_SOURCE_EXTENSIONS
            .iter()
            .any(|pinnable| extension.eq_ignore_ascii_case(pinnable)))
        .then_some(path)
}

enum StartIconSource {
    File(std::path::PathBuf),
    Packaged(String),
}

impl StartIconSource {
    fn from_result(result: &SearchResult) -> Option<Self> {
        if let Some(aumid) = result.activation.id.0.strip_prefix("packaged:") {
            return Some(Self::Packaged(aumid.to_owned()));
        }
        result_path(result).map(|path| Self::File(path.to_path_buf()))
    }

    fn load(self) -> Option<shell_provider_protocol::IconData> {
        match self {
            Self::File(path) if path.exists() => {
                platform_win::common::icon::plain_shell_icon_for_path(&path, 32)
            }
            Self::Packaged(aumid) => {
                platform_win::common::start_search::packaged_application_icon(&aumid, 32)
            }
            Self::File(_) => None,
        }
    }
}

fn reveal_path(result: &SearchResult) -> Option<&str> {
    if !result.activation.enabled
        || !matches!(result.category, SearchCategory::File | SearchCategory::Application)
    {
        return None;
    }
    let path = result.activation.id.0.strip_prefix("open:")?;
    Path::new(path).is_absolute().then_some(path)
}

fn reveal_command(result: &SearchResult) -> Option<CommandDescriptor> {
    let path = reveal_path(result)?;
    let mut command = result.activation.clone();
    command.id.0 = format!("reveal:{path}");
    Some(command)
}

fn start_icon_tile(
    icon: Option<Arc<RenderImage>>,
    category: SearchCategory,
    edge: f32,
    tokens: StartVisualTokens,
) -> impl IntoElement {
    let fallback = match category {
        SearchCategory::Application => "APP",
        SearchCategory::Setting => "SET",
        SearchCategory::File => "FILE",
        SearchCategory::Command => "CMD",
    };
    let missing = icon.is_none();
    div()
        .w(px(edge))
        .h(px(edge))
        .flex_none()
        .rounded_md()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(tokens.subtle_surface))
        .text_color(rgb(tokens.text))
        .text_size(px(9.))
        .when_some(icon, |element, icon| {
            element.child(
                img(icon)
                    .w(px(edge))
                    .h(px(edge))
                    .object_fit(ObjectFit::Contain),
            )
        })
        .when(missing, |element| element.child(fallback))
}

fn power_menu_item(
    id: &'static str,
    label: String,
    tokens: StartVisualTokens,
    action: PowerAction,
    value: StartPowerAction,
    cx: &mut Context<StartView>,
) -> impl IntoElement {
    div()
        .id(id)
        .role(gpui::Role::MenuItem)
        .aria_label(label.clone())
        .tab_index(0)
        .px_3()
        .py_2()
        .rounded_md()
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(tokens.hover)))
        .active(move |style| style.bg(rgb(tokens.pressed)))
        .focus_visible(move |style| style.border_2().border_color(rgb(tokens.focus)))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.model.power_open = false;
            action(value);
            cx.notify();
        }))
        .child(label)
}

fn settings_command(uri: &str, label: &str) -> CommandDescriptor {
    CommandDescriptor {
        id: shell_provider_protocol::CommandId(format!("settings:{uri}")),
        label: label.into(),
        enabled: true,
        risk: shell_provider_protocol::CommandRisk::Normal,
        children: Vec::new(),
    }
}

fn utf16_to_byte(text: &str, offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units >= offset {
            return byte;
        }
        units += ch.len_utf16();
        if units > offset {
            return byte;
        }
    }
    text.len()
}

fn replace_utf16(text: &mut String, range: Range<usize>, replacement: &str) {
    let start = utf16_to_byte(text, range.start);
    let end = utf16_to_byte(text, range.end);
    text.replace_range(start..end, replacement);
}

impl EntityInputHandler for StartView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.model.displayed_query();
        let maximum = text.encode_utf16().count();
        let range = range.start.min(maximum)..range.end.min(maximum);
        *adjusted_range = Some(range.clone());
        Some(text[utf16_to_byte(&text, range.start)..utf16_to_byte(&text, range.end)].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let cursor = self.search_cursor_utf16();
        Some(UTF16Selection {
            range: self.model.selected_query_range().unwrap_or(cursor..cursor),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.model.marked_query_range()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.composition_cursor = None;
        if self.model.finish_query_composition(None) {
            self.schedule_search(cx);
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composition_cursor = None;
        if self.model.composition_replacement.is_some() {
            if self.model.finish_query_composition(Some(text)) {
                self.schedule_search(cx);
            }
            cx.notify();
            return;
        }
        if range.is_none() && text.is_empty() {
            return;
        }
        let range = self.model.take_query_edit_range(range);
        self.model.replace_query_text(range, text);
        self.schedule_search(cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composition_cursor = new_selected_range.map(|range| range.end);
        self.model.mark_query_text(range, new_text);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.search_caret.get().or(Some(element_bounds))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let Some(byte) = self.search_byte_at_point(point) else {
            return Some(self.search_cursor_utf16());
        };
        let text = self.model.displayed_query();
        let byte = text.floor_char_boundary(byte);
        Some(text[..byte].encode_utf16().count())
    }
}

impl Render for StartView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.render_probe == StartRenderProbe::BackgroundOnly {
            div().id("start-render-probe").size_full().bg(rgb(0x202020))
        } else {
            self.render_windows11(window, cx)
        }
    }
}
fn map_reason(reason: &str) -> StartFailure {
    if reason.contains("refus") || reason.contains("input") {
        StartFailure::Refused
    } else if reason.contains("trust") || reason.contains("identity") {
        StartFailure::UntrustedHost
    } else {
        StartFailure::Missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_replaces_selected_utf16_text_and_erases_whole_graphemes() {
        let mut model = StartModel::default();
        model.commit_query("中文👩‍💻");
        model.query_selected_all = true;
        assert_eq!(model.selected_query_range(), Some(0..7));
        let range = model.take_query_edit_range(None);
        assert!(model.selected_query_range().is_none());
        replace_utf16(&mut model.query, range, "=2+3");
        assert_eq!(model.query, "=2+3");

        model.commit_query("中文e\u{301}👩‍💻");
        assert!(model.erase_query_grapheme(false));
        assert_eq!(model.query, "中文e\u{301}");
        assert!(model.erase_query_grapheme(false));
        assert_eq!(model.query, "中文");
        model.query_selected_all = true;
        assert!(model.erase_query_grapheme(false));
        assert!(model.query.is_empty());
        assert!(model.selected_query_range().is_none());
    }

    #[test]
    fn result_icon_range_tracks_the_viewport_and_clamps_after_results_shrink() {
        assert_eq!(result_icon_range(0, 39, 600.0), 0..0);
        assert_eq!(result_icon_range(200, 0, 600.0), 0..16);
        assert_eq!(result_icon_range(200, 80, 600.0), 78..96);
        assert_eq!(result_icon_range(7, 80, 600.0), 4..7);
    }
    #[test]
    fn missing_refused_and_stale_are_truthful() {
        assert_eq!(
            StartControl::route(StartSource::Pointer),
            StartControl::route(StartSource::Keyboard)
        );
        assert_eq!(
            StartControl::route(StartSource::Keyboard),
            StartControl::route(StartSource::Accessibility)
        );
        assert_eq!(map_reason("start-input-failed"), StartFailure::Refused);
        assert_eq!(map_reason("missing"), StartFailure::Missing);
        let mut control = StartControl::default();
        assert!(matches!(
            control.revalidate_observation(1, "trusted.exe", true),
            StartAvailability::Available { .. }
        ));
        assert_eq!(
            control.revalidate_observation(2, "trusted.exe", true),
            StartAvailability::Unavailable(StartFailure::StaleHost)
        );
        assert_eq!(StartControl::shell_mode_fixture(), StartEffect::OwnedOpened)
    }

    fn result(id: &str, title: &str) -> SearchResult {
        use shell_provider_protocol::{CommandId, CommandRisk, SearchCategory};
        SearchResult {
            id: id.into(),
            title: title.into(),
            subtitle: None,
            category: SearchCategory::Application,
            score_milli: 0,
            activation: CommandDescriptor {
                id: CommandId(format!("open:{id}")),
                label: "Open".into(),
                enabled: true,
                risk: CommandRisk::Normal,
                children: Vec::new(),
            },
        }
    }

    #[test]
    fn warm_menu_waits_for_background_restore_when_saved_items_are_missing() {
        let catalog = [
            result("settings:display", "Display"),
            result("packaged:fixture!App", "Packaged app"),
        ];
        let mut snapshot = StartSnapshot {
            initialized: true,
            pinned_ids: vec![catalog[1].id.clone()],
            recent_ids: vec![catalog[0].id.clone()],
        };
        assert!(snapshot.items_available(&catalog));

        snapshot.recent_ids.push(r"path:C:\Fixture\example.txt".into());
        assert!(!snapshot.items_available(&catalog));
    }

    #[test]
    fn file_location_command_preserves_the_selected_path() {
        #[cfg(windows)]
        let (file, folder, app) = (r"D:\下載 報告一.txt", r"D:\下載 報告", r"D:\開始選單\應用程式.lnk");
        #[cfg(not(windows))]
        let (file, folder, app) = ("/下載 報告一.txt", "/下載 報告", "/開始選單/應用程式.desktop");
        let mut item = result(r"D:下載 報告一.txt", "一");
        assert!(reveal_command(&item).is_none());
        item.category = SearchCategory::File;
        assert!(reveal_command(&item).is_none());
        item.activation.id.0 = format!("open:{file}");
        assert_eq!(reveal_command(&item).unwrap().id.0, format!("reveal:{file}"));
        item.activation.enabled = false;
        assert!(reveal_command(&item).is_none());
        item.activation.enabled = true;
        item.activation.id.0 = format!("folder:{folder}");
        assert!(reveal_command(&item).is_none());
        item.category = SearchCategory::Application;
        item.activation.id.0 = format!("open:{app}");
        assert_eq!(reveal_command(&item).unwrap().id.0, format!("reveal:{app}"));
        item.activation.id.0 = "packaged:Example!App".into();
        assert!(reveal_command(&item).is_none());
    }

    #[test]
    fn resize_persistence_ignores_initial_coalesces_and_retries_failure() {
        let limits = StartResizeLimits {
            minimum_width: 420,
            minimum_height: 360,
            maximum_width: 1200,
            maximum_height: 900,
        };
        assert_eq!(limits.clamp((100, 1000)), (420, 900));
        assert_eq!(limits.clamp((812, 634)), (812, 634));
        let mut state = StartResizePersistence::default();
        state.initialize((640, 720));
        assert_eq!(state.observe((640, 720)), None);
        assert_eq!(state.pending(), None);
        let stale = state.observe((700, 680)).expect("first generation");
        let latest = state.observe((812, 634)).expect("latest generation");
        assert_eq!(state.pending_for_generation(stale), None);
        assert_eq!(state.pending_for_generation(latest), Some((812, 634)));
        assert_eq!(state.pending(), Some((812, 634)));
        assert_eq!(state.pending(), Some((812, 634)), "failed save retries");
        state.mark_persisted((812, 634));
        assert_eq!(state.pending(), None);
        assert_eq!(state.observe((812, 634)), None);
    }

    #[test]
    fn query_caret_edits_complete_graphemes_and_survives_search_updates() {
        let mut start = StartModel::default();
        start.commit_query("甲e\u{301}👩‍💻乙");
        start.move_query_cursor(false);
        start.move_query_cursor(false);
        assert_eq!(&start.query[..start.query_cursor()], "甲e\u{301}");
        assert!(start.erase_query_grapheme(true));
        assert_eq!(start.query, "甲e\u{301}乙");

        let range = start.take_query_edit_range(None);
        start.replace_query_text(range, "新");
        start.schedule_query(Instant::now());
        assert_eq!(start.query, "甲e\u{301}新乙");
        assert_eq!(&start.query[..start.query_cursor()], "甲e\u{301}新");
        assert!(start.erase_query_grapheme(false));
        assert!(start.erase_query_grapheme(false));
        assert_eq!(start.query, "甲乙");
        assert_eq!(&start.query[..start.query_cursor()], "甲");
    }

    #[test]
    fn ime_cancellation_keeps_the_selected_query_until_commit() {
        let mut start = StartModel::default();
        start.open();
        let query = start.commit_query("原本 😀");
        start.query_selected_all = true;
        start.mark_query_text(None, "注");
        start.mark_query_text(None, "注音");
        assert_eq!(start.displayed_query(), "注音");
        assert_eq!(start.marked_query_range(), Some(0..2));
        assert_eq!(start.query, "原本 😀");
        assert_eq!(start.generation, query.generation);

        assert!(!start.finish_query_composition(Some("")));
        assert_eq!(start.displayed_query(), "原本 😀");
        assert_eq!(start.selected_query_range(), Some(0..5));
        assert_eq!(start.marked_query_range(), None);

        start.composition_changed("設");
        assert!(start.finish_query_composition(Some("設定")));
        assert_eq!(start.query, "設定");
        assert_eq!(start.marked_query_range(), None);
        assert_eq!(start.selected_query_range(), None);
    }

    #[test]
    fn ime_composition_preserves_text_on_both_sides_of_a_utf16_range() {
        let mut start = StartModel::default();
        start.commit_query("前😀後");
        start.mark_query_text(Some(1..3), "輸入");
        assert_eq!(start.displayed_query(), "前輸入後");
        assert_eq!(start.marked_query_range(), Some(1..3));
        assert!(start.finish_query_composition(None));
        assert_eq!(start.query, "前輸入後");
        assert_eq!(&start.query[..start.query_cursor()], "前輸入");
        start.mark_query_text(None, "法");
        assert_eq!(start.displayed_query(), "前輸入法後");
    }

    #[test]
    fn owned_start_ime_generation_merge_navigation_and_accessibility() {
        let mut start = StartModel::default();
        start.open();
        start.mark_query_text(None, "設");
        assert_eq!(start.generation, 0);
        let now = Instant::now();
        start.commit_text("pending", now);
        assert!(
            start
                .take_debounced_query(now + Duration::from_millis(49))
                .is_none()
        );
        assert!(start.take_debounced_query(now + SEARCH_DEBOUNCE).is_some());
        let first = start.commit_query("term");
        let second = start.commit_query("terminal");
        assert!(second.generation > first.generation);
        assert!(!start.accept_batch(SearchBatch {
            generation: first.generation,
            provider: SearchProvider::Applications,
            state: SearchProviderState::Complete,
            results: vec![result("old", "old")]
        }));
        assert!(start.accept_batch(SearchBatch {
            generation: second.generation,
            provider: SearchProvider::Applications,
            state: SearchProviderState::Complete,
            results: vec![result("terminal", "Terminal")]
        }));
        assert_eq!(start.results().len(), 1);
        assert!(start.activate_focused().is_some());
        assert_eq!(start.accessibility_nodes()[0].role, "listitem");
        let focused = start.focused_result().unwrap();
        start.record_recent(focused.clone());
        assert!(start.toggle_pin(focused.clone()));
        assert!(!start.toggle_pin(focused));
        let snapshot = start.snapshot();
        assert!(snapshot.initialized);
        assert_eq!(snapshot.recent_ids, vec!["terminal"]);
        start.close();
        assert!(!start.open);
    }

    #[test]
    fn incremental_search_keeps_the_focused_result_when_new_matches_rank_higher() {
        let mut start = StartModel::default();
        start.open();
        let query = start.commit_query("net");
        start.accept_batch(SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Settings,
            state: SearchProviderState::Complete,
            results: vec![result("settings", "Manage Network")],
        });
        start.accept_batch(SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Files,
            state: SearchProviderState::Complete,
            results: vec![result("file", "Net")],
        });
        assert_eq!(start.results()[0].id, "file");
        assert_eq!(start.focused_result().unwrap().id, "settings");
        let now = Instant::now();
        start.commit_text("other", now);
        assert!(!start.accept_batch(SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Applications,
            state: SearchProviderState::Complete,
            results: vec![result("stale", "Network")],
        }));
        assert!(start.results().is_empty());
    }

    #[test]
    fn applications_precede_folders_and_take_the_automatic_focus() {
        let folder = |id: &str, title: &str| {
            let mut folder = result(id, title);
            folder.category = SearchCategory::File;
            folder
        };
        for moved in [false, true] {
            let mut start = StartModel::default();
            start.open();
            start.record_recent(folder("folder:recent", "Blender files"));
            let query = start.commit_query("blender");
            for (provider, results) in [
                (
                    SearchProvider::Files,
                    vec![folder("folder:a", "blender"), folder("folder:b", "Blender Foundation")],
                ),
                (
                    SearchProvider::Applications,
                    vec![result("path:z", "Blender 5.2"), result("path:y", "Uninstall Blender")],
                ),
            ] {
                if moved && provider == SearchProvider::Applications {
                    start.move_focus(1);
                }
                assert!(start.accept_batch(SearchBatch {
                    generation: query.generation,
                    provider,
                    state: SearchProviderState::Complete,
                    results,
                }));
            }
            assert_eq!(
                start.results().iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
                ["path:z", "path:y", "folder:recent", "folder:a", "folder:b"]
            );
            assert_eq!(
                start.focused_result().unwrap().id,
                if moved { "folder:a" } else { "path:z" }
            );
        }
    }

    #[test]
    fn clearing_search_returns_to_the_previous_page_and_rejects_late_results() {
        let mut start = StartModel::default();
        start.open();
        start.set_catalogs(vec![], vec![], vec![result("app", "Terminal")]);
        start.show_all_apps();
        let query = start.commit_query("report");
        assert!(start.accept_batch(SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Files,
            state: SearchProviderState::Streaming,
            results: vec![result("first", "Report draft")],
        }));
        let now = Instant::now();
        start.commit_text("", now);
        assert_eq!(start.page, StartPage::AllApps);
        assert!(start.take_debounced_query(now + SEARCH_DEBOUNCE).is_none());
        assert!(!start.accept_batch(SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Files,
            state: SearchProviderState::Complete,
            results: vec![result("late", "Report final")],
        }));
        assert_eq!(start.results().iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["app"]);
    }

    #[test]
    fn launcher_history_matches_before_providers_and_merges_once() {
        let mut start = StartModel::default();
        start.open();
        let mut saved = result("saved-report", "Annual summary");
        saved.subtitle = Some(r"C:\Reports\年度報告".into());
        start.record_recent(saved.clone());
        start.record_recent(result("unrelated", "Windows Settings"));

        let query = start.commit_query("報告");
        assert_eq!(start.focused_result().unwrap().id, saved.id);
        assert!(start.accept_batch(SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Files,
            state: SearchProviderState::Complete,
            results: vec![saved, result("new-report", "產業報告")],
        }));
        assert_eq!(
            start.results().iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
            ["saved-report", "new-report"]
        );
        assert_eq!(start.focused_result().unwrap().id, "saved-report");
        start.commit_query("=報告");
        assert!(start.results().is_empty());
    }

    #[test]
    fn calculations_are_immediate_and_replace_the_previous_search() {
        let mut start = StartModel::default();
        start.open();
        let previous = start.commit_query("network");
        let now = Instant::now();
        start.commit_text("= 2 * (3 + 4)", now);
        assert!(start.take_debounced_query(now + SEARCH_DEBOUNCE).is_none());
        let calculation = start.focused_result().unwrap();
        assert_eq!(calculation.title, "14");
        assert!(!start.toggle_pin(calculation));
        assert!(!start.accept_batch(SearchBatch {
            generation: previous.generation,
            provider: SearchProvider::Settings,
            state: SearchProviderState::Complete,
            results: vec![result("network", "Network")],
        }));
        assert_eq!(start.results()[0].title, "14");
        start.commit_text("network", now);
        assert!(start.results().is_empty());
        assert!(start.take_debounced_query(now + SEARCH_DEBOUNCE).is_some());
    }

    #[test]
    fn absolute_paths_only_schedule_the_file_provider() {
        let mut start = StartModel::default();
        #[cfg(windows)]
        let paths = [r"C:\下載", "\"D:\\指定 目錄\\檔案.txt\""];
        #[cfg(not(windows))]
        let paths = ["/下載", "\"/指定 目錄/檔案.txt\""];
        for path in paths {
            assert_eq!(start.commit_query(path).providers, [SearchProvider::Files]);
        }
        assert_eq!(
            start.commit_query("下載").providers,
            [SearchProvider::Applications, SearchProvider::Files, SearchProvider::Settings]
        );
    }

    #[test]
    fn home_all_apps_and_power_are_bounded_sorted_and_dismissible() {
        let catalog = (0..20)
            .rev()
            .map(|index| result(&format!("app-{index:02}"), &format!("App {index:02}")))
            .collect::<Vec<_>>();
        let mut start = StartModel::default();
        start.open();
        let recent = (0..8)
            .map(|index| result(&format!("recent-{index}"), &format!("Recent {index}")))
            .collect();
        start.set_catalogs(catalog[..15].to_vec(), recent, catalog.clone());
        assert_eq!(start.home_pins().len(), 12);
        assert_eq!(start.recommendations().len(), 6);
        start.show_all_apps();
        assert_eq!(start.page, StartPage::AllApps);
        let all = start.all_apps_results();
        assert_eq!(all.len(), 20);
        assert!(all.windows(2).all(|pair| pair[0].title <= pair[1].title));
        start.toggle_power();
        assert!(start.power_open);
        assert!(start.dismiss_power());
        assert!(!start.power_open);
        start.show_home();
        assert_eq!(start.page, StartPage::Home);
    }

    #[test]
    fn app_categories_cover_the_catalog_and_filter_keyboard_results() {
        let mut start = StartModel::default();
        start.open();
        start.set_catalogs(
            Vec::new(),
            Vec::new(),
            vec![
                result("browser", "Firefox"),
                result("editor", "Visual Studio Code"),
                result("art", "Blender"),
                result("d", "Unclassified D"),
                result("c", "Unclassified C"),
                result("b", "Unclassified B"),
                result("a", "Unclassified A"),
            ],
        );
        let groups = &start.application_groups;
        assert_eq!(groups.values().map(|group| group.count).sum::<usize>(), 7);
        let other = &groups[&StartAppCategory::Other];
        assert_eq!(other.count, 4);
        let preview_ids = other.preview_indices.iter()
            .map(|&index| start.all_apps[index].id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(preview_ids, ["a", "b", "c"]);
        start.show_category(StartAppCategory::Other);
        assert_eq!(start.results().len(), 4);
        start.show_category(StartAppCategory::Development);
        assert_eq!(start.focused_result().unwrap().id, "editor");
        assert_eq!(start.results().len(), 1);
        start.show_all_apps();
        assert_eq!(start.results().len(), 7);
    }

    #[test]
    fn application_order_refreshes_when_the_catalog_changes() {
        let terminal = result("terminal", "Windows Terminal");
        let browser = result("browser", "Firefox");
        let mut setting = result("display", "Display");
        setting.category = SearchCategory::Setting;
        let mut start = StartModel::default();
        start.open();
        start.set_catalogs(Vec::new(), Vec::new(), vec![terminal.clone(), setting.clone()]);
        start.show_all_apps();
        assert_eq!(start.results(), vec![&terminal]);

        start.set_catalogs(
            Vec::new(),
            Vec::new(),
            vec![setting.clone(), terminal.clone(), browser.clone()],
        );
        assert_eq!(start.results(), vec![&browser, &terminal]);
        start.show_category(StartAppCategory::Development);
        assert_eq!(start.results(), vec![&terminal]);

        start.set_catalogs(Vec::new(), Vec::new(), vec![browser.clone(), setting]);
        assert!(start.results().is_empty());
        assert!(!start.application_groups.contains_key(&StartAppCategory::Development));
        start.show_all_apps();
        assert_eq!(start.results(), vec![&browser]);
    }

    #[test]
    fn catalog_scroll_anchor_tracks_the_visible_application_across_a_merge() {
        let visible = result("visible", "Zulu");
        let existing = result("existing", "Beta");
        let inserted = result("inserted", "Alpha");
        let anchor = CatalogScrollAnchor {
            id: visible.id.clone(),
            index: 1,
        };
        assert_eq!(anchor.target_index(&[existing.clone(), visible.clone()]), None);
        assert_eq!(
            anchor.target_index(&[inserted.clone(), existing.clone(), visible]),
            Some(2)
        );
        assert_eq!(anchor.target_index(&[inserted, existing]), None);
    }

    #[test]
    fn available_packaged_apps_keep_home_items_and_category_focus_until_catalog_completion() {
        let mut model = StartModel::default();
        model.open();
        let mut pinned = result("saved-settings", "Settings");
        pinned.category = SearchCategory::Setting;
        let recent = result("saved-recent", "Recent");
        let classic = result("classic-tools", "AAA Tools");
        let calculator = result("packaged:microsoft.windowscalculator_8wekyb3d8bbwe!app", "小算盤");
        let snapshot = StartSnapshot {
            initialized: true,
            pinned_ids: vec![pinned.id.clone(), calculator.id.clone()],
            recent_ids: vec![recent.id.clone()],
        };
        model.set_catalogs(vec![pinned.clone()], vec![recent.clone()], vec![pinned.clone()]);
        model.show_category(StartAppCategory::Utilities);
        model.show_available_packaged_apps(std::slice::from_ref(&calculator));
        assert_eq!(model.pinned, [pinned.clone()]);
        assert_eq!(model.recent, [recent.clone()]);
        assert_eq!(model.focused_result(), Some(calculator.clone()));

        let focused_id = model.focused_result().map(|result| result.id);
        StartView::apply_catalog(
            &mut model,
            vec![pinned.clone(), recent.clone(), classic.clone(), calculator.clone()],
            &snapshot,
        );
        model.reconcile_result_focus(focused_id);
        assert_eq!(model.pinned, [pinned, calculator.clone()]);
        assert_eq!(model.recent, [recent]);
        assert_eq!(model.results()[0].id, classic.id);
        assert_eq!(model.focused_result(), Some(calculator.clone()));
        assert_eq!(model.results().iter().filter(|item| item.id == calculator.id).count(), 1);
    }

    #[test]
    fn refreshing_packaged_apps_replaces_the_previous_package_entries() {
        let mut model = StartModel::default();
        model.open();
        let classic = result("classic", "Desktop application");
        let previous = result("packaged:fixture!app", "Previous title");
        let updated = result(&previous.id, "Updated title");
        model.set_application_catalog(vec![classic.clone(), previous]);

        model.show_available_packaged_apps(&[updated.clone()]);
        assert_eq!(model.all_apps, [classic.clone(), updated]);
        model.show_available_packaged_apps(&[]);
        assert_eq!(model.all_apps, [classic]);
    }

    #[test]
    fn localized_packaged_apps_group_by_identity_and_keep_their_catalog_name() {
        let mut calculator = result("packaged:microsoft.windowscalculator_8wekyb3d8bbwe!app", "小算盤");
        calculator.activation.id.0 = "packaged:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into();
        let paint = result("packaged:microsoft.paint_8wekyb3d8bbwe!app", "小畫家");
        let terminal = result("packaged:microsoft.windowsterminal_8wekyb3d8bbwe!app", "終端機");
        let xbox = result("packaged:microsoft.gamingapp_8wekyb3d8bbwe!microsoft.xbox.app", "遊戲中心");
        let todo = result("packaged:microsoft.todos_8wekyb3d8bbwe!app", "待辦事項");
        let different_publisher = result("packaged:microsoft.windowscalculator_0123456789abc!app", "其他應用");
        let mut start = StartModel::default();
        start.open();
        start.set_catalogs(Vec::new(), Vec::new(), vec![
            calculator.clone(), paint.clone(), terminal.clone(), xbox.clone(), todo.clone(), different_publisher.clone(),
        ]);
        for (category, app) in [
            (StartAppCategory::Utilities, &calculator),
            (StartAppCategory::Creativity, &paint),
            (StartAppCategory::Development, &terminal),
            (StartAppCategory::Games, &xbox),
            (StartAppCategory::Productivity, &todo),
            (StartAppCategory::Other, &different_publisher),
        ] {
            start.show_category(category);
            assert_eq!(start.results(), vec![app]);
        }

        let english = matching_packaged_apps("Calculator", std::slice::from_ref(&calculator))
            .next().unwrap();
        assert_eq!(english.title, "Calculator");
        assert_eq!(english.subtitle.as_deref(), Some("小算盤"));
        assert_eq!(english.activation, calculator.activation);
        assert_eq!(matching_packaged_apps("小算盤", std::slice::from_ref(&calculator)).next(), Some(calculator.clone()));
        start.record_recent(english.clone());
        assert_eq!(start.recommendations()[0].title, "小算盤");
        assert!(start.toggle_pin(english));
        assert_eq!(start.home_pins()[0].title, "小算盤");
    }

    #[test]
    fn query_temporarily_overrides_page_without_changing_pins() {
        let catalog = vec![result("alpha", "Alpha"), result("beta", "Beta")];
        let mut start = StartModel::default();
        start.open();
        start.set_catalogs(catalog.clone(), Vec::new(), catalog);
        start.show_all_apps();
        let pins = start.snapshot().pinned_ids;
        let query = start.commit_query("alpha");
        assert!(start.accept_batch(SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Applications,
            state: SearchProviderState::Complete,
            results: vec![result("alpha", "Alpha")],
        }));
        assert_eq!(start.results().len(), 1);
        start.commit_query("");
        assert_eq!(start.page, StartPage::AllApps);
        assert_eq!(start.snapshot().pinned_ids, pins);
    }

    #[test]
    fn windows11_view_contract_has_sections_icons_and_collapsed_power() {
        let source = include_str!("start.rs");
        for required in [
            "windows11-start-surface",
            "start-pinned-grid",
            "start-recommended",
            "start-all-apps-page",
            "start-search-results",
            "start-account",
            "start-power",
            "start-power-menu",
            "render_icons_for",
            "StartStrings::from_catalog(catalog)",
            "StartVisualTokens::new",
            ".hover(move |style|",
            ".active(move |style|",
            ".focus_visible(move |style|",
            "high-contrast",
        ] {
            assert!(
                source.contains(required),
                "missing Start contract: {required}"
            );
        }
        let footer_start = source.find(".id(\"start-footer\")").unwrap();
        let footer_end = source[footer_start..].find(".when(power_open").unwrap() + footer_start;
        let footer = &source[footer_start..footer_end];
        assert!(!footer.contains("start-settings"));
        assert_eq!(footer.matches(".id(\"start-power\")").count(), 1);
        assert!(footer.contains(".w(px(40.))"));
        assert!(footer.contains(".h(px(40.))"));
        assert!(footer.contains(".h(px(52.))"));
        assert!(source.contains("return self.render_windows11(window, cx)"));
        let model = StartModel::default();
        assert!(!model.power_open);
    }

    #[test]
    fn start_strings_are_complete_localized_and_fall_back_to_english() {
        let zh = StartStrings::from_locale(Some("zh-TW"));
        assert_eq!(zh.start, "開始");
        assert_eq!(zh.search_placeholder, "搜尋應用程式、設定及檔案");
        assert_eq!(zh.all_apps, "所有應用程式");
        assert_eq!(zh.power_options, "電源選項");
        assert_eq!(zh.shut_down, "關機");
        let english = StartStrings::from_locale(Some("en-US"));
        assert_eq!(english.start, "Start");
        assert_eq!(english.all_apps, "All apps");
        assert_eq!(
            StartStrings::from_locale(Some("ar-SA")).start,
            english.start
        );
        for value in [
            zh.start,
            zh.search_placeholder,
            zh.pinned,
            zh.all_apps,
            zh.recommended,
            zh.recent_empty,
            zh.back_to_pinned,
            zh.search_results,
            zh.account_prefix,
            zh.settings,
            zh.power,
            zh.footer_actions,
            zh.power_options,
            zh.sign_out,
            zh.restart,
            zh.shut_down,
        ] {
            assert!(!value.trim().is_empty());
            assert!(value.chars().count() <= 32);
        }
    }

    #[test]
    fn start_visual_tokens_keep_high_contrast_geometry_distinct() {
        let light = StartVisualTokens::new(DesktopAppearance::Light);
        let dark = StartVisualTokens::new(DesktopAppearance::Dark);
        let contrast = StartVisualTokens::new(DesktopAppearance::HighContrast);
        assert_ne!(light.panel, light.surface);
        assert_ne!(light.hover, light.pressed);
        assert_ne!(dark.panel, light.panel);
        assert_ne!(dark.text, light.text);
        assert_eq!(contrast.panel, 0x000000);
        assert_eq!(contrast.border, 0xffffff);
        assert_eq!(contrast.focus, 0xffff00);
        assert_ne!(contrast.hover, contrast.pressed);
    }

    #[test]
    fn path_result_is_eligible_for_native_start_icon() {
        let executable = std::env::current_exe().unwrap();
        let mut item = result("fixture", "Fixture");
        item.activation.id.0 = format!("open:{}", executable.display());
        assert_eq!(result_path(&item), Some(executable.as_path()));
    }
}
