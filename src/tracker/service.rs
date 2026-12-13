use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use zbus::interface;

mod api;
mod attention;
mod recovery;
mod shortcut;
#[cfg(test)]
use api::TerminalUpgradeProtection;
use api::{TrackerApi, WindowFeed};
#[cfg(test)]
use shortcut::{reopen_shortcut_action_id, set_reopen_shortcut_active};
mod persistence;
mod reconciliation;
use attention::{attention_signature, is_attention_terminal};
#[cfg(test)]
use attention::{normalized_terminal_title, terminal_dbus_service_names};
use reconciliation::restore_report_succeeded;
#[cfg(test)]
use reconciliation::{layout_reconciliation_poll_interval, unsupported_layout_adjustments};

use super::database::{PERIODIC_SNAPSHOT_INTERVAL_MS, TrackerDatabase, periodic_snapshot_delay};
use super::{
    FEED_PATH, HistoryEntry, RestoreReport, RestoreSpec, SERVICE_NAME, TRACKER_PATH, TrackedWindow,
    TrackerStatus, is_compact_chromium_helper_surface, now_ms,
};

const KWIN_RECONCILIATION_INTERVAL: Duration = Duration::from_secs(15);
const KWIN_RECONCILIATION_TIMEOUT: Duration = Duration::from_secs(2);
const LAYOUT_RECONCILIATION_FAST_POLL: Duration = Duration::from_millis(40);
const LAYOUT_RECONCILIATION_SLOW_POLL: Duration = Duration::from_millis(250);
const LAYOUT_RECONCILIATION_FAST_PERIOD: Duration = Duration::from_secs(2);
const LAYOUT_VERIFY_INITIAL_DELAY: Duration = Duration::from_millis(180);
const LAYOUT_VERIFY_CONFIRM_DELAY: Duration = Duration::from_millis(350);
const LAYOUT_VERIFY_FINAL_DELAY: Duration = Duration::from_millis(650);
const LAYOUT_APPLY_ATTEMPTS: u8 = 3;
const MAX_RESTORE_REPORTS: usize = 32;
const KWIN_SERVICE: &str = "org.kde.KWin";
const KWIN_PATH: &str = "/KWin";
const KWIN_INTERFACE: &str = "org.kde.KWin";
const KGLOBALACCEL_SERVICE: &str = "org.kde.kglobalaccel";
const KGLOBALACCEL_PATH: &str = "/kglobalaccel";
const KGLOBALACCEL_INTERFACE: &str = "org.kde.KGlobalAccel";
const KGLOBALACCEL_SET_PRESENT: u32 = 2;
const ATTENTION_RECHECK_DELAY: Duration = Duration::from_secs(5);
const ATTENTION_RETRY_BASE_MS: u64 = 750;
const ATTENTION_RETRY_MAX_EXPONENT: u8 = 6;
const SNAPSHOT_TRANSACTION_TIMEOUT: Duration = Duration::from_secs(5);
const REOPEN_HISTORY_SCAN_LIMIT: usize = 10_000;
const REOPEN_LAUNCH_ATTEMPT_LIMIT: usize = 4;
const HISTORY_RESTORE_RETRY_DELAY: Duration = Duration::from_secs(30);
const RECOVERY_KIND: &str = "recovery";
const RECOVERY_PENDING_META: &str = "recovery_pending";
const RECOVERY_CHECK_PENDING_META: &str = "recovery_check_pending";
const MASS_DISAPPEARANCE_MIN_WINDOWS: usize = 3;
const MASS_DISAPPEARANCE_CONFIRM_DELAY: Duration = Duration::from_secs(2);
const MASS_DISAPPEARANCE_MAX_CONFIRM_ATTEMPTS: u8 = 5;
const MASS_REMOVAL_WINDOW: Duration = Duration::from_secs(3);
const PERIODIC_SNAPSHOT_RETRY_DELAY: Duration = Duration::from_secs(30);
const RESTORE_SPEC_CACHE_MAX_AGE: Duration = Duration::from_millis(500);

#[derive(Default)]
struct State {
    windows: HashMap<String, TrackedWindow>,
    // Listing-only surfaces must never enter persistence or recovery accounting.
    live_only_windows: HashMap<String, TrackedWindow>,
    snapshot_buffer: Option<HashMap<String, TrackedWindow>>,
    live_only_snapshot_buffer: Option<HashMap<String, TrackedWindow>>,
    snapshot_deadline: Option<Instant>,
    snapshot_durable_changed: bool,
    generation: u64,
    window_changes: HashMap<String, u64>,
    changes_floor: u64,
    durable_generation: u64,
    dirty_window_ids: HashMap<String, u64>,
    full_persist_generation: Option<u64>,
    history_generation: u64,
    activation_sequence: i64,
    recovery_pending: bool,
    checkpoint_guarded: bool,
    mass_disappearance: Option<MassDisappearanceCheck>,
    removal_burst: Option<RemovalBurst>,
    recovery_check_sequence: u64,
    run_id: String,
    boot_id: String,
    recovery_dirty: bool,
    recovery_due: Option<Instant>,
    current_dirty: bool,
    current_due: Option<Instant>,
    recovery_write_in_flight: bool,
    current_write_in_flight: bool,
    initial_snapshot_received: bool,
    periodic_due: Option<Instant>,
    periodic_write_in_flight: bool,
    auto_enter_enabled: bool,
    attention: HashMap<String, AttentionState>,
    restore_specs: HashMap<String, RestoreSpec>,
    restore_spec_checked_at: HashMap<String, Instant>,
    restore_claims: HashSet<String>,
    restore_lifecycle_lock: Option<crate::lifecycle::OperationLock>,
    history_restore_retry_after: HashMap<i64, Instant>,
    restore_sequence: u64,
    restore_reports: HashMap<String, RestoreReport>,
    restore_report_order: VecDeque<String>,
    recovery_restore_operations: HashSet<String>,
    terminal_upgrade_windows: HashSet<String>,
    terminal_upgrade_closed: HashSet<String>,
    lifecycle_window_closures: HashMap<String, (i32, Instant)>,
}

impl State {
    fn is_update_closure(&self, id: &str) -> bool {
        self.terminal_upgrade_windows.contains(id)
            || self
                .lifecycle_window_closures
                .get(id)
                .is_some_and(|(pid, expiry)| {
                    *expiry > Instant::now()
                        && self
                            .windows
                            .get(id)
                            .is_some_and(|window| window.pid == *pid)
                })
    }
}

fn window_changes_since(state: &State, since: u64, run_id: &str) -> super::WindowChanges {
    let reset = run_id != state.run_id || since < state.changes_floor || since > state.generation;
    let mut changes = super::WindowChanges {
        run_id: state.run_id.clone(),
        generation: state.generation,
        reset,
        ..Default::default()
    };
    if reset {
        changes.windows.extend(state.windows.values().cloned());
        changes
            .windows
            .extend(state.live_only_windows.values().cloned());
    } else {
        for (id, revision) in &state.window_changes {
            if *revision <= since {
                continue;
            }
            match state
                .windows
                .get(id)
                .or_else(|| state.live_only_windows.get(id))
            {
                Some(window) => changes.windows.push(window.clone()),
                None => changes.removed.push(id.clone()),
            }
        }
    }
    changes.windows.sort_by(|a, b| {
        a.activation_sequence
            .cmp(&b.activation_sequence)
            .then_with(|| a.id.cmp(&b.id))
    });
    changes.removed.sort();
    changes
}

fn reusable_restore_spec(
    state: &State,
    incoming: &TrackedWindow,
    now: Instant,
) -> Option<RestoreSpec> {
    let checked_at = state.restore_spec_checked_at.get(&incoming.id)?;
    if now.saturating_duration_since(*checked_at) >= RESTORE_SPEC_CACHE_MAX_AGE {
        return None;
    }
    state
        .snapshot_buffer
        .as_ref()
        .and_then(|windows| windows.get(&incoming.id))
        .or_else(|| state.windows.get(&incoming.id))
        .filter(|previous| {
            previous.pid == incoming.pid
                && previous.class == incoming.class
                && previous.desktop_file_name == incoming.desktop_file_name
                && previous.title != incoming.title
                && previous
                    .title
                    .chars()
                    .any(|ch| matches!(ch as u32, 0x2800..=0x28ff))
                    == incoming
                        .title
                        .chars()
                        .any(|ch| matches!(ch as u32, 0x2800..=0x28ff))
                && super::database::stable_title(&previous.title)
                    == super::database::stable_title(&incoming.title)
        })
        .and_then(|_| state.restore_specs.get(&incoming.id))
        .cloned()
}

struct AttentionState {
    due: Instant,
    consecutive_failures: u8,
    signature: String,
}

struct MassDisappearanceCheck {
    token: u64,
    baseline_entries: Vec<(TrackedWindow, RestoreSpec)>,
    baseline_count: usize,
    attempts: u8,
}

struct RemovalBurst {
    started: Instant,
    baseline_entries: Vec<(TrackedWindow, RestoreSpec)>,
}

#[derive(Clone)]
struct MassDisappearanceTrigger {
    token: u64,
    baseline_entries: Vec<(TrackedWindow, RestoreSpec)>,
}

struct LayoutProgress {
    current_window_id: String,
    target: super::restore::LayoutTarget,
    attempts: u8,
    exact_observations: u8,
    verify_after: Instant,
    ambiguous_match: bool,
    last_mismatch: Option<String>,
}

fn attention_retry_delay(consecutive_failures: u8) -> Duration {
    let exponent = u32::from(
        consecutive_failures
            .saturating_sub(1)
            .min(ATTENTION_RETRY_MAX_EXPONENT),
    );
    Duration::from_millis(ATTENTION_RETRY_BASE_MS.saturating_mul(1_u64 << exponent))
}

fn record_attention_attempt(attention: &mut AttentionState, now: Instant, succeeded: bool) {
    if succeeded {
        attention.consecutive_failures = 0;
        attention.due = now + ATTENTION_RECHECK_DELAY;
    } else {
        attention.consecutive_failures = attention.consecutive_failures.saturating_add(1);
        attention.due = now + attention_retry_delay(attention.consecutive_failures);
    }
}

fn is_mass_disappearance(previous_count: usize, current_count: usize) -> bool {
    previous_count >= MASS_DISAPPEARANCE_MIN_WINDOWS
        && previous_count.saturating_sub(current_count) >= MASS_DISAPPEARANCE_MIN_WINDOWS
        && current_count <= previous_count / 2
}

fn should_offer_recovery(
    previous_boot: &str,
    current_boot: &str,
    previous_clean: bool,
    persisted_pending: bool,
    persisted_check: bool,
    snapshot_exists: bool,
) -> bool {
    snapshot_exists
        && ((!previous_boot.is_empty() && previous_boot != current_boot)
            || (!previous_boot.is_empty() && previous_boot == current_boot && !previous_clean)
            || persisted_pending
            || persisted_check)
}

fn state_snapshot_entries(state: &State) -> Vec<(TrackedWindow, RestoreSpec)> {
    state
        .windows
        .values()
        .filter(|window| is_history_worthy(window))
        .cloned()
        .map(|window| {
            let restore = state
                .restore_specs
                .get(&window.id)
                .cloned()
                .unwrap_or_else(|| super::infer_restore_spec(&window));
            (window, restore)
        })
        .collect()
}

fn reconcile_attention_states(
    windows: &HashMap<String, TrackedWindow>,
    attention: &mut HashMap<String, AttentionState>,
    now: Instant,
) {
    attention.retain(|id, _| windows.get(id).is_some_and(is_attention_terminal));
    for (id, window) in windows {
        if is_attention_terminal(window) {
            let signature = attention_signature(window);
            match attention.entry(id.clone()) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(AttentionState {
                        due: now + ATTENTION_RECHECK_DELAY,
                        consecutive_failures: 0,
                        signature,
                    });
                }
                std::collections::hash_map::Entry::Occupied(mut entry)
                    if entry.get().signature != signature =>
                {
                    entry.get_mut().due = now + ATTENTION_RECHECK_DELAY;
                    entry.get_mut().consecutive_failures = 0;
                    entry.get_mut().signature = signature;
                }
                std::collections::hash_map::Entry::Occupied(_) => {}
            }
        }
    }
}

struct RuntimeInner {
    state: Mutex<State>,
    lifecycle_directory: std::path::PathBuf,
    database: Mutex<TrackerDatabase>,
    terminal_upgrades: Mutex<super::terminal_upgrade::UpgradeRegistry>,
}

#[derive(Clone)]
struct Runtime(Arc<RuntimeInner>);

impl Runtime {
    fn stamp_window(
        state: &mut State,
        incoming: &mut TrackedWindow,
        previous: Option<&TrackedWindow>,
        timestamp: i64,
        activated: bool,
    ) {
        incoming.opened_at_ms = previous.map_or(timestamp, |window| window.opened_at_ms);
        incoming.updated_at_ms = timestamp;
        if activated
            || (incoming.active
                && previous.is_none_or(|window| window.last_activated_at_ms.is_none()))
        {
            state.activation_sequence += 1;
            incoming.activation_sequence = state.activation_sequence;
            incoming.last_activated_at_ms = Some(timestamp);
        } else if let Some(previous) = previous {
            incoming.activation_sequence = previous.activation_sequence;
            incoming.last_activated_at_ms = previous.last_activated_at_ms;
        }
    }

    fn lifecycle_directory(&self) -> std::path::PathBuf {
        self.0.lifecycle_directory.clone()
    }

    fn lifecycle_busy(&self) -> bool {
        crate::lifecycle::OperationLock::busy_in(&self.lifecycle_directory()).unwrap_or(true)
    }

    fn history_generation(&self) -> u64 {
        self.0.state.lock().unwrap().history_generation
    }

    fn claim_restore(&self, key: String) -> Result<(), String> {
        let directory = self.lifecycle_directory();
        let mut state = self.0.state.lock().unwrap();
        if state.restore_claims.contains("terminal-upgrade")
            || state.restore_claims.contains("application-update")
        {
            return Err(
                "Terminal maintenance is running; wait before restoring another session".into(),
            );
        }
        if state.restore_claims.contains(&key) {
            return Err(format!("restore operation {key} is already in progress"));
        }
        if state.restore_lifecycle_lock.is_none() {
            state.restore_lifecycle_lock =
                Some(crate::lifecycle::OperationLock::acquire_in(&directory)?);
        }
        state.restore_claims.insert(key);
        Ok(())
    }

    fn release_restore(&self, key: &str) {
        let mut state = self.0.state.lock().unwrap();
        state.restore_claims.remove(key);
        if state.restore_claims.is_empty() {
            state.restore_lifecycle_lock = None;
        }
    }

    fn register_restore_report(&self, mut report: RestoreReport) -> RestoreReport {
        let mut state = self.0.state.lock().unwrap();
        state.restore_sequence = state.restore_sequence.wrapping_add(1);
        let operation_id = format!("{}-restore-{}", state.run_id, state.restore_sequence);
        report.operation_id = Some(operation_id.clone());
        while state.restore_report_order.len() >= MAX_RESTORE_REPORTS {
            if let Some(expired) = state.restore_report_order.pop_front() {
                state.restore_reports.remove(&expired);
            }
        }
        state.restore_report_order.push_back(operation_id.clone());
        state.restore_reports.insert(operation_id, report.clone());
        report
    }

    fn restore_report(&self, operation_id: &str) -> Option<RestoreReport> {
        self.0
            .state
            .lock()
            .unwrap()
            .restore_reports
            .get(operation_id)
            .cloned()
    }

    fn update_restore_outcome(
        &self,
        operation_id: &str,
        outcome_index: usize,
        restored_window_id: Option<String>,
        status: super::RestoreOutcomeStatus,
        detail: String,
    ) {
        let mut state = self.0.state.lock().unwrap();
        let Some(report) = state.restore_reports.get_mut(operation_id) else {
            return;
        };
        let Some(outcome) = report.outcomes.get_mut(outcome_index) else {
            return;
        };
        if restored_window_id.is_some() {
            outcome.restored_window_id = restored_window_id;
        }
        outcome.status = status;
        outcome.detail = detail;
    }

    fn add_restore_failure(&self, operation_id: &str, failure: String) {
        if let Some(report) = self
            .0
            .state
            .lock()
            .unwrap()
            .restore_reports
            .get_mut(operation_id)
        {
            report.failures.push(failure);
        }
    }

    fn finish_restore_report(&self, operation_id: &str) {
        let recovery_restore_succeeded = {
            let mut state = self.0.state.lock().unwrap();
            let succeeded = if let Some(report) = state.restore_reports.get_mut(operation_id) {
                report.in_progress = false;
                report.finished_at_ms = Some(now_ms());
                restore_report_succeeded(report)
            } else {
                false
            };
            state.recovery_restore_operations.remove(operation_id) && succeeded
        };
        if recovery_restore_succeeded {
            self.complete_recovery_decision();
        }
    }

    fn excluded_history_restores(&self) -> HashSet<i64> {
        let now = Instant::now();
        let mut state = self.0.state.lock().unwrap();
        state
            .history_restore_retry_after
            .retain(|_, retry_after| *retry_after > now);
        let mut excluded = state
            .history_restore_retry_after
            .keys()
            .copied()
            .collect::<HashSet<_>>();
        excluded.extend(
            state
                .restore_claims
                .iter()
                .filter_map(|claim| claim.strip_prefix("history:"))
                .filter_map(|id| id.parse::<i64>().ok()),
        );
        excluded
    }

    fn defer_history_restore(&self, id: i64, reason: &'static str) {
        self.0
            .state
            .lock()
            .unwrap()
            .history_restore_retry_after
            .insert(id, Instant::now() + HISTORY_RESTORE_RETRY_DELAY);
        applicationlauncher::diagnostic_log!(
            "tracker_restore event=history_deferred history_id={id} reason={reason} retry_ms={}",
            HISTORY_RESTORE_RETRY_DELAY.as_millis()
        );
    }

    fn clear_history_restore_deferment(&self, id: i64) {
        self.0
            .state
            .lock()
            .unwrap()
            .history_restore_retry_after
            .remove(&id);
    }

    fn status(&self) -> TrackerStatus {
        let database_path = self.0.database.lock().unwrap().path().display().to_string();
        let state = self.0.state.lock().unwrap();
        TrackerStatus {
            generation: state.generation,
            history_generation: state.history_generation,
            window_count: state.windows.len() + state.live_only_windows.len(),
            recovery_pending: state.recovery_pending,
            database_path,
            run_id: state.run_id.clone(),
            build_id: crate::BUILD_ID.to_string(),
        }
    }

    fn windows(&self) -> Vec<TrackedWindow> {
        let state = self.0.state.lock().unwrap();
        let mut windows = state
            .windows
            .values()
            .chain(state.live_only_windows.values())
            .cloned()
            .collect::<Vec<_>>();
        windows.sort_by_key(|window| window.activation_sequence);
        windows
    }

    fn window_changes(&self, since: u64, run_id: &str) -> super::WindowChanges {
        let state = self.0.state.lock().unwrap();
        window_changes_since(&state, since, run_id)
    }

    #[cfg(test)]
    fn restorable_windows(&self) -> Vec<TrackedWindow> {
        self.windows()
            .into_iter()
            .filter(is_history_worthy)
            .collect()
    }

    fn publish_change(state: &mut State, id: Option<&str>) {
        state.generation = state.generation.wrapping_add(1);
        if let Some(id) = id {
            state
                .window_changes
                .insert(id.to_string(), state.generation);
        }
        if id.is_none() || state.window_changes.len() > 4096 {
            state.window_changes.clear();
            state.changes_floor = state.generation;
        }
    }

    fn mark_durable(state: &mut State, id: Option<&str>) {
        state.durable_generation = state.durable_generation.wrapping_add(1);
        if let Some(id) = id {
            state
                .dirty_window_ids
                .insert(id.to_string(), state.durable_generation);
        } else {
            state.full_persist_generation = Some(state.durable_generation);
        }
        if state.dirty_window_ids.len() > 4096 {
            state.dirty_window_ids.clear();
            state.full_persist_generation = Some(state.durable_generation);
        }
        state.recovery_dirty = true;
        state
            .recovery_due
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(30));
        state.current_dirty = true;
        state
            .current_due
            .get_or_insert_with(|| Instant::now() + Duration::from_millis(500));
    }

    fn expire_snapshot_if_needed(state: &mut State) {
        if state
            .snapshot_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            state.snapshot_buffer = None;
            state.live_only_snapshot_buffer = None;
            state.snapshot_deadline = None;
        }
    }

    fn upsert(&self, mut incoming: TrackedWindow, activated: bool) {
        if is_live_only_window(&incoming) {
            self.upsert_live_only(incoming, activated);
            return;
        }
        if !is_history_worthy(&incoming) {
            return;
        }
        let timestamp = now_ms();
        let cached_restore = {
            let state = self.0.state.lock().unwrap();
            reusable_restore_spec(&state, &incoming, Instant::now())
        };
        let restore_refreshed = cached_restore.is_none();
        let restore = cached_restore.unwrap_or_else(|| super::infer_restore_spec(&incoming));
        let mut state = self.0.state.lock().unwrap();
        Self::expire_snapshot_if_needed(&mut state);
        if state.snapshot_buffer.is_none() && state.mass_disappearance.is_none() {
            state.removal_burst = None;
        }
        let previous = state
            .snapshot_buffer
            .as_ref()
            .and_then(|buffer| buffer.get(&incoming.id))
            .or_else(|| state.windows.get(&incoming.id))
            .cloned();
        retain_normal_geometry(&mut incoming, previous.as_ref());
        Self::stamp_window(
            &mut state,
            &mut incoming,
            previous.as_ref(),
            timestamp,
            activated,
        );
        let attention_id = incoming.id.clone();
        let requires_attention = is_attention_terminal(&incoming);
        let signature = attention_signature(&incoming);
        let changed = previous
            .as_ref()
            .is_none_or(|previous| tracked_window_state_changed(previous, &incoming));
        let durable_changed = previous
            .as_ref()
            .is_none_or(|previous| !super::database::persistence_equivalent(previous, &incoming))
            || state.restore_specs.get(&incoming.id) != Some(&restore);
        let changed_id = incoming.id.clone();
        if restore_refreshed {
            state
                .restore_spec_checked_at
                .insert(changed_id.clone(), Instant::now());
        }
        state.restore_specs.insert(attention_id.clone(), restore);
        if let Some(target) = state.snapshot_buffer.as_mut() {
            target.insert(incoming.id.clone(), incoming);
        } else {
            state.windows.insert(incoming.id.clone(), incoming);
        }
        if state.auto_enter_enabled && requires_attention {
            let now = Instant::now();
            match state.attention.entry(attention_id) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(AttentionState {
                        due: now + ATTENTION_RECHECK_DELAY,
                        consecutive_failures: 0,
                        signature,
                    });
                }
                std::collections::hash_map::Entry::Occupied(mut entry)
                    if entry.get().signature != signature =>
                {
                    entry.get_mut().due = now + ATTENTION_RECHECK_DELAY;
                    entry.get_mut().consecutive_failures = 0;
                    entry.get_mut().signature = signature;
                }
                std::collections::hash_map::Entry::Occupied(_) => {}
            }
        } else if !requires_attention {
            state.attention.remove(&attention_id);
        }
        if state.snapshot_buffer.is_none() && changed {
            Self::publish_change(&mut state, Some(&changed_id));
        }
        if state.snapshot_buffer.is_none() && durable_changed {
            Self::mark_durable(&mut state, Some(&changed_id));
        } else if state.snapshot_buffer.is_some() {
            state.snapshot_durable_changed |= durable_changed;
        }
        applicationlauncher::observe! { crate::observability::set_gauge(
            crate::observability::Gauge::TrackedWindows,
            state.windows.len() + state.live_only_windows.len(),
        ); }
        applicationlauncher::observe! { crate::observability::set_gauge(
            crate::observability::Gauge::AttentionPending,
            state.attention.len(),
        ); }
    }

    fn upsert_live_only(&self, mut incoming: TrackedWindow, activated: bool) {
        let timestamp = now_ms();
        let mut state = self.0.state.lock().unwrap();
        Self::expire_snapshot_if_needed(&mut state);
        let previous = state
            .live_only_snapshot_buffer
            .as_ref()
            .and_then(|buffer| buffer.get(&incoming.id))
            .or_else(|| state.live_only_windows.get(&incoming.id))
            .cloned();
        Self::stamp_window(
            &mut state,
            &mut incoming,
            previous.as_ref(),
            timestamp,
            activated,
        );
        let changed = previous
            .as_ref()
            .is_none_or(|previous| tracked_window_state_changed(previous, &incoming));
        let id = incoming.id.clone();
        if state.snapshot_buffer.is_some() {
            state
                .live_only_snapshot_buffer
                .get_or_insert_with(HashMap::new)
                .insert(id, incoming);
        } else {
            state.live_only_windows.insert(id.clone(), incoming);
            if changed {
                Self::publish_change(&mut state, Some(&id));
            }
        }
        applicationlauncher::observe! { crate::observability::set_gauge(
            crate::observability::Gauge::TrackedWindows,
            state.windows.len() + state.live_only_windows.len(),
        ); }
    }

    fn remove(&self, id: &str) {
        let timestamp = now_ms();
        let mut state = self.0.state.lock().unwrap();
        Self::expire_snapshot_if_needed(&mut state);
        if let Some(buffer) = state.snapshot_buffer.as_mut() {
            buffer.remove(id);
            if let Some(buffer) = state.live_only_snapshot_buffer.as_mut() {
                buffer.remove(id);
            }
            return;
        }
        if state.live_only_windows.remove(id).is_some() {
            Self::publish_change(&mut state, Some(id));
            applicationlauncher::observe! { crate::observability::set_gauge(
                crate::observability::Gauge::TrackedWindows,
                state.windows.len() + state.live_only_windows.len(),
            ); }
            return;
        }
        let now = Instant::now();
        let intentional_restart = state.is_update_closure(id);
        state.lifecycle_window_closures.remove(id);
        let removal_burst = state
            .removal_burst
            .take()
            .filter(|burst| now.duration_since(burst.started) <= MASS_REMOVAL_WINDOW)
            .unwrap_or_else(|| RemovalBurst {
                started: now,
                baseline_entries: state_snapshot_entries(&state),
            });
        let removed = state.windows.remove(id);
        state.terminal_upgrade_windows.remove(id);
        state.terminal_upgrade_closed.remove(id);
        state.attention.remove(id);
        let restore = state.restore_specs.remove(id);
        state.restore_spec_checked_at.remove(id);
        let mut mass_trigger = None;
        if removed.is_some() {
            state.history_generation = state.history_generation.wrapping_add(1);
            Self::publish_change(&mut state, Some(id));
            Self::mark_durable(&mut state, Some(id));
            if !intentional_restart
                && is_mass_disappearance(removal_burst.baseline_entries.len(), state.windows.len())
            {
                let current_count = state.windows.len();
                mass_trigger = Self::begin_mass_disappearance_check(
                    &mut state,
                    removal_burst.baseline_entries.clone(),
                    current_count,
                );
            }
            if !intentional_restart && mass_trigger.is_none() {
                state.removal_burst = Some(removal_burst);
            }
        }
        applicationlauncher::observe! { crate::observability::set_gauge(
            crate::observability::Gauge::TrackedWindows,
            state.windows.len() + state.live_only_windows.len(),
        ); }
        applicationlauncher::observe! { crate::observability::set_gauge(
            crate::observability::Gauge::AttentionPending,
            state.attention.len(),
        ); }
        drop(state);
        if let Some(window) = removed
            && !intentional_restart
            && is_history_worthy(&window)
            && let Err(err) = self.0.database.lock().unwrap().add_history_with_restore(
                &window,
                restore
                    .as_ref()
                    .unwrap_or(&super::infer_restore_spec(&window)),
                timestamp,
            )
        {
            applicationlauncher::diagnostic_log!("Tracker failed to append window history: {err}");
        }
        if let Some(trigger) = mass_trigger {
            self.persist_mass_disappearance_candidate(trigger);
        }
    }

    fn finish_snapshot(&self) {
        let timestamp = now_ms();
        let mut closed = Vec::new();
        let mut state = self.0.state.lock().unwrap();
        Self::expire_snapshot_if_needed(&mut state);
        let Some(buffer) = state.snapshot_buffer.take() else {
            return;
        };
        let live_only_buffer = state.live_only_snapshot_buffer.take().unwrap_or_default();
        state.snapshot_deadline = None;
        let display_changed = state.windows.len() != buffer.len()
            || buffer.iter().any(|(id, window)| {
                state
                    .windows
                    .get(id)
                    .is_none_or(|old| tracked_window_state_changed(old, window))
            })
            || state.live_only_windows.len() != live_only_buffer.len()
            || live_only_buffer.iter().any(|(id, window)| {
                state
                    .live_only_windows
                    .get(id)
                    .is_none_or(|old| tracked_window_state_changed(old, window))
            });
        let durable_changed = state.snapshot_durable_changed
            || state.windows.len() != buffer.len()
            || buffer.iter().any(|(id, window)| {
                state
                    .windows
                    .get(id)
                    .is_none_or(|old| !super::database::persistence_equivalent(old, window))
            });
        state.snapshot_durable_changed = false;
        let baseline_entries = state_snapshot_entries(&state);
        let expected_removals = baseline_entries
            .iter()
            .filter(|(window, _)| {
                state.is_update_closure(&window.id) && !buffer.contains_key(&window.id)
            })
            .count();
        let mass_trigger = Self::begin_mass_disappearance_check(
            &mut state,
            baseline_entries,
            buffer.len() + expected_removals,
        );
        state.removal_burst = None;
        for (id, window) in &state.windows {
            if !buffer.contains_key(id) && !state.is_update_closure(id) {
                closed.push(window.clone());
            }
        }
        state.windows = buffer;
        state.live_only_windows = live_only_buffer;
        let live_ids = state.windows.keys().cloned().collect::<HashSet<_>>();
        state
            .terminal_upgrade_windows
            .retain(|id| live_ids.contains(id));
        state
            .terminal_upgrade_closed
            .retain(|id| live_ids.contains(id));
        state
            .lifecycle_window_closures
            .retain(|id, (_, expiry)| live_ids.contains(id) && *expiry > Instant::now());
        state.initial_snapshot_received = true;
        let closed_restores = closed
            .iter()
            .map(|window| {
                (
                    window.id.clone(),
                    state
                        .restore_specs
                        .get(&window.id)
                        .cloned()
                        .unwrap_or_else(|| super::infer_restore_spec(window)),
                )
            })
            .collect::<HashMap<_, _>>();
        for window in &closed {
            state.restore_specs.remove(&window.id);
        }
        state.restore_specs.retain(|id, _| live_ids.contains(id));
        state
            .restore_spec_checked_at
            .retain(|id, _| live_ids.contains(id));
        if !closed.is_empty() {
            state.history_generation = state.history_generation.wrapping_add(1);
        }
        if display_changed {
            Self::publish_change(&mut state, None);
        }
        if durable_changed {
            Self::mark_durable(&mut state, None);
        }
        applicationlauncher::observe! { crate::observability::set_gauge(
            crate::observability::Gauge::TrackedWindows,
            state.windows.len() + state.live_only_windows.len(),
        ); }
        applicationlauncher::observe! { crate::observability::set_gauge(
            crate::observability::Gauge::AttentionPending,
            state.attention.len(),
        ); }
        #[cfg(feature = "observability")]
        let snapshot_generation = state.history_generation;
        #[cfg(feature = "observability")]
        let window_count = state.windows.len();
        drop(state);
        applicationlauncher::observe! { crate::observability::record_boundary(
            crate::replay::BoundaryKind::WindowFeed,
            "snapshot-applied",
            &serde_json::json!({
                "window_count": window_count,
                "generation": snapshot_generation,
                "closed_count": closed.len(),
            })
            .to_string(),
        ); }
        applicationlauncher::observe! { crate::observability::record_boundary(
            crate::replay::BoundaryKind::TrackerMutation,
            "history-write",
            &serde_json::json!({
                "closed_count": closed.len(),
                "generation": snapshot_generation,
            })
            .to_string(),
        ); }
        let database = self.0.database.lock().unwrap();
        for window in closed {
            if is_history_worthy(&window) {
                #[cfg(feature = "diagnostic-build")]
                let operation_id = crate::observability::next_operation_id();
                #[cfg(feature = "diagnostic-build")]
                let result = if crate::replay::environment_should_inject(
                    crate::replay::FaultPoint::TrackerWriteBusy,
                    operation_id,
                ) {
                    applicationlauncher::observe! { crate::observability::record_boundary(
                        crate::replay::BoundaryKind::FaultInjection,
                        "tracker-write-busy",
                        &serde_json::json!({ "operation_id": operation_id }).to_string(),
                    ); }
                    Err("fault injection: tracker write busy".to_string())
                } else {
                    database.add_history_with_restore(
                        &window,
                        closed_restores
                            .get(&window.id)
                            .unwrap_or(&super::infer_restore_spec(&window)),
                        timestamp,
                    )
                };
                #[cfg(not(feature = "diagnostic-build"))]
                let result = database.add_history_with_restore(
                    &window,
                    closed_restores
                        .get(&window.id)
                        .unwrap_or(&super::infer_restore_spec(&window)),
                    timestamp,
                );
                if let Err(err) = result {
                    applicationlauncher::diagnostic_log!(
                        "Tracker failed to append snapshot closure: {err}"
                    );
                }
            }
        }
        drop(database);
        if let Some(trigger) = mass_trigger {
            self.persist_mass_disappearance_candidate(trigger);
        }
        if let Err(err) = self.persist_current_if_due(true) {
            applicationlauncher::diagnostic_log!(
                "Tracker failed to persist current windows: {err}"
            );
        }
    }

    fn reconcile_stale_kwin_windows(&self) -> Result<usize, String> {
        let ids = {
            let state = self.0.state.lock().unwrap();
            state
                .windows
                .keys()
                .chain(state.live_only_windows.keys())
                .cloned()
                .collect::<Vec<_>>()
        };
        if ids.is_empty() {
            return Ok(0);
        }

        let connection = zbus::blocking::connection::Builder::session()
            .map_err(|err| err.to_string())?
            .method_timeout(KWIN_RECONCILIATION_TIMEOUT)
            .build()
            .map_err(|err| err.to_string())?;
        let proxy =
            zbus::blocking::Proxy::new(&connection, KWIN_SERVICE, KWIN_PATH, KWIN_INTERFACE)
                .map_err(|err| err.to_string())?;

        let mut stale_ids = Vec::new();
        for id in ids {
            let details: HashMap<String, zbus::zvariant::OwnedValue> = proxy
                .call("getWindowInfo", &(id.as_str(),))
                .map_err(|err| format!("KWin rejected window reconciliation for {id}: {err}"))?;
            if details.is_empty() {
                stale_ids.push(id);
            }
        }

        for id in &stale_ids {
            self.remove(id);
        }
        Ok(stale_ids.len())
    }
}

fn is_live_only_window(window: &TrackedWindow) -> bool {
    window.class.eq_ignore_ascii_case("applicationlauncher")
        && window.title == super::LAUNCHER_WINDOW_TITLE
        && !window.skip_taskbar
        && !window.skip_switcher
}

fn is_history_worthy(window: &TrackedWindow) -> bool {
    let class = window.class.to_lowercase();
    !window.title.trim().is_empty()
        && !window.class.trim().is_empty()
        && !window.skip_taskbar
        && !window.skip_switcher
        && !is_border_overlay(window)
        && !is_compact_chromium_helper_surface(
            &window.class,
            Some(&window.desktop_file_name),
            window.width,
        )
        && !matches!(
            class.as_str(),
            "plasmashell" | "org.kde.plasmashell" | "kwin_wayland" | "applicationlauncher"
        )
}

fn is_border_overlay(window: &TrackedWindow) -> bool {
    super::is_border_overlay_window(
        &window.class,
        Some(&window.desktop_file_name),
        &window.title,
    )
}

fn tracked_window_state_changed(previous: &TrackedWindow, incoming: &TrackedWindow) -> bool {
    let mut comparable = previous.clone();
    comparable.updated_at_ms = incoming.updated_at_ms;
    comparable.opened_at_ms = incoming.opened_at_ms;
    comparable != *incoming
}

fn retain_normal_geometry(incoming: &mut TrackedWindow, previous: Option<&TrackedWindow>) {
    if !incoming.maximized
        && !incoming.maximized_horizontally
        && !incoming.maximized_vertically
        && !incoming.fullscreen
        && incoming.width > 0
        && incoming.height > 0
    {
        incoming.normal_geometry = Some(super::WindowGeometry {
            x: incoming.x,
            y: incoming.y,
            width: incoming.width,
            height: incoming.height,
        });
    } else if incoming.normal_geometry.is_none() {
        incoming.normal_geometry = previous.and_then(|window| window.normal_geometry);
    }
}

fn reopen_history_entry(runtime: &Runtime, id: i64) -> Result<RestoreReport, String> {
    let entry = runtime
        .0
        .database
        .lock()
        .unwrap()
        .history_entry(id)?
        .ok_or_else(|| format!("History entry {id} does not exist"))?;
    if !is_history_worthy(&entry.window) {
        return Err(format!(
            "{} is a desktop shell surface, not a reopenable application window",
            entry.window.title
        ));
    }

    let baseline_ids = runtime
        .windows()
        .into_iter()
        .map(|window| window.id)
        .collect::<HashSet<_>>();
    if baseline_ids.contains(&entry.window.id) {
        return Err("That history entry's original window is still open".into());
    }
    let claim = format!("history:{id}");
    runtime.claim_restore(claim.clone())?;
    let prepared = super::restore::prepare_restore_specs(
        &[(entry.window.clone(), entry.restore.clone())],
        &[],
    );
    let report = runtime.register_restore_report(prepared.report);
    if !prepared.pending.is_empty() {
        runtime.clear_history_restore_deferment(id);
        runtime.schedule_layout_reconciliation(
            prepared.pending,
            Some(id),
            baseline_ids,
            Some(claim),
            report.operation_id.clone().unwrap(),
            prepared.tmux_startups,
        );
    } else {
        runtime.release_restore(&claim);
        runtime.defer_history_restore(id, "launch_failed");
    }
    Ok(report)
}

fn reopen_latest_history_entry(
    runtime: &Runtime,
    history: &[HistoryEntry],
) -> Result<RestoreReport, String> {
    let excluded = runtime.excluded_history_restores();
    let (candidate_ids, stats) = reopenable_history_ids(history, &excluded);
    let (selected, launch_failures) =
        first_launched_history_report(candidate_ids, |id| reopen_history_entry(runtime, id));
    if let Some((id, report)) = selected {
        applicationlauncher::diagnostic_log!(
            "tracker_restore event=reopen_latest_selected history_id={id} scanned={} excluded={} non_window={} unsupported_terminal={} missing_ssh_arguments={} missing_tmux_session={} missing_executable={} missing_desktop={} non_launchable_desktop={} prior_launch_failures={launch_failures}",
            stats.scanned,
            stats.excluded,
            stats.non_window,
            stats.unsupported_terminal,
            stats.missing_ssh_arguments,
            stats.missing_tmux_session,
            stats.missing_executable,
            stats.missing_desktop,
            stats.non_launchable_desktop,
        );
        return Ok(report);
    }

    applicationlauncher::diagnostic_log!(
        "tracker_restore event=reopen_latest_unavailable scanned={} excluded={} non_window={} unsupported_terminal={} missing_ssh_arguments={} missing_tmux_session={} missing_executable={} missing_desktop={} non_launchable_desktop={} launch_failures={launch_failures}",
        stats.scanned,
        stats.excluded,
        stats.non_window,
        stats.unsupported_terminal,
        stats.missing_ssh_arguments,
        stats.missing_tmux_session,
        stats.missing_executable,
        stats.missing_desktop,
        stats.non_launchable_desktop,
    );
    Err("No reopenable recently closed windows are currently available".into())
}

fn first_launched_history_report(
    candidate_ids: impl IntoIterator<Item = i64>,
    mut reopen: impl FnMut(i64) -> Result<RestoreReport, String>,
) -> (Option<(i64, RestoreReport)>, AttemptCount) {
    let mut failures = AttemptCount::default();
    for id in candidate_ids {
        match reopen(id) {
            Ok(report) if report.launched > 0 => return (Some((id, report)), failures),
            Ok(_) | Err(_) => {
                applicationlauncher::observe! { failures += 1; }
            }
        }
    }
    (None, failures)
}

#[cfg(feature = "observability")]
type AttemptCount = usize;
#[cfg(not(feature = "observability"))]
type AttemptCount = ();

#[cfg(feature = "observability")]
#[derive(Default)]
struct ReopenSelectionStats {
    scanned: usize,
    excluded: usize,
    non_window: usize,
    unsupported_terminal: usize,
    missing_ssh_arguments: usize,
    missing_tmux_session: usize,
    missing_executable: usize,
    missing_desktop: usize,
    non_launchable_desktop: usize,
}

#[cfg(not(feature = "observability"))]
#[derive(Default)]
struct ReopenSelectionStats;

fn reopenable_history_ids(
    history: &[HistoryEntry],
    excluded: &HashSet<i64>,
) -> (Vec<i64>, ReopenSelectionStats) {
    reopenable_history_ids_with(
        history,
        excluded,
        REOPEN_LAUNCH_ATTEMPT_LIMIT,
        super::restore::unavailable_reason,
    )
}

fn reopenable_history_ids_with(
    history: &[HistoryEntry],
    excluded: &HashSet<i64>,
    limit: usize,
    unavailable_reason: impl Fn(&RestoreSpec) -> Option<super::restore::LaunchUnavailableCode>,
) -> (Vec<i64>, ReopenSelectionStats) {
    let mut stats = ReopenSelectionStats::default();
    let candidates = history
        .iter()
        .filter_map(|entry| {
            applicationlauncher::observe! { stats.scanned += 1; }
            if excluded.contains(&entry.id) {
                applicationlauncher::observe! { stats.excluded += 1; }
                return None;
            }
            if !is_history_worthy(&entry.window) {
                applicationlauncher::observe! { stats.non_window += 1; }
                return None;
            }
            if let Some(reason) = unavailable_reason(&entry.restore) {
                applicationlauncher::observe! { match reason {
                    super::restore::LaunchUnavailableCode::UnsupportedTerminalKind => {
                        stats.unsupported_terminal += 1;
                    }
                    super::restore::LaunchUnavailableCode::MissingSshArguments => {
                        stats.missing_ssh_arguments += 1;
                    }
                    super::restore::LaunchUnavailableCode::MissingTmuxSession => {
                        stats.missing_tmux_session += 1;
                    }
                    super::restore::LaunchUnavailableCode::MissingExecutable => {
                        stats.missing_executable += 1;
                    }
                    super::restore::LaunchUnavailableCode::MissingDesktopEntry => {
                        stats.missing_desktop += 1;
                    }
                    super::restore::LaunchUnavailableCode::NonLaunchableDesktopEntry => {
                        stats.non_launchable_desktop += 1;
                    }
                } }
                return None;
            }
            Some(entry.id)
        })
        .take(limit)
        .collect();
    (candidates, stats)
}

fn read_boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn run_id() -> String {
    format!("{}-{}", std::process::id(), now_ms())
}

pub fn run_tracker_daemon() -> Result<(), String> {
    let state_dir = super::state_dir();
    std::fs::create_dir_all(&state_dir)
        .map_err(|err| format!("could not create tracker state directory: {err}"))?;
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|err| format!("could not secure tracker state directory: {err}"))?;
    let database_path = state_dir.join("history.sqlite3");
    let database = TrackerDatabase::open(&database_path)?;
    database.prune_shell_surface_history()?;
    let boot_id = read_boot_id();
    let previous_boot = database.meta("boot_id")?.unwrap_or_default();
    let same_boot = previous_boot == boot_id;
    #[cfg(feature = "observability")]
    let new_boot = !previous_boot.is_empty() && previous_boot != boot_id;
    let previous_clean = database.meta("clean_shutdown")?.as_deref() == Some("true");
    let recovery_snapshot_exists = database.snapshot_kind_exists(RECOVERY_KIND)?;
    let persisted_recovery_pending =
        database.meta(RECOVERY_PENDING_META)?.as_deref() == Some("true");
    let persisted_recovery_check =
        database.meta(RECOVERY_CHECK_PENDING_META)?.as_deref() == Some("true");
    let recovery_pending = should_offer_recovery(
        &previous_boot,
        &boot_id,
        previous_clean,
        persisted_recovery_pending,
        persisted_recovery_check,
        recovery_snapshot_exists,
    );
    let checkpoint_guarded = recovery_pending;
    let mut persisted_entries = if same_boot {
        database.current_window_entries()?
    } else {
        Vec::new()
    };
    persisted_entries.retain(|(window, _)| !is_border_overlay(window));
    let activation_sequence = persisted_entries
        .iter()
        .map(|(window, _)| window.activation_sequence)
        .max()
        .unwrap_or_default();
    let restore_specs = persisted_entries
        .iter()
        .map(|(window, restore)| {
            (
                window.id.clone(),
                super::refresh_live_restore_spec(window, restore.clone()),
            )
        })
        .collect::<HashMap<_, _>>();
    let persisted_windows = persisted_entries
        .into_iter()
        .map(|(window, _)| (window.id.clone(), window))
        .collect::<HashMap<_, _>>();
    database.set_meta("boot_id", &boot_id)?;
    database.set_meta("clean_shutdown", "false")?;
    database.set_meta(
        RECOVERY_PENDING_META,
        if recovery_pending { "true" } else { "false" },
    )?;
    database.set_meta(RECOVERY_CHECK_PENDING_META, "false")?;
    database.set_meta("recovery_dismissed", "false")?;
    let run_id = run_id();
    database.set_meta("run_id", &run_id)?;
    let auto_enter_enabled = database.meta("auto_enter")?.as_deref() == Some("true");
    let periodic_due = Instant::now()
        + periodic_snapshot_delay(database.last_periodic_snapshot_at_ms()?, now_ms());

    let runtime = Runtime(Arc::new(RuntimeInner {
        lifecycle_directory: database.path().parent().unwrap().join("lifecycle"),
        state: Mutex::new(State {
            windows: persisted_windows,
            live_only_windows: HashMap::new(),
            snapshot_buffer: None,
            live_only_snapshot_buffer: None,
            snapshot_deadline: None,
            snapshot_durable_changed: false,
            generation: 0,
            window_changes: HashMap::new(),
            changes_floor: 0,
            durable_generation: 0,
            dirty_window_ids: HashMap::new(),
            full_persist_generation: None,
            history_generation: 0,
            activation_sequence,
            recovery_pending,
            checkpoint_guarded,
            mass_disappearance: None,
            removal_burst: None,
            recovery_check_sequence: 0,
            run_id,
            boot_id,
            recovery_dirty: false,
            recovery_due: None,
            current_dirty: false,
            current_due: None,
            recovery_write_in_flight: false,
            current_write_in_flight: false,
            initial_snapshot_received: false,
            periodic_due: Some(periodic_due),
            periodic_write_in_flight: false,
            auto_enter_enabled,
            attention: HashMap::new(),
            restore_specs,
            restore_spec_checked_at: HashMap::new(),
            restore_claims: HashSet::new(),
            restore_lifecycle_lock: None,
            history_restore_retry_after: HashMap::new(),
            restore_sequence: 0,
            restore_reports: HashMap::new(),
            restore_report_order: VecDeque::new(),
            recovery_restore_operations: HashSet::new(),
            terminal_upgrade_windows: HashSet::new(),
            terminal_upgrade_closed: HashSet::new(),
            lifecycle_window_closures: HashMap::new(),
        }),
        database: Mutex::new(database),
        terminal_upgrades: Mutex::new(super::terminal_upgrade::UpgradeRegistry::default()),
    }));
    applicationlauncher::observe! { crate::observability::set_gauge(
        crate::observability::Gauge::TrackedWindows,
        runtime.0.state.lock().unwrap().windows.len(),
    ); }
    applicationlauncher::observe! { crate::observability::record(
        crate::observability::Event::new("tracker", "state-loaded")
            .reason(if new_boot { "new-boot" } else { "same-boot" })
            .transition("database", "runtime"),
    ); }

    if auto_enter_enabled {
        let due = Instant::now() + Duration::from_secs(5);
        let mut state = runtime.0.state.lock().unwrap();
        let attention_ids = state
            .windows
            .values()
            .filter(|window| is_attention_terminal(window))
            .map(|window| (window.id.clone(), attention_signature(window)))
            .collect::<Vec<_>>();
        for (id, signature) in attention_ids {
            state.attention.insert(
                id,
                AttentionState {
                    due,
                    consecutive_failures: 0,
                    signature,
                },
            );
        }
    }

    let recovery_runtime = runtime.clone();
    applicationlauncher::spawn_worker!("tracker-persistence", move |worker| {
        applicationlauncher::observe! { worker.set_state("waiting"); }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            loop {
                std::thread::sleep(Duration::from_millis(250));
                if let Err(err) = recovery_runtime.write_recovery_if_due(false) {
                    applicationlauncher::diagnostic_log!(
                        "Tracker failed to write recovery snapshot: {err}"
                    );
                }
                if let Err(err) = recovery_runtime.persist_current_if_due(false) {
                    applicationlauncher::diagnostic_log!(
                        "Tracker failed to persist current windows: {err}"
                    );
                }
                if let Err(err) = recovery_runtime.write_periodic_if_due(Instant::now(), now_ms()) {
                    applicationlauncher::diagnostic_log!(
                        "Tracker failed to write periodic snapshot: {err}"
                    );
                }
            }
        }));
        if result.is_err() {
            applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::WorkerPanics); }
            applicationlauncher::diagnostic_log!(
                "Tracker persistence worker panicked; restarting daemon"
            );
            std::process::exit(1);
        }
    });

    let attention_runtime = runtime.clone();
    applicationlauncher::spawn_worker!("tracker-attention", move |worker| {
        applicationlauncher::observe! { worker.set_state("waiting"); }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            loop {
                std::thread::sleep(Duration::from_millis(250));
                attention_runtime.process_attention();
            }
        }));
        if result.is_err() {
            applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::WorkerPanics); }
            applicationlauncher::diagnostic_log!(
                "Tracker attention worker panicked; restarting daemon"
            );
            std::process::exit(1);
        }
    });

    let reconciliation_runtime = runtime.clone();
    applicationlauncher::spawn_worker!("tracker-reconcile", move |worker| {
        applicationlauncher::observe! { worker.set_state("waiting"); }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            loop {
                if let Err(err) = reconciliation_runtime.reconcile_stale_kwin_windows() {
                    applicationlauncher::diagnostic_log!(
                        "Tracker KWin window reconciliation failed: {err}"
                    );
                }
                std::thread::sleep(KWIN_RECONCILIATION_INTERVAL);
            }
        }));
        if result.is_err() {
            applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::WorkerPanics); }
            applicationlauncher::diagnostic_log!(
                "Tracker KWin reconciliation worker panicked; restarting daemon"
            );
            std::process::exit(1);
        }
    });

    let shutdown_runtime = runtime.clone();
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ])
    .map_err(|err| err.to_string())?;
    applicationlauncher::spawn_worker!("tracker-signals", move |worker| {
        applicationlauncher::observe! { worker.set_state("waiting"); }
        if signals.forever().next().is_some() {
            let recovery_ok = shutdown_runtime.write_recovery_if_due(true).is_ok();
            let current_ok = shutdown_runtime.persist_current_if_due(true).is_ok();
            if recovery_ok && current_ok {
                let _ = shutdown_runtime
                    .0
                    .database
                    .lock()
                    .unwrap()
                    .set_meta("clean_shutdown", "true");
            }
            std::process::exit(0);
        }
    });

    pollster::block_on(async move {
        let freshness = crate::freshness::Service::default();
        let builder = zbus::connection::Builder::session()
            .map_err(|err| err.to_string())?
            .name(SERVICE_NAME)
            .map_err(|err| err.to_string())?
            .serve_at(FEED_PATH, WindowFeed(runtime.clone()))
            .map_err(|err| err.to_string())?
            .serve_at(TRACKER_PATH, TrackerApi(runtime))
            .map_err(|err| err.to_string())?
            .serve_at(crate::freshness::PATH, freshness.clone())
            .map_err(|err| err.to_string())?
            .serve_at(crate::lifecycle::PATH, crate::lifecycle::Service)
            .map_err(|err| err.to_string())?;
        #[cfg(feature = "update-timings")]
        let builder = builder
            .serve_at(
                crate::lifecycle::timing::PATH,
                crate::lifecycle::timing::Service,
            )
            .map_err(|err| err.to_string())?;
        let _connection = builder.build().await.map_err(|err| err.to_string())?;
        let _freshness_worker = freshness
            .start(_connection.clone())
            .map_err(|err| err.to_string())?;
        if let Err(err) = super::install::ensure_kwin_feed_installed() {
            applicationlauncher::diagnostic_log!("Tracker could not install the KWin feed: {err}");
        }
        super::install::start_kwin_feed_watchdog();
        std::future::pending::<()>().await;
        #[allow(unreachable_code)]
        Ok(())
    })
}

#[cfg(test)]
mod tests;
