use super::*;

impl App {
    pub(super) fn update_sources(
        &mut self,
        ctx: &egui::Context,
        frame: &eframe::Frame,
    ) -> Option<bool> {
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
            return None;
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

        Some(modal_open)
    }
}
