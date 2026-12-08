use super::*;

impl Runtime {
    pub(super) fn schedule_layout_reconciliation(
        &self,
        pending: Vec<super::super::restore::PendingRestore>,
        history_id: Option<i64>,
        baseline_ids: HashSet<String>,
        claim: Option<String>,
        operation_id: String,
        tmux_startups: super::super::restore::TmuxStartups,
    ) {
        let runtime = self.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            let deadline = Instant::now() + Duration::from_secs(20);
            let tmux_worker = (!tmux_startups.is_empty()).then(|| {
                let runtime = runtime.clone();
                let operation_id = operation_id.clone();
                std::thread::spawn(move || {
                    #[cfg(feature = "observability")]
                    let tmux_started = Instant::now();
                    for (index, detail) in tmux_startups.finish() {
                        runtime.update_restore_outcome(
                            &operation_id,
                            index,
                            None,
                            super::super::RestoreOutcomeStatus::Adjusted,
                            detail,
                        );
                    }
                    applicationlauncher::diagnostic_log!(
                        "Workspace restore {operation_id}: tmux startup finished in {} ms",
                        tmux_started.elapsed().as_millis()
                    );
                })
            });
            let outputs = if pending.is_empty() {
                Vec::new()
            } else {
                super::super::restore::current_output_geometries()
            };
            let mut progress = HashMap::<usize, LayoutProgress>::new();
            let mut matched_ids = HashMap::<usize, String>::new();
            let mut completed = HashSet::<usize>::new();
            while completed.len() < pending.len() {
                let current = runtime.windows();
                let current_by_id = current
                    .iter()
                    .map(|window| (window.id.as_str(), window))
                    .collect::<HashMap<_, _>>();
                let now = Instant::now();
                let mut layouts = Vec::new();
                let used_ids = matched_ids.values().cloned().collect::<HashSet<_>>();
                let waiting_indices = (0..pending.len())
                    .filter(|index| !matched_ids.contains_key(index))
                    .collect::<Vec<_>>();
                let waiting = waiting_indices
                    .iter()
                    .map(|index| pending[*index].clone())
                    .collect::<Vec<_>>();
                for assignment in super::super::restore::assign_pending_windows(
                    &waiting,
                    &current,
                    &baseline_ids,
                    &used_ids,
                ) {
                    let pending_index = waiting_indices[assignment.pending_index];
                    let item = &pending[pending_index];
                    let target = super::super::restore::layout_target(&item.wanted, &outputs);
                    let already_matches = current_by_id
                        .get(assignment.window_id.as_str())
                        .is_some_and(|actual| {
                            super::super::restore::verify_layout(actual, &item.wanted, &target)
                                .is_ok()
                        });
                    if !already_matches {
                        layouts.push((
                            pending_index,
                            super::super::restore::layout_command_batches(
                                &assignment.window_id,
                                &item.wanted,
                                &target,
                            ),
                        ));
                    }
                    runtime.update_restore_outcome(
                        &operation_id,
                        item.outcome_index,
                        Some(assignment.window_id.clone()),
                        super::super::RestoreOutcomeStatus::Pending,
                        "Matched a KWin window; layout verification is pending".into(),
                    );
                    matched_ids.insert(pending_index, assignment.window_id.clone());
                    progress.insert(
                        pending_index,
                        LayoutProgress {
                            current_window_id: assignment.window_id,
                            target,
                            attempts: u8::from(!already_matches),
                            exact_observations: u8::from(already_matches),
                            verify_after: now
                                + if already_matches {
                                    LAYOUT_VERIFY_CONFIRM_DELAY
                                } else {
                                    LAYOUT_VERIFY_INITIAL_DELAY
                                },
                            ambiguous_match: assignment.ambiguous,
                            last_mismatch: None,
                        },
                    );
                }

                let due = progress
                    .iter()
                    .filter(|(index, state)| {
                        !completed.contains(index) && now >= state.verify_after
                    })
                    .map(|(index, _)| *index)
                    .collect::<Vec<_>>();
                for pending_index in due {
                    let item = &pending[pending_index];
                    let Some(state) = progress.get_mut(&pending_index) else {
                        continue;
                    };
                    let Some(actual) = current_by_id.get(state.current_window_id.as_str()) else {
                        state.last_mismatch = Some("The matched KWin window disappeared".into());
                        if now < deadline {
                            matched_ids.remove(&pending_index);
                            progress.remove(&pending_index);
                        }
                        continue;
                    };
                    match super::super::restore::verify_layout(actual, &item.wanted, &state.target)
                    {
                        Ok(()) if state.exact_observations == 0 => {
                            state.exact_observations = 1;
                            state.verify_after = now + LAYOUT_VERIFY_CONFIRM_DELAY;
                        }
                        Ok(()) => {
                            let mut qualifications = Vec::new();
                            if let Some(note) = &item.partial_note {
                                qualifications.push(note.clone());
                            }
                            if let Some(adjustment) = state.target.adjustment.clone() {
                                qualifications.push(adjustment);
                            }
                            if state.ambiguous_match {
                                qualifications.push(
                                    "multiple windows had equally strong identity metadata".into(),
                                );
                            }
                            qualifications
                                .extend(unsupported_layout_adjustments(&item.wanted, actual));
                            let status = if qualifications.is_empty() {
                                super::super::RestoreOutcomeStatus::Exact
                            } else {
                                super::super::RestoreOutcomeStatus::Adjusted
                            };
                            let mut detail = if state.attempts == 0 {
                                "Verified that the existing geometry and supported window state already matched".into()
                            } else {
                                format!(
                                    "Verified geometry and supported window state after {} layout attempt{}",
                                    state.attempts,
                                    if state.attempts == 1 { "" } else { "s" }
                                )
                            };
                            if !qualifications.is_empty() {
                                detail.push_str(": ");
                                detail.push_str(&qualifications.join("; "));
                            }
                            runtime.update_restore_outcome(
                                &operation_id,
                                item.outcome_index,
                                Some(state.current_window_id.clone()),
                                status,
                                detail,
                            );
                            completed.insert(pending_index);
                        }
                        Err(mismatch) if state.attempts < LAYOUT_APPLY_ATTEMPTS => {
                            state.last_mismatch = Some(mismatch);
                            state.attempts += 1;
                            layouts.push((
                                pending_index,
                                super::super::restore::layout_command_batches(
                                    &state.current_window_id,
                                    &item.wanted,
                                    &state.target,
                                ),
                            ));
                            state.exact_observations = 0;
                        }
                        Err(mismatch) => {
                            state.last_mismatch = Some(mismatch);
                            let detail = format!(
                                "Window appeared, but its application or KWin retained a different layout after {} attempts: {}",
                                state.attempts,
                                state.last_mismatch.as_deref().unwrap_or("unknown mismatch")
                            );
                            runtime.add_restore_failure(
                                &operation_id,
                                format!("{}: {detail}", item.wanted.title),
                            );
                            runtime.update_restore_outcome(
                                &operation_id,
                                item.outcome_index,
                                Some(state.current_window_id.clone()),
                                super::super::RestoreOutcomeStatus::Failed,
                                detail,
                            );
                            completed.insert(pending_index);
                        }
                    }
                }

                if !layouts.is_empty() && now < deadline {
                    #[cfg(feature = "observability")]
                    let batch_started = Instant::now();
                    let mut errors = super::super::restore::apply_layout_batch(&layouts, deadline);
                    let applied = Instant::now();
                    for (index, _) in &layouts {
                        let state = progress.get_mut(index).unwrap();
                        if let Some(error) = errors.remove(index) {
                            state.last_mismatch = Some(error);
                        }
                        state.verify_after = applied
                            + match state.attempts {
                                1 => LAYOUT_VERIFY_INITIAL_DELAY,
                                LAYOUT_APPLY_ATTEMPTS => LAYOUT_VERIFY_FINAL_DELAY,
                                _ => LAYOUT_VERIFY_CONFIRM_DELAY,
                            };
                    }
                    applicationlauncher::diagnostic_log!(
                        "Workspace restore {operation_id}: applied a layout batch of {} windows in {} ms",
                        layouts.len(),
                        batch_started.elapsed().as_millis()
                    );
                }

                if completed.len() == pending.len() {
                    break;
                }
                if now >= deadline {
                    for (pending_index, item) in pending.iter().enumerate() {
                        if completed.contains(&pending_index) {
                            continue;
                        }
                        let detail = progress
                            .get(&pending_index)
                            .and_then(|state| state.last_mismatch.clone())
                            .map(|mismatch| format!("Layout verification timed out: {mismatch}"))
                            .unwrap_or_else(|| {
                                if item.launched {
                                    "No new matching KWin window appeared within 20 seconds".into()
                                } else {
                                    "The matched KWin window was unavailable during reconciliation"
                                        .into()
                                }
                            });
                        runtime.add_restore_failure(
                            &operation_id,
                            format!("{}: {detail}", item.wanted.title),
                        );
                        runtime.update_restore_outcome(
                            &operation_id,
                            item.outcome_index,
                            matched_ids.get(&pending_index).cloned(),
                            super::super::RestoreOutcomeStatus::Failed,
                            detail,
                        );
                    }
                    break;
                }
                std::thread::sleep(layout_reconciliation_poll_interval(started.elapsed()));
            }

            let stacked = matched_ids
                .iter()
                .filter(|(index, _)| completed.contains(index))
                .map(|(index, id)| (pending[*index].wanted.clone(), id.clone()))
                .collect::<Vec<_>>();
            if let Err(err) = super::super::restore::restore_stacking(&stacked) {
                runtime.add_restore_failure(
                    &operation_id,
                    format!("Could not restore window stacking order: {err}"),
                );
            }
            applicationlauncher::diagnostic_log!(
                "Workspace restore {operation_id}: reconciled layout and stacking for {} windows in {} ms",
                stacked.len(),
                started.elapsed().as_millis()
            );

            if let Some(worker) = tmux_worker
                && worker.join().is_err()
            {
                runtime.add_restore_failure(
                    &operation_id,
                    "The tmux startup worker stopped unexpectedly".into(),
                );
            }

            let current_window_ids = runtime
                .0
                .state
                .lock()
                .unwrap()
                .windows
                .keys()
                .cloned()
                .collect::<HashSet<_>>();
            let all_windows_appeared = matched_ids.len() == pending.len()
                && matched_ids
                    .values()
                    .all(|window_id| current_window_ids.contains(window_id));
            if all_windows_appeared {
                if let Some(history_id) = history_id {
                    match runtime
                        .0
                        .database
                        .lock()
                        .unwrap()
                        .remove_history(history_id)
                    {
                        Ok(()) => {
                            let mut state = runtime.0.state.lock().unwrap();
                            state.history_generation = state.history_generation.wrapping_add(1);
                            state.history_restore_retry_after.remove(&history_id);
                        }
                        Err(err) => runtime.add_restore_failure(
                            &operation_id,
                            format!("Restored the window but could not remove history entry {history_id}: {err}"),
                        ),
                    }
                }
            } else if let Some(history_id) = history_id {
                runtime.defer_history_restore(history_id, "window_match_timeout");
            }
            if let Some(claim) = claim.as_deref() {
                runtime.release_restore(claim);
            }
            runtime.finish_restore_report(&operation_id);
        });
    }
}

pub(super) fn layout_reconciliation_poll_interval(elapsed: Duration) -> Duration {
    if elapsed < LAYOUT_RECONCILIATION_FAST_PERIOD {
        LAYOUT_RECONCILIATION_FAST_POLL
    } else {
        LAYOUT_RECONCILIATION_SLOW_POLL
    }
}

pub(super) fn unsupported_layout_adjustments(
    wanted: &TrackedWindow,
    actual: &TrackedWindow,
) -> Vec<String> {
    let mut adjustments = Vec::new();
    if !wanted.activities.is_empty()
        && wanted.activities.iter().collect::<HashSet<_>>()
            != actual.activities.iter().collect::<HashSet<_>>()
    {
        adjustments.push(
            "Plasma activity membership differs from the saved state and cannot be applied by kdotool"
                .into(),
        );
    }
    if wanted.skip_switcher != actual.skip_switcher {
        adjustments.push(
            "skip-switcher state differs from the saved state and cannot be applied by kdotool"
                .into(),
        );
    }
    adjustments
}

pub(super) fn restore_report_succeeded(report: &RestoreReport) -> bool {
    report.failures.is_empty()
        && report.outcomes.iter().all(|outcome| {
            matches!(
                outcome.status,
                super::super::RestoreOutcomeStatus::Exact
                    | super::super::RestoreOutcomeStatus::Adjusted
            )
        })
}
