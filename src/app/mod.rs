mod commands;
mod desktop_match;
mod feed;
mod helpers;
mod input;
#[cfg(test)]
mod maintenance_ui_tests;
mod popups;
mod settings;
pub(crate) mod terminal_maintenance;
#[cfg(test)]
mod tests;
mod view;
#[cfg(test)]
mod window_branding_tests;
mod window_list;
use eframe::egui;
pub(crate) use helpers::{
    effective_list_row_height, filtered_search_cache_key, grid_move_down, grid_move_up, inset_rect,
    load_window_size, nearest_center_index, paint_centered_title_job, paint_icon_in_rect,
    selected_row_accent_size, setup_system_fonts, show_immediate_icon_tooltip,
    window_search_refresh_deadline,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
    mpsc::{Receiver, Sender, SyncSender},
};
use std::time::{Duration, Instant};

use crate::models::*;
use crate::*;

const HISTORY_POPUP_REFRESH_INTERVAL_MS: u64 = 750;
const WINDOW_LAST_ACTIVATION_COLUMN_WIDTH: f32 = 42.0;
const DEPLOYMENT_WARNING_DURATION: Duration = Duration::from_secs(3);

struct ForegroundNoticeTimer {
    visible_until: Instant,
    was_focused: bool,
}

impl ForegroundNoticeTimer {
    fn new(now: Instant) -> Self {
        Self {
            visible_until: now + DEPLOYMENT_WARNING_DURATION,
            was_focused: false,
        }
    }

    fn update(&mut self, now: Instant, focused: bool, focus_requested: bool) {
        if focus_requested || (focused && !self.was_focused) {
            self.visible_until = now + DEPLOYMENT_WARNING_DURATION;
        }
        self.was_focused = focused;
    }

    fn remaining(&self, now: Instant) -> Option<Duration> {
        self.visible_until
            .checked_duration_since(now)
            .filter(|remaining| !remaining.is_zero())
    }
}

#[derive(Default)]
struct HistoryPopupState {
    history: Vec<applicationlauncher::tracker::HistoryEntry>,
    snapshots: Vec<applicationlauncher::tracker::SnapshotSummary>,
    snapshot_name: String,
    show_sessions: bool,
    loading: bool,
    action_pending: bool,
    refresh_in_flight: bool,
    tracker_client: Option<applicationlauncher::tracker::TrackerClient>,
    generation: Option<(String, u64)>,
    last_refresh_started: Option<Instant>,
    message: Option<String>,
}

fn refresh_history_popup(state: Arc<std::sync::Mutex<HistoryPopupState>>, ctx: egui::Context) {
    let (client, generation) = if let Ok(mut state) = state.lock() {
        if state.refresh_in_flight {
            return;
        }
        state.refresh_in_flight = true;
        state.last_refresh_started = Some(Instant::now());
        (state.tracker_client.take(), state.generation.clone())
    } else {
        return;
    };
    std::thread::spawn(move || {
        let mut client = client;
        let result = (|| {
            if client.is_none() {
                client = Some(applicationlauncher::tracker::TrackerClient::connect()?);
            }
            let client = client.as_ref().unwrap();
            let status = client.status()?;
            let current = (status.run_id, status.history_generation);
            if generation.as_ref() == Some(&current) {
                return Ok(None);
            }
            Ok::<_, String>(Some((current, client.history(500)?, client.snapshots()?)))
        })();
        if let Ok(mut state) = state.lock() {
            state.loading = false;
            state.refresh_in_flight = false;
            match result {
                Ok(Some((generation, history, snapshots))) => {
                    state.generation = Some(generation);
                    state.tracker_client = client;
                    state.history = history;
                    state.snapshots = snapshots;
                }
                Ok(None) => {
                    state.tracker_client = client;
                }
                Err(err) => {
                    state.tracker_client = None;
                    state.message = Some(format!("Tracker unavailable: {err}"));
                }
            }
        }
        ctx.request_repaint();
    });
}

fn history_age(timestamp_ms: i64) -> String {
    let seconds = ((applicationlauncher::tracker::now_ms() - timestamp_ms).max(0) / 1000) as u64;
    match seconds {
        0..=59 => format!("{seconds}s ago"),
        60..=3599 => format!("{}m ago", seconds / 60),
        3600..=86_399 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

fn format_activation_time(timestamp_ms: Option<i64>) -> String {
    let Some(timestamp_ms) = timestamp_ms.filter(|timestamp| *timestamp > 0) else {
        return "Not recorded yet".to_string();
    };
    format!(
        "{} UTC ({})",
        format_utc_timestamp(timestamp_ms),
        history_age(timestamp_ms)
    )
}

fn format_utc_timestamp(timestamp_ms: i64) -> String {
    let seconds = timestamp_ms.div_euclid(1000);
    let milliseconds = timestamp_ms.rem_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let hour = day_seconds / 3_600;
    let minute = day_seconds % 3_600 / 60;
    let second = day_seconds % 60;

    // Convert days since Unix epoch to a proleptic Gregorian UTC date.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);

    format!("{day:02}-{month:02}-{year:04} {hour:02}:{minute:02}:{second:02}.{milliseconds:03}")
}

fn snapshot_label(snapshot: &applicationlauncher::tracker::SnapshotSummary) -> String {
    if matches!(snapshot.kind.as_str(), "recent" | "hourly") {
        let timestamp = format_utc_timestamp(snapshot.created_at_ms);
        let minutes = timestamp
            .rsplit_once(':')
            .map_or(timestamp.as_str(), |(prefix, _)| prefix);
        let tier = if snapshot.kind == "recent" {
            "5-minute"
        } else {
            "Hourly"
        };
        format!("{tier} {minutes} UTC")
    } else {
        snapshot
            .name
            .clone()
            .unwrap_or_else(|| "Unnamed session".into())
    }
}

fn snapshot_daemon_label(snapshot: &applicationlauncher::tracker::SnapshotSummary) -> String {
    let version = snapshot
        .daemon_version
        .as_deref()
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .map(|version| format!("Daemon {version}"))
        .unwrap_or_else(|| "Daemon version not recorded".into());
    let Some(build) = snapshot
        .daemon_build_id
        .as_deref()
        .map(str::trim)
        .filter(|build| !build.is_empty())
    else {
        return version;
    };
    let short_build = build
        .rsplit('-')
        .next()
        .filter(|suffix| suffix.len() == 16 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .unwrap_or(build);
    format!("{version} - build {short_build}")
}

fn format_last_activation_age(timestamp_ms: Option<i64>) -> String {
    let Some(timestamp_ms) = timestamp_ms.filter(|timestamp| *timestamp > 0) else {
        return "-".to_string();
    };

    let elapsed_seconds =
        ((applicationlauncher::tracker::now_ms() - timestamp_ms).max(0) / 1000) as u64;
    match elapsed_seconds {
        0..=59 => format!("{elapsed_seconds}s"),
        60..=3_599 => format!("{}m", elapsed_seconds / 60),
        _ => format!("{}h", elapsed_seconds / 3_600),
    }
}

fn format_restore_report(report: applicationlauncher::tracker::RestoreReport) -> String {
    use applicationlauncher::tracker::RestoreOutcomeStatus;

    let exact = report
        .outcomes
        .iter()
        .filter(|outcome| outcome.status == RestoreOutcomeStatus::Exact)
        .count();
    let adjusted = report
        .outcomes
        .iter()
        .filter(|outcome| outcome.status == RestoreOutcomeStatus::Adjusted)
        .count();
    let failed = report
        .outcomes
        .iter()
        .filter(|outcome| outcome.status == RestoreOutcomeStatus::Failed)
        .count();
    let phase = if report.in_progress {
        "still running"
    } else {
        "finished"
    };
    let reported_failures = report.failures.len();
    let mut lines = vec![format!(
        "Restore {phase}: {} existing, {} launched, {exact} exact, {adjusted} adjusted, {failed} failed, {reported_failures} reported issues",
        report.matched, report.launched,
    )];
    for outcome in report.outcomes {
        let status = match outcome.status {
            RestoreOutcomeStatus::Pending => "Pending",
            RestoreOutcomeStatus::Exact => "Exact",
            RestoreOutcomeStatus::Adjusted => "Adjusted",
            RestoreOutcomeStatus::Failed => "Failed",
        };
        lines.push(format!("{status}: {} - {}", outcome.title, outcome.detail));
    }
    lines.join("\n")
}

fn finish_restore_action(
    client: &applicationlauncher::tracker::TrackerClient,
    report: applicationlauncher::tracker::RestoreReport,
) -> Result<String, String> {
    client
        .wait_for_restore_report(report)
        .map(format_restore_report)
}

fn run_history_action(
    state: Arc<std::sync::Mutex<HistoryPopupState>>,
    ctx: egui::Context,
    action: impl FnOnce(applicationlauncher::tracker::TrackerClient) -> Result<String, String>
    + Send
    + 'static,
) {
    if let Ok(mut state) = state.lock() {
        if state.action_pending {
            return;
        }
        state.action_pending = true;
    }
    ctx.request_repaint();
    std::thread::spawn(move || {
        let result = applicationlauncher::tracker::TrackerClient::connect().and_then(action);
        if let Ok(mut state) = state.lock() {
            state.message = Some(result.unwrap_or_else(|err| format!("Failed: {err}")));
            state.loading = true;
            state.action_pending = false;
        }
        refresh_history_popup(state, ctx);
    });
}

pub(crate) struct App {
    mode: LauncherMode,
    windows: Vec<WindowInfo>,
    window_list: window_list::WindowListAdmissions,
    launcher_window: Option<WindowInfo>,
    window_search_documents: Vec<PreparedSearchDocument>,
    dirty_window_search_documents: HashSet<String>,
    window_enrichment_checked_at: HashMap<String, Instant>,
    window_icon_cache: HashMap<WindowIconCacheKey, Option<PathBuf>>,
    apps: Vec<AppInfo>,
    app_search_documents: Vec<PreparedSearchDocument>,
    field_rank_model: Option<fuzzy_rank::fields::FieldRankModel>,
    pinned_apps: Vec<PathBuf>,
    pinned_app_positions: HashMap<PathBuf, usize>,
    default_apps_cache: helpers::DefaultAppsCache,
    default_windows_cache: helpers::DefaultWindowsCache,
    search_query: String,
    selected_index: usize,
    side_panel_selected_index: usize,
    active_pane: ActivePane,
    order_windows_by_last_activation: bool,
    rendered_app_grid_columns: usize,
    rendered_side_panel_grid_columns: usize,
    rendered_window_row_centers: Vec<f32>,
    rendered_side_panel_item_centers: Vec<f32>,
    scroll_to_first_window_on_focus: bool,
    kdotool_path: Option<PathBuf>,
    error_message: Option<String>,
    start_time: Instant,
    search_focus_until: Option<Instant>,
    close_on_blur: bool,
    info_only_host: crate::window_info_request::InfoOnlyHost,
    force_theme: Option<String>,
    loading: bool,
    receiver: Option<std::sync::mpsc::Receiver<LoadResult>>,
    background_apps_receiver: Option<Receiver<Vec<AppInfo>>>,
    background_apps_refresh_queued: bool,
    background_window_enrichment_receiver: Option<Receiver<Vec<WindowInfo>>>,
    ui_event_rx: std::sync::mpsc::Receiver<UiEvent>,
    kwin_window_feed_setup_rx: Option<Receiver<Result<(), String>>>,
    repaint_ctx: egui::Context,
    width: f32,
    height: f32,
    ui_scale: f32,
    pending_ui_scale: f32,
    settings_menu_scale_anchor: f32,
    icon_only: bool,
    show_settings_menu: bool,
    show_history_popup: bool,
    history_popup_state: Option<Arc<std::sync::Mutex<HistoryPopupState>>>,
    tracker_status_receiver: Receiver<applicationlauncher::tracker::TrackerStatus>,
    recovery_prompt: bool,
    show_system_settings_modules: bool,
    show_launcher_window: bool,
    win_icon_size: f32,
    win_top_padding: f32,
    win_bottom_padding: f32,
    win_left_padding: f32,
    win_right_padding: f32,
    win_row_height: f32,
    win_text_spacing: f32,
    win_line_height: f32,
    win_show_path: bool,
    win_show_last_activation: bool,
    show_run_in_terminal: bool,
    show_cd_in_terminal: bool,
    auto_send_enter_on_attention: bool,
    win_title_size: f32,
    win_path_size: f32,
    app_icon_size: f32,
    app_icon_tile_size: f32,
    app_top_padding: f32,
    app_bottom_padding: f32,
    app_left_padding: f32,
    app_right_padding: f32,
    app_icon_show_name: bool,
    app_icon_name_size: f32,
    disable_ibeam: bool,
    info_popups: popups::InfoPopups,
    settings_popup_state: Option<Arc<std::sync::Mutex<SettingsWindowState>>>,
    idle_codex_action: Arc<std::sync::Mutex<IdleCodexActionState>>,
    terminal_maintenance: Arc<std::sync::Mutex<TerminalMaintenanceState>>,
    settings_popup_applied_revision: u64,
    pending_settings_save: Option<LauncherSettings>,
    settings_save_deadline: Option<Instant>,
    process_tree_cache: Option<crate::windows::process::ProcessTree>,
    process_tree_cache_updated_at: Option<Instant>,
    process_tree_cache_receiver: Option<Receiver<crate::windows::process::ProcessTree>>,
    deferred_window_feed_events: Vec<WindowFeedEvent>,
    terminal_metadata_apply_queued: bool,
    tmux_monitor: TmuxMonitor,
    tmux_metadata: HashMap<String, TmuxWindowMetadata>,
    popup_event_sender: Sender<PopupEvent>,
    popup_event_receiver: Receiver<PopupEvent>,
    window_sender: SyncSender<Vec<WindowInfo>>,
    window_receiver: Receiver<Vec<WindowInfo>>,
    window_feed_inbox: Arc<std::sync::Mutex<Option<Vec<WindowFeedEvent>>>>,
    last_frame_cpu_micros: Arc<AtomicU32>,
    ime_input_filter: input::ImeInputFilter,
    audio_inbox: Arc<AudioInbox>,
    firefox_audio_inbox: Arc<FirefoxAudioInbox>,
    firefox_audio_processes: Arc<Vec<FirefoxAudioProcess>>,
    last_firefox_audio_update: Instant,
    terminal_action_receiver: Receiver<Result<String, String>>,
    terminal_action_message: Option<(String, bool, Instant)>,
    source_changes_pending: bool,
    symbols_unarchived: bool,
    deployment_warning_timer: ForegroundNoticeTimer,
    auto_enter_update_sender: SyncSender<bool>,
    terminal_records: Vec<TerminalDbusRecord>,
    terminal_records_receiver: Option<Receiver<Result<Vec<TerminalDbusRecord>, String>>>,
    terminal_metadata_refresh_queued: bool,
    terminal_metadata_retry_not_before: Option<Instant>,
    rapid_polling: std::sync::Arc<std::sync::atomic::AtomicBool>,
    last_selected_window_id: Option<String>,
    missing_window_counts: HashMap<String, usize>,
    use_kwin_window_feed: bool,
    window_polling_started: bool,
    cached_sink_inputs: Arc<Vec<PactlSinkInput>>,
    app_audio_sinks: HashMap<PathBuf, Vec<u32>>,
    audio_visualizations: HashMap<u32, AudioVisualization>,
    muted_audio_sinks: HashSet<u32>,
    last_audio_update: Instant,
    window_audio_cache: WindowAudioCache,
    has_active_audio: bool,
    app_scroll_sensitivity: f32,
    win_scroll_sensitivity: f32,
    info_scroll_sensitivity: f32,
    filtered_search_cache: Option<FilteredSearchCache>,
    pending_window_search_refresh_at: Option<Instant>,
    apps_generation: u64,
    windows_generation: u64,
    pinned_apps_generation: u64,
}

impl App {
    pub(crate) fn scaled_style(style: &egui::Style, factor: f32) -> egui::Style {
        let mut style = style.clone();

        for font_id in style.text_styles.values_mut() {
            font_id.size *= factor;
        }

        style.spacing.item_spacing *= factor;
        style.spacing.window_margin = style.spacing.window_margin * factor;
        style.spacing.menu_margin = style.spacing.menu_margin * factor;
        style.spacing.button_padding *= factor;
        style.spacing.indent *= factor;
        style.spacing.interact_size *= factor;
        style.spacing.slider_width *= factor;
        style.spacing.slider_rail_height *= factor;
        style.spacing.combo_width *= factor;
        style.spacing.text_edit_width *= factor;
        style.spacing.icon_width *= factor;
        style.spacing.icon_width_inner *= factor;
        style.spacing.icon_spacing *= factor;
        style.spacing.default_area_size *= factor;
        style.spacing.tooltip_width *= factor;
        style.spacing.menu_width *= factor;
        style.spacing.menu_spacing *= factor;
        style.spacing.combo_height *= factor;
        style.interaction.interact_radius *= factor;
        style.interaction.resize_grab_radius_side *= factor;
        style.interaction.resize_grab_radius_corner *= factor;

        style
    }

    fn apply_ui_scale(&mut self, ctx: &egui::Context, ui_scale: f32) {
        let clamped = ui_scale.clamp(0.5, 2.5);
        if (self.ui_scale - clamped).abs() < f32::EPSILON {
            return;
        }

        self.ui_scale = clamped;
        ctx.set_zoom_factor(clamped);
        self.save_settings();
        ctx.request_repaint();
    }

    fn open_settings_menu(&mut self) {
        self.settings_menu_scale_anchor = self.ui_scale;
        self.pending_ui_scale = self.ui_scale;
        self.settings_popup_state =
            Some(Arc::new(std::sync::Mutex::new(SettingsWindowState::new(
                self.launcher_settings_snapshot(),
                self.idle_codex_action.clone(),
                self.terminal_maintenance.clone(),
            ))));
        self.settings_popup_applied_revision = 0;
        self.show_settings_menu = true;
    }

    fn close_settings_menu(&mut self) {
        if let Ok(mut state) = self.idle_codex_action.lock() {
            state.confirmation = false;
        }
        if let Some(state) = self.settings_popup_state.as_ref()
            && let Ok(mut state) = state.lock()
        {
            state.flush_pending_save_now();
        }
        self.repaint_ctx.send_viewport_cmd_to(
            egui::ViewportId::from_hash_of("launcher_settings_popup"),
            egui::ViewportCommand::Close,
        );
        self.settings_menu_scale_anchor = self.ui_scale;
        self.pending_ui_scale = self.ui_scale;
        self.settings_popup_state = None;
        self.show_settings_menu = false;
    }

    fn open_history_popup(&mut self) {
        let state = Arc::new(std::sync::Mutex::new(HistoryPopupState {
            loading: true,
            ..Default::default()
        }));
        refresh_history_popup(Arc::clone(&state), self.repaint_ctx.clone());
        self.history_popup_state = Some(state);
        self.show_history_popup = true;
    }

    fn close_history_popup(&mut self) {
        self.repaint_ctx.send_viewport_cmd_to(
            egui::ViewportId::from_hash_of("launcher_history_popup"),
            egui::ViewportCommand::Close,
        );
        self.history_popup_state = None;
        self.show_history_popup = false;
    }

    fn show_history_native_viewport(&mut self, ctx: &egui::Context) {
        let Some(shared_state) = self.history_popup_state.clone() else {
            return;
        };
        let event_sender = self.popup_event_sender.clone();
        let builder =
            crate::icon::viewport(egui::ViewportId::from_hash_of("launcher_history_popup"))
                .with_title("Window History and Sessions")
                .with_inner_size([760.0, 620.0])
                .with_min_inner_size([560.0, 420.0])
                .with_resizable(true)
                .with_always_on_top();
        ctx.show_viewport_deferred(
            egui::ViewportId::from_hash_of("launcher_history_popup"),
            builder,
            move |ctx, _class| {
                let refresh_due = shared_state
                    .lock()
                    .map(|state| {
                        !state.loading
                            && !state.action_pending
                            && !state.refresh_in_flight
                            && state.last_refresh_started.is_none_or(|started| {
                                started.elapsed()
                                    >= Duration::from_millis(HISTORY_POPUP_REFRESH_INTERVAL_MS)
                            })
                    })
                    .unwrap_or(false);
                if refresh_due {
                    refresh_history_popup(Arc::clone(&shared_state), ctx.clone());
                }
                ctx.request_repaint_after(Duration::from_millis(HISTORY_POPUP_REFRESH_INTERVAL_MS));

                if ctx.input(|input| {
                    input.viewport().close_requested()
                        || input.key_pressed(egui::Key::Escape)
                        || input.key_pressed(egui::Key::F9)
                }) {
                    let _ = event_sender.send(PopupEvent::CloseHistory);
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }

                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.heading("Window History and Sessions");
                    ui.add_space(8.0);
                    let mut action: Option<
                        Box<
                            dyn FnOnce(
                                    applicationlauncher::tracker::TrackerClient,
                                ) -> Result<String, String>
                                + Send,
                        >,
                    > = None;
                    let mut close = false;
                    if let Ok(mut state) = shared_state.lock() {
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut state.show_sessions, false, "Recently closed");
                            ui.selectable_value(&mut state.show_sessions, true, "Saved sessions");
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("Close").clicked() {
                                        close = true;
                                    }
                                },
                            );
                        });
                        ui.separator();
                        if let Some(message) = &state.message {
                            ui.label(message);
                            ui.separator();
                        }
                        if state.loading || state.action_pending {
                            ui.spinner();
                        }

                        if state.show_sessions {
                            ui.horizontal(|ui| {
                                ui.label("Name");
                                ui.text_edit_singleline(&mut state.snapshot_name);
                                if ui.button("Save current session").clicked() {
                                    let name = if state.snapshot_name.trim().is_empty() {
                                        format!("Session {}", state.snapshots.len() + 1)
                                    } else {
                                        state.snapshot_name.trim().to_string()
                                    };
                                    action = Some(Box::new(move |client| {
                                        client
                                            .create_snapshot(&name)
                                            .map(|_| format!("Saved session '{name}'"))
                                    }));
                                    state.snapshot_name.clear();
                                }
                            });
                            ui.small("Automatic history: 120 five-minute snapshots plus 120 older hourly snapshots.");
                            ui.small("Named sessions are kept until deleted.");
                            ui.add_space(8.0);
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                for snapshot in &state.snapshots {
                                    if snapshot.kind == "recovery" {
                                        continue;
                                    }
                                    ui.push_id(snapshot.id, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(snapshot_label(snapshot));
                                            ui.label(format!(
                                                "{} windows, {}",
                                                snapshot.window_count,
                                                history_age(snapshot.created_at_ms)
                                            ));
                                            if ui
                                                .add_enabled(
                                                    !state.action_pending,
                                                    egui::Button::new("Restore"),
                                                )
                                                .clicked()
                                            {
                                                let id = snapshot.id;
                                                action = Some(Box::new(move |client| {
                                                    let report = client.restore_snapshot(id)?;
                                                    finish_restore_action(&client, report)
                                                }));
                                            }
                                            if ui
                                                .add_enabled(
                                                    !state.action_pending,
                                                    egui::Button::new("Delete"),
                                                )
                                                .clicked()
                                            {
                                                let id = snapshot.id;
                                                action = Some(Box::new(move |client| {
                                                    client
                                                        .delete_snapshot(id)
                                                        .map(|_| "Session deleted".into())
                                                }));
                                            }
                                        });
                                        ui.weak(egui::RichText::new(snapshot_daemon_label(snapshot)).small())
                                            .on_hover_text(snapshot.daemon_build_id.as_deref().unwrap_or(
                                                "The saving daemon's build identity was not recorded for this snapshot.",
                                            ));
                                    });
                                    ui.separator();
                                }
                            });
                        } else {
                            if ui
                                .add_enabled(
                                    !state.action_pending,
                                    egui::Button::new("Clear history"),
                                )
                                .clicked()
                            {
                                action = Some(Box::new(|client| {
                                    client.clear_history().map(|_| "History cleared".into())
                                }));
                            }
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                for entry in state.history.clone() {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            helpers::history_title_label(ui, &entry.window.title);
                                            ui.small(format!(
                                                "{} | {}",
                                                entry.restore.app_key,
                                                history_age(entry.closed_at_ms)
                                            ));
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .add_enabled(
                                                        !state.action_pending,
                                                        egui::Button::new("Reopen"),
                                                    )
                                                    .clicked()
                                                {
                                                    let id = entry.id;
                                                    action = Some(Box::new(move |client| {
                                                        let report = client.reopen_history(id)?;
                                                        finish_restore_action(&client, report)
                                                    }));
                                                }
                                            },
                                        );
                                    });
                                    ui.separator();
                                }
                            });
                        }
                    }
                    if close {
                        let _ = event_sender.send(PopupEvent::CloseHistory);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if let Some(action) = action {
                        run_history_action(Arc::clone(&shared_state), ctx.clone(), action);
                    }
                });
            },
        );
    }

    pub(crate) fn new(
        cc: &eframe::CreationContext<'_>,
        close_on_blur: bool,
        force_theme: Option<String>,
        mode: LauncherMode,
        icon_only: bool,
        source_changes_pending: bool,
        symbols_unarchived: bool,
        ui_event_rx: std::sync::mpsc::Receiver<UiEvent>,
    ) -> Self {
        // Install loaders to enable SVG and PNG image support
        egui_extras::install_image_loaders(&cc.egui_ctx);

        setup_system_fonts(&cc.egui_ctx);

        // Styling the theme for custom dark acrylic style
        let mut visuals = egui::Visuals::dark();
        visuals.window_corner_radius = egui::CornerRadius::same(12);
        visuals.widgets.active.corner_radius = egui::CornerRadius::same(8);
        visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(8);
        visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(8);

        visuals.widgets.inactive.weak_bg_fill =
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 6);
        visuals.widgets.hovered.weak_bg_fill =
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 16);
        visuals.widgets.active.weak_bg_fill =
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 30);
        visuals.override_text_color = Some(egui::Color32::WHITE);

        cc.egui_ctx.set_visuals(visuals);

        let kdotool_path = get_kdotool_path();
        let (width, height) = load_window_size();
        let pinned_apps = load_pinned_apps();
        let pinned_app_positions = helpers::index_pinned_apps(&pinned_apps);
        let settings = load_launcher_settings();
        cc.egui_ctx.set_zoom_factor(settings.ui_scale);

        let (window_tx, window_rx) = std::sync::mpsc::sync_channel(1);
        let window_feed_inbox = Arc::new(std::sync::Mutex::new(None));
        let last_frame_cpu_micros = Arc::new(AtomicU32::new(0));
        let audio_inbox = start_audio_monitor(cc.egui_ctx.clone());
        let tmux_monitor = TmuxMonitor::new(
            cc.egui_ctx.clone(),
            force_theme.as_deref().unwrap_or("breeze-dark").to_string(),
        );
        let firefox_audio_inbox = start_firefox_audio_bridge(cc.egui_ctx.clone());
        let (_terminal_action_tx, terminal_action_rx) = std::sync::mpsc::channel();
        let (auto_enter_update_sender, auto_enter_update_receiver) =
            std::sync::mpsc::sync_channel(1);
        applicationlauncher::spawn_worker!("auto-enter-settings", move |worker| {
            applicationlauncher::observe! { worker.set_state("waiting"); }
            'worker: while let Ok(mut enabled) = auto_enter_update_receiver.recv() {
                applicationlauncher::observe! { worker.set_state("updating"); }
                loop {
                    while let Ok(latest) = auto_enter_update_receiver.try_recv() {
                        enabled = latest;
                    }
                    match applicationlauncher::tracker::TrackerClient::connect()
                        .and_then(|client| client.set_auto_enter(enabled))
                    {
                        Ok(()) => break,
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(250));
                            match auto_enter_update_receiver.try_recv() {
                                Ok(latest) => enabled = latest,
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                    break 'worker;
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                            }
                        }
                    }
                }
                applicationlauncher::observe! { worker.set_state("waiting"); }
            }
        });
        let (popup_event_tx, popup_event_rx) = std::sync::mpsc::channel();
        let (tracker_status_tx, tracker_status_rx) = std::sync::mpsc::channel();
        let (kwin_window_feed_setup_tx, kwin_window_feed_setup_rx) = std::sync::mpsc::channel();
        let rapid_polling = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let kwin_window_feed_repaint_ctx = cc.egui_ctx.clone();
        let kwin_window_feed_inbox = Arc::clone(&window_feed_inbox);
        let kwin_window_feed_frame_cpu = Arc::clone(&last_frame_cpu_micros);
        applicationlauncher::spawn_worker!("kwin-feed-setup", move |worker| {
            applicationlauncher::observe! { worker.set_state("connecting"); }
            let result = setup_kwin_window_feed(
                kwin_window_feed_inbox,
                kwin_window_feed_repaint_ctx,
                kwin_window_feed_frame_cpu,
            );
            let _ = kwin_window_feed_setup_tx.send(result);
        });

        applicationlauncher::spawn_worker!("tracker-status", move |worker| {
            applicationlauncher::observe! { worker.set_state("connecting"); }
            for _ in 0..30 {
                if let Ok(client) = applicationlauncher::tracker::TrackerClient::connect()
                    && let Ok(status) = client.status()
                {
                    let _ = tracker_status_tx.send(status);
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });

        let now = Instant::now();
        let mut app = Self {
            mode,
            windows: Vec::new(),
            window_list: window_list::WindowListAdmissions::default(),
            launcher_window: None,
            window_search_documents: Vec::new(),
            dirty_window_search_documents: HashSet::new(),
            window_enrichment_checked_at: HashMap::new(),
            window_icon_cache: HashMap::new(),
            apps: Vec::new(),
            app_search_documents: Vec::new(),
            field_rank_model: crate::ranking_model::load_field_rank_model(),
            pinned_apps,
            pinned_app_positions,
            default_apps_cache: helpers::DefaultAppsCache::default(),
            default_windows_cache: helpers::DefaultWindowsCache::default(),
            search_query: String::new(),
            selected_index: 0,
            side_panel_selected_index: 0,
            active_pane: if mode == LauncherMode::Windows {
                ActivePane::Windows
            } else {
                ActivePane::Apps
            },
            order_windows_by_last_activation: false,
            rendered_app_grid_columns: 1,
            rendered_side_panel_grid_columns: 1,
            rendered_window_row_centers: Vec::new(),
            rendered_side_panel_item_centers: Vec::new(),
            scroll_to_first_window_on_focus: false,
            kdotool_path: Some(kdotool_path),
            error_message: None,
            start_time: now,
            search_focus_until: Some(now + Duration::from_millis(1200)),
            close_on_blur,
            info_only_host: Default::default(),
            force_theme,
            loading: false,
            receiver: None,
            background_apps_receiver: None,
            background_apps_refresh_queued: false,
            background_window_enrichment_receiver: None,
            ui_event_rx,
            kwin_window_feed_setup_rx: Some(kwin_window_feed_setup_rx),
            repaint_ctx: cc.egui_ctx.clone(),
            width,
            height,
            ui_scale: settings.ui_scale,
            pending_ui_scale: settings.ui_scale,
            settings_menu_scale_anchor: settings.ui_scale,
            icon_only: icon_only || settings.app_icon_mode,
            show_settings_menu: false,
            show_history_popup: false,
            history_popup_state: None,
            tracker_status_receiver: tracker_status_rx,
            recovery_prompt: false,
            show_system_settings_modules: settings.show_system_settings_modules,
            show_launcher_window: settings.show_launcher_window,
            win_icon_size: settings.win_icon_size,
            win_top_padding: settings.win_top_padding,
            win_bottom_padding: settings.win_bottom_padding,
            win_left_padding: settings.win_left_padding,
            win_right_padding: settings.win_right_padding,
            win_row_height: settings.win_row_height,
            win_text_spacing: settings.win_text_spacing,
            win_line_height: settings.win_line_height,
            win_show_path: settings.win_show_path,
            win_show_last_activation: settings.win_show_last_activation,
            show_run_in_terminal: settings.show_run_in_terminal,
            show_cd_in_terminal: settings.show_cd_in_terminal,
            auto_send_enter_on_attention: settings.auto_send_enter_on_attention,
            win_title_size: settings.win_title_size,
            win_path_size: settings.win_path_size,
            app_icon_size: settings.app_icon_size,
            app_icon_tile_size: settings.app_icon_tile_size,
            app_top_padding: settings.app_top_padding,
            app_bottom_padding: settings.app_bottom_padding,
            app_left_padding: settings.app_left_padding,
            app_right_padding: settings.app_right_padding,
            app_icon_show_name: settings.app_icon_show_name,
            app_icon_name_size: settings.app_icon_name_size,
            disable_ibeam: settings.disable_ibeam,
            info_popups: popups::InfoPopups::default(),
            settings_popup_state: None,
            idle_codex_action: Arc::default(),
            terminal_maintenance: Arc::default(),
            settings_popup_applied_revision: 0,
            pending_settings_save: None,
            settings_save_deadline: None,
            process_tree_cache: None,
            process_tree_cache_updated_at: None,
            process_tree_cache_receiver: None,
            deferred_window_feed_events: Vec::new(),
            terminal_metadata_apply_queued: false,
            tmux_monitor,
            tmux_metadata: HashMap::new(),
            popup_event_sender: popup_event_tx,
            popup_event_receiver: popup_event_rx,
            window_sender: window_tx.clone(),
            window_receiver: window_rx,
            window_feed_inbox,
            last_frame_cpu_micros,
            ime_input_filter: input::ImeInputFilter::default(),
            audio_inbox,
            firefox_audio_inbox,
            firefox_audio_processes: Arc::default(),
            last_firefox_audio_update: Instant::now(),
            terminal_action_receiver: terminal_action_rx,
            terminal_action_message: None,
            source_changes_pending,
            symbols_unarchived,
            deployment_warning_timer: ForegroundNoticeTimer::new(now),
            auto_enter_update_sender,
            terminal_records: Vec::new(),
            terminal_records_receiver: None,
            terminal_metadata_refresh_queued: false,
            terminal_metadata_retry_not_before: None,
            rapid_polling: std::sync::Arc::clone(&rapid_polling),
            last_selected_window_id: None,
            missing_window_counts: HashMap::new(),
            use_kwin_window_feed: false,
            window_polling_started: false,
            cached_sink_inputs: Arc::default(),
            app_audio_sinks: HashMap::new(),
            audio_visualizations: HashMap::new(),
            muted_audio_sinks: HashSet::new(),
            last_audio_update: Instant::now(),
            window_audio_cache: WindowAudioCache::default(),
            has_active_audio: false,
            app_scroll_sensitivity: settings.app_scroll_sensitivity,
            win_scroll_sensitivity: settings.win_scroll_sensitivity,
            info_scroll_sensitivity: settings.info_scroll_sensitivity,
            filtered_search_cache: None,
            pending_window_search_refresh_at: None,
            apps_generation: 0,
            windows_generation: 0,
            pinned_apps_generation: 0,
        };

        app.start_process_tree_cache_refresh();

        match app.mode {
            LauncherMode::Apps => app.refresh_apps(),
            LauncherMode::Windows => {
                app.start_background_app_load();
            }
        }
        app.start_terminal_metadata_refresh();
        let _ = app
            .auto_enter_update_sender
            .try_send(settings.auto_send_enter_on_attention);

        app
    }

    pub(crate) fn start_info_only(&mut self) {
        self.info_only_host.enabled = true;
        self.search_focus_until = None;
    }

    fn save_window_size(&self) {
        if self.info_only_host.enabled {
            return;
        }
        if let Ok(home) = std::env::var("HOME") {
            let dir = PathBuf::from(format!("{}/.config/applicationlauncher", home));
            let path = dir.join("window_size.txt");
            let base_width = (self.width * self.ui_scale).clamp(300.0, 1920.0);
            let base_height = (self.height * self.ui_scale).clamp(200.0, 1080.0);
            let content = format!("{}\n{}", base_width, base_height);
            crate::settings::queue_write(path, content);
        }
    }

    fn launcher_settings_snapshot(&self) -> LauncherSettings {
        LauncherSettings {
            show_system_settings_modules: self.show_system_settings_modules,
            show_launcher_window: self.show_launcher_window,
            app_icon_mode: self.icon_only,
            win_icon_size: self.win_icon_size,
            win_top_padding: self.win_top_padding,
            win_bottom_padding: self.win_bottom_padding,
            win_left_padding: self.win_left_padding,
            win_right_padding: self.win_right_padding,
            win_row_height: self.win_row_height,
            win_text_spacing: self.win_text_spacing,
            win_line_height: self.win_line_height,
            win_show_path: self.win_show_path,
            win_show_last_activation: self.win_show_last_activation,
            show_run_in_terminal: self.show_run_in_terminal,
            show_cd_in_terminal: self.show_cd_in_terminal,
            auto_send_enter_on_attention: self.auto_send_enter_on_attention,
            win_title_size: self.win_title_size,
            win_path_size: self.win_path_size,
            app_icon_size: self.app_icon_size,
            app_icon_tile_size: self.app_icon_tile_size,
            app_top_padding: self.app_top_padding,
            app_bottom_padding: self.app_bottom_padding,
            app_left_padding: self.app_left_padding,
            app_right_padding: self.app_right_padding,
            app_icon_show_name: self.app_icon_show_name,
            app_icon_name_size: self.app_icon_name_size,
            disable_ibeam: self.disable_ibeam,
            app_scroll_sensitivity: self.app_scroll_sensitivity,
            win_scroll_sensitivity: self.win_scroll_sensitivity,
            info_scroll_sensitivity: self.info_scroll_sensitivity,
            ui_scale: self.ui_scale,
        }
    }

    fn save_settings(&mut self) {
        self.pending_settings_save = Some(self.launcher_settings_snapshot());
        self.settings_save_deadline = Some(Instant::now() + Duration::from_millis(150));
    }

    fn flush_settings_save(&mut self) {
        if self
            .settings_save_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.settings_save_deadline = None;
            if let Some(settings) = self.pending_settings_save.take() {
                save_launcher_settings(settings);
            }
        }
    }

    fn apply_launcher_settings_snapshot(
        &mut self,
        settings: LauncherSettings,
        ctx: &egui::Context,
    ) {
        let settings = settings.sanitized();
        let auto_enter_changed =
            self.auto_send_enter_on_attention != settings.auto_send_enter_on_attention;
        self.show_system_settings_modules = settings.show_system_settings_modules;
        self.set_show_launcher_window(settings.show_launcher_window);
        self.icon_only = settings.app_icon_mode;
        self.win_icon_size = settings.win_icon_size;
        self.win_top_padding = settings.win_top_padding;
        self.win_bottom_padding = settings.win_bottom_padding;
        self.win_left_padding = settings.win_left_padding;
        self.win_right_padding = settings.win_right_padding;
        self.win_row_height = settings.win_row_height;
        self.win_text_spacing = settings.win_text_spacing;
        self.win_line_height = settings.win_line_height;
        self.win_show_path = settings.win_show_path;
        self.win_show_last_activation = settings.win_show_last_activation;
        self.show_run_in_terminal = settings.show_run_in_terminal;
        self.show_cd_in_terminal = settings.show_cd_in_terminal;
        self.auto_send_enter_on_attention = settings.auto_send_enter_on_attention;
        self.win_title_size = settings.win_title_size;
        self.win_path_size = settings.win_path_size;
        self.app_icon_size = settings.app_icon_size;
        self.app_icon_tile_size = settings.app_icon_tile_size;
        self.app_top_padding = settings.app_top_padding;
        self.app_bottom_padding = settings.app_bottom_padding;
        self.app_left_padding = settings.app_left_padding;
        self.app_right_padding = settings.app_right_padding;
        self.app_icon_show_name = settings.app_icon_show_name;
        self.app_icon_name_size = settings.app_icon_name_size;
        self.disable_ibeam = settings.disable_ibeam;
        self.app_scroll_sensitivity = settings.app_scroll_sensitivity;
        self.win_scroll_sensitivity = settings.win_scroll_sensitivity;
        if self.info_scroll_sensitivity != settings.info_scroll_sensitivity {
            self.info_scroll_sensitivity = settings.info_scroll_sensitivity;
            self.info_popups.request_repaint(ctx);
        }
        if auto_enter_changed {
            let _ = self
                .auto_enter_update_sender
                .try_send(settings.auto_send_enter_on_attention);
        }
        if (self.ui_scale - settings.ui_scale).abs() > 0.001 {
            self.ui_scale = settings.ui_scale;
            ctx.set_zoom_factor(settings.ui_scale);
        }
        ctx.request_repaint();
    }

    fn save_pinned_apps(&mut self) {
        self.pinned_app_positions = helpers::index_pinned_apps(&self.pinned_apps);
        if let Ok(home) = std::env::var("HOME") {
            let dir = PathBuf::from(format!("{}/.config/applicationlauncher", home));
            let path = dir.join("pinned_apps.txt");
            let mut content = String::new();
            for p in &self.pinned_apps {
                content.push_str(&p.to_string_lossy());
                content.push('\n');
            }
            crate::settings::queue_write(path, content);
        }
        self.pinned_apps_generation = self.pinned_apps_generation.wrapping_add(1);
    }

    fn default_apps(&mut self) -> Arc<Vec<(AppInfo, bool)>> {
        self.default_apps_cache.get(
            &self.apps,
            &self.pinned_app_positions,
            self.apps_generation,
            self.pinned_apps_generation,
            self.show_system_settings_modules,
        )
    }

    fn show_terminal_action_message(&mut self, ctx: &egui::Context) {
        while let Ok(result) = self.terminal_action_receiver.try_recv() {
            let (message, success) = match result {
                Ok(message) => (message, true),
                Err(message) => (message, false),
            };
            self.terminal_action_message = Some((message, success, Instant::now()));
        }

        let Some((message, success, created_at)) = self.terminal_action_message.clone() else {
            return;
        };
        let lifetime = Duration::from_secs(TERMINAL_ACTION_MESSAGE_SECS);
        let elapsed = created_at.elapsed();
        if elapsed >= lifetime {
            self.terminal_action_message = None;
            return;
        }

        ctx.request_repaint_after(lifetime.saturating_sub(elapsed));
        egui::Area::new(egui::Id::new("terminal_action_message"))
            .anchor(
                egui::Align2::CENTER_BOTTOM,
                [
                    0.0,
                    if self.deployment_warning_remaining(Instant::now()).is_some() {
                        -54.0
                    } else {
                        -18.0
                    },
                ],
            )
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                let color = if success {
                    egui::Color32::from_rgb(98, 205, 142)
                } else {
                    egui::Color32::from_rgb(244, 112, 112)
                };
                egui::Frame::popup(&ctx.style())
                    .fill(egui::Color32::from_rgba_unmultiplied(24, 24, 24, 245))
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(message).color(color).strong());
                    });
            });
    }

    fn deployment_warning_remaining(&self, now: Instant) -> Option<Duration> {
        (self.source_changes_pending || self.symbols_unarchived)
            .then(|| self.deployment_warning_timer.remaining(now))
            .flatten()
    }

    fn show_deployment_warnings(&self, ctx: &egui::Context) {
        let Some(remaining) = self.deployment_warning_remaining(Instant::now()) else {
            return;
        };
        ctx.request_repaint_after(remaining);

        egui::Area::new(egui::Id::new("source_changes_warning"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -18.0])
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                egui::Frame::popup(&ctx.style())
                    .fill(egui::Color32::from_rgba_unmultiplied(24, 24, 24, 245))
                    .show(ui, |ui| {
                        if self.source_changes_pending {
                            ui.label(
                                egui::RichText::new(
                                    "Source changes have not been built; running the existing release",
                                )
                                .color(egui::Color32::from_rgb(240, 196, 92))
                                .strong(),
                            );
                        }
                        if self.symbols_unarchived {
                            ui.label(
                                egui::RichText::new(
                                    "This release has no archived debug symbols; run scripts/build-debuggable-release",
                                )
                                .color(egui::Color32::from_rgb(240, 196, 92))
                                .strong(),
                            );
                        }
                    });
            });
    }
}

pub(crate) struct BorderOverlay {
    pub(crate) start_time: Instant,
    pub(crate) duration: std::time::Duration,
    pub(crate) local_x: f32,
    pub(crate) local_y: f32,
    pub(crate) tw: f32,
    pub(crate) th: f32,
}

impl eframe::App for BorderOverlay {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.start_time.elapsed() >= self.duration {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        ctx.request_repaint();

        let panel_frame = egui::Frame {
            fill: egui::Color32::TRANSPARENT,
            ..Default::default()
        };

        egui::CentralPanel::default()
            .frame(panel_frame)
            .show(ctx, |ui| {
                let elapsed = self.start_time.elapsed().as_secs_f32();
                let total_secs = self.duration.as_secs_f32();
                let progress = (elapsed / total_secs).clamp(0.0, 1.0);
                let alpha = ((1.0 - progress) * 255.0) as u8;

                let rect = egui::Rect::from_min_size(
                    egui::pos2(self.local_x, self.local_y),
                    egui::vec2(self.tw, self.th),
                );

                ui.painter().rect_stroke(
                    rect,
                    egui::CornerRadius::same(6),
                    egui::Stroke::new(
                        3.0,
                        egui::Color32::from_rgba_unmultiplied(235, 40, 40, alpha),
                    ),
                    egui::StrokeKind::Inside,
                );
            });
    }
}

pub(crate) struct MonitorInfo {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) scale: f32,
}

pub(crate) fn get_monitors() -> Vec<MonitorInfo> {
    let mut monitors = Vec::new();
    let output = match applicationlauncher::process::output_with_timeout(
        {
            let mut command = Command::new("kscreen-doctor");
            command.arg("-j");
            command
        },
        Duration::from_secs(3),
    ) {
        Ok(o) => o,
        Err(_) => return monitors,
    };
    let stdout = String::from_utf8_lossy(&output.stdout);

    let blocks: Vec<&str> = stdout.split("\"name\":").collect();
    if blocks.len() <= 1 {
        return monitors;
    }

    for block in &blocks[1..] {
        let mut x = None;
        let mut y = None;
        let mut width = None;
        let mut height = None;
        let mut scale = Some(1.0);

        if let Some(pos_idx) = block.find("\"pos\":") {
            let pos_str = &block[pos_idx..];
            if let Some(brace_open) = pos_str.find('{') {
                if let Some(brace_close) = pos_str.find('}') {
                    let pos_content = &pos_str[brace_open + 1..brace_close];
                    for line in pos_content.lines() {
                        let line = line.trim();
                        if line.starts_with("\"x\":") {
                            x = line
                                .strip_prefix("\"x\":")
                                .map(|s| s.trim_matches(|c| c == ',' || c == ' ' || c == '\n'))
                                .and_then(|s| s.parse::<f32>().ok());
                        } else if line.starts_with("\"y\":") {
                            y = line
                                .strip_prefix("\"y\":")
                                .map(|s| s.trim_matches(|c| c == ',' || c == ' ' || c == '\n'))
                                .and_then(|s| s.parse::<f32>().ok());
                        }
                    }
                }
            }
        }

        if let Some(size_idx) = block.find("\"size\":") {
            let size_str = &block[size_idx..];
            if let Some(brace_open) = size_str.find('{') {
                if let Some(brace_close) = size_str.find('}') {
                    let size_content = &size_str[brace_open + 1..brace_close];
                    for line in size_content.lines() {
                        let line = line.trim();
                        if line.starts_with("\"width\":") {
                            width = line
                                .strip_prefix("\"width\":")
                                .map(|s| s.trim_matches(|c| c == ',' || c == ' ' || c == '\n'))
                                .and_then(|s| s.parse::<f32>().ok());
                        } else if line.starts_with("\"height\":") {
                            height = line
                                .strip_prefix("\"height\":")
                                .map(|s| s.trim_matches(|c| c == ',' || c == ' ' || c == '\n'))
                                .and_then(|s| s.parse::<f32>().ok());
                        }
                    }
                }
            }
        }

        for line in block.lines() {
            let line = line.trim();
            if line.starts_with("\"scale\":") {
                if let Some(s_val) = line
                    .strip_prefix("\"scale\":")
                    .map(|s| s.trim_matches(|c| c == ',' || c == ' ' || c == '\n'))
                    .and_then(|s| s.parse::<f32>().ok())
                {
                    scale = Some(s_val);
                }
            }
        }

        if let (Some(x), Some(y), Some(width), Some(height), Some(scale)) =
            (x, y, width, height, scale)
        {
            monitors.push(MonitorInfo {
                x,
                y,
                width,
                height,
                scale,
            });
        }
    }
    monitors
}
