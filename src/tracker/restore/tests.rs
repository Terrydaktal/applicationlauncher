#[test]
fn bulk_layout_uses_one_settle_wait_for_83_windows() {
    use std::cell::RefCell;
    use std::os::unix::process::ExitStatusExt;

    let layouts = (0..83)
        .map(|index| {
            (
                index,
                vec![
                    vec![format!("resize:{index}")],
                    vec![format!("move:{index}")],
                ],
            )
        })
        .collect::<Vec<_>>();
    let events = RefCell::new(Vec::new());
    let errors = run_layout_batch(
        &layouts,
        |args| {
            assert!(args.len() <= 16);
            events.borrow_mut().push(args.to_vec());
            Ok(ExitStatus::from_raw(0))
        },
        || events.borrow_mut().push(vec!["settle".into()]),
    );

    assert!(errors.is_empty());
    let events = events.into_inner();
    assert_eq!(events.len(), 13); // Six scripts per phase and one settle.
    assert_eq!(events[6], ["settle"]);
    assert_eq!(
        events[..6].concat(),
        (0..83).map(|id| format!("resize:{id}")).collect::<Vec<_>>()
    );
    assert_eq!(
        events[7..].concat(),
        (0..83).map(|id| format!("move:{id}")).collect::<Vec<_>>()
    );
}

#[test]
fn failed_layout_script_does_not_skip_other_windows() {
    use std::os::unix::process::ExitStatusExt;

    let layouts = [
        (
            0,
            vec![vec!["resize:gone".into()], vec!["move:gone".into()]],
        ),
        (
            1,
            vec![vec!["resize:live".into()], vec!["move:live".into()]],
        ),
    ];
    let mut moves = Vec::new();
    let errors = run_layout_batch(
        &layouts,
        |args| {
            if args.contains(&"resize:gone".to_owned()) {
                return Ok(ExitStatus::from_raw(1 << 8));
            }
            moves.extend(args.iter().filter(|arg| arg.starts_with("move:")).cloned());
            Ok(ExitStatus::from_raw(0))
        },
        || {},
    );

    assert_eq!(moves, ["move:live"]);
    assert_eq!(errors.len(), 1);
    assert!(errors[&0].contains("Layout phase 1"));
}

#[test]
fn verified_agent_requires_the_same_conversation_even_with_an_identical_title() {
    let window = TrackedWindow {
        id: "one".into(),
        title: "codex - same project - Terminal".into(),
        class: "xfce4-terminal".into(),
        ..Default::default()
    };
    let wanted = RestoreSpec {
        cwd: Some("/old-path".into()),
        terminal_kind: Some("codex".into()),
        agent: Some(super::super::SavedAgent::Codex {
            id: "12345678-1234-1234-1234-123456789abc".into(),
            recorded_cwd: None,
        }),
        ..Default::default()
    };
    let mut current = wanted.clone();
    current.agent = Some(super::super::SavedAgent::Codex {
        id: "12345678-1234-1234-1234-987654321abc".into(),
        recorded_cwd: None,
    });
    assert!(window_match_score(&window, &wanted, &window, &current, false).is_none());
    current.agent.clone_from(&wanted.agent);
    current.cwd = Some("/new-path".into());
    assert!(window_match_score(&window, &wanted, &window, &current, false).is_some());
}

#[test]
fn pi_restore_only_accepts_a_matching_project_file_and_allowlisted_options() {
    let directory = std::env::temp_dir().join(format!("al-pi-restore-file-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let cwd = directory.as_path();
    let sessions = cwd.join(".pi/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let id = "12345678-1234-1234-1234-123456789abc";
    let path = sessions.join("with spaces.jsonl");
    std::fs::write(&path, format!("{{\"type\":\"session\",\"id\":\"{id}\"}}\n")).unwrap();
    assert!(pi_session_file_matches(&path, cwd, id));
    assert!(!pi_session_file_matches(&path, cwd, ""));
    let link = sessions.join("symlink.jsonl");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(!pi_session_file_matches(&link, cwd, id));
    let mut options = ["--reuse-existing", "--no-install", "--thinking", "xhigh"]
        .map(String::from)
        .to_vec();
    assert!(valid_pi_options(&options));
    options.extend(["--session".into(), "last".into()]);
    assert!(!valid_pi_options(&options));
    std::fs::remove_dir_all(directory).unwrap();
}

use super::*;

#[test]
fn terminal_upgrade_replay_rejects_unknown_programs_missing_exact_ids_and_ambiguous_active_tabs() {
    let tab = super::super::TerminalTabRestore {
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        kind: "unsupported; touch /somewhere".into(),
        active: true,
        ..Default::default()
    };
    assert!(
        terminal_tab_arguments(&[tab.clone()])
            .unwrap_err()
            .contains("Unsupported")
    );
    assert!(terminal_tab_arguments(&[]).is_err());
    assert!(terminal_tab_arguments(&[tab.clone(), tab.clone()]).is_err());
    let mut inactive = tab.clone();
    inactive.active = false;
    assert!(terminal_tab_arguments(&[inactive]).is_err());
    assert!(!valid_session_id("--last"));
    assert!(!valid_session_id(
        "12345678-1234-5678-9abc-123456789abc;touch x"
    ));
    assert!(valid_session_id("12345678-1234-5678-9abc-123456789abc"));
}

#[test]
fn terminal_upgrade_multitab_arguments_force_a_new_server_and_preserve_tab_order_and_active_tab() {
    let cwd = std::env::temp_dir().to_string_lossy().into_owned();
    let tabs = vec![
        super::super::TerminalTabRestore {
            cwd: cwd.clone(),
            kind: "bash".into(),
            active: false,
            ..Default::default()
        },
        super::super::TerminalTabRestore {
            cwd,
            kind: "bash".into(),
            active: true,
            ..Default::default()
        },
    ];
    let arguments = terminal_tab_arguments(&tabs)
        .unwrap()
        .0
        .into_iter()
        .map(|argument| argument.into_string().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(&arguments[..2], ["--disable-server", "--window"]);
    assert_eq!(
        arguments
            .iter()
            .filter(|argument| *argument == "--tab")
            .count(),
        1
    );
    assert_eq!(
        arguments
            .iter()
            .filter(|argument| *argument == "--active-tab")
            .count(),
        1
    );
    let separator = arguments
        .iter()
        .position(|argument| argument == "--tab")
        .unwrap();
    let active = arguments
        .iter()
        .position(|argument| argument == "--active-tab")
        .unwrap();
    assert!(active > separator);
    assert_eq!(
        arguments
            .iter()
            .filter(|argument| *argument == "'bash' '-l'")
            .count(),
        2
    );
}

fn tracked_window(id: &str, title: &str, app: &str) -> TrackedWindow {
    TrackedWindow {
        id: id.into(),
        title: title.into(),
        class: app.into(),
        desktop_file_name: app.into(),
        x: 100,
        y: 80,
        width: 400,
        height: 300,
        output: "DP-1".into(),
        ..Default::default()
    }
}

#[test]
fn legacy_snapshot_windows_receive_safe_restore_defaults() {
    let window: TrackedWindow = serde_json::from_value(serde_json::json!({
        "id": "legacy",
        "title": "Legacy",
        "class": "legacy-app",
        "x": 10,
        "y": 20,
        "width": 800,
        "height": 600,
        "output": "DP-1"
    }))
    .unwrap();

    assert!(window.normal_geometry.is_none());
    assert!(window.output_geometry.is_none());
    assert!(window.activities.is_empty());
    assert!(!window.keep_above);
    assert!(!window.maximized_horizontally);
}

#[test]
fn reopened_window_is_activated_and_raised() {
    assert_eq!(
        activation_args("{window-id}"),
        [
            "windowactivate",
            "{window-id}",
            "windowraise",
            "{window-id}"
        ]
    );
}

#[test]
fn matching_prefers_stable_titles_over_candidate_order() {
    let specs = vec![
        (
            tracked_window("saved-a", "Document A", "org.example.Editor"),
            RestoreSpec::default(),
        ),
        (
            tracked_window("saved-b", "Document B", "org.example.Editor"),
            RestoreSpec::default(),
        ),
    ];
    let current = vec![
        tracked_window("current-b", "Document B", "org.example.Editor"),
        tracked_window("current-a", "Document A", "org.example.Editor"),
    ];
    let assignments = assign_windows(&specs, &current, &HashSet::new(), |_| false, |_, _| true)
        .into_iter()
        .map(|assignment| (assignment.pending_index, assignment.window_id))
        .collect::<HashMap<_, _>>();

    assert_eq!(assignments.get(&0).map(String::as_str), Some("current-a"));
    assert_eq!(assignments.get(&1).map(String::as_str), Some("current-b"));
}

#[test]
fn transient_title_frames_do_not_change_window_identity() {
    let wanted = tracked_window("saved", "codex - ~/Dev/app - Terminal", "xfce4-terminal");
    let current = tracked_window(
        "current",
        "codex - [ ! ] Action Required - ⣴ ~/Dev/app - Terminal",
        "xfce4-terminal",
    );

    assert_eq!(
        stable_window_title(&wanted.title),
        stable_window_title(&current.title)
    );
}

#[test]
fn launched_window_matching_excludes_the_prelaunch_baseline() {
    let wanted = tracked_window("saved", "Editor", "org.example.Editor");
    let pending = vec![PendingRestore {
        wanted: wanted.clone(),
        restore: RestoreSpec::default(),
        outcome_index: 0,
        expected_window_id: None,
        launched_terminal_pid: None,
        launched: true,
        allow_recreated_tmux: false,
        partial_note: None,
    }];
    let old = tracked_window("old", "Editor", "org.example.Editor");
    let new = tracked_window("new", "Editor", "org.example.Editor");
    let assignments = assign_pending_windows(
        &pending,
        &[old, new],
        &HashSet::from(["old".to_string()]),
        &HashSet::new(),
    );

    assert_eq!(assignments.len(), 1);
    assert_eq!(assignments[0].window_id, "new");
}

#[test]
fn simultaneous_restores_only_match_their_own_terminal() {
    let make = |id, pid| TrackedWindow {
        pid,
        ..tracked_window(id, "Same terminal title", "xfce4-terminal")
    };
    let pending = PendingRestore {
        wanted: make("saved", 0),
        restore: RestoreSpec::default(),
        outcome_index: 0,
        expected_window_id: None,
        launched_terminal_pid: Some(42),
        launched: true,
        allow_recreated_tmux: false,
        partial_note: None,
    };
    let other = make("a-other-restore", 41);
    let this = make("b-this-restore", 42);
    let assignments =
        assign_pending_windows(&[pending], &[other, this], &HashSet::new(), &HashSet::new());
    assert_eq!(assignments.len(), 1);
    assert_eq!(assignments[0].window_id, "b-this-restore");
}

#[test]
fn output_translation_preserves_relative_placement() {
    let mut wanted = tracked_window("saved", "Editor", "org.example.Editor");
    wanted.output_geometry = Some(OutputGeometry {
        name: "DP-1".into(),
        x: 0,
        y: 0,
        width: 1_000,
        height: 800,
        scale_milli: 1_000,
    });
    let target = layout_target(
        &wanted,
        &[OutputGeometry {
            name: "DP-1".into(),
            x: 2_000,
            y: 100,
            width: 2_000,
            height: 1_600,
            scale_milli: 1_000,
        }],
    );

    assert_eq!(
        target.geometry,
        Some(WindowGeometry {
            x: 2_267,
            y: 308,
            width: 400,
            height: 300,
        })
    );
    assert!(target.adjustment.is_some());
}

#[test]
fn output_parser_uses_logical_dimensions_and_primary_order() {
    let document = serde_json::json!({
        "outputs": [
            {"name": "secondary", "enabled": true, "priority": 2, "scale": 1.0, "pos": {"x": 1000, "y": 0}, "size": {"width": 1000, "height": 800}},
            {"name": "primary", "enabled": true, "priority": 1, "scale": 2.0, "pos": {"x": 0, "y": 0}, "size": {"width": 2000, "height": 1600}},
            {"name": "disabled", "enabled": false, "priority": 0, "scale": 1.0, "pos": {"x": 0, "y": 0}, "size": {"width": 1, "height": 1}}
        ]
    });

    let outputs = parse_output_geometries(&document);
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].name, "primary");
    assert_eq!((outputs[0].width, outputs[0].height), (1_000, 800));
    assert_eq!(outputs[0].scale_milli, 2_000);
}

#[test]
fn layout_splits_resize_and_move_to_preserve_the_requested_size() {
    let mut wanted = tracked_window("saved", "Editor", "org.example.Editor");
    wanted.maximized = true;
    wanted.keep_above = true;
    let target = LayoutTarget {
        geometry: Some(WindowGeometry {
            x: 10,
            y: 20,
            width: 800,
            height: 600,
        }),
        output_name: Some("DP-1".into()),
        adjustment: None,
    };
    let batches = layout_command_batches("window", &wanted, &target);
    assert_eq!(batches.len(), 2);
    let resize_args = &batches[0];
    let move_args = &batches[1];
    let clear_index = resize_args
        .windows(2)
        .position(|pair| pair == ["--remove", "maximized"])
        .unwrap();
    let size_index = resize_args
        .iter()
        .position(|argument| argument == "windowsize")
        .unwrap();
    let add_index = move_args
        .windows(2)
        .position(|pair| pair == ["--add", "maximized_horz"])
        .unwrap();

    assert!(clear_index < size_index);
    assert!(
        resize_args
            .windows(2)
            .any(|pair| pair == ["--add", "above"])
    );
    assert!(move_args.iter().any(|argument| argument == "windowmove"));
    assert!(add_index > 0);
    assert!(!resize_args.iter().any(|argument| argument == "windowmove"));
}

#[test]
fn minimized_layout_never_exposes_the_window_between_resize_and_move() {
    let mut wanted = tracked_window("saved", "Terminal", "xfce4-terminal");
    wanted.minimized = true;
    let target = LayoutTarget {
        geometry: Some(WindowGeometry {
            x: 120,
            y: 240,
            width: 1000,
            height: 700,
        }),
        output_name: None,
        adjustment: None,
    };
    let batches = layout_command_batches("replacement", &wanted, &target);
    assert!(
        batches[0]
            .windows(2)
            .any(|pair| pair == ["--add", "minimized"])
    );
    assert!(batches.iter().all(|batch| {
        !batch
            .windows(2)
            .any(|pair| pair == ["--remove", "minimized"])
    }));
    assert!(batches[0].iter().any(|arg| arg == "windowsize"));
    assert!(batches[1].iter().any(|arg| arg == "windowmove"));
    wanted.minimized = false;
    assert!(
        layout_command_batches("replacement", &wanted, &target)[0]
            .windows(2)
            .any(|pair| pair == ["--remove", "minimized"])
    );
}

#[test]
fn maximized_restore_verifies_the_saved_normal_geometry() {
    let geometry = WindowGeometry {
        x: 10,
        y: 20,
        width: 800,
        height: 600,
    };
    let mut wanted = tracked_window("saved", "Editor", "org.example.Editor");
    wanted.maximized = true;
    wanted.normal_geometry = Some(geometry);
    let mut current = wanted.clone();
    current.id = "current".into();
    current.x = 0;
    current.y = 0;
    current.width = 1_920;
    current.height = 1_080;
    current.normal_geometry = Some(geometry);
    let target = LayoutTarget {
        geometry: Some(geometry),
        output_name: Some("DP-1".into()),
        adjustment: None,
    };

    assert_eq!(verify_layout(&current, &wanted, &target), Ok(()));
    current.normal_geometry = None;
    assert!(
        verify_layout(&current, &wanted, &target)
            .unwrap_err()
            .contains("normal geometry was unavailable")
    );
}

#[test]
fn restore_requires_output_and_all_desktops_metadata_to_match() {
    let mut wanted = tracked_window("saved", "Editor", "org.example.Editor");
    wanted.on_all_desktops = true;
    let mut current = wanted.clone();
    current.id = "current".into();
    current.on_all_desktops = false;
    current.output.clear();
    let target = LayoutTarget {
        geometry: Some(WindowGeometry {
            x: wanted.x,
            y: wanted.y,
            width: wanted.width,
            height: wanted.height,
        }),
        output_name: Some("DP-1".into()),
        adjustment: None,
    };

    let mismatch = verify_layout(&current, &wanted, &target).unwrap_err();
    assert!(mismatch.contains("all-desktops state expected true"));
    assert!(mismatch.contains("KWin output metadata was unavailable"));
}

#[test]
fn stacking_replays_bottom_to_top_and_reactivates_the_saved_window() {
    let mut top = tracked_window("top", "Top", "org.example.Editor");
    top.stacking_order = 20;
    top.active = true;
    let mut bottom = tracked_window("bottom", "Bottom", "org.example.Editor");
    bottom.stacking_order = 10;
    let args = stacking_args(&[
        (top, "current-top".into()),
        (bottom, "current-bottom".into()),
    ]);

    assert_eq!(
        args,
        [
            "windowraise",
            "current-bottom",
            "windowraise",
            "current-top",
            "windowactivate",
            "current-top",
            "windowraise",
            "current-top",
        ]
    );
}

#[test]
fn resolves_desktop_ids_that_already_end_in_desktop() {
    let root = std::env::temp_dir().join(format!(
        "applicationlauncher-desktop-id-{}",
        std::process::id()
    ));
    let applications = root.join("applications");
    std::fs::create_dir_all(&applications).unwrap();
    std::fs::write(
        applications.join("org.telegram.desktop.desktop"),
        "[Desktop Entry]\nName=Telegram\n",
    )
    .unwrap();
    let restore = RestoreSpec {
        app_key: "org.telegram".into(),
        desktop_file: Some("org.telegram.desktop".into()),
        ..Default::default()
    };

    assert_eq!(
        resolve_desktop_file_in(&restore, std::slice::from_ref(&root)).unwrap(),
        applications.join("org.telegram.desktop.desktop")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resolves_absolute_and_flatpak_desktop_entries() {
    let root = std::env::temp_dir().join(format!(
        "applicationlauncher-desktop-paths-{}",
        std::process::id()
    ));
    let direct = root.join("direct.desktop");
    let flatpak = root.join("flatpak/exports/share/applications");
    std::fs::create_dir_all(&flatpak).unwrap();
    std::fs::write(&direct, "[Desktop Entry]\nName=Direct\n").unwrap();
    std::fs::write(
        flatpak.join("org.example.Flatpak.desktop"),
        "[Desktop Entry]\nName=Flatpak\n",
    )
    .unwrap();

    let direct_restore = RestoreSpec {
        app_key: "direct".into(),
        desktop_file: Some(direct.display().to_string()),
        ..RestoreSpec::default()
    };
    assert_eq!(
        resolve_desktop_file_in(&direct_restore, &[]).unwrap(),
        direct
    );

    let flatpak_restore = RestoreSpec {
        app_key: "org.example.Flatpak".into(),
        desktop_file: Some("org.example.Flatpak".into()),
        ..RestoreSpec::default()
    };
    assert_eq!(
        resolve_desktop_file_in(&flatpak_restore, &[root.join("flatpak/exports/share")]).unwrap(),
        flatpak.join("org.example.Flatpak.desktop")
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn terminal_restore_kinds_are_explicit_and_unknown_kinds_are_rejected() {
    for kind in ["shell", "codex", "agy", "pi"] {
        assert_eq!(
            saved_application(kind, Path::new("/"), None, None, &[]).unwrap(),
            None
        );
    }
    assert_eq!(
        saved_application("unknown", Path::new("/"), None, None, &[])
            .unwrap_err()
            .code,
        LaunchUnavailableCode::UnsupportedTerminalKind
    );
}

#[test]
fn legacy_shell_snapshot_uses_its_codex_executable_identity() {
    let restore = RestoreSpec {
        terminal_kind: Some("shell".into()),
        executable: Some("/opt/codex/codex-code-mode-host".into()),
        ..Default::default()
    };

    assert_eq!(effective_terminal_kind(&restore), Some("codex"));
}

fn tmux_restore(id: &str) -> RestoreSpec {
    RestoreSpec {
        terminal_kind: Some("tmux".into()),
        executable: Some("/usr/bin/tmux".into()),
        cwd: Some("/project".into()),
        tmux_session: Some(super::super::TmuxSession {
            socket_path: "/tmp/tmux-test/default".into(),
            server_pid: 800,
            session_id: id.into(),
            session_name: "qwen".into(),
            created_at: 123,
        }),
        ..Default::default()
    }
}

#[test]
fn old_tmux_shell_records_are_unavailable_instead_of_launching_blank_fish() {
    let restore = RestoreSpec {
        terminal_kind: Some("shell".into()),
        executable: Some("/usr/bin/tmux (deleted)".into()),
        ..Default::default()
    };
    assert_eq!(effective_terminal_kind(&restore), Some("tmux"));
    assert_eq!(
        unavailable_reason(&restore),
        Some(LaunchUnavailableCode::MissingTmuxSession)
    );
}

#[test]
fn tmux_sessions_do_not_match_other_sessions_or_ordinary_shells_with_same_title() {
    let window = tracked_window("saved", "Terminal", "xfce4-terminal");
    let saved = tmux_restore("$1");
    let mut current = saved.clone();
    assert!(window_match_score(&window, &saved, &window, &current, false).is_some());
    current.tmux_session.as_mut().unwrap().session_id = "$2".into();
    assert!(window_match_score(&window, &saved, &window, &current, false).is_none());
    current = RestoreSpec {
        terminal_kind: Some("shell".into()),
        ..Default::default()
    };
    assert!(window_match_score(&window, &saved, &window, &current, false).is_none());
    assert!(window_match_score(&window, &current, &window, &saved, false).is_none());
}

#[test]
fn renamed_tmux_session_can_match_even_if_client_start_directory_changed() {
    let saved_window = tracked_window("saved", "Old title", "xfce4-terminal");
    let current_window = tracked_window("current", "New title", "xfce4-terminal");
    let saved = tmux_restore("$1");
    let mut current = saved.clone();
    current.cwd = Some("/other-directory".into());
    current.tmux_session.as_mut().unwrap().session_name = "new name".into();
    assert!(window_match_score(&saved_window, &saved, &current_window, &current, false).is_some());
}

#[test]
fn recreated_tmux_window_matches_only_after_launch_and_never_by_title_alone() {
    let saved_window = tracked_window("saved", "Terminal", "xfce4-terminal");
    let current_window = tracked_window("current", "codex - Terminal", "xfce4-terminal");
    let saved = tmux_restore("$7");
    let mut current = saved.clone();
    let session = current.tmux_session.as_mut().unwrap();
    session.server_pid = 900;
    session.session_id = "$0".into();
    session.created_at = 456;
    assert!(window_match_score(&saved_window, &saved, &current_window, &current, false).is_none());
    assert!(window_match_score(&saved_window, &saved, &current_window, &current, true).is_some());
    current.tmux_session.as_mut().unwrap().session_name = "other".into();
    assert!(window_match_score(&saved_window, &saved, &current_window, &current, true).is_none());
    current.tmux_session = None;
    assert!(window_match_score(&saved_window, &saved, &current_window, &current, true).is_none());
}

#[test]
fn tmux_terminal_passes_saved_values_as_arguments_not_shell_source() {
    let arguments = tmux_terminal_arguments(vec!["-S".into(), "/tmp/a'; touch /tmp/bad; #".into()]);
    assert_eq!(
        arguments[3],
        "set -e TMUX; set -e TMUX_PANE; status job-control full; command tmux $argv; exec fish -l"
    );
    assert_eq!(arguments[4], "--");
    assert_eq!(arguments[6], "/tmp/a'; touch /tmp/bad; #");
}

#[test]
fn exact_codex_restore_uses_the_verified_directory_instead_of_saved_argument_values() {
    let cwd = Path::new("/verified directory");
    let saved = ["--no-daemon", "--cd", "/wrong-directory", "--cd=/also-wrong"].map(String::from);
    let id = "12345678-1234-1234-1234-123456789abc";
    let options = exact_codex_options(&saved, cwd).unwrap();
    assert_eq!(
        crate::lifecycle::recipe::agent_resume_argv("codex", id, &options).unwrap(),
        ["codex", "resume", id, "--no-daemon", "--cd", "/verified directory"]
    );
    assert!(exact_codex_options(&[], cwd).unwrap().is_empty());
}

#[test]
fn remote_codex_restore_replays_only_the_saved_bypass_option() {
    let saved = super::super::codex_restore_arguments(&[
        "codex".into(),
        "--dangerously-bypass-approvals-and-sandbox".into(),
    ]);
    assert_eq!(
        remote_command_arguments("codex", &saved),
        [
            "codex",
            "resume",
            "--last",
            "--dangerously-bypass-approvals-and-sandbox",
        ]
    );
    for arguments in [
        vec![],
        vec!["--yolo; arbitrary-command".into()],
        vec!["--config=arbitrary".into()],
    ] {
        assert_eq!(
            remote_command_arguments("codex", &arguments),
            ["codex", "resume", "--last"]
        );
    }
    assert_eq!(
        remote_command_arguments("shell", &saved),
        Vec::<&str>::new()
    );
}

#[test]
fn legacy_multi_tab_restore_opens_a_shell_in_each_unverified_agent_tab() {
    let tabs = ["agy", "codex", "pi"]
        .into_iter()
        .enumerate()
        .map(|(index, kind)| super::super::TerminalTabRestore {
            kind: kind.into(),
            cwd: "/".into(),
            active: index == 0,
            codex_session_id: Some("--last".into()),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let (argv, missing) = terminal_tab_arguments(&tabs).unwrap();
    assert_eq!(missing, 3);
    assert_eq!(argv.iter().filter(|arg| *arg == "'fish' '-l'").count(), 3);
}

#[test]
fn remote_nvtop_cannot_match_a_local_nvtop_window() {
    let wanted = tracked_window("saved", "nvtop - Terminal", "xfce4-terminal");
    let current = tracked_window("current", "nvtop - Terminal", "xfce4-terminal");
    let remote = RestoreSpec {
        terminal_kind: Some("nvtop".into()),
        executable: Some("/usr/bin/ssh".into()),
        ssh_arguments: Some(vec!["lewis@example.test".into()]),
        ..Default::default()
    };
    let local = RestoreSpec {
        terminal_kind: Some("nvtop".into()),
        executable: Some("/usr/bin/nvtop".into()),
        ..Default::default()
    };

    assert!(window_match_score(&wanted, &remote, &current, &local, false).is_none());
}

#[test]
fn old_ssh_snapshots_are_not_silently_launched_locally() {
    let restore = RestoreSpec {
        terminal_kind: Some("nvtop".into()),
        executable: Some("/usr/bin/ssh".into()),
        ..Default::default()
    };

    assert_eq!(
        unavailable_reason(&restore),
        Some(LaunchUnavailableCode::MissingSshArguments)
    );
}

#[test]
fn ssh_restore_appends_the_detected_remote_program() {
    let restore = RestoreSpec {
        terminal_kind: Some("nvtop".into()),
        cwd: Some("~".into()),
        ssh_arguments: Some(vec!["lewis@example.test".into()]),
        ..Default::default()
    };

    let arguments = ssh_terminal_launch_plan("nvtop", &restore)
        .unwrap()
        .arguments;
    assert!(
        arguments
            .windows(2)
            .any(|pair| pair == [OsString::from("--execute"), OsString::from("ssh")])
    );
    assert_eq!(arguments.last(), Some(&OsString::from("nvtop")));
}

#[test]
fn saved_named_programs_run_the_shared_startup_helper() {
    let cwd = std::env::temp_dir().join(format!("launcher-startup-{}", std::process::id()));
    std::fs::create_dir(&cwd).unwrap();
    let argv = ["/usr/bin/printf", "%s", "$literal 'data' \\\\ path"].map(String::from);
    for kind in ["agy", "htop", "nvtop"] {
        let command = saved_program_command(kind, &argv);
        let output = Command::new(&command[0])
            .args(&command[1..])
            .current_dir(&cwd)
            .env("HOME", &cwd)
            .env("XDG_CONFIG_HOME", cwd.join("config"))
            .env("XDG_DATA_HOME", cwd.join("data"))
            .env("XDG_CACHE_HOME", cwd.join("cache"))
            .env("TERM", "dumb")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains(&format!("\x1b]2;{kind} ~\x07{}", argv[2]))
        );
    }
    std::fs::remove_dir_all(cwd).unwrap();
}

#[test]
fn absent_desktop_entries_have_a_stable_unavailable_reason() {
    let restore = RestoreSpec {
        app_key: "definitely-missing-applicationlauncher-test-entry".into(),
        ..RestoreSpec::default()
    };

    assert_eq!(
        resolve_desktop_file_in(&restore, &[]).unwrap_err().code,
        LaunchUnavailableCode::MissingDesktopEntry
    );
}

#[test]
fn hidden_and_non_application_desktop_entries_are_not_reopenable() {
    let root = std::env::temp_dir().join(format!(
        "applicationlauncher-hidden-desktop-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let visible = root.join("visible.desktop");
    let hidden = root.join("hidden.desktop");
    let link = root.join("link.desktop");
    let missing_try_exec = root.join("missing-try-exec.desktop");
    std::fs::write(
        &visible,
        "[Desktop Entry]\nType=Application\nExec=example\n",
    )
    .unwrap();
    std::fs::write(
        &hidden,
        "[Desktop Entry]\nType=Application\nExec=example\nNoDisplay=true\n",
    )
    .unwrap();
    std::fs::write(
        &link,
        "[Desktop Entry]\nType=Link\nURL=https://example.com\n",
    )
    .unwrap();
    std::fs::write(
        &missing_try_exec,
        "[Desktop Entry]\nType=Application\nExec=example\nTryExec=/definitely/missing/applicationlauncher-test\n",
    )
    .unwrap();

    assert!(validate_desktop_file(&visible).is_ok());
    for path in [&hidden, &link] {
        assert_eq!(
            validate_desktop_file(path).unwrap_err().code,
            LaunchUnavailableCode::NonLaunchableDesktopEntry
        );
    }
    assert_eq!(
        validate_desktop_file(&missing_try_exec).unwrap_err().code,
        LaunchUnavailableCode::MissingExecutable
    );

    std::fs::remove_dir_all(root).unwrap();
}
use super::layout::{activation_args, parse_output_geometries, run_layout_batch, stacking_args};
use super::matching::{stable_window_title, window_match_score};
