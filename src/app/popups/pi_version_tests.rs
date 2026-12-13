use super::*;
use crate::windows::versions::{
    NodeApplication, NpmTarget, PiBuildEvidence, PiBuildStatus, ProcessVersion,
};

fn pi_version(build: Option<PiBuildEvidence>) -> ProcessVersion {
    ProcessVersion {
        runtime_name: Some("Node.js"),
        application: Some(NodeApplication {
            package: "@earendil-works/pi-coding-agent".into(),
            installed_version: "0.84.2".into(),
            entry_point: "/fixture/pi/dist/cli.js".into(),
            manifest: "/fixture/pi/package.json".into(),
            identification: "Synthetic presentation fixture; no files are inspected",
        }),
        application_build: build,
        ..Default::default()
    }
}

fn build(status: PiBuildStatus, code_matches: bool, extensions_match: bool) -> PiBuildEvidence {
    PiBuildEvidence {
        status,
        running_version: Some("0.84.2".into()),
        running_sdk: Some("a".repeat(64)),
        latest_sdk: Some(if code_matches { "A" } else { "b" }.repeat(64)),
        running_extensions: Some("c".repeat(64)),
        latest_extensions: Some(if extensions_match { "C" } else { "d" }.repeat(64)),
        ..Default::default()
    }
}

fn row<'a>(rows: &'a [InfoPopupRow], label: &str) -> &'a InfoPopupRow {
    let matches: Vec<_> = rows.iter().filter(|row| row.label == label).collect();
    assert_eq!(matches.len(), 1, "expected one {label}");
    matches[0]
}

#[test]
fn pi_update_targets_only_the_node_host_with_a_verified_restart_required() {
    let InfoTarget::Window(mut popup) = super::tests::window("pi-window") else {
        unreachable!();
    };
    popup.window.pid = Some(10);
    popup.window.class = "xfce4-terminal".into();
    let mut pi = super::tests::desktop_process(20, "pi");
    pi.executable = Some("/usr/bin/node (deleted)".into());
    pi.raw_argv0 = Some("pi".into());
    pi.command_line = Some("pi".into());
    let target = |node: &ProcessInfoNode, version: &ProcessVersion| {
        process_version_update_target(&popup.window, node, Some(version))
    };
    for (status, eligible) in [
        (PiBuildStatus::RestartRequired, true),
        (PiBuildStatus::Current, false),
        (PiBuildStatus::InstallationUpdateRequired, false),
        (PiBuildStatus::Unknown, false),
    ] {
        let version = pi_version(Some(build(status, false, true)));
        assert_eq!(
            target(&pi, &version),
            eligible.then(|| InfoUpdateTarget::Program {
                window: popup.window.id.clone(),
                process: pi.identity,
                application: InfoProgram::Pi,
            })
        );
    }
    let verified = pi_version(Some(build(PiBuildStatus::RestartRequired, true, false)));
    assert!(target(&pi, &verified).is_some());
    let mut node_only = pi_version(None);
    node_only.running_latest_binary = Some(false);
    assert!(target(&pi, &node_only).is_none());
    for (exe, argv0, command) in [
        ("/usr/bin/node", "node", "node other.js"),
        ("/usr/bin/node", "pi", "pi other.js"),
        ("/usr/bin/bash", "pi", "pi"),
    ] {
        let mut unrelated = pi.clone();
        unrelated.executable = Some(exe.into());
        unrelated.raw_argv0 = Some(argv0.into());
        unrelated.command_line = Some(command.into());
        assert!(target(&unrelated, &verified).is_none());
    }
    popup.window.class = "other-terminal".into();
    assert!(process_version_update_target(&popup.window, &pi, Some(&verified)).is_none());
}

#[test]
fn pi_version_rows_combine_code_fingerprints_without_borrowing_extension_status() {
    for (status, code_matches, extensions_match) in [
        (PiBuildStatus::Current, true, true),
        (PiBuildStatus::RestartRequired, true, false),
        (PiBuildStatus::RestartRequired, false, true),
        (PiBuildStatus::RestartRequired, false, false),
        (PiBuildStatus::InstallationUpdateRequired, false, false),
    ] {
        let build = build(status, code_matches, extensions_match);
        let expected_installed = format!("0.84.2 ({})", build.latest_sdk.as_ref().unwrap());
        let version = pi_version(Some(build));
        let rows = application_version_rows("Application", Some(&version), false);
        let running = row(&rows, "Running version (code fingerprint)");
        assert_eq!(running.value, format!("0.84.2 ({})", "a".repeat(64)));
        assert_eq!(running.scope, InfoFieldScope::RunningInstance);
        assert_eq!(running.binary_is_current, Some(code_matches));
        let installed = row(&rows, "Installed version (code fingerprint)");
        assert_eq!(installed.value, expected_installed);
        assert_eq!(installed.scope, InfoFieldScope::Installation);
        assert_eq!(installed.binary_is_current, None);
        let extensions = row(&rows, "Running extensions fingerprint");
        assert_eq!(extensions.value, "c".repeat(64));
        assert_eq!(extensions.binary_is_current, Some(extensions_match));
        assert_eq!(
            row(&rows, "Latest extensions fingerprint").binary_is_current,
            None
        );
        for removed in [
            "Running version",
            "Installed version",
            "Running code fingerprint",
            "Latest installed code fingerprint",
        ] {
            assert!(!rows.iter().any(|row| row.label == removed), "{removed}");
        }
    }
}

#[test]
fn pi_version_rows_show_running_and_installed_fork_versions() {
    let mut build = build(PiBuildStatus::RestartRequired, false, true);
    build.running_fork_version = Some("0.84.2-fork1.2.9-0".into());
    build.latest_fork_version = Some("0.84.2-fork1.2.9-1".into());
    let mut version = pi_version(Some(build));
    version.application_npm_target = NpmTarget::package("@earendil-works/pi-coding-agent");
    let latest_npm = "@earendil-works/pi-coding-agent 1.8.0 (npm latest)";
    version.application_latest_npm_version = Some(latest_npm.into());

    let rows = application_version_rows("Application", Some(&version), false);
    assert_eq!(
        row(&rows, "Running version (code fingerprint)").value,
        format!("0.84.2-fork1.2.9-0 ({})", "a".repeat(64))
    );
    assert_eq!(
        row(&rows, "Installed version (code fingerprint)").value,
        format!("0.84.2-fork1.2.9-1 ({})", "b".repeat(64))
    );
    assert_eq!(row(&rows, "Latest package version (npm)").value, latest_npm);
}

#[test]
fn pi_version_rows_keep_stale_running_identity_neutral_without_mispairing_installed_hashes() {
    let mut build = build(PiBuildStatus::Unknown, false, false);
    build.running_version = Some("0.84.1".into());
    build.running_fork_version = Some("0.84.1-fork1.2.8-3".into());
    build.latest_fork_version = Some("0.84.2-fork1.2.9-1".into());
    build.reason = "Selected installed Pi and receipt's latest installation differ".into();
    let version = pi_version(Some(build));
    let rows = application_version_rows("Application", Some(&version), false);
    let running = row(&rows, "Running version (code fingerprint)");
    assert_eq!(
        running.value,
        format!("0.84.1-fork1.2.8-3 ({})", "a".repeat(64))
    );
    assert_eq!(running.binary_is_current, None);
    let installed = row(&rows, "Installed version (code fingerprint)");
    assert_eq!(installed.value, "0.84.2 (Unknown)");
    assert_eq!(installed.binary_is_current, None);
    assert!(!rows.iter().any(|row| row.value.contains(&"b".repeat(64))));
    assert_eq!(
        row(&rows, "Running extensions fingerprint").binary_is_current,
        None
    );
}

#[test]
fn pi_version_rows_handle_missing_and_invalid_fingerprints_without_false_colour() {
    for bad in [
        None,
        Some(String::new()),
        Some("a".repeat(63)),
        Some("a".repeat(65)),
        Some("g".repeat(64)),
    ] {
        for running_is_bad in [true, false] {
            let mut build = build(PiBuildStatus::Current, true, true);
            if running_is_bad {
                build.running_sdk = bad.clone();
            } else {
                build.latest_sdk = bad.clone();
            }
            let version = pi_version(Some(build));
            let rows = application_version_rows("Application", Some(&version), false);
            let running = row(&rows, "Running version (code fingerprint)");
            assert_eq!(running.binary_is_current, None);
            assert_eq!(
                row(
                    &rows,
                    if running_is_bad {
                        "Running version (code fingerprint)"
                    } else {
                        "Installed version (code fingerprint)"
                    }
                )
                .value,
                "0.84.2 (Unknown)"
            );
        }
    }
    let version = pi_version(None);
    let rows = application_version_rows("Application", Some(&version), false);
    let running = row(&rows, "Running version (code fingerprint)");
    assert_eq!(
        running.value,
        "Unknown (installed metadata does not prove the loaded version) (Unknown)"
    );
    assert_eq!(running.binary_is_current, None);
    assert_eq!(
        row(&rows, "Installed version (code fingerprint)").value,
        "0.84.2 (Unknown)"
    );
}

#[test]
fn pi_version_rows_do_not_reformat_unrelated_node_applications() {
    let mut version = pi_version(Some(build(PiBuildStatus::Current, true, true)));
    version.application.as_mut().unwrap().package = "@fixture/other-application".into();
    let rows = application_version_rows("Application", Some(&version), false);
    assert_eq!(row(&rows, "Running version").value, "0.84.2");
    assert_eq!(row(&rows, "Installed version").value, "0.84.2");
    assert!(!rows.iter().any(|row| row.label.contains("fingerprint")));
}

fn frame(
    ctx: &egui::Context,
    data: &InfoPopupData,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, egui::text_edit::TextEditOutput) {
    let mut editor = None;
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                editor = crate::popups::render_info_popup_scroll_area(ui, data)
                    .inner
                    .0
                    .into_iter()
                    .next();
            });
        },
    );
    (output, editor.unwrap())
}

#[test]
fn pi_version_rows_render_and_copy_full_fingerprints_with_independent_colours() {
    for scale in [1.0, 2.0] {
        for code_matches in [true, false] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            let version = pi_version(Some(build(
                PiBuildStatus::RestartRequired,
                code_matches,
                !code_matches,
            )));
            let data = InfoPopupData {
                title: "Pi information".into(),
                heading: "Pi".into(),
                subtitle: String::new(),
                scroll_sensitivity: 1.0,
                rows: application_version_rows("Application", Some(&version), false),
                process_tree: None,
            };
            let (_, editor) = frame(&ctx, &data, Vec::new());
            let job = &editor.galley.job;
            let green = egui::Color32::from_rgb(130, 225, 145);
            let red = egui::Color32::from_rgb(255, 110, 110);
            for (label, colour) in [
                (
                    "Running version (code fingerprint)",
                    if code_matches { green } else { red },
                ),
                ("Installed version (code fingerprint)", egui::Color32::WHITE),
                (
                    "Running extensions fingerprint",
                    if code_matches { red } else { green },
                ),
            ] {
                let value = &row(&data.rows, label).value;
                let label_start = job.text.find(label).unwrap();
                let value_start = label_start + job.text[label_start..].find(value).unwrap();
                let section = job
                    .sections
                    .iter()
                    .find(|section| section.byte_range.contains(&value_start))
                    .unwrap();
                assert_eq!(section.format.color, colour, "{label}");
            }
            for row in &data.rows {
                assert!(job.text.contains(&row.value), "{}", row.label);
            }
            let expected = job.text.clone();
            let mut state = editor.state;
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(expected.chars().count()),
                )));
            state.store(&ctx, editor.response.id);
            ctx.memory_mut(|memory| memory.request_focus(editor.response.id));
            let (output, _) = frame(&ctx, &data, vec![egui::Event::Copy]);
            assert!(output.platform_output.commands.iter().any(|command| matches!(command, egui::OutputCommand::CopyText(text) if text == &expected)));
        }
    }
}
