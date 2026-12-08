use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

mod layout;
pub(crate) use layout::{
    apply_layout_batch, current_output_geometries, layout_command_batches, layout_target,
    restore_stacking, verify_layout,
};
use crate::tracker::{jobs, model, restore_capture};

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
    pub tmux_startups: TmuxStartups,
}

#[derive(Debug, Default)]
pub(crate) struct TmuxStartups {
    outcome_indices: Vec<usize>,
    workspaces: Vec<super::workspace_tmux::RecreatedWorkspace>,
}

impl TmuxStartups {
    pub(crate) fn is_empty(&self) -> bool {
        self.workspaces.is_empty()
    }

    pub(crate) fn finish(mut self) -> impl Iterator<Item = (usize, String)> {
        super::workspace_tmux::start_viewed_programs(&mut self.workspaces, Duration::from_secs(5));
        self.outcome_indices.into_iter().zip(
            self.workspaces
                .into_iter()
                .map(|w| tmux_startup_detail(w.issues)),
        )
    }
}

fn tmux_startup_detail(issues: Vec<String>) -> String {
    if issues.is_empty() {
        "Rebuilt tmux windows and panes and requested their programs; program readiness and scrollback were not restored or verified".into()
    } else {
        issues.join("; ")
    }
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
    let mut prepared = prepare_workspace_restore(snapshot, current);
    for (index, detail) in prepared.tmux_startups.finish() {
        let outcome = &mut prepared.report.outcomes[index];
        outcome.status = RestoreOutcomeStatus::Adjusted;
        outcome.detail = detail;
    }
    prepared.report.in_progress = !prepared.pending.is_empty();
    if !prepared.report.in_progress {
        prepared.report.finished_at_ms.get_or_insert_with(now_ms);
    }
    prepared.report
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
    #[cfg(feature = "observability")]
    let staging_started = std::time::Instant::now();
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
    crate::diagnostic_log!(
        "Workspace restore {}: prepared {} tmux sessions in {} ms",
        snapshot.summary.id,
        snapshot.tmux.len(),
        staging_started.elapsed().as_millis()
    );
    #[cfg(feature = "observability")]
    let launch_started = std::time::Instant::now();
    let mut prepared = prepare_restore_specs_with_refusals(&specifications, current, &refused);
    crate::diagnostic_log!(
        "Workspace restore {}: requested {} window launches in {} ms",
        snapshot.summary.id,
        prepared.report.launched,
        launch_started.elapsed().as_millis()
    );
    let outcome_base = prepared.report.outcomes.len();
    for restored in rebuilt {
        let waiting = restored.has_deferred_programs();
        tmux_outcomes.push(WindowRestoreOutcome {
            title: format!("tmux: {}", restored.identity.session_name),
            saved_window_id: String::new(),
            restored_window_id: None,
            status: if waiting {
                RestoreOutcomeStatus::Pending
            } else {
                RestoreOutcomeStatus::Adjusted
            },
            detail: if waiting {
                "Rebuilt tmux panes; waiting for their viewers' terminal colours".into()
            } else {
                tmux_startup_detail(restored.issues.clone())
            },
        });
        if waiting {
            prepared
                .tmux_startups
                .outcome_indices
                .push(outcome_base + tmux_outcomes.len() - 1);
            prepared.tmux_startups.workspaces.push(restored);
        }
    }
    if !prepared.tmux_startups.is_empty() {
        prepared.report.in_progress = true;
        prepared.report.finished_at_ms = None;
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
pub(super) struct LaunchUnavailable {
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
        tmux_startups: TmuxStartups::default(),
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

pub(super) fn assign_windows(
    specs: &[(TrackedWindow, RestoreSpec)],
    current: &[TrackedWindow],
    used_ids: &HashSet<String>,
    allow_recreated_tmux: impl Fn(usize) -> bool,
) -> Vec<WindowAssignment> {
    let mut pairs = Vec::new();
    let (mut current_restores, foreground): (Vec<_>, Vec<_>) = current
        .iter()
        .map(model::infer_restore_spec_with_process)
        .unzip();
    if specs
        .iter()
        .any(|(_, saved)| exact_agent_id(saved.agent.as_ref()).is_some())
    {
        let captures = restore_capture::inspect(current_restores.iter().enumerate().filter_map(
            |(index, restore)| {
                let kind = restore.terminal_kind.as_deref()?;
                restore_capture::agent_kind(kind).then_some((index, foreground[index]?, kind))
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
                saved.job = jobs::capture(pid, &cwd, current);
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

pub(super) fn window_match_score(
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
                || (allow_recreated_tmux
                    && super::tmux::same_recreated_session(wanted, current)))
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

pub(super) fn executable_name(path: &str) -> Option<&str> {
    Path::new(path).file_name()?.to_str()
}

pub(super) fn exact_agent_id(
    agent: Option<&super::SavedAgent>,
) -> Option<(&'static str, &str)> {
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

pub(super) fn stable_window_title(title: &str) -> String {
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

fn launch(restore: &RestoreSpec) -> Result<(bool, Option<String>), String> {
    let plan = launch_plan(restore).map_err(|error| error.to_string())?;
    let recreates_tmux = plan.recreates_tmux;
    let partial_note = plan.partial_note.clone();
    plan.run()?;
    Ok((recreates_tmux, partial_note))
}

fn launch_plan(restore: &RestoreSpec) -> Result<LaunchPlan, LaunchUnavailable> {
    if !restore.terminal_tabs.is_empty() {
        let (arguments, missed_agents) =
            terminal_tab_arguments(&restore.terminal_tabs).map_err(invalid_agent)?;
        return Ok(LaunchPlan {
            program: required_executable("xfce4-terminal")?,
            arguments,
            description: "saved multi-tab terminal".into(),
            recreates_tmux: false,
            partial_note: (missed_agents > 0).then(|| format!("Opened {missed_agents} tab(s) as shells because their exact saved conversations were unavailable")),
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
    let argv = if missing_directory {
        None
    } else {
        saved_application(
            kind,
            &cwd,
            restore.agent.as_ref(),
            restore.job.as_ref(),
            &restore.safe_arguments,
        )?
    };
    let shell_only = argv.is_none() && kind != "shell";
    let mut arguments = vec![OsString::from("--working-directory"), cwd.into_os_string()];
    arguments.push("--execute".into());
    if let Some(argv) = argv {
        required_executable(&argv[0])?;
        arguments.extend(
            saved_program_command(kind, &argv)
                .into_iter()
                .map(OsString::from),
        );
    } else {
        arguments.extend(["fish", "-l"].map(OsString::from));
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

pub(super) fn saved_program_command(kind: &str, argv: &[String]) -> Vec<String> {
    const SOURCE: &str = crate::lifecycle::START_PROGRAM;
    [
        "/usr/bin/python3",
        "-I",
        "-c",
        SOURCE,
        "--fish",
        SOURCE,
        "fish",
        kind,
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(argv.iter().cloned())
    .collect()
}

fn shell_fallback(kind: &str, agent: Option<&super::SavedAgent>) -> bool {
    kind == "unsupported"
        || matches!(agent, Some(super::SavedAgent::Unavailable))
        || (matches!(kind, "codex" | "agy" | "pi") && agent.is_none())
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
) -> (String, Vec<String>, Option<String>, bool) {
    let (cwd, missing, adjustment) = restore_directory(Some(&pane.cwd), pane.agent.as_ref());
    let directory = cwd.to_string_lossy().into_owned();
    let shell = || vec!["fish".into(), "-l".into()];
    if missing {
        return (directory, shell(), adjustment, false);
    }
    match saved_pane_application(pane, &cwd) {
        Ok(Some(command)) => {
            let argv = saved_program_command(&pane.kind, &command);
            let needs_palette =
                pane.job.is_none() && matches!(pane.kind.as_str(), "codex" | "agy" | "pi");
            (directory, argv, adjustment, needs_palette)
        }
        Ok(None) if pane.kind == "shell" => (directory, shell(), adjustment, false),
        Ok(None) => (
            directory,
            shell(),
            Some("No verified replay recipe; opened a shell".into()),
            false,
        ),
        Err(error) => (
            directory,
            shell(),
            Some(format!("{error}; opened a shell")),
            false,
        ),
    }
}

fn saved_pane_application(
    pane: &super::TmuxPaneRestore,
    cwd: &Path,
) -> Result<Option<Vec<String>>, LaunchUnavailable> {
    saved_application(
        &pane.kind,
        cwd,
        pane.agent.as_ref(),
        pane.job.as_ref(),
        &pane.safe_arguments,
    )
}

fn saved_application(
    kind: &str,
    cwd: &Path,
    agent: Option<&super::SavedAgent>,
    job: Option<&super::jobs::SavedTerminalJob>,
    options: &[String],
) -> Result<Option<Vec<String>>, LaunchUnavailable> {
    if let Some(job) = job {
        return job.argv(cwd).map(Some).map_err(invalid_agent);
    }
    if let Some(argv) = agent_arguments(kind, agent, cwd, options)? {
        return Ok(Some(argv));
    }
    match kind {
        "htop" | "nvtop" => Ok(Some(vec![
            required_executable(kind)?.to_string_lossy().into_owned(),
        ])),
        "shell" | "unsupported" | "agy" | "codex" | "pi" => Ok(None),
        _ => Err(invalid_agent(format!(
            "Unsupported terminal program {kind:?}"
        ))),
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
    let (target, options) = match agent {
        SavedAgent::Codex { .. } => (
            id,
            super::codex_resume_arguments(safe_arguments)
                .into_iter()
                .skip(3)
                .map(String::from)
                .collect(),
        ),
        SavedAgent::Agy { .. } => (id, Vec::new()),
        SavedAgent::Pi { file, options, .. } => {
            let file_path = Path::new(file);
            if !valid_pi_options(options) || !pi_session_file_matches(file_path, cwd, id) {
                return Err(invalid_agent(
                    "The exact saved Pi session or launcher options could not be verified",
                ));
            }
            (file.as_str(), options.clone())
        }
        SavedAgent::Unavailable => unreachable!(),
    };
    let mut argv = crate::lifecycle::recipe::agent_resume_argv(kind, target, &options)
        .ok_or_else(|| invalid_agent("No launcher recipe for the saved conversation"))?;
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
                let exact = pane
                    .map(|pane| saved_pane_application(pane, &pane_cwd))
                    .transpose()?
                    .flatten();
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
) -> Result<(Vec<OsString>, usize), String> {
    if tabs.is_empty() || tabs.len() > 32 || tabs.iter().filter(|tab| tab.active).count() != 1 {
        return Err("A terminal must have 1-32 tabs and exactly one active tab".into());
    }
    let mut arguments = vec!["--disable-server".into(), "--window".into()];
    let mut missed_agents = 0;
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
            "codex" | "agy" | "pi" | "htop" | "nvtop" => {
                required_executable("fish").map_err(|err| err.to_string())?;
                let agent = (tab.kind == "codex")
                    .then_some(tab.codex_session_id.as_deref())
                    .flatten()
                    .filter(|id| valid_session_id(id))
                    .map(|id| super::SavedAgent::Codex {
                        id: id.into(),
                        recorded_cwd: None,
                    });
                if let Some(argv) =
                    saved_application(&tab.kind, &cwd, agent.as_ref(), None, &tab.safe_arguments)
                        .map_err(|err| err.to_string())?
                {
                    saved_program_command(&tab.kind, &argv)
                } else {
                    missed_agents += 1;
                    vec!["fish".into(), "-l".into()]
                }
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
    Ok((arguments, missed_agents))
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
mod tests;
