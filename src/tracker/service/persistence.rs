use super::*;

impl Runtime {
    pub(super) fn write_recovery_if_due(&self, force: bool) -> Result<(), String> {
        if self.lifecycle_busy() {
            return Ok(());
        }
        let (mut windows, boot_id, generation) = {
            let mut state = self.0.state.lock().unwrap();
            if state.recovery_pending || state.checkpoint_guarded {
                return Ok(());
            }
            if state.recovery_write_in_flight
                || !state.recovery_dirty
                || (!force && state.recovery_due.is_none_or(|due| Instant::now() < due))
            {
                return Ok(());
            }
            state.recovery_write_in_flight = true;
            (
                state_snapshot_entries(&state),
                state.boot_id.clone(),
                state.durable_generation,
            )
        };
        let tmux = super::super::restore_capture::snapshot(&mut windows);
        let result = self.0.database.lock().unwrap().create_workspace_snapshot(
            None,
            RECOVERY_KIND,
            &boot_id,
            &windows,
            &tmux,
            now_ms(),
        );
        let mut state = self.0.state.lock().unwrap();
        state.recovery_write_in_flight = false;
        match result {
            Ok(_) => {
                applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::PersistenceWrites); }
                if state.durable_generation == generation {
                    state.recovery_dirty = false;
                    state.recovery_due = None;
                }
                Ok(())
            }
            Err(err) => {
                state.recovery_due = Some(Instant::now() + Duration::from_secs(1));
                Err(err)
            }
        }
    }

    pub(super) fn write_periodic_if_due(
        &self,
        now: Instant,
        timestamp_ms: i64,
    ) -> Result<(), String> {
        if self.lifecycle_busy() {
            return Ok(());
        }
        let (mut windows, boot_id) = {
            let mut state = self.0.state.lock().unwrap();
            if state.periodic_write_in_flight || state.periodic_due.is_some_and(|due| now < due) {
                return Ok(());
            }
            // One archive per five minutes; incomplete/empty feeds, active restores and
            // write failures retry at most every 30 seconds without catch-up writes.
            state.periodic_due = Some(now + PERIODIC_SNAPSHOT_RETRY_DELAY);
            if !state.initial_snapshot_received
                || state.snapshot_buffer.is_some()
                || !state.restore_claims.is_empty()
            {
                return Ok(());
            }
            let windows = state_snapshot_entries(&state);
            if windows.is_empty() {
                return Ok(());
            }
            state.periodic_write_in_flight = true;
            (windows, state.boot_id.clone())
        };
        let tmux = super::super::restore_capture::snapshot(&mut windows);
        let result = self
            .0
            .database
            .lock()
            .unwrap()
            .create_periodic_workspace_if_due(&boot_id, &windows, &tmux, timestamp_ms);
        let mut state = self.0.state.lock().unwrap();
        state.periodic_write_in_flight = false;
        match result {
            Ok(Some(id)) => {
                state.periodic_due =
                    Some(now + Duration::from_millis(PERIODIC_SNAPSHOT_INTERVAL_MS as u64));
                state.history_generation = state.history_generation.wrapping_add(1);
                applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::PersistenceWrites); }
                applicationlauncher::observe! { crate::observability::record(
                    crate::observability::Event::new("tracker", "periodic-snapshot-saved")
                        .object(&id.to_string())
                        .reason("retention-120-five-minute-plus-120-hourly"),
                ); }
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub(super) fn persist_current_if_due(&self, force: bool) -> Result<(), String> {
        if self.lifecycle_busy() {
            return Ok(());
        }
        let (generation, full, entries, removed) = {
            let mut state = self.0.state.lock().unwrap();
            if state.current_write_in_flight
                || !state.current_dirty
                || (!force && state.current_due.is_none_or(|due| Instant::now() < due))
            {
                return Ok(());
            }
            state.current_write_in_flight = true;
            let full = state.full_persist_generation.is_some();
            let entries = state
                .windows
                .values()
                .filter(|window| full || state.dirty_window_ids.contains_key(&window.id))
                .map(|window| {
                    (
                        window.clone(),
                        state
                            .restore_specs
                            .get(&window.id)
                            .cloned()
                            .unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>();
            let removed = state
                .dirty_window_ids
                .keys()
                .filter(|id| !state.windows.contains_key(*id))
                .cloned()
                .collect::<Vec<_>>();
            (state.durable_generation, full, entries, removed)
        };
        let result = {
            let mut database = self.0.database.lock().unwrap();
            if full {
                database.replace_current_with_restore(&entries)
            } else {
                database.patch_current_with_restore(&entries, &removed)
            }
        };
        let mut state = self.0.state.lock().unwrap();
        state.current_write_in_flight = false;
        match result {
            Ok(()) => {
                applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::PersistenceWrites); }
                state
                    .dirty_window_ids
                    .retain(|_, revision| *revision > generation);
                if state
                    .full_persist_generation
                    .is_some_and(|revision| revision <= generation)
                {
                    state.full_persist_generation = None;
                }
                if state.durable_generation == generation {
                    state.current_dirty = false;
                    state.current_due = None;
                }
                Ok(())
            }
            Err(err) => {
                state.current_due = Some(Instant::now() + Duration::from_secs(1));
                Err(err)
            }
        }
    }
}
