use super::*;

mod app_items;
mod panel;
mod results;
mod sources;
mod window_row;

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
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        applicationlauncher::observe! { applicationlauncher::observability::sample_gui_frame(input); }
        if !self.info_only_host.enabled && input.viewport_id == egui::ViewportId::ROOT {
            self.window_size
                .observe(input, ctx.zoom_factor(), Instant::now());
            self.panel_scroll.input(
                ctx,
                input,
                self.win_scroll_sensitivity,
                self.app_scroll_sensitivity,
            );
        }
        let ignored = self.ime_input_filter.filter(input);
        if ignored != 0 {
            applicationlauncher::observe! { applicationlauncher::observability::add(
                applicationlauncher::observability::Counter::IgnoredIdleImeEvents,
                ignored as u64,
            ); }
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let Some(modal_open) = self.update_sources(ctx, frame) else {
            return;
        };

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

        self.render_panel(ctx, modal_open);
        self.panel_scroll.schedule(ctx, frame);
        self.render_recovery_prompt(ctx);
    }

    fn on_exit(&mut self) {
        self.panel_scroll.cancel();
        if let Some(settings) = self.pending_settings_save.take() {
            save_launcher_settings(settings);
        }
        if let Some(state) = &self.settings_popup_state
            && let Ok(mut state) = state.lock()
        {
            state.flush_pending_save_now();
        }
        self.window_size.save_pending();
    }
}
