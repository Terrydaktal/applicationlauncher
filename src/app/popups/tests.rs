use super::*;
use crate::windows::versions::PackageVersionSource;

fn app(path: &str) -> InfoTarget {
    InfoTarget::App(AppInfoPopup::new(AppInfo {
        name: "Same display name".into(),
        exec: "test-app".into(),
        desktop_file_path: path.into(),
        icon_path: None,
        comment: None,
        is_settings_module: false,
    }))
}

pub(super) fn desktop_process(pid: i32, name: &str) -> ProcessInfoNode {
    ProcessInfoNode {
        identity: ProcessIdentity {
            pid,
            start_ticks: 42,
        },
        parent_pid: 1,
        depth: 1,
        name: name.into(),
        script_name: None,
        header: name.into(),
        executable: Some(format!("/not-accessed/{name}").into()),
        executable_identity: Some((1, 2)),
        executable_error: None,
        cwd: None,
        cwd_error: None,
        raw_argv0: None,
        command_line: None,
    }
}

#[test]
fn chrome_children_receive_the_owner_desktop_only_as_an_unverified_candidate() {
    let InfoTarget::Window(mut popup) = window("chrome-window") else {
        unreachable!()
    };
    popup.window.pid = Some(10);
    popup.window.desktop_file_name = Some("google-chrome-fast".into());
    popup.window.title = "A tab title, not an application name".into();
    popup.window.icon_path = Some("/window-only.png".into());
    let apps = [AppInfo {
        name: "Google Chrome".into(),
        exec: "/not-accessed/google-chrome-fast %U".into(),
        desktop_file_path: "/not-accessed/google-chrome-fast.desktop".into(),
        icon_path: Some("/desktop/chrome.png".into()),
        comment: Some("Web browser".into()),
        is_settings_module: false,
    }];
    let owner = desktop_process(10, "chrome");
    let child = desktop_process(11, "chrome");
    let helper = desktop_process(12, "chrome_crashpad_handler");
    assert_eq!(
        process_desktop_candidate(&apps, &popup.window, &owner),
        Some((&apps[0], true))
    );
    for node in [&child, &helper] {
        assert_eq!(
            process_desktop_candidate(&apps, &popup.window, node),
            Some((&apps[0], false))
        );
        let rows = process_info_rows(&popup.window, node, Vec::new());
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row.label.as_str(), "Raw window title" | "Geometry"))
        );
    }
    let launch = crate::windows::versions::ApplicationLaunch {
        desktop_entry: Some(apps[0].clone()),
        desktop_exists: Some(true),
        published_target_verified: true,
        ..Default::default()
    };
    let rows = App::process_desktop_rows(Some(&launch), false);
    for (label, value) in [
        ("Name", "Google Chrome"),
        ("Comment", "Web browser"),
        ("Icon path", "/desktop/chrome.png"),
    ] {
        assert!(
            rows.iter()
                .any(|row| row.label == label && row.value == value)
        );
    }
    let mut no_icon = launch;
    no_icon.desktop_entry.as_mut().unwrap().icon_path = None;
    assert!(
        App::process_desktop_rows(Some(&no_icon), false)
            .iter()
            .any(|row| row.label == "Icon path" && row.value == "-")
    );
}

#[test]
fn ambiguous_desktop_names_or_commands_never_select_the_first_candidate() {
    let InfoTarget::Window(mut popup) = window("ambiguous-window") else {
        unreachable!()
    };
    popup.window.pid = Some(10);
    popup.window.desktop_file_name = Some("browser".into());
    let apps = ["/one/browser.desktop", "/two/browser.desktop"].map(|path| AppInfo {
        name: "Browser".into(),
        exec: "/not-accessed/google-chrome-fast".into(),
        desktop_file_path: path.into(),
        icon_path: None,
        comment: None,
        is_settings_module: false,
    });
    for pid in [10, 11] {
        assert!(
            process_desktop_candidate(&apps, &popup.window, &desktop_process(pid, "chrome"))
                .is_none()
        );
    }
    popup.window.desktop_file_name = None;
    assert!(
        process_desktop_candidate(
            &apps,
            &popup.window,
            &desktop_process(11, "google-chrome-fast")
        )
        .is_none()
    );
    popup.window.class = "Browser".into();
    assert!(window_desktop_candidate(&apps, &popup.window).is_none());
}

#[test]
fn app_progs_lookup_publishes_once_without_restarting_on_later_frames() {
    let InfoTarget::App(mut popup) = app("/test/progs.desktop") else {
        unreachable!();
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    popup.receiver = Some(rx);
    let ctx = egui::Context::default();
    popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
    assert!(popup.metadata.is_none() && popup.receiver.is_some());
    let metadata = crate::windows::versions::ApplicationInfo {
        metadata: crate::windows::versions::ProgsMetadata {
            capabilities: Some("GUI \u{00b7} CLI  \u{2022}  Primary role: GUI application".into()),
            description: Some("Terminal emulator".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    tx.send(crate::windows::versions::ApplicationInfoUpdate::Details(
        metadata.clone(),
    ))
    .unwrap();
    drop(tx);
    popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
    assert_eq!(popup.metadata.as_ref(), Some(&metadata));
    assert!(popup.receiver.is_none());
    popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
    assert_eq!(popup.metadata.as_ref(), Some(&metadata));
    assert!(popup.receiver.is_none());
}

#[test]
fn disconnected_app_progs_lookup_stops_loading_instead_of_retrying() {
    let InfoTarget::App(mut popup) = app("/test/progs.desktop") else {
        unreachable!();
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    popup.receiver = Some(rx);
    drop(tx);
    let ctx = egui::Context::default();
    for _ in 0..3 {
        popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
        assert_eq!(popup.metadata, Some(Default::default()));
        assert!(popup.receiver.is_none());
    }
}

#[test]
fn combined_version_fields_use_the_requested_format_and_preserve_scope_and_freshness() {
    use crate::windows::versions::ProcessVersion;
    let name = "Xfce Terminal 1.2.0-fork0.4.9-46";
    let installed = "4fcbbefb36addaaee2f2948a22e2b808698149fa";
    for role in ["Application", "Runtime"] {
        for status in [Some(true), Some(false), None] {
            let running = if status == Some(false) {
                "7f0240905d72a3925acf2afe975ab383042ebd2a"
            } else {
                installed
            };
            let version = ProcessVersion {
                version: Some(name.into()),
                build_id: Some(running.into()),
                latest_version: Some(name.into()),
                latest_build_id: Some(installed.into()),
                running_latest_binary: status,
                ..Default::default()
            };
            let rows = process_version_rows(role, Some(&version), false);
            assert_eq!(rows[0].label, VERSION_FIELD_LABEL);
            assert_eq!(rows[0].value, format!("{name} ({running})"));
            assert_eq!(rows[0].scope, InfoFieldScope::RunningInstance);
            assert_eq!(rows[0].binary_is_current, status);
            let latest = rows
                .iter()
                .find(|row| row.label == LATEST_VERSION_FIELD_LABEL)
                .unwrap();
            assert_eq!(
                latest.value,
                "Xfce Terminal 1.2.0-fork0.4.9-46 (4fcbbefb36addaaee2f2948a22e2b808698149fa)"
            );
            assert_eq!(latest.scope, InfoFieldScope::Installation);
            assert_eq!(latest.binary_is_current, None);
            assert!(!rows.iter().any(|row| matches!(
                row.label.as_str(),
                "Version"
                    | "ELF build ID"
                    | "Latest version (on disk)"
                    | "Latest ELF build ID (on disk)"
            )));
        }
    }
}

#[test]
fn combined_version_fields_keep_loading_and_missing_builds_neutral_without_duplicates() {
    for pending in [true, false] {
        let rows = process_version_rows("Application", None, pending);
        for row in rows.iter().filter(|row| {
            matches!(
                row.label.as_str(),
                VERSION_FIELD_LABEL | LATEST_VERSION_FIELD_LABEL
            )
        }) {
            assert_eq!(
                row.value,
                if pending { "Loading..." } else { "Unavailable" }
            );
            assert!(row.binary_is_current.is_none());
        }
    }
    let InfoTarget::App(mut popup) = app("/test/terminal.desktop") else {
        unreachable!()
    };
    popup.metadata = Some(crate::windows::versions::ApplicationInfo {
        version: Some("Xfce Terminal 1.2.0".into()),
        build_id: Some("installed-id".into()),
        ..Default::default()
    });
    let rows = application_info_rows(&popup);
    let latest = rows
        .iter()
        .find(|row| row.label == LATEST_VERSION_FIELD_LABEL)
        .unwrap();
    assert_eq!(latest.value, "Xfce Terminal 1.2.0 (installed-id)");
    assert_eq!(latest.scope, InfoFieldScope::Installation);
    assert!(latest.binary_is_current.is_none());
}

#[test]
fn npm_version_rows_keep_upstream_and_node_registry_versions_out_of_running_identity() {
    use crate::windows::versions::{NodeApplication, NpmTarget, ProcessVersion};
    let mut native = ProcessVersion {
        version: Some("codex-cli 0.159.1".into()),
        latest_version: Some("codex-cli 0.159.1".into()),
        npm_target: Some(NpmTarget {
            name: "@openai/codex".into(),
            upstream: true,
        }),
        ..Default::default()
    };
    let rows = process_version_rows("Application", Some(&native), false);
    assert!(
        rows.iter()
            .any(|row| row.label == "Latest package version (npm)"
                && row.value.contains("Checking npm registry"))
    );
    native.latest_npm_version =
        Some("@openai/codex 0.160.0 (npm latest; upstream reference)".into());
    let rows = process_version_rows("Application", Some(&native), false);
    assert!(
        rows.iter().any(|row| row.label == VERSION_FIELD_LABEL
            && row.value == "codex-cli 0.159.1 (Unavailable)")
    );
    let npm_row = rows
        .iter()
        .find(|row| row.label == "Latest package version (npm)")
        .unwrap();
    assert!(npm_row.value.contains("upstream reference"));
    assert!(npm_row.binary_is_current.is_none());

    let hosted = ProcessVersion {
        runtime_name: Some("Node.js"),
        version: Some("v26.4.0".into()),
        application: Some(NodeApplication {
            package: "@example/tool".into(),
            installed_version: "1.0.0".into(),
            entry_point: "/tool/cli.js".into(),
            manifest: "/tool/package.json".into(),
            identification: "test metadata",
        }),
        application_npm_target: NpmTarget::package("@example/tool"),
        application_latest_npm_version: Some("@example/tool 2.0.0 (npm latest)".into()),
        ..Default::default()
    };
    let rows = application_version_rows("Application", Some(&hosted), false);
    assert!(
        rows.iter()
            .any(|row| row.label == "Latest package version (npm)"
                && row.value == "@example/tool 2.0.0 (npm latest)")
    );
    assert!(
        rows.iter()
            .any(|row| row.label == "Installed version" && row.value == "1.0.0")
    );
    assert!(!rows.iter().any(|row| row.value == "v26.4.0"));
    let runtime = process_version_rows("Runtime", Some(&hosted), false);
    assert!(!runtime.iter().any(|row| row.label.ends_with("(npm)")));
    assert!(
        runtime
            .iter()
            .any(|row| row.label == VERSION_FIELD_LABEL && row.value == "v26.4.0 (Unavailable)")
    );
}

#[test]
fn application_npm_updates_and_worker_failure_do_not_leave_checking_forever() {
    use crate::windows::versions::{ApplicationInfo, ApplicationInfoUpdate, NpmTarget};
    for success in [false, true] {
        let InfoTarget::App(mut popup) = app("/test/tool.desktop") else {
            unreachable!()
        };
        let (tx, rx) = std::sync::mpsc::sync_channel(3);
        popup.receiver = Some(rx);
        tx.send(ApplicationInfoUpdate::Details(ApplicationInfo {
            version: Some("local version".into()),
            npm_target: NpmTarget::package("@example/tool"),
            ..Default::default()
        }))
        .unwrap();
        let ctx = egui::Context::default();
        popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
        assert!(
            application_info_rows(&popup)
                .iter()
                .any(|row| row.label == "Latest package version (npm)"
                    && row.value.contains("Checking npm registry"))
        );
        if success {
            tx.send(ApplicationInfoUpdate::NpmVersion(
                "@example/tool 2.0.0 (npm latest)".into(),
            ))
            .unwrap();
        }
        drop(tx);
        popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
        assert!(popup.receiver.is_none());
        let rows = application_info_rows(&popup);
        let row = rows
            .iter()
            .find(|row| row.label == "Latest package version (npm)")
            .unwrap();
        assert_eq!(
            row.value,
            if success {
                "@example/tool 2.0.0 (npm latest)"
            } else {
                "Unavailable (npm lookup ended without a result)"
            }
        );
        assert_eq!(
            popup.metadata.as_ref().unwrap().version.as_deref(),
            Some("local version")
        );
    }
}

#[test]
fn application_details_are_published_before_the_available_package_query_finishes() {
    use crate::windows::versions::{ApplicationInfo, ApplicationInfoUpdate, PackageTarget};
    let InfoTarget::App(mut popup) = app("/test/browser.desktop") else {
        unreachable!();
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    popup.receiver = Some(rx);
    tx.send(ApplicationInfoUpdate::Details(ApplicationInfo {
        version: Some("Browser 1.0".into()),
        package_target: Some(PackageTarget {
            name: "browser".into(),
            inferred: false,
        }),
        ..Default::default()
    }))
    .unwrap();
    let ctx = egui::Context::default();
    popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
    assert_eq!(
        popup.metadata.as_ref().unwrap().version.as_deref(),
        Some("Browser 1.0")
    );
    assert!(popup.receiver.is_some());
    let rows = application_info_rows(&popup);
    assert!(
        rows.iter()
            .any(|row| row.label == "Latest version (Pacman/AUR)"
                && row.value == "Checking available package version...")
    );
    tx.send(ApplicationInfoUpdate::PackageVersion(
        crate::windows::versions::available_package_fixture(
            PackageVersionSource::Pacman,
            "extra/browser 2.0",
        ),
    ))
    .unwrap();
    drop(tx);
    popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
    assert!(popup.receiver.is_none());
    let rows = application_info_rows(&popup);
    assert!(
        rows.iter()
            .any(|row| row.label == LATEST_VERSION_FIELD_LABEL
                && row.value == "Browser 1.0 (Unavailable)")
    );
    assert!(
        rows.iter()
            .any(|row| row.label == "Latest package (in last Pacman sync)"
                && row.value == "extra/browser 2.0 (synced 2 days ago)")
    );
}

#[test]
fn application_package_rows_show_their_actual_source_and_its_own_age() {
    use crate::windows::versions::{ApplicationInfo, PackageTarget};
    for (source, text, label, value) in [
        (
            PackageVersionSource::Pacman,
            "extra/example 1.2.3-1",
            "Latest package (in last Pacman sync)",
            "extra/example 1.2.3-1 (synced 2 days ago)",
        ),
        (
            PackageVersionSource::Aur,
            "aur/example 1.2.3-1",
            "Latest version (AUR)",
            "aur/example 1.2.3-1 (checked 2 minutes ago)",
        ),
    ] {
        let InfoTarget::App(mut popup) = app("/fixture/no-live-query.desktop") else {
            unreachable!()
        };
        popup.metadata = Some(ApplicationInfo {
            package_target: Some(PackageTarget {
                name: "example".into(),
                inferred: false,
            }),
            latest_package_version: Some(crate::windows::versions::available_package_fixture(
                source, text,
            )),
            ..Default::default()
        });
        let rows = application_info_rows(&popup);
        let row = rows.iter().find(|row| row.label == label).unwrap();
        assert_eq!(row.value, value);
        assert_eq!(row.scope, InfoFieldScope::Installation);
        assert!(row.binary_is_current.is_none());
    }
}

#[test]
fn classifications_show_only_initials_in_application_process_and_runtime_info() {
    use crate::windows::versions::{ApplicationInfo, ProcessVersion};
    for (classification, expected) in [
        ("[PDT] Pacman Dependency Tool (Package-managed)", "PDT"),
        ("[PET] Pacman Explicit Tool (Package-managed)", "PET"),
        ("[ADT] AUR Dependency Tool (Package-managed)", "ADT"),
        ("[AET] AUR Explicit Tool (Package-managed)", "AET"),
        ("[NET] npm Explicit Tool (Toolchain-managed)", "NET"),
        ("[CET] Cargo Explicit Tool (Toolchain-managed)", "CET"),
        ("[UET] uv Explicit Tool (Toolchain-managed)", "UET"),
        ("[FRK] Fork (User-managed)", "FRK"),
        ("[DEV] DEV (User-managed)", "DEV"),
        ("[CLO] Git Clone (External source)", "CLO"),
        ("[FKM] Fork (User-managed)", "FRK"),
        ("[DVM] DEV (User-managed)", "DEV"),
        ("[CLX] Git Clone (External source)", "CLO"),
        ("[NPT] npm (Toolchain-managed)", "NUT"),
        ("[CAT] Cargo (Toolchain-managed)", "CUT"),
        ("[UVT] uv (Toolchain-managed)", "UUT"),
        (
            "[UNC] UNC (Unclassified); Progs inventory unavailable; refresh Progs",
            "UNC",
        ),
        ("PDT", "PDT"),
        ("Unknown", "Unknown"),
    ] {
        let version = ProcessVersion {
            installation: Some(classification.into()),
            application_installation: Some(classification.into()),
            ..Default::default()
        };
        let InfoTarget::App(mut state) = app("/apps/example.desktop") else {
            unreachable!();
        };
        state.metadata = Some(ApplicationInfo {
            installation: version.installation.clone(),
            ..Default::default()
        });
        for rows in [
            application_info_rows(&state),
            process_version_rows("Application", Some(&version), false),
            process_version_rows("Runtime", Some(&version), false),
            application_version_rows("Application", Some(&version), false),
        ] {
            assert_eq!(
                rows.iter().find(|row| row.label == "Type").unwrap().value,
                expected
            );
        }
        assert_eq!(version.installation.as_deref(), Some(classification));
    }
}

#[test]
fn application_info_fields_are_installation_metadata_even_while_loading() {
    let InfoTarget::App(mut state) = app("/apps/example.desktop") else {
        unreachable!();
    };
    for ready in [false, true] {
        if ready {
            state.metadata = Some(Default::default());
        }
        let rows = application_info_rows(&state);
        assert!(!rows.is_empty());
        assert!(
            rows.iter()
                .all(|row| row.scope == InfoFieldScope::Installation)
        );
    }
}

#[test]
fn python_build_id_absence_is_independent_of_version_and_process_access() {
    use crate::windows::versions::ProcessVersion;
    let mut version = ProcessVersion {
        runtime_name: Some("Python"),
        version: Some("Python 3.12.12".into()),
        latest_version: Some("Python 3.12.12".into()),
        build_id_reason: Some("Not embedded (no GNU build ID)".into()),
        latest_build_id_reason: Some("Not embedded (no GNU build ID)".into()),
        ..Default::default()
    };
    let rows = process_version_rows("Runtime", Some(&version), false);
    for label in [VERSION_FIELD_LABEL, LATEST_VERSION_FIELD_LABEL] {
        let row = rows.iter().find(|row| row.label == label).unwrap();
        assert_eq!(row.value, "Python 3.12.12 (Not embedded (no GNU build ID))");
        assert!(row.binary_is_current.is_none());
    }
    version.running_unavailable = Some("permission denied reading process executable");
    version.version = None;
    version.on_disk_candidate = Some("/usr/lib/systemd/systemd".into());
    version.on_disk_candidate_reason =
        Some("absolute argv[0]; running executable unverified".into());
    let rows = process_version_rows("Runtime", Some(&version), false);
    for label in [VERSION_FIELD_LABEL] {
        assert!(
            rows.iter()
                .find(|row| row.label == label)
                .unwrap()
                .value
                .contains("permission denied")
        );
    }
    let candidate = rows
        .iter()
        .find(|row| row.label == "On-disk candidate")
        .unwrap();
    assert_eq!(candidate.scope, InfoFieldScope::Installation);
    assert!(candidate.value.contains("running executable unverified"));
    assert_eq!(
        rows.iter()
            .find(|row| row.label == LATEST_VERSION_FIELD_LABEL)
            .unwrap()
            .value,
        "Python 3.12.12 (Not embedded (no GNU build ID))"
    );
}

#[test]
fn python_source_and_distribution_versions_are_optional_on_disk_metadata_only() {
    use crate::windows::versions::{ProcessVersion, ScriptApplication};
    for (kind, name_label, version_label) in [
        ("Python distribution", "Distribution", "Installed version"),
        ("Python source project", "Project", "Version (on disk)"),
    ] {
        let version = ProcessVersion {
            runtime_name: Some("Python"),
            version: Some("Python 3.14.0".into()),
            script_application: Some(ScriptApplication {
                name: "serve_viewer".into(),
                target: "/work/serve_viewer.py".into(),
                entry_point: Some("/work/serve_viewer.py".into()),
                descriptor: None,
                kind: "Python script",
                identification: "Process file argument",
            }),
            application_installed_metadata: Some(program_metadata::interpreted::InstalledVersion {
                name: "viewer".into(),
                version: "2.4".into(),
                metadata_path: "/work/version-metadata".into(),
                kind,
                identification: "Exact on-disk evidence, not a startup receipt".into(),
            }),
            ..Default::default()
        };
        let rows = application_version_rows("Application", Some(&version), false);
        for (label, value) in [
            (name_label, "viewer"),
            (version_label, "2.4"),
            ("Version metadata", "/work/version-metadata"),
        ] {
            let row = rows.iter().find(|row| row.label == label).unwrap();
            assert_eq!(row.value, value);
            assert_eq!(row.scope, InfoFieldScope::Installation);
            assert_eq!(row.binary_is_current, None);
        }
        assert!(rows.iter().all(|row| !matches!(
            row.label.as_str(),
            "Running version" | "Source changes since start" | "Build status" | "ELF build ID"
        ) && !row.value.contains("Python 3.14.0")));
    }
}

#[test]
fn python_source_checkout_does_not_invent_a_loaded_version_or_compilation_status() {
    use crate::windows::versions::{ProcessVersion, ProgsMetadata, ScriptApplication};
    let version = ProcessVersion {
        runtime_name: Some("Python"),
        script_application: Some(ScriptApplication {
            name: "whisper_service".into(),
            target: "whisper_service.py".into(),
            kind: "Python script",
            entry_point: Some("/project/whisper_service.py".into()),
            descriptor: None,
            identification: "Process arguments",
        }),
        application_installation: Some("[DEV] Development Checkout (User-managed)".into()),
        application_progs_metadata: ProgsMetadata {
            source_checkout: Some("/project".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let rows = application_version_rows("Application", Some(&version), false);
    assert_eq!(
        rows.iter().find(|row| row.label == "Type").unwrap().value,
        "DEV"
    );
    assert!(!rows.iter().any(|row| row.label == "Source directory"));
    assert_eq!(
        version
            .application_progs_metadata
            .source_checkout
            .as_deref(),
        Some(Path::new("/project"))
    );
    assert!(!rows.iter().any(|row| matches!(
        row.label.as_str(),
        "Build status" | "Source changes since start" | "Running version" | "Installed version"
    ) || row.value == "0.1.0"));
    assert!(
        rows.iter()
            .any(|row| row.label == "Script path" && row.value == "/project/whisper_service.py")
    );
}

#[test]
fn inaccessible_process_details_keep_permission_errors_separate_from_candidate_paths() {
    let InfoTarget::Window(state) = window("systemd") else {
        unreachable!()
    };
    let node = ProcessInfoNode {
        identity: crate::models::ProcessIdentity {
            pid: 3140,
            start_ticks: 30364,
        },
        parent_pid: 1,
        depth: 0,
        name: "systemd".into(),
        script_name: None,
        header: "systemd (pid 3140)".into(),
        executable: None,
        executable_identity: None,
        executable_error: Some("permission denied reading process executable"),
        cwd: None,
        cwd_error: Some("permission denied reading process working directory"),
        raw_argv0: Some("/usr/lib/systemd/systemd".into()),
        command_line: Some("/usr/lib/systemd/systemd --user".into()),
    };
    let rows = process_info_rows(&state.window, &node, Vec::new());
    for label in [
        "Running executable image original path",
        "Working directory",
    ] {
        let row = rows.iter().find(|row| row.label == label).unwrap();
        assert!(row.value.contains("permission denied"));
        assert!(!row.value.contains("/usr/lib/systemd"));
    }
}

#[test]
fn process_identity_fields_follow_the_requested_order_without_changing_values() {
    use crate::windows::versions::ProcessVersion;
    let InfoTarget::Window(state) = window("mousepad") else {
        unreachable!()
    };
    let mut node = desktop_process(216288, "mousepad");
    node.parent_pid = 3140;
    node.identity.start_ticks = 10678260;
    node.executable = Some("/home/lewis/repos/mousepad/build/mousepad/mousepad".into());
    node.command_line = Some("mousepad /home/lewis/tasks/diet/exports/VOLUME_SETS.md".into());
    node.cwd = Some("/working-directory".into());
    let version = ProcessVersion {
        version: Some("Mousepad 0.6.5".into()),
        build_id: Some("running-build".into()),
        latest_version: Some("Mousepad 0.6.6".into()),
        latest_build_id: Some("installed-build".into()),
        running_latest_binary: Some(false),
        ..Default::default()
    };
    let rows = process_info_rows(
        &state.window,
        &node,
        process_version_rows("Application", Some(&version), false),
    );
    assert_eq!(
        rows.iter()
            .take(8)
            .map(|row| (row.label.as_str(), row.value.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Process name", "mousepad"),
            ("PID", "216288"),
            (
                "Running executable image original path",
                "/home/lewis/repos/mousepad/build/mousepad/mousepad"
            ),
            (VERSION_FIELD_LABEL, "Mousepad 0.6.5 (running-build)"),
            (
                "Command line",
                "mousepad /home/lewis/tasks/diet/exports/VOLUME_SETS.md"
            ),
            ("Working directory", "/working-directory"),
            ("Parent PID", "3140"),
            ("Process start (ticks since boot)", "10678260"),
        ]
    );
    assert!(
        rows[..8]
            .iter()
            .all(|row| row.scope == InfoFieldScope::RunningInstance)
    );
    assert_eq!(rows[3].binary_is_current, Some(false));
    let latest = rows
        .iter()
        .find(|row| row.label == LATEST_VERSION_FIELD_LABEL)
        .unwrap();
    assert!(latest.binary_is_current.is_none());
}

#[test]
fn native_process_info_matches_the_requested_order_with_package_updates_and_roots() {
    use crate::windows::versions::{
        ApplicationLaunch, NpmTarget, PackageTarget, ProcessVersion, ProgsMetadata,
    };
    let InfoTarget::Window(state) = window("bash") else {
        unreachable!()
    };
    let node = ProcessInfoNode {
        identity: crate::models::ProcessIdentity {
            pid: 42,
            start_ticks: 100,
        },
        parent_pid: 41,
        depth: 1,
        name: "bash".into(),
        script_name: None,
        header: "bash (pid 42) - /usr/bin/bash".into(),
        executable_error: None,
        cwd_error: None,
        raw_argv0: None,
        executable: Some("/usr/bin/bash".into()),
        executable_identity: None,
        cwd: Some("/work/cmake".into()),
        command_line: Some("bash".into()),
    };
    let mut version = ProcessVersion {
        version: Some("GNU bash, version 5.3.15(1)-release".into()),
        latest_version: Some("GNU bash, version 5.3.15(1)-release".into()),
        build_id: Some("running-build-id".into()),
        latest_build_id: Some("installed-build-id".into()),
        running_latest_binary: Some(false),
        uncompiled_changes: Some("Unknown (no supported local build metadata)".into()),
        installation: Some("[PDT] Pacman Dependency Tool (Package-managed)".into()),
        package: Some("bash 5.3.15-2".into()),
        package_target: Some(PackageTarget {
            name: "bash".into(),
            inferred: false,
        }),
        latest_package_version: Some(crate::windows::versions::available_package_fixture(
            PackageVersionSource::Pacman,
            "extra/bash 5.3.20-2",
        )),
        progs_metadata: ProgsMetadata {
            description: Some("The GNU Bourne Again shell".into()),
            capabilities: Some("CLI".into()),
            package_type: Some("[PDP] Pacman Dependency (Package-managed)".into()),
            root_packages: Some("base 3-3 [PEP]".into()),
            source_checkout: None,
        },
        launch: Some(ApplicationLaunch {
            executable: Some("/usr/bin/bash".into()),
            chain: vec!["/usr/bin/rbash".into(), "/usr/bin/bash".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    for role in ["Application", "Runtime"] {
        let mut versions = process_version_rows(role, Some(&version), false);
        append_desktop_entry_rows(
            &mut versions,
            desktop_entry_rows(None, Some(false), false, None),
        );
        let rows = process_info_rows(&state.window, &node, versions);
        assert_eq!(
            rows.iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Process name",
                "PID",
                "Running executable image original path",
                VERSION_FIELD_LABEL,
                "Command line",
                "Working directory",
                "Parent PID",
                "Process start (ticks since boot)",
                "Type",
                "Capabilities",
                "Description",
                "Application languages (on disk)",
                LATEST_VERSION_FIELD_LABEL,
                "Package",
                "Latest package (in last Pacman sync)",
                "Root package",
                "Launch chain",
                "Desktop file",
            ]
        );
        let field = |label| rows.iter().find(|row| row.label == label).unwrap();
        assert_eq!(field(VERSION_FIELD_LABEL).binary_is_current, Some(false));
        assert_eq!(field(LATEST_VERSION_FIELD_LABEL).binary_is_current, None);
        assert_eq!(field("Type").value, "PDT");
        assert_eq!(field("Package").value, "bash 5.3.15-2 [PDP]");
        assert_eq!(field("Root package").value, "base 3-3 [PEP]");
        assert!(
            rows[1..6]
                .iter()
                .all(|row| row.scope == InfoFieldScope::RunningInstance)
        );
        assert!(
            [0, 6, 7]
                .iter()
                .all(|&index| rows[index].scope == InfoFieldScope::RunningInstance)
        );
        assert!(
            rows[8..]
                .iter()
                .all(|row| row.scope == InfoFieldScope::Installation)
        );
    }
    version.npm_target = Some(NpmTarget {
        name: "@example/tool".into(),
        upstream: true,
    });
    let rows = process_version_rows("Application", Some(&version), false);
    let position = |label: &str| rows.iter().position(|row| row.label == label).unwrap();
    assert_eq!(
        position("Latest package version (npm)"),
        position("Latest package (in last Pacman sync)") + 1
    );
    assert_eq!(
        position("Package"),
        position(LATEST_VERSION_FIELD_LABEL) + 1
    );
    assert_eq!(
        position("Latest package (in last Pacman sync)"),
        position("Package") + 1
    );
    assert_eq!(
        position("Root package"),
        position("Latest package version (npm)") + 1
    );
    assert!(
        rows[position("Latest package version (npm)")]
            .value
            .starts_with("Checking")
    );
}

#[test]
fn package_derived_fallback_is_not_a_running_version_or_green_equality() {
    use crate::windows::versions::ProcessVersion;
    let result = ProcessVersion {
        package: Some("lsyncd 2.3.1-9".into()),
        version_reason: Some("No verified noninteractive version switch for this program".into()),
        latest_version_reason: Some("No unambiguous passive product version".into()),
        build_id: Some("same-native-image".into()),
        latest_build_id: Some("same-native-image".into()),
        running_latest_binary: Some(true),
        ..Default::default()
    };
    let rows = process_version_rows("Application", Some(&result), false);
    for label in [VERSION_FIELD_LABEL, LATEST_VERSION_FIELD_LABEL] {
        let row = rows.iter().find(|row| row.label == label).unwrap();
        assert!(
            row.value.starts_with("Package-derived: lsyncd 2.3.1-9"),
            "{}",
            row.value
        );
        assert!(row.value.contains("version unverified"), "{}", row.value);
        assert_eq!(
            row.binary_is_current, None,
            "package metadata cannot certify a product version"
        );
    }
    assert!(result.version.is_none() && result.latest_version.is_none());
    assert_eq!(
        result.running_latest_binary,
        Some(true),
        "independent ELF identity is retained"
    );
}

#[test]
fn installed_application_package_fallback_is_qualified_without_upstream_or_source_borrowing() {
    let InfoTarget::App(mut popup) = app("/test/tool.desktop") else {
        unreachable!()
    };
    popup.metadata = Some(crate::windows::versions::ApplicationInfo {
        native: Some(true),
        package: Some("installed-tool 1.2-7".into()),
        version_reason: Some("No unambiguous passive product version".into()),
        version_issue: Some(program_metadata::executable::MetadataIssue::Unrecognized),
        ..Default::default()
    });
    let rows = application_info_rows(&popup);
    let version = rows
        .iter()
        .find(|row| row.label == LATEST_VERSION_FIELD_LABEL)
        .unwrap();
    assert!(
        version
            .value
            .starts_with("Package-derived: installed-tool 1.2-7")
    );
    assert!(
        version
            .value
            .contains("executable product version unverified")
    );
    assert_eq!(version.binary_is_current, None);
    assert!(popup.metadata.as_ref().unwrap().version.is_none());
}

#[test]
fn unsupported_version_reasons_reach_info_without_becoming_version_values() {
    use crate::windows::versions::ProcessVersion;
    let result = ProcessVersion {
        version_reason: Some("Pinned ELF has no recognized product banner".into()),
        latest_version_reason: Some("Selected payload metadata is unsupported".into()),
        ..Default::default()
    };
    let rows = process_version_rows("Application", Some(&result), false);
    assert_eq!(
        rows.iter()
            .find(|row| row.label == VERSION_FIELD_LABEL)
            .unwrap()
            .value,
        "Unavailable (no supported executable version evidence was recognized; Pinned ELF has no recognized product banner) (Unavailable)"
    );
    assert_eq!(
        rows.iter()
            .find(|row| row.label == LATEST_VERSION_FIELD_LABEL)
            .unwrap()
            .value,
        "Unavailable (this version metadata format is not supported; Selected payload metadata is unsupported) (Unavailable)"
    );
    assert!(result.version.is_none() && result.latest_version.is_none());
}

#[test]
fn electron_info_distinguishes_running_engine_version_from_installed_product_version() {
    use crate::windows::versions::ProcessVersion;
    let result = ProcessVersion {
        version: Some("Electron 42.0.0".into()),
        latest_version: Some("2.4.1".into()),
        running_latest_binary: Some(true),
        application_installed_metadata: Some(program_metadata::interpreted::InstalledVersion {
            name: "example-editor".into(),
            version: "2.4.1".into(),
            metadata_path: "/opt/editor/resources/app/package.json".into(),
            kind: "Electron package",
            identification: "Static installed payload, not loaded assets".into(),
        }),
        ..Default::default()
    };
    let rows = process_version_rows("Application", Some(&result), false);
    assert_eq!(
        rows.iter()
            .find(|row| row.label == VERSION_FIELD_LABEL)
            .unwrap()
            .value,
        "Electron 42.0.0 (running native engine; loaded application version unknown) (Unavailable)"
    );
    let installed = &rows
        .iter()
        .find(|row| row.label == LATEST_VERSION_FIELD_LABEL)
        .unwrap()
        .value;
    assert!(
        installed.starts_with("2.4.1 (Electron package;")
            && installed.contains("not a running-version receipt")
    );
    assert_eq!(result.process_build_is_current(), None);
}

#[test]
fn interpreted_installed_versions_never_claim_the_running_loaded_version() {
    use crate::windows::versions::{ProcessVersion, ScriptApplication};
    for runtime in ["Python", "Java", "Node.js", "Shell"] {
        let version = ProcessVersion {
            runtime_name: Some(runtime),
            script_application: Some(ScriptApplication {
                name: "tool".into(),
                entry_point: Some("/installed/tool".into()),
                descriptor: None,
                target: "/installed/tool".into(),
                kind: runtime,
                identification: "Exact argument",
            }),
            application_installed_metadata: Some(program_metadata::interpreted::InstalledVersion {
                name: "tool".into(),
                version: "2.4".into(),
                metadata_path: "/installed/METADATA".into(),
                kind: "Installed application",
                identification: "Exact installed ownership, not a running receipt".into(),
            }),
            ..Default::default()
        };
        let rows = application_version_rows("Application", Some(&version), false);
        assert_eq!(
            rows.iter()
                .find(|row| row.label == "Installed version")
                .unwrap()
                .value,
            "2.4"
        );
        if runtime == "Python" {
            assert!(rows.iter().all(|row| row.label != "Running version"));
        } else {
            assert!(
                rows.iter()
                    .find(|row| row.label == "Running version")
                    .unwrap()
                    .value
                    .starts_with("Unknown")
            );
        }
        assert!(
            rows.iter()
                .find(|row| row.label
                    == if runtime == "Python" {
                        "Version metadata"
                    } else {
                        "Installed metadata"
                    })
                .unwrap()
                .value
                .contains("/installed/METADATA")
        );
    }
}

#[test]
fn stamped_python_entry_is_not_presented_as_a_distribution_or_running_version() {
    use crate::windows::versions::{ProcessVersion, ScriptApplication};
    let version = ProcessVersion {
        runtime_name: Some("Python"),
        script_application: Some(ScriptApplication {
            name: "tool".into(),
            target: "/installed/tool.py".into(),
            entry_point: Some("/installed/tool.py".into()),
            descriptor: None,
            kind: "Python script",
            identification: "Exact file argument",
        }),
        application_installed_metadata: Some(program_metadata::interpreted::InstalledVersion {
            name: "tool.py".into(),
            version: "0.0.17-2".into(),
            metadata_path: "/installed/tool.py.program-metadata.json".into(),
            kind: "Stamped script entry",
            identification: "Exact installed bytes; not loaded interpreter code".into(),
        }),
        ..Default::default()
    };
    let rows = application_version_rows("Application", Some(&version), false);
    assert!(
        rows.iter()
            .any(|row| row.label == "Script entry" && row.value == "tool.py")
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.label.contains("Distribution") || row.label == "Running version")
    );
    assert!(
        rows.iter()
            .any(|row| row.label == "Installed version" && row.value == "0.0.17-2")
    );
    assert_eq!(crate::windows::versions::runtime_name("fish"), None);
    assert_eq!(crate::windows::versions::runtime_name("bash"), None);
    assert_eq!(
        crate::windows::versions::runtime_name("node"),
        Some("Node.js")
    );
}

#[test]
fn rejected_script_stamp_preserves_exact_reason_for_every_supported_runtime() {
    use crate::windows::versions::{ProcessVersion, ScriptApplication};
    for runtime in ["Python", "Java", "Node.js", "Shell"] {
        let version = ProcessVersion {
            runtime_name: Some(runtime),
            script_application: Some(ScriptApplication {
                name: "tool".into(),
                target: "/installed/tool".into(),
                entry_point: Some("/installed/tool".into()),
                descriptor: None,
                kind: runtime,
                identification: "Exact file argument",
            }),
            application_metadata_error: Some(
                "A declared script input changed since its version stamp".into(),
            ),
            ..Default::default()
        };
        let rows = application_version_rows("Application", Some(&version), false);
        let installed = rows
            .iter()
            .find(|row| row.label == "Installed version")
            .unwrap_or_else(|| panic!("missing rejected version for {runtime}"));
        assert_eq!(
            installed.value,
            "Unavailable (A declared script input changed since its version stamp)",
            "{runtime}"
        );
        assert_eq!(installed.scope, InfoFieldScope::Installation);
        assert!(!rows.iter().any(
            |row| row.label == "Running version" && row.value.contains("declared script input")
        ));
    }
}

#[test]
fn completed_application_metadata_is_not_refetched_on_repeated_polls() {
    let InfoTarget::App(mut popup) = app("/fixture/no-live-query.desktop") else {
        unreachable!()
    };
    popup.app.exec = "/fixture/nonexistent-application".into();
    popup.metadata = Some(crate::windows::versions::ApplicationInfo {
        version: Some("retained".into()),
        ..Default::default()
    });
    let previous_cancel = popup.cancelled.clone();
    let ctx = egui::Context::default();
    for _ in 0..100 {
        popup.poll_metadata(&ctx, egui::ViewportId::ROOT);
        assert!(popup.receiver.is_none());
        assert!(!previous_cancel.load(Ordering::Acquire));
        assert!(Arc::ptr_eq(&previous_cancel, &popup.cancelled));
        assert_eq!(
            popup.metadata.as_ref().unwrap().version.as_deref(),
            Some("retained")
        );
    }
}

#[test]
fn hosted_application_fields_follow_the_shared_installation_order() {
    use crate::windows::versions::{
        ApplicationLaunch, NodeApplication, PackageTarget, ProcessVersion, ProgsMetadata,
        ScriptApplication,
    };
    for runtime in ["Node.js", "Python", "Java"] {
        let mut version = ProcessVersion {
            runtime_name: Some(runtime),
            application_installation: Some(if runtime == "Node.js" { "NET" } else { "PET" }.into()),
            application_package_target: Some(PackageTarget {
                name: "tool".into(),
                inferred: false,
            }),
            application_progs_metadata: ProgsMetadata {
                description: Some("The tool description".into()),
                capabilities: Some("CLI".into()),
                ..Default::default()
            },
            application_launch: Some(ApplicationLaunch {
                chain: vec!["/local/bin/tool".into(), "/installed/tool/script".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        if runtime == "Node.js" {
            version.application = Some(NodeApplication {
                package: "@example/tool".into(),
                installed_version: "1.0".into(),
                entry_point: "/installed/tool/cli.js".into(),
                manifest: "/installed/tool/package.json".into(),
                identification: "Installed metadata",
            });
        } else {
            version.script_application = Some(ScriptApplication {
                name: "tool".into(),
                entry_point: Some("/installed/tool/script".into()),
                descriptor: None,
                target: "script".into(),
                kind: runtime,
                identification: "Process argument",
            });
        }
        let mut rows = application_version_rows("Application", Some(&version), false);
        let entry = AppInfo {
            name: "Tool".into(),
            exec: "/local/bin/tool".into(),
            icon_path: None,
            comment: Some("Launch the tool".into()),
            desktop_file_path: "/apps/tool.desktop".into(),
            is_settings_module: false,
        };
        append_desktop_entry_rows(
            &mut rows,
            desktop_entry_rows(Some(&entry), Some(true), false, None),
        );
        let positions: Vec<_> = [
            "Name",
            "Type",
            "Capabilities",
            "Comment",
            "Description",
            "Package",
            "Latest version (Pacman/AUR)",
            "Launch chain",
            "Desktop file",
            "Icon path",
        ]
        .iter()
        .map(|label| rows.iter().position(|row| row.label == *label).unwrap())
        .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{runtime}"
        );
        assert_eq!(rows.last().unwrap().label, "Icon path");
        if let Some(index) = rows.iter().position(|row| row.label == "Installed version") {
            assert!(rows.iter().position(|row| row.label == "Package").unwrap() < index);
        }
        assert!(
            !rows
                .iter()
                .any(|row| row.label == "Executable path (on disk)")
        );
    }
}

#[test]
fn installed_application_and_process_views_share_the_same_application_fields() {
    use crate::windows::versions::{
        ApplicationInfo, ApplicationLaunch, ProcessVersion, ProgsMetadata,
    };
    let InfoTarget::App(mut popup) = app("/test/tool.desktop") else {
        unreachable!()
    };
    let details = ApplicationInfo {
        executable: Some("/installed/current/tool".into()),
        chain: vec!["/local/bin/tool".into(), "/installed/current/tool".into()],
        resolution: "Current installation, not running identity".into(),
        version: Some("tool 2.0".into()),
        build_id: Some("current-build".into()),
        installation: Some("[FRK] Fork (User-managed)".into()),
        package: Some("tool-package 2.0".into()),
        uncompiled_changes: Some("No".into()),
        metadata: ProgsMetadata {
            capabilities: Some("CLI".into()),
            description: Some("A tool".into()),
            source_checkout: Some("/source/not-inspected".into()),
            ..Default::default()
        },
        desktop_exists: Some(true),
        ..Default::default()
    };
    let version = ProcessVersion {
        version: Some("tool 1.0".into()),
        build_id: Some("old-build".into()),
        running_latest_binary: Some(false),
        latest_version: details.version.clone(),
        latest_build_id: details.build_id.clone(),
        installation: details.installation.clone(),
        package: details.package.clone(),
        uncompiled_changes: details.uncompiled_changes.clone(),
        progs_metadata: details.metadata.clone(),
        launch: Some(ApplicationLaunch {
            executable: details.executable.clone(),
            chain: details.chain.clone(),
            identification: details.resolution.clone(),
            desktop_entry: Some(popup.app.clone()),
            desktop_exists: details.desktop_exists,
            published_target_verified: false,
            ..Default::default()
        }),
        ..Default::default()
    };
    popup.metadata = Some(details);
    let app_rows = application_info_rows(&popup);
    let mut process_rows = process_version_rows("Application", Some(&version), false);
    let launch = version.launch.as_ref().unwrap();
    append_desktop_entry_rows(
        &mut process_rows,
        desktop_entry_rows(
            launch.desktop_entry.as_ref(),
            launch.desktop_exists,
            false,
            None,
        ),
    );
    assert_eq!(process_rows[0].value, "tool 1.0 (old-build)");
    assert_eq!(process_rows[0].binary_is_current, Some(false));
    assert!(
        process_rows
            .iter()
            .all(|row| row.label != "Source checkout")
    );
    assert_eq!(
        popup
            .metadata
            .as_ref()
            .unwrap()
            .metadata
            .source_checkout
            .as_deref(),
        Some(Path::new("/source/not-inspected"))
    );
    assert_eq!(
        process_rows
            .iter()
            .filter(|row| row.scope != InfoFieldScope::RunningInstance)
            .map(|row| (&row.label, &row.value))
            .collect::<Vec<_>>(),
        app_rows
            .iter()
            .map(|row| (&row.label, &row.value))
            .collect::<Vec<_>>()
    );
    let labels: Vec<_> = app_rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Name",
            "Type",
            "Capabilities",
            "Comment",
            "Description",
            "Application languages (source checkout)",
            "Build system (source checkout)",
            "Uncompiled changes",
            LATEST_VERSION_FIELD_LABEL,
            "Launch chain",
            "Desktop file",
            "Icon path",
        ]
    );
    assert_eq!(
        labels
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        labels.len()
    );
}

#[test]
fn not_applicable_uncompiled_changes_are_omitted_from_application_process_and_runtime_rows() {
    use crate::windows::versions::{ApplicationInfo, ProcessVersion};
    for (status, expected) in [
        ("Not applicable", None),
        ("Not applicable (package-managed installation)", None),
        ("Not applicable (prebuilt uv-managed runtime)", None),
        (
            "Not applicable (Interpreted script; no compiled artifact to compare)",
            None,
        ),
        (
            "Unknown (no supported local build metadata)",
            Some("Unknown (no supported local build metadata)"),
        ),
        ("Loading...", Some("Loading...")),
        (
            "No newer recorded inputs detected",
            Some("No newer recorded inputs detected"),
        ),
        (
            "Yes (recorded build inputs changed)",
            Some("Yes (recorded build inputs changed)"),
        ),
        (
            "Yes · 25 inputs checked · 3 newer · 2 missing · added: unknown",
            Some("Yes · 25 inputs checked · 3 newer · 2 missing · added: unknown"),
        ),
        (
            "No newer recorded inputs detected · 25 inputs checked · 0 newer · 0 missing · added: unknown · full build status unknown",
            Some(
                "No newer recorded inputs detected · 25 inputs checked · 0 newer · 0 missing · added: unknown · full build status unknown",
            ),
        ),
        (
            "Unknown · scan incomplete",
            Some("Unknown · scan incomplete"),
        ),
    ] {
        let InfoTarget::App(mut popup) = app("/test/tool.desktop") else {
            unreachable!()
        };
        popup.metadata = Some(ApplicationInfo {
            uncompiled_changes: Some(status.into()),
            ..Default::default()
        });
        let version = ProcessVersion {
            uncompiled_changes: Some(status.into()),
            ..Default::default()
        };
        let row_value = |rows: Vec<InfoPopupRow>| {
            rows.into_iter()
                .find(|row| row.label == "Uncompiled changes")
                .map(|row| row.value)
        };
        assert_eq!(
            row_value(application_info_rows(&popup)),
            expected.map(str::to_owned),
            "{status}"
        );
        for scope in ["Application", "Runtime"] {
            assert_eq!(
                row_value(process_version_rows(scope, Some(&version), false)),
                expected.map(str::to_owned),
                "{scope}: {status}"
            );
        }
        assert_eq!(
            popup
                .metadata
                .as_ref()
                .unwrap()
                .uncompiled_changes
                .as_deref(),
            Some(status)
        );
        assert_eq!(version.uncompiled_changes.as_deref(), Some(status));
    }
}

#[test]
fn application_info_omits_settings_module_field_for_both_entry_types() {
    for is_settings_module in [false, true] {
        let InfoTarget::App(mut popup) = app("/test/tool.desktop") else {
            unreachable!();
        };
        popup.app.is_settings_module = is_settings_module;
        let rows = application_info_rows(&popup);
        assert!(!rows.iter().any(|row| row.label == "System settings module"));
        assert!(!rows.iter().any(|row| row.label == "Pinned"));
    }
}

#[test]
fn application_desktop_file_row_combines_path_and_captured_existence() {
    use crate::windows::versions::ApplicationInfo;
    let InfoTarget::App(mut popup) = app("/test/browser.desktop") else {
        unreachable!();
    };
    for (metadata, expected) in [
        (None, "/test/browser.desktop (checking...)"),
        (Some(Some(true)), "/test/browser.desktop"),
        (Some(Some(false)), "/test/browser.desktop (missing)"),
        (Some(None), "/test/browser.desktop (existence unknown)"),
    ] {
        popup.metadata = metadata.map(|desktop_exists| ApplicationInfo {
            desktop_exists,
            ..Default::default()
        });
        let rows = application_info_rows(&popup);
        let desktop = rows.iter().find(|row| row.label == "Desktop file").unwrap();
        assert_eq!(desktop.value, expected);
        assert!(!desktop.separator_before);
        assert_eq!(
            rows.iter()
                .filter(|row| row.label.starts_with("Desktop file"))
                .count(),
            1
        );
    }
    let InfoTarget::App(popup) = app("") else {
        unreachable!();
    };
    assert!(
        application_info_rows(&popup)
            .iter()
            .any(|row| row.label == "Desktop file" && row.value == "None")
    );
}

#[test]
fn absent_desktop_entries_keep_only_status_for_apps_and_processes() {
    let InfoTarget::App(mut popup) = app("") else {
        unreachable!();
    };
    popup.app.icon_path = Some("/test/fallback.png".into());
    popup.app.comment = Some("Not desktop-entry metadata".into());
    for rows in [
        application_info_rows(&popup),
        desktop_entry_rows(None, None, false, Some(Path::new("/test/fallback.png"))),
    ] {
        let desktop = rows.iter().find(|row| row.label == "Desktop file").unwrap();
        assert_eq!(desktop.value, "None");
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row.label.as_str(), "Icon path" | "Name" | "Comment"))
        );
    }
}

#[test]
fn pending_desktop_entries_are_not_reported_as_absent() {
    let rows = desktop_entry_rows(None, None, true, Some(Path::new("/test/pending.png")));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "Desktop file");
    assert_eq!(rows[0].value, "Loading...");
}

#[test]
fn application_info_keeps_wrapper_metadata_separate_and_only_draws_captured_file_state() {
    use crate::windows::versions::{ApplicationInfo, ProgsMetadata};
    let InfoTarget::App(mut popup) = app("/not-a-real-directory/browser.desktop") else {
        unreachable!();
    };
    popup.metadata = Some(ApplicationInfo {
        launcher: Some("/not-a-real-directory/browser-fast".into()),
        launcher_resolved: Some("/config/browser-fast".into()),
        launcher_exists: true,
        desktop_exists: Some(true),
        chain: vec![
            "/not-a-real-directory/browser-fast".into(),
            "/config/browser-fast".into(),
            "/opt/browser/browser".into(),
        ],
        executable: Some("/opt/browser/browser".into()),
        installation: Some("[AEP] AUR Explicit (Package-managed)".into()),
        package: Some("browser 1.0-1".into()),
        version: Some("Browser 1.0".into()),
        build_id: Some("abcd1234".into()),
        uncompiled_changes: Some("Not applicable (package-managed installation)".into()),
        metadata: ProgsMetadata {
            capabilities: Some("GUI".into()),
            description: Some("Actual browser description".into()),
            ..Default::default()
        },
        launcher_installation: Some("[DEV] DEV (User-managed)".into()),
        launcher_metadata: ProgsMetadata {
            capabilities: Some("GUI".into()),
            description: Some("Custom launch wrapper".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    for _ in 0..3 {
        let rows = application_info_rows(&popup);
        let value = |label: &str| {
            rows.iter()
                .find(|row| row.label == label)
                .unwrap()
                .value
                .as_str()
        };
        assert_eq!(value("Description"), "Actual browser description");
        assert!(
            !rows
                .iter()
                .any(|row| row.label == "Executable path (on disk)")
        );
        assert_eq!(
            value("Launch chain"),
            "/not-a-real-directory/browser-fast -> /config/browser-fast -> /opt/browser/browser"
        );
        assert_eq!(value(LATEST_VERSION_FIELD_LABEL), "Browser 1.0 (abcd1234)");
        assert_eq!(value("Package"), "browser 1.0-1");
        assert!(!rows.iter().any(|row| row.label.starts_with("Launcher ")
            || matches!(row.label.as_str(), "Raw Exec" | "Cleaned command")));
        assert_eq!(
            value("Desktop file"),
            "/not-a-real-directory/browser.desktop"
        );
        assert!(
            !rows
                .iter()
                .any(|row| row.label.contains("PID") || row.label == "Running version")
        );
    }
}

#[test]
fn unresolved_application_info_does_not_substitute_the_wrapper_description() {
    let InfoTarget::App(mut popup) = app("/test/browser.desktop") else {
        unreachable!();
    };
    popup.metadata = Some(crate::windows::versions::ApplicationInfo {
        resolution: "Unknown (dynamic wrapper target)".into(),
        launcher_metadata: crate::windows::versions::ProgsMetadata {
            description: Some("Local custom wrapper".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    let rows = application_info_rows(&popup);
    assert!(
        rows.iter()
            .any(|row| row.label == "Description" && row.value == "Unavailable")
    );
    assert!(!rows.iter().any(|row| row.value == "Local custom wrapper"));
    assert!(!rows.iter().any(|row| row.label == "Identification"));
    assert!(
        !rows
            .iter()
            .any(|row| row.label.contains("Latest package version"))
    );
}

#[test]
fn closing_application_info_cancels_its_worker_and_disconnects_the_bounded_channel() {
    let InfoTarget::App(mut popup) = app("/test/browser.desktop") else {
        unreachable!();
    };
    let cancelled = popup.cancelled.clone();
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    popup.receiver = Some(rx);
    drop(popup);
    assert!(cancelled.load(Ordering::Acquire));
    assert!(
        tx.try_send(
            crate::windows::versions::ApplicationInfoUpdate::PackageVersion("stale".into())
        )
        .is_err()
    );
}

#[test]
fn failed_package_worker_does_not_leave_the_application_info_checking_forever() {
    use crate::windows::versions::{ApplicationInfo, PackageTarget};
    let InfoTarget::App(mut popup) = app("/test/browser.desktop") else {
        unreachable!();
    };
    popup.metadata = Some(ApplicationInfo {
        version: Some("Browser 1.0".into()),
        package_target: Some(PackageTarget {
            name: "browser".into(),
            inferred: false,
        }),
        ..Default::default()
    });
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    popup.receiver = Some(rx);
    drop(tx);
    popup.poll_metadata(&egui::Context::default(), egui::ViewportId::ROOT);
    let metadata = popup.metadata.as_ref().unwrap();
    assert_eq!(metadata.version.as_deref(), Some("Browser 1.0"));
    assert_eq!(
        metadata
            .latest_package_version
            .as_ref()
            .map(|version| version.text.as_str()),
        Some("Unavailable (package lookup ended without a result)")
    );
    assert!(popup.receiver.is_none());
}

pub(super) fn window(id: &str) -> InfoTarget {
    InfoTarget::Window(WindowInfoPopup {
        window: WindowInfo {
            id: id.into(),
            title: "Same window title".into(),
            raw_title: "Same window title".into(),
            class: "test-app".into(),
            desktop_file_name: None,
            minimized: None,
            demands_attention: false,
            icon_path: None,
            active_process: None,
            exe_path: None,
            cwd_path: None,
            command_line: None,
            command_summary: None,
            geometry: None,
            process_chain: Vec::new(),
            tmux_pane: None,
            pid: None,
            last_activated_at_ms: None,
            activation_sequence: 0,
        },
        lookup: None,
        versions: None,
        tmux: None,
        updated_process: None,
        refresh_lookup: None,
        last_program_update: None,
    })
}

#[test]
fn terminal_update_target_requires_a_verified_outdated_terminal_window_owner() {
    let InfoTarget::Window(mut popup) = window("exact-kwin-window-id") else {
        unreachable!();
    };
    popup.window.pid = Some(176434);
    popup.window.class = "Xfce4-terminal".into();
    let mut node = ProcessInfoNode {
        identity: ProcessIdentity {
            pid: 176434,
            start_ticks: 42,
        },
        parent_pid: 3140,
        depth: 2,
        name: "xfce4-terminal".into(),
        script_name: None,
        header: "xfce4-terminal (pid 176434) [window owner]".into(),
        executable_error: None,
        cwd_error: None,
        raw_argv0: None,
        executable: Some("/fixture/xfce4-terminal (deleted)".into()),
        executable_identity: None,
        cwd: None,
        command_line: None,
    };
    for status in [None, Some(true), Some(false)] {
        assert_eq!(
            terminal_update_window(&popup.window, &node, status).as_deref(),
            (status == Some(false)).then_some("exact-kwin-window-id")
        );
    }
    node.identity.pid += 1;
    assert!(terminal_update_window(&popup.window, &node, Some(false)).is_none());
    node.identity.pid -= 1;
    for executable in [
        None,
        Some("/usr/bin/fish".into()),
        Some("/usr/bin/bash".into()),
    ] {
        node.executable = executable;
        assert!(terminal_update_window(&popup.window, &node, Some(false)).is_none());
    }
    node.executable = Some("/fixture/xfce4-terminal".into());
    popup.window.class = "alacritty".into();
    assert!(terminal_update_window(&popup.window, &node, Some(false)).is_none());
}

#[test]
fn program_update_target_requires_an_outdated_exact_fish_or_codex_in_a_terminal() {
    let InfoTarget::Window(mut popup) = window("program-window") else {
        unreachable!();
    };
    popup.window.pid = Some(176434);
    popup.window.class = "Xfce4-terminal".into();
    let mut node = ProcessInfoNode {
        identity: ProcessIdentity {
            pid: 1234,
            start_ticks: 456,
        },
        parent_pid: 176434,
        depth: 3,
        name: "untrusted-title".into(),
        script_name: None,
        header: "program (pid 1234)".into(),
        executable_error: None,
        cwd_error: None,
        raw_argv0: None,
        executable: None,
        executable_identity: None,
        cwd: None,
        command_line: None,
    };
    for (name, application) in [
        ("fish", InfoProgram::Fish),
        ("codex", InfoProgram::Codex),
        ("codex-code-mode", InfoProgram::Codex),
        ("agy", InfoProgram::Agy),
        ("agy.1795827596830400440.old", InfoProgram::Agy),
    ] {
        for suffix in ["", " (deleted)"] {
            node.executable = Some(format!("/fixture/{name}{suffix}").into());
            for status in [None, Some(true), Some(false)] {
                let expected = (status == Some(false)).then(|| InfoUpdateTarget::Program {
                    window: "program-window".into(),
                    process: node.identity,
                    application,
                });
                assert_eq!(
                    process_update_target(&popup.window, &node, status),
                    expected
                );
            }
        }
    }
    for executable in [
        None,
        Some("/usr/bin/bash".into()),
        Some("/fixture/not-codex".into()),
    ] {
        node.executable = executable;
        assert!(process_update_target(&popup.window, &node, Some(false)).is_none());
    }
    node.executable = Some("/fixture/fish".into());
    for mutation in 0..4 {
        let mut window = popup.window.clone();
        let mut node = node.clone();
        match mutation {
            0 => window.id.clear(),
            1 => window.class = "another-terminal".into(),
            2 => node.identity.pid = 1,
            _ => node.identity.start_ticks = 0,
        }
        assert!(process_update_target(&window, &node, Some(false)).is_none());
    }
}

#[test]
fn copyq_update_target_is_only_the_main_window_owner_independent_of_build_status() {
    let InfoTarget::Window(mut popup) = window("copyq-window") else {
        unreachable!();
    };
    popup.window.pid = Some(123);
    let mut node = ProcessInfoNode {
        identity: ProcessIdentity {
            pid: 123,
            start_ticks: 456,
        },
        parent_pid: 3140,
        depth: 2,
        name: "copyq".into(),
        script_name: None,
        header: "copyq (pid 123) [window owner]".into(),
        executable_error: None,
        cwd_error: None,
        raw_argv0: None,
        executable: Some("/fixture/copyq".into()),
        executable_identity: None,
        cwd: None,
        command_line: None,
    };
    for status in [None, Some(true), Some(false)] {
        for executable in ["/fixture/copyq", "/fixture/copyq (deleted)"] {
            node.executable = Some(executable.into());
            assert_eq!(
                process_update_target(&popup.window, &node, status),
                Some(InfoUpdateTarget::CopyQ(node.identity))
            );
        }
    }
    node.identity.pid += 1;
    assert!(process_update_target(&popup.window, &node, Some(false)).is_none());
    node.identity.pid -= 1;
    node.identity.start_ticks = 0;
    assert!(process_update_target(&popup.window, &node, Some(false)).is_none());
    node.identity.start_ticks = 456;
    for executable in [
        None,
        Some("/usr/bin/bash".into()),
        Some("/usr/bin/not-copyq".into()),
    ] {
        node.executable = executable;
        assert!(process_update_target(&popup.window, &node, Some(false)).is_none());
    }
}

#[test]
fn window_and_console_info_follow_the_requested_field_order_without_duplicates() {
    let InfoTarget::Window(mut popup) = window("deduplicated-info") else {
        unreachable!();
    };
    popup.window.pid = Some(1234);
    popup.window.exe_path = Some("/usr/bin/test-app".into());
    let node = ProcessInfoNode {
        identity: ProcessIdentity {
            pid: 1234,
            start_ticks: 42,
        },
        parent_pid: 1,
        depth: 0,
        name: "test-app".into(),
        script_name: None,
        header: "test-app (pid 1234)".into(),
        executable_error: None,
        cwd_error: None,
        raw_argv0: None,
        executable: popup.window.exe_path.clone(),
        executable_identity: None,
        cwd: None,
        command_line: Some("test-app".into()),
    };
    let InfoTarget::App(application) = app("/test/test-app.desktop") else {
        unreachable!();
    };
    let version = crate::windows::versions::ProcessVersion {
        package_target: Some(crate::windows::versions::PackageTarget {
            name: "test-app".into(),
            inferred: false,
        }),
        ..Default::default()
    };
    for (version, pending) in [(None, true), (None, false), (Some(&version), false)] {
        for include_window in [false, true] {
            let mut versions = process_version_rows("Application", version, pending);
            append_desktop_entry_rows(
                &mut versions,
                desktop_entry_rows(Some(&application.app), Some(true), pending, None),
            );
            let mut rows = Vec::new();
            let mut expected = Vec::new();
            if include_window {
                rows.extend(window_info_rows(&popup.window, Vec::new()));
                expected.extend([
                    "Applicationlauncher title",
                    "Raw window title",
                    "Application key",
                    "Class",
                    "Window ID",
                    "Geometry",
                    "Minimized",
                    "Last activated",
                    "Activation sequence",
                ]);
            }
            let combined = process_info_rows(&popup.window, &node, versions.clone());
            let mut split = process_info_rows(&popup.window, &node, Vec::new());
            append_process_version_rows(&mut split, versions);
            assert_eq!(
                combined
                    .iter()
                    .map(|row| (&row.label, &row.value, row.scope, row.binary_is_current))
                    .collect::<Vec<_>>(),
                split
                    .iter()
                    .map(|row| (&row.label, &row.value, row.scope, row.binary_is_current))
                    .collect::<Vec<_>>()
            );
            rows.extend(combined);
            expected.extend([
                "Process name",
                "PID",
                "Running executable image original path",
                VERSION_FIELD_LABEL,
                "Command line",
                "Working directory",
                "Parent PID",
                "Process start (ticks since boot)",
                "Name",
                "Type",
                "Capabilities",
                "Comment",
                "Description",
                "Application languages (on disk)",
                "Uncompiled changes",
            ]);
            expected.push(LATEST_VERSION_FIELD_LABEL);
            if pending {
                expected.push("Package");
            }
            if version.is_some() {
                expected.push("Latest version (Pacman/AUR)");
            }
            expected.extend(["Launch chain", "Desktop file", "Icon path"]);
            assert_eq!(
                rows.iter()
                    .map(|row| row.label.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            for (label, expected) in [
                ("PID", "1234"),
                (
                    "Running executable image original path",
                    "/usr/bin/test-app",
                ),
                ("Desktop file", "/test/test-app.desktop"),
            ] {
                let matching: Vec<_> = rows.iter().filter(|row| row.label == label).collect();
                assert_eq!(matching.len(), 1, "{label}");
                assert_eq!(matching[0].value, expected);
            }
            assert!(rows.iter().all(|row| !row.separator_before));
            assert!(!rows.iter().any(|row| matches!(
                row.label.as_str(),
                "Command summary"
                    | "Installed package"
                    | "Process desktop file"
                    | "Window PID"
                    | "Window executable"
                    | "Window executable path"
                    | "Pinned"
                    | "Identification"
                    | "Source checkout"
            )));
        }
    }
}

#[test]
fn window_info_height_fits_loading_and_loaded_content_but_not_later_updates() {
    let ctx = egui::Context::default();
    let mut popups = InfoPopups::default();
    popups.open(window("height")).unwrap();
    let popup = &mut popups.items[0];
    let mut data = InfoPopupData {
        title: "Window Info".into(),
        heading: "nvtop - Terminal".into(),
        subtitle: "Process details".into(),
        scroll_sensitivity: 1.0,
        rows: Vec::new(),
        process_tree: None,
    };
    let mut measure = |ready, data: &InfoPopupData| {
        let mut size = [0.0; 2];
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            size = popup.window_initial_size(ctx, data, ready);
        });
        size
    };
    let loading = measure(false, &data);
    data.rows = (0..40)
        .map(|index| InfoPopupRow {
            label: format!("Metadata {index}"),
            scope: InfoFieldScope::Neutral,
            value: "Value".into(),
            separator_before: false,
            binary_is_current: None,
        })
        .collect();
    assert_eq!(measure(false, &data), loading);
    let loaded = measure(true, &data);
    assert_eq!(loaded[0], 1200.0);
    assert!(loaded[1] > loading[1], "{loading:?} -> {loaded:?}");
    data.rows.clear();
    assert_eq!(measure(true, &data), loaded);
    assert_eq!(measure(false, &data), loaded);
}

#[test]
fn info_only_root_sends_title_commands_only_when_the_title_changes() {
    let mut popups = InfoPopups::default();
    popups.open_in_root(window("terminal")).unwrap();
    let popup = &mut popups.items[0];
    let ctx = egui::Context::default();
    for (title, expected) in [
        ("Window Info: Terminal", true),
        ("Window Info: Terminal", false),
        ("Window Info: Renamed", true),
        ("Window Info: Renamed", false),
    ] {
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            popup.update_root_title(ctx, title)
        });
        assert_eq!(
            output.viewport_output[&egui::ViewportId::ROOT].commands.iter().any(
                |command| matches!(command, egui::ViewportCommand::Title(value) if value == title)
            ),
            expected
        );
    }
}

#[test]
fn info_only_root_is_reused_and_can_move_to_a_child_when_opening_the_launcher() {
    let mut popups = InfoPopups::default();
    assert_eq!(
        popups.open_in_root(window("first")).unwrap(),
        egui::ViewportId::ROOT
    );
    assert_eq!(
        popups.open_in_root(window("first")).unwrap(),
        egui::ViewportId::ROOT
    );
    assert_eq!(popups.items.len(), 1);
    let second = popups.open_in_root(window("second")).unwrap();
    assert_ne!(second, egui::ViewportId::ROOT);
    popups.detach_root();
    assert_eq!(popups.items.len(), 2);
    assert!(
        popups
            .items
            .iter()
            .all(|popup| popup.id != egui::ViewportId::ROOT)
    );
    assert_eq!(popups.open(window("second")).unwrap(), second);
    let first = popups.open(window("first")).unwrap();
    assert_ne!(first, second);
    assert_eq!(popups.items.len(), 2);
}

#[test]
fn failed_info_requests_reuse_an_error_viewer_without_replacing_other_targets() {
    let mut popups = InfoPopups::default();
    let error = popups
        .open_in_root(InfoTarget::Error("Window closed".into()))
        .unwrap();
    assert_eq!(error, egui::ViewportId::ROOT);
    assert_eq!(
        popups
            .open_in_root(InfoTarget::Error("Window closed".into()))
            .unwrap(),
        error
    );
    let other = popups.open_in_root(window("still-open")).unwrap();
    assert_ne!(other, error);
    assert_eq!(popups.items.len(), 2);
}

#[test]
fn show_info_keeps_distinct_windows_and_applications_open_independently() {
    let mut popups = InfoPopups::default();
    let first = popups.open(window("first")).unwrap();
    let second = popups.open(window("second")).unwrap();
    let app_a = popups.open(app("/test/a.desktop")).unwrap();
    let app_b = popups.open(app("/test/b.desktop")).unwrap();
    assert_eq!(HashSet::from([first, second, app_a, app_b]).len(), 4);
    assert_eq!(popups.items.len(), 4);
    let InfoTarget::Window(state) = &popups.items[0].target else {
        panic!("The first information window was replaced");
    };
    assert_eq!(state.window.id, "first");
    assert!(popups.close(second));
    assert_eq!(popups.items.len(), 3);
    assert_eq!(popups.items[0].id, first);
    assert!(popups.items.iter().any(|popup| popup.id == app_a));
    assert!(popups.items.iter().any(|popup| popup.id == app_b));
}

#[test]
fn focusing_launcher_cancels_old_info_focus_without_closing_or_resetting_popups() {
    let mut popups = InfoPopups::default();
    let first = popups.open(window("first")).unwrap();
    let second = popups.open(app("/test/a.desktop")).unwrap();
    popups.items[0].initial_size = Some([1200.0, 620.0]);
    popups.cancel_focus_requests();
    assert_eq!(popups.items.len(), 2);
    assert_eq!(popups.items[0].id, first);
    assert_eq!(popups.items[1].id, second);
    assert_eq!(popups.items[0].initial_size, Some([1200.0, 620.0]));
    assert!(
        popups
            .items
            .iter()
            .all(|popup| !popup.focus_requested.load(Ordering::Relaxed))
    );

    assert_eq!(popups.open(window("first")).unwrap(), first);
    assert!(
        popups
            .items
            .last()
            .unwrap()
            .focus_requested
            .load(Ordering::Relaxed)
    );
}

#[test]
fn reopening_same_info_target_preserves_state_and_requests_focus_only_on_demand() {
    let mut popups = InfoPopups::default();
    let first = popups.open(window("first")).unwrap();
    let focus = popups.items[0].focus_requested.clone();
    assert!(focus.swap(false, Ordering::Relaxed));
    let InfoTarget::Window(state) = &mut popups.items[0].target else {
        unreachable!();
    };
    state.window.title = "Retained snapshot".into();
    popups.open(window("second")).unwrap();
    assert!(!focus.load(Ordering::Relaxed));
    assert_eq!(popups.open(window("first")).unwrap(), first);
    assert_eq!(popups.items.len(), 2);
    let reopened = popups.items.last().unwrap();
    assert!(Arc::ptr_eq(&focus, &reopened.focus_requested));
    assert!(focus.load(Ordering::Relaxed));
    let InfoTarget::Window(state) = &reopened.target else {
        unreachable!();
    };
    assert_eq!(state.window.title, "Retained snapshot");
    popups.close_last();
    assert!(!popups.items.iter().any(|popup| popup.id == first));
}

#[test]
fn reopening_same_application_reuses_its_info_window_and_keeps_loaded_metadata_and_size() {
    let mut popups = InfoPopups::default();
    let first = popups.open(app("/test/a.desktop")).unwrap();
    let focus = popups.items[0].focus_requested.clone();
    assert!(focus.swap(false, Ordering::Relaxed));
    let popup = &mut popups.items[0];
    popup.initial_size = Some([1200.0, 620.0]);
    popup.initial_size_ready = true;
    let InfoTarget::App(state) = &mut popup.target else {
        unreachable!()
    };
    state.metadata = Some(crate::windows::versions::ApplicationInfo {
        version: Some("Retained metadata".into()),
        ..Default::default()
    });
    popups.open(app("/test/b.desktop")).unwrap();
    assert_eq!(popups.open(app("/test/a.desktop")).unwrap(), first);
    assert_eq!(popups.items.len(), 2);
    let reopened = popups.items.last().unwrap();
    assert!(Arc::ptr_eq(&focus, &reopened.focus_requested));
    assert!(focus.load(Ordering::Relaxed));
    assert_eq!(reopened.initial_size, Some([1200.0, 620.0]));
    assert!(reopened.initial_size_ready);
    let InfoTarget::App(state) = &reopened.target else {
        unreachable!()
    };
    assert_eq!(
        state.metadata.as_ref().unwrap().version.as_deref(),
        Some("Retained metadata")
    );
}

#[test]
fn delayed_info_close_events_cannot_close_a_reopened_target() {
    let mut popups = InfoPopups::default();
    let old = popups.open(window("first")).unwrap();
    let other = popups.open(window("second")).unwrap();
    assert!(popups.close(old));
    let reopened = popups.open(window("first")).unwrap();
    assert_ne!(old, reopened);
    assert!(!popups.close(old));
    assert_eq!(popups.items.len(), 2);
    assert!(popups.items.iter().any(|popup| popup.id == other));
    assert!(popups.items.iter().any(|popup| popup.id == reopened));
}

#[test]
fn info_popup_limit_does_not_replace_existing_windows_or_prevent_refocusing() {
    let mut popups = InfoPopups::default();
    let first = popups.open(app("first.desktop")).unwrap();
    for index in 1..MAX_INFO_POPUPS {
        popups.open(app(&format!("{index}.desktop"))).unwrap();
    }
    assert!(popups.open(app("over-limit.desktop")).is_err());
    assert_eq!(popups.items.len(), MAX_INFO_POPUPS);
    assert_eq!(popups.open(app("first.desktop")).unwrap(), first);
    assert!(popups.close(first));
    assert!(popups.open(app("over-limit.desktop")).is_ok());
}
