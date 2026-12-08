use super::*;

type Highlights<'a> = &'a [(usize, usize, bool)];

impl App {
    fn app_item_menu(&mut self, ui: &mut egui::Ui, app: &AppInfo, reorder: bool) {
        let ctx = ui.ctx().clone();
        let path = &app.desktop_file_path;
        let pinned = self.pinned_apps.iter().position(|entry| entry == path);
        if ui
            .button(if pinned.is_some() {
                "📌 Unpin application"
            } else {
                "📌 Pin application"
            })
            .clicked()
        {
            if let Some(index) = pinned {
                self.pinned_apps.remove(index);
            } else {
                self.pinned_apps.push(path.clone());
            }
            self.save_pinned_apps();
            ui.close();
            return;
        }
        if let Some(index) = pinned.filter(|_| reorder) {
            for (target, label) in [
                (index.checked_sub(1), "⬅ Move left"),
                (
                    (index + 1 < self.pinned_apps.len()).then_some(index + 1),
                    "➡ Move right",
                ),
            ] {
                if let Some(target) = target
                    && ui.button(label).clicked()
                {
                    self.pinned_apps.swap(index, target);
                    self.save_pinned_apps();
                    ui.close();
                }
            }
        }
        ui.separator();
        let open = self.window_for_app(app).is_some();
        if ui
            .add_enabled(open, egui::Button::new("Open window"))
            .clicked()
        {
            self.open_window_for_app_and_exit(app, &ctx);
            ui.close();
        }
        if ui.button("Open new window").clicked() {
            self.launch_app_and_exit(app, &ctx);
            ui.close();
        }
        if ui.button("Show info").clicked() {
            self.open_app_info_popup(&ctx, app.clone());
            ui.close();
        }
        if ui.button("Show in Progs").clicked() {
            show_app_in_progs(app);
            ui.close();
        }
    }

    fn app_item_response(
        &mut self,
        ui: &mut egui::Ui,
        app: &AppInfo,
        response: &egui::Response,
        index: usize,
        side: bool,
        tile: bool,
    ) -> Option<helpers::PinnedAppMove> {
        response
            .clone()
            .context_menu(|ui| self.app_item_menu(ui, app, tile && !side));
        if response.clicked() || response.middle_clicked() {
            if side {
                self.active_pane = ActivePane::Apps;
                self.side_panel_selected_index = index;
            } else {
                self.selected_index = index;
            }
            if response.clicked() {
                self.open_or_launch_app_and_exit(app, ui.ctx());
            } else {
                self.launch_app_and_exit(app, ui.ctx());
            }
        }
        helpers::pinned_app_drag_drop(
            ui,
            response,
            app,
            self.pinned_app_positions
                .contains_key(&app.desktop_file_path),
        )
    }

    fn draw_app_icon(&self, ui: &mut egui::Ui, app: &AppInfo, rect: egui::Rect, size: egui::Vec2) {
        if let Some(level) = self
            .app_audio_sinks
            .get(&app.desktop_file_path)
            .and_then(|indices| {
                playback_indicator_for_sinks(
                    indices,
                    &self.audio_visualizations,
                    &self.muted_audio_sinks,
                )
            })
        {
            paint_audio_activity_ring(ui.painter(), rect, level);
        }
        paint_icon_in_rect(ui, app.icon_path.as_ref(), rect, size);
    }

    pub(super) fn app_tile(
        &mut self,
        ui: &mut egui::Ui,
        app: &AppInfo,
        index: usize,
        side: bool,
        scroll: bool,
        icon_size: egui::Vec2,
        highlights: Highlights<'_>,
    ) -> Option<helpers::PinnedAppMove> {
        let size = self.app_icon_tile_size;
        let pinned = self
            .pinned_app_positions
            .contains_key(&app.desktop_file_path);
        let selected = if side {
            self.active_pane == ActivePane::Apps && index == self.side_panel_selected_index
        } else {
            index == self.selected_index
        };
        let (rect, response) = ui.allocate_exact_size(
            egui::Vec2::splat(size),
            helpers::application_item_sense(pinned),
        );
        show_immediate_icon_tooltip(&response, &app.name);
        if selected && scroll {
            response.scroll_to_me(None);
        }
        let radius = egui::CornerRadius::same(if side { 10 } else { 12 });
        let fill = if selected {
            18
        } else if response.hovered() {
            10
        } else if side {
            5
        } else {
            4
        };
        ui.painter()
            .rect_filled(rect, radius, egui::Color32::from_white_alpha(fill));
        if selected || !side {
            let stroke = if selected {
                egui::Stroke::new(1.5, egui::Color32::from_rgb(61, 174, 233))
            } else {
                egui::Stroke::new(1.0, egui::Color32::from_white_alpha(10))
            };
            ui.painter()
                .rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);
        }
        let inner = rect.shrink(6.0);
        let label_height = if self.app_icon_show_name {
            (self.app_icon_name_size + 10.0).max(16.0)
        } else {
            0.0
        };
        let icon_center = egui::pos2(rect.center().x, inner.center().y - label_height / 2.0);
        self.draw_app_icon(
            ui,
            app,
            egui::Rect::from_center_size(icon_center, icon_size),
            icon_size,
        );
        if pinned {
            let offset = if side { 10.0 } else { 12.0 };
            ui.painter().text(
                egui::pos2(rect.max.x - offset, rect.min.y + offset),
                egui::Align2::CENTER_CENTER,
                "📌",
                egui::FontId::proportional(if side { 10.0 } else { 11.0 }),
                egui::Color32::WHITE,
            );
        }
        if self.app_icon_show_name {
            let label_rect = egui::Rect::from_min_max(
                egui::pos2(inner.min.x, inner.max.y - label_height),
                inner.max,
            );
            paint_centered_title_job(
                ui,
                label_rect,
                &truncate_tile_label(&app.name, size),
                self.app_icon_name_size,
                highlights,
                egui::Color32::from_white_alpha(210),
            );
        }
        self.app_item_response(ui, app, &response, index, side, true)
    }

    pub(super) fn app_row(
        &mut self,
        ui: &mut egui::Ui,
        app: &AppInfo,
        index: usize,
        side: bool,
        scroll: bool,
        height: f32,
        icon_size: egui::Vec2,
        title: &str,
        highlights: Highlights<'_>,
        searching: bool,
    ) -> Option<helpers::PinnedAppMove> {
        let pinned = self
            .pinned_app_positions
            .contains_key(&app.desktop_file_path);
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            helpers::application_item_sense(pinned),
        );
        let selected = !side && index == self.selected_index;
        if selected && scroll {
            response.scroll_to_me(None);
        }
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let visible = rect.intersect(ui.clip_rect());
        let radius = egui::CornerRadius::same(8);
        let fill = if selected {
            18
        } else if response.hovered() {
            if side { 12 } else { 9 }
        } else {
            0
        };
        ui.painter()
            .rect_filled(visible, radius, egui::Color32::from_white_alpha(fill));
        if selected {
            let blue = egui::Color32::from_rgb(61, 174, 233);
            ui.painter().rect_stroke(
                visible.shrink(0.5),
                radius,
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(61, 174, 233, 140),
                ),
                egui::StrokeKind::Inside,
            );
            let size = selected_row_accent_size(visible.height());
            let center = egui::pos2(visible.min.x + 2.0 + size.x / 2.0, visible.center().y);
            ui.painter().rect_filled(
                egui::Rect::from_center_size(center, size),
                egui::CornerRadius::same(2),
                blue,
            );
        }
        let (l, r, t, b) = if side {
            (
                self.app_left_padding,
                self.app_right_padding,
                self.app_top_padding,
                self.app_bottom_padding,
            )
        } else {
            (
                self.win_left_padding,
                self.win_right_padding,
                self.win_top_padding,
                self.win_bottom_padding,
            )
        };
        let content = inset_rect(rect, l, r, t, b);
        let mut text = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(content)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let (icon, _) = text.allocate_exact_size(icon_size, egui::Sense::hover());
        self.draw_app_icon(&mut text, app, icon, icon_size);
        text.add_space(10.0);
        if self.win_show_path {
            let text_rect = egui::Rect::from_min_max(
                egui::pos2(content.min.x + icon_size.x + 10.0, content.min.y),
                content.max,
            );
            text = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(text_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            text.spacing_mut().item_spacing.y = 0.0;
            let height = self.win_line_height
                + if searching {
                    0.0
                } else {
                    self.win_line_height * 0.8 + self.win_text_spacing
                };
            text.add_space(((content.height() - height) / 2.0).max(0.0));
        }
        text.add(
            egui::Label::new(highlighted_title_job_from_segments(
                title,
                self.win_title_size,
                highlights,
            ))
            .selectable(false)
            .truncate(),
        );
        if self.win_show_path && !searching {
            text.add_space(self.win_text_spacing);
            let mut path = app.desktop_file_path.to_string_lossy().into_owned();
            if app.desktop_file_path.is_symlink() {
                path.push('@');
            }
            text.add(
                egui::Label::new(
                    egui::RichText::new(path)
                        .size(self.win_path_size)
                        .line_height(Some(self.win_line_height * 0.8))
                        .color(egui::Color32::from_white_alpha(130)),
                )
                .selectable(false)
                .truncate(),
            );
        }
        if pinned && !side {
            text.add_space(4.0);
            text.label(
                egui::RichText::new("📌")
                    .size(11.0)
                    .color(egui::Color32::from_rgb(61, 174, 233)),
            );
        }
        self.app_item_response(ui, app, &response, index, side, false)
    }
}
