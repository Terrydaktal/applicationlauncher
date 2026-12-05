use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use super::{RestoreSpec, SavedAgent, TrackedWindow};

const MAX_AGENTS: usize = 512;
const WORKER: &str = include_str!("../lifecycle/worker.py");

#[derive(Deserialize)]
pub(super) struct AgentCapture {
    cwd: String,
    pub agent: SavedAgent,
}

pub(super) fn agent_kind(kind: &str) -> bool {
    matches!(kind, "codex" | "agy" | "pi")
}

fn request(pid: i32, kind: &str) -> Option<(i32, u64, &str)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let start = stat
        .rsplit_once(") ")?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    Some((pid, start, kind))
}

pub(super) fn inspect<'a>(
    subjects: impl IntoIterator<Item = (usize, i32, &'a str)>,
) -> Vec<(usize, AgentCapture)> {
    let (indices, requests): (Vec<_>, Vec<_>) = subjects
        .into_iter()
        .take(MAX_AGENTS)
        .filter_map(|(index, pid, kind)| Some((index, request(pid, kind)?)))
        .unzip();
    if requests.is_empty() {
        return Vec::new();
    }
    let Ok(input) = serde_json::to_string(&requests) else {
        return Vec::new();
    };
    let mut command = Command::new("/usr/bin/python3");
    command.args(["-I", "-c", WORKER, "snapshot-agents", &input]);
    let Ok(output) = crate::process::output_with_timeout(command, Duration::from_secs(2)) else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let Ok(captures) = serde_json::from_slice::<Vec<Option<AgentCapture>>>(&output.stdout) else {
        return Vec::new();
    };
    if captures.len() != requests.len() {
        return Vec::new();
    }
    indices
        .into_iter()
        .zip(captures)
        .filter_map(|(index, capture)| Some((index, capture?)))
        .collect()
}

pub(super) fn snapshot(
    entries: &mut [(TrackedWindow, RestoreSpec)],
) -> Vec<super::workspace_tmux::SavedTmuxWorkspace> {
    let mut direct = Vec::with_capacity(entries.len());
    for (window, saved) in entries.iter_mut() {
        if saved.terminal_kind.is_none() {
            direct.push(None);
            continue;
        }
        let (inferred, pid) = super::model::infer_restore_spec_with_process(window);
        // Retain the last verified attachment when the terminal is temporarily
        // unreadable, but never bind a conversation using an old foreground PID.
        if pid.is_some()
            && (inferred.tmux_session.is_some()
                || inferred.terminal_kind.as_deref() != Some("tmux"))
        {
            if inferred.tmux_session == saved.tmux_session && inferred.tmux_pane.is_none() {
                let pane = saved.tmux_pane.take();
                *saved = inferred;
                saved.tmux_pane = pane;
            } else {
                *saved = inferred;
            }
        }
        direct.push(pid);
    }
    let panes = super::tmux::refresh_snapshot_panes(entries);
    let windows = entries
        .iter()
        .map(|(window, _)| window.clone())
        .collect::<Vec<_>>();
    let mut viewers = std::collections::HashMap::new();
    for (index, (_, entry)) in entries.iter_mut().enumerate() {
        if let Some(pane) = entry.tmux_pane.as_mut() {
            if pane.kind == "unsupported" {
                pane.job = panes[index].and_then(|pid| {
                    super::jobs::capture(pid, std::path::Path::new(&pane.cwd), &windows)
                });
                if let Some(job) = &pane.job
                    && let Some(id) = job.companion()
                {
                    viewers.insert(id.to_owned(), job.clone());
                }
            }
        } else if entry.terminal_kind.as_deref() == Some("unsupported") {
            entry.job = direct[index]
                .zip(entry.cwd.as_deref())
                .and_then(|(pid, cwd)| {
                    super::jobs::capture(pid, std::path::Path::new(cwd), &windows)
                });
            if let Some(job) = &entry.job
                && let Some(id) = job.companion()
            {
                viewers.insert(id.to_owned(), job.clone());
            }
        }
    }
    for (window, entry) in entries.iter_mut() {
        if let Some(job) = viewers.remove(&window.id) {
            entry.job = Some(job);
        }
    }
    let captures = inspect(
        entries
            .iter_mut()
            .enumerate()
            .filter_map(|(index, (_, entry))| {
                if let Some(pane) = entry.tmux_pane.as_mut() {
                    if agent_kind(&pane.kind) {
                        pane.agent = Some(SavedAgent::Unavailable);
                        return Some((index, panes[index]?, pane.kind.as_str()));
                    }
                } else if entry.ssh_arguments.is_none()
                    && entry.terminal_kind.as_deref().is_some_and(agent_kind)
                {
                    entry.agent = Some(SavedAgent::Unavailable);
                    return Some((index, direct[index]?, entry.terminal_kind.as_deref()?));
                }
                None
            }),
    );
    for (index, capture) in captures {
        let entry = &mut entries[index].1;
        if let Some(pane) = entry.tmux_pane.as_mut() {
            pane.cwd = capture.cwd;
            pane.agent = Some(capture.agent);
        } else {
            entry.cwd = Some(capture.cwd);
            entry.agent = Some(capture.agent);
        }
    }
    let mut inventory = super::workspace_tmux::capture();
    let mut tmux_panes = inventory
        .iter_mut()
        .flat_map(|session| session.windows.iter_mut())
        .flat_map(|window| window.panes.iter_mut())
        .collect::<Vec<_>>();
    let recipes = inspect(
        tmux_panes
            .iter_mut()
            .enumerate()
            .filter_map(|(index, pane)| {
                if agent_kind(&pane.restore.kind) {
                    pane.restore.agent = Some(SavedAgent::Unavailable);
                    Some((index, pane.process?, pane.restore.kind.as_str()))
                } else {
                    if pane.restore.kind == "unsupported" {
                        pane.restore.job = pane.process.and_then(|pid| {
                            super::jobs::capture(
                                pid,
                                std::path::Path::new(&pane.restore.cwd),
                                &windows,
                            )
                        });
                    }
                    None
                }
            }),
    );
    for (index, capture) in recipes {
        tmux_panes[index].restore.cwd = capture.cwd;
        tmux_panes[index].restore.agent = Some(capture.agent);
    }
    inventory
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "reads the current user tracker and live process metadata without saving or restoring anything"]
    fn live_snapshot_agent_capture() {
        let windows = super::super::TrackerClient::connect()
            .unwrap()
            .windows()
            .unwrap();
        let mut entries: Vec<_> = windows
            .into_iter()
            .filter(|window| window.class.eq_ignore_ascii_case("xfce4-terminal"))
            .map(|window| {
                let restore = super::super::infer_restore_spec(&window);
                (window, restore)
            })
            .collect();
        let inventory = snapshot(&mut entries);
        let mut counts = std::collections::BTreeMap::new();
        let mut jobs = 0;
        let mut missing_layouts = 0;
        for (window, restore) in entries {
            if let Some(job) = &restore.job
                && let Some(cwd) = &restore.cwd
            {
                job.argv(std::path::Path::new(cwd)).unwrap_or_else(|err| {
                    panic!("Unusable terminal recipe for PID {}: {err}", window.pid)
                });
                jobs += 1;
            }
            if let Some(saved) = &restore.tmux_session
                && !inventory
                    .iter()
                    .any(|session| super::super::tmux::same_session(saved, &session.identity))
            {
                missing_layouts += 1;
            }
            let agent = restore
                .agent
                .as_ref()
                .or_else(|| restore.tmux_pane.as_ref()?.agent.as_ref());
            let kind = match agent {
                Some(SavedAgent::Codex { .. }) => "codex",
                Some(SavedAgent::Agy { .. }) => "agy",
                Some(SavedAgent::Pi { .. }) => "pi",
                Some(SavedAgent::Unavailable) => {
                    eprintln!("Unverified snapshot agent in terminal PID {}", window.pid);
                    "unverified agent"
                }
                None if restore.tmux_session.is_some() => "other tmux",
                None if restore.job.is_some() => "terminal job",
                None => restore.terminal_kind.as_deref().unwrap_or("unknown"),
            };
            *counts.entry(kind.to_owned()).or_insert(0) += 1;
        }
        eprintln!("Terminal snapshot coverage: {counts:?}");
        eprintln!(
            "Verified terminal job recipes: {jobs}; missing attached tmux layouts: {missing_layouts}"
        );
        eprintln!(
            "tmux workspace coverage: {} sessions, {} windows",
            inventory.len(),
            inventory
                .iter()
                .map(|session| session.windows.len())
                .sum::<usize>()
        );
        assert!(!counts.is_empty());
    }
}
