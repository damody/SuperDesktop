use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use explorer_i18n::{AppLocale, Catalog};
use futures::{
    future::{Either, select},
    lock::Mutex,
};
use gpui::{BackgroundExecutor, RenderImage};
use platform_win::common::start_search::{
    default_application_roots, discover_applications, explicit_launcher_path, indexed_launcher_result,
    known_launcher_folder, packaged_applications, resolve_launcher_path, search_provider,
    settings_catalog,
};
use shell_provider_protocol::{
    SearchBatch, SearchProvider, SearchProviderState, SearchQuery, SearchResult, Validate,
    rank_search_results,
};

use crate::start::StartAppCategory;

pub(crate) const SEARCH_DEBOUNCE: Duration = Duration::from_millis(50);
pub(crate) const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);
const KNOWN_FOLDER_TIMEOUT: Duration = Duration::from_millis(150);
const INDEX_QUERY_TIMEOUT: Duration = Duration::from_millis(1400);
const APPLICATION_CATALOG_LIMIT: usize = 240;
const APPLICATION_CATALOG_LIFETIME: Duration = Duration::from_secs(30);
const APPLICATION_ICON_LIMIT: usize = 64;
const MISSING_APPLICATION_ICON_LIFETIME: Duration = Duration::from_secs(5);

type IndexedPaths = dyn Fn(&str, Instant, &AtomicBool) -> Vec<std::path::PathBuf> + Send + Sync;
type ApplicationCatalog = Option<(Instant, Vec<SearchResult>)>;
type ApplicationIcon = Option<Arc<RenderImage>>;

pub(crate) struct CachedHomeCatalog {
    pub items: Vec<SearchResult>,
    pub fresh: bool,
}

#[derive(Default)]
struct ApplicationIcons(BTreeMap<String, (Instant, ApplicationIcon)>);

impl ApplicationIcons {
    fn get(&mut self, id: &str, now: Instant) -> Option<ApplicationIcon> {
        let (loaded, icon) = self.0.get(id)?;
        let lifetime = if icon.is_some() {
            APPLICATION_CATALOG_LIFETIME
        } else {
            MISSING_APPLICATION_ICON_LIFETIME
        };
        if now.saturating_duration_since(*loaded) >= lifetime {
            self.0.remove(id);
            return None;
        }
        Some(icon.clone())
    }

    fn insert(&mut self, id: String, icon: ApplicationIcon, now: Instant) {
        self.0.insert(id, (now, icon));
        if self.0.len() > APPLICATION_ICON_LIMIT
            && let Some((oldest, _)) = self.0.iter().min_by_key(|(_, (loaded, _))| *loaded)
        {
            let oldest = oldest.clone();
            self.0.remove(&oldest);
        }
    }
}

#[derive(Clone, Default)]
pub struct StartSearch {
    applications: Arc<Mutex<ApplicationCatalog>>,
    packaged: Arc<Mutex<ApplicationCatalog>>,
    application_scan: Arc<Mutex<()>>,
    packaged_scan: Arc<Mutex<()>>,
    application_icons: Arc<Mutex<ApplicationIcons>>,
    files: Arc<Mutex<()>>,
    explicit_paths: Arc<Mutex<()>>,
    known_folders: Arc<Mutex<()>>,
    settings_locale: Option<Catalog>,
    live_settings_locale: bool,
    indexed_paths: Option<Arc<IndexedPaths>>,
    index_gate: Arc<Mutex<()>>,
}

impl StartSearch {
    pub fn with_indexed_paths(
        indexed_paths: impl Fn(&str, Instant, &AtomicBool) -> Vec<std::path::PathBuf>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            indexed_paths: Some(Arc::new(indexed_paths)),
            ..Self::default()
        }
    }

    pub fn with_settings_locale(mut self, catalog: Catalog) -> Self {
        self.settings_locale = Some(catalog);
        self
    }

    /// Follows the language chosen in SuperDesktop settings as it changes.
    pub fn with_live_settings_locale(mut self) -> Self {
        self.live_settings_locale = true;
        self
    }

    fn current_settings_locale(&self) -> Catalog {
        if self.live_settings_locale {
            return crate::taskbar_settings::live_desktop_catalog();
        }
        self.settings_locale.unwrap_or(Catalog::new(AppLocale::En))
    }

    pub fn settings_catalog(&self) -> Vec<SearchResult> {
        localized_settings("", self.current_settings_locale())
    }

    pub(crate) fn cached_application_icon(&self, id: &str) -> Option<ApplicationIcon> {
        self.application_icons.try_lock()?.get(id, Instant::now())
    }

    pub(crate) fn cache_application_icons(
        &self,
        icons: impl IntoIterator<Item = (String, ApplicationIcon)>,
    ) {
        if let Some(mut cache) = self.application_icons.try_lock() {
            let now = Instant::now();
            for (id, icon) in icons {
                cache.insert(id, icon, now);
            }
        }
    }

    pub(crate) fn cached_home_catalog(&self) -> Option<CachedHomeCatalog> {
        // The Start button must remain responsive if either source is refreshing.
        let applications = self.applications.try_lock()?;
        let packaged = self.packaged.try_lock()?;
        let (application_time, applications) = applications.as_ref()?;
        let (package_time, packaged) = packaged.as_ref()?;
        let fresh = application_time.elapsed() < APPLICATION_CATALOG_LIFETIME
            && package_time.elapsed() < APPLICATION_CATALOG_LIFETIME;
        let mut items = self.settings_catalog();
        items.extend(applications.iter().chain(packaged).cloned());
        Some(CachedHomeCatalog { items, fresh })
    }

    fn can_query_index(&self, query: &SearchQuery) -> bool {
        let text = query.text.trim();
        self.indexed_paths.is_some()
            && text.len() <= 512
            && text.chars().take(2).count() == 2
            && !text.contains(['/', '\\', ':', '"'])
            && !text.chars().any(char::is_control)
    }

    pub(crate) async fn run_files(
        &self,
        query: Arc<SearchQuery>,
        cancelled: Arc<AtomicBool>,
        deadline: Instant,
        background: &BackgroundExecutor,
        publish: impl Fn(SearchBatch),
    ) -> SearchBatch {
        let known_folder = async {
            let Some(batch) = self
                .run_known_folder(&query, &cancelled, deadline, background)
                .await
            else {
                return false;
            };
            publish(batch);
            true
        };
        let local = async {
            let mut batch = self
                .run(
                    Arc::clone(&query),
                    SearchProvider::Files,
                    Arc::clone(&cancelled),
                    deadline,
                    background,
                )
                .await;
            let state = batch.state;
            if !batch.results.is_empty() {
                batch.state = SearchProviderState::Streaming;
                publish(batch);
            }
            state
        };
        let indexed = async {
            if !self.can_query_index(&query) || query.validate().is_err() {
                return false;
            }
            let mut batch = self
                .run_indexed_files(Arc::clone(&query), Arc::clone(&cancelled), deadline, background)
                .await;
            if batch.results.is_empty() {
                return false;
            }
            batch.state = SearchProviderState::Streaming;
            publish(batch);
            true
        };
        let (known_found, local_state, indexed_found) = futures::join!(known_folder, local, indexed);
        let state = if cancelled.load(Ordering::Relaxed) {
            SearchProviderState::Cancelled
        } else if known_found || indexed_found {
            SearchProviderState::Complete
        } else {
            local_state
        };
        SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Files,
            state,
            results: Vec::new(),
        }
    }

    pub(crate) async fn run_applications(
        &self,
        query: Arc<SearchQuery>,
        cancelled: Arc<AtomicBool>,
        deadline: Instant,
        background: &BackgroundExecutor,
        publish: impl Fn(SearchBatch),
    ) -> SearchBatch {
        let provider = SearchProvider::Applications;
        if query.validate().is_err() {
            return self.run(query, provider, cancelled, deadline, background).await;
        }
        let classic = async {
            let mut batch = self
                .run(Arc::clone(&query), provider, Arc::clone(&cancelled), deadline, background)
                .await;
            let state = batch.state;
            if !batch.results.is_empty() {
                batch.state = SearchProviderState::Streaming;
                publish(batch);
            }
            state
        };
        let packaged = async {
            if cancelled.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }
            let search = self.clone();
            let work = background.spawn(async move { search.packaged_catalog().await });
            let Either::Left((catalog, _)) = select(
                work,
                background.timer(deadline.saturating_duration_since(Instant::now())),
            )
            .await
            else {
                return None;
            };
            if cancelled.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }
            let mut results = matching_packaged_apps(&query.text, &catalog).collect::<Vec<_>>();
            if results.is_empty() {
                return Some(false);
            }
            rank_search_results(&query.text, &mut results, &Default::default());
            results.truncate(query.max_results);
            publish(SearchBatch {
                generation: query.generation,
                provider,
                state: SearchProviderState::Streaming,
                results,
            });
            Some(true)
        };
        let (classic_state, packaged_found) = futures::join!(classic, packaged);
        let state = if cancelled.load(Ordering::Relaxed) {
            SearchProviderState::Cancelled
        } else {
            match packaged_found {
                Some(true) => SearchProviderState::Complete,
                Some(false) => classic_state,
                None => SearchProviderState::TimedOut,
            }
        };
        SearchBatch { generation: query.generation, provider, state, results: Vec::new() }
    }

    async fn run_known_folder(
        &self,
        query: &SearchQuery,
        cancelled: &AtomicBool,
        deadline: Instant,
        background: &BackgroundExecutor,
    ) -> Option<SearchBatch> {
        let catalog = self.current_settings_locale();
        let (name, title) = known_folder_title(&query.text, catalog)?;
        if cancelled.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return None;
        }
        let gate = Arc::clone(&self.known_folders);
        let work = background.spawn(async move {
            // A slow redirected folder must not block the normal file provider
            // or allow overlapping shortcut lookups.
            let _scan = gate.try_lock()?;
            let mut result = known_launcher_folder(name)?;
            result.title = title;
            Some(result)
        });
        let deadline = deadline.min(Instant::now() + KNOWN_FOLDER_TIMEOUT);
        let Either::Left((Some(result), _)) =
            select(work, background.timer(deadline.saturating_duration_since(Instant::now()))).await
        else {
            return None;
        };
        if cancelled.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return None;
        }
        Some(SearchBatch {
            generation: query.generation,
            provider: SearchProvider::Files,
            state: SearchProviderState::Streaming,
            results: vec![result],
        })
    }

    async fn run_indexed_files(
        &self,
        query: Arc<SearchQuery>,
        cancelled: Arc<AtomicBool>,
        deadline: Instant,
        background: &BackgroundExecutor,
    ) -> SearchBatch {
        let indexed_paths = self.indexed_paths.clone();
        let gate = Arc::clone(&self.index_gate);
        let generation = query.generation;
        let work = background.spawn(async move {
            let _active = gate.lock().await;
            let deadline = deadline.min(Instant::now() + INDEX_QUERY_TIMEOUT);
            let results = indexed_paths
                .filter(|_| !cancelled.load(Ordering::Relaxed) && Instant::now() < deadline)
                .map(|paths| {
                    paths(query.text.trim(), deadline, &cancelled)
                        .iter()
                        .take_while(|_| {
                            !cancelled.load(Ordering::Relaxed) && Instant::now() < deadline
                        })
                        .filter_map(|path| indexed_launcher_result(path))
                        .take(query.max_results)
                        .collect()
                })
                .unwrap_or_default();
            SearchBatch {
                generation,
                provider: SearchProvider::Files,
                state: SearchProviderState::Complete,
                results,
            }
        });
        match select(
            work,
            background.timer(deadline.saturating_duration_since(Instant::now())),
        )
        .await
        {
            Either::Left((batch, _)) => batch,
            Either::Right(((), _)) => SearchBatch {
                generation,
                provider: SearchProvider::Files,
                state: SearchProviderState::TimedOut,
                results: Vec::new(),
            },
        }
    }

    pub(crate) async fn application_catalog(&self) -> Vec<SearchResult> {
        let _scan = self.application_scan.lock().await;
        if let Some(apps) = fresh_application_catalog(&*self.applications.lock().await) {
            return apps.to_vec();
        }
        let apps = discover_applications(&default_application_roots(), APPLICATION_CATALOG_LIMIT);
        *self.applications.lock().await = Some((Instant::now(), apps.clone()));
        apps
    }

    pub(crate) async fn packaged_catalog(&self) -> Vec<SearchResult> {
        let _scan = self.packaged_scan.lock().await;
        if let Some(apps) = fresh_application_catalog(&*self.packaged.lock().await) {
            return apps.to_vec();
        }
        let apps = packaged_applications();
        *self.packaged.lock().await = Some((Instant::now(), apps.clone()));
        apps
    }

    pub(crate) async fn run(
        &self,
        query: Arc<SearchQuery>,
        provider: SearchProvider,
        cancelled: Arc<AtomicBool>,
        deadline: Instant,
        background: &BackgroundExecutor,
    ) -> SearchBatch {
        if query.validate().is_err() {
            return SearchBatch {
                generation: query.generation,
                provider,
                state: SearchProviderState::Failed,
                results: Vec::new(),
            };
        }
        let applications = Arc::clone(&self.applications);
        let application_scan = Arc::clone(&self.application_scan);
        let files = Arc::clone(&self.files);
        let explicit_paths = Arc::clone(&self.explicit_paths);
        let generation = query.generation;
        let settings_locale = self.current_settings_locale();
        let state = move || {
            if cancelled.load(Ordering::Relaxed) {
                SearchProviderState::Cancelled
            } else if Instant::now() >= deadline {
                SearchProviderState::TimedOut
            } else {
                SearchProviderState::Complete
            }
        };
        let work = background.spawn(async move {
            let scan = || {
                search_provider(&query, provider, || state() == SearchProviderState::Complete)
            };
            let results = match provider {
                SearchProvider::Applications => {
                    // The menu and application searches share a single directory scan.
                    let _scan = application_scan.lock().await;
                    if state() == SearchProviderState::Complete {
                        let cached = fresh_application_catalog(&*applications.lock().await)
                            .and_then(|apps| cached_application_results(&query, apps));
                        cached.unwrap_or_else(scan)
                    } else {
                        Vec::new()
                    }
                }
                SearchProvider::Files if explicit_launcher_path(&query.text).is_some() => {
                    // A directory scan only matches item names, never a full path.
                    let _lookup = explicit_paths.lock().await;
                    if state() == SearchProviderState::Complete {
                        resolve_launcher_path(&query.text).into_iter().collect()
                    } else {
                        Vec::new()
                    }
                }
                SearchProvider::Files => {
                    let _scan = files.lock().await;
                    if state() == SearchProviderState::Complete {
                        scan()
                    } else {
                        Vec::new()
                    }
                }
                SearchProvider::Settings => {
                    let mut settings = localized_settings(&query.text, settings_locale);
                    settings.truncate(query.max_results);
                    settings
                }
            };
            let state = state();
            SearchBatch {
                generation,
                provider,
                state,
                results: if state == SearchProviderState::Complete {
                    results
                } else {
                    Vec::new()
                },
            }
        });
        match select(
            work,
            background.timer(deadline.saturating_duration_since(Instant::now())),
        )
        .await
        {
            Either::Left((batch, _)) => batch,
            // The UI can publish a timeout even if a filesystem call is still
            // waiting in the OS. The worker stops at the next cancellation check.
            Either::Right(((), _)) => SearchBatch {
                generation,
                provider,
                state: SearchProviderState::TimedOut,
                results: Vec::new(),
            },
        }
    }
}

pub(crate) fn matching_packaged_apps<'a>(
    query: &str,
    apps: &'a [SearchResult],
) -> impl Iterator<Item = SearchResult> + 'a {
    let needle = query.trim().to_lowercase();
    apps.iter().filter_map(move |app| {
        if needle.is_empty() {
            return None;
        }
        if app.title.to_lowercase().contains(&needle) {
            return Some(app.clone());
        }
        let (_, alias) = StartAppCategory::packaged_details(app)?;
        if !alias.to_ascii_lowercase().contains(&needle) {
            return None;
        }
        let mut result = app.clone();
        result.subtitle = Some(std::mem::replace(&mut result.title, alias.into()));
        Some(result)
    })
}

fn fresh_application_catalog(catalog: &ApplicationCatalog) -> Option<&[SearchResult]> {
    let (updated, apps) = catalog.as_ref()?;
    (updated.elapsed() < APPLICATION_CATALOG_LIFETIME).then_some(apps.as_slice())
}

fn cached_application_results(
    query: &SearchQuery,
    apps: &[SearchResult],
) -> Option<Vec<SearchResult>> {
    // A capped menu may omit matches. A miss can also be a newly installed app.
    if apps.len() >= APPLICATION_CATALOG_LIMIT {
        return None;
    }
    let needle = query.text.trim().to_lowercase();
    let mut results = apps
        .iter()
        .filter(|app| {
            app.activation
                .id
                .0
                .strip_prefix("open:")
                .and_then(|path| std::path::Path::new(path).file_name())
                .is_some_and(|name| name.to_string_lossy().to_lowercase().contains(&needle))
        })
        .cloned()
        .collect::<Vec<_>>();
    if results.is_empty() {
        return None;
    }
    rank_search_results(&query.text, &mut results, &Default::default());
    results.truncate(query.max_results);
    Some(results)
}

fn known_folder_title(query: &str, catalog: Catalog) -> Option<(&'static str, String)> {
    let query = query.trim();
    [
        ("Desktop", "desktop-start-folder-desktop"),
        ("Documents", "desktop-start-folder-documents"),
        ("Downloads", "desktop-start-folder-downloads"),
    ]
    .into_iter()
    .find_map(|(name, key)| {
        let localized = catalog.t(key);
        if query == localized {
            Some((name, localized))
        } else if query.eq_ignore_ascii_case(name) {
            Some((name, name.to_owned()))
        } else {
            None
        }
    })
}

fn localized_settings(query: &str, catalog: Catalog) -> Vec<SearchResult> {
    let query = query.trim().to_lowercase();
    let subtitle = catalog.t("desktop-start-settings");
    let mut results = settings_catalog();
    results.retain_mut(|result| {
        let Some(setting) = result.id.strip_prefix("settings:") else {
            return false;
        };
        let key = format!("desktop-start-setting-{setting}");
        let title = catalog.t(&key);
        // Keep the original English title searchable in localized Start menus.
        let matches = result.title.to_lowercase().contains(&query)
            || (title != key && title.to_lowercase().contains(&query));
        if title != key {
            result.title = title;
        }
        result.subtitle = Some(subtitle.clone());
        matches
    });
    if !query.is_empty() {
        rank_search_results(&query, &mut results, &Default::default());
        for result in &mut results {
            // Settings retained solely by the English title remain valid substring matches.
            result.score_milli = result.score_milli.max(600);
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{executor::block_on, pin_mut};
    use gpui::Platform;

    #[cfg(windows)]
    fn test_platform() -> gpui_windows::WindowsPlatform {
        gpui_windows::WindowsPlatform::new(true).unwrap()
    }

    #[cfg(target_os = "linux")]
    fn test_platform() -> std::rc::Rc<dyn Platform> {
        gpui_linux::current_platform(true)
    }

    #[test]
    fn shared_application_icons_bound_storage_and_expire_failed_lookups_first() {
        let mut cache = ApplicationIcons::default();
        let now = Instant::now();
        for index in 0..=APPLICATION_ICON_LIMIT {
            cache.insert(index.to_string(), None, now + Duration::from_millis(index as u64));
        }
        assert_eq!(cache.0.len(), APPLICATION_ICON_LIMIT);
        assert!(cache.get("0", now).is_none());

        let image = Arc::new(RenderImage::new(Vec::new()));
        let mut cache = ApplicationIcons::default();
        cache.insert("ready".into(), Some(Arc::clone(&image)), now);
        cache.insert("missing".into(), None, now);
        assert_eq!(cache.get("missing", now), Some(None));
        let aged = now + MISSING_APPLICATION_ICON_LIFETIME;
        assert!(cache.get("missing", aged).is_none());
        assert!(Arc::ptr_eq(&cache.get("ready", aged).flatten().unwrap(), &image));
        assert!(cache.get("ready", now + APPLICATION_CATALOG_LIFETIME).is_none());
    }

    #[test]
    fn home_catalog_reuses_previous_sources_after_expiry_without_waiting_for_a_lock() {
        let search = StartSearch::default();
        let classic = settings_catalog().remove(0);
        let mut packaged = classic.clone();
        packaged.id = "packaged:fixture!App".into();
        let mut applications = search.applications.try_lock().unwrap();
        *applications = Some((Instant::now(), vec![classic.clone()]));
        *search.packaged.try_lock().unwrap() = Some((Instant::now(), vec![packaged.clone()]));
        assert!(search.cached_home_catalog().is_none());
        drop(applications);
        let mut expected = search.settings_catalog();
        expected.extend([classic, packaged]);
        let cached = search.cached_home_catalog().unwrap();
        assert!(cached.fresh);
        assert_eq!(cached.items, expected);
        search.packaged.try_lock().unwrap().as_mut().unwrap().0 =
            Instant::now() - APPLICATION_CATALOG_LIFETIME;
        let _application_refresh = search.application_scan.try_lock().unwrap();
        let _packaged_refresh = search.packaged_scan.try_lock().unwrap();
        let expired = search.cached_home_catalog().unwrap();
        assert!(!expired.fresh);
        assert_eq!(expired.items, expected);
    }

    #[test]
    fn application_search_reuses_fresh_catalog_matches_and_preserves_shortcut_names() {
        let platform = test_platform();
        let background = platform.background_executor();
        let search = StartSearch::default();
        let mut app = settings_catalog().remove(0);
        app.id = "path:c:\\fixture\\番茄 筆記.lnk".into();
        app.title = "番茄 筆記".into();
        app.category = shell_provider_protocol::SearchCategory::Application;
        app.activation.id.0 = r"open:C:\fixture\番茄 筆記.lnk".into();
        *search.applications.try_lock().unwrap() = Some((Instant::now(), vec![app.clone()]));

        let query = Arc::new(SearchQuery {
            generation: 8,
            text: "筆記.LNK".into(),
            max_results: 100,
            providers: vec![SearchProvider::Applications],
        });
        let result = block_on(search.run(
            Arc::clone(&query),
            SearchProvider::Applications,
            Arc::new(AtomicBool::new(false)),
            Instant::now() + SEARCH_TIMEOUT,
            &background,
        ));
        assert_eq!(result.state, SearchProviderState::Complete);
        assert_eq!(result.generation, 8);
        assert_eq!(result.results.len(), 1);
        assert_eq!(result.results[0].activation, app.activation);

        let capped = vec![app.clone(); APPLICATION_CATALOG_LIMIT];
        assert!(cached_application_results(&query, &capped).is_none());
        let missing = SearchQuery { text: "new application".into(), ..(*query).clone() };
        assert!(cached_application_results(&missing, std::slice::from_ref(&app)).is_none());
        let expired = Some((Instant::now() - APPLICATION_CATALOG_LIFETIME, vec![app]));
        assert!(fresh_application_catalog(&expired).is_none());
    }

    #[test]
    fn known_folder_aliases_are_exact_and_use_the_search_language() {
        let zh = Catalog::new(AppLocale::ZhTw);
        assert_eq!(known_folder_title(" 下載 ", zh), Some(("Downloads", "下載".into())));
        assert_eq!(known_folder_title("DOWNLOADS", zh), Some(("Downloads", "Downloads".into())));
        assert_eq!(known_folder_title("文件", zh), Some(("Documents", "文件".into())));
        assert_eq!(known_folder_title("桌面", zh), Some(("Desktop", "桌面".into())));
        assert!(known_folder_title("下載報告", zh).is_none());
    }

    #[test]
    fn application_catalogs_publish_matches_independently() {
        let platform = test_platform();
        let background = platform.background_executor();
        let mut classic = settings_catalog().remove(0);
        classic.id = r"path:c:\fixture\calculator.lnk".into();
        classic.title = "Calculator desktop".into();
        classic.category = shell_provider_protocol::SearchCategory::Application;
        classic.activation.id.0 = r"open:C:ixtureCalculator.lnk".into();
        let mut packaged = classic.clone();
        packaged.id = "packaged:microsoft.windowscalculator_8wekyb3d8bbwe!app".into();
        packaged.title = "小算盤".into();
        packaged.activation.id.0 = "packaged:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into();

        for block_classic in [true, false] {
            let search = StartSearch::default();
            *search.applications.try_lock().unwrap() = Some((Instant::now(), vec![classic.clone()]));
            *search.packaged.try_lock().unwrap() = Some((Instant::now(), vec![packaged.clone()]));
            let blocked_gate = if block_classic { &search.applications } else { &search.packaged };
            let _blocked = blocked_gate.try_lock().unwrap();
            let expected = if block_classic { &packaged.id } else { &classic.id };
            let query = Arc::new(SearchQuery {
                generation: 10,
                text: "Calculator".into(),
                max_results: 10,
                providers: vec![SearchProvider::Applications],
            });
            let (send, receive) = futures::channel::oneshot::channel();
            let send = std::cell::Cell::new(Some(send));
            block_on(async {
                let all = search.run_applications(
                    query,
                    Arc::new(AtomicBool::new(false)),
                    Instant::now() + Duration::from_secs(1),
                    &background,
                    |batch| send.take().unwrap().send(batch).unwrap(),
                );
                pin_mut!(all);
                let Either::Right((Ok(first), all)) = select(all, receive).await else {
                    panic!("the available application source did not publish before the other timed out");
                };
                assert_eq!(first.state, SearchProviderState::Streaming);
                assert_eq!(first.generation, 10);
                assert_eq!(first.results.len(), 1);
                assert_eq!(&first.results[0].id, expected);
                let terminal = all.await;
                assert!(terminal.results.is_empty());
                assert_eq!(
                    terminal.state,
                    if block_classic { SearchProviderState::Complete } else { SearchProviderState::TimedOut }
                );
            });
        }
    }

    #[test]
    fn explicit_path_arrives_while_a_directory_scan_holds_the_files_gate() {
        let platform = test_platform();
        let background = platform.background_executor();
        let search = StartSearch::default();
        let _blocked_scan = search.files.try_lock().unwrap();
        let directory = std::env::current_dir().unwrap();
        let text = format!("\"{}{}\"", directory.display(), std::path::MAIN_SEPARATOR);
        let result = resolve_launcher_path(&text).unwrap();
        assert!(result.activation.id.0.starts_with("folder:"));
        let query = Arc::new(SearchQuery {
            generation: 9,
            text,
            max_results: 10,
            providers: vec![SearchProvider::Files],
        });
        let published = std::cell::Cell::new(false);
        let batch = block_on(search.run_files(
            query,
            Arc::new(AtomicBool::new(false)),
            Instant::now() + SEARCH_TIMEOUT,
            &background,
            |batch| {
                assert_eq!(batch.generation, 9);
                assert_eq!(batch.results, [result.clone()]);
                published.set(true);
            },
        ));
        assert_eq!(batch.state, SearchProviderState::Complete);
        assert!(published.get());
    }

    #[test]
    fn missing_explicit_path_does_not_wait_for_a_directory_scan() {
        let platform = test_platform();
        let background = platform.background_executor();
        let search = StartSearch::default();
        let _blocked_scan = search.files.try_lock().unwrap();
        let missing_path = std::env::current_exe().unwrap().join("不存在的檔案.txt");
        let query = Arc::new(SearchQuery {
            generation: 10,
            text: format!("\"{}\"", missing_path.display()),
            max_results: 10,
            providers: vec![SearchProvider::Files],
        });
        let batch = block_on(search.run_files(
            query,
            Arc::new(AtomicBool::new(false)),
            Instant::now() + SEARCH_TIMEOUT,
            &background,
            |_| panic!("a missing path must not publish a result"),
        ));
        assert_eq!(batch.state, SearchProviderState::Complete);
        assert!(batch.results.is_empty());
    }

    #[test]
    fn indexed_files_arrive_while_local_scan_is_blocked() {
        let platform = test_platform();
        let background = platform.background_executor();
        let directory = std::env::current_dir().unwrap();
        let search = StartSearch::with_indexed_paths(move |_, _, _| vec![directory.clone()]);
        let blocked_files = search.files.try_lock().unwrap();
        let (published, indexed_result) = futures::channel::oneshot::channel();
        let published = std::cell::Cell::new(Some(published));
        let query = Arc::new(SearchQuery {
            generation: 7,
            text: "superdesktop-index-fixture".into(),
            max_results: 100,
            providers: vec![SearchProvider::Files],
        });
        block_on(async {
            let all = search.run_files(
                query,
                Arc::new(AtomicBool::new(false)),
                Instant::now() + SEARCH_TIMEOUT,
                &background,
                |batch| {
                    if let Some(published) = published.take() {
                        published.send(batch).unwrap();
                    }
                },
            );
            pin_mut!(all);
            let Either::Right((Ok(indexed), all)) = select(all, indexed_result).await else {
                panic!("index failed to publish while the local scan waited");
            };
            assert_eq!(indexed.state, SearchProviderState::Streaming);
            assert_eq!(indexed.generation, 7);
            assert!(indexed.results[0].activation.id.0.starts_with("folder:"));

            let complete = all.await;
            assert_eq!(complete.state, SearchProviderState::Complete);
            drop(blocked_files);
        });
    }

    #[test]
    fn indexed_results_use_the_launcher_folder_route_and_skip_cancelled_queries() {
        let platform = test_platform();
        let directory = std::env::current_dir().unwrap();
        let search = StartSearch::with_indexed_paths(move |query, _, _| {
            assert_eq!(query, "folder");
            vec![directory.clone()]
        });
        let query = Arc::new(SearchQuery {
            generation: 3,
            text: "folder".into(),
            max_results: 100,
            providers: vec![SearchProvider::Files],
        });
        assert!(search.can_query_index(&query));
        let absolute_path = SearchQuery {
            text: r"C:\Documents".into(),
            ..(*query).clone()
        };
        assert!(!search.can_query_index(&absolute_path));
        let background = platform.background_executor();
        let batch = block_on(search.run_indexed_files(
            Arc::clone(&query),
            Arc::new(AtomicBool::new(false)),
            Instant::now() + SEARCH_TIMEOUT,
            &background,
        ));
        assert_eq!(batch.generation, 3);
        assert!(batch.results[0].activation.id.0.starts_with("folder:"));
        let cancelled = block_on(search.run_indexed_files(
            query,
            Arc::new(AtomicBool::new(true)),
            Instant::now() + SEARCH_TIMEOUT,
            &background,
        ));
        assert!(cancelled.results.is_empty());
    }

    #[test]
    fn settings_arrive_while_files_wait_and_remain_available_after_timeout() {
        let platform = test_platform();
        let background = platform.background_executor();
        let search = StartSearch::default().with_settings_locale(Catalog::new(AppLocale::ZhTw));
        let _blocked_files = search.files.try_lock().unwrap();
        let query = Arc::new(SearchQuery {
            generation: 1,
            text: "顯示".into(),
            max_results: 100,
            providers: vec![SearchProvider::Settings, SearchProvider::Files],
        });
        let cancelled = Arc::new(AtomicBool::new(false));
        let start = Instant::now();
        let deadline = start + SEARCH_TIMEOUT;
        block_on(async {
            let files = search.run(
                Arc::clone(&query),
                SearchProvider::Files,
                Arc::clone(&cancelled),
                deadline,
                &background,
            );
            let settings = search.run(
                query,
                SearchProvider::Settings,
                cancelled,
                deadline,
                &background,
            );
            pin_mut!(files, settings);
            let Either::Right((settings, files)) = select(files, settings).await else {
                panic!("file timeout arrived before settings");
            };
            assert_eq!(settings.state, SearchProviderState::Complete);
            assert_eq!(settings.results[0].id, "settings:display");
            assert_eq!(settings.results[0].title, "顯示設定");
            #[cfg(windows)]
            assert_eq!(settings.results[0].activation.id.0, "settings:ms-settings:display");
            #[cfg(not(windows))]
            assert_eq!(settings.results[0].activation.id.0, "settings:gnome-control-center:display");
            eprintln!("settings available after {:.2?}", start.elapsed());
            let files = files.await;
            assert_eq!(files.state, SearchProviderState::TimedOut);
            assert!(files.results.is_empty());
            assert_eq!(settings.results[0].id, "settings:display");
        });
    }

    #[test]
    fn localized_setting_titles_keep_english_queries_and_saved_ids_working() {
        let catalog = Catalog::new(AppLocale::ZhTw);
        let results = localized_settings("display", catalog);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "顯示設定");
        assert_eq!(results[0].subtitle.as_deref(), Some("設定"));
        assert_eq!(results[0].score_milli, 600);
        let all = StartSearch::default().with_settings_locale(catalog).settings_catalog();
        assert!(all.iter().any(|result| result.id == results[0].id && result.title == results[0].title));
    }

    #[test]
    fn a_superseded_query_skips_provider_work() {
        let platform = test_platform();
        let batch = block_on(StartSearch::default().run(
            Arc::new(SearchQuery {
                generation: 4,
                text: "display".into(),
                max_results: 100,
                providers: vec![SearchProvider::Settings],
            }),
            SearchProvider::Settings,
            Arc::new(AtomicBool::new(true)),
            Instant::now() + SEARCH_TIMEOUT,
            &platform.background_executor(),
        ));
        assert_eq!(batch.generation, 4);
        assert_eq!(batch.state, SearchProviderState::Cancelled);
        assert!(batch.results.is_empty());
    }
}
