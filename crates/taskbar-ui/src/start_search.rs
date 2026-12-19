use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures::{
    future::{Either, select},
    lock::Mutex,
};
use gpui::BackgroundExecutor;
use platform_win::common::start_search::{
    default_application_roots, discover_applications, resolve_launcher_path, search_provider,
};
use shell_provider_protocol::{
    SearchBatch, SearchProvider, SearchProviderState, SearchQuery, SearchResult, Validate,
};

pub(crate) const SEARCH_DEBOUNCE: Duration = Duration::from_millis(50);
pub(crate) const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Default)]
pub struct StartSearch {
    applications: Arc<Mutex<()>>,
    files: Arc<Mutex<()>>,
    catalog: Arc<Mutex<Option<(Instant, Vec<SearchResult>)>>>,
}

impl StartSearch {
    pub(crate) async fn application_catalog(&self) -> Vec<SearchResult> {
        let mut catalog = self.catalog.lock().await;
        if let Some((updated, apps)) = catalog.as_ref()
            && updated.elapsed() < Duration::from_secs(30)
        {
            return apps.clone();
        }
        let apps = discover_applications(&default_application_roots(), 240);
        *catalog = Some((Instant::now(), apps.clone()));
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
        let gate = match provider {
            SearchProvider::Applications => Some(Arc::clone(&self.applications)),
            SearchProvider::Files => Some(Arc::clone(&self.files)),
            SearchProvider::Settings => None,
        };
        let generation = query.generation;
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
            // Each filesystem provider admits at most one active scan across
            // Start windows. Waiting for a cancelled scan never blocks a worker.
            let _scan = match gate.as_ref() {
                Some(gate) => Some(gate.lock().await),
                None => None,
            };
            let path =
                if provider == SearchProvider::Files && state() == SearchProviderState::Complete {
                    resolve_launcher_path(&query.text)
                } else {
                    None
                };
            let results = match path {
                Some(path) => vec![path],
                None => search_provider(&query, provider, || {
                    state() == SearchProviderState::Complete
                }),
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

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{executor::block_on, pin_mut};
    use gpui::Platform;

    #[test]
    fn settings_arrive_while_files_wait_and_remain_available_after_timeout() {
        let platform = gpui_windows::WindowsPlatform::new(true).unwrap();
        let background = platform.background_executor();
        let search = StartSearch::default();
        let _blocked_files = search.files.try_lock().unwrap();
        let query = Arc::new(SearchQuery {
            generation: 1,
            text: "display".into(),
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
            eprintln!("settings available after {:.2?}", start.elapsed());
            let files = files.await;
            assert_eq!(files.state, SearchProviderState::TimedOut);
            assert!(files.results.is_empty());
            assert_eq!(settings.results[0].id, "settings:display");
        });
    }

    #[test]
    fn a_superseded_query_skips_provider_work() {
        let platform = gpui_windows::WindowsPlatform::new(true).unwrap();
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
