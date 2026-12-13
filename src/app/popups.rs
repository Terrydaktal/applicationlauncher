use super::*;
use crate::models::{InfoMetadataSection, InfoProgram, InfoUpdateTarget};
use std::sync::atomic::AtomicBool;

mod installation_rows;
mod metadata;
mod process_rows;
mod targets;
pub(super) use installation_rows::*;
pub(super) use metadata::*;
pub(super) use process_rows::*;
use targets::*;

#[cfg(test)]
mod applicability_tests;
#[cfg(test)]
mod desktop_entry_tests;
mod desktop_files;
#[cfg(test)]
mod development_tests;
#[cfg(test)]
mod pi_version_tests;
#[cfg(test)]
mod progressive_tests;
mod python;
#[cfg(test)]
mod refresh_tests;
#[cfg(test)]
mod retained_script_tests;
mod system_libraries;
mod tmux;

const MAX_INFO_POPUPS: usize = 32;

#[derive(Default)]
pub(super) struct InfoPopups {
    items: Vec<InfoPopup>,
    next_id: u64,
}

struct InfoPopup {
    id: egui::ViewportId,
    focus_requested: Arc<AtomicBool>,
    target: InfoTarget,
    root_title: Option<String>,
    initial_size: Option<[f32; 2]>,
    initial_size_ready: bool,
}

impl InfoPopup {
    fn update_root_title(&mut self, ctx: &egui::Context, title: &str) {
        if self.root_title.as_deref() != Some(title) {
            self.root_title = Some(title.to_owned());
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.to_owned()));
        }
    }

    fn window_initial_size(
        &mut self,
        ctx: &egui::Context,
        data: &InfoPopupData,
        details_ready: bool,
    ) -> [f32; 2] {
        // Fit at most twice: the placeholder, then the loaded details. Later updates
        // and user-expanded sections must not keep resizing the window.
        if self.initial_size.is_none() || (details_ready && !self.initial_size_ready) {
            self.initial_size = Some(crate::popups::info_popup_initial_size(
                ctx,
                self.id,
                data,
                [1200.0, 800.0],
                [520.0, 360.0],
            ));
            self.initial_size_ready = details_ready;
        }
        self.initial_size.unwrap()
    }
}

enum InfoTarget {
    Window(WindowInfoPopup),
    App(AppInfoPopup),
    Error(String),
}

struct AppInfoPopup {
    app: AppInfo,
    metadata: Option<crate::windows::versions::ApplicationInfo>,
    receiver: Option<std::sync::mpsc::Receiver<crate::windows::versions::ApplicationInfoUpdate>>,
    cancelled: Arc<AtomicBool>,
}

impl AppInfoPopup {
    fn new(app: AppInfo) -> Self {
        Self {
            app,
            metadata: None,
            receiver: None,
            cancelled: Arc::default(),
        }
    }

    fn poll_metadata(&mut self, ctx: &egui::Context, viewport_id: egui::ViewportId) {
        if self.metadata.is_some() && self.receiver.is_none() {
            return;
        }
        let receiver = self.receiver.get_or_insert_with(|| {
            let exec = self.app.exec.clone();
            let desktop_file = self.app.desktop_file_path.clone();
            let cancelled = self.cancelled.clone();
            let ctx = ctx.clone();
            let (tx, rx) = std::sync::mpsc::sync_channel(3);
            // At most three updates; local details never wait for a package registry.
            applicationlauncher::spawn_worker!("app-info", move |worker| {
                use crate::windows::versions::ApplicationInfoUpdate;
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                applicationlauncher::observe! { worker.set_state("resolving-installed-application"); }
                let metadata = crate::windows::versions::inspect_application(&exec, &desktop_file);
                if cancelled.load(Ordering::Acquire)
                    || tx
                        .try_send(ApplicationInfoUpdate::Details(metadata.clone()))
                        .is_err()
                {
                    return;
                }
                ctx.request_repaint_of(egui::ViewportId::ROOT);
                ctx.request_repaint_of(viewport_id);
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                applicationlauncher::observe! { worker.set_state("checking-available-package-version"); }
                if let Some(version) = metadata.query_package_version()
                    && !cancelled.load(Ordering::Acquire)
                {
                    let _ = tx.try_send(ApplicationInfoUpdate::PackageVersion(version));
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                    ctx.request_repaint_of(viewport_id);
                }
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                applicationlauncher::observe! { worker.set_state("checking-available-npm-version"); }
                if let Some(version) = metadata.query_npm_version()
                    && !cancelled.load(Ordering::Acquire)
                {
                    let _ = tx.try_send(ApplicationInfoUpdate::NpmVersion(version));
                }
                // Publish completion before waking the UI, including when no package applies.
                drop(tx);
                ctx.request_repaint_of(egui::ViewportId::ROOT);
                ctx.request_repaint_of(viewport_id);
            });
            rx
        });
        let mut finished = false;
        for _ in 0..4 {
            match receiver.try_recv() {
                Ok(crate::windows::versions::ApplicationInfoUpdate::Details(metadata)) => {
                    self.metadata = Some(metadata);
                }
                Ok(crate::windows::versions::ApplicationInfoUpdate::PackageVersion(version)) => {
                    if let Some(metadata) = self.metadata.as_mut() {
                        metadata.latest_package_version = Some(version);
                    }
                }
                Ok(crate::windows::versions::ApplicationInfoUpdate::NpmVersion(version)) => {
                    if let Some(metadata) = self.metadata.as_mut() {
                        metadata.latest_npm_version = Some(version);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.metadata.get_or_insert_with(Default::default);
                    finished = true;
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
            }
        }
        if finished {
            if let Some(metadata) = self.metadata.as_mut()
                && metadata.package_target.is_some()
                && metadata.latest_package_version.is_none()
            {
                metadata.latest_package_version =
                    Some("Unavailable (package lookup ended without a result)".into());
            }
            if let Some(metadata) = self.metadata.as_mut()
                && metadata.npm_target.is_some()
                && metadata.latest_npm_version.is_none()
            {
                metadata.latest_npm_version =
                    Some("Unavailable (npm lookup ended without a result)".into());
            }
            self.receiver = None;
        }
    }
}

impl Drop for AppInfoPopup {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

struct WindowInfoPopup {
    window: WindowInfo,
    lookup: Option<WindowProcessTreeLookup>,
    versions: Option<ProcessVersionCache>,
    tmux: Option<crate::windows::tmux_info::Lookup>,
    updated_process: Option<UpdatedProcessExpansion>,
    refresh_lookup: Option<WindowProcessTreeLookup>,
    last_program_update: Option<InfoProgram>,
}

struct UpdatedProcessExpansion {
    identity: ProcessIdentity,
    application: InfoProgram,
    expanded: bool,
    cwd: Option<PathBuf>,
    previous: HashSet<ProcessIdentity>,
}

impl WindowInfoPopup {
    fn subtitle(&self) -> &'static str {
        if self.last_program_update == Some(InfoProgram::Agy) {
            "agy updated and reopened the saved conversation. Sign-in was not verified; check the terminal if prompted."
        } else {
            "Expand a process to inspect its own metadata. Window details belong to the window owner."
        }
    }

    fn sync_window(
        &mut self,
        ctx: &egui::Context,
        viewport: egui::ViewportId,
        current: &WindowInfo,
    ) {
        let mut current = current.clone();
        if let Some(lookup) = &self.lookup {
            lookup.apply_captured_pane(&mut current);
        }
        let title_changed =
            self.window.title != current.title || self.window.raw_title != current.raw_title;
        self.window = current;
        if title_changed {
            // Deferred native windows do not repaint when their parent receives a title frame.
            ctx.request_repaint_of(viewport);
        }
    }

    fn visible_process_nodes<'a>(
        &self,
        ctx: &egui::Context,
        viewport: egui::ViewportId,
        nodes: &'a [ProcessInfoNode],
    ) -> Vec<&'a ProcessInfoNode> {
        let show_helpers = crate::popups::show_image_loader_helpers(ctx, viewport);
        nodes
            .iter()
            .filter(|node| {
                show_helpers
                    || !self
                        .lookup
                        .as_ref()
                        .is_some_and(|lookup| lookup.is_image_loader_helper(node.identity))
            })
            .collect()
    }

    fn queue_expanded_metadata<'a>(
        &self,
        ctx: &egui::Context,
        viewport: egui::ViewportId,
        apps: &[AppInfo],
        nodes: impl IntoIterator<Item = &'a ProcessInfoNode>,
    ) {
        let Some(cache) = &self.versions else {
            return;
        };
        // Queue expanded sections before ancestor headers can occupy the worker.
        for node in nodes {
            let owner = self.window.pid == Some(node.identity.pid);
            let id = process_info_section_id((viewport, &self.window.id), node.identity);
            if process_info_section_is_open(ctx, id, owner) {
                cache.request_for_application(node, true, || {
                    process_desktop_candidate(apps, &self.window, node)
                });
            }
        }
    }

    fn poll_updated_process(&mut self, ctx: &egui::Context, viewport: egui::ViewportId) {
        if self.updated_process.is_none() {
            return;
        }
        let target = WindowProcessTreeTarget::for_window(&self.window);
        let lookup = self.refresh_lookup.get_or_insert_with(|| {
            WindowProcessTreeLookup::start(self.window.clone(), ctx.clone(), viewport)
        });
        lookup.poll();
        if lookup.result.is_none() {
            return;
        }
        if !lookup.matches(&target) {
            self.refresh_lookup = None;
            ctx.request_repaint_of(egui::ViewportId::ROOT);
            return;
        }
        self.lookup = self.refresh_lookup.take();
        self.tmux = None;
        self.restore_updated_process_expansion(ctx, viewport);
    }

    fn restore_updated_process_expansion(
        &mut self,
        ctx: &egui::Context,
        viewport: egui::ViewportId,
    ) {
        let Some(snapshot) = self
            .lookup
            .as_ref()
            .and_then(|lookup| lookup.result.as_ref())
        else {
            return;
        };
        let Some(updated) = self.updated_process.take() else {
            return;
        };
        if let Some(cache) = &self.versions {
            cache.invalidate(updated.identity);
        }
        if !updated.expanded
            || snapshot
                .nodes
                .iter()
                .any(|node| node.identity == updated.identity)
        {
            return;
        }
        // This only restores a dropdown preference. Build status is always re-probed.
        let mut replacements = snapshot.nodes.iter().filter(|node| {
            !updated.previous.contains(&node.identity)
                && updated
                    .cwd
                    .as_ref()
                    .is_none_or(|cwd| node.cwd.as_ref() == Some(cwd))
                && if updated.application == InfoProgram::Pi {
                    is_pi_update_process(node)
                } else {
                    node.executable
                        .as_ref()
                        .and_then(|path| path.file_name())
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            let name = name.trim_end_matches(" (deleted)");
                            name == updated.application.name()
                                || (updated.application == InfoProgram::Codex
                                    && name == "codex-code-mode")
                                || (updated.application == InfoProgram::Agy
                                    && is_agy_image_name(name))
                        })
                }
        });
        if let Some(replacement) = replacements.next()
            && replacements.next().is_none()
        {
            let id = process_info_section_id((viewport, &self.window.id), replacement.identity);
            let mut state =
                egui::collapsing_header::CollapsingState::load_with_default_open(ctx, id, false);
            state.set_open(true);
            state.store(ctx);
        }
    }
}

impl InfoTarget {
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Window(left), Self::Window(right)) => left.window.id == right.window.id,
            (Self::App(left), Self::App(right)) => {
                left.app.desktop_file_path == right.app.desktop_file_path
            }
            (Self::Error(left), Self::Error(right)) => left == right,
            _ => false,
        }
    }
}

impl InfoPopups {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn request_repaint(&self, ctx: &egui::Context) {
        for popup in &self.items {
            ctx.request_repaint_of(popup.id);
        }
    }

    pub(super) fn cancel_focus_requests(&self) {
        for popup in &self.items {
            popup.focus_requested.store(false, Ordering::Relaxed);
        }
    }

    fn open(&mut self, target: InfoTarget) -> Result<egui::ViewportId, &'static str> {
        if let Some(index) = self
            .items
            .iter()
            .position(|popup| popup.target.same_target(&target))
        {
            let popup = self.items.remove(index);
            popup.focus_requested.store(true, Ordering::Relaxed);
            let id = popup.id;
            self.items.push(popup);
            return Ok(id);
        }
        if self.items.len() >= MAX_INFO_POPUPS {
            return Err("Close an information window before opening another (limit: 32).");
        }
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or("Information window IDs exhausted.")?;
        let id = egui::ViewportId::from_hash_of(("launcher-info-popup", self.next_id));
        self.items.push(InfoPopup {
            id,
            focus_requested: Arc::new(AtomicBool::new(true)),
            target,
            root_title: None,
            initial_size: None,
            initial_size_ready: false,
        });
        Ok(id)
    }

    fn open_in_root(&mut self, target: InfoTarget) -> Result<egui::ViewportId, &'static str> {
        let id = self.open(target)?;
        if self.items.len() == 1 {
            self.items[0].id = egui::ViewportId::ROOT;
            return Ok(egui::ViewportId::ROOT);
        }
        Ok(id)
    }

    fn detach_root(&mut self) {
        if let Some(popup) = self
            .items
            .iter_mut()
            .find(|popup| popup.id == egui::ViewportId::ROOT)
        {
            popup.id =
                egui::ViewportId::from_hash_of(("launcher-root-info-migration", self.next_id));
            popup.focus_requested.store(false, Ordering::Relaxed);
            if let InfoTarget::Window(window) = &mut popup.target {
                window.lookup = None;
                window.versions = None;
                window.tmux = None;
                window.refresh_lookup = None;
            }
        }
    }

    fn close(&mut self, id: egui::ViewportId) -> bool {
        let before = self.items.len();
        self.items.retain(|popup| popup.id != id);
        self.items.len() != before
    }

    fn refresh_program_info(
        &mut self,
        ctx: &egui::Context,
        info: egui::ViewportId,
        window: &str,
        program: (ProcessIdentity, InfoProgram),
        focus: bool,
    ) -> bool {
        let Some(popup) = self.items.iter_mut().find(|popup| popup.id == info) else {
            return false;
        };
        let InfoTarget::Window(state) = &mut popup.target else {
            return false;
        };
        if state.window.id != window {
            return false;
        }
        let (identity, application) = program;
        state.last_program_update = Some(application);
        let snapshot = state
            .lookup
            .as_ref()
            .and_then(|lookup| lookup.result.as_ref());
        let old = snapshot
            .and_then(|snapshot| snapshot.nodes.iter().find(|node| node.identity == identity));
        let id = process_info_section_id((info, &state.window.id), identity);
        state.updated_process = Some(UpdatedProcessExpansion {
            identity,
            application,
            expanded: process_info_section_is_open(ctx, id, false),
            cwd: old.and_then(|node| node.cwd.clone()),
            previous: if old.is_some() {
                snapshot
                    .into_iter()
                    .flat_map(|snapshot| snapshot.nodes.iter().map(|node| node.identity))
                    .collect()
            } else {
                HashSet::new()
            },
        });
        // Retain the document until its replacement is ready, rather than
        // clamping scroll position against an empty process tree.
        state.refresh_lookup = None;
        if focus {
            popup.focus_requested.store(true, Ordering::Relaxed);
        }
        ctx.request_repaint_of(info);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        true
    }

    pub(super) fn close_last(&mut self) {
        self.items.pop();
    }
}

fn unique_desktop_candidate<'a>(
    mut entries: impl Iterator<Item = &'a AppInfo>,
) -> Option<&'a AppInfo> {
    let entry = entries.next()?;
    entries.next().is_none().then_some(entry)
}

fn window_desktop_candidate<'a>(
    apps: &'a [AppInfo],
    window: &WindowInfo,
) -> Option<(&'a AppInfo, bool)> {
    super::desktop_match::for_window(apps, window).candidate()
}

fn process_desktop_candidate<'a>(
    apps: &'a [AppInfo],
    window: &WindowInfo,
    node: &ProcessInfoNode,
) -> Option<(&'a AppInfo, bool)> {
    let owner_entry = window_desktop_candidate(apps, window);
    if window.pid == Some(node.identity.pid) {
        return owner_entry;
    }
    // Only a candidate crosses from the window owner to a child. The worker
    // must resolve it to that child's independently pinned executable, and the
    // window-declared qualification must never cross the process boundary.
    owner_entry.map(|(entry, _)| (entry, false)).or_else(|| {
        let key = normalize_app_match_key(&node.name);
        unique_desktop_candidate(apps.iter().filter(|entry| {
            command_basename(&entry.exec).is_some_and(|name| normalize_app_match_key(&name) == key)
        }))
        .map(|entry| (entry, false))
    })
}

impl App {
    fn process_desktop_rows(
        launch: Option<&crate::windows::versions::ApplicationLaunch>,
        pending: bool,
    ) -> Vec<InfoPopupRow> {
        let entry = launch.and_then(|launch| launch.desktop_entry.as_ref());
        let mut rows = desktop_entry_rows(
            entry,
            launch.and_then(|launch| launch.desktop_exists),
            pending,
            None,
        );
        desktop_files::append(
            &mut rows,
            entry.map(|entry| entry.desktop_file_path.as_path()),
            launch.and_then(|launch| launch.desktop_files.as_ref()),
        );
        rows
    }

    fn open_info_popup(&mut self, ctx: &egui::Context, target: InfoTarget) {
        let reopening = self
            .info_popups
            .items
            .iter()
            .any(|popup| popup.target.same_target(&target));
        let opened = if self.info_only_host.enabled {
            self.info_popups.open_in_root(target)
        } else {
            self.info_popups.open(target)
        };
        match opened {
            Ok(id) => {
                // Wake an existing minimized viewport; a new viewport also focuses on its first frame.
                if !ctx.embed_viewports() {
                    ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
                    if reopening {
                        crate::popups::foreground::request(id);
                    }
                    ctx.request_repaint_of(id);
                }
                ctx.request_repaint();
            }
            Err(message) => self.error_message = Some(message.to_owned()),
        }
    }

    pub(super) fn open_window_info_popup(&mut self, ctx: &egui::Context, window: WindowInfo) {
        self.open_info_popup(
            ctx,
            InfoTarget::Window(WindowInfoPopup {
                window,
                lookup: None,
                versions: None,
                tmux: None,
                updated_process: None,
                refresh_lookup: None,
                last_program_update: None,
            }),
        );
    }

    pub(super) fn open_app_info_popup(&mut self, ctx: &egui::Context, app: AppInfo) {
        self.open_info_popup(ctx, InfoTarget::App(AppInfoPopup::new(app)));
    }

    pub(super) fn process_popup_events(&mut self) {
        let mut restore_launcher_focus = false;
        while let Ok(event) = self.popup_event_receiver.try_recv() {
            match event {
                PopupEvent::CloseSettings => {
                    self.close_settings_menu();
                    restore_launcher_focus = true;
                }
                PopupEvent::CloseInfo(id) => {
                    super::terminal_maintenance::close_review(&self.repaint_ctx, id);
                    restore_launcher_focus |= self.info_popups.close(id);
                }
                PopupEvent::ProgramUpdated {
                    info,
                    window,
                    process,
                    application,
                    focus,
                } => {
                    self.info_popups.refresh_program_info(
                        &self.repaint_ctx,
                        info,
                        &window,
                        (process, application),
                        focus,
                    );
                }
                PopupEvent::CloseHistory => {
                    self.close_history_popup();
                    restore_launcher_focus = true;
                }
                PopupEvent::UpdateTerminalWindow { window, info } => {
                    let error = super::terminal_maintenance::open_direct(
                        &self.terminal_maintenance,
                        window.clone(),
                        info,
                    )
                    .err();
                    crate::popups::bind_terminal_update_status(
                        &self.repaint_ctx,
                        info,
                        window,
                        self.terminal_maintenance.clone(),
                        error,
                    );
                    self.repaint_ctx.request_repaint_of(info);
                }
                PopupEvent::UpdateTerminalWindows { info } => {
                    super::terminal_maintenance::open_review(
                        &self.terminal_maintenance,
                        &self.repaint_ctx,
                        info,
                    );
                }
            }
        }
        if restore_launcher_focus && self.info_popups.is_empty() && !self.info_only_host.enabled {
            self.start_time = Instant::now();
            self.repaint_ctx
                .send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
        }
    }

    pub(super) fn show_settings_native_viewport(&mut self, ctx: &egui::Context) {
        let Some(shared_state) = self.settings_popup_state.clone() else {
            self.settings_popup_state =
                Some(Arc::new(std::sync::Mutex::new(SettingsWindowState::new(
                    self.launcher_settings_snapshot(),
                    self.idle_codex_action.clone(),
                    self.terminal_maintenance.clone(),
                ))));
            ctx.request_repaint();
            return;
        };

        let state_snapshot = shared_state.lock().ok().map(|mut state| {
            state.flush_pending_save();
            (
                state.settings,
                state.revision,
                (state.scale_anchor / state.settings.ui_scale).clamp(0.2, 5.0),
                state.save_deadline,
            )
        });
        let Some((settings, revision, viewport_scale_factor, save_deadline)) = state_snapshot
        else {
            return;
        };
        if let Some(deadline) = save_deadline {
            ctx.request_repaint_after(
                deadline.saturating_duration_since(std::time::Instant::now()),
            );
        }
        if revision != self.settings_popup_applied_revision {
            self.apply_launcher_settings_snapshot(settings, ctx);
            self.settings_popup_applied_revision = revision;
        }

        let builder =
            crate::icon::viewport(egui::ViewportId::from_hash_of("launcher_settings_popup"))
                .with_title("Launcher Settings")
                .with_inner_size([
                    (SETTINGS_VIEWPORT_SIZE[0] + 20.0) * viewport_scale_factor,
                    (SETTINGS_VIEWPORT_SIZE[1] + 80.0) * viewport_scale_factor,
                ])
                .with_min_inner_size([
                    SETTINGS_VIEWPORT_MIN_SIZE[0] * viewport_scale_factor,
                    SETTINGS_VIEWPORT_MIN_SIZE[1] * viewport_scale_factor,
                ])
                .with_resizable(true)
                .with_always_on_top();
        let event_sender = self.popup_event_sender.clone();
        ctx.show_viewport_deferred(
            egui::ViewportId::from_hash_of("launcher_settings_popup"),
            builder,
            move |ctx, _class| {
                let modal_open = ctx.memory(|memory| memory.top_modal_layer().is_some());
                let close_requested = ctx.input(|input| {
                    input.viewport().close_requested()
                        || (!modal_open && input.key_pressed(egui::Key::Escape))
                        || input.key_pressed(egui::Key::F10)
                });
                if close_requested {
                    let _ = event_sender.send(PopupEvent::CloseSettings);
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }

                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgba_unmultiplied(20, 20, 20, 248))
                            .inner_margin(egui::Margin::same(12)),
                    )
                    .show(ctx, |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let Ok(mut state) = shared_state.lock() else {
                                    return;
                                };
                                let previous_revision = state.revision;
                                let close_requested =
                                    render_deferred_settings_panel(ui, &mut state);
                                if close_requested {
                                    state.flush_pending_save_now();
                                    let _ = event_sender.send(PopupEvent::CloseSettings);
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                                if state.revision != previous_revision {
                                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                                }
                                if let Some(deadline) = state.save_deadline {
                                    ctx.request_repaint_after(
                                        deadline
                                            .saturating_duration_since(std::time::Instant::now()),
                                    );
                                }
                            });
                    });
            },
        );
    }

    fn window_info_popup_data(
        &self,
        ctx: &egui::Context,
        viewport_id: egui::ViewportId,
        popup: &WindowInfoPopup,
    ) -> (InfoPopupData, bool) {
        let window_info = &popup.window;
        let desktop_file_path = window_info
            .desktop_file_name
            .as_ref()
            .filter(|path| Path::new(path).is_absolute())
            .cloned()
            .unwrap_or_else(|| "Unavailable".into());
        let snapshot = popup
            .lookup
            .as_ref()
            .filter(|lookup| {
                popup.updated_process.is_some()
                    || lookup.matches(&WindowProcessTreeTarget::for_window(window_info))
            })
            .and_then(|lookup| lookup.result.as_ref());
        let mut details_ready = snapshot.is_some();
        let mut sections = Vec::new();
        let visible_nodes = popup.visible_process_nodes(
            ctx,
            viewport_id,
            snapshot.map_or(&[], |snapshot| snapshot.nodes.as_ref()),
        );
        popup.queue_expanded_metadata(ctx, viewport_id, &self.apps, visible_nodes.iter().copied());
        for node in visible_nodes {
            let owner = window_info.pid == Some(node.identity.pid);
            let id = process_info_section_id((viewport_id, &window_info.id), node.identity);
            let open = process_info_section_is_open(ctx, id, owner);
            let version = popup.versions.as_ref().and_then(|cache| {
                if open {
                    cache.request_for_application(node, true, || {
                        process_desktop_candidate(&self.apps, window_info, node)
                    })
                } else {
                    cache.request_header_for_application(node, || {
                        process_desktop_candidate(&self.apps, window_info, node)
                    })
                }
            });
            if version
                .as_ref()
                .is_some_and(|version| version.application_build.is_some())
            {
                // Visible Pi headers refresh local receipts, never ELF or package probes.
                ctx.request_repaint_after(crate::windows::versions::PI_RECEIPT_REFRESH);
            }
            if open
                && version.as_ref().is_some_and(|version| {
                    version.runtime_name == Some("Python")
                        && version.python_context.is_some()
                        && version
                            .script_application
                            .as_ref()
                            .is_some_and(|script| script.entry_point.is_some())
                })
            {
                // Wake only visible source inspectors. The worker checks cheap
                // graph observations first; paint never opens project files.
                ctx.request_repaint_after(crate::windows::versions::SCRIPT_METADATA_REFRESH);
            }
            let binary_is_current = version
                .as_deref()
                .and_then(|version| version.process_header_is_current());
            let metadata_pending = version
                .as_ref()
                .is_none_or(|version| version.details_pending);
            let mut metadata_sections = Vec::new();
            let rows = if open {
                details_ready &= !metadata_pending;
                let runtime = process_runtime_name(node, version.as_deref());
                metadata_sections = hosted_metadata_sections(ctx, id, node, version.as_deref());
                let launch = version.as_ref().and_then(|version| {
                    if version.runtime_name.is_some() {
                        version.application_launch.as_ref()
                    } else {
                        version.launch.as_ref()
                    }
                });
                let mut versions = if runtime.is_none() {
                    let mut rows = application_version_rows(
                        "Application",
                        version.as_deref(),
                        metadata_pending,
                    );
                    append_desktop_entry_rows(
                        &mut rows,
                        Self::process_desktop_rows(launch, metadata_pending),
                    );
                    rows
                } else {
                    process_version_rows("Runtime", version.as_deref(), metadata_pending)
                };
                let mut process = process_info_rows(window_info, node, Vec::new());
                tmux::merge_process_rows(
                    &mut process,
                    &mut versions,
                    window_info,
                    node,
                    popup.tmux.as_ref(),
                );
                append_process_version_rows(&mut process, versions);
                if owner {
                    let mut rows = window_info_rows(window_info, Vec::new());
                    rows.extend(process);
                    rows
                } else {
                    process
                }
            } else {
                Vec::new()
            };
            if open {
                metadata_sections.extend(tmux::sections(
                    ctx,
                    id,
                    window_info,
                    node,
                    popup.tmux.as_ref(),
                    snapshot
                        .map(|snapshot| snapshot.nodes.as_ref())
                        .unwrap_or_default(),
                ));
                if owner
                    && matches!(
                        window_info.class.to_ascii_lowercase().as_str(),
                        "xfce4-terminal" | "org.xfce.terminal"
                    )
                {
                    metadata_sections.push(system_libraries::section(
                        ctx,
                        viewport_id,
                        id,
                        node.identity,
                    ));
                }
            }
            sections.push(InfoProcessSection {
                id,
                depth: node.depth,
                header: node.header.clone(),
                binary_is_current,
                script_header: process_script_header(node, version.as_deref()),
                update_target: if popup
                    .updated_process
                    .as_ref()
                    .is_some_and(|updated| updated.identity == node.identity)
                {
                    None
                } else {
                    process_version_update_target(window_info, node, version.as_deref())
                },
                default_open: owner,
                rows,
                metadata_sections,
            });
        }
        if !popup
            .lookup
            .as_ref()
            .is_some_and(WindowProcessTreeLookup::owner_has_exited)
            && !snapshot.is_some_and(|snapshot| {
                snapshot
                    .nodes
                    .iter()
                    .any(|node| window_info.pid == Some(node.identity.pid))
            })
        {
            let identity = ProcessIdentity {
                pid: window_info.pid.unwrap_or(0),
                start_ticks: 0,
            };
            sections.push(InfoProcessSection {
                id: process_info_section_id((viewport_id, &window_info.id), identity),
                depth: 0,
                binary_is_current: None,
                script_header: None,
                update_target: None,
                header: format!(
                    "{} (window owner; process metadata {})",
                    window_application_key(window_info),
                    if snapshot.is_some() {
                        "unavailable"
                    } else {
                        "loading"
                    }
                )
                .into(),
                default_open: true,
                metadata_sections: Vec::new(),
                rows: window_info_rows(window_info, {
                    let mut rows = process_version_rows("Application", None, snapshot.is_none());
                    append_desktop_entry_rows(
                        &mut rows,
                        Self::process_desktop_rows(None, snapshot.is_none()),
                    );
                    if let Some(row) = rows.iter_mut().find(|row| row.label == "Desktop file")
                        && Path::new(&desktop_file_path).is_absolute()
                    {
                        row.value = desktop_file_value(
                            Some(Path::new(&desktop_file_path)),
                            None,
                            snapshot.is_none(),
                        );
                    }
                    rows
                }),
            });
        }

        (
            InfoPopupData {
                title: format!("Window Info: {}", window_info.title),
                heading: window_info.title.clone(),
                subtitle: popup.subtitle().into(),
                scroll_sensitivity: self.info_scroll_sensitivity,
                rows: Vec::new(),
                process_tree: Some(InfoProcessTree {
                    sections,
                    image_loader_helper_count: snapshot.map_or(0, |snapshot| {
                        snapshot
                            .nodes
                            .iter()
                            .filter(|node| {
                                popup.lookup.as_ref().is_some_and(|lookup| {
                                    lookup.is_image_loader_helper(node.identity)
                                })
                            })
                            .count()
                    }),
                    notice: if let Some(updated) = &popup.updated_process {
                        format!(
                            "Update succeeded; refreshing {} information...",
                            updated.application.label()
                        )
                        .into()
                    } else {
                        snapshot
                            .map(|snapshot| snapshot.notice.clone())
                            .unwrap_or_else(|| "Loading process tree...".into())
                    },
                }),
            },
            details_ready,
        )
    }

    fn app_info_popup_data(&self, state: &AppInfoPopup) -> InfoPopupData {
        let app_info = &state.app;

        InfoPopupData {
            title: format!("Info: {}", app_info.name),
            heading: app_info.name.clone(),
            subtitle: "Installed application, launch chain and desktop-entry metadata".to_string(),
            scroll_sensitivity: self.info_scroll_sensitivity,
            rows: application_info_rows(state),
            process_tree: None,
        }
    }

    pub(super) fn show_settings_popup(&mut self, ctx: &egui::Context) {
        if !ctx.embed_viewports() {
            self.show_settings_native_viewport(ctx);
            return;
        }
        let viewport_scale_factor =
            (self.settings_menu_scale_anchor / self.ui_scale).clamp(0.2, 5.0);
        let mut is_open = true;
        let mut should_close = false;
        egui::Window::new("Launcher Settings")
            .id(egui::Id::new("launcher_settings_popup"))
            .default_size([
                (SETTINGS_VIEWPORT_SIZE[0] + 20.0) * viewport_scale_factor,
                (SETTINGS_VIEWPORT_SIZE[1] + 80.0) * viewport_scale_factor,
            ])
            .min_size([
                SETTINGS_VIEWPORT_MIN_SIZE[0] * viewport_scale_factor,
                SETTINGS_VIEWPORT_MIN_SIZE[1] * viewport_scale_factor,
            ])
            .resizable(true)
            .collapsible(false)
            .order(egui::Order::Foreground)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(egui::Color32::from_rgba_unmultiplied(20, 20, 20, 240))
                    .stroke(egui::Stroke::new(
                        1.0,
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 20),
                    ))
                    .corner_radius(egui::CornerRadius::same(12)),
            )
            .open(&mut is_open)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.render_settings_panel(ui) {
                            should_close = true;
                        }
                    });
            });

        if should_close || !is_open {
            self.close_settings_menu();
        }
    }

    pub(super) fn open_info_error_popup(&mut self, ctx: &egui::Context, error: String) {
        self.open_info_popup(ctx, InfoTarget::Error(error));
    }

    pub(super) fn reveal_launcher_from_info(&mut self, ctx: &egui::Context) {
        if !self.info_only_host.enabled {
            return;
        }
        self.info_popups.detach_root();
        self.info_only_host.enabled = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(LAUNCHER_WINDOW_TITLE.into()));
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::Vec2::ZERO));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(
            self.window_size.logical / ctx.zoom_factor(),
        ));
    }

    pub(super) fn show_info_only(&mut self, ctx: &egui::Context) -> bool {
        if !self.info_only_host.enabled {
            return false;
        }

        // Winit cannot hide native Wayland windows. Render the information panel
        // in the root itself instead of creating a second, invisible parent.
        if !self
            .info_popups
            .items
            .iter()
            .any(|popup| popup.id == egui::ViewportId::ROOT)
        {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.heading("Show Info");
                ui.label("Loading window information...");
                ui.spinner();
            });
        }
        // The info panel owns its update modals, including this root viewport.
        self.show_info_popups(ctx);
        self.show_terminal_maintenance(ctx);
        let has_popups = !self.info_popups.is_empty()
            || self.terminal_maintenance_is_open()
            || crate::popups::window_update_dialog_is_open(ctx);
        if self.info_only_host.can_exit(has_popups) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::Escape))
            && !crate::popups::window_update_dialog_is_open(ctx)
            && !self.terminal_maintenance_is_open()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        true
    }

    pub(super) fn show_info_popups(&mut self, ctx: &egui::Context) {
        let mut popups = std::mem::take(&mut self.info_popups.items);
        popups.retain_mut(|popup| {
            let previous_size = popup.initial_size;
            let (data, size, min_size) = match &mut popup.target {
                InfoTarget::Window(state) => {
                    if let Some(current) = self
                        .windows
                        .iter()
                        .find(|window| window.id == state.window.id)
                    {
                        state.sync_window(ctx, popup.id, current);
                    }
                    if let Some(lookup) = state.lookup.as_mut() {
                        lookup.poll();
                        lookup.apply_captured_pane(&mut state.window);
                    }
                    state
                        .versions
                        .get_or_insert_with(|| ProcessVersionCache::new(ctx.clone(), popup.id));
                    state.poll_updated_process(ctx, popup.id);
                    let target = WindowProcessTreeTarget::for_window(&state.window);
                    if state.updated_process.is_none()
                        && state.lookup.as_ref().is_none_or(|lookup| {
                            !lookup.matches(&target) && lookup.result.is_some()
                        })
                    {
                        if state.lookup.is_some()
                            && let Some(cache) = &state.versions
                        {
                            cache.reset();
                        }
                        state.lookup = Some(WindowProcessTreeLookup::start(
                            state.window.clone(),
                            ctx.clone(),
                            popup.id,
                        ));
                    }
                    if state.updated_process.is_none()
                        && let Some(lookup) = state.lookup.as_mut()
                    {
                        lookup.poll_presence(ctx, popup.id);
                    }
                    state.poll_tmux(ctx, popup.id);
                    let (data, details_ready) = self.window_info_popup_data(ctx, popup.id, state);
                    let size = popup.window_initial_size(ctx, &data, details_ready);
                    let min_size = [520.0_f32.min(size[0]), 360.0_f32.min(size[1])];
                    (data, size, min_size)
                }
                InfoTarget::App(state) => {
                    state.poll_metadata(ctx, popup.id);
                    let details_ready = state.metadata.is_some();
                    let data = self.app_info_popup_data(state);
                    let size = popup.window_initial_size(ctx, &data, details_ready);
                    let min_size = [520.0_f32.min(size[0]), 360.0_f32.min(size[1])];
                    (data, size, min_size)
                }
                InfoTarget::Error(message) => (
                    InfoPopupData {
                        title: "Show Info".into(),
                        heading: "Could not open window information".into(),
                        subtitle: message.clone(),
                        scroll_sensitivity: self.info_scroll_sensitivity,
                        rows: Vec::new(),
                        process_tree: None,
                    },
                    [560.0, 200.0],
                    [320.0, 160.0],
                ),
            };
            if popup.id == egui::ViewportId::ROOT && self.info_only_host.enabled {
                popup.update_root_title(ctx, &data.title);
                if previous_size.is_none() || previous_size != popup.initial_size {
                    popup.initial_size = Some(size);
                    ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(min_size.into()));
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.into()));
                }
                if popup.focus_requested.swap(false, Ordering::Relaxed) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgba_unmultiplied(20, 20, 20, 248))
                            .inner_margin(egui::Margin::same(crate::popups::INFO_POPUP_MARGIN)),
                    )
                    .show(ctx, |ui| {
                        crate::popups::render_info_popup_contents(
                            ui,
                            &data,
                            popup.id,
                            &self.popup_event_sender,
                        );
                    });
                return true;
            }
            if !ctx.embed_viewports() {
                show_deferred_info_popup(
                    ctx,
                    popup.id,
                    data,
                    size,
                    min_size,
                    popup.focus_requested.clone(),
                    self.popup_event_sender.clone(),
                );
                return true;
            }

            let mut is_open = true;
            let response = egui::Window::new(&data.title)
                .id(egui::Id::new(popup.id))
                .default_size(size)
                .min_size(min_size)
                .resizable(true)
                .collapsible(false)
                .vscroll(false)
                .order(egui::Order::Foreground)
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(egui::Color32::from_rgba_unmultiplied(20, 20, 20, 240))
                        .stroke(egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 20),
                        ))
                        .corner_radius(egui::CornerRadius::same(12)),
                )
                .open(&mut is_open)
                .show(ctx, |ui| {
                    crate::popups::render_info_popup_contents(
                        ui,
                        &data,
                        popup.id,
                        &self.popup_event_sender,
                    );
                });
            if popup.focus_requested.swap(false, Ordering::Relaxed)
                && let Some(response) = response
            {
                ctx.move_to_top(response.response.layer_id);
            }
            is_open
        });
        self.info_popups.items = popups;
    }
}

#[cfg(test)]
mod tests;
