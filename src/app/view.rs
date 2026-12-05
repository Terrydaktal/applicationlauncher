use super::*;

pub(super) fn window_update_action(
    ui: &mut egui::Ui,
    window: &WindowInfo,
) -> Option<InfoUpdateTarget> {
    let update = terminal_maintenance::window_update_target(window);
    let update_clicked = ui
        .add_enabled(update.is_some(), egui::Button::new("Update window"))
        .on_hover_text("Choose whether to update this xfce4-terminal window or all outdated terminal windows in place, preserving their position and size.")
        .on_disabled_hover_text("In-place window updates are currently supported only for xfce4-terminal.")
        .clicked();
    update.filter(|_| update_clicked)
}

pub(super) fn launcher_modal_open(ctx: &egui::Context) -> bool {
    ctx.memory(|memory| memory.top_modal_layer().is_some())
        || crate::popups::window_update_dialog_is_open(ctx)
}

pub(super) fn open_window_count_label(ui: &egui::Ui, count: usize) -> (egui::Label, f32) {
    let galley = ui.painter().layout_no_wrap(
        count.to_string(),
        egui::FontId::proportional(12.0),
        egui::Color32::from_gray(140),
    );
    let width = galley.size().x;
    (egui::Label::new(galley).selectable(false), width)
}

pub(super) struct SearchBarResponse {
    pub search: egui::Response,
    pub ordering: egui::Response,
    pub history: egui::Response,
    pub settings: egui::Response,
    #[cfg(test)]
    pub icon_rect: egui::Rect,
    #[cfg(test)]
    pub count_rect: egui::Rect,
}

pub(super) fn search_bar(
    ui: &mut egui::Ui,
    query: &mut String,
    mode: LauncherMode,
    window_count: usize,
    order_by_last_activation: bool,
) -> egui::InnerResponse<SearchBarResponse> {
    egui::Frame {
        fill: egui::Color32::from_rgba_unmultiplied(255, 255, 255, 10),
        corner_radius: egui::CornerRadius::same(8),
        inner_margin: egui::Margin::symmetric(12, 8),
        stroke: egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 15),
        ),
        ..Default::default()
    }
    .show(ui, |ui| {
        ui.horizontal(|ui| {
            let _icon = ui.label(
                egui::RichText::new("🔍")
                    .size(18.0)
                    .color(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
            );
            ui.add_space(4.0);
            // Lay out controls from the padded edge, leaving their actual remainder for search.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let settings = ui
                    .button(
                        egui::RichText::new("⚙")
                            .size(16.0)
                            .color(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 190)),
                    )
                    .on_hover_text("Settings");
                let history = ui
                    .button(egui::RichText::new("H").size(15.0))
                    .on_hover_text("Window history and sessions (F9)");
                let ordering = ui
                    .add(
                        egui::Button::new(egui::RichText::new("↕").size(16.0))
                            .selected(order_by_last_activation),
                    )
                    .on_hover_text("Order windows by last activation, newest first");
                let (count_label, _) = open_window_count_label(ui, window_count);
                let _count = ui.add(count_label).on_hover_text("Open windows");
                ui.add_space(8.0);
                let hint_text = match mode {
                    LauncherMode::Apps => "Search applications...",
                    LauncherMode::Windows => "Search open windows...",
                };
                let search = ui.add(
                    egui::TextEdit::singleline(query)
                        .hint_text(hint_text)
                        .desired_width(ui.available_width())
                        .frame(false)
                        .font(egui::FontId::proportional(16.0)),
                );
                SearchBarResponse {
                    search,
                    ordering,
                    history,
                    settings,
                    #[cfg(test)]
                    icon_rect: _icon.rect,
                    #[cfg(test)]
                    count_rect: _count.rect,
                }
            })
            .inner
        })
        .inner
    })
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        applicationlauncher::observe! { applicationlauncher::observability::sample_gui_frame(input); }
        let ignored = self.ime_input_filter.filter(input);
        if ignored != 0 {
            applicationlauncher::observe! { applicationlauncher::observability::add(
                applicationlauncher::observability::Counter::IgnoredIdleImeEvents,
                ignored as u64,
            ); }
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Some(cpu_usage) = frame.info().cpu_usage {
            let cpu_micros = (cpu_usage.max(0.0) * 1_000_000.0)
                .min(u32::MAX as f32)
                .round() as u32;
            self.last_frame_cpu_micros
                .store(cpu_micros, Ordering::Relaxed);
        }
        self.flush_settings_save();
        if let Some(deadline) = self.settings_save_deadline {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
        // Track window size changes in memory
        let current_size = ctx.viewport_rect().size();
        if !self.info_only_host.enabled
            && ((current_size.x - self.width).abs() > 1.0
                || (current_size.y - self.height).abs() > 1.0)
        {
            self.width = current_size.x;
            self.height = current_size.y;
        }

        let mut handled_focus_launcher = false;
        let mut focus_requested = false;
        let mut deployment_warnings = None;
        let mut shutdown_requested = false;
        let mut ui_event_count = 0;
        for _ in 0..UI_EVENTS_PER_FRAME {
            let Ok(event) = self.ui_event_rx.try_recv() else {
                break;
            };
            ui_event_count += 1;
            match event {
                UiEvent::FocusLauncher {
                    source_changes_pending,
                    symbols_unarchived,
                } => {
                    focus_requested = true;
                    deployment_warnings = Some((source_changes_pending, symbols_unarchived));
                }
                UiEvent::ShutdownLauncher => {
                    shutdown_requested = true;
                }
                UiEvent::ShowWindowInfoRequested => self.info_only_host.request_started(),
                UiEvent::ShowWindowInfo(result) => {
                    self.info_only_host.request_finished();
                    match result {
                        Ok(window) => self.open_window_info_popup(ctx, window),
                        Err(error) => self.open_info_error_popup(ctx, error),
                    }
                }
            }
        }
        if shutdown_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if focus_requested {
            self.reveal_launcher_from_info(ctx);
            handled_focus_launcher = true;
            self.info_popups.cancel_focus_requests();
            if let Some((source_pending, symbols_unarchived)) = deployment_warnings {
                self.source_changes_pending = source_pending;
                self.symbols_unarchived = symbols_unarchived;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::AlwaysOnTop,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
            request_launcher_foreground();
            self.search_focus_until = Some(Instant::now() + Duration::from_millis(1200));
            self.search_query.clear();
            self.selected_index = 0;
            self.side_panel_selected_index = 0;
            self.last_selected_window_id = None;
            self.scroll_to_first_window_on_focus = self.mode == LauncherMode::Windows;
            self.active_pane = if self.mode == LauncherMode::Windows {
                ActivePane::Windows
            } else {
                ActivePane::Apps
            };
            self.start_background_app_load();
            self.start_terminal_metadata_refresh();
        }

        self.deployment_warning_timer.update(
            Instant::now(),
            ctx.input(|input| input.focused),
            focus_requested,
        );

        if ui_event_count == UI_EVENTS_PER_FRAME || handled_focus_launcher {
            ctx.request_repaint();
        }
        self.process_popup_events();
        let modal_open = launcher_modal_open(ctx);
        while let Ok(status) = self.tracker_status_receiver.try_recv() {
            self.recovery_prompt = status.recovery_pending;
        }

        match self
            .process_tree_cache_receiver
            .as_ref()
            .map(|rx| rx.try_recv())
        {
            Some(Ok(process_tree)) => {
                self.process_tree_cache = Some(process_tree);
                self.process_tree_cache_updated_at = Some(Instant::now());
                self.process_tree_cache_receiver = None;

                if self.terminal_metadata_apply_queued {
                    self.apply_terminal_metadata_records(self.terminal_records.clone());
                }
                if !self.deferred_window_feed_events.is_empty() {
                    let events = std::mem::take(&mut self.deferred_window_feed_events);
                    self.apply_window_feed_events(events);
                }
                ctx.request_repaint();
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                self.process_tree_cache_receiver = None;
            }
            _ => {}
        }

        match self
            .terminal_records_receiver
            .as_ref()
            .map(|rx| rx.try_recv())
        {
            Some(Ok(result)) => {
                self.terminal_records_receiver = None;
                match result {
                    Ok(records) => {
                        self.terminal_metadata_retry_not_before = None;
                        self.apply_terminal_metadata_records(records);
                    }
                    Err(err) => {
                        self.terminal_metadata_refresh_queued = true;
                        self.terminal_metadata_retry_not_before = Some(
                            Instant::now() + Duration::from_secs(TERMINAL_METADATA_RETRY_SECS),
                        );
                        applicationlauncher::diagnostic_line!(&format!(
                            "Could not refresh XFCE4 Terminal metadata: {err}"
                        ));
                    }
                }
                if self.terminal_metadata_refresh_queued {
                    self.start_terminal_metadata_refresh();
                }
                ctx.request_repaint();
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                self.terminal_records_receiver = None;
                self.terminal_metadata_refresh_queued = true;
                self.terminal_metadata_retry_not_before =
                    Some(Instant::now() + Duration::from_secs(TERMINAL_METADATA_RETRY_SECS));
                self.start_terminal_metadata_refresh();
            }
            _ => {}
        }
        if super::feed::terminal_metadata_refresh_due(
            self.terminal_records_receiver.is_some(),
            self.terminal_metadata_refresh_queued,
            self.terminal_metadata_retry_not_before,
            Instant::now(),
        ) {
            self.start_terminal_metadata_refresh();
        }

        if let Some(result) = self
            .kwin_window_feed_setup_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.kwin_window_feed_setup_rx = None;
            match result {
                Ok(()) => {
                    self.use_kwin_window_feed = true;
                    ctx.request_repaint();
                }
                Err(err) => {
                    applicationlauncher::diagnostic_line!(&format!(
                        "Falling back to kdotool window polling: {err}"
                    ));
                    self.terminal_action_message = Some((
                        format!(
                            "Session history unavailable; using a one-time window snapshot: {err}"
                        ),
                        false,
                        Instant::now(),
                    ));
                    self.refresh_windows();
                    self.start_window_polling_thread(ctx);
                }
            }
        }

        if !handled_focus_launcher && self.use_kwin_window_feed {
            let pending_events = match self.window_feed_inbox.lock() {
                Ok(mut inbox) => inbox.take().unwrap_or_default(),
                Err(poisoned) => poisoned.into_inner().take().unwrap_or_default(),
            };
            self.apply_window_feed_events(pending_events);
        } else if !self.use_kwin_window_feed {
            // Check background receiver for periodic window updates
            let mut latest_windows = None;
            let mut window_snapshot_count = 0;
            for _ in 0..WINDOW_SNAPSHOTS_PER_FRAME {
                match self.window_receiver.try_recv() {
                    Ok(new_windows) => {
                        latest_windows = Some(new_windows);
                        window_snapshot_count += 1;
                    }
                    Err(_) => break,
                }
            }
            if let Some(new_windows) = latest_windows {
                self.apply_window_snapshot(new_windows);
            }
            if window_snapshot_count == WINDOW_SNAPSHOTS_PER_FRAME {
                ctx.request_repaint();
            }
        }

        if !handled_focus_launcher {
            match self
                .background_window_enrichment_receiver
                .as_ref()
                .map(|rx| rx.try_recv())
            {
                Some(Ok(windows)) => {
                    self.apply_window_snapshot(windows);
                    self.background_window_enrichment_receiver = None;
                    ctx.request_repaint();
                }
                Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                    self.background_window_enrichment_receiver = None;
                }
                _ => {}
            }
        }

        if self.background_apps_receiver.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        match self
            .background_apps_receiver
            .as_ref()
            .map(|rx| rx.try_recv())
        {
            Some(Ok(apps)) => {
                if self.apps != apps {
                    self.apps = apps;
                    applicationlauncher::observe! { applicationlauncher::observability::set_gauge(
                        applicationlauncher::observability::Gauge::InstalledApps,
                        self.apps.len(),
                    ); }
                    self.app_search_documents = self.apps.iter().map(app_search_document).collect();
                    self.apps_generation = self.apps_generation.wrapping_add(1);
                    self.refresh_app_audio_routing();
                }
                self.background_apps_receiver = None;
                ctx.request_repaint();
                if self.background_apps_refresh_queued {
                    self.start_background_app_load();
                }
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                self.background_apps_receiver = None;
                if self.background_apps_refresh_queued {
                    self.start_background_app_load();
                }
            }
            _ => {}
        }

        // Check background receiver for window query results without keeping a
        // permanently repainting GUI alive when its worker has exited.
        if !handled_focus_launcher && self.loading {
            let result = self.receiver.as_ref().map(|rx| rx.try_recv());
            match result {
                Some(Ok(result)) => {
                    self.loading = false;
                    self.receiver = None;
                    match result {
                        LoadResult::AppsSuccess(apps) => {
                            self.apps = apps;
                            applicationlauncher::observe! { applicationlauncher::observability::set_gauge(
                                applicationlauncher::observability::Gauge::InstalledApps,
                                self.apps.len(),
                            ); }
                            self.app_search_documents =
                                self.apps.iter().map(app_search_document).collect();
                            self.apps_generation = self.apps_generation.wrapping_add(1);
                            self.refresh_app_audio_routing();
                            self.selected_index = 0;
                            self.side_panel_selected_index = 0;
                            self.active_pane = ActivePane::Apps;
                        }
                        LoadResult::WindowsSuccess(windows) => {
                            self.apply_window_snapshot(windows);
                            self.seed_window_icon_cache();
                            self.missing_window_counts.clear();
                            self.selected_index = 0;
                            self.side_panel_selected_index = 0;
                            self.active_pane = ActivePane::Windows;
                            if !self.use_kwin_window_feed {
                                self.start_background_window_enrichment();
                            }
                        }
                        LoadResult::Error(err) => {
                            self.error_message = Some(err);
                            self.kdotool_path = None;
                        }
                    }
                    ctx.request_repaint();
                }
                Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                    self.loading = false;
                    self.receiver = None;
                    self.error_message =
                        Some("The background window scan stopped unexpectedly.".into());
                    ctx.request_repaint();
                }
                Some(Err(std::sync::mpsc::TryRecvError::Empty)) => {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                None => {
                    self.loading = false;
                }
            }
        }

        self.update_tmux_metadata();

        if let Some(update) = self.firefox_audio_inbox.take_latest(ctx) {
            let changed = !Arc::ptr_eq(&self.firefox_audio_processes, &update.processes);
            self.firefox_audio_processes = update.processes;
            self.last_firefox_audio_update = update.captured_at;
            if changed {
                self.refresh_window_audio_cache();
            }
        }
        if !self.firefox_audio_processes.is_empty() {
            if self.last_firefox_audio_update.elapsed() > FIREFOX_WORKER_TIMEOUT {
                self.firefox_audio_processes = Arc::default();
                self.refresh_window_audio_cache();
            } else {
                ctx.request_repaint_after(
                    FIREFOX_WORKER_TIMEOUT.saturating_sub(self.last_firefox_audio_update.elapsed()),
                );
            }
        }
        if let Some(update) = self.audio_inbox.take_latest(ctx) {
            let metadata_changed = !Arc::ptr_eq(&self.cached_sink_inputs, &update.sink_inputs);
            if metadata_changed || self.last_audio_update.elapsed() >= STALE_AUDIO_UPDATE {
                self.muted_audio_sinks = muted_playback_sinks(&update.sink_inputs);
            }
            self.cached_sink_inputs = update.sink_inputs;
            self.last_audio_update = update.captured_at;
            self.audio_visualizations = update.visualizations;
            // PID/name matching is topology work, not work for every audio frame.
            if metadata_changed {
                self.refresh_app_audio_routing();
                self.refresh_window_audio_cache();
            }
        }
        if self.last_audio_update.elapsed() >= STALE_AUDIO_UPDATE {
            self.audio_visualizations.clear();
            self.muted_audio_sinks.clear();
        }
        self.has_active_audio =
            !self.audio_visualizations.is_empty() || !self.muted_audio_sinks.is_empty();
        if self.has_active_audio {
            // A stopped worker must not leave a permanently animated icon.
            ctx.request_repaint_after(
                STALE_AUDIO_UPDATE.saturating_sub(self.last_audio_update.elapsed()),
            );
        }

        if self.mode == LauncherMode::Windows
            && self.win_show_last_activation
            && !self.windows.is_empty()
        {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        self.admit_ready_window_rows(ctx);
        if let Some(deadline) = self.pending_window_search_refresh_at {
            let now = Instant::now();
            if self.search_query.trim().is_empty() || now >= deadline {
                if self.flush_pending_window_search_refresh() {
                    ctx.request_repaint();
                }
            } else {
                ctx.request_repaint_after(deadline.saturating_duration_since(now));
            }
        }

        if self.show_info_only(ctx) {
            return;
        }

        // Focus loss auto-close
        if self.close_on_blur
            && self.start_time.elapsed().as_millis() > 500
            && !ctx.input(|i| i.focused)
            && !self.show_settings_menu
            && !self.show_history_popup
            && self.info_popups.is_empty()
            && !self.terminal_maintenance_is_open()
            && !modal_open
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        // Main transparent window frame
        let panel_frame = egui::Frame {
            fill: egui::Color32::TRANSPARENT,
            ..Default::default()
        };

        egui::CentralPanel::default()
            .frame(panel_frame)
            .show(ctx, |ui| {
                // Translucent acrylic-like container
                let container_frame = egui::Frame {
                    fill: egui::Color32::from_rgba_unmultiplied(22, 23, 27, 240), // Dark glass fill
                    corner_radius: egui::CornerRadius::same(12),
                    stroke: egui::Stroke::new(
                        1.0,
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 18),
                    ),
                    inner_margin: egui::Margin::same(14),
                    ..Default::default()
                };

                container_frame.show(ui, |ui| {
                    helpers::compact_panel_scrollbars(ui);
                    if let Some(ref err) = self.error_message {
                        ui.vertical_centered(|ui| {
                            ui.add_space(20.0);
                            ui.label(
                                egui::RichText::new("⚠️ Error")
                                    .color(egui::Color32::from_rgb(218, 68, 83))
                                    .strong()
                                    .size(24.0),
                            );
                            ui.add_space(10.0);
                            ui.label(egui::RichText::new(err).size(14.0));
                            ui.add_space(20.0);
                            if ui.button("Exit").clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                        return;
                    }

                    // 1. Search Bar Container
                    let search_bar = search_bar(
                        ui,
                        &mut self.search_query,
                        self.mode,
                        self.window_list.count(self.windows.len()),
                        self.order_windows_by_last_activation,
                    )
                    .inner;
                    let search_query_changed = search_bar.search.changed();
                    let text_edit_response = Some(search_bar.search);
                    if search_bar.ordering.clicked() {
                        self.order_windows_by_last_activation =
                            !self.order_windows_by_last_activation;
                        self.selected_index = 0;
                        self.scroll_to_first_window_on_focus = true;
                    }
                    if search_bar.history.clicked() {
                        if self.show_history_popup {
                            self.close_history_popup();
                        } else {
                            self.open_history_popup();
                        }
                    }
                    if search_bar.settings.clicked() {
                        if self.show_settings_menu {
                            self.close_settings_menu();
                        } else {
                            self.open_settings_menu();
                        }
                    }

                    // KWin may raise the window a few frames after we request it.
                    // Keep retrying briefly so shortcut activation lands in search.
                    if let Some(ref resp) = text_edit_response {
                        if self
                            .search_focus_until
                            .is_some_and(|deadline| Instant::now() <= deadline)
                            && !modal_open
                        {
                            resp.request_focus();
                        } else {
                            self.search_focus_until = None;
                        }
                    }

                    if search_query_changed && self.flush_pending_window_search_refresh() {
                        ctx.request_repaint();
                    }

                    ui.add_space(10.0);
                    crate::popups::show_terminal_update_status(ui);

		                    // 2. Filtering list
	                    let mut filtered_apps: Arc<Vec<(AppInfo, bool)>> = Arc::new(Vec::new());
	                    let mut filtered_windows: Arc<Vec<WindowInfo>> = Arc::new(Vec::new());
                        let mut filtered_app_display_titles: Arc<Vec<String>> = Arc::new(Vec::new());
                        let mut filtered_window_display_titles: Arc<Vec<String>> = Arc::new(Vec::new());
	                        let mut filtered_app_highlight_segments: Arc<Vec<Vec<(usize, usize, bool)>>> =
	                            Arc::new(Vec::new());
	                        let mut filtered_app_name_highlight_segments: Arc<Vec<Vec<(usize, usize, bool)>>> =
	                            Arc::new(Vec::new());
	                        let mut filtered_window_highlight_segments: Arc<Vec<Vec<(usize, usize, bool)>>> =
                            Arc::new(Vec::new());
                        let search_query = self.search_query.trim().to_string();
                        let has_search_query = !search_query.is_empty();
	                    let mut filtered_app_title_is_typos: Arc<Vec<bool>> = Arc::new(Vec::new());
	                    let mut filtered_window_title_is_typos: Arc<Vec<bool>> = Arc::new(Vec::new());
                        let filter_cache_key = has_search_query.then(|| {
                            filtered_search_cache_key(
                                self.mode,
                                &search_query,
                                self.show_system_settings_modules,
                                self.order_windows_by_last_activation,
                                self.pinned_apps_generation,
                                self.apps_generation,
                                self.windows_generation,
                            )
                        });

                        if let Some(cache) = filter_cache_key.as_ref().and_then(|cache_key| {
                            self.filtered_search_cache
                                .as_ref()
                                .filter(|cache| cache.key == *cache_key)
                        }) {
	                            filtered_apps = Arc::clone(&cache.results.apps);
	                            filtered_windows = Arc::clone(&cache.results.windows);
                            filtered_app_display_titles = Arc::clone(&cache.results.app_display_titles);
                            filtered_window_display_titles =
                                Arc::clone(&cache.results.window_display_titles);
	                            filtered_app_highlight_segments =
	                                Arc::clone(&cache.results.app_highlight_segments);
	                            filtered_app_name_highlight_segments =
	                                Arc::clone(&cache.results.app_name_highlight_segments);
	                            filtered_window_highlight_segments =
                                Arc::clone(&cache.results.window_highlight_segments);
                            filtered_app_title_is_typos = Arc::clone(&cache.results.app_title_is_typos);
                            filtered_window_title_is_typos =
                                Arc::clone(&cache.results.window_title_is_typos);
                        } else {
		                    match self.mode {
	                        LauncherMode::Apps => {
		                            if !has_search_query {
                                    filtered_apps = self.default_apps();
                            } else if let Some((base_query, typo_query)) =
                                search_queries(&search_query)
                            {
                                let ranked_apps = ranked_app_matches(
                                    &self.apps,
                                    &self.app_search_documents,
                                    &self.pinned_apps,
                                    self.show_system_settings_modules,
                                    &base_query,
                                    &typo_query,
                                    self.field_rank_model.as_ref(),
                                );
                                        filtered_app_title_is_typos = Arc::new(ranked_apps
                                            .iter()
                                            .map(|item| item.title_is_typo)
                                            .collect());
                                        filtered_app_display_titles = Arc::new(ranked_apps
                                            .iter()
                                            .map(|item| item.display_title.clone())
                                            .collect());
                                        filtered_app_highlight_segments = Arc::new(ranked_apps
                                            .iter()
                                            .map(|item| item.highlight_segments.clone())
                                            .collect());
	                                    filtered_app_name_highlight_segments = Arc::new(ranked_apps
	                                        .iter()
	                                        .map(|item| title_highlight_segments(&item.app.name, &search_query))
	                                        .collect());
	                                filtered_apps = Arc::new(ranked_apps
                                    .into_iter()
                                    .map(|item| (item.app, item.is_pinned))
                                    .collect());
	                            } else {
	                                    filtered_apps = Arc::new(Vec::new());
                                }
	                        }
			                        LauncherMode::Windows => {
                                    if has_search_query { self.rebuild_window_search_documents(); }
                                if !has_search_query {
                                    filtered_windows = self.default_windows_cache.get(
                                        self.windows.iter().filter(|window| self.window_list.includes(&window.id)),
                                        self.order_windows_by_last_activation,
                                    );
                                    } else if let Some((base_query, typo_query)) =
                                        search_queries(&search_query)
                                    {
                                let ranked_windows = ranked_window_matches(
                                    &self.windows,
                                    &self.window_search_documents,
                                    &base_query,
                                    &typo_query,
                                    self.field_rank_model.as_ref(),
                                    self.order_windows_by_last_activation,
                                    |window| self.window_list.includes(&window.id),
                                );
                                        filtered_window_title_is_typos = Arc::new(ranked_windows
                                            .iter()
                                            .map(|item| item.title_is_typo)
                                            .collect());
                                        filtered_window_display_titles = Arc::new(ranked_windows
                                            .iter()
                                            .map(|item| item.display_title.clone())
                                            .collect());
                                        filtered_window_highlight_segments = Arc::new(ranked_windows
                                            .iter()
                                            .map(|item| item.highlight_segments.clone())
                                            .collect());
	                                filtered_windows = Arc::new(
	                                    ranked_windows.into_iter().map(|item| item.window).collect(),
                                );
	                            } else {
	                                    filtered_windows = Arc::new(Vec::new());
                                }
	                        }
	                    }

		                    if self.mode == LauncherMode::Windows {
		                        if !has_search_query {
                            filtered_apps = self.default_apps();
                        } else if let Some((base_query, typo_query)) =
                            search_queries(&search_query)
                        {
                            let ranked_apps = ranked_app_matches(
                                &self.apps,
                                &self.app_search_documents,
                                &self.pinned_apps,
                                self.show_system_settings_modules,
                                &base_query,
                                &typo_query,
                                self.field_rank_model.as_ref(),
                            );
	                                    filtered_app_title_is_typos = Arc::new(ranked_apps
                                        .iter()
                                        .map(|item| item.title_is_typo)
                                        .collect());
                                    filtered_app_display_titles = Arc::new(ranked_apps
                                        .iter()
                                        .map(|item| item.display_title.clone())
                                        .collect());
	                                    filtered_app_highlight_segments = Arc::new(ranked_apps
	                                        .iter()
	                                        .map(|item| item.highlight_segments.clone())
	                                        .collect());
	                                filtered_app_name_highlight_segments = Arc::new(ranked_apps
	                                    .iter()
	                                    .map(|item| title_highlight_segments(&item.app.name, &search_query))
	                                    .collect());
	                            filtered_apps = Arc::new(ranked_apps
                                .into_iter()
                                .map(|item| (item.app, item.is_pinned))
                                .collect());
		                        } else {
	                                filtered_apps = Arc::new(Vec::new());
	                            }
		                    }

                            if let Some(cache_key) = filter_cache_key {
                                self.filtered_search_cache = Some(FilteredSearchCache {
                                    key: cache_key,
                                    results: FilteredSearchResults {
                                        apps: Arc::clone(&filtered_apps),
                                        windows: Arc::clone(&filtered_windows),
                                        app_display_titles: Arc::clone(&filtered_app_display_titles),
                                        window_display_titles: Arc::clone(&filtered_window_display_titles),
                                        app_highlight_segments: Arc::clone(&filtered_app_highlight_segments),
                                        app_name_highlight_segments: Arc::clone(&filtered_app_name_highlight_segments),
                                        window_highlight_segments: Arc::clone(&filtered_window_highlight_segments),
                                        app_title_is_typos: Arc::clone(&filtered_app_title_is_typos),
                                        window_title_is_typos: Arc::clone(&filtered_window_title_is_typos),
                                    },
                                });
                            } else {
                                self.filtered_search_cache = None;
                            }
                        }

                    if self.mode == LauncherMode::Windows {
                        if search_query_changed {
                            self.selected_index = 0;
                            self.last_selected_window_id = None;
                            self.active_pane = ActivePane::Windows;
                            } else if let Some(ref last_id) = self.last_selected_window_id {
	                            if let Some(pos) = filtered_windows.iter().position(|w| &w.id == last_id) {
	                                self.selected_index = pos;
                            }
                        }
                    }

                    #[cfg(feature = "observability")]
                    if search_query_changed
                        && has_search_query
                        && applicationlauncher::observability::mode()
                            == applicationlauncher::observability::RuntimeMode::RuntimeActivated
                    {
                        let first_match = match self.mode {
                            LauncherMode::Apps => filtered_apps
                                .first()
                                .map(|(app, _)| app.name.as_str()),
                            LauncherMode::Windows => filtered_windows
                                .first()
                                .map(|window| window.title.as_str()),
                        };
                        let decision = format!(
                            "{} matches; first result selected",
                            match self.mode {
                                LauncherMode::Apps => filtered_apps.len(),
                                LauncherMode::Windows => filtered_windows.len(),
                            }
                        );
                        let evidence = first_match.into_iter().collect::<Vec<_>>();
                        applicationlauncher::observe! { applicationlauncher::observability::record_search_decision(
                            &search_query,
                            &decision,
                            &evidence,
                        ); }
                    }

                    let show_run_in_terminal_action = self.mode == LauncherMode::Windows
                        && has_search_query
                        && self.show_run_in_terminal;
                    let show_cd_in_terminal_action = self.mode == LauncherMode::Windows
                        && has_search_query
                        && self.show_cd_in_terminal;
                    let terminal_run_result_index =
                        show_run_in_terminal_action.then_some(filtered_windows.len());
                    let terminal_cd_result_index = show_cd_in_terminal_action
                        .then_some(filtered_windows.len() + usize::from(show_run_in_terminal_action));
                    let terminal_action_count =
                        usize::from(show_run_in_terminal_action) + usize::from(show_cd_in_terminal_action);

                    let total_items = match self.mode {
                        LauncherMode::Apps => filtered_apps.len(),
                        LauncherMode::Windows => filtered_windows.len() + terminal_action_count,
                    };

                    // Safety bounds check for list changes (run early to prevent index out of bounds)
                    if self.selected_index >= total_items {
                        self.selected_index = 0;
                    }
                    if self.side_panel_selected_index >= filtered_apps.len() {
                        self.side_panel_selected_index = 0;
                    }

                    let duplicate_window_titles: HashMap<(String, String), usize> = if self.mode
                        == LauncherMode::Windows
                    {
                        let mut counts = HashMap::new();
                        for window in filtered_windows.iter() {
                            if let Some(key) = duplicate_window_group_key(window) {
                                *counts.entry(key).or_insert(0) += 1;
                            }
                        }
                        counts
                    } else {
                        HashMap::new()
                    };

                    let render_side_panel = self.mode == LauncherMode::Windows;
                    let mut scroll_to_selected = false;
                    let mut scroll_to_side_selected = false;
                    if self.scroll_to_first_window_on_focus {
                        self.selected_index = 0;
                        self.active_pane = ActivePane::Windows;
                        scroll_to_selected = true;
                        self.scroll_to_first_window_on_focus = false;
                    }
                    let columns = if self.icon_only && self.mode == LauncherMode::Apps {
                        self.rendered_app_grid_columns.max(1)
                    } else {
                        1
                    };
                    let side_panel_columns = if render_side_panel && self.icon_only {
                        self.rendered_side_panel_grid_columns.max(1)
                    } else {
                        1
                    };

                    if !modal_open && ctx.input(|i| i.key_pressed(egui::Key::F10)) {
                        if self.show_settings_menu {
                            self.close_settings_menu();
                        } else {
                            self.open_settings_menu();
                        }
                    }

                    if !modal_open && ctx.input(|i| i.key_pressed(egui::Key::F9)) {
                        if self.show_history_popup { self.close_history_popup(); } else { self.open_history_popup(); }
                    }

                    if !modal_open
                        && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                        if self.show_history_popup {
                            self.close_history_popup();
                        } else if self.show_settings_menu {
                            self.close_settings_menu();
                        } else if !self.info_popups.is_empty() {
                            self.info_popups.close_last();
                        } else {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }

                    if !self.show_settings_menu && !modal_open {
                        // Keyboard navigation inputs
                        if render_side_panel && self.icon_only {
	                            if self.active_pane == ActivePane::Windows {
	                                if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight))
	                                    && !filtered_apps.is_empty()
		                                {
			                                    let target_y = self
			                                        .rendered_window_row_centers
			                                        .get(self.selected_index)
			                                        .copied()
			                                        .unwrap_or_else(|| {
                                                    let row_height = effective_list_row_height(
                                                        self.win_row_height,
                                                        self.win_icon_size,
                                                        self.win_top_padding
                                                            + self.win_bottom_padding,
                                                        self.win_line_height,
                                                        self.win_text_spacing,
                                                        self.win_show_path,
                                                    );
                                                    self.selected_index as f32 * row_height
                                                });
		                                    self.side_panel_selected_index = nearest_center_index(
		                                        &self.rendered_side_panel_item_centers,
		                                        target_y,
		                                    )
		                                    .unwrap_or(0)
		                                    .min(filtered_apps.len() - 1);
		                                    self.active_pane = ActivePane::Apps;
		                                    scroll_to_side_selected = true;
		                                }
                                if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown))
                                    && total_items > 0
                                {
                                    self.selected_index = (self.selected_index + 1) % total_items;
                                    scroll_to_selected = true;
                                }
                                if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp))
                                    && total_items > 0
                                {
                                    self.selected_index = if self.selected_index == 0 {
                                        total_items - 1
                                    } else {
                                        self.selected_index - 1
                                    };
                                    scroll_to_selected = true;
                                }
		                            } else if !filtered_apps.is_empty() {
		                                if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
		                                    if self.side_panel_selected_index % side_panel_columns == 0 {
		                                        let target_y = self
		                                            .rendered_side_panel_item_centers
		                                            .get(self.side_panel_selected_index)
		                                            .copied()
		                                            .unwrap_or(self.side_panel_selected_index as f32);
		                                        if total_items > 0 {
		                                            self.selected_index = nearest_center_index(
		                                                &self.rendered_window_row_centers,
		                                                target_y,
		                                            )
		                                            .unwrap_or(0)
		                                            .min(total_items - 1);
		                                        }
		                                        self.active_pane = ActivePane::Windows;
		                                        scroll_to_selected = true;
		                                    } else {
	                                        self.side_panel_selected_index -= 1;
	                                        scroll_to_side_selected = true;
	                                    }
	                                }
                                if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                                    self.side_panel_selected_index =
                                        (self.side_panel_selected_index + 1) % filtered_apps.len();
                                    scroll_to_side_selected = true;
                                }
	                                if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
	                                    self.side_panel_selected_index =
	                                        grid_move_down(
	                                            self.side_panel_selected_index,
	                                            filtered_apps.len(),
	                                            side_panel_columns,
	                                        );
	                                    scroll_to_side_selected = true;
	                                }
	                                if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
	                                    self.side_panel_selected_index =
	                                        grid_move_up(
	                                            self.side_panel_selected_index,
	                                            filtered_apps.len(),
	                                            side_panel_columns,
	                                        );
	                                    scroll_to_side_selected = true;
	                                }
                            }
                        } else if self.icon_only && self.mode == LauncherMode::Apps {
                            if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) && total_items > 0 {
                                self.selected_index = (self.selected_index + 1) % total_items;
                                scroll_to_selected = true;
                            }
                            if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) && total_items > 0 {
                                self.selected_index = if self.selected_index == 0 {
                                    total_items - 1
                                } else {
                                    self.selected_index - 1
                                };
                                scroll_to_selected = true;
                            }
	                            if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) && total_items > 0 {
	                                self.selected_index =
	                                    grid_move_down(self.selected_index, total_items, columns);
	                                scroll_to_selected = true;
	                            }
	                            if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) && total_items > 0 {
	                                self.selected_index =
	                                    grid_move_up(self.selected_index, total_items, columns);
	                                scroll_to_selected = true;
	                            }
                        } else {
                            if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) && total_items > 0 {
                                self.selected_index = (self.selected_index + 1) % total_items;
                                scroll_to_selected = true;
                            }
                            if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) && total_items > 0 {
                                self.selected_index = if self.selected_index == 0 {
                                    total_items - 1
                                } else {
                                    self.selected_index - 1
                                };
                                scroll_to_selected = true;
                            }
                        }

                        if ctx.input(|i| i.key_pressed(egui::Key::Enter)) && total_items > 0 {
                            match self.mode {
                                LauncherMode::Apps => {
                                    let app = &filtered_apps[self.selected_index].0;
                                    self.open_or_launch_app_and_exit(app, ctx);
                                }
                                LauncherMode::Windows => {
                                    if render_side_panel && self.icon_only && self.active_pane == ActivePane::Apps {
                                        if let Some(app) =
                                            filtered_apps.get(self.side_panel_selected_index).map(|item| &item.0)
                                        {
                                            self.open_or_launch_app_and_exit(app, ctx);
                                        }
                                    } else if terminal_run_result_index == Some(self.selected_index)
                                    {
                                        launch_terminal_command(&search_query);
                                        ctx.request_repaint();
                                    } else if terminal_cd_result_index == Some(self.selected_index)
                                    {
                                        launch_terminal_cd(&search_query);
                                        ctx.request_repaint();
                                    } else {
                                        let win = &filtered_windows[self.selected_index];
                                        self.activate_and_exit(win.id.clone(), ctx);
                                    }
                                }
                            }
                        }
                        if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
                            match self.mode {
                                LauncherMode::Apps => self.refresh_apps(),
                                LauncherMode::Windows => {
                                    self.refresh_windows();
                                    self.start_background_app_load();
                                }
                            }
                        }
                        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::P)) && total_items > 0 {
                            if let LauncherMode::Apps = self.mode {
                                let app = &filtered_apps[self.selected_index].0;
                                let path = app.desktop_file_path.clone();
                                if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                    self.pinned_apps.remove(pos);
                                } else {
                                    self.pinned_apps.push(path);
                                }
                                self.save_pinned_apps();
                            }
                        }
                        if let LauncherMode::Apps = self.mode {
                            if total_items > 0 {
                                let app = &filtered_apps[self.selected_index].0;
                                let path = app.desktop_file_path.clone();
                                if self.pinned_app_positions.contains_key(&path) {
                                    if self.icon_only {
                                        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::ArrowLeft)) {
                                            if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                if pos > 0 {
                                                    self.pinned_apps.swap(pos, pos - 1);
                                                    self.selected_index -= 1;
                                                    self.save_pinned_apps();
                                                    scroll_to_selected = true;
                                                }
                                            }
                                        }
                                        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::ArrowRight)) {
                                            if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                if pos + 1 < self.pinned_apps.len() {
                                                    self.pinned_apps.swap(pos, pos + 1);
                                                    self.selected_index += 1;
                                                    self.save_pinned_apps();
                                                    scroll_to_selected = true;
                                                }
                                            }
                                        }
                                        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::ArrowUp)) {
                                            if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                if pos >= columns {
                                                    self.pinned_apps.swap(pos, pos - columns);
                                                    self.selected_index -= columns;
                                                    self.save_pinned_apps();
                                                    scroll_to_selected = true;
                                                }
                                            }
                                        }
                                        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::ArrowDown)) {
                                            if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                if pos + columns < self.pinned_apps.len() {
                                                    self.pinned_apps.swap(pos, pos + columns);
                                                    self.selected_index += columns;
                                                    self.save_pinned_apps();
                                                    scroll_to_selected = true;
                                                }
                                            }
                                        }
                                    } else {
                                        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::ArrowUp)) {
                                            if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                if pos > 0 {
                                                    self.pinned_apps.swap(pos, pos - 1);
                                                    self.selected_index -= 1;
                                                    self.save_pinned_apps();
                                                    scroll_to_selected = true;
                                                }
                                            }
                                        }
                                        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::ArrowDown)) {
                                            if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                if pos + 1 < self.pinned_apps.len() {
                                                    self.pinned_apps.swap(pos, pos + 1);
                                                    self.selected_index += 1;
                                                    self.save_pinned_apps();
                                                    scroll_to_selected = true;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

	                    // 3. Render Items ScrollArea
		                    let list_height = ui.available_height().max(100.0);
	                    let window_icon_size = egui::vec2(self.win_icon_size, self.win_icon_size);
	                    let app_icon_size = egui::vec2(self.app_icon_size, self.app_icon_size);
                        let window_row_height = effective_list_row_height(
                            self.win_row_height,
                            window_icon_size.y,
                            self.win_top_padding + self.win_bottom_padding,
                            self.win_line_height,
                            self.win_text_spacing,
                            self.win_show_path,
                        );
                        let app_row_height = effective_list_row_height(
                            self.win_row_height,
                            app_icon_size.y,
                            self.app_top_padding + self.app_bottom_padding,
                            self.win_line_height,
                            self.win_text_spacing,
                            self.win_show_path,
                        );
                    let row_height = match self.mode {
                        LauncherMode::Apps => app_row_height,
                        LauncherMode::Windows => window_row_height,
                    };

                    let mut pending_pin_move = None;
                    let mut pending_window_update = None;
                    if render_side_panel {
                        let previous_spacing = ui.spacing().item_spacing;
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.columns(2, |panes| {
                            let ui = &mut panes[0];

	                    if total_items == 0 {
	                        if self.mode == LauncherMode::Windows {
	                            self.rendered_window_row_centers.clear();
	                        }
	                        ui.allocate_ui(egui::vec2(ui.available_width(), list_height), |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(80.0);
                                if self.loading {
                                    ui.add(egui::Spinner::new().size(24.0));
                                    ui.add_space(10.0);
                                    ui.label(
                                        egui::RichText::new(match self.mode {
                                            LauncherMode::Apps => "Loading installed applications...",
                                            LauncherMode::Windows => "Loading open windows...",
                                        })
                                        .color(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 120))
                                        .size(14.0),
                                    );
                                } else {
                                    ui.label(
                                        egui::RichText::new(match self.mode {
                                            LauncherMode::Apps => "No matching installed applications found",
                                            LauncherMode::Windows => "No matching open windows found",
                                        })
                                        .color(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 120))
                                        .size(15.0),
                                    );
                                }
                            });
                        });
                    } else if self.icon_only && self.mode == LauncherMode::Apps {
                        let sensitivity = self.app_scroll_sensitivity;
                        egui::ScrollArea::vertical()
                            .wheel_scroll_multiplier(egui::vec2(1.0, sensitivity))
                            .id_salt("apps_main_icon_grid_scroll")
                            .auto_shrink([false, true])
                            .max_height(list_height)
                            .show_viewport(ui, |ui, viewport| {
                                    helpers::application_scroll_content(ui, viewport);
	                                ui.spacing_mut().item_spacing = egui::vec2(12.0, 12.0);
                                    let rendered_columns = helpers::grid_columns(ui.available_width(), self.app_icon_tile_size, 12.0);
                                    let (visible, _) = helpers::virtual_items(ui, viewport, total_items, rendered_columns, self.app_icon_tile_size, 12.0, scroll_to_selected.then_some(self.selected_index));
	                                ui.horizontal_wrapped(|ui| {
												for index in visible {
                                                helpers::virtual_item(ui, index, egui::vec2(self.app_icon_tile_size, self.app_icon_tile_size), |ui| {
		                                        let is_selected = index == self.selected_index;
			                                        let app = &filtered_apps[index].0;
                                                let is_pinned = self.pinned_app_positions.contains_key(&app.desktop_file_path);
			                                        let tile_size = self.app_icon_tile_size;
                                                let audio_level = self
                                                    .app_audio_sinks
                                                    .get(&app.desktop_file_path)
                                                    .and_then(|indices| playback_indicator_for_sinks(indices, &self.audio_visualizations, &self.muted_audio_sinks));

                                        let (rect, response) = ui.allocate_exact_size(
                                            egui::vec2(tile_size, tile_size),
	                                            helpers::application_item_sense(is_pinned),
	                                        );


		                                        show_immediate_icon_tooltip(&response, &app.name);

                                        response.clone().context_menu(|ui| {
                                            let path = app.desktop_file_path.clone();
                                            let is_pinned = self.pinned_app_positions.contains_key(&path);
                                            let label = if is_pinned { "📌 Unpin application" } else { "📌 Pin application" };
                                            if ui.button(label).clicked() {
                                                if is_pinned {
                                                    if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                        self.pinned_apps.remove(pos);
                                                    }
                                                } else {
                                                    self.pinned_apps.push(path.clone());
                                                }
                                                self.save_pinned_apps();
                                                ui.close();
                                            }

                                            if is_pinned {
                                                if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                    if pos > 0 {
                                                        if ui.button("⬅ Move left").clicked() {
                                                            self.pinned_apps.swap(pos, pos - 1);
                                                            self.save_pinned_apps();
                                                            ui.close();
                                                        }
                                                    }
                                                    if pos + 1 < self.pinned_apps.len() {
                                                        if ui.button("➡ Move right").clicked() {
                                                            self.pinned_apps.swap(pos, pos + 1);
                                                            self.save_pinned_apps();
                                                            ui.close();
                                                        }
                                                    }
                                                }
                                            }
                                            ui.separator();
                                            let has_open_window = self.windows.iter().any(|window| {
                                                self.desktop_file_path_for_window(window).as_ref()
                                                    == Some(&app.desktop_file_path)
                                            });
                                            if ui
                                                .add_enabled(has_open_window, egui::Button::new("Open window"))
                                                .clicked()
                                            {
                                                self.open_window_for_app_and_exit(app, ctx);
                                                ui.close();
                                            }
                                            if ui.button("Open new window").clicked() {
                                                self.launch_app_and_exit(app, ctx);
                                                ui.close();
                                            }
                                            if ui.button("Show info").clicked() {
                                                self.open_app_info_popup(ctx, app.clone());
                                                ui.close();
                                            }
                                            if ui.button("Show in Progs").clicked() {
                                                show_app_in_progs(app);
                                                ui.close();
                                            }
                                        });

                                        if is_selected && scroll_to_selected {
                                            response.scroll_to_me(None);
                                        }

                                        if response.clicked() {
                                            self.open_or_launch_app_and_exit(app, ctx);
                                        } else if response.middle_clicked() {
                                            self.launch_app_and_exit(app, ctx);
                                        }

	                                        let bg_color = if is_selected {
	                                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 18)
	                                        } else if response.hovered() {
	                                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 10)
	                                        } else {
	                                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 4)
	                                        };

                                        ui.painter().rect_filled(
                                            rect,
                                            egui::CornerRadius::same(12),
                                            bg_color,
                                        );

                                        if is_selected {
                                            ui.painter().rect_stroke(
                                                rect,
                                                egui::CornerRadius::same(12),
                                                egui::Stroke::new(1.5, egui::Color32::from_rgb(61, 174, 233)),
                                                egui::StrokeKind::Inside,
                                            );
                                        } else {
                                            ui.painter().rect_stroke(
                                                rect,
                                                egui::CornerRadius::same(12),
                                                egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 10)),
                                                egui::StrokeKind::Inside,
                                            );
                                        }

                                        let inner_rect = rect.shrink2(egui::vec2(6.0, 6.0));
                                        let label_height = if self.app_icon_show_name {
                                            (self.app_icon_name_size + 10.0).max(16.0)
                                        } else {
                                            0.0
                                        };
                                        let icon_center_y = inner_rect.min.y
                                            + (inner_rect.height() - label_height) / 2.0;
	                                        let icon_rect = egui::Rect::from_center_size(
	                                            egui::pos2(rect.center().x, icon_center_y),
	                                            app_icon_size,
	                                        );
                                                if let Some(level) = audio_level {
                                                    paint_audio_activity_ring(
                                                        ui.painter(),
                                                        icon_rect,
                                                        level,
                                                    );
                                                }
	                                        let label_rect = egui::Rect::from_min_max(
                                            egui::pos2(inner_rect.min.x, inner_rect.max.y - label_height),
                                            inner_rect.max,
                                        );

                                        paint_icon_in_rect(
                                            ui,
                                            app.icon_path.as_ref(),
                                            icon_rect,
                                            app_icon_size,
                                        );

                                        if self.pinned_app_positions.contains_key(&app.desktop_file_path) {
                                            let badge_pos = egui::pos2(rect.max.x - 12.0, rect.min.y + 12.0);
                                            ui.painter().text(
                                                badge_pos,
                                                egui::Align2::CENTER_CENTER,
                                                "📌",
                                                egui::FontId::proportional(11.0),
                                                egui::Color32::WHITE,
                                            );
                                        }

                                        if self.app_icon_show_name {
                                            let label = truncate_tile_label(&app.name, tile_size);
                                            paint_centered_title_job(
                                                ui,
                                                label_rect,
                                                &label,
                                                self.app_icon_name_size,
                                                filtered_app_name_highlight_segments
                                                    .get(index)
                                                    .map(Vec::as_slice)
                                                    .unwrap_or(&[]),
                                                egui::Color32::from_rgba_unmultiplied(
                                                    255,
                                                    255,
                                                    255,
                                                    210,
                                                ),
                                            );
                                        }
                                        if let Some(movement) = helpers::pinned_app_drag_drop(ui, &response, app, is_pinned) {
                                            pending_pin_move = Some(movement);
                                        }
                                                });
	                                    }
	                                });
	                                self.rendered_app_grid_columns = rendered_columns.max(1);
	                            });
                    } else {
                        let mut rendered_window_row_centers = Vec::new();
                        let sensitivity = match self.mode {
                            LauncherMode::Apps => self.app_scroll_sensitivity,
                            LauncherMode::Windows => self.win_scroll_sensitivity,
                        };
                        egui::ScrollArea::vertical()
                            .wheel_scroll_multiplier(egui::vec2(1.0, sensitivity))
                            .auto_shrink([false, true])
                            .id_salt(match self.mode {
                                LauncherMode::Apps => "apps_main_list_scroll",
                                LauncherMode::Windows => "windows_main_list_scroll",
	                            })
                            .max_height(list_height)
                            .show_viewport(ui, |ui, viewport| {
                                    if self.mode == LauncherMode::Apps {
                                        helpers::application_scroll_content(ui, viewport);
                                    }
                                    let previous_item_spacing = ui.spacing().item_spacing;
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    let (visible, centers) = helpers::virtual_items(ui, viewport, total_items, 1, row_height, 0.0, scroll_to_selected.then_some(self.selected_index));
                                    rendered_window_row_centers = centers;
				                                for index in visible {
                                            helpers::virtual_item(ui, index, egui::vec2(ui.available_width(), row_height), |ui| {
                                            let terminal_action_label =
                                                if self.mode == LauncherMode::Windows
                                                    && terminal_run_result_index == Some(index)
                                                {
                                                    Some("run in Terminal")
                                                } else if self.mode == LauncherMode::Windows
                                                    && terminal_cd_result_index == Some(index)
                                                {
                                                    Some("cd in Terminal")
                                                } else {
                                                    None
                                                };
			                                    let is_selected = index == self.selected_index
			                                        && (self.mode == LauncherMode::Apps
			                                            || self.active_pane == ActivePane::Windows);
                                            let has_duplicate_window_title = self.mode
                                                == LauncherMode::Windows
                                                && filtered_windows
                                                    .get(index)
                                                    .and_then(duplicate_window_group_key)
                                                    .and_then(|key| {
                                                        duplicate_window_titles
                                                            .get(&key)
                                                            .copied()
                                                    })
                                                    .is_some_and(|count| count > 1);
                                            let demands_attention = self.mode
                                                == LauncherMode::Windows
                                                && filtered_windows
                                                    .get(index)
                                                    .is_some_and(window_requires_attention);

		                                    let (rect, response) = ui.allocate_exact_size(
	                                        egui::vec2(ui.available_width(), row_height),
	                                        egui::Sense::click(),
	                                    );
	                                    let row_visual_rect = rect.intersect(ui.clip_rect());

                                     if is_selected && scroll_to_selected {
                                         response.scroll_to_me(None);
                                     }

		                                    let bg_color = if is_selected && demands_attention {
		                                        egui::Color32::from_rgba_unmultiplied(235, 64, 64, 96)
		                                    } else if demands_attention && response.hovered() {
		                                        egui::Color32::from_rgba_unmultiplied(235, 64, 64, 82)
		                                    } else if demands_attention {
		                                        egui::Color32::from_rgba_unmultiplied(235, 64, 64, 64)
		                                    } else if is_selected && has_duplicate_window_title {
		                                        egui::Color32::from_rgba_unmultiplied(255, 214, 92, 48)
		                                    } else if is_selected {
		                                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 18)
		                                    } else if has_duplicate_window_title && response.hovered() {
		                                        egui::Color32::from_rgba_unmultiplied(255, 214, 92, 42)
		                                    } else if has_duplicate_window_title {
		                                        egui::Color32::from_rgba_unmultiplied(255, 214, 92, 30)
		                                    } else if response.hovered() {
		                                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 9)
		                                    } else {
		                                        egui::Color32::TRANSPARENT
		                                    };

                                    ui.painter().rect_filled(
                                        row_visual_rect,
                                        egui::CornerRadius::same(8),
                                        bg_color,
                                    );
                                    if is_selected {
                                        ui.painter().rect_stroke(
                                            row_visual_rect.shrink(0.5),
                                            egui::CornerRadius::same(8),
                                            egui::Stroke::new(
                                                1.0,
                                                egui::Color32::from_rgba_unmultiplied(
                                                    61, 174, 233, 140,
                                                ),
                                            ),
                                            egui::StrokeKind::Inside,
                                        );
                                    }

                                    // Premium left accent highlight bar
                                    if is_selected {
                                        let accent_size =
                                            selected_row_accent_size(row_visual_rect.height());
                                        let accent_rect = egui::Rect::from_center_size(
                                            egui::pos2(
                                                row_visual_rect.min.x + 2.0 + accent_size.x / 2.0,
                                                row_visual_rect.center().y,
                                            ),
                                            accent_size,
                                        );
                                        ui.painter().rect_filled(
                                            accent_rect,
                                            egui::CornerRadius::same(2),
                                            egui::Color32::from_rgb(61, 174, 233), // KDE blue theme accent
                                        );
                                    }

                                    // Content placement
                                    let content_rect = inset_rect(
                                        rect,
                                        self.win_left_padding,
                                        self.win_right_padding,
                                        self.win_top_padding,
                                        self.win_bottom_padding,
                                    );
                                    let last_activation_rect = if self.mode == LauncherMode::Windows
                                        && self.win_show_last_activation
                                    {
                                        Some(egui::Rect::from_min_max(
                                            egui::pos2(
                                                content_rect.max.x
                                                    - WINDOW_LAST_ACTIVATION_COLUMN_WIDTH,
                                                content_rect.min.y,
                                            ),
                                            content_rect.max,
                                        ))
                                    } else {
                                        None
                                    };
                                    let content_rect = if last_activation_rect.is_some() {
                                        egui::Rect::from_min_max(
                                            content_rect.min,
                                            egui::pos2(
                                                content_rect.max.x
                                                    - WINDOW_LAST_ACTIVATION_COLUMN_WIDTH,
                                                content_rect.max.y,
                                            ),
                                        )
                                    } else {
                                        content_rect
                                    };
                                    let mut child_ui = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(content_rect)
                                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                                    );

                                    match self.mode {
	                                        LauncherMode::Apps => {
	                                            let app = &filtered_apps[index].0;
                                                let audio_level = self
                                                    .app_audio_sinks
                                                    .get(&app.desktop_file_path)
                                                    .and_then(|indices| playback_indicator_for_sinks(indices, &self.audio_visualizations, &self.muted_audio_sinks));

		                                            // Icon render
                                                let (icon_rect, _) = child_ui.allocate_exact_size(
                                                    app_icon_size,
                                                    egui::Sense::hover(),
                                                );
                                                if let Some(level) = audio_level {
                                                    paint_audio_activity_ring(
                                                        child_ui.painter(),
                                                        icon_rect,
                                                        level,
                                                    );
                                                }
                                                paint_icon_in_rect(
                                                    &mut child_ui,
                                                    app.icon_path.as_ref(),
                                                    icon_rect,
                                                    app_icon_size,
                                                );

                                            child_ui.add_space(10.0);

	                                            let display_title = filtered_app_display_titles
	                                                .get(index)
	                                                .map(String::as_str)
	                                                .unwrap_or(&app.name);
			                                            let show_search_metadata =
			                                                !search_query.trim().is_empty();
			                                            let mut label_clicked = false;
                                                let _title_is_typo = filtered_app_title_is_typos
                                                    .get(index)
                                                    .copied()
                                                    .unwrap_or(false);
	                                            if self.win_show_path {
                                                let text_min_x = content_rect.min.x
                                                    + app_icon_size.x
                                                    + 10.0;
                                                let text_rect = egui::Rect::from_min_max(
                                                    egui::pos2(text_min_x, content_rect.min.y),
                                                    content_rect.max,
                                                );
                                                let mut text_ui = ui.new_child(
                                                    egui::UiBuilder::new()
                                                        .max_rect(text_rect)
                                                        .layout(egui::Layout::top_down(
                                                            egui::Align::Min,
                                                        )),
                                                );
		                                                text_ui.spacing_mut().item_spacing.y = 0.0;
		                                                let text_block_height = if show_search_metadata {
		                                                    self.win_line_height
		                                                } else {
		                                                    self.win_line_height
		                                                        + self.win_line_height * 0.8
		                                                        + self.win_text_spacing
		                                                };
		                                                text_ui.add_space(
		                                                    ((content_rect.height() - text_block_height) / 2.0)
		                                                        .max(0.0),
		                                                );

	                                                let title_response = text_ui.add(
		                                                    egui::Label::new(
                                                                highlighted_title_job_from_segments(
                                                                    &display_title,
                                                                    self.win_title_size,
                                                                    filtered_app_highlight_segments
                                                                        .get(index)
                                                                        .map(|segments| segments.as_slice())
                                                                        .unwrap_or(&[]),
                                                                ),
                                                            )
	                                                    .sense(egui::Sense::click())
	                                                    .truncate(),
	                                                );
                                                if title_response.clicked() {
                                                    label_clicked = true;
                                                }
                                                if self.disable_ibeam && title_response.hovered() {
                                                    text_ui
                                                        .ctx()
                                                        .set_cursor_icon(egui::CursorIcon::Default);
                                                }

                                                    if !show_search_metadata {
	                                                    text_ui.add_space(self.win_text_spacing);

	                                                    let is_link =
	                                                        std::fs::symlink_metadata(&app.desktop_file_path)
	                                                            .map(|m| m.file_type().is_symlink())
	                                                            .unwrap_or(false);
	                                                    let mut subtext =
	                                                        app.desktop_file_path.to_string_lossy().to_string();
	                                                    if is_link {
	                                                        subtext.push('@');
	                                                    }
	                                                    let path_response = text_ui.add(
	                                                        egui::Label::new(
	                                                            egui::RichText::new(subtext)
	                                                                .color(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 130))
	                                                                .size(self.win_path_size)
	                                                                .line_height(Some(self.win_line_height * 0.8)),
	                                                        )
	                                                        .sense(egui::Sense::click())
	                                                        .truncate(),
	                                                    );
	                                                    if path_response.clicked() {
	                                                        label_clicked = true;
	                                                    }
	                                                    if self.disable_ibeam && path_response.hovered() {
	                                                        text_ui
	                                                            .ctx()
	                                                            .set_cursor_icon(egui::CursorIcon::Default);
	                                                    }
                                                    }
                                                if self.pinned_app_positions.contains_key(&app.desktop_file_path) {
                                                    text_ui.add_space(4.0);
                                                    text_ui.label(
                                                        egui::RichText::new("📌")
                                                            .size(11.0)
                                                            .color(egui::Color32::from_rgb(61, 174, 233)),
                                                    );
                                                }
                                            } else {
	                                                let title_response = child_ui.add(
		                                                    egui::Label::new(
                                                                highlighted_title_job_from_segments(
                                                                    &display_title,
                                                                    self.win_title_size,
                                                                    filtered_app_highlight_segments
                                                                        .get(index)
                                                                        .map(|segments| segments.as_slice())
                                                                        .unwrap_or(&[]),
                                                                ),
                                                            )
	                                                    .sense(egui::Sense::click())
	                                                    .truncate(),
	                                                );
                                                if title_response.clicked() {
                                                    label_clicked = true;
                                                }
                                                if self.disable_ibeam && title_response.hovered() {
                                                    child_ui
                                                        .ctx()
                                                        .set_cursor_icon(egui::CursorIcon::Default);
                                                }
                                                if self.pinned_app_positions.contains_key(&app.desktop_file_path) {
                                                    child_ui.add_space(4.0);
                                                    child_ui.label(
                                                        egui::RichText::new("📌")
                                                            .size(11.0)
                                                            .color(egui::Color32::from_rgb(61, 174, 233)),
                                                    );
                                                }
                                            }

                                            if label_clicked {
                                                self.open_or_launch_app_and_exit(app, ctx);
                                            }
	                                        }
		                                        LauncherMode::Windows => {
                                                if let Some(terminal_action_label) = terminal_action_label {
                                                    let (icon_rect, _) = child_ui.allocate_exact_size(
                                                        window_icon_size,
                                                        egui::Sense::hover(),
                                                    );
                                                    child_ui.painter().rect_filled(
                                                        icon_rect.shrink(2.0),
                                                        egui::CornerRadius::same(5),
                                                        egui::Color32::from_rgba_unmultiplied(
                                                            61, 174, 233, 45,
                                                        ),
                                                    );
                                                    child_ui.painter().rect_stroke(
                                                        icon_rect.shrink(2.0),
                                                        egui::CornerRadius::same(5),
                                                        egui::Stroke::new(
                                                            1.0,
                                                            egui::Color32::from_rgba_unmultiplied(
                                                                61, 174, 233, 120,
                                                            ),
                                                        ),
                                                        egui::StrokeKind::Inside,
                                                    );
                                                    child_ui.painter().text(
                                                        icon_rect.center(),
                                                        egui::Align2::CENTER_CENTER,
                                                        ">_",
                                                        egui::FontId::monospace(15.0),
                                                        egui::Color32::from_rgba_unmultiplied(
                                                            255, 255, 255, 220,
                                                        ),
                                                    );
                                                    child_ui.add_space(10.0);

                                                    if self.win_show_path {
                                                        child_ui.vertical(|ui| {
                                                            ui.spacing_mut().item_spacing.y = 0.0;
                                                            ui.label(
                                                                egui::RichText::new(terminal_action_label)
                                                                    .color(egui::Color32::WHITE)
                                                                    .strong()
                                                                    .size(self.win_title_size)
                                                                    .line_height(Some(self.win_line_height)),
                                                            );
                                                            ui.add_space(self.win_text_spacing);
                                                            ui.label(
                                                                egui::RichText::new(&search_query)
                                                                    .color(egui::Color32::from_rgba_unmultiplied(
                                                                        255, 255, 255, 130,
                                                                    ))
                                                                    .size(self.win_path_size)
                                                                    .line_height(Some(
                                                                        self.win_line_height * 0.8,
                                                                    )),
                                                            );
                                                        });
                                                    } else {
                                                        child_ui.label(
                                                            egui::RichText::new(terminal_action_label)
                                                                .color(egui::Color32::WHITE)
                                                                .strong()
                                                                .size(self.win_title_size)
                                                                .line_height(Some(self.win_line_height)),
                                                        );
                                                    }
                                                } else {
		                                            let win = &filtered_windows[index];
	                                                let audio_level = self
                                                        .window_audio_cache
                                                        .visualization_sinks
                                                        .get(&win.id)
                                                        .and_then(|indices| playback_indicator_for_sinks(indices, &self.audio_visualizations, &self.muted_audio_sinks));

		                                            // Icon render
                                                let (icon_rect, _) = child_ui.allocate_exact_size(
                                                    window_icon_size,
                                                    egui::Sense::hover(),
                                                );
                                                if let Some(level) = audio_level {
                                                    paint_audio_activity_ring(
                                                        child_ui.painter(),
                                                        icon_rect,
                                                        level,
                                                    );
                                                }
                                                paint_icon_in_rect(
                                                    &mut child_ui,
                                                    win.icon_path.as_ref(),
                                                    icon_rect,
                                                    window_icon_size,
                                                );

                                            child_ui.add_space(10.0);

                                            let display_title = filtered_window_display_titles
                                                .get(index)
                                                .map(String::as_str)
                                                .unwrap_or(win.title.as_str());
		                                            let show_search_metadata =
		                                                !search_query.trim().is_empty();
                                                let _title_is_typo = filtered_window_title_is_typos
                                                    .get(index)
                                                    .copied()
                                                    .unwrap_or(false);

                                            if self.win_show_path {
                                                child_ui.vertical(|ui| {
                                                    ui.spacing_mut().item_spacing.y = 0.0;

	                                                    let title_response = ui.add(
	                                                        egui::Label::new(
                                                                    highlighted_title_job_from_segments(
                                                                        &display_title,
                                                                        self.win_title_size,
                                                                        filtered_window_highlight_segments
                                                                            .get(index)
                                                                            .map(|segments| segments.as_slice())
                                                                            .unwrap_or(&[]),
                                                                    ),
                                                                )
	                                                        .sense(egui::Sense::hover())
	                                                        .truncate(),
	                                                    );
                                                    if self.disable_ibeam
                                                        && title_response.hovered()
                                                    {
                                                        ui.ctx().set_cursor_icon(
                                                            egui::CursorIcon::Default,
                                                        );
                                                    }

                                                    if !show_search_metadata {
	                                                        ui.add_space(self.win_text_spacing);

	                                                        let subtext = if let Some(ref path) = win.cwd_path
	                                                        {
	                                                            let path_display = display_path(path);
	                                                            if let Some(ref command_summary) =
	                                                                win.command_summary
	                                                            {
	                                                                if !normalize_app_match_key(command_summary)
	                                                                    .eq(&normalize_app_match_key(&path_display))
	                                                                {
	                                                                    format!(
	                                                                        "{} | {}",
	                                                                        path_display, command_summary
	                                                                    )
	                                                                } else {
	                                                                    path_display
	                                                                }
	                                                            } else {
	                                                                path_display
	                                                            }
	                                                        } else if let Some(ref command_summary) =
	                                                            win.command_summary
	                                                        {
	                                                            command_summary.clone()
	                                                        } else if let Some(ref path) = win.exe_path {
	                                                            let is_link = std::fs::symlink_metadata(path)
	                                                                .map(|m| m.file_type().is_symlink())
	                                                                .unwrap_or(false);
	                                                            let mut path_str = display_path(path);
	                                                            if is_link {
	                                                                path_str.push('@');
	                                                            }
	                                                            path_str
	                                                        } else if let Some(ref proc_name) =
	                                                            win.active_process
	                                                        {
	                                                            format!(
	                                                                "{} (running: {})",
	                                                                win.class, proc_name
	                                                            )
	                                                        } else {
	                                                            win.class.clone()
	                                                        };
	                                                        let path_response = ui.add(
	                                                            egui::Label::new(
	                                                                egui::RichText::new(subtext)
	                                                                    .color(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 130))
	                                                                    .size(self.win_path_size)
	                                                                    .line_height(Some(self.win_line_height * 0.8)),
	                                                            )
	                                                            .sense(egui::Sense::hover())
	                                                            .truncate(),
	                                                        );
	                                                        if self.disable_ibeam && path_response.hovered()
	                                                        {
	                                                            ui.ctx().set_cursor_icon(
	                                                                egui::CursorIcon::Default,
	                                                            );
	                                                        }
                                                    }
                                                });
                                            } else {
	                                                let title_response = child_ui.add(
	                                                    egui::Label::new(
                                                                highlighted_title_job_from_segments(
                                                                    &display_title,
                                                                    self.win_title_size,
                                                                    filtered_window_highlight_segments
                                                                        .get(index)
                                                                        .map(|segments| segments.as_slice())
                                                                        .unwrap_or(&[]),
                                                                ),
                                                            )
	                                                    .sense(egui::Sense::hover())
	                                                    .truncate(),
	                                                );
	                                                if self.disable_ibeam && title_response.hovered() {
	                                                    child_ui
	                                                        .ctx()
	                                                        .set_cursor_icon(egui::CursorIcon::Default);
	                                                }
	                                            }
                                                }
                                            }
                                        }

                                    if let Some(last_activation_rect) = last_activation_rect {
                                        if terminal_action_label.is_none()
                                            && let Some(window) = filtered_windows.get(index)
                                        {
                                            ui.painter().text(
                                                last_activation_rect.right_center(),
                                                egui::Align2::RIGHT_CENTER,
                                                format_last_activation_age(
                                                    window.last_activated_at_ms,
                                                ),
                                                egui::FontId::proportional(self.win_path_size),
                                                egui::Color32::from_rgba_unmultiplied(
                                                    255, 255, 255, 150,
                                                ),
                                            );
                                        }
                                    }

                                    let row_is_pinned = self.mode == LauncherMode::Apps
                                        && self.pinned_app_positions.contains_key(&filtered_apps[index].0.desktop_file_path);
                                    let overlay_response = ui.interact(
                                        rect,
                                        ui.id().with(("main_row_overlay", index)),
                                        helpers::application_item_sense(row_is_pinned),
                                    );

                                    if terminal_action_label.is_none() {
                                        overlay_response.clone().context_menu(|ui| {
                                            match self.mode {
                                                LauncherMode::Apps => {
                                                    let app = &filtered_apps[index].0;
                                                    let path = app.desktop_file_path.clone();
                                                    let is_pinned = self.pinned_app_positions.contains_key(&path);
                                                    let label = if is_pinned { "📌 Unpin application" } else { "📌 Pin application" };
                                                    if ui.button(label).clicked() {
                                                        if is_pinned {
                                                            if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
                                                                self.pinned_apps.remove(pos);
                                                            }
                                                        } else {
                                                            self.pinned_apps.push(path.clone());
                                                        }
                                                        self.save_pinned_apps();
                                                        ui.close();
                                                    }

                                                    ui.separator();
                                                    let has_open_window = self.windows.iter().any(|window| {
                                                        self.desktop_file_path_for_window(window).as_ref()
                                                            == Some(&app.desktop_file_path)
                                                    });
                                                    if ui
                                                        .add_enabled(has_open_window, egui::Button::new("Open window"))
                                                        .clicked()
                                                    {
                                                        self.open_window_for_app_and_exit(app, ctx);
                                                        ui.close();
                                                    }
                                                    if ui.button("Open new window").clicked() {
                                                        self.launch_app_and_exit(app, ctx);
                                                        ui.close();
                                                    }
                                                    if ui.button("Show info").clicked() {
                                                        self.open_app_info_popup(ctx, app.clone());
                                                        ui.close();
                                                    }
                                                    if ui.button("Show in Progs").clicked() {
                                                        show_app_in_progs(app);
                                                        ui.close();
                                                    }
                                                }
                                                LauncherMode::Windows => {
                                                    let win = &filtered_windows[index];
                                                    if ui.button("Show info").clicked() {
                                                        self.open_window_info_popup(ctx, win.clone());
                                                        ui.close();
                                                    }
                                                    if ui.button("Open window").clicked() {
                                                        self.active_pane = ActivePane::Windows;
                                                        self.selected_index = index;
                                                        self.activate_and_exit(win.id.clone(), ctx);
                                                        ui.close();
                                                    }
                                                    if ui.button("Open new window").clicked() {
                                                        self.active_pane = ActivePane::Windows;
                                                        self.selected_index = index;
                                                        self.launch_window_app_and_exit(win, ctx);
                                                        ui.close();
                                                    }
                                                    if let Some(target) = window_update_action(ui, win) {
                                                        pending_window_update = Some(target);
                                                        ui.close();
                                                    }
                                                    if ui.button("Clone window").clicked() {
                                                        self.active_pane = ActivePane::Windows;
                                                        self.selected_index = index;
                                                        self.clone_window_and_exit(win, ctx);
                                                        ui.close();
                                                    }
                                                    // Volume Control
                                                    let matching_sinks =
                                                        self.window_audio_cache
                                                            .sink_matches
                                                            .get(&win.id)
                                                            .cloned()
                                                            .unwrap_or_default();
                                                    if !matching_sinks.is_empty() {
                                                        ui.separator();
                                                        ui.label("🔊 Volume Control");
                                                        for sink in &matching_sinks {
                                                            let sink_index = sink.index;
                                                            let sink_process_id = sink
                                                                .properties
                                                                .get("application.process.id")
                                                                .cloned();
                                                            let current_vol =
                                                                sink_display_volume_percent(sink)
                                                                    as f32;
                                                            let mut current_mute = sink.mute;

                                                            ui.horizontal(|ui| {
                                                                // Mute button
                                                                let mute_label = if current_mute { "🔇" } else { "🔊" };
                                                                if ui.button(mute_label).clicked() {
                                                                    current_mute = !current_mute;
                                                                    for cached_sink in
                                                                        Arc::make_mut(&mut self.cached_sink_inputs).iter_mut()
                                                                    {
                                                                        let same_group = cached_sink.index == sink_index
                                                                            || sink_process_id.as_ref().is_some_and(|pid| {
                                                                                cached_sink
                                                                                    .properties
                                                                                    .get("application.process.id")
                                                                                    == Some(pid)
                                                                            });
                                                                        if same_group {
                                                                            set_sink_input_mute(
                                                                                cached_sink.index,
                                                                                current_mute,
                                                                            );
                                                                            cached_sink.mute =
                                                                                current_mute;
                                                                        }
                                                                    }
                                                                }

                                                                // Volume slider
                                                                let mut vol_val = current_vol as u32;
                                                                if ui.add(egui::Slider::new(&mut vol_val, 0..=100).show_value(true)).changed() {
                                                                    for cached_sink in
                                                                        Arc::make_mut(&mut self.cached_sink_inputs).iter_mut()
                                                                    {
                                                                        let same_group = cached_sink.index == sink_index
                                                                            || sink_process_id.as_ref().is_some_and(|pid| {
                                                                                cached_sink
                                                                                    .properties
                                                                                    .get("application.process.id")
                                                                                    == Some(pid)
                                                                            });
                                                                        if same_group {
                                                                            set_sink_input_volume(
                                                                                cached_sink.index,
                                                                                vol_val,
                                                                            );
                                                                            if let Some(chan) =
                                                                                cached_sink
                                                                                    .volume
                                                                                    .values_mut()
                                                                                    .next()
                                                                            {
                                                                                chan.value_percent =
                                                                                    format!(
                                                                                        "{}%",
                                                                                        vol_val
                                                                                    );
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            });
                                                        }
                                                    }

                                                    ui.separator();
                                                    if ui.button("Close window").clicked() {
                                                        self.close_window_and_exit(win.id.clone(), ctx);
                                                        ui.close();
                                                    }
                                                }
                                            }
                                        });
                                    }

                                        if row_is_pinned
                                            && let Some(movement) = helpers::pinned_app_drag_drop(ui, &overlay_response, &filtered_apps[index].0, true)
                                        {
                                            pending_pin_move = Some(movement);
                                        }
	                                    if overlay_response.hovered() {
	                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
	                                    }

		                                    if overlay_response.clicked() {
		                                        match self.mode {
		                                            LauncherMode::Apps => {
		                                                self.selected_index = index;
		                                                let app = &filtered_apps[index].0;
		                                                self.launch_app_and_exit(app, ctx);
		                                            }
                                                    LauncherMode::Windows => {
		                                                self.active_pane = ActivePane::Windows;
		                                                self.selected_index = index;
                                                    if terminal_run_result_index == Some(index)
                                                    {
                                                        launch_terminal_command(&search_query);
                                                        ctx.request_repaint();
                                                    } else if terminal_cd_result_index == Some(index)
                                                    {
                                                        launch_terminal_cd(&search_query);
                                                        ctx.request_repaint();
                                                    } else {
		                                                let win = &filtered_windows[index];
		                                                self.activate_and_exit(win.id.clone(), ctx);
                                                    }
		                                            }
	                                        }
		                                    }

			                                    if overlay_response.middle_clicked() {
			                                        if let LauncherMode::Apps = self.mode {
                                                    self.selected_index = index;
                                                    let app = &filtered_apps[index].0;
                                                    self.launch_app_and_exit(app, ctx);
                                                } else if let LauncherMode::Windows = self.mode {
                                                    if terminal_action_label.is_some() {
                                                        return;
                                                    }
											self.active_pane = ActivePane::Windows;
											self.selected_index = index;
											let win = &filtered_windows[index];
												self.clone_window_and_exit(win, ctx);
											}
				                                    }
                                            });
			                                }
                                    ui.spacing_mut().item_spacing = previous_item_spacing;
			                            });
                        if self.mode == LauncherMode::Windows {
                            self.rendered_window_row_centers = rendered_window_row_centers;
                        } else {
                            self.rendered_window_row_centers.clear();
                        }
	                    }

	                            let ui = &mut panes[1];
	                            let edge_x = ui.min_rect().min.x;
	                            let edge_y = ui.min_rect().min.y;
	                            ui.painter().line_segment(
	                                [
	                                    egui::pos2(edge_x, edge_y),
	                                    egui::pos2(edge_x, edge_y + list_height),
	                                ],
	                                egui::Stroke::new(
	                                    1.0,
	                                    egui::Color32::from_rgba_unmultiplied(255, 255, 255, 18),
	                                ),
	                            );
                                    ui.vertical(|ui| {
                                        let sensitivity = self.app_scroll_sensitivity;
                                        egui::ScrollArea::vertical()
                                            .wheel_scroll_multiplier(egui::vec2(1.0, sensitivity))
                                            .id_salt("apps_side_panel_scroll")
                                            .auto_shrink([false, true])
                                            .max_height(list_height)
                                            .show_viewport(ui, |ui, viewport| {
                                                    if !filtered_apps.is_empty() {
                                                        helpers::application_scroll_content(ui, viewport);
                                                    }
		                                        if filtered_apps.is_empty() {
		                                            self.rendered_side_panel_item_centers.clear();
		                                            self.rendered_side_panel_grid_columns = 1;
                                                    helpers::application_panel_status(ui, self.loading);
		                                                } else if self.icon_only {
		                                                    ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
                                                        let rendered_columns = helpers::grid_columns(ui.available_width(), self.app_icon_tile_size, 10.0);
                                                        let (visible, rendered_item_centers) = helpers::virtual_items(ui, viewport, filtered_apps.len(), rendered_columns, self.app_icon_tile_size, 10.0, scroll_to_side_selected.then_some(self.side_panel_selected_index));
		                                                    ui.horizontal_wrapped(|ui| {
                                                                for index in visible {
                                                                    let item = &filtered_apps[index];
                                                                    helpers::virtual_item(ui, index, egui::vec2(self.app_icon_tile_size, self.app_icon_tile_size), |ui| {
				                                                            let app = &item.0;
                                                                    let is_pinned = self.pinned_app_positions.contains_key(&app.desktop_file_path);
			                                                            let tile_size = self.app_icon_tile_size;
                                                                    let audio_level = self
                                                                        .app_audio_sinks
                                                                        .get(&app.desktop_file_path)
                                                                        .and_then(|indices| playback_indicator_for_sinks(indices, &self.audio_visualizations, &self.muted_audio_sinks));
		                                                            let is_selected = self.active_pane == ActivePane::Apps
	                                                                && index == self.side_panel_selected_index;
                                                            let (rect, response) = ui.allocate_exact_size(
                                                                egui::vec2(tile_size, tile_size),
		                                                                helpers::application_item_sense(is_pinned),
	                                                            );
	                                                            show_immediate_icon_tooltip(&response, &app.name);
                                                            if is_selected && scroll_to_side_selected {
                                                                response.scroll_to_me(None);
                                                            }
		                                                    response.clone().context_menu(|ui| {
		                                                        let path = app.desktop_file_path.clone();
		                                                        let is_pinned = self.pinned_app_positions.contains_key(&path);
	                                                        let label = if is_pinned { "📌 Unpin application" } else { "📌 Pin application" };
	                                                        if ui.button(label).clicked() {
	                                                            if is_pinned {
	                                                                if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
	                                                                    self.pinned_apps.remove(pos);
	                                                                }
	                                                            } else {
	                                                                self.pinned_apps.push(path.clone());
	                                                            }
	                                                            self.save_pinned_apps();
		                                                            ui.close();
		                                                        }
	                                                ui.separator();
	                                                let has_open_window = self.windows.iter().any(|window| {
	                                                    self.desktop_file_path_for_window(window).as_ref()
	                                                        == Some(&app.desktop_file_path)
	                                                });
	                                                if ui
	                                                    .add_enabled(has_open_window, egui::Button::new("Open window"))
	                                                    .clicked()
	                                                {
	                                                    self.open_window_for_app_and_exit(app, ctx);
	                                                    ui.close();
	                                                }
	                                                if ui.button("Open new window").clicked() {
	                                                    self.launch_app_and_exit(app, ctx);
	                                                    ui.close();
	                                                }
	                                                if ui.button("Show info").clicked() {
                                                                    self.open_app_info_popup(ctx, app.clone());
                                                                    ui.close();
                                                                }
                                                                if ui.button("Show in Progs").clicked() {
                                                                    show_app_in_progs(app);
                                                                    ui.close();
                                                                }
		                                                    });
			                                                    if response.clicked() || response.middle_clicked() {
		                                                                self.active_pane = ActivePane::Apps;
		                                                                self.side_panel_selected_index = index;
			                                                        if response.clicked() {
			                                                            self.open_or_launch_app_and_exit(app, ctx);
			                                                        } else if response.middle_clicked() {
			                                                            self.launch_app_and_exit(app, ctx);
			                                                        }
			                                                    }
		                                                    ui.painter().rect_filled(
		                                                        rect,
		                                                        egui::CornerRadius::same(10),
			                                                        if is_selected {
			                                                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 18)
			                                                        } else if response.hovered() {
			                                                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 10)
			                                                        } else {
			                                                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 5)
			                                                        },
		                                                    );
                                                            if is_selected {
                                                                ui.painter().rect_stroke(
                                                                    rect,
                                                                    egui::CornerRadius::same(10),
                                                                    egui::Stroke::new(
                                                                        1.5,
                                                                        egui::Color32::from_rgb(61, 174, 233),
                                                                    ),
                                                                    egui::StrokeKind::Inside,
                                                                );
                                                            }
                                                            let inner_rect = rect.shrink2(egui::vec2(6.0, 6.0));
                                                            let label_height = if self.app_icon_show_name {
                                                                (self.app_icon_name_size + 10.0).max(16.0)
                                                            } else {
                                                                0.0
                                                            };
                                                            let icon_center_y = inner_rect.min.y
                                                                + (inner_rect.height() - label_height)
                                                                    / 2.0;
	                                                            let icon_rect = egui::Rect::from_center_size(
	                                                                egui::pos2(rect.center().x, icon_center_y),
	                                                                app_icon_size,
	                                                            );
                                                                    if let Some(level) = audio_level {
                                                                        paint_audio_activity_ring(
                                                                            ui.painter(),
                                                                            icon_rect,
                                                                            level,
                                                                        );
                                                                    }
	                                                            let label_rect = egui::Rect::from_min_max(
                                                                egui::pos2(
                                                                    inner_rect.min.x,
                                                                    inner_rect.max.y - label_height,
                                                                ),
                                                                inner_rect.max,
                                                            );
                                                            paint_icon_in_rect(
                                                                ui,
                                                                app.icon_path.as_ref(),
                                                                icon_rect,
                                                                app_icon_size,
                                                            );
                                                            if self.pinned_app_positions.contains_key(&app.desktop_file_path) {
		                                                        ui.painter().text(
		                                                            egui::pos2(rect.max.x - 10.0, rect.min.y + 10.0),
	                                                            egui::Align2::CENTER_CENTER,
	                                                            "📌",
	                                                            egui::FontId::proportional(10.0),
		                                                            egui::Color32::WHITE,
		                                                        );
		                                                    }

                                                            if self.app_icon_show_name {
                                                                let label =
                                                                    truncate_tile_label(&app.name, tile_size);
                                                                paint_centered_title_job(
                                                                    ui,
                                                                    label_rect,
                                                                    &label,
                                                                    self.app_icon_name_size,
                                                                    filtered_app_name_highlight_segments
                                                                        .get(index)
                                                                        .map(Vec::as_slice)
                                                                        .unwrap_or(&[]),
                                                                    egui::Color32::from_rgba_unmultiplied(
                                                                        255, 255, 255, 210,
                                                                    ),
                                                                );
                                                            }
                                                                if let Some(movement) = helpers::pinned_app_drag_drop(ui, &response, app, is_pinned) {
                                                                    pending_pin_move = Some(movement);
                                                                }
                                                                    });
		                                                        }
	                                                    });
		                                                    self.rendered_side_panel_grid_columns =
		                                                        rendered_columns.max(1);
			                                                    self.rendered_side_panel_item_centers =
			                                                        rendered_item_centers;
	                                                } else {
	                                                    self.rendered_side_panel_item_centers.clear();
	                                                    self.rendered_side_panel_grid_columns = 1;
                                                        let gap = ui.spacing().item_spacing.y;
                                                        let (visible, _) = helpers::virtual_items(ui, viewport, filtered_apps.len(), 1, app_row_height, gap, scroll_to_side_selected.then_some(self.side_panel_selected_index));
                                                        for index in visible {
                                                            let item = &filtered_apps[index];
                                                            helpers::virtual_item(ui, index, egui::vec2(ui.available_width(), app_row_height), |ui| {
		                                                        let app = &item.0;
                                                            let is_pinned = self.pinned_app_positions.contains_key(&app.desktop_file_path);
                                                            let audio_level = self
                                                                .app_audio_sinks
                                                                .get(&app.desktop_file_path)
                                                                .and_then(|indices| playback_indicator_for_sinks(indices, &self.audio_visualizations, &self.muted_audio_sinks));
		                                                        let (rect, response) = ui.allocate_exact_size(
                                                            egui::vec2(ui.available_width(), app_row_height),
                                                            helpers::application_item_sense(is_pinned),
                                                        );
	                                                response.clone().context_menu(|ui| {
	                                                    let path = app.desktop_file_path.clone();
	                                                    let is_pinned = self.pinned_app_positions.contains_key(&path);
	                                                    let label = if is_pinned { "📌 Unpin application" } else { "📌 Pin application" };
	                                                    if ui.button(label).clicked() {
	                                                        if is_pinned {
	                                                            if let Some(pos) = self.pinned_apps.iter().position(|x| x == &path) {
	                                                                self.pinned_apps.remove(pos);
	                                                            }
	                                                        } else {
	                                                            self.pinned_apps.push(path.clone());
	                                                        }
	                                                        self.save_pinned_apps();
	                                                        ui.close();
	                                                    }
	                                                    ui.separator();
	                                                    let has_open_window = self.windows.iter().any(|window| {
	                                                        self.desktop_file_path_for_window(window).as_ref()
	                                                            == Some(&app.desktop_file_path)
	                                                    });
	                                                    if ui
	                                                        .add_enabled(has_open_window, egui::Button::new("Open window"))
	                                                        .clicked()
	                                                    {
	                                                        self.open_window_for_app_and_exit(app, ctx);
	                                                        ui.close();
	                                                    }
	                                                    if ui.button("Open new window").clicked() {
	                                                        self.launch_app_and_exit(app, ctx);
	                                                        ui.close();
	                                                    }
	                                                    if ui.button("Show info").clicked() {
		                                                    self.open_app_info_popup(ctx, app.clone());
		                                                    ui.close();
		                                                }
                                                                if ui.button("Show in Progs").clicked() {
                                                                    show_app_in_progs(app);
                                                                    ui.close();
                                                                }
		                                                });
		                                                if response.clicked() || response.middle_clicked() {
		                                                    if response.clicked() {
		                                                        self.open_or_launch_app_and_exit(app, ctx);
		                                                    } else if response.middle_clicked() {
		                                                        self.launch_app_and_exit(app, ctx);
		                                                    }
		                                                }
                                                        if response.hovered() {
                                                            ui.painter().rect_filled(
                                                                rect,
		                                                        egui::CornerRadius::same(8),
                                                                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 12),
                                                            );
                                                        }
                                                        let content_rect = inset_rect(
                                                            rect,
                                                            self.app_left_padding,
                                                            self.app_right_padding,
                                                            self.app_top_padding,
                                                            self.app_bottom_padding,
                                                        );
                                                        let mut child_ui = ui.new_child(
                                                            egui::UiBuilder::new()
                                                                .max_rect(content_rect)
                                                                .layout(egui::Layout::left_to_right(egui::Align::Center)),
                                                        );
                                                            let (icon_rect, _) = child_ui.allocate_exact_size(
                                                                app_icon_size,
                                                                egui::Sense::hover(),
                                                            );
                                                            if let Some(level) = audio_level {
                                                                paint_audio_activity_ring(
                                                                    child_ui.painter(),
                                                                    icon_rect,
                                                                    level,
                                                                );
                                                            }
                                                            paint_icon_in_rect(
                                                                &mut child_ui,
                                                                app.icon_path.as_ref(),
                                                                icon_rect,
                                                                app_icon_size,
                                                            );
                                                        child_ui.add_space(10.0);

	                                                        let display_title = filtered_app_display_titles
	                                                            .get(index)
	                                                            .map(String::as_str)
	                                                            .unwrap_or(&app.name);
		                                                        let show_search_metadata =
		                                                            !search_query.trim().is_empty();
	                                                        if self.win_show_path {
                                                            let text_min_x =
                                                                content_rect.min.x + app_icon_size.x + 10.0;
                                                            let text_rect = egui::Rect::from_min_max(
                                                                egui::pos2(text_min_x, content_rect.min.y),
                                                                content_rect.max,
                                                            );
                                                            let mut text_ui = ui.new_child(
                                                                egui::UiBuilder::new()
                                                                    .max_rect(text_rect)
                                                                    .layout(egui::Layout::top_down(
                                                                        egui::Align::Min,
                                                                    )),
                                                            );
	                                                            text_ui.spacing_mut().item_spacing.y = 0.0;
	                                                            let text_block_height = if show_search_metadata {
	                                                                self.win_line_height
	                                                            } else {
	                                                                self.win_line_height
	                                                                    + self.win_line_height * 0.8
	                                                                    + self.win_text_spacing
	                                                            };
	                                                            text_ui.add_space(
	                                                                ((content_rect.height() - text_block_height) / 2.0)
	                                                                    .max(0.0),
	                                                            );

	                                                            let title_response = text_ui.add(
	                                                                egui::Label::new(
                                                                            highlighted_title_job_from_segments(
                                                                                &display_title,
                                                                                self.win_title_size,
                                                                                filtered_app_highlight_segments
                                                                                    .get(index)
                                                                                    .map(|segments| segments.as_slice())
                                                                                    .unwrap_or(&[]),
                                                                            ),
                                                                        )
                                                                        .selectable(false)
		                                                                .sense(egui::Sense::hover())
	                                                                .truncate(),
	                                                            );
                                                            if self.disable_ibeam && title_response.hovered() {
                                                                text_ui
                                                                    .ctx()
                                                                    .set_cursor_icon(egui::CursorIcon::Default);
                                                            }

                                                            if !show_search_metadata {
	                                                            text_ui.add_space(self.win_text_spacing);

	                                                            let is_link = std::fs::symlink_metadata(
	                                                                &app.desktop_file_path,
	                                                            )
	                                                            .map(|m| m.file_type().is_symlink())
	                                                            .unwrap_or(false);
	                                                            let mut subtext = app
	                                                                .desktop_file_path
	                                                                .to_string_lossy()
	                                                                .to_string();
	                                                            if is_link {
	                                                                subtext.push('@');
	                                                            }
	                                                            let path_response = text_ui.add(
	                                                                egui::Label::new(
	                                                                    egui::RichText::new(subtext)
	                                                                        .color(egui::Color32::from_rgba_unmultiplied(
	                                                                            255, 255, 255, 130,
	                                                                        ))
	                                                                        .size(self.win_path_size)
	                                                                        .line_height(Some(
                                                                            self.win_line_height * 0.8,
		                                                                        )),
		                                                                )
                                                                    .selectable(false)
		                                                                .sense(egui::Sense::hover())
	                                                                .truncate(),
	                                                            );
	                                                            if self.disable_ibeam && path_response.hovered() {
	                                                                text_ui
	                                                                    .ctx()
	                                                                    .set_cursor_icon(egui::CursorIcon::Default);
	                                                            }
                                                            }
                                                        } else {
	                                                            let title_response = child_ui.add(
	                                                                egui::Label::new(
                                                                            highlighted_title_job_from_segments(
                                                                                &display_title,
                                                                                self.win_title_size,
                                                                                filtered_app_highlight_segments
                                                                                    .get(index)
                                                                                    .map(|segments| segments.as_slice())
                                                                                    .unwrap_or(&[]),
                                                                            ),
                                                                        )
                                                                        .selectable(false)
		                                                                .sense(egui::Sense::hover())
	                                                                .truncate(),
	                                                            );
                                                            if self.disable_ibeam && title_response.hovered() {
                                                                child_ui
                                                                    .ctx()
                                                                    .set_cursor_icon(egui::CursorIcon::Default);
                                                            }
                                                        }
                                                        if let Some(movement) = helpers::pinned_app_drag_drop(ui, &response, app, is_pinned) {
                                                            pending_pin_move = Some(movement);
                                                        }
                                                            });
                                                    }
                                                }
                                            });
	                            });
	                        });
	                        ui.spacing_mut().item_spacing = previous_spacing;
	                    }

                    if let Some(movement) = pending_pin_move
                        && helpers::move_pinned_app(&mut self.pinned_apps, &movement)
                    {
                        self.save_pinned_apps();
                        if search_query.trim().is_empty()
                            && let Some(index) = self.default_apps().iter().position(|(app, _)| app.desktop_file_path == movement.from)
                        {
                            if self.mode == LauncherMode::Apps {
                                self.selected_index = index;
                            } else {
                                self.active_pane = ActivePane::Apps;
                                self.side_panel_selected_index = index;
                            }
                        }
                        ctx.request_repaint();
                    }
                    helpers::show_pinned_app_drag(ctx);

                    // Custom drag-resize handle at the bottom-right corner
                    let resize_handle_size = egui::vec2(16.0, 16.0);
                    let resize_rect = egui::Rect::from_min_size(
                        ui.max_rect().max - resize_handle_size,
                        resize_handle_size,
                    );

                    let resize_response = ui.allocate_rect(resize_rect, egui::Sense::drag());

                    // Draw visual resize handle (diagonal grip lines)
                    let color = egui::Color32::from_rgba_unmultiplied(255, 255, 255, 100);
                    let br = resize_rect.max - egui::vec2(2.0, 2.0);
                    for i in 0..3 {
                        let offset = i as f32 * 4.0;
                        ui.painter().line_segment(
                            [
                                br - egui::vec2(offset + 4.0, 0.0),
                                br - egui::vec2(0.0, offset + 4.0),
                            ],
                            egui::Stroke::new(1.0, color),
                        );
                    }

                    if resize_response.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeSouthEast);
                    }

                    if resize_response.drag_started() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::BeginResize(
                            egui::ResizeDirection::SouthEast,
                        ));
                    }

                    if self.show_settings_menu {
                        self.show_settings_popup(ctx);
                    }
                    if self.show_history_popup {
                        self.show_history_native_viewport(ctx);
                    }
                    self.show_info_popups(ctx);
                    self.show_terminal_maintenance(ctx);
                    self.show_deployment_warnings(ctx);
                    self.show_terminal_action_message(ctx);
                    if let Some(event) = crate::popups::show_window_update_dialog(ctx, pending_window_update) {
                        let _ = self.popup_event_sender.send(event);
                        ctx.request_repaint();
                    }

                    if let Some(ref resp) = text_edit_response {
                        if ctx.input(|i| i.focused) && !launcher_modal_open(ctx) {
                            resp.request_focus();
                        }
                    }

                    if self.mode == LauncherMode::Windows && !filtered_windows.is_empty() {
                        self.last_selected_window_id = filtered_windows.get(self.selected_index).map(|w| w.id.clone());
                    } else {
                        self.last_selected_window_id = None;
                    }
                });
            });

        if self.recovery_prompt {
            egui::Window::new("Restore previous session?")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label("A saved window session is available. Restore it?");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Restore missing windows").clicked() {
                            self.recovery_prompt = false;
                            std::thread::spawn(|| {
                                match applicationlauncher::tracker::TrackerClient::connect()
                                    .and_then(|client| {
                                        let report = client.restore_recovery()?;
                                        client.wait_for_restore_report(report)
                                    }) {
                                    Ok(report) => applicationlauncher::diagnostic_line!(&format!(
                                        "Recovery restore: {} matched, {} launched, {} failures",
                                        report.matched,
                                        report.launched,
                                        report.failures.len()
                                    )),
                                    Err(err) => applicationlauncher::diagnostic_line!(&format!(
                                        "Recovery restore failed: {err}"
                                    )),
                                }
                            });
                        }
                        if ui.button("Not now").clicked() {
                            self.recovery_prompt = false;
                            std::thread::spawn(|| {
                                if let Ok(client) =
                                    applicationlauncher::tracker::TrackerClient::connect()
                                {
                                    let _ = client.dismiss_recovery();
                                }
                            });
                        }
                    });
                });
        }
    }

    fn on_exit(&mut self) {
        if let Some(settings) = self.pending_settings_save.take() {
            save_launcher_settings(settings);
        }
        if let Some(state) = &self.settings_popup_state
            && let Ok(mut state) = state.lock()
        {
            state.flush_pending_save_now();
        }
        self.save_window_size();
    }
}
