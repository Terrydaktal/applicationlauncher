use super::*;

impl App {
    pub(super) fn panel_results(&mut self, query: &str) -> FilteredSearchResults {
        let mut result = FilteredSearchResults::default();
        if query.is_empty() {
            self.filtered_search_cache = None;
            result.apps = self.default_apps();
            if self.mode == LauncherMode::Windows {
                result.windows = self.default_windows_cache.get(
                    self.windows
                        .iter()
                        .filter(|window| self.window_list.includes(&window.id)),
                    self.order_windows_by_last_activation,
                );
            }
            return result;
        }
        let key = filtered_search_cache_key(
            self.mode,
            query,
            self.show_system_settings_modules,
            self.order_windows_by_last_activation,
            self.pinned_apps_generation,
            self.apps_generation,
            self.windows_generation,
        );
        if let Some(cache) = self
            .filtered_search_cache
            .as_ref()
            .filter(|cache| cache.key == key)
        {
            return cache.results.clone();
        }
        if let Some((base, typo)) = search_queries(query) {
            let apps = ranked_app_matches(
                &self.apps,
                &self.app_search_documents,
                &self.pinned_apps,
                self.show_system_settings_modules,
                &base,
                &typo,
                self.field_rank_model.as_ref(),
            );
            result.app_title_is_typos =
                Arc::new(apps.iter().map(|item| item.title_is_typo).collect());
            result.app_display_titles =
                Arc::new(apps.iter().map(|item| item.display_title.clone()).collect());
            result.app_highlight_segments = Arc::new(
                apps.iter()
                    .map(|item| item.highlight_segments.clone())
                    .collect(),
            );
            result.app_name_highlight_segments = Arc::new(
                apps.iter()
                    .map(|item| title_highlight_segments(&item.app.name, query))
                    .collect(),
            );
            result.apps = Arc::new(
                apps.into_iter()
                    .map(|item| (item.app, item.is_pinned))
                    .collect(),
            );
            if self.mode == LauncherMode::Windows {
                self.rebuild_window_search_documents();
                let windows = ranked_window_matches(
                    &self.windows,
                    &self.window_search_documents,
                    &base,
                    &typo,
                    self.field_rank_model.as_ref(),
                    self.order_windows_by_last_activation,
                    |window| self.window_list.includes(&window.id),
                );
                result.window_title_is_typos =
                    Arc::new(windows.iter().map(|item| item.title_is_typo).collect());
                result.window_display_titles = Arc::new(
                    windows
                        .iter()
                        .map(|item| item.display_title.clone())
                        .collect(),
                );
                result.window_highlight_segments = Arc::new(
                    windows
                        .iter()
                        .map(|item| item.highlight_segments.clone())
                        .collect(),
                );
                result.windows = Arc::new(windows.into_iter().map(|item| item.window).collect());
            }
        }
        self.filtered_search_cache = Some(FilteredSearchCache {
            key,
            results: result.clone(),
        });
        result
    }
}
