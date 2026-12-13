use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{
    ATTENTION_RECHECK_DELAY, AttentionState, PERIODIC_SNAPSHOT_RETRY_DELAY, Runtime, RuntimeInner,
    State, attention_retry_delay, first_launched_history_report, is_history_worthy,
    is_mass_disappearance, layout_reconciliation_poll_interval, normalized_terminal_title,
    reconcile_attention_states, record_attention_attempt, reopen_shortcut_action_id,
    reopenable_history_ids_with, restore_report_succeeded, retain_normal_geometry,
    should_offer_recovery, terminal_dbus_service_names, tracked_window_state_changed,
};
use crate::tracker::restore::LaunchUnavailableCode;
use crate::tracker::{HistoryEntry, RestoreReport, RestoreSpec, TrackedWindow};

#[test]
fn matching_activity_membership_and_skip_switcher_do_not_make_restore_adjusted() {
    let wanted = TrackedWindow {
        activities: vec!["activity-a".into(), "activity-b".into()],
        skip_switcher: true,
        ..Default::default()
    };
    let mut actual = wanted.clone();
    actual.activities.reverse();
    assert!(super::unsupported_layout_adjustments(&wanted, &actual).is_empty());
}

#[test]
fn differing_unsupported_window_state_remains_a_reported_adjustment() {
    let wanted = TrackedWindow {
        activities: vec!["saved-activity".into()],
        skip_switcher: true,
        ..Default::default()
    };
    let actual = TrackedWindow {
        activities: vec!["different-activity".into()],
        ..Default::default()
    };
    let adjustments = super::unsupported_layout_adjustments(&wanted, &actual);
    assert_eq!(adjustments.len(), 2);
    assert!(adjustments[0].contains("activity"));
    assert!(adjustments[1].contains("skip-switcher"));

    // Older snapshots with no activity metadata must not invent a difference.
    assert!(super::unsupported_layout_adjustments(&TrackedWindow::default(), &actual).is_empty());
    let actual = TrackedWindow {
        skip_switcher: true,
        ..Default::default()
    };
    assert_eq!(
        super::unsupported_layout_adjustments(&TrackedWindow::default(), &actual).len(),
        1
    );
}

#[test]
fn restore_spec_cache_expires_without_postponement_and_rechecks_identity() {
    let now = Instant::now();
    let window = TrackedWindow {
        id: "terminal".into(),
        pid: 100,
        class: "xfce4-terminal".into(),
        title: "codex - \u{280b} project - Terminal".into(),
        ..Default::default()
    };
    let saved = RestoreSpec {
        terminal_kind: Some("codex".into()),
        cwd: Some("/project".into()),
        ..Default::default()
    };
    let state = State {
        windows: HashMap::from([(window.id.clone(), window.clone())]),
        restore_specs: HashMap::from([(window.id.clone(), saved.clone())]),
        restore_spec_checked_at: HashMap::from([(window.id.clone(), now)]),
        ..Default::default()
    };
    let mut changed = window.clone();
    changed.title = "codex - \u{2819} project - Terminal".into();
    for millis in [1, 100, 499] {
        assert_eq!(
            super::reusable_restore_spec(&state, &changed, now + Duration::from_millis(millis)),
            Some(saved.clone())
        );
    }
    assert!(
        super::reusable_restore_spec(&state, &changed, now + Duration::from_millis(500)).is_none()
    );
    changed.pid += 1;
    assert!(super::reusable_restore_spec(&state, &changed, now).is_none());
    changed = window.clone();
    changed.title = "codex - project - Terminal".into();
    assert!(super::reusable_restore_spec(&state, &changed, now).is_none());
    changed.title = "codex - \u{2819} other - Terminal".into();
    assert!(super::reusable_restore_spec(&state, &changed, now).is_none());
}

#[test]
fn incremental_tracker_feed_coalesces_latest_state_and_removed_ids() {
    let mut state = State {
        run_id: "run-one".into(),
        ..Default::default()
    };
    state.windows.insert(
        "a".into(),
        TrackedWindow {
            id: "a".into(),
            title: "old".into(),
            ..Default::default()
        },
    );
    state.windows.insert(
        "b".into(),
        TrackedWindow {
            id: "b".into(),
            ..Default::default()
        },
    );
    assert!(super::window_changes_since(&state, u64::MAX, "").reset);
    for title in ["middle", "latest"] {
        state.windows.get_mut("a").unwrap().title = title.into();
        Runtime::publish_change(&mut state, Some("a"));
    }
    state.windows.remove("b");
    Runtime::publish_change(&mut state, Some("b"));
    let delta = super::window_changes_since(&state, 0, "run-one");
    assert!(!delta.reset);
    assert_eq!(delta.generation, 3);
    assert_eq!(delta.windows.len(), 1);
    assert_eq!(delta.windows[0].title, "latest");
    assert_eq!(delta.removed, ["b"]);
    let idle = super::window_changes_since(&state, 3, "run-one");
    assert!(idle.windows.is_empty());
    assert!(idle.removed.is_empty());
    assert!(!idle.reset);
    assert!(super::window_changes_since(&state, 3, "previous-run").reset);
    assert!(super::window_changes_since(&state, 4, "run-one").reset);
}

#[test]
fn bounded_tracker_journal_and_dirty_set_fall_back_to_full_resynchronization() {
    let mut state = State {
        run_id: "run".into(),
        ..Default::default()
    };
    for index in 0..4097 {
        let id = index.to_string();
        Runtime::publish_change(&mut state, Some(&id));
        Runtime::mark_durable(&mut state, Some(&id));
    }
    assert!(state.window_changes.len() <= 4096);
    assert!(state.dirty_window_ids.len() <= 4096);
    assert!(state.full_persist_generation.is_some());
    let reset = super::window_changes_since(&state, 0, "run");
    assert!(reset.reset);
    assert!(reset.windows.is_empty());
    let baseline = state.generation;
    state.windows.insert(
        "new".into(),
        TrackedWindow {
            id: "new".into(),
            ..Default::default()
        },
    );
    Runtime::publish_change(&mut state, Some("new"));
    let delta = super::window_changes_since(&state, baseline, "run");
    assert!(!delta.reset);
    assert_eq!(delta.windows[0].id, "new");
}

#[test]
fn delayed_incremental_consumers_receive_exact_end_state() {
    let mut state = State {
        run_id: "run".into(),
        ..Default::default()
    };
    let mut cursor = 0;
    let mut visible = HashMap::new();
    for sequence in 0..1000 {
        let id = (sequence % 17).to_string();
        if sequence % 3 == 0 {
            state.windows.remove(&id);
        } else {
            state.windows.insert(
                id.clone(),
                TrackedWindow {
                    id: id.clone(),
                    title: sequence.to_string(),
                    activation_sequence: sequence,
                    ..Default::default()
                },
            );
        }
        Runtime::publish_change(&mut state, Some(&id));
        if sequence % 37 == 0 || sequence == 999 {
            let changes = super::window_changes_since(&state, cursor, "run");
            if changes.reset {
                visible.clear();
            }
            for window in changes.windows {
                visible.insert(window.id.clone(), window);
            }
            for id in changes.removed {
                visible.remove(&id);
            }
            cursor = changes.generation;
            assert_eq!(visible, state.windows);
        }
    }
}

fn optimization_runtime() -> (Runtime, super::super::database::TestDatabaseDirectory) {
    let (database, directory) = super::super::database::test_database();
    (
        Runtime(std::sync::Arc::new(RuntimeInner {
            lifecycle_directory: database.path().parent().unwrap().join("lifecycle"),
            database: std::sync::Mutex::new(database),
            terminal_upgrades: std::sync::Mutex::new(
                super::super::terminal_upgrade::UpgradeRegistry::default(),
            ),
            state: std::sync::Mutex::new(State {
                run_id: "optimization-test".into(),
                checkpoint_guarded: true,
                ..Default::default()
            }),
        })),
        directory,
    )
}

#[test]
fn launcher_window_is_published_live_without_persistence_recovery_or_closed_history() {
    let (runtime, _directory) = optimization_runtime();
    let mut window = TrackedWindow {
        id: "launcher-fixture".into(),
        title: super::super::LAUNCHER_WINDOW_TITLE.into(),
        class: "applicationlauncher".into(),
        pid: -1,
        x: 2026,
        y: 636,
        width: 1068,
        height: 843,
        ..Default::default()
    };
    runtime.upsert(window.clone(), true);
    assert_eq!(runtime.status().window_count, 1);
    assert_eq!(runtime.windows()[0].id, window.id);
    assert!(runtime.restorable_windows().is_empty());
    let added = runtime.window_changes(0, "optimization-test");
    assert!(!added.reset);
    assert_eq!(added.windows.len(), 1);
    assert_eq!(added.windows[0].title, window.title);
    assert!(added.windows[0].last_activated_at_ms.is_some());
    let activation = added.windows[0].activation_sequence;
    window.x += 100;
    runtime.upsert(window.clone(), false);
    let updated = runtime.window_changes(added.generation, "optimization-test");
    assert_eq!(updated.windows.len(), 1);
    assert_eq!(updated.windows[0].x, window.x);
    assert_eq!(updated.windows[0].activation_sequence, activation);
    assert!(runtime.window_changes(u64::MAX, "").reset);
    assert_eq!(runtime.window_changes(u64::MAX, "").windows.len(), 1);
    {
        let state = runtime.0.state.lock().unwrap();
        assert!(state.windows.is_empty());
        assert!(state.restore_specs.is_empty());
        assert!(state.attention.is_empty());
        assert!(super::state_snapshot_entries(&state).is_empty());
        assert_eq!(state.durable_generation, 0);
        assert_eq!(state.history_generation, 0);
        assert!(!state.current_dirty && !state.recovery_dirty);
    }
    runtime.persist_current_if_due(true).unwrap();
    runtime.remove(&window.id);
    let removed = runtime.window_changes(updated.generation, "optimization-test");
    assert_eq!(removed.removed, [window.id]);
    assert!(runtime.windows().is_empty());
    let state = runtime.0.state.lock().unwrap();
    assert_eq!(state.durable_generation, 0);
    assert_eq!(state.history_generation, 0);
    assert!(state.removal_burst.is_none() && state.mass_disappearance.is_none());
    assert!(!state.current_dirty && !state.recovery_dirty);
    drop(state);
    let database = runtime.0.database.lock().unwrap();
    assert!(database.current_window_entries().unwrap().is_empty());
    assert!(database.history(100).unwrap().is_empty());
    assert!(database.snapshots().unwrap().is_empty());
}

#[test]
fn launcher_full_feed_resync_is_atomic_and_never_marks_session_state_dirty() {
    let (runtime, _directory) = optimization_runtime();
    let feed = super::WindowFeed(runtime.clone());
    let window = TrackedWindow {
        id: "launcher-fixture".into(),
        title: super::super::LAUNCHER_WINDOW_TITLE.into(),
        class: "applicationlauncher".into(),
        ..Default::default()
    };
    feed.begin_snapshot();
    feed.upsert_window(&serde_json::to_string(&window).unwrap());
    assert!(runtime.windows().is_empty());
    feed.end_snapshot();
    assert_eq!(runtime.windows().len(), 1);
    let reset = runtime.window_changes(0, "optimization-test");
    assert!(reset.reset);
    assert_eq!(reset.windows[0].id, window.id);
    feed.replace_snapshot("[]");
    assert!(runtime.windows().is_empty());
    assert!(
        runtime
            .window_changes(reset.generation, "optimization-test")
            .reset
    );
    let state = runtime.0.state.lock().unwrap();
    assert_eq!(state.durable_generation, 0);
    assert_eq!(state.history_generation, 0);
    assert!(!state.current_dirty && !state.recovery_dirty);
    assert!(state.mass_disappearance.is_none());
    drop(state);
    assert!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .history(100)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn border_overlay_is_never_listed_recorded_or_reopenable() {
    let (runtime, _directory) = optimization_runtime();
    let feed = super::WindowFeed(runtime.clone());
    let overlay = TrackedWindow {
        id: "old-overlay".into(),
        title: super::super::BORDER_OVERLAY_TITLE.into(),
        class: "applicationlauncher-info-42-4d0f3294254d593b".into(),
        ..Default::default()
    };
    let new_overlay = TrackedWindow {
        id: "new-overlay".into(),
        title: "First frame".into(),
        class: super::super::BORDER_OVERLAY_APP_ID.into(),
        ..Default::default()
    };
    let early_overlay = TrackedWindow {
        id: "early-overlay".into(),
        class: "other-class".into(),
        desktop_file_name: format!("{}.desktop", super::super::BORDER_OVERLAY_APP_ID),
        ..new_overlay.clone()
    };
    for window in [&overlay, &new_overlay, &early_overlay] {
        feed.upsert_window(&serde_json::to_string(window).unwrap());
        assert!(runtime.windows().is_empty());
        runtime.remove(&window.id);
    }
    feed.replace_snapshot(
        &serde_json::to_string(&[&overlay, &new_overlay, &early_overlay]).unwrap(),
    );
    assert!(
        runtime
            .window_changes(0, "optimization-test")
            .windows
            .is_empty()
    );
    assert!(runtime.restorable_windows().is_empty());
    let old_history_id = {
        let database = runtime.0.database.lock().unwrap();
        assert!(database.history(100).unwrap().is_empty());
        database
            .add_history_with_restore(&overlay, &RestoreSpec::default(), 1)
            .unwrap();
        database.history(100).unwrap()[0].id
    };
    let api = super::TrackerApi(runtime);
    let result: Result<Vec<HistoryEntry>, String> =
        serde_json::from_str(&api.get_history(100)).unwrap();
    assert!(result.unwrap().is_empty());
    let result: Result<RestoreReport, String> =
        serde_json::from_str(&api.reopen_history(old_history_id)).unwrap();
    assert!(
        result
            .unwrap_err()
            .contains("not a reopenable application window")
    );
    assert!(super::is_history_worthy(&TrackedWindow {
        class: "editor".into(),
        ..overlay
    }));
}

#[test]
fn launcher_popups_are_not_admitted_and_incomplete_feed_resync_is_discarded() {
    let (runtime, _directory) = optimization_runtime();
    let window = TrackedWindow {
        id: "launcher-fixture".into(),
        title: super::super::LAUNCHER_WINDOW_TITLE.into(),
        class: "applicationlauncher".into(),
        ..Default::default()
    };
    for title in [
        "Launcher Settings",
        "Window Info: editor",
        "Window History and Sessions",
    ] {
        runtime.upsert(
            TrackedWindow {
                title: title.into(),
                ..window.clone()
            },
            true,
        );
    }
    assert!(runtime.windows().is_empty());
    assert!(super::is_live_only_window(&window));
    assert!(!super::is_live_only_window(&TrackedWindow {
        skip_taskbar: true,
        ..window.clone()
    }));
    assert!(!super::is_live_only_window(&TrackedWindow {
        skip_switcher: true,
        ..window.clone()
    }));
    assert!(!super::is_live_only_window(&TrackedWindow {
        class: "editor".into(),
        ..window.clone()
    }));
    runtime.upsert(window.clone(), false);
    let feed = super::WindowFeed(runtime.clone());
    feed.begin_snapshot();
    runtime.upsert(
        TrackedWindow {
            x: 123,
            ..window.clone()
        },
        false,
    );
    {
        let mut state = runtime.0.state.lock().unwrap();
        state.snapshot_deadline = Some(Instant::now() - Duration::from_secs(1));
        Runtime::expire_snapshot_if_needed(&mut state);
        assert!(state.snapshot_buffer.is_none());
        assert!(state.live_only_snapshot_buffer.is_none());
    }
    feed.end_snapshot();
    assert_eq!(runtime.windows()[0].x, 0);
    feed.begin_snapshot();
    runtime.upsert(window.clone(), false);
    runtime.remove(&window.id);
    feed.end_snapshot();
    assert!(runtime.windows().is_empty());
}

#[test]
fn transient_tracker_frames_publish_without_scheduling_database_writes() {
    let (runtime, _directory) = optimization_runtime();
    let mut window = TrackedWindow {
        id: "spinner".into(),
        pid: -1,
        class: "xfce4-terminal".into(),
        title: "codex - \u{280b} /project - Terminal".into(),
        width: 800,
        height: 600,
        ..Default::default()
    };
    runtime.upsert(window.clone(), false);
    runtime.persist_current_if_due(true).unwrap();
    let before = {
        let state = runtime.0.state.lock().unwrap();
        assert!(!state.current_dirty);
        (state.generation, state.durable_generation)
    };
    let stored_title = window.title.clone();
    for frame in 0..100 {
        window.title = format!(
            "codex - {} /project - Terminal",
            if frame % 2 == 0 {
                '\u{2819}'
            } else {
                '\u{2807}'
            }
        );
        runtime.upsert(window.clone(), false);
    }
    {
        let state = runtime.0.state.lock().unwrap();
        assert_eq!(state.generation, before.0 + 100);
        assert_eq!(state.durable_generation, before.1);
        assert!(!state.current_dirty);
        assert!(state.current_due.is_none());
        assert!(state.dirty_window_ids.is_empty());
    }
    runtime.persist_current_if_due(true).unwrap();
    assert_eq!(runtime.windows()[0].title, window.title);
    assert_eq!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .current_window_entries()
            .unwrap()[0]
            .0
            .title,
        stored_title
    );
}

struct LegacyTrackerFixture {
    runtime: Runtime,
    reads: Arc<std::sync::atomic::AtomicUsize>,
}

#[zbus::interface(name = "com.terrydaktal.ApplicationLauncher.Tracker1")]
impl LegacyTrackerFixture {
    fn get_status(&self) -> String {
        serde_json::to_string(&self.runtime.status()).unwrap()
    }

    fn get_windows(&self) -> String {
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        serde_json::to_string(&self.runtime.windows()).unwrap()
    }
}

#[test]
fn bulk_closure_notifications_do_not_stall_tracker_dispatch() {
    const TEST: &str =
        "tracker::service::tests::bulk_closure_notifications_do_not_stall_tracker_dispatch";
    if std::env::var_os("APPLICATIONLAUNCHER_CLOSURE_TEST_BUS").is_none() {
        assert!(
            std::process::Command::new("dbus-run-session")
                .arg("--")
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", TEST])
                .env("APPLICATIONLAUNCHER_CLOSURE_TEST_BUS", "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let (runtime, _directory) = optimization_runtime();
    let server = zbus::blocking::connection::Builder::session()
        .unwrap()
        .serve_at(crate::tracker::TRACKER_PATH, super::TrackerApi(runtime))
        .unwrap()
        .build()
        .unwrap();
    let client = zbus::blocking::connection::Builder::session()
        .unwrap()
        .method_timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    let tracker = zbus::blocking::Proxy::new(
        &client,
        server.unique_name().unwrap(),
        crate::tracker::TRACKER_PATH,
        "com.terrydaktal.ApplicationLauncher.Tracker1",
    )
    .unwrap();
    let args = ("unknown-job", "window", 1234i32, true);
    for _ in 0..256 {
        tracker
            .call_noreply("SetLifecycleWindowClosing", &args)
            .unwrap();
    }
    let _: String = tracker
        .call("GetStatus", &())
        .expect("tracker stopped draining its input queue");
    let error = tracker
        .call::<_, _, ()>("SetLifecycleWindowClosing", &args)
        .unwrap_err();
    assert!(
        matches!(error, zbus::Error::MethodError(name, ..) if name.as_str() == "org.freedesktop.DBus.Error.AccessDenied")
    );
}

#[test]
#[ignore = "run only on a private dbus-run-session with APPLICATIONLAUNCHER_TEST_PRIVATE_BUS=1"]
fn private_bus_incremental_feed_and_legacy_fallback_preserve_end_state() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    assert_eq!(
        std::env::var("APPLICATIONLAUNCHER_TEST_PRIVATE_BUS").as_deref(),
        Ok("1")
    );
    let (runtime, _directory) = optimization_runtime();
    {
        let mut state = runtime.0.state.lock().unwrap();
        for id in ["a", "b"] {
            state.windows.insert(
                id.into(),
                TrackedWindow {
                    id: id.into(),
                    title: "initial".into(),
                    ..Default::default()
                },
            );
            Runtime::publish_change(&mut state, Some(id));
        }
    }
    let server = zbus::blocking::connection::Builder::session()
        .unwrap()
        .name(crate::tracker::SERVICE_NAME)
        .unwrap()
        .serve_at(
            crate::tracker::TRACKER_PATH,
            super::TrackerApi(runtime.clone()),
        )
        .unwrap()
        .build()
        .unwrap();
    let client = crate::tracker::TrackerClient::connect().unwrap();
    let initial = client.window_changes(u64::MAX, "").unwrap();
    assert!(initial.reset);
    assert_eq!(initial.windows.len(), 2);
    {
        let mut state = runtime.0.state.lock().unwrap();
        state.windows.get_mut("a").unwrap().title = "latest".into();
        Runtime::publish_change(&mut state, Some("a"));
        state.windows.remove("b");
        Runtime::publish_change(&mut state, Some("b"));
    }
    let delta = client
        .window_changes(initial.generation, &initial.run_id)
        .unwrap();
    assert!(!delta.reset);
    assert_eq!(delta.windows.len(), 1);
    assert_eq!(delta.windows[0].title, "latest");
    assert_eq!(delta.removed, ["b"]);
    let idle = client
        .window_changes(delta.generation, &delta.run_id)
        .unwrap();
    assert!(!idle.reset);
    assert!(idle.windows.is_empty());
    assert!(idle.removed.is_empty());
    drop(client);
    server.release_name(crate::tracker::SERVICE_NAME).unwrap();
    drop(server);

    let reads = Arc::new(AtomicUsize::new(0));
    let _legacy_server = zbus::blocking::connection::Builder::session()
        .unwrap()
        .name(crate::tracker::SERVICE_NAME)
        .unwrap()
        .serve_at(
            crate::tracker::TRACKER_PATH,
            LegacyTrackerFixture {
                runtime: runtime.clone(),
                reads: Arc::clone(&reads),
            },
        )
        .unwrap()
        .build()
        .unwrap();
    let client = crate::tracker::TrackerClient::connect().unwrap();
    let full = client.window_changes(u64::MAX, "").unwrap();
    assert!(full.reset);
    assert_eq!(full.windows, runtime.windows());
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    let idle = client
        .window_changes(full.generation, &full.run_id)
        .unwrap();
    assert!(!idle.reset);
    assert!(idle.windows.is_empty());
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    {
        let mut state = runtime.0.state.lock().unwrap();
        state.windows.get_mut("a").unwrap().title = "legacy latest".into();
        Runtime::publish_change(&mut state, Some("a"));
    }
    let full = client
        .window_changes(idle.generation, &idle.run_id)
        .unwrap();
    assert!(full.reset);
    assert_eq!(full.windows, runtime.windows());
    assert_eq!(reads.load(Ordering::Relaxed), 2);
}

#[test]
fn persistence_in_flight_retains_newer_dirty_revisions() {
    let (runtime, _directory) = optimization_runtime();
    let window = TrackedWindow {
        id: "window".into(),
        title: "Editor".into(),
        x: 10,
        ..Default::default()
    };
    {
        let mut state = runtime.0.state.lock().unwrap();
        state.windows.insert(window.id.clone(), window);
        Runtime::mark_durable(&mut state, Some("window"));
    }
    let database = runtime.0.database.lock().unwrap();
    let worker_runtime = runtime.clone();
    let worker = std::thread::spawn(move || worker_runtime.persist_current_if_due(true).unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if runtime.0.state.lock().unwrap().current_write_in_flight {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    {
        let mut state = runtime.0.state.lock().unwrap();
        let window = state.windows.get_mut("window").unwrap();
        window.x = 500;
        window.last_activated_at_ms = Some(123456);
        Runtime::mark_durable(&mut state, Some("window"));
    }
    drop(database);
    worker.join().unwrap();
    assert!(
        runtime
            .0
            .state
            .lock()
            .unwrap()
            .dirty_window_ids
            .contains_key("window")
    );
    runtime.persist_current_if_due(true).unwrap();
    let saved = runtime
        .0
        .database
        .lock()
        .unwrap()
        .current_window_entries()
        .unwrap();
    assert_eq!(saved[0].0.x, 500);
    assert_eq!(saved[0].0.last_activated_at_ms, Some(123456));
    assert!(!runtime.0.state.lock().unwrap().current_dirty);
}

#[test]
fn history_generation_tracks_manual_snapshot_creation_and_deletion() {
    let (runtime, _directory) = optimization_runtime();
    let api = super::TrackerApi(runtime.clone());
    let before = runtime.history_generation();
    let id: Result<i64, String> =
        serde_json::from_str(&api.create_snapshot("Test snapshot")).unwrap();
    let id = id.unwrap();
    assert_eq!(runtime.history_generation(), before + 1);
    let deleted: Result<(), String> = serde_json::from_str(&api.delete_snapshot(id)).unwrap();
    deleted.unwrap();
    assert_eq!(runtime.history_generation(), before + 2);
}

#[test]
fn terminal_maintenance_closures_do_not_pollute_history_or_leave_stale_specs() {
    for (use_snapshot, older_path) in [(false, true), (true, true), (false, false), (true, false)] {
        let (database, _directory) = super::super::database::test_database();
        let terminal = TrackedWindow {
            id: "terminal-being-restarted".into(),
            title: "fish - Terminal".into(),
            class: "xfce4-terminal".into(),
            pid: 42,
            ..Default::default()
        };
        let unrelated = TrackedWindow {
            id: "user-closed-editor".into(),
            title: "Editor".into(),
            class: "org.example.Editor".into(),
            ..Default::default()
        };
        let windows = [terminal.clone(), unrelated.clone()]
            .into_iter()
            .map(|window| (window.id.clone(), window))
            .collect::<HashMap<_, _>>();
        let runtime = Runtime(std::sync::Arc::new(RuntimeInner {
            lifecycle_directory: database.path().parent().unwrap().join("lifecycle"),
            database: std::sync::Mutex::new(database),
            terminal_upgrades: std::sync::Mutex::new(
                crate::tracker::terminal_upgrade::UpgradeRegistry::default(),
            ),
            state: std::sync::Mutex::new(State {
                restore_specs: windows
                    .keys()
                    .map(|id| (id.clone(), RestoreSpec::default()))
                    .collect(),
                windows,
                terminal_upgrade_windows: older_path
                    .then(|| terminal.id.clone())
                    .into_iter()
                    .collect(),
                terminal_upgrade_closed: older_path
                    .then(|| terminal.id.clone())
                    .into_iter()
                    .collect(),
                lifecycle_window_closures: (!older_path)
                    .then(|| {
                        (
                            terminal.id.clone(),
                            (terminal.pid, Instant::now() + Duration::from_secs(30)),
                        )
                    })
                    .into_iter()
                    .collect(),
                // This test must never request recovery from the user's desktop.
                checkpoint_guarded: true,
                ..Default::default()
            }),
        }));
        if use_snapshot {
            runtime.0.state.lock().unwrap().snapshot_buffer = Some(HashMap::new());
            runtime.finish_snapshot();
        } else {
            runtime.remove(&terminal.id);
            runtime.remove(&unrelated.id);
        }
        let state = runtime.0.state.lock().unwrap();
        assert!(state.windows.is_empty());
        assert!(state.terminal_upgrade_windows.is_empty());
        assert!(state.terminal_upgrade_closed.is_empty());
        assert!(state.lifecycle_window_closures.is_empty());
        assert!(state.restore_specs.is_empty());
        assert!(state.mass_disappearance.is_none());
        drop(state);
        let history = runtime.0.database.lock().unwrap().history(10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].window.id, unrelated.id);
    }
}

#[test]
fn native_lifecycle_jobs_exclude_restores_and_transient_snapshot_persistence() {
    let (database, _directory) = super::super::database::test_database();
    let runtime = Runtime(std::sync::Arc::new(RuntimeInner {
        lifecycle_directory: database.path().parent().unwrap().join("lifecycle"),
        database: std::sync::Mutex::new(database),
        terminal_upgrades: std::sync::Mutex::new(Default::default()),
        state: std::sync::Mutex::new(State {
            durable_generation: 1,
            current_dirty: true,
            recovery_dirty: true,
            ..Default::default()
        }),
    }));
    let lock = crate::lifecycle::OperationLock::acquire_in(&runtime.lifecycle_directory()).unwrap();
    assert!(runtime.claim_restore("ordinary".into()).is_err());
    runtime.write_recovery_if_due(true).unwrap();
    runtime.write_periodic_if_due(Instant::now(), 0).unwrap();
    runtime.persist_current_if_due(true).unwrap();
    assert!(runtime.0.state.lock().unwrap().current_dirty);
    assert!(runtime.0.state.lock().unwrap().recovery_dirty);
    drop(lock);
    runtime.claim_restore("ordinary".into()).unwrap();
    assert!(crate::lifecycle::OperationLock::acquire_in(&runtime.lifecycle_directory()).is_err());
    runtime.release_restore("ordinary");
    assert!(crate::lifecycle::OperationLock::acquire_in(&runtime.lifecycle_directory()).is_ok());
}

#[test]
fn terminal_maintenance_releases_the_claim_but_protects_a_late_removed_event() {
    let (database, _directory) = super::super::database::test_database();
    let retired = TrackedWindow {
        id: "retired-terminal".into(),
        class: "xfce4-terminal".into(),
        ..Default::default()
    };
    let runtime = Runtime(std::sync::Arc::new(RuntimeInner {
        lifecycle_directory: database.path().parent().unwrap().join("lifecycle"),
        database: std::sync::Mutex::new(database),
        terminal_upgrades: std::sync::Mutex::new(
            crate::tracker::terminal_upgrade::UpgradeRegistry::default(),
        ),
        state: std::sync::Mutex::new(State {
            windows: HashMap::from([(retired.id.clone(), retired.clone())]),
            terminal_upgrade_windows: HashSet::from([
                retired.id.clone(),
                "failed-and-still-open".into(),
            ]),
            terminal_upgrade_closed: HashSet::from([retired.id.clone()]),
            restore_claims: HashSet::from(["terminal-upgrade".into()]),
            checkpoint_guarded: true,
            ..Default::default()
        }),
    }));
    assert!(runtime.claim_restore("ordinary".into()).is_err());
    drop(super::TerminalUpgradeProtection(runtime.clone()));
    {
        let state = runtime.0.state.lock().unwrap();
        assert!(state.restore_claims.is_empty());
        assert_eq!(
            state.terminal_upgrade_windows,
            HashSet::from([retired.id.clone()])
        );
    }
    runtime.remove(&retired.id);
    assert!(
        runtime
            .0
            .state
            .lock()
            .unwrap()
            .terminal_upgrade_windows
            .is_empty()
    );
    assert!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .history(10)
            .unwrap()
            .is_empty()
    );
    assert!(runtime.claim_restore("ordinary".into()).is_ok());
}

#[test]
fn periodic_archives_wait_for_complete_idle_sessions_without_replacing_recovery() {
    let (mut database, _directory) = super::super::database::test_database();
    let window = TrackedWindow {
        id: "editor".into(),
        title: "Editor".into(),
        class: "org.example.Editor".into(),
        x: 400,
        y: 200,
        width: 800,
        height: 600,
        ..Default::default()
    };
    let entries = vec![(window.clone(), RestoreSpec::default())];
    let recovery = database
        .create_snapshot_with_entries(None, "recovery", "old-boot", &entries, 1)
        .unwrap();
    let runtime = Runtime(std::sync::Arc::new(RuntimeInner {
        lifecycle_directory: database.path().parent().unwrap().join("lifecycle"),
        database: std::sync::Mutex::new(database),
        terminal_upgrades: std::sync::Mutex::new(
            crate::tracker::terminal_upgrade::UpgradeRegistry::default(),
        ),
        state: std::sync::Mutex::new(State {
            windows: HashMap::from([(window.id.clone(), window.clone())]),
            restore_specs: HashMap::from([(window.id.clone(), RestoreSpec::default())]),
            boot_id: "boot".into(),
            recovery_pending: true,
            checkpoint_guarded: true,
            ..Default::default()
        }),
    }));
    let mut now = Instant::now();
    let mut timestamp = 10_000;
    let retry_ms = PERIODIC_SNAPSHOT_RETRY_DELAY.as_millis() as i64;
    runtime.write_periodic_if_due(now, timestamp).unwrap();
    assert_eq!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .snapshots()
            .unwrap()
            .len(),
        1
    );
    {
        let mut state = runtime.0.state.lock().unwrap();
        state.initial_snapshot_received = true;
        state.snapshot_buffer = Some(state.windows.clone());
    }
    now += PERIODIC_SNAPSHOT_RETRY_DELAY;
    timestamp += retry_ms;
    runtime.write_periodic_if_due(now, timestamp).unwrap();
    assert_eq!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .snapshots()
            .unwrap()
            .len(),
        1
    );
    {
        let mut state = runtime.0.state.lock().unwrap();
        state.snapshot_buffer = None;
        state.restore_claims.insert("restore-in-progress".into());
    }
    now += PERIODIC_SNAPSHOT_RETRY_DELAY;
    timestamp += retry_ms;
    runtime.write_periodic_if_due(now, timestamp).unwrap();
    assert_eq!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .snapshots()
            .unwrap()
            .len(),
        1
    );
    runtime.0.state.lock().unwrap().restore_claims.clear();
    now += PERIODIC_SNAPSHOT_RETRY_DELAY;
    timestamp += retry_ms;
    runtime.write_periodic_if_due(now, timestamp).unwrap();
    {
        let database = runtime.0.database.lock().unwrap();
        assert_eq!(database.snapshots().unwrap().len(), 2);
        assert_eq!(
            database.snapshot(recovery).unwrap().unwrap().windows,
            entries
        );
    }
    let interval = Duration::from_secs(300);
    runtime
        .write_periodic_if_due(
            now + interval - Duration::from_millis(1),
            timestamp + 300_000 - 1,
        )
        .unwrap();
    assert_eq!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .snapshots()
            .unwrap()
            .len(),
        2
    );
    runtime
        .write_periodic_if_due(now + interval, timestamp + 300_000)
        .unwrap();
    assert_eq!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .snapshots()
            .unwrap()
            .len(),
        3
    );
    runtime.0.state.lock().unwrap().windows.clear();
    runtime
        .write_periodic_if_due(now + interval * 2, timestamp + 600_000)
        .unwrap();
    assert_eq!(
        runtime
            .0
            .database
            .lock()
            .unwrap()
            .snapshots()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn mass_disappearance_requires_a_real_burst() {
    assert!(is_mass_disappearance(50, 0));
    assert!(is_mass_disappearance(50, 24));
    assert!(is_mass_disappearance(3, 0));
    assert!(!is_mass_disappearance(2, 0));
    assert!(!is_mass_disappearance(10, 6));
    assert!(!is_mass_disappearance(5, 3));
}

#[test]
fn recovery_is_offered_for_new_boots_and_interrupted_decisions() {
    assert!(should_offer_recovery(
        "boot-a", "boot-b", true, false, false, true
    ));
    assert!(should_offer_recovery(
        "boot-a", "boot-a", false, true, false, true
    ));
    assert!(should_offer_recovery(
        "boot-a", "boot-a", true, false, true, true
    ));
    assert!(!should_offer_recovery(
        "boot-a", "boot-a", true, false, false, true
    ));
    assert!(!should_offer_recovery(
        "boot-a", "boot-b", true, false, false, false
    ));
}

#[test]
fn partial_recovery_remains_available_for_retry() {
    let successful = RestoreReport {
        outcomes: vec![crate::tracker::WindowRestoreOutcome {
            status: crate::tracker::RestoreOutcomeStatus::Exact,
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(restore_report_succeeded(&successful));

    let partial = RestoreReport {
        failures: vec!["terminal did not appear".into()],
        outcomes: vec![crate::tracker::WindowRestoreOutcome {
            status: crate::tracker::RestoreOutcomeStatus::Failed,
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(!restore_report_succeeded(&partial));
}

#[test]
fn reopened_windows_use_fast_initial_reconciliation() {
    assert_eq!(
        layout_reconciliation_poll_interval(Duration::ZERO),
        Duration::from_millis(40)
    );
    assert_eq!(
        layout_reconciliation_poll_interval(Duration::from_secs(2)),
        Duration::from_millis(250)
    );
}

#[test]
fn maximized_updates_preserve_the_last_normal_geometry() {
    let previous = TrackedWindow {
        normal_geometry: Some(crate::tracker::WindowGeometry {
            x: 40,
            y: 50,
            width: 900,
            height: 700,
        }),
        ..TrackedWindow::default()
    };
    let mut maximized = TrackedWindow {
        x: 0,
        y: 0,
        width: 2_000,
        height: 1_200,
        maximized: true,
        ..TrackedWindow::default()
    };
    retain_normal_geometry(&mut maximized, Some(&previous));
    assert_eq!(maximized.normal_geometry, previous.normal_geometry);

    maximized.maximized = false;
    maximized.x = 100;
    maximized.y = 110;
    maximized.width = 1_000;
    maximized.height = 800;
    retain_normal_geometry(&mut maximized, Some(&previous));
    assert_eq!(
        maximized.normal_geometry,
        Some(crate::tracker::WindowGeometry {
            x: 100,
            y: 110,
            width: 1_000,
            height: 800,
        })
    );
}

#[test]
fn browser_passthrough_targets_only_the_launcher_reopen_action() {
    assert_eq!(
        reopen_shortcut_action_id(),
        [
            "kwin",
            "applicationlauncher-reopen-latest",
            "KWin",
            "Reopen recently closed window",
        ]
    );
}

#[test]
fn browser_passthrough_reactivates_the_saved_key_without_rebinding_it() {
    const PRIVATE: &str = "APPLICATIONLAUNCHER_REOPEN_SHORTCUT_TEST_PRIVATE";
    if std::env::var(PRIVATE).as_deref() != Ok("1") {
        let child = std::process::Command::new("dbus-run-session")
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tracker::service::tests::browser_passthrough_reactivates_the_saved_key_without_rebinding_it",
            ])
            .env(PRIVATE, "1")
            .status()
            .unwrap();
        assert!(child.success());
        return;
    }

    type Keys = Vec<(Vec<i32>,)>;
    #[derive(Debug, PartialEq)]
    enum Call {
        Inactive(Vec<String>),
        Activate(Vec<String>, Keys, u32),
    }
    struct GlobalAccel(Arc<std::sync::Mutex<Vec<Call>>>);
    #[zbus::interface(name = "org.kde.KGlobalAccel")]
    impl GlobalAccel {
        #[zbus(name = "setShortcutKeys")]
        fn set_keys(&self, action: Vec<String>, keys: Keys, flags: u32) -> Keys {
            self.0
                .lock()
                .unwrap()
                .push(Call::Activate(action, keys, flags));
            vec![(vec![0x0c00_0052],)]
        }

        #[zbus(name = "setInactive")]
        fn set_inactive(&self, action: Vec<String>) {
            self.0.lock().unwrap().push(Call::Inactive(action));
        }
    }

    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _fixture = zbus::blocking::connection::Builder::session()
        .unwrap()
        .name(super::KGLOBALACCEL_SERVICE)
        .unwrap()
        .serve_at(super::KGLOBALACCEL_PATH, GlobalAccel(calls.clone()))
        .unwrap()
        .build()
        .unwrap();
    super::set_reopen_shortcut_active(false).unwrap();
    super::set_reopen_shortcut_active(true).unwrap();
    let action: Vec<_> = reopen_shortcut_action_id()
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        *calls.lock().unwrap(),
        [
            Call::Inactive(action.clone()),
            Call::Activate(action, vec![], 2)
        ]
    );
}

#[test]
fn global_reopen_skips_unlaunchable_history_entries() {
    let unlaunchable = HistoryEntry {
        id: 2,
        window: TrackedWindow {
            title: "chatgpt".into(),
            class: "electron".into(),
            ..TrackedWindow::default()
        },
        closed_at_ms: 2,
        restore: RestoreSpec {
            app_key: "missing-electron-desktop-entry".into(),
            desktop_file: Some("missing-electron-desktop-entry".into()),
            ..RestoreSpec::default()
        },
    };
    let terminal = HistoryEntry {
        id: 1,
        window: TrackedWindow {
            title: "~ - Terminal".into(),
            class: "xfce4-terminal".into(),
            ..TrackedWindow::default()
        },
        closed_at_ms: 1,
        restore: RestoreSpec {
            app_key: "xfce4-terminal".into(),
            terminal_kind: Some("shell".into()),
            ..RestoreSpec::default()
        },
    };

    let history = [unlaunchable, terminal];
    let (candidates, stats) =
        reopenable_history_ids_with(&history, &HashSet::new(), 4, |restore| {
            (restore.app_key == "missing-electron-desktop-entry")
                .then_some(LaunchUnavailableCode::MissingDesktopEntry)
        });

    assert_eq!(candidates, [1]);
    applicationlauncher::observe! {
        assert_eq!(stats.scanned, 2);
        assert_eq!(stats.missing_desktop, 1);
        assert_eq!(stats.excluded, 0);
    }
}

#[test]
fn global_reopen_skips_in_flight_entries_and_bounds_candidates() {
    let history = (1..=8)
        .rev()
        .map(|id| HistoryEntry {
            id,
            window: TrackedWindow {
                title: format!("Window {id}"),
                class: "test-app".into(),
                ..TrackedWindow::default()
            },
            closed_at_ms: id,
            restore: RestoreSpec {
                app_key: "test-app".into(),
                ..RestoreSpec::default()
            },
        })
        .collect::<Vec<_>>();
    let excluded = HashSet::from([8, 7]);

    let (candidates, stats) = reopenable_history_ids_with(&history, &excluded, 3, |_| None);

    assert_eq!(candidates, [6, 5, 4]);
    applicationlauncher::observe! {
        assert_eq!(stats.scanned, 5);
        assert_eq!(stats.excluded, 2);
    }
}

#[test]
fn global_reopen_continues_after_immediate_launch_failures() {
    let mut attempts = Vec::new();

    let (selected, failures) = first_launched_history_report([3, 2, 1], |id| {
        attempts.push(id);
        Ok(RestoreReport {
            launched: usize::from(id == 1),
            ..RestoreReport::default()
        })
    });

    assert_eq!(attempts, [3, 2, 1]);
    assert_eq!(selected.map(|(id, _)| id), Some(1));
    applicationlauncher::observe! { assert_eq!(failures, 2); }
}

#[test]
fn successful_attention_send_rearms_identical_back_to_back_prompts() {
    let now = Instant::now();
    let mut attention = AttentionState {
        due: now,
        consecutive_failures: u8::MAX,
        signature: "action required | tree".to_string(),
    };

    record_attention_attempt(&mut attention, now, true);

    assert_eq!(attention.consecutive_failures, 0);
    assert_eq!(attention.due, now + ATTENTION_RECHECK_DELAY);
}

#[test]
fn failed_attention_sends_keep_retrying_with_capped_backoff() {
    let now = Instant::now();
    let mut attention = AttentionState {
        due: now,
        consecutive_failures: 6,
        signature: "action required | tree".to_string(),
    };

    record_attention_attempt(&mut attention, now, false);
    assert_eq!(attention.consecutive_failures, 7);
    assert_eq!(attention.due, now + Duration::from_secs(48));

    let later = now + Duration::from_secs(100);
    record_attention_attempt(&mut attention, later, false);
    assert_eq!(attention.consecutive_failures, 8);
    assert_eq!(attention.due, later + attention_retry_delay(8));
    assert_eq!(attention_retry_delay(8), Duration::from_secs(48));
}

#[test]
fn attention_queue_reconciles_from_authoritative_window_state() {
    let now = Instant::now();
    let mut windows = HashMap::new();
    windows.insert(
        "terminal".to_string(),
        TrackedWindow {
            id: "terminal".to_string(),
            title: "[ ! ] Action Required | tree - Terminal".to_string(),
            class: "xfce4-terminal".to_string(),
            ..TrackedWindow::default()
        },
    );
    let mut attention = HashMap::new();

    reconcile_attention_states(&windows, &mut attention, now);

    let pending = attention.get("terminal").unwrap();
    assert_eq!(pending.consecutive_failures, 0);
    assert_eq!(pending.due, now + ATTENTION_RECHECK_DELAY);

    windows.get_mut("terminal").unwrap().title = "tree - Terminal".to_string();
    reconcile_attention_states(&windows, &mut attention, now);
    assert!(attention.is_empty());
}

#[test]
fn attention_animation_does_not_change_terminal_title_identity() {
    assert_eq!(
        normalized_terminal_title("[ ! ] Action Required | wordelites - Terminal"),
        normalized_terminal_title("[ . ] Action Required | wordelites - Terminal")
    );
}

#[test]
fn discovers_shared_and_per_process_terminal_services() {
    assert_eq!(
        terminal_dbus_service_names(vec![
            ":1.2".to_string(),
            "org.xfce.Terminal5.Instance.iabc".to_string(),
            "org.xfce.Terminal5".to_string(),
            "org.example.Other".to_string(),
        ]),
        vec![
            "org.xfce.Terminal5".to_string(),
            "org.xfce.Terminal5.Instance.iabc".to_string(),
        ]
    );
}

#[test]
fn tracker_generation_ignores_storage_timestamps_but_detects_window_changes() {
    let previous = TrackedWindow {
        id: "window".into(),
        title: "first".into(),
        class: "example".into(),
        opened_at_ms: 10,
        updated_at_ms: 20,
        ..TrackedWindow::default()
    };
    let mut incoming = previous.clone();
    incoming.updated_at_ms = 30;

    assert!(!tracked_window_state_changed(&previous, &incoming));
    incoming.title = "second".into();
    assert!(tracked_window_state_changed(&previous, &incoming));
}

#[test]
fn compact_chromium_extension_helpers_are_not_session_windows() {
    let window = TrackedWindow {
        id: "extension-popup".into(),
        title: "transparency".into(),
        class: "chrome-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-Default".into(),
        desktop_file_name: "chrome-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-Default".into(),
        width: 150,
        height: 478,
        ..TrackedWindow::default()
    };

    assert!(!is_history_worthy(&window));
}
