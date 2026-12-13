use super::*;

impl App {
    pub(super) fn render_panel(&mut self, ctx: &egui::Context, modal_open: bool) {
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

                    let search_query = self.search_query.trim().to_string();
                    let has_search_query = !search_query.is_empty();
                    let results = self.panel_results(&search_query);
                    let filtered_apps = &results.apps;
                    let filtered_windows = &results.windows;
                    let filtered_app_display_titles = &results.app_display_titles;
                    let filtered_app_highlight_segments = &results.app_highlight_segments;
                    let filtered_app_name_highlight_segments = &results.app_name_highlight_segments;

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
let app = &filtered_apps[index].0;
        let highlights = filtered_app_name_highlight_segments.get(index).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(movement) = self.app_tile(ui, app, index, false, scroll_to_selected, app_icon_size, highlights) {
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
                        let mut list = egui::ScrollArea::vertical()
                            .wheel_scroll_multiplier(egui::vec2(1.0, sensitivity))
                            .auto_shrink([false, true])
                            .id_salt(match self.mode {
                                LauncherMode::Apps => "apps_main_list_scroll",
                                LauncherMode::Windows => "windows_main_list_scroll",
                            })
                            .max_height(list_height);
                        if self.mode == LauncherMode::Windows {
                            let interrupt = scroll_to_selected || search_query_changed || modal_open;
                            list = self.window_scroll.animate(ctx, list, interrupt);
                        }
                        let output = list.show_viewport(ui, |ui, viewport| {
                                    if self.mode == LauncherMode::Apps {
                                        helpers::application_scroll_content(ui, viewport);
                                    }
                                    let previous_item_spacing = ui.spacing().item_spacing;
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    let (visible, centers) = helpers::virtual_items(ui, viewport, total_items, 1, row_height, 0.0, scroll_to_selected.then_some(self.selected_index));
                                    rendered_window_row_centers = centers;
				                                for index in visible {
                                            helpers::virtual_item(ui, index, egui::vec2(ui.available_width(), row_height), |ui| {
if self.mode == LauncherMode::Apps {
let app = &filtered_apps[index].0;
        let title = filtered_app_display_titles.get(index).map(String::as_str).unwrap_or(&app.name);
        let highlights = filtered_app_highlight_segments.get(index).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(movement) = self.app_row(ui, app, index, false, scroll_to_selected, row_height, app_icon_size, title, highlights, !search_query.is_empty()) {
            pending_pin_move = Some(movement);
        }
return;
}

            if let Some(target) = self.window_row(ui, &results, index, row_height, window_icon_size,
                scroll_to_selected, &search_query, terminal_run_result_index, terminal_cd_result_index,
                &duplicate_window_titles)
            {
                pending_window_update = Some(target);
            }
                                            });
			                                }
                                    ui.spacing_mut().item_spacing = previous_item_spacing;
			                            });
                        if self.mode == LauncherMode::Windows {
                            self.window_scroll.record(ui, &output);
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
                                                                    helpers::virtual_item(ui, index, egui::vec2(self.app_icon_tile_size, self.app_icon_tile_size), |ui| {
let app = &filtered_apps[index].0;
        let highlights = filtered_app_name_highlight_segments.get(index).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(movement) = self.app_tile(ui, app, index, true, scroll_to_side_selected, app_icon_size, highlights) {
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
                                                            helpers::virtual_item(ui, index, egui::vec2(ui.available_width(), app_row_height), |ui| {
let app = &filtered_apps[index].0;
        let title = filtered_app_display_titles.get(index).map(String::as_str).unwrap_or(&app.name);
        let highlights = filtered_app_highlight_segments.get(index).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(movement) = self.app_row(ui, app, index, true, scroll_to_side_selected, app_row_height, app_icon_size, title, highlights, !search_query.is_empty()) {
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
    }

    pub(super) fn render_recovery_prompt(&mut self, ctx: &egui::Context) {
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
}
