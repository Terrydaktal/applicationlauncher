use super::*;

impl App {
    pub(super) fn window_row(
        &mut self,
        ui: &mut egui::Ui,
        results: &FilteredSearchResults,
        index: usize,
        row_height: f32,
        window_icon_size: egui::Vec2,
        scroll_to_selected: bool,
        search_query: &str,
        terminal_run_result_index: Option<usize>,
        terminal_cd_result_index: Option<usize>,
        duplicate_window_titles: &HashMap<(String, String), usize>,
    ) -> Option<InfoUpdateTarget> {
        let ctx = &ui.ctx().clone();
        let filtered_windows = &results.windows;
        let filtered_window_display_titles = &results.window_display_titles;
        let filtered_window_highlight_segments = &results.window_highlight_segments;
        let mut pending_window_update = None;
        let terminal_action_label = if terminal_run_result_index == Some(index) {
            Some("run in Terminal")
        } else if terminal_cd_result_index == Some(index) {
            Some("cd in Terminal")
        } else {
            None
        };
        let is_selected = index == self.selected_index && self.active_pane == ActivePane::Windows;
        let has_duplicate_window_title = filtered_windows
            .get(index)
            .and_then(duplicate_window_group_key)
            .and_then(|key| duplicate_window_titles.get(&key).copied())
            .is_some_and(|count| count > 1);
        let demands_attention = filtered_windows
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

        ui.painter()
            .rect_filled(row_visual_rect, egui::CornerRadius::same(8), bg_color);
        if is_selected {
            ui.painter().rect_stroke(
                row_visual_rect.shrink(0.5),
                egui::CornerRadius::same(8),
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(61, 174, 233, 140),
                ),
                egui::StrokeKind::Inside,
            );
        }

        // Premium left accent highlight bar
        if is_selected {
            let accent_size = selected_row_accent_size(row_visual_rect.height());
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
        let last_activation_rect = if self.win_show_last_activation {
            Some(egui::Rect::from_min_max(
                egui::pos2(
                    content_rect.max.x - WINDOW_LAST_ACTIVATION_COLUMN_WIDTH,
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
                    content_rect.max.x - WINDOW_LAST_ACTIVATION_COLUMN_WIDTH,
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

        if let Some(terminal_action_label) = terminal_action_label {
            let (icon_rect, _) =
                child_ui.allocate_exact_size(window_icon_size, egui::Sense::hover());
            child_ui.painter().rect_filled(
                icon_rect.shrink(2.0),
                egui::CornerRadius::same(5),
                egui::Color32::from_rgba_unmultiplied(61, 174, 233, 45),
            );
            child_ui.painter().rect_stroke(
                icon_rect.shrink(2.0),
                egui::CornerRadius::same(5),
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(61, 174, 233, 120),
                ),
                egui::StrokeKind::Inside,
            );
            child_ui.painter().text(
                icon_rect.center(),
                egui::Align2::CENTER_CENTER,
                ">_",
                egui::FontId::monospace(15.0),
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 220),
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
                        egui::RichText::new(search_query)
                            .color(egui::Color32::from_rgba_unmultiplied(255, 255, 255, 130))
                            .size(self.win_path_size)
                            .line_height(Some(self.win_line_height * 0.8)),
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
                .and_then(|indices| {
                    playback_indicator_for_sinks(
                        indices,
                        &self.audio_visualizations,
                        &self.muted_audio_sinks,
                    )
                });

            // Icon render
            let (icon_rect, _) =
                child_ui.allocate_exact_size(window_icon_size, egui::Sense::hover());
            if let Some(level) = audio_level {
                paint_audio_activity_ring(child_ui.painter(), icon_rect, level);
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
            let show_search_metadata = !search_query.trim().is_empty();

            if self.win_show_path {
                child_ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;

                    let title_response = ui.add(
                        egui::Label::new(highlighted_title_job_from_segments(
                            &display_title,
                            self.win_title_size,
                            filtered_window_highlight_segments
                                .get(index)
                                .map(|segments| segments.as_slice())
                                .unwrap_or(&[]),
                        ))
                        .sense(egui::Sense::hover())
                        .truncate(),
                    );
                    if self.disable_ibeam && title_response.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
                    }

                    if !show_search_metadata {
                        ui.add_space(self.win_text_spacing);

                        let subtext = if let Some(ref path) = win.cwd_path {
                            let path_display = display_path(path);
                            if let Some(ref command_summary) = win.command_summary {
                                if !normalize_app_match_key(command_summary)
                                    .eq(&normalize_app_match_key(&path_display))
                                {
                                    format!("{} | {}", path_display, command_summary)
                                } else {
                                    path_display
                                }
                            } else {
                                path_display
                            }
                        } else if let Some(ref command_summary) = win.command_summary {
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
                        } else if let Some(ref proc_name) = win.active_process {
                            format!("{} (running: {})", win.class, proc_name)
                        } else {
                            win.class.clone()
                        };
                        let path_response = ui.add(
                            egui::Label::new(
                                egui::RichText::new(subtext)
                                    .color(egui::Color32::from_rgba_unmultiplied(
                                        255, 255, 255, 130,
                                    ))
                                    .size(self.win_path_size)
                                    .line_height(Some(self.win_line_height * 0.8)),
                            )
                            .sense(egui::Sense::hover())
                            .truncate(),
                        );
                        if self.disable_ibeam && path_response.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
                        }
                    }
                });
            } else {
                let title_response = child_ui.add(
                    egui::Label::new(highlighted_title_job_from_segments(
                        &display_title,
                        self.win_title_size,
                        filtered_window_highlight_segments
                            .get(index)
                            .map(|segments| segments.as_slice())
                            .unwrap_or(&[]),
                    ))
                    .sense(egui::Sense::hover())
                    .truncate(),
                );
                if self.disable_ibeam && title_response.hovered() {
                    child_ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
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
                    format_last_activation_age(window.last_activated_at_ms),
                    egui::FontId::proportional(self.win_path_size),
                    egui::Color32::from_rgba_unmultiplied(255, 255, 255, 150),
                );
            }
        }

        let overlay_response = ui.interact(
            rect,
            ui.id().with(("main_row_overlay", index)),
            egui::Sense::click(),
        );

        if terminal_action_label.is_none() {
            overlay_response.clone().context_menu(|ui| {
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
                let matching_sinks = self
                    .window_audio_cache
                    .sink_matches
                    .get(&win.id)
                    .cloned()
                    .unwrap_or_default();
                if !matching_sinks.is_empty() {
                    ui.separator();
                    ui.label("🔊 Volume Control");
                    for sink in &matching_sinks {
                        let sink_index = sink.index;
                        let sink_process_id =
                            sink.properties.get("application.process.id").cloned();
                        let current_vol = sink_display_volume_percent(sink) as f32;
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
                                            cached_sink.properties.get("application.process.id")
                                                == Some(pid)
                                        });
                                    if same_group {
                                        set_sink_input_mute(cached_sink.index, current_mute);
                                        cached_sink.mute = current_mute;
                                    }
                                }
                            }

                            // Volume slider
                            let mut vol_val = current_vol as u32;
                            if ui
                                .add(egui::Slider::new(&mut vol_val, 0..=100).show_value(true))
                                .changed()
                            {
                                for cached_sink in
                                    Arc::make_mut(&mut self.cached_sink_inputs).iter_mut()
                                {
                                    let same_group = cached_sink.index == sink_index
                                        || sink_process_id.as_ref().is_some_and(|pid| {
                                            cached_sink.properties.get("application.process.id")
                                                == Some(pid)
                                        });
                                    if same_group {
                                        set_sink_input_volume(cached_sink.index, vol_val);
                                        if let Some(chan) = cached_sink.volume.values_mut().next() {
                                            chan.value_percent = format!("{}%", vol_val);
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
            });
        }

        if overlay_response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        if overlay_response.clicked() {
            self.active_pane = ActivePane::Windows;
            self.selected_index = index;
            if terminal_run_result_index == Some(index) {
                launch_terminal_command(search_query);
                ctx.request_repaint();
            } else if terminal_cd_result_index == Some(index) {
                launch_terminal_cd(search_query);
                ctx.request_repaint();
            } else {
                self.activate_and_exit(filtered_windows[index].id.clone(), ctx);
            }
        } else if overlay_response.middle_clicked() && terminal_action_label.is_none() {
            self.active_pane = ActivePane::Windows;
            self.selected_index = index;
            self.clone_window_and_exit(&filtered_windows[index], ctx);
        }

        pending_window_update
    }
}
