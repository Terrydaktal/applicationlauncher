use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::{
    HistoryEntry, OutputGeometry, RestoreOutcomeStatus, RestoreReport, RestoreSpec, SnapshotDetail,
    TrackedWindow, WindowGeometry, WindowRestoreOutcome, app_key, now_ms,
};

const GEOMETRY_TOLERANCE: i32 = 2;

#[derive(Clone, Debug)]
pub(crate) struct PendingRestore {
    pub wanted: TrackedWindow,
    pub restore: RestoreSpec,
    pub outcome_index: usize,
    pub expected_window_id: Option<String>,
    pub launched: bool,
    pub allow_recreated_tmux: bool,
    pub partial_note: Option<String>,
}

#[derive(Debug)]
pub(crate) struct PreparedRestore {
    pub report: RestoreReport,
    pub pending: Vec<PendingRestore>,
    pub baseline_ids: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LayoutTarget {
    pub geometry: Option<WindowGeometry>,
    pub output_name: Option<String>,
    pub adjustment: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowAssignment {
    pub pending_index: usize,
    pub window_id: String,
    pub ambiguous: bool,
}

pub fn restore_snapshot(snapshot: &SnapshotDetail, current: &[TrackedWindow]) -> RestoreReport {
    prepare_workspace_restore(snapshot, current).report
}

pub(crate) fn prepare_workspace_restore(
    snapshot: &SnapshotDetail,
    current: &[TrackedWindow],
) -> PreparedRestore {
    if snapshot.tmux.is_empty() {
        return prepare_restore_specs(&snapshot.windows, current);
    }
    let mut specifications = snapshot.windows.clone();
    let mut shared = super::workspace_tmux::SharedWindows::new();
    let mut refused = HashMap::new();
    let mut tmux_outcomes = Vec::new();
    let mut rebuilt = Vec::new();
    let mut sessions: Vec<_> = snapshot
        .tmux
        .iter()
        .map(|session| {
            let has_viewer = snapshot.windows.iter().any(|(_, row)| {
                effective_terminal_kind(row) == Some("tmux")
                    && row
                        .tmux_session
                        .as_ref()
                        .is_some_and(|saved| super::tmux::same_session(saved, &session.identity))
            });
            (session, has_viewer)
        })
        .collect();
    // A window linked into both a viewed and a detached session must start only once,
    // under the session that will actually provide terminal defaults.
    sessions.sort_by_key(|(_, viewed)| !viewed);
    for (session, has_viewer) in sessions {
        let outcome = super::workspace_tmux::restore_inner(session, &mut shared, has_viewer);
        let title = format!("tmux: {}", session.identity.session_name);
        let associated = specifications.iter_mut().filter(|(_, row)| {
            row.tmux_session
                .as_ref()
                .is_some_and(|saved| super::tmux::same_session(saved, &session.identity))
        });
        match outcome {
            Ok(restored) => {
                for (_, row) in associated {
                    row.tmux_session = Some(restored.identity.clone());
                }
                if !super::tmux::same_session(&session.identity, &restored.identity) {
                    rebuilt.push(restored);
                }
            }
            Err(error) => {
                for (window, _) in associated {
                    refused.insert(window.id.clone(), error.clone());
                }
                tmux_outcomes.push(WindowRestoreOutcome {
                    title,
                    saved_window_id: String::new(),
                    restored_window_id: None,
                    status: RestoreOutcomeStatus::Failed,
                    detail: error,
                });
            }
        }
    }
    let mut prepared = prepare_restore_specs_with_refusals(&specifications, current, &refused);
    super::workspace_tmux::start_viewed_programs(&mut rebuilt, Duration::from_secs(5));
    for restored in rebuilt {
        tmux_outcomes.push(WindowRestoreOutcome {
            title: format!("tmux: {}", restored.identity.session_name),
            saved_window_id: String::new(), restored_window_id: None,
            status: RestoreOutcomeStatus::Adjusted,
            detail: if restored.issues.is_empty() {
                "Rebuilt tmux windows and panes and requested their programs; program readiness and scrollback were not restored or verified".into()
            } else { restored.issues.join("; ") },
        });
    }
    for outcome in &tmux_outcomes {
        if outcome.status == RestoreOutcomeStatus::Failed {
            prepared
                .report
                .failures
                .push(format!("{}: {}", outcome.title, outcome.detail));
        }
    }
    prepared.report.outcomes.extend(tmux_outcomes);
    prepared
}

pub fn restore_entries(entries: &[HistoryEntry], current: &[TrackedWindow]) -> RestoreReport {
    let specs = entries
        .iter()
        .map(|entry| (entry.window.clone(), entry.restore.clone()))
        .collect::<Vec<_>>();
    prepare_restore_specs(&specs, current).report
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum LaunchUnavailableCode {
    UnsupportedTerminalKind,
    MissingSshArguments,
    MissingTmuxSession,
    MissingExecutable,
    MissingDesktopEntry,
    NonLaunchableDesktopEntry,
}

#[derive(Debug)]
struct LaunchUnavailable {
    code: LaunchUnavailableCode,
    detail: String,
}

impl fmt::Display for LaunchUnavailable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

struct LaunchPlan {
    program: PathBuf,
    arguments: Vec<OsString>,
    description: String,
    recreates_tmux: bool,
    partial_note: Option<String>,
    tmux_socket: Option<String>,
}

impl LaunchPlan {
    fn run(self) -> Result<(), String> {
        if let Some(socket) = &self.tmux_socket {
            super::tmux::ensure_socket_parent(socket)?;
        }
        let mut command = Command::new(&self.program);
        command.args(self.arguments);
        crate::process::spawn_and_reap(command).map_err(|err| {
            format!(
                "Could not launch {} with {}: {err}",
                self.description,
                self.program.display()
            )
        })
    }
}

pub(crate) fn unavailable_reason(restore: &RestoreSpec) -> Option<LaunchUnavailableCode> {
    launch_plan(restore).err().map(|error| error.code)
}

pub(crate) fn prepare_restore_specs(
    specs: &[(TrackedWindow, RestoreSpec)],
    current: &[TrackedWindow],
) -> PreparedRestore {
    prepare_restore_specs_with_refusals(specs, current, &HashMap::new())
}

fn prepare_restore_specs_with_refusals(
    specs: &[(TrackedWindow, RestoreSpec)],
    current: &[TrackedWindow],
    refused: &HashMap<String, String>,
) -> PreparedRestore {
    let baseline_ids = current.iter().map(|window| window.id.clone()).collect();
    let existing = assign_windows(specs, current, &HashSet::new(), |_| false);
    let existing_by_spec = existing
        .into_iter()
        .map(|assignment| (assignment.pending_index, assignment))
        .collect::<HashMap<_, _>>();
    let mut report = RestoreReport {
        started_at_ms: now_ms(),
        ..Default::default()
    };
    let mut pending = Vec::new();
    for (index, (wanted, restore)) in specs.iter().enumerate() {
        let outcome_index = report.outcomes.len();
        if let Some(reason) = refused.get(&wanted.id) {
            report.failures.push(format!("{}: {reason}", wanted.title));
            report.outcomes.push(WindowRestoreOutcome {
                title: wanted.title.clone(),
                saved_window_id: wanted.id.clone(),
                status: RestoreOutcomeStatus::Failed,
                restored_window_id: None,
                detail: reason.clone(),
            });
            continue;
        }
        if let Some(existing) = existing_by_spec.get(&index) {
            report.matched += 1;
            report.outcomes.push(WindowRestoreOutcome {
                title: wanted.title.clone(),
                saved_window_id: wanted.id.clone(),
                restored_window_id: Some(existing.window_id.clone()),
                status: RestoreOutcomeStatus::Pending,
                detail: if existing.ambiguous {
                    "Matched an existing window deterministically, but multiple candidates had equal metadata"
                        .into()
                } else {
                    "Matched an existing window; verified layout is pending".into()
                },
            });
            pending.push(PendingRestore {
                wanted: wanted.clone(),
                restore: restore.clone(),
                outcome_index,
                expected_window_id: Some(existing.window_id.clone()),
                launched: false,
                allow_recreated_tmux: false,
                partial_note: None,
            });
            continue;
        }
        if restore.terminal_kind.is_none()
            && restore
                .job
                .as_ref()
                .and_then(super::jobs::SavedTerminalJob::companion)
                == Some(wanted.id.as_str())
            && specs.iter().any(|(_, other)| {
                other.terminal_kind.is_some()
                    && other
                        .job
                        .as_ref()
                        .or_else(|| other.tmux_pane.as_ref()?.job.as_ref())
                        .is_some_and(|job| job.companion() == Some(wanted.id.as_str()))
            })
        {
            report.outcomes.push(WindowRestoreOutcome {
                title: wanted.title.clone(),
                saved_window_id: wanted.id.clone(),
                status: RestoreOutcomeStatus::Pending,
                restored_window_id: None,
                detail:
                    "Waiting for the viewer's saved terminal job, not launching a second viewer"
                        .into(),
            });
            pending.push(PendingRestore {
                wanted: wanted.clone(),
                restore: restore.clone(),
                outcome_index,
                expected_window_id: None,
                launched: true,
                allow_recreated_tmux: false,
                partial_note: None,
            });
            continue;
        }
        let legacy_desktop =
            if restore.desktop_file.is_none() && wanted.class.eq_ignore_ascii_case("Tor Browser") {
                let mut spec = restore.clone();
                spec.desktop_file = super::model::restore_desktop_file(wanted);
                Some(spec)
            } else {
                None
            };
        match launch(legacy_desktop.as_ref().unwrap_or(restore)) {
            Ok((allow_recreated_tmux, partial_note)) => {
                report.launched += 1;
                report.outcomes.push(WindowRestoreOutcome {
                    title: wanted.title.clone(),
                    saved_window_id: wanted.id.clone(),
                    restored_window_id: None,
                    status: RestoreOutcomeStatus::Pending,
                    detail: "Launch requested; waiting for a new matching KWin window".into(),
                });
                pending.push(PendingRestore {
                    wanted: wanted.clone(),
                    restore: restore.clone(),
                    outcome_index,
                    expected_window_id: None,
                    launched: true,
                    allow_recreated_tmux,
                    partial_note,
                });
            }
            Err(err) => {
                let failure = format!("{}: {err}", wanted.title);
                report.failures.push(failure.clone());
                report.outcomes.push(WindowRestoreOutcome {
                    title: wanted.title.clone(),
                    saved_window_id: wanted.id.clone(),
                    restored_window_id: None,
                    status: RestoreOutcomeStatus::Failed,
                    detail: failure,
                });
            }
        }
    }
    report.in_progress = !pending.is_empty();
    if !report.in_progress {
        report.finished_at_ms = Some(now_ms());
    }
    PreparedRestore {
        report,
        pending,
        baseline_ids,
    }
}

pub(crate) fn assign_pending_windows(
    pending: &[PendingRestore],
    current: &[TrackedWindow],
    baseline_ids: &HashSet<String>,
    used_ids: &HashSet<String>,
) -> Vec<WindowAssignment> {
    let mut assignments = Vec::new();
    let mut used = used_ids.clone();
    let mut unresolved = Vec::new();
    for (index, item) in pending.iter().enumerate() {
        if let Some(expected) = item.expected_window_id.as_deref() {
            if !used.contains(expected) && current.iter().any(|window| window.id == expected) {
                used.insert(expected.to_string());
                assignments.push(WindowAssignment {
                    pending_index: index,
                    window_id: expected.to_string(),
                    ambiguous: false,
                });
            }
        } else {
            unresolved.push(index);
        }
    }
    let specs = unresolved
        .iter()
        .map(|index| {
            let item = &pending[*index];
            let mut restore = item.restore.clone();
            let missing_directory = item.launched
                && restore.terminal_kind.is_some()
                && restore_directory(restore.cwd.as_deref(), restore.agent.as_ref()).1;
            if item.launched
                && restore.tmux_session.is_none()
                && (missing_directory
                    || (restore.job.is_none()
                        && restore
                            .terminal_kind
                            .as_deref()
                            .is_some_and(|kind| shell_fallback(kind, restore.agent.as_ref()))))
            {
                restore.terminal_kind = Some("shell".into());
                restore.executable = None;
                restore.agent = None;
                restore.job = None;
                if restore
                    .cwd
                    .as_deref()
                    .is_none_or(|cwd| !expand_home(cwd).is_dir())
                {
                    restore.cwd = Some(home_directory().to_string_lossy().into_owned());
                }
            }
            (item.wanted.clone(), restore)
        })
        .collect::<Vec<_>>();
    let candidates = current
        .iter()
        .filter(|window| !baseline_ids.contains(&window.id) && !used.contains(&window.id))
        .cloned()
        .collect::<Vec<_>>();
    for mut assignment in assign_windows(&specs, &candidates, &used, |index| {
        pending[unresolved[index]].allow_recreated_tmux
    }) {
        assignment.pending_index = unresolved[assignment.pending_index];
        used.insert(assignment.window_id.clone());
        assignments.push(assignment);
    }
    assignments
}

fn assign_windows(
    specs: &[(TrackedWindow, RestoreSpec)],
    current: &[TrackedWindow],
    used_ids: &HashSet<String>,
    allow_recreated_tmux: impl Fn(usize) -> bool,
) -> Vec<WindowAssignment> {
    let mut pairs = Vec::new();
    let (mut current_restores, foreground): (Vec<_>, Vec<_>) = current
        .iter()
        .map(super::model::infer_restore_spec_with_process)
        .unzip();
    if specs
        .iter()
        .any(|(_, saved)| exact_agent_id(saved.agent.as_ref()).is_some())
    {
        let captures =
            super::restore_capture::inspect(current_restores.iter().enumerate().filter_map(
                |(index, restore)| {
                    let kind = restore.terminal_kind.as_deref()?;
                    super::restore_capture::agent_kind(kind).then_some((
                        index,
                        foreground[index]?,
                        kind,
                    ))
                },
            ));
        for (index, capture) in captures {
            current_restores[index].agent = Some(capture.agent);
        }
    }
    if specs.iter().any(|(_, saved)| saved.job.is_some()) {
        for (index, saved) in current_restores.iter_mut().enumerate() {
            let subject = if saved.terminal_kind.as_deref() == Some("unsupported") {
                foreground[index].zip(saved.cwd.as_ref().map(PathBuf::from))
            } else if current[index].class == "remote-viewer" {
                let pid = current[index].pid;
                std::fs::read_link(format!("/proc/{pid}/cwd"))
                    .ok()
                    .map(|cwd| (pid, cwd))
            } else {
                None
            };
            if let Some((pid, cwd)) = subject {
                saved.job = super::jobs::capture(pid, &cwd, current);
            }
        }
    }
    for (spec_index, (wanted, restore)) in specs.iter().enumerate() {
        for (window_index, window) in current
            .iter()
            .enumerate()
            .filter(|(_, window)| !used_ids.contains(&window.id))
        {
            if let Some(score) = window_match_score(
                wanted,
                restore,
                window,
                &current_restores[window_index],
                allow_recreated_tmux(spec_index),
            ) {
                pairs.push((score, spec_index, window.id.clone()));
            }
        }
    }
    pairs.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });
    let top_scores = pairs.iter().fold(HashMap::new(), |mut scores, pair| {
        scores
            .entry(pair.1)
            .and_modify(|score: &mut (i32, usize)| {
                if score.0 == pair.0 {
                    score.1 += 1;
                }
            })
            .or_insert((pair.0, 1));
        scores
    });
    let mut assigned_specs = HashSet::new();
    let mut assigned_windows = used_ids.clone();
    let mut assignments = Vec::new();
    for (score, spec_index, window_id) in pairs {
        if assigned_specs.contains(&spec_index) || assigned_windows.contains(&window_id) {
            continue;
        }
        assigned_specs.insert(spec_index);
        assigned_windows.insert(window_id.clone());
        let ambiguous = top_scores
            .get(&spec_index)
            .is_some_and(|(top, count)| *top == score && *count > 1);
        assignments.push(WindowAssignment {
            pending_index: spec_index,
            window_id,
            ambiguous,
        });
    }
    assignments
}

fn window_match_score(
    wanted: &TrackedWindow,
    restore: &RestoreSpec,
    current: &TrackedWindow,
    current_restore: &RestoreSpec,
    allow_recreated_tmux: bool,
) -> Option<i32> {
    if app_key(wanted) != app_key(current) {
        return None;
    }
    let wanted_is_ssh = is_ssh_restore(restore);
    let current_is_ssh = is_ssh_restore(current_restore);
    if wanted_is_ssh != current_is_ssh {
        return None;
    }
    if let Some(id) = exact_agent_id(restore.agent.as_ref())
        && exact_agent_id(current_restore.agent.as_ref()) != Some(id)
    {
        return None;
    }
    if let Some(job) = &restore.job
        && !current_restore
            .job
            .as_ref()
            .is_some_and(|current| job.same_job(current))
    {
        return None;
    }
    let wanted_tmux = effective_terminal_kind(restore) == Some("tmux");
    let current_tmux = effective_terminal_kind(current_restore) == Some("tmux");
    if wanted_tmux || current_tmux {
        let (Some(wanted), Some(current)) = (&restore.tmux_session, &current_restore.tmux_session)
        else {
            return None;
        };
        if !wanted_tmux
            || !current_tmux
            || !(super::tmux::same_session(wanted, current)
                || (allow_recreated_tmux && super::tmux::same_recreated_session(wanted, current)))
        {
            return None;
        }
    }
    if let (Some(wanted_args), Some(current_args)) = (
        restore.ssh_arguments.as_ref(),
        current_restore.ssh_arguments.as_ref(),
    ) && !wanted_args.is_empty()
        && !current_args.is_empty()
        && wanted_args != current_args
    {
        return None;
    }
    let mut score = 100;
    let wanted_title = stable_window_title(&wanted.title);
    let current_title = stable_window_title(&current.title);
    if !wanted_title.is_empty() && wanted_title == current_title {
        score += 1_000;
    }
    if wanted.class.eq_ignore_ascii_case(&current.class) {
        score += 40;
    }
    if !wanted.desktop_file_name.is_empty()
        && wanted
            .desktop_file_name
            .eq_ignore_ascii_case(&current.desktop_file_name)
    {
        score += 80;
    }
    let restore_terminal_kind = effective_terminal_kind(restore);
    let current_terminal_kind = effective_terminal_kind(current_restore);
    if restore_terminal_kind.is_some() {
        if restore_terminal_kind == current_terminal_kind {
            score += 500;
        } else if wanted.id != current.id && wanted_title != current_title {
            return None;
        }
        match (restore.cwd.as_deref(), current_restore.cwd.as_deref()) {
            (Some(wanted_cwd), Some(current_cwd)) if same_path(wanted_cwd, current_cwd) => {
                score += 800;
            }
            (Some(_), Some(_))
                if !wanted_tmux
                    && wanted_title != current_title
                    && exact_agent_id(restore.agent.as_ref()).is_none() =>
            {
                return None;
            }
            _ => {}
        }
    }
    if restore.executable.as_deref().and_then(executable_name)
        == current_restore
            .executable
            .as_deref()
            .and_then(executable_name)
        && restore.executable.is_some()
    {
        score += 120;
    }
    Some(score)
}

fn executable_name(path: &str) -> Option<&str> {
    Path::new(path).file_name()?.to_str()
}

fn exact_agent_id(agent: Option<&super::SavedAgent>) -> Option<(&'static str, &str)> {
    match agent? {
        super::SavedAgent::Codex { id, .. } => Some(("codex", id)),
        super::SavedAgent::Agy { id } => Some(("agy", id)),
        super::SavedAgent::Pi { id, .. } => Some(("pi", id)),
        super::SavedAgent::Unavailable => None,
    }
}

fn same_path(left: &str, right: &str) -> bool {
    expand_home(left) == expand_home(right)
}

fn stable_window_title(title: &str) -> String {
    let without_transient_frames = title
        .replace("[ . ] Action Required", "")
        .replace("[ ! ] Action Required", "");
    without_transient_frames
        .split(" - ")
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(" - ")
        .chars()
        .filter(|character| !matches!(*character as u32, 0x2800..=0x28ff))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(crate) fn current_output_geometries() -> Vec<OutputGeometry> {
    let output = crate::process::output_with_timeout(
        {
            let mut command = Command::new("kscreen-doctor");
            command.arg("-j");
            command
        },
        Duration::from_secs(2),
    );
    let Ok(output) = output else {
        return Vec::new();
    };
    let Ok(document) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return Vec::new();
    };
    parse_output_geometries(&document)
}

fn parse_output_geometries(document: &serde_json::Value) -> Vec<OutputGeometry> {
    let mut outputs = document["outputs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|output| output["enabled"].as_bool().unwrap_or(false))
        .filter_map(|output| {
            let scale = output["scale"].as_f64().unwrap_or(1.0).max(0.01);
            let width = (output["size"]["width"].as_f64()? / scale).round() as i32;
            let height = (output["size"]["height"].as_f64()? / scale).round() as i32;
            Some((
                output["priority"].as_i64().unwrap_or(i64::MAX),
                OutputGeometry {
                    name: output["name"].as_str()?.to_string(),
                    x: output["pos"]["x"].as_f64()?.round() as i32,
                    y: output["pos"]["y"].as_f64()?.round() as i32,
                    width,
                    height,
                    scale_milli: (scale * 1_000.0).round() as i32,
                },
            ))
        })
        .collect::<Vec<_>>();
    outputs.sort_by_key(|(priority, _)| *priority);
    outputs.into_iter().map(|(_, output)| output).collect()
}

fn saved_layout_geometry(wanted: &TrackedWindow) -> WindowGeometry {
    if wanted.maximized
        || wanted.maximized_horizontally
        || wanted.maximized_vertically
        || wanted.fullscreen
    {
        wanted.normal_geometry.unwrap_or(WindowGeometry {
            x: wanted.x,
            y: wanted.y,
            width: wanted.width,
            height: wanted.height,
        })
    } else {
        WindowGeometry {
            x: wanted.x,
            y: wanted.y,
            width: wanted.width,
            height: wanted.height,
        }
    }
}

pub(crate) fn layout_target(wanted: &TrackedWindow, outputs: &[OutputGeometry]) -> LayoutTarget {
    let saved_geometry = saved_layout_geometry(wanted);
    if !saved_geometry.is_valid() {
        return LayoutTarget {
            geometry: None,
            output_name: None,
            adjustment: Some("Saved geometry was unavailable".into()),
        };
    }
    if outputs.is_empty() {
        return LayoutTarget {
            geometry: Some(saved_geometry),
            output_name: (!wanted.output.is_empty()).then(|| wanted.output.clone()),
            adjustment: Some(
                "Current monitor topology was unavailable; used saved coordinates".into(),
            ),
        };
    }

    let target_output = outputs
        .iter()
        .find(|output| output.name == wanted.output)
        .or_else(|| {
            wanted.output_geometry.as_ref().and_then(|saved_output| {
                outputs.iter().max_by_key(|output| {
                    overlap_area(
                        WindowGeometry {
                            x: saved_output.x,
                            y: saved_output.y,
                            width: saved_output.width,
                            height: saved_output.height,
                        },
                        WindowGeometry {
                            x: output.x,
                            y: output.y,
                            width: output.width,
                            height: output.height,
                        },
                    )
                })
            })
        })
        .unwrap_or(&outputs[0]);

    let (geometry, adjusted) = if let Some(saved_output) = wanted
        .output_geometry
        .as_ref()
        .filter(|output| output.width > 0 && output.height > 0)
    {
        let geometry = WindowGeometry {
            x: map_axis(
                saved_geometry.x,
                saved_geometry.width,
                saved_output.x,
                saved_output.width,
                target_output.x,
                target_output.width,
            ),
            y: map_axis(
                saved_geometry.y,
                saved_geometry.height,
                saved_output.y,
                saved_output.height,
                target_output.y,
                target_output.height,
            ),
            width: saved_geometry.width.min(target_output.width).max(1),
            height: saved_geometry.height.min(target_output.height).max(1),
        };
        let adjusted = geometry != saved_geometry || saved_output.name != target_output.name;
        (geometry, adjusted)
    } else {
        let geometry = clamp_geometry(saved_geometry, target_output);
        (
            geometry,
            geometry != saved_geometry
                || (!wanted.output.is_empty() && wanted.output != target_output.name),
        )
    };
    LayoutTarget {
        geometry: Some(geometry),
        output_name: Some(target_output.name.clone()),
        adjustment: adjusted.then(|| {
            format!(
                "Translated saved geometry from {} to {} for the current monitor topology",
                wanted
                    .output_geometry
                    .as_ref()
                    .map(|output| output.name.as_str())
                    .unwrap_or(wanted.output.as_str()),
                target_output.name
            )
        }),
    }
}

fn map_axis(
    position: i32,
    size: i32,
    saved_origin: i32,
    saved_extent: i32,
    target_origin: i32,
    target_extent: i32,
) -> i32 {
    let target_size = size.min(target_extent).max(1);
    let saved_span = (saved_extent - size).max(0);
    let target_span = (target_extent - target_size).max(0);
    if saved_span == 0 {
        return target_origin;
    }
    let relative = (position - saved_origin).clamp(0, saved_span) as f64 / saved_span as f64;
    target_origin + (relative * target_span as f64).round() as i32
}

fn clamp_geometry(mut geometry: WindowGeometry, output: &OutputGeometry) -> WindowGeometry {
    geometry.width = geometry.width.min(output.width).max(1);
    geometry.height = geometry.height.min(output.height).max(1);
    geometry.x = geometry
        .x
        .clamp(output.x, output.x + output.width - geometry.width);
    geometry.y = geometry
        .y
        .clamp(output.y, output.y + output.height - geometry.height);
    geometry
}

fn overlap_area(left: WindowGeometry, right: WindowGeometry) -> i64 {
    let width = (left.x + left.width).min(right.x + right.width) - left.x.max(right.x);
    let height = (left.y + left.height).min(right.y + right.height) - left.y.max(right.y);
    i64::from(width.max(0)) * i64::from(height.max(0))
}

pub(crate) fn apply_layout_once(
    current_id: &str,
    wanted: &TrackedWindow,
    target: &LayoutTarget,
) -> Result<(), String> {
    let batches = layout_command_batches(current_id, wanted, target);
    for (index, args) in batches.iter().enumerate() {
        if index > 0 {
            // KWin applies frameGeometry asynchronously. A second geometry write in
            // the same script can otherwise read and restore the pre-resize size.
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut command = Command::new(crate::process::kdotool_path());
        command.args(args);
        let status = crate::process::status_with_timeout(command, Duration::from_secs(3))
            .map_err(|err| err.to_string())?;
        if !status.success() {
            return Err(format!(
                "kdotool layout phase {} exited with {status}",
                index + 1
            ));
        }
    }
    Ok(())
}

fn layout_command_batches(
    id: &str,
    wanted: &TrackedWindow,
    target: &LayoutTarget,
) -> Vec<Vec<String>> {
    let mut resize_args = Vec::new();
    if wanted.on_all_desktops {
        resize_args.extend(["set_desktop_for_window".into(), id.into(), "all".into()]);
    } else if wanted.desktop > 0 {
        resize_args.extend([
            "set_desktop_for_window".into(),
            id.into(),
            wanted.desktop.to_string(),
        ]);
    }

    let mut clear_state = vec!["windowstate".into()];
    if wanted.minimized {
        clear_state.extend(["--add".into(), "minimized".into()]);
    }
    for property in [
        "fullscreen",
        "maximized",
        "maximized_horz",
        "maximized_vert",
        "minimized",
        "above",
        "below",
        "shaded",
        "skip_taskbar",
        "skip_pager",
        "no_border",
    ] {
        if property == "minimized" && wanted.minimized {
            continue;
        }
        clear_state.extend(["--remove".into(), property.into()]);
    }
    resize_args.extend(state_args_with_window(clear_state, id));

    let mut pre_geometry_state = vec!["windowstate".into()];
    for (enabled, property) in [
        (wanted.keep_above, "above"),
        (wanted.keep_below, "below"),
        (wanted.skip_taskbar, "skip_taskbar"),
        (wanted.skip_pager, "skip_pager"),
        (wanted.no_border, "no_border"),
    ] {
        if enabled {
            pre_geometry_state.extend(["--add".into(), property.into()]);
        }
    }
    if pre_geometry_state.len() > 1 {
        resize_args.extend(state_args_with_window(pre_geometry_state, id));
    }

    if let Some(geometry) = target.geometry.filter(|geometry| geometry.is_valid()) {
        resize_args.extend([
            "windowsize".into(),
            id.into(),
            geometry.width.to_string(),
            geometry.height.to_string(),
        ]);
    }

    let mut move_and_state_args = Vec::new();
    if let Some(geometry) = target.geometry.filter(|geometry| geometry.is_valid()) {
        move_and_state_args.extend([
            "windowmove".into(),
            id.into(),
            geometry.x.to_string(),
            geometry.y.to_string(),
        ]);
    }

    let mut state_args = vec!["windowstate".into()];
    if wanted.fullscreen {
        state_args.extend(["--add".into(), "fullscreen".into()]);
    } else if wanted.maximized || wanted.maximized_horizontally || wanted.maximized_vertically {
        if wanted.maximized || wanted.maximized_horizontally {
            state_args.extend(["--add".into(), "maximized_horz".into()]);
        }
        if wanted.maximized || wanted.maximized_vertically {
            state_args.extend(["--add".into(), "maximized_vert".into()]);
        }
    }
    if wanted.minimized {
        state_args.extend(["--add".into(), "minimized".into()]);
    }
    if wanted.shaded {
        state_args.extend(["--add".into(), "shaded".into()]);
    }
    if state_args.len() > 1 {
        move_and_state_args.extend(state_args_with_window(state_args, id));
    }

    [resize_args, move_and_state_args]
        .into_iter()
        .filter(|args| !args.is_empty())
        .collect()
}

pub(crate) fn verify_layout(
    current: &TrackedWindow,
    wanted: &TrackedWindow,
    target: &LayoutTarget,
) -> Result<(), String> {
    let mut mismatches = Vec::new();
    if let Some(expected) = target.geometry {
        let restores_special_geometry = wanted.maximized
            || wanted.maximized_horizontally
            || wanted.maximized_vertically
            || wanted.fullscreen;
        let actual = if restores_special_geometry {
            current.normal_geometry
        } else {
            Some(WindowGeometry {
                x: current.x,
                y: current.y,
                width: current.width,
                height: current.height,
            })
        };
        match actual {
            Some(actual) if !geometry_near(expected, actual) => {
                let kind = if restores_special_geometry {
                    "normal geometry"
                } else {
                    "geometry"
                };
                mismatches.push(format!(
                    "{kind} expected {}x{}+{},{} but KWin reported {}x{}+{},{}",
                    expected.width,
                    expected.height,
                    expected.x,
                    expected.y,
                    actual.width,
                    actual.height,
                    actual.x,
                    actual.y
                ));
            }
            None => mismatches.push("normal geometry was unavailable after restore".into()),
            _ => {}
        }
    }
    if wanted.fullscreen != current.fullscreen {
        mismatches.push(format!("fullscreen expected {}", wanted.fullscreen));
    }
    if wanted.maximized != current.maximized {
        mismatches.push(format!("maximized expected {}", wanted.maximized));
    }
    if wanted.maximized_horizontally != current.maximized_horizontally && !wanted.maximized {
        mismatches.push(format!(
            "horizontal maximization expected {}",
            wanted.maximized_horizontally
        ));
    }
    if wanted.maximized_vertically != current.maximized_vertically && !wanted.maximized {
        mismatches.push(format!(
            "vertical maximization expected {}",
            wanted.maximized_vertically
        ));
    }
    if wanted.minimized != current.minimized {
        mismatches.push(format!("minimized expected {}", wanted.minimized));
    }
    if wanted.on_all_desktops != current.on_all_desktops {
        mismatches.push(format!(
            "all-desktops state expected {}",
            wanted.on_all_desktops
        ));
    } else if !wanted.on_all_desktops && wanted.desktop > 0 && wanted.desktop != current.desktop {
        mismatches.push(format!("desktop expected {}", wanted.desktop));
    }
    if let Some(expected_output) = target.output_name.as_deref()
        && current.output != expected_output
    {
        if current.output.is_empty() {
            mismatches.push(format!(
                "output expected {expected_output}, but KWin output metadata was unavailable"
            ));
        } else {
            mismatches.push(format!("output expected {expected_output}"));
        }
    }
    for (name, expected, actual) in [
        ("keep-above", wanted.keep_above, current.keep_above),
        ("keep-below", wanted.keep_below, current.keep_below),
        ("shaded", wanted.shaded, current.shaded),
        ("skip-taskbar", wanted.skip_taskbar, current.skip_taskbar),
        ("skip-pager", wanted.skip_pager, current.skip_pager),
        ("no-border", wanted.no_border, current.no_border),
    ] {
        if expected != actual {
            mismatches.push(format!("{name} expected {expected}"));
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(mismatches.join("; "))
    }
}

fn geometry_near(expected: WindowGeometry, actual: WindowGeometry) -> bool {
    (expected.x - actual.x).abs() <= GEOMETRY_TOLERANCE
        && (expected.y - actual.y).abs() <= GEOMETRY_TOLERANCE
        && (expected.width - actual.width).abs() <= GEOMETRY_TOLERANCE
        && (expected.height - actual.height).abs() <= GEOMETRY_TOLERANCE
}

pub(crate) fn restore_stacking(windows: &[(TrackedWindow, String)]) -> Result<(), String> {
    let args = stacking_args(windows);
    if args.is_empty() {
        return Ok(());
    }
    let mut command = Command::new(crate::process::kdotool_path());
    command.args(args);
    let status = crate::process::status_with_timeout(command, Duration::from_secs(3))
        .map_err(|err| err.to_string())?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("kdotool exited with {status}"))
}

fn stacking_args(windows: &[(TrackedWindow, String)]) -> Vec<String> {
    let mut windows = windows.to_vec();
    windows.sort_by_key(|(window, _)| window.stacking_order);
    let mut args = Vec::new();
    for (_, id) in &windows {
        args.extend(["windowraise".to_string(), id.clone()]);
    }
    if let Some((_, id)) = windows.iter().find(|(window, _)| window.active) {
        args.extend(activation_args(id));
    }
    args
}

fn activation_args(id: &str) -> Vec<String> {
    vec![
        "windowactivate".into(),
        id.into(),
        "windowraise".into(),
        id.into(),
    ]
}

fn state_args_with_window(mut args: Vec<String>, id: &str) -> Vec<String> {
    args.push(id.to_string());
    args
}

fn launch(restore: &RestoreSpec) -> Result<(bool, Option<String>), String> {
    let plan = launch_plan(restore).map_err(|error| error.to_string())?;
    let recreates_tmux = plan.recreates_tmux;
    let partial_note = plan.partial_note.clone();
    plan.run()?;
    Ok((recreates_tmux, partial_note))
}

fn launch_plan(restore: &RestoreSpec) -> Result<LaunchPlan, LaunchUnavailable> {
    if !restore.terminal_tabs.is_empty() {
        return Ok(LaunchPlan {
            program: required_executable("xfce4-terminal")?,
            arguments: terminal_tab_arguments(&restore.terminal_tabs).map_err(|detail| {
                LaunchUnavailable {
                    code: LaunchUnavailableCode::UnsupportedTerminalKind,
                    detail,
                }
            })?,
            description: "saved multi-tab terminal".into(),
            recreates_tmux: false,
            partial_note: None,
            tmux_socket: None,
        });
    }
    if effective_terminal_kind(restore) == Some("tmux") {
        return tmux_terminal_launch_plan(restore);
    }
    if is_ssh_restore(restore) {
        let kind = effective_terminal_kind(restore).unwrap_or("shell");
        return ssh_terminal_launch_plan(kind, restore);
    }
    if let Some(kind) = effective_terminal_kind(restore) {
        return terminal_launch_plan(kind, restore);
    }
    let key = restore.app_key.to_lowercase();
    if key.contains("dolphin")
        && let Some(program) = crate::process::executable_path("dolphin")
    {
        let mut arguments = vec![OsString::from("--new-window")];
        if let Some(cwd) = restore.cwd.as_deref() {
            arguments.push(expand_home(cwd).into_os_string());
        }
        return Ok(LaunchPlan {
            program,
            arguments,
            description: "Dolphin window".into(),
            recreates_tmux: false,
            partial_note: None,
            tmux_socket: None,
        });
    }
    if key.contains("pcmanfm")
        && let Some(program) = crate::process::executable_path("pcmanfm")
    {
        let mut arguments = vec![OsString::from("--new-win")];
        if let Some(cwd) = restore.cwd.as_deref() {
            arguments.push(expand_home(cwd).into_os_string());
        }
        return Ok(LaunchPlan {
            program,
            arguments,
            description: "PCManFM window".into(),
            recreates_tmux: false,
            partial_note: None,
            tmux_socket: None,
        });
    }
    let desktop = resolve_desktop_file(restore)?;
    validate_desktop_file(&desktop)?;
    let program = required_executable("gio")?;
    Ok(LaunchPlan {
        program,
        arguments: vec![OsString::from("launch"), desktop.clone().into_os_string()],
        description: format!("desktop entry {}", desktop.display()),
        recreates_tmux: false,
        partial_note: None,
        tmux_socket: None,
    })
}

fn effective_terminal_kind(restore: &RestoreSpec) -> Option<&str> {
    if restore.tmux_session.is_some() {
        return Some("tmux");
    }
    let kind = restore.terminal_kind.as_deref()?;
    if kind == "shell" {
        for candidate in ["codex", "agy", "htop", "nvtop", "tmux"] {
            if super::terminal_process_matches("", restore.executable.as_deref(), candidate) {
                return Some(candidate);
            }
        }
    }
    Some(kind)
}

fn is_ssh_restore(restore: &RestoreSpec) -> bool {
    restore.ssh_arguments.is_some()
        || restore
            .executable
            .as_deref()
            .and_then(executable_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("ssh"))
}

fn validate_desktop_file(path: &Path) -> Result<(), LaunchUnavailable> {
    let entry = program_metadata::desktop::read(
        path,
        None,
        std::time::Instant::now() + std::time::Duration::from_millis(100),
    )
    .map_err(|err| LaunchUnavailable {
        code: LaunchUnavailableCode::NonLaunchableDesktopEntry,
        detail: format!("Could not read desktop entry {}: {err}", path.display()),
    })?;
    if let Some(try_exec) = entry.try_exec.filter(|value| !value.is_empty())
        && crate::process::executable_path(&try_exec).is_none()
    {
        return Err(LaunchUnavailable {
            code: LaunchUnavailableCode::MissingExecutable,
            detail: format!(
                "Desktop entry {} requires unavailable executable {try_exec}",
                path.display()
            ),
        });
    }
    if entry.entry_type.as_deref() == Some("Application")
        && !entry.hidden
        && !entry.no_display
        && (entry.exec.is_some_and(|value| !value.trim().is_empty()) || entry.dbus_activatable)
    {
        return Ok(());
    }
    Err(LaunchUnavailable {
        code: LaunchUnavailableCode::NonLaunchableDesktopEntry,
        detail: format!(
            "Desktop entry {} is hidden or has no launchable application action",
            path.display()
        ),
    })
}

fn required_executable(program: &str) -> Result<PathBuf, LaunchUnavailable> {
    crate::process::executable_path(program).ok_or_else(|| LaunchUnavailable {
        code: LaunchUnavailableCode::MissingExecutable,
        detail: format!("Required executable {program} is unavailable"),
    })
}

fn resolve_desktop_file(restore: &RestoreSpec) -> Result<PathBuf, LaunchUnavailable> {
    let mut data_dirs = Vec::new();
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
                .join(".local/share")
        });
    data_dirs.push(data_home.clone());
    data_dirs.push(data_home.join("flatpak/exports/share"));
    data_dirs.extend(
        std::env::var("XDG_DATA_DIRS")
            .unwrap_or_else(|_| "/usr/local/share:/usr/share".into())
            .split(':')
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
    );
    data_dirs.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    resolve_desktop_file_in(restore, &data_dirs)
}

fn resolve_desktop_file_in(
    restore: &RestoreSpec,
    data_dirs: &[PathBuf],
) -> Result<PathBuf, LaunchUnavailable> {
    let candidates = [restore.desktop_file.as_deref(), Some(&restore.app_key)];
    for candidate in candidates.into_iter().flatten() {
        let candidate_path = expand_home(candidate);
        if candidate_path.is_file() && candidate_path.components().count() > 1 {
            return Ok(candidate_path);
        }
        let candidate = Path::new(candidate)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(candidate)
            .trim();
        if candidate.is_empty() {
            continue;
        }
        let file_names = if candidate.ends_with(".desktop") {
            vec![candidate.to_string(), format!("{candidate}.desktop")]
        } else {
            vec![format!("{candidate}.desktop")]
        };
        for file_name in file_names {
            if data_dirs
                .iter()
                .any(|dir| dir.join("applications").join(&file_name).is_file())
            {
                return Ok(data_dirs
                    .iter()
                    .map(|dir| dir.join("applications").join(&file_name))
                    .find(|path| path.is_file())
                    .expect("desktop file existence was checked"));
            }
        }
    }
    Err(LaunchUnavailable {
        code: LaunchUnavailableCode::MissingDesktopEntry,
        detail: format!(
            "No installed desktop file was found for {}",
            restore.app_key
        ),
    })
}

fn terminal_launch_plan(
    kind: &str,
    restore: &RestoreSpec,
) -> Result<LaunchPlan, LaunchUnavailable> {
    let program = required_executable("xfce4-terminal")?;
    required_executable("fish")?;
    let (cwd, missing_directory, adjustment) =
        restore_directory(restore.cwd.as_deref(), restore.agent.as_ref());
    let exact = if missing_directory {
        None
    } else if let Some(job) = &restore.job {
        Some(job.argv(&cwd).map_err(invalid_agent)?)
    } else {
        agent_arguments(kind, restore.agent.as_ref(), &cwd, &restore.safe_arguments)?
    };
    let shell_only =
        missing_directory || (exact.is_none() && shell_fallback(kind, restore.agent.as_ref()));
    let mut arguments = vec![OsString::from("--working-directory"), cwd.into_os_string()];
    if let Some(argv) = exact {
        required_executable("bash")?;
        arguments
            .extend(["--execute", "fish", "-lc", AGENT_RETURN_TO_FISH, "--"].map(OsString::from));
        arguments.extend(argv.into_iter().map(OsString::from));
    } else if shell_only {
        arguments.extend(terminal_restore_arguments(None));
    } else {
        let command = terminal_shell_command(kind, &restore.safe_arguments)?;
        if let Some((executable, _)) = &command {
            required_executable(executable)?;
            required_executable("bash")?;
        }
        arguments.extend(terminal_restore_arguments(
            command
                .as_ref()
                .map(|(_, shell_command)| shell_command.as_str()),
        ));
    }
    Ok(LaunchPlan {
        program,
        arguments,
        description: format!("{kind} terminal"),
        recreates_tmux: false,
        partial_note: adjustment.or_else(|| shell_only.then(|| {
            "Opened a shell; the saved foreground program or exact conversation could not be verified for replay".into()
        })),
        tmux_socket: None,
    })
}

pub(super) const AGENT_RETURN_TO_FISH: &str = "exec bash -m -c '\"$@\"; exec fish -l' -- $argv";

pub(super) fn shell_fallback(kind: &str, agent: Option<&super::SavedAgent>) -> bool {
    kind == "unsupported"
        || matches!(agent, Some(super::SavedAgent::Unavailable))
        || (kind == "pi" && agent.is_none())
}

fn restore_directory(
    cwd: Option<&str>,
    agent: Option<&super::SavedAgent>,
) -> (PathBuf, bool, Option<String>) {
    if let Some(saved) = cwd {
        let path = expand_home(saved);
        if path.is_absolute() && path.is_dir() {
            return (path, false, None);
        }
    } else if agent.is_none() {
        return (home_directory(), false, None);
    }
    if let Some(super::SavedAgent::Codex {
        recorded_cwd: Some(recorded),
        ..
    }) = agent
    {
        let path = PathBuf::from(recorded);
        if path.is_absolute() && path.is_dir() {
            return (path, false, Some("The saved directory is unavailable; used the exact conversation's recorded directory".into()));
        }
    }
    (home_directory(), true, Some("The saved directory is unavailable; opened a shell in home without replaying its program".into()))
}

pub(super) fn workspace_pane_arguments(
    pane: &super::TmuxPaneRestore,
) -> (String, Vec<String>, Option<String>) {
    let (cwd, missing, adjustment) = restore_directory(Some(&pane.cwd), pane.agent.as_ref());
    let directory = cwd.to_string_lossy().into_owned();
    let shell = || vec!["fish".into(), "-l".into()];
    if missing {
        return (directory, shell(), adjustment);
    }
    let exact = if let Some(job) = &pane.job {
        job.argv(&cwd).map(Some)
    } else {
        agent_arguments(&pane.kind, pane.agent.as_ref(), &cwd, &pane.safe_arguments)
            .map_err(|err| err.detail)
    };
    match exact {
        Ok(Some(command)) => {
            let mut argv = ["fish", "-lc", AGENT_RETURN_TO_FISH, "--"]
                .map(String::from)
                .to_vec();
            argv.extend(command);
            (directory, argv, adjustment)
        }
        Ok(None) if matches!(pane.kind.as_str(), "htop" | "nvtop") => {
            match required_executable(&pane.kind) {
                Ok(executable) => (
                    directory,
                    vec![
                        "fish".into(),
                        "-lc".into(),
                        AGENT_RETURN_TO_FISH.into(),
                        "--".into(),
                        executable.to_string_lossy().into_owned(),
                    ],
                    adjustment,
                ),
                Err(error) => (directory, shell(), Some(error.detail)),
            }
        }
        Ok(None) if pane.kind == "shell" => (directory, shell(), adjustment),
        Ok(None) => (
            directory,
            shell(),
            Some("No verified replay recipe; opened a shell".into()),
        ),
        Err(error) => (directory, shell(), Some(format!("{error}; opened a shell"))),
    }
}

fn invalid_agent(detail: impl Into<String>) -> LaunchUnavailable {
    LaunchUnavailable {
        code: LaunchUnavailableCode::UnsupportedTerminalKind,
        detail: detail.into(),
    }
}

fn agent_arguments(
    kind: &str,
    agent: Option<&super::SavedAgent>,
    cwd: &Path,
    safe_arguments: &[String],
) -> Result<Option<Vec<String>>, LaunchUnavailable> {
    use super::SavedAgent;
    let Some(agent) = agent else { return Ok(None) };
    let Some((expected, id)) = exact_agent_id(Some(agent)) else {
        return Ok(None);
    };
    if kind != expected || !valid_session_id(id) {
        return Err(invalid_agent("The saved conversation identity is invalid"));
    }
    let mut argv = match agent {
        SavedAgent::Codex { .. } => {
            let mut argv = vec!["codex".into(), "resume".into(), id.into()];
            argv.extend(
                super::codex_resume_arguments(safe_arguments)
                    .into_iter()
                    .skip(3)
                    .map(String::from),
            );
            argv
        }
        SavedAgent::Agy { .. } => vec!["agy".into(), "--conversation".into(), id.into()],
        SavedAgent::Pi { file, options, .. } => {
            let file_path = Path::new(file);
            if !valid_pi_options(options) || !pi_session_file_matches(file_path, cwd, id) {
                return Err(invalid_agent(
                    "The exact saved Pi session or launcher options could not be verified",
                ));
            }
            let mut argv = vec!["pi-remote-qwen-radiance".into()];
            argv.extend(options.iter().cloned());
            argv.extend(["--session".into(), file.clone()]);
            argv
        }
        SavedAgent::Unavailable => unreachable!(),
    };
    let executable = required_executable(&argv[0])?;
    argv[0] = executable
        .to_str()
        .ok_or_else(|| invalid_agent("The conversation launcher path is not UTF-8"))?
        .into();
    Ok(Some(argv))
}

fn valid_pi_options(options: &[String]) -> bool {
    if options.len() < 2 || options[0] != "--reuse-existing" || options[1] != "--no-install" {
        return false;
    }
    let pairs = options[2..].chunks_exact(2);
    let mut seen = HashSet::new();
    pairs.remainder().is_empty()
        && pairs.into_iter().all(|pair| {
            let (option, value) = (pair[0].as_str(), pair[1].as_str());
            seen.insert(option)
                && match option {
                    "--thinking" => matches!(value, "off" | "low" | "medium" | "xhigh"),
                    "--local-port" => value.parse::<u16>().is_ok_and(|port| port > 0),
                    "--remote" => {
                        !value.is_empty()
                            && !value.starts_with('-')
                            && value.len() <= 255
                            && value
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"._@:-".contains(&b))
                    }
                    _ => false,
                }
        })
}

fn pi_session_file_matches(file: &Path, cwd: &Path, id: &str) -> bool {
    use std::io::{BufRead, Read};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let sessions = cwd.join(".pi/sessions");
    if !cwd.is_absolute()
        || file.parent() != Some(sessions.as_path())
        || file.extension().is_none_or(|ext| ext != "jsonl")
    {
        return false;
    }
    let owned = |meta: &std::fs::Metadata| {
        meta.uid() == rustix::process::getuid().as_raw() && meta.mode() & 0o022 == 0
    };
    if [cwd.join(".pi"), sessions].iter().any(|dir| {
        !dir.symlink_metadata()
            .is_ok_and(|meta| meta.is_dir() && owned(&meta))
    }) {
        return false;
    }
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(file)
    else {
        return false;
    };
    if !file
        .metadata()
        .is_ok_and(|meta| meta.is_file() && owned(&meta) && meta.nlink() == 1)
    {
        return false;
    }
    let mut line = Vec::new();
    let mut reader = std::io::BufReader::new(file.take(65_537));
    if reader.read_until(b'\n', &mut line).is_err() || line.len() > 65_536 {
        return false;
    }
    serde_json::from_slice::<serde_json::Value>(&line).is_ok_and(|header| {
        header["type"].as_str() == Some("session") && header["id"].as_str() == Some(id)
    })
}

fn tmux_terminal_launch_plan(restore: &RestoreSpec) -> Result<LaunchPlan, LaunchUnavailable> {
    let missing = |detail: String| LaunchUnavailable {
        code: LaunchUnavailableCode::MissingTmuxSession,
        detail,
    };
    if is_ssh_restore(restore) {
        return Err(missing(
            "Remote tmux sessions cannot be attached to a local tmux server".into(),
        ));
    }
    let session = restore.tmux_session.as_ref().ok_or_else(|| missing(
        "This older tmux record has no saved server/session identity; it cannot safely select a session".into()
    ))?;
    required_executable("tmux")?;
    let program = required_executable("xfce4-terminal")?;
    required_executable("fish")?;
    let cwd = restore
        .cwd
        .as_deref()
        .map(expand_home)
        .filter(|path| path.is_dir())
        .unwrap_or_else(home_directory);
    let (tmux_arguments, recreates_tmux) =
        match super::tmux::session_status(session).map_err(missing)? {
            super::tmux::SessionStatus::Exact => (
                super::tmux::attach_arguments(session)
                    .ok_or_else(|| missing("Invalid saved tmux session identity".into()))?,
                false,
            ),
            super::tmux::SessionStatus::Missing => {
                let pane = restore.tmux_pane.as_ref();
                let pane_cwd = if let Some(pane) = pane {
                    let path = expand_home(&pane.cwd);
                    if !path.is_dir() {
                        return Err(missing(format!(
                            "Saved tmux pane directory {:?} no longer exists",
                            pane.cwd
                        )));
                    }
                    path
                } else {
                    cwd.clone()
                };
                let mut exact = None;
                if let Some(pane) = pane {
                    exact = if let Some(job) = &pane.job {
                        Some(job.argv(&pane_cwd).map_err(invalid_agent)?)
                    } else {
                        agent_arguments(
                            &pane.kind,
                            pane.agent.as_ref(),
                            &pane_cwd,
                            &pane.safe_arguments,
                        )?
                    };
                    if exact.is_some() {
                        required_executable("bash")?;
                    } else if !shell_fallback(&pane.kind, pane.agent.as_ref()) {
                        match pane.kind.as_str() {
                            "codex" | "agy" | "htop" | "nvtop" => {
                                required_executable(&pane.kind)?;
                            }
                            "shell" | "unsupported" => {}
                            other => {
                                return Err(missing(format!(
                                    "Saved tmux pane program {other:?} is not safe to replay"
                                )));
                            }
                        }
                    }
                }
                (
                    super::tmux::recreate_arguments_with_agent(
                        session,
                        pane,
                        &pane_cwd,
                        exact.as_deref(),
                    )
                    .ok_or_else(|| {
                        missing("Invalid saved tmux session name or pane metadata".into())
                    })?,
                    true,
                )
            }
        };
    let mut arguments = vec![OsString::from("--working-directory"), cwd.into_os_string()];
    arguments.extend(tmux_terminal_arguments(tmux_arguments));
    Ok(LaunchPlan {
        program,
        arguments,
        description: format!("tmux session {:?}", session.session_name),
        recreates_tmux,
        partial_note: if recreates_tmux && restore.tmux_pane.is_none() {
            Some("The saved snapshot has no tmux pane details; the named session was opened, but its previous program could not be recovered or verified".into())
        } else if recreates_tmux
            && restore.tmux_pane.as_ref().is_some_and(|pane| {
                pane.job.is_none() && shell_fallback(&pane.kind, pane.agent.as_ref())
            })
        {
            Some("The saved tmux pane's program or exact conversation could not be verified; opened a shell without replaying it".into())
        } else if recreates_tmux {
            Some("The named tmux session was opened from saved pane metadata; its previous pane contents and exact interactive program state could not be verified".into())
        } else {
            None
        },
        tmux_socket: recreates_tmux.then(|| session.socket_path.clone()),
    })
}

pub(super) fn tmux_terminal_arguments(tmux_arguments: Vec<String>) -> Vec<OsString> {
    let mut arguments = [
        "--execute",
        "fish",
        "-lc",
        // Saved values are argv, never interpolated into shell source. Remove
        // an inherited TMUX so attach cannot switch some other existing client.
        // XFCE resolves the active pane for image paste via the foreground
        // process group leader. Give tmux the tty until it detaches.
        "set -e TMUX; set -e TMUX_PANE; status job-control full; command tmux $argv; exec fish -l",
        "--",
    ]
    .map(OsString::from)
    .to_vec();
    arguments.extend(tmux_arguments.into_iter().map(OsString::from));
    arguments
}

fn ssh_terminal_launch_plan(
    kind: &str,
    restore: &RestoreSpec,
) -> Result<LaunchPlan, LaunchUnavailable> {
    let Some(connection_arguments) = restore
        .ssh_arguments
        .as_ref()
        .filter(|arguments| !arguments.is_empty())
    else {
        return Err(LaunchUnavailable {
            code: LaunchUnavailableCode::MissingSshArguments,
            detail: "The saved SSH session has no usable connection arguments".into(),
        });
    };
    let program = required_executable("xfce4-terminal")?;
    required_executable("ssh")?;
    let cwd = restore
        .cwd
        .as_deref()
        .map(expand_home)
        .filter(|path| path.is_dir())
        .unwrap_or_else(home_directory);
    let mut arguments = vec![
        OsString::from("--working-directory"),
        cwd.into_os_string(),
        OsString::from("--execute"),
        OsString::from("ssh"),
    ];
    arguments.extend(connection_arguments.iter().cloned().map(OsString::from));
    arguments.extend(
        remote_command_arguments(kind, &restore.safe_arguments)
            .into_iter()
            .map(OsString::from),
    );
    Ok(LaunchPlan {
        program,
        arguments,
        description: format!("ssh {kind} terminal"),
        recreates_tmux: false,
        partial_note: None,
        tmux_socket: None,
    })
}

fn remote_command_arguments(kind: &str, saved_arguments: &[String]) -> Vec<&'static str> {
    match kind {
        "codex" => super::codex_resume_arguments(saved_arguments),
        "agy" => vec!["agy", "-c"],
        "htop" => vec!["htop"],
        "nvtop" => vec!["nvtop"],
        _ => Vec::new(),
    }
}

fn terminal_restore_arguments(shell_command: Option<&str>) -> Vec<OsString> {
    let mut arguments = vec![OsString::from("--execute"), OsString::from("fish")];
    match shell_command {
        Some(shell_command) => {
            arguments.extend([
                OsString::from("-lc"),
                OsString::from(format!("exec bash -m -c '{shell_command}; exec fish'")),
            ]);
        }
        None => arguments.push(OsString::from("-l")),
    }
    arguments
}

pub(super) fn valid_session_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

pub(super) fn quote_argument(argument: &str) -> String {
    format!("'{}'", argument.replace('\'', "'\\''"))
}

pub(super) fn terminal_tab_arguments(
    tabs: &[super::TerminalTabRestore],
) -> Result<Vec<OsString>, String> {
    if tabs.is_empty() || tabs.len() > 32 || tabs.iter().filter(|tab| tab.active).count() != 1 {
        return Err("A terminal must have 1-32 tabs and exactly one active tab".into());
    }
    let mut arguments = vec!["--disable-server".into(), "--window".into()];
    for (index, tab) in tabs.iter().enumerate() {
        let cwd = expand_home(&tab.cwd);
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(format!("Terminal directory {:?} is unavailable", tab.cwd));
        }
        let command = match tab.kind.as_str() {
            "fish" | "bash" | "zsh" => {
                required_executable(&tab.kind).map_err(|err| err.to_string())?;
                vec![tab.kind.clone(), "-l".into()]
            }
            "tmux" => {
                required_executable("tmux").map_err(|err| err.to_string())?;
                let session = tab
                    .tmux_session
                    .as_ref()
                    .ok_or("Missing tmux session identity")?;
                // Upgrade backups only attach surviving sessions; never replay a pane's jobs.
                if super::tmux::session_status(session).map_err(|err| err.to_string())?
                    != super::tmux::SessionStatus::Exact
                {
                    return Err(format!(
                        "tmux session {:?} no longer exists",
                        session.session_name
                    ));
                }
                let mut command = vec!["tmux".to_string()];
                command
                    .extend(super::tmux::attach_arguments(session).ok_or("Invalid tmux identity")?);
                command
            }
            "codex" | "agy" | "htop" | "nvtop" => {
                required_executable(&tab.kind).map_err(|err| err.to_string())?;
                required_executable("fish").map_err(|err| err.to_string())?;
                required_executable("bash").map_err(|err| err.to_string())?;
                let argv = if tab.kind == "codex" {
                    let id = tab
                        .codex_session_id
                        .as_deref()
                        .filter(|id| valid_session_id(id))
                        .ok_or(
                            "The exact Codex session could not be identified; refusing --last",
                        )?;
                    let mut argv = vec!["codex".to_string(), "resume".into(), id.into()];
                    argv.extend(
                        super::codex_resume_arguments(&tab.safe_arguments)
                            .into_iter()
                            .skip(3)
                            .map(String::from),
                    );
                    argv
                } else {
                    terminal_shell_command(&tab.kind, &[])
                        .map_err(|err| err.to_string())?
                        .ok_or("Missing terminal command")?
                        .1
                        .split_whitespace()
                        .map(String::from)
                        .collect()
                };
                let command = argv
                    .iter()
                    .map(|argument| quote_argument(argument))
                    .collect::<Vec<_>>()
                    .join(" ");
                vec![
                    "fish".into(),
                    "-lc".into(),
                    format!(
                        "exec bash -m -c {}",
                        quote_argument(&format!("{command}; exec fish"))
                    ),
                ]
            }
            other => return Err(format!("Unsupported terminal program {other:?}")),
        };
        if index > 0 {
            arguments.push("--tab".into());
        }
        arguments.extend(["--working-directory".into(), cwd.into_os_string()]);
        if tab.active {
            arguments.push("--active-tab".into());
        }
        arguments.extend([
            "--command".into(),
            command
                .iter()
                .map(|argument| quote_argument(argument))
                .collect::<Vec<_>>()
                .join(" ")
                .into(),
        ]);
    }
    Ok(arguments)
}

fn terminal_shell_command(
    kind: &str,
    saved_arguments: &[String],
) -> Result<Option<(&'static str, String)>, LaunchUnavailable> {
    let command = match kind {
        "shell" => None,
        "codex" => {
            return Ok(Some((
                "codex",
                super::codex_resume_arguments(saved_arguments).join(" "),
            )));
        }
        "agy" => Some(("agy", "agy -c")),
        "htop" => Some(("htop", "htop")),
        "nvtop" => Some(("nvtop", "nvtop")),
        _ => {
            return Err(LaunchUnavailable {
                code: LaunchUnavailableCode::UnsupportedTerminalKind,
                detail: format!("Unsupported terminal restore kind {kind}"),
            });
        }
    };
    Ok(command.map(|(executable, command)| (executable, command.to_string())))
}

fn home_directory() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

fn expand_home(path: &str) -> PathBuf {
    if path == "~" {
        return home_directory();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home_directory().join(rest);
    }
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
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
        let directory =
            std::env::temp_dir().join(format!("al-pi-restore-file-{}", std::process::id()));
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
    fn terminal_upgrade_replay_rejects_unknown_programs_missing_exact_ids_and_ambiguous_active_tabs()
     {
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
    fn terminal_upgrade_multitab_arguments_force_a_new_server_and_preserve_tab_order_and_active_tab()
     {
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
        let assignments = assign_windows(&specs, &current, &HashSet::new(), |_| false)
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
            resolve_desktop_file_in(&flatpak_restore, &[root.join("flatpak/exports/share")])
                .unwrap(),
            flatpak.join("org.example.Flatpak.desktop")
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn terminal_restore_kinds_are_explicit_and_unknown_kinds_are_rejected() {
        assert_eq!(terminal_shell_command("shell", &[]).unwrap(), None);
        for kind in ["codex", "agy", "htop", "nvtop"] {
            assert!(terminal_shell_command(kind, &[]).unwrap().is_some());
        }
        assert_eq!(
            terminal_shell_command("unknown", &[]).unwrap_err().code,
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
        assert!(
            window_match_score(&saved_window, &saved, &current_window, &current, false).is_some()
        );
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
        assert!(
            window_match_score(&saved_window, &saved, &current_window, &current, false).is_none()
        );
        assert!(
            window_match_score(&saved_window, &saved, &current_window, &current, true).is_some()
        );
        current.tmux_session.as_mut().unwrap().session_name = "other".into();
        assert!(
            window_match_score(&saved_window, &saved, &current_window, &current, true).is_none()
        );
        current.tmux_session = None;
        assert!(
            window_match_score(&saved_window, &saved, &current_window, &current, true).is_none()
        );
    }

    #[test]
    fn tmux_terminal_passes_saved_values_as_arguments_not_shell_source() {
        let arguments =
            tmux_terminal_arguments(vec!["-S".into(), "/tmp/a'; touch /tmp/bad; #".into()]);
        assert_eq!(
            arguments[3],
            "set -e TMUX; set -e TMUX_PANE; status job-control full; command tmux $argv; exec fish -l"
        );
        assert_eq!(arguments[4], "--");
        assert_eq!(arguments[6], "/tmp/a'; touch /tmp/bad; #");
    }

    #[test]
    fn codex_restore_replays_only_the_saved_bypass_option() {
        let saved = super::super::codex_restore_arguments(&[
            "codex".into(),
            "--dangerously-bypass-approvals-and-sandbox".into(),
        ]);
        let (_, command) = terminal_shell_command("codex", &saved).unwrap().unwrap();
        assert_eq!(
            command,
            "codex resume --last --dangerously-bypass-approvals-and-sandbox"
        );
        assert_eq!(terminal_restore_arguments(Some(&command)), [
            "--execute", "fish", "-lc",
            "exec bash -m -c 'codex resume --last --dangerously-bypass-approvals-and-sandbox; exec fish'",
        ].map(OsString::from));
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
                terminal_shell_command("codex", &arguments)
                    .unwrap()
                    .unwrap()
                    .1,
                "codex resume --last"
            );
            assert_eq!(
                remote_command_arguments("codex", &arguments),
                ["codex", "resume", "--last"]
            );
        }
        assert_eq!(
            terminal_shell_command("htop", &saved).unwrap().unwrap().1,
            "htop"
        );
        assert_eq!(
            remote_command_arguments("shell", &saved),
            Vec::<&str>::new()
        );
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
    fn terminal_restore_passes_each_process_argument_without_nested_shell_quoting() {
        assert_eq!(
            terminal_restore_arguments(Some("codex resume --last")),
            [
                "--execute",
                "fish",
                "-lc",
                "exec bash -m -c 'codex resume --last; exec fish'"
            ]
            .map(OsString::from)
        );
        assert_eq!(
            terminal_restore_arguments(None),
            ["--execute", "fish", "-l"].map(OsString::from)
        );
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
}
