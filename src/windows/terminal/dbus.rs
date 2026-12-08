pub(crate) use applicationlauncher::terminal_dbus::{
    fetch_terminal_dbus_records, parse_terminal_dbus_records, terminal_dbus_service_names,
};
pub(crate) fn terminal_record_for_window<'a>(
    terminal_pid: i32,
    raw_title: &str,
    records: &'a [TerminalDbusRecord],
) -> Option<&'a TerminalDbusRecord> {
    if let Ok(terminal_pid) = u32::try_from(terminal_pid) {
        let process_records = records
            .iter()
            .filter(|record| {
                record.active
                    && record.terminal_pid == terminal_pid
                    && (record.child_pid > 0 || record.foreground_pid > 0)
            })
            .collect::<Vec<_>>();
        if process_records.len() == 1 {
            return process_records.into_iter().next();
        }

        if let Ok(matched) = unique_titled_tab(
            process_records,
            |record| record,
            raw_title,
            normalize_window_sort_title,
        ) {
            return Some(matched);
        }
    }

    terminal_record_for_window_title(raw_title, records)
}

pub(crate) fn terminal_record_for_window_title<'a>(
    raw_title: &str,
    records: &'a [TerminalDbusRecord],
) -> Option<&'a TerminalDbusRecord> {
    unique_titled_tab(
        records
            .iter()
            .filter(|record| record.child_pid > 0 || record.foreground_pid > 0),
        |record| record,
        raw_title,
        normalize_window_sort_title,
    )
    .ok()
}

pub(crate) fn terminal_server_has_dbus_records(
    terminal_pid: i32,
    records: &[TerminalDbusRecord],
    pid_to_ppid: &HashMap<i32, i32>,
) -> bool {
    let terminal_pid_u32 = u32::try_from(terminal_pid).ok();
    records.iter().any(|record| {
        terminal_pid_u32 == Some(record.terminal_pid)
            || [record.child_pid, record.foreground_pid]
                .into_iter()
                .filter_map(|pid| i32::try_from(pid).ok())
                .any(|mut pid| {
                    let mut visited = HashSet::new();
                    while pid > 0 && visited.insert(pid) {
                        if pid == terminal_pid {
                            return true;
                        }
                        let Some(parent) = pid_to_ppid.get(&pid).copied() else {
                            break;
                        };
                        pid = parent;
                    }
                    false
                })
    })
}

pub(crate) fn terminal_window_identity(win: &WindowInfo) -> TerminalWindowIdentity {
    let mut identity = TerminalWindowIdentity {
        normalized_title: normalize_window_sort_title(&win.raw_title),
        cwd: win.cwd_path.clone(),
        ..Default::default()
    };

    if let Some(pid) = win.pid.and_then(|pid| u32::try_from(pid).ok()) {
        identity.process_pids.insert(pid);
    }

    for entry in &win.process_chain {
        if let Ok(pid) = u32::try_from(entry.pid) {
            identity.process_pids.insert(pid);
        }
        if let Some(stat) = read_process_stat(entry.pid) {
            if let Ok(process_group) = u32::try_from(stat.process_group) {
                identity.process_groups.insert(process_group);
            }
        }
        if let Some(pty) = process_pty_path(entry.pid) {
            identity.ptys.insert(pty);
        }
    }

    identity
}

pub(crate) fn select_terminal_tab(
    identity: &TerminalWindowIdentity,
    records: &[TerminalDbusRecord],
) -> Result<String, String> {
    let active_records: Vec<&TerminalDbusRecord> =
        records.iter().filter(|record| record.active).collect();
    if active_records.is_empty() {
        return Err("XFCE4 Terminal reported no active terminal tabs".to_string());
    }

    let matching_title_count = active_records
        .iter()
        .filter(|record| {
            !identity.normalized_title.is_empty()
                && normalize_window_sort_title(&record.window_title) == identity.normalized_title
        })
        .count();
    let mut candidates = Vec::new();

    for record in active_records {
        let pty_match = !record.pty.is_empty() && identity.ptys.contains(&record.pty);
        let child_match = record.child_pid > 0 && identity.process_pids.contains(&record.child_pid);
        let process_group_match =
            record.foreground_pgid > 0 && identity.process_groups.contains(&record.foreground_pgid);
        let title_match = !identity.normalized_title.is_empty()
            && normalize_window_sort_title(&record.window_title) == identity.normalized_title;
        let cwd_match = identity.cwd.as_ref().is_some_and(|cwd| {
            !record.working_directory.is_empty()
                && Path::new(&record.working_directory) == cwd.as_path()
        });
        let has_process_identity = pty_match || child_match || process_group_match;

        if !has_process_identity && !(title_match && matching_title_count == 1) {
            continue;
        }

        let score = u32::from(pty_match) * 1000
            + u32::from(child_match) * 700
            + u32::from(process_group_match) * 600
            + u32::from(title_match) * 200
            + u32::from(cwd_match) * 100;
        candidates.push((score, record));
    }

    candidates.sort_by(|left, right| right.0.cmp(&left.0));
    let Some((best_score, best)) = candidates.first() else {
        return Err(
            "Could not safely match this window to an active XFCE4 Terminal tab".to_string(),
        );
    };
    if candidates
        .iter()
        .skip(1)
        .any(|(score, _)| score == best_score)
    {
        return Err(format!(
            "Multiple XFCE4 Terminal tabs match this window (window UUID {})",
            best.window_uuid
        ));
    }

    Ok(best.tab_uuid.clone())
}
use crate::models::{TerminalDbusRecord, TerminalWindowIdentity, WindowInfo};
use crate::{normalize_window_sort_title, process_pty_path, read_process_stat};
use applicationlauncher::terminal_dbus::unique_titled_tab;
use std::collections::{HashMap, HashSet};
use std::path::Path;
