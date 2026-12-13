use super::*;
use crate::tracker::{jobs, model, restore_capture};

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
    for mut assignment in assign_windows(
        &specs,
        &candidates,
        &used,
        |index| pending[unresolved[index]].allow_recreated_tmux,
        |index, window| {
            pending[unresolved[index]]
                .launched_terminal_pid
                .is_none_or(|pid| u32::try_from(window.pid) == Ok(pid))
        },
    ) {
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
    owner_matches: impl Fn(usize, &TrackedWindow) -> bool,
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
        for (window_index, window) in current.iter().enumerate().filter(|(_, window)| {
            !used_ids.contains(&window.id) && owner_matches(spec_index, window)
        }) {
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
            || !(super::super::tmux::same_session(wanted, current)
                || (allow_recreated_tmux
                    && super::super::tmux::same_recreated_session(wanted, current)))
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
    agent: Option<&super::super::SavedAgent>,
) -> Option<(&'static str, &str)> {
    match agent? {
        super::super::SavedAgent::Codex { id, .. } => Some(("codex", id)),
        super::super::SavedAgent::Agy { id } => Some(("agy", id)),
        super::super::SavedAgent::Pi { id, .. } => Some(("pi", id)),
        super::super::SavedAgent::Unavailable => None,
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
