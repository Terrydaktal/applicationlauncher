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
) {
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
        snapshot(&mut entries);
        let mut counts = std::collections::BTreeMap::new();
        for (window, restore) in entries {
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
                None => restore.terminal_kind.as_deref().unwrap_or("unknown"),
            };
            *counts.entry(kind.to_owned()).or_insert(0) += 1;
        }
        eprintln!("Terminal snapshot coverage: {counts:?}");
        assert!(!counts.is_empty());
    }
}
