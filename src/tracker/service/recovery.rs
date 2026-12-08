use super::*;

impl Runtime {
    pub(super) fn begin_mass_disappearance_check(
        state: &mut State,
        baseline_entries: Vec<(TrackedWindow, RestoreSpec)>,
        current_count: usize,
    ) -> Option<MassDisappearanceTrigger> {
        if state.recovery_pending
            || state.checkpoint_guarded
            || state.mass_disappearance.is_some()
            || !is_mass_disappearance(baseline_entries.len(), current_count)
        {
            return None;
        }

        state.recovery_check_sequence = state.recovery_check_sequence.wrapping_add(1);
        let token = state.recovery_check_sequence;
        state.checkpoint_guarded = true;
        state.mass_disappearance = Some(MassDisappearanceCheck {
            token,
            baseline_count: baseline_entries.len(),
            baseline_entries: baseline_entries.clone(),
            attempts: 0,
        });
        Some(MassDisappearanceTrigger {
            token,
            baseline_entries,
        })
    }

    pub(super) fn set_recovery_metadata(
        &self,
        pending: bool,
        checking: bool,
    ) -> Result<(), String> {
        let database = self.0.database.lock().unwrap();
        database.set_meta(
            RECOVERY_PENDING_META,
            if pending { "true" } else { "false" },
        )?;
        database.set_meta(
            RECOVERY_CHECK_PENDING_META,
            if checking { "true" } else { "false" },
        )
    }

    pub(super) fn complete_recovery_decision(&self) {
        {
            let mut state = self.0.state.lock().unwrap();
            state.recovery_pending = false;
            state.checkpoint_guarded = false;
            state.mass_disappearance = None;
            state.removal_burst = None;
            state.recovery_dirty = true;
            state
                .recovery_due
                .get_or_insert_with(|| Instant::now() + Duration::from_secs(30));
        }
        if let Err(err) = self.set_recovery_metadata(false, false) {
            applicationlauncher::diagnostic_log!(
                "Tracker failed to persist recovery decision: {err}"
            );
        }
    }

    pub(super) fn persist_mass_disappearance_candidate(&self, trigger: MassDisappearanceTrigger) {
        let is_current = self
            .0
            .state
            .lock()
            .unwrap()
            .mass_disappearance
            .as_ref()
            .is_some_and(|check| check.token == trigger.token);
        if !is_current {
            return;
        }

        if let Err(err) = self.set_recovery_metadata(false, true) {
            applicationlauncher::diagnostic_log!(
                "Tracker failed to mark recovery check in progress: {err}"
            );
        }
        let boot_id = self.0.state.lock().unwrap().boot_id.clone();
        let result = self
            .0
            .database
            .lock()
            .unwrap()
            .create_snapshot_with_entries(
                None,
                RECOVERY_KIND,
                &boot_id,
                &trigger.baseline_entries,
                now_ms(),
            );
        let candidate_written = match result {
            Ok(_) => {
                applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::PersistenceWrites); }
                applicationlauncher::observe! { crate::observability::record_boundary(
                    crate::replay::BoundaryKind::TrackerMutation,
                    "recovery-candidate-written",
                    &serde_json::json!({
                        "token": trigger.token,
                        "window_count": trigger.baseline_entries.len(),
                    })
                    .to_string(),
                ); }
                true
            }
            Err(err) => {
                applicationlauncher::diagnostic_log!(
                    "Tracker failed to persist recovery candidate: {err}"
                );
                false
            }
        };
        if candidate_written {
            self.schedule_mass_disappearance_confirmation(trigger.token);
        } else {
            let runtime = self.clone();
            applicationlauncher::spawn_worker!("tracker-recovery-retry", move |worker| {
                applicationlauncher::observe! { worker.set_state("waiting"); }
                std::thread::sleep(Duration::from_secs(1));
                applicationlauncher::observe! { worker.set_state("retrying"); }
                runtime.persist_mass_disappearance_candidate(trigger);
            });
        }
    }

    pub(super) fn schedule_mass_disappearance_confirmation(&self, token: u64) {
        let runtime = self.clone();
        applicationlauncher::spawn_worker!("tracker-mass-confirm", move |worker| {
            applicationlauncher::observe! { worker.set_state("waiting"); }
            std::thread::sleep(MASS_DISAPPEARANCE_CONFIRM_DELAY);
            applicationlauncher::observe! { worker.set_state("checking"); }
            runtime.confirm_mass_disappearance(token);
        });
    }

    pub(super) fn kwin_baseline_existing_count(&self, ids: &[String]) -> Result<usize, String> {
        let connection = zbus::blocking::connection::Builder::session()
            .map_err(|err| err.to_string())?
            .method_timeout(KWIN_RECONCILIATION_TIMEOUT)
            .build()
            .map_err(|err| err.to_string())?;
        let proxy =
            zbus::blocking::Proxy::new(&connection, KWIN_SERVICE, KWIN_PATH, KWIN_INTERFACE)
                .map_err(|err| err.to_string())?;
        let mut existing = 0;
        for id in ids {
            let details: HashMap<String, zbus::zvariant::OwnedValue> = proxy
                .call("getWindowInfo", &(id.as_str(),))
                .map_err(|err| format!("KWin rejected recovery verification for {id}: {err}"))?;
            if !details.is_empty() {
                existing += 1;
            }
        }
        Ok(existing)
    }

    pub(super) fn confirm_mass_disappearance(&self, token: u64) {
        let (baseline_count, baseline_ids, current_count, attempts) = {
            let state = self.0.state.lock().unwrap();
            let Some(check) = state
                .mass_disappearance
                .as_ref()
                .filter(|check| check.token == token)
            else {
                return;
            };
            (
                check.baseline_count,
                check
                    .baseline_entries
                    .iter()
                    .map(|(window, _)| window.id.clone())
                    .collect::<Vec<_>>(),
                state.windows.len(),
                check.attempts,
            )
        };

        if !is_mass_disappearance(baseline_count, current_count) {
            let mut state = self.0.state.lock().unwrap();
            if state
                .mass_disappearance
                .as_ref()
                .is_some_and(|check| check.token == token)
            {
                state.mass_disappearance = None;
                state.checkpoint_guarded = false;
                state.recovery_dirty = true;
                state
                    .recovery_due
                    .get_or_insert_with(|| Instant::now() + Duration::from_secs(30));
            }
            drop(state);
            if let Err(err) = self.set_recovery_metadata(false, false) {
                applicationlauncher::diagnostic_log!(
                    "Tracker failed to clear recovery check: {err}"
                );
            }
            return;
        }

        let kwin_result = self.kwin_baseline_existing_count(&baseline_ids);
        let confirm = match kwin_result {
            Ok(existing) => {
                existing <= baseline_count / 2
                    || attempts >= MASS_DISAPPEARANCE_MAX_CONFIRM_ATTEMPTS
            }
            Err(err) => {
                applicationlauncher::diagnostic_log!(
                    "Tracker recovery verification unavailable: {err}"
                );
                attempts >= MASS_DISAPPEARANCE_MAX_CONFIRM_ATTEMPTS
            }
        };
        if !confirm {
            let mut state = self.0.state.lock().unwrap();
            if let Some(check) = state
                .mass_disappearance
                .as_mut()
                .filter(|check| check.token == token)
            {
                check.attempts = check.attempts.saturating_add(1);
            } else {
                return;
            }
            drop(state);
            self.schedule_mass_disappearance_confirmation(token);
            return;
        }

        let mut state = self.0.state.lock().unwrap();
        if state
            .mass_disappearance
            .as_ref()
            .is_some_and(|check| check.token == token)
        {
            state.mass_disappearance = None;
            state.recovery_pending = true;
            state.checkpoint_guarded = true;
        }
        drop(state);
        if let Err(err) = self.set_recovery_metadata(true, false) {
            applicationlauncher::diagnostic_log!(
                "Tracker failed to persist recovery prompt state: {err}"
            );
        }
        applicationlauncher::observe! { crate::observability::record_boundary(
            crate::replay::BoundaryKind::TrackerMutation,
            "recovery-candidate-confirmed",
            &serde_json::json!({
                "token": token,
                "window_count": baseline_count,
            })
            .to_string(),
        ); }
    }
}
