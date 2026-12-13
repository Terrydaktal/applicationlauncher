use super::shortcut::set_reopen_shortcut_active;
use super::*;

#[derive(Clone)]
pub(super) struct WindowFeed(pub(super) Runtime);

#[interface(name = "com.terrydaktal.ApplicationLauncher.WindowFeed", spawn = false)]
impl WindowFeed {
    #[zbus(name = "BeginSnapshot")]
    pub(super) fn begin_snapshot(&self) {
        let mut state = self.0.0.state.lock().unwrap();
        state.snapshot_buffer = Some(HashMap::new());
        state.live_only_snapshot_buffer = Some(HashMap::new());
        state.snapshot_durable_changed = false;
        state.snapshot_deadline = Some(Instant::now() + SNAPSHOT_TRANSACTION_TIMEOUT);
    }

    #[zbus(name = "ResetWindows")]
    pub(super) fn reset_windows(&self) {
        self.begin_snapshot();
    }

    #[zbus(name = "UpsertWindow")]
    pub(super) fn upsert_window(&self, payload: &str) {
        applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::KwinUpserts); }
        match serde_json::from_str(payload) {
            Ok(window) => self.0.upsert(window, false),
            Err(err) => {
                applicationlauncher::diagnostic_log!("Tracker rejected KWin payload: {err}")
            }
        }
    }

    #[zbus(name = "ReplaceSnapshot")]
    pub(super) fn replace_snapshot(&self, payload: &str) {
        applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::KwinSnapshots); }
        let windows = match serde_json::from_str::<Vec<TrackedWindow>>(payload) {
            Ok(windows) => windows,
            Err(err) => {
                applicationlauncher::diagnostic_log!("Tracker rejected KWin snapshot: {err}");
                return;
            }
        };
        applicationlauncher::observe! { crate::observability::record(
            crate::observability::Event::new("kwin-feed", "replace-snapshot")
                .object(&windows.len().to_string())
                .reason("authoritative-resync"),
        ); }
        applicationlauncher::observe! { crate::observability::record_boundary(
            crate::replay::BoundaryKind::WindowFeed,
            "replace-snapshot",
            &serde_json::json!({
                "window_count": windows.len(),
                "generation": self.0.history_generation(),
            })
            .to_string(),
        ); }
        self.begin_snapshot();
        for window in windows {
            self.0.upsert(window, false);
        }
        self.0.finish_snapshot();
    }

    #[zbus(name = "WindowActivated")]
    pub(super) fn window_activated(&self, payload: &str) {
        applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::KwinActivations); }
        if let Ok(window) = serde_json::from_str(payload) {
            self.0.upsert(window, true);
        }
    }

    #[zbus(name = "RemoveWindow")]
    pub(super) fn remove_window(&self, id: &str) {
        applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::KwinRemovals); }
        self.0.remove(id);
    }

    #[zbus(name = "EndSnapshot")]
    pub(super) fn end_snapshot(&self) {
        self.0.finish_snapshot();
    }
}

#[derive(Clone)]
pub(super) struct TrackerApi(pub(super) Runtime);

pub(super) struct ApplicationUpdateProtection(pub(super) Runtime);

impl Drop for ApplicationUpdateProtection {
    fn drop(&mut self) {
        self.0
            .0
            .state
            .lock()
            .unwrap()
            .restore_claims
            .remove("application-update");
    }
}

pub(super) struct TerminalUpgradeProtection(pub(super) Runtime);

impl Drop for TerminalUpgradeProtection {
    fn drop(&mut self) {
        let mut state = self.0.0.state.lock().unwrap();
        let retired = std::mem::take(&mut state.terminal_upgrade_closed);
        let live_ids = state.windows.keys().cloned().collect::<HashSet<_>>();
        state
            .terminal_upgrade_windows
            .retain(|id| retired.contains(id) && live_ids.contains(id));
        state.restore_claims.remove("terminal-upgrade");
        state.removal_burst = None;
    }
}

#[interface(name = "com.terrydaktal.ApplicationLauncher.Tracker1", spawn = false)]
impl TrackerApi {
    #[zbus(name = "SetLifecycleWindowClosing")]
    async fn set_lifecycle_window_closing(
        &self,
        job: &str,
        id: &str,
        pid: i32,
        closing: bool,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let refused = || zbus::fdo::Error::AccessDenied("Invalid window update worker".into());
        if id.is_empty()
            || id.len() > 128
            || pid <= 1
            || job.is_empty()
            || job.len() > 120
            || !job.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(refused());
        }
        let sender = header.sender().ok_or_else(refused)?;
        // Tracker calls are ordered. A reply behind a full method queue on the
        // serving connection cannot reach this handler until it returns.
        let identity = zbus::connection::Builder::session()?
            .method_timeout(std::time::Duration::from_secs(2))
            .build()
            .await?;
        if identity.server_guid() != connection.server_guid() {
            return Err(refused());
        }
        let bus = zbus::fdo::DBusProxy::new(&identity).await?;
        let caller = bus
            .get_connection_unix_process_id(sender.clone().into())
            .await?;
        let directory = self.0.lifecycle_directory().join(job);
        let saved = crate::lifecycle::read_private(&directory.join("worker.json"))
            .map_err(|_| refused())?;
        if saved["pid"].as_u64() != Some(u64::from(caller))
            || !crate::lifecycle::worker_alive(&directory)
        {
            return Err(refused());
        }
        let mut state = self.0.0.state.lock().unwrap();
        if closing {
            if state.windows.get(id).is_none_or(|window| {
                window.pid == pid
                    && matches!(
                        window.class.to_ascii_lowercase().as_str(),
                        "xfce4-terminal" | "org.xfce.terminal"
                    )
            }) {
                state
                    .lifecycle_window_closures
                    .retain(|_, (_, expiry)| *expiry > Instant::now());
                state.lifecycle_window_closures.insert(
                    id.to_owned(),
                    (pid, Instant::now() + Duration::from_secs(300)),
                );
            }
        } else if state
            .lifecycle_window_closures
            .get(id)
            .is_some_and(|(owner, _)| *owner == pid)
        {
            state.lifecycle_window_closures.remove(id);
        }
        Ok(())
    }

    #[zbus(name = "BeginApplicationUpdatePreview")]
    pub(super) fn begin_application_update_preview(&self, window_id: &str) -> String {
        let result = (|| {
            let windows = self.0.windows();
            if !windows.iter().any(|window| {
                window.id == window_id
                    && matches!(
                        window.class.to_ascii_lowercase().as_str(),
                        "xfce4-terminal" | "org.xfce.terminal"
                    )
            }) {
                return Err("Select an existing xfce4-terminal window".to_owned());
            }
            let (id, preparation) = super::super::application_update::registry()
                .lock()
                .unwrap()
                .begin(window_id)?;
            std::thread::Builder::new()
                .name("application-update-preview".into())
                .spawn(move || preparation.prepare(windows))
                .map_err(|error| error.to_string())?;
            Ok(id)
        })();
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "BeginProcessUpdatePreview")]
    pub(super) fn begin_process_update_preview(
        &self,
        window_id: &str,
        pid: i32,
        start_ticks: u64,
        application: &str,
    ) -> String {
        let result = (|| {
            let process = super::super::ProgramUpdateIdentity {
                pid,
                start_ticks,
                application: application.into(),
            };
            process.validate()?;
            let windows = self.0.windows();
            if !windows.iter().any(|window| {
                window.id == window_id
                    && matches!(
                        window.class.to_ascii_lowercase().as_str(),
                        "xfce4-terminal" | "org.xfce.terminal"
                    )
            }) {
                return Err("Select an existing xfce4-terminal window".to_owned());
            }
            let (id, preparation) = super::super::application_update::registry()
                .lock()
                .unwrap()
                .begin(window_id)?;
            std::thread::Builder::new()
                .name("program-update-preview".into())
                .spawn(move || preparation.prepare_process(windows, process))
                .map_err(|error| error.to_string())?;
            Ok(id)
        })();
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "GetApplicationUpdateReport")]
    pub(super) fn get_application_update_report(&self, id: &str) -> String {
        serde_json::to_string(
            &super::super::application_update::registry()
                .lock()
                .unwrap()
                .report(id),
        )
        .unwrap()
    }

    #[zbus(name = "StartApplicationUpdate")]
    pub(super) fn start_application_update(
        &self,
        id: &str,
        action: &str,
        confirmed: bool,
    ) -> String {
        let result = (|| {
            let work = {
                let registry = super::super::application_update::registry().lock().unwrap();
                let mut state = self.0.0.state.lock().unwrap();
                if state
                    .restore_claims
                    .iter()
                    .any(|claim| claim != "application-update")
                {
                    return Err("Another restore or terminal update is in progress".to_owned());
                }
                let work = registry.start(id, action, confirmed)?;
                if work.is_some() {
                    state.restore_claims.insert("application-update".into());
                }
                work
            };
            if let Some(work) = work {
                let runtime = self.0.clone();
                let protection = ApplicationUpdateProtection(runtime);
                std::thread::Builder::new()
                    .name("application-update".into())
                    .spawn(move || {
                        let _protection = protection;
                        #[cfg(feature = "observability")]
                        let worker = crate::observability::register_worker("application-update");
                        applicationlauncher::observe! { worker.set_state("backing-up-and-restarting-selected-programs"); }
                        work.run();
                    })
                    .map_err(|error| error.to_string())?;
            }
            super::super::application_update::registry()
                .lock()
                .unwrap()
                .report(id)
        })();
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "BeginTerminalUpgradePreview")]
    pub(super) fn begin_terminal_upgrade_preview(&self) -> String {
        let (id, preparation) = self.0.0.terminal_upgrades.lock().unwrap().begin();
        if let Some(preparation) = preparation {
            let runtime = self.0.clone();
            let _ = std::thread::Builder::new()
                .name("terminal-upgrade-preview".into())
                .spawn(move || {
                    #[cfg(feature = "observability")]
                    let worker = crate::observability::register_worker("terminal-upgrade-preview");
                    applicationlauncher::observe! { worker.set_state("inspecting-terminals"); }
                    preparation.prepare(runtime.windows());
                });
        }
        serde_json::to_string(&Ok::<_, String>(id)).unwrap()
    }

    #[zbus(name = "GetTerminalUpgradeReport")]
    pub(super) fn get_terminal_upgrade_report(&self, id: &str) -> String {
        serde_json::to_string(&self.0.0.terminal_upgrades.lock().unwrap().report(id)).unwrap()
    }

    #[zbus(name = "StartTerminalUpgrade")]
    pub(super) fn start_terminal_upgrade(
        &self,
        id: &str,
        selected: Vec<String>,
        confirmed: bool,
    ) -> String {
        let result = (|| {
            let work = {
                let registry = self.0.0.terminal_upgrades.lock().unwrap();
                let mut state = self.0.0.state.lock().unwrap();
                if state
                    .restore_claims
                    .iter()
                    .any(|claim| claim != "terminal-upgrade")
                {
                    return Err(
                        "Another session restore is in progress; wait for it to finish".to_string(),
                    );
                }
                let work = registry.start(id, &selected, confirmed)?;
                if let Some(work) = &work {
                    state.terminal_upgrade_windows.extend(work.window_ids());
                    state.restore_claims.insert("terminal-upgrade".into());
                }
                work
            };
            if let Some(work) = work {
                let runtime = self.0.clone();
                let protection = TerminalUpgradeProtection(runtime.clone());
                std::thread::Builder::new()
                    .name("terminal-upgrade".into())
                    .spawn(move || {
                        let _protection = protection;
                        #[cfg(feature = "observability")]
                        let worker = crate::observability::register_worker("terminal-upgrade");
                        applicationlauncher::observe! { worker.set_state("requesting-terminal-owned-updates"); }
                        work.run();
                    })
                    .map_err(|err| err.to_string())?;
            }
            self.0.0.terminal_upgrades.lock().unwrap().report(id)
        })();
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "GetStatus")]
    pub(super) fn get_status(&self) -> String {
        serde_json::to_string(&self.0.status()).unwrap()
    }

    #[zbus(name = "GetWindows")]
    pub(super) fn get_windows(&self) -> String {
        serde_json::to_string(&self.0.windows()).unwrap()
    }

    #[zbus(name = "GetWindowChanges")]
    pub(super) fn get_window_changes(&self, since: u64, run_id: &str) -> String {
        serde_json::to_string(&self.0.window_changes(since, run_id)).unwrap()
    }

    #[zbus(name = "GetHistory")]
    pub(super) fn get_history(&self, limit: u32) -> String {
        let result = self
            .0
            .0
            .database
            .lock()
            .unwrap()
            .history(limit.clamp(1, 10_000) as usize)
            .map(|mut entries| {
                entries.retain(|entry| !is_border_overlay(&entry.window));
                entries
            });
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "GetSnapshots")]
    pub(super) fn get_snapshots(&self) -> String {
        serde_json::to_string(&self.0.0.database.lock().unwrap().snapshots()).unwrap()
    }

    #[zbus(name = "GetRestoreReport")]
    pub(super) fn get_restore_report(&self, operation_id: &str) -> String {
        serde_json::to_string(&self.0.restore_report(operation_id)).unwrap()
    }

    #[zbus(name = "CreateSnapshot")]
    pub(super) fn create_snapshot(&self, name: &str) -> String {
        let (mut windows, boot_id) = {
            let state = self.0.0.state.lock().unwrap();
            (state_snapshot_entries(&state), state.boot_id.clone())
        };
        let tmux = super::super::restore_capture::snapshot(&mut windows);
        let result = self.0.0.database.lock().unwrap().create_workspace_snapshot(
            Some(name.trim()),
            "named",
            &boot_id,
            &windows,
            &tmux,
            now_ms(),
        );
        if result.is_ok() {
            let mut state = self.0.0.state.lock().unwrap();
            state.history_generation = state.history_generation.wrapping_add(1);
        }
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "DeleteSnapshot")]
    pub(super) fn delete_snapshot(&self, id: i64) -> String {
        let result = self.0.0.database.lock().unwrap().delete_snapshot(id);
        if result.is_ok() {
            let mut state = self.0.0.state.lock().unwrap();
            state.history_generation = state.history_generation.wrapping_add(1);
        }
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "GetSnapshot")]
    pub(super) fn get_snapshot(&self, id: i64) -> String {
        serde_json::to_string(&self.0.0.database.lock().unwrap().snapshot(id)).unwrap()
    }

    #[zbus(name = "RestoreSnapshot")]
    pub(super) fn restore_snapshot(&self, id: i64) -> String {
        let snapshot = self.0.0.database.lock().unwrap().snapshot(id);
        let result = snapshot.and_then(|snapshot| {
            let snapshot = snapshot.ok_or_else(|| format!("Snapshot {id} does not exist"))?;
            let claim = format!("snapshot:{id}");
            self.0.claim_restore(claim.clone())?;
            let prepared =
                super::super::restore::prepare_workspace_restore(&snapshot, &self.0.windows());
            let report = self.0.register_restore_report(prepared.report);
            if report.in_progress {
                self.0.schedule_layout_reconciliation(
                    prepared.pending,
                    None,
                    prepared.baseline_ids,
                    Some(claim),
                    report.operation_id.clone().unwrap(),
                    prepared.tmux_startups,
                );
            } else {
                self.0.release_restore(&claim);
            }
            Ok(report)
        });
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "RestoreRecovery")]
    pub(super) fn restore_recovery(&self) -> String {
        let snapshot = {
            let database = self.0.0.database.lock().unwrap();
            database.snapshots().and_then(|snapshots| {
                let id = snapshots
                    .into_iter()
                    .find(|snapshot| snapshot.kind == "recovery")
                    .map(|snapshot| snapshot.id)
                    .ok_or_else(|| "No recovery snapshot is available".to_string())?;
                database
                    .snapshot(id)?
                    .ok_or_else(|| "Recovery snapshot disappeared".to_string())
            })
        };
        let result = snapshot.and_then(|snapshot| {
            let claim = "recovery".to_string();
            self.0.claim_restore(claim.clone())?;
            let prepared =
                super::super::restore::prepare_workspace_restore(&snapshot, &self.0.windows());
            let report = self.0.register_restore_report(prepared.report);
            if report.in_progress {
                self.0
                    .0
                    .state
                    .lock()
                    .unwrap()
                    .recovery_restore_operations
                    .insert(report.operation_id.clone().unwrap());
                self.0.schedule_layout_reconciliation(
                    prepared.pending,
                    None,
                    prepared.baseline_ids,
                    Some(claim),
                    report.operation_id.clone().unwrap(),
                    prepared.tmux_startups,
                );
            } else {
                self.0.release_restore(&claim);
                if restore_report_succeeded(&report) {
                    self.0.complete_recovery_decision();
                }
            }
            Ok(report)
        });
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "ReopenHistory")]
    pub(super) fn reopen_history(&self, id: i64) -> String {
        let result = reopen_history_entry(&self.0, id);
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "ReopenLatestHistory")]
    pub(super) fn reopen_latest_history(&self) -> String {
        let history = self
            .0
            .0
            .database
            .lock()
            .unwrap()
            .history(REOPEN_HISTORY_SCAN_LIMIT);
        let result = history.and_then(|history| reopen_latest_history_entry(&self.0, &history));
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "SetReopenShortcutActive")]
    pub(super) fn set_reopen_shortcut_active(&self, active: bool) -> bool {
        match set_reopen_shortcut_active(active) {
            Ok(()) => true,
            Err(err) => {
                applicationlauncher::diagnostic_log!(
                    "tracker_shortcut event=set_reopen_active_failed active={active} error={err}"
                );
                false
            }
        }
    }

    #[zbus(name = "DismissRecovery")]
    pub(super) fn dismiss_recovery(&self) {
        self.0.complete_recovery_decision();
        let _ = self
            .0
            .0
            .database
            .lock()
            .unwrap()
            .set_meta("recovery_dismissed", "true");
    }

    #[zbus(name = "ClearHistory")]
    pub(super) fn clear_history(&self) -> String {
        let result = self.0.0.database.lock().unwrap().clear_history();
        if result.is_ok() {
            let mut state = self.0.0.state.lock().unwrap();
            state.history_generation = state.history_generation.wrapping_add(1);
            state.history_restore_retry_after.clear();
        }
        serde_json::to_string(&result).unwrap()
    }

    #[zbus(name = "SetAutoEnter")]
    pub(super) fn set_auto_enter(&self, enabled: bool) -> String {
        let mut state = self.0.0.state.lock().unwrap();
        state.auto_enter_enabled = enabled;
        if enabled {
            let due = Instant::now() + Duration::from_secs(5);
            let attention_ids = state
                .windows
                .values()
                .filter(|window| is_attention_terminal(window))
                .map(|window| (window.id.clone(), attention_signature(window)))
                .collect::<Vec<_>>();
            for (id, signature) in attention_ids {
                state.attention.entry(id).or_insert(AttentionState {
                    due,
                    consecutive_failures: 0,
                    signature,
                });
            }
        } else {
            state.attention.clear();
        }
        drop(state);
        serde_json::to_string(
            &self
                .0
                .0
                .database
                .lock()
                .unwrap()
                .set_meta("auto_enter", if enabled { "true" } else { "false" }),
        )
        .unwrap()
    }
}
