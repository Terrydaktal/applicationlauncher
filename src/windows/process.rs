use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::models::ProcessChainEntry;

pub(crate) type ProcessTree = (
    HashMap<i32, Vec<i32>>,
    HashMap<i32, String>,
    HashMap<i32, i32>,
);

#[derive(Clone)]
pub(crate) struct ProcessStat {
    pub(crate) pid: i32,
    pub(crate) name: String,
    pub(crate) exited: bool,
    pub(crate) ppid: i32,
    pub(crate) process_group: i32,
    pub(crate) session: i32,
    pub(crate) tty: i32,
    pub(crate) foreground_process_group: i32,
}

pub(crate) fn parse_proc_stat(stat_content: &str) -> Option<ProcessStat> {
    let last_paren = stat_content.rfind(')')?;
    let (left, right) = stat_content.split_at(last_paren);

    let pid_part = left.split_whitespace().next()?;
    let pid: i32 = pid_part.parse().ok()?;

    let name_start = left.find('(')? + 1;
    let name = left[name_start..].to_string();

    let mut tokens = right[1..].split_whitespace();
    let exited = matches!(tokens.next()?, "Z" | "X" | "x");

    Some(ProcessStat {
        pid,
        name,
        exited,
        ppid: tokens.next()?.parse().ok()?,
        process_group: tokens.next()?.parse().ok()?,
        session: tokens.next()?.parse().ok()?,
        tty: tokens.next()?.parse().ok()?,
        foreground_process_group: tokens.next()?.parse().ok()?,
    })
}

pub(crate) fn read_process_stat(pid: i32) -> Option<ProcessStat> {
    let content = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_proc_stat(&content)
}

pub(crate) fn process_display_name(pid: i32, name: &str) -> String {
    process_display_name_with_image(name, || std::fs::read_link(format!("/proc/{pid}/exe")).ok())
}

pub(crate) fn process_display_name_with_image(
    name: &str,
    image: impl FnOnce() -> Option<PathBuf>,
) -> String {
    // Executing a pinned /proc/.../fd/N image makes Linux comm equal N, not argv[0].
    if !name.is_empty()
        && name.bytes().all(|byte| byte.is_ascii_digit())
        && let Some(image) = image()
        && let Some(path) = image.to_str()
        && let Some(basename) = Path::new(path.strip_suffix(" (deleted)").unwrap_or(path))
            .file_name()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
    {
        return basename.to_owned();
    }
    name.to_owned()
}

pub(crate) fn process_pty_path(pid: i32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
    let path = path.to_string_lossy();
    path.starts_with("/dev/pts/").then(|| path.into_owned())
}

pub(crate) fn is_terminal_foreground_process(
    process: &ProcessStat,
    terminal: &ProcessStat,
) -> bool {
    !process.exited
        && !terminal.exited
        && terminal.tty > 0
        && terminal.foreground_process_group > 0
        && process.session == terminal.session
        && process.tty == terminal.tty
        && process.process_group == terminal.foreground_process_group
}

pub(crate) fn get_process_tree() -> ProcessTree {
    let mut ppid_to_children = HashMap::new();
    let mut pid_to_name = HashMap::new();
    let mut pid_to_ppid = HashMap::new();

    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries {
            if let Ok(entry) = entry {
                let path = entry.path();
                if path.is_dir() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if name.chars().all(|c| c.is_ascii_digit()) {
                            let stat_path = path.join("stat");
                            if let Ok(content) = std::fs::read_to_string(stat_path) {
                                if let Some(stat) = parse_proc_stat(&content) {
                                    pid_to_name.insert(
                                        stat.pid,
                                        process_display_name(stat.pid, &stat.name),
                                    );
                                    pid_to_ppid.insert(stat.pid, stat.ppid);
                                    ppid_to_children
                                        .entry(stat.ppid)
                                        .or_insert_with(Vec::new)
                                        .push(stat.pid);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    (ppid_to_children, pid_to_name, pid_to_ppid)
}

pub(crate) fn is_shell(name: &str) -> bool {
    let n = name.to_lowercase();
    n == "bash"
        || n == "fish"
        || n == "zsh"
        || n == "sh"
        || n == "dash"
        || n == "tcsh"
        || n == "ksh"
}

pub(crate) fn find_terminal_leaf(
    terminal_pid: i32,
    ppid_to_children: &HashMap<i32, Vec<i32>>,
    pid_to_name: &HashMap<i32, String>,
) -> Option<(i32, String)> {
    find_terminal_leaf_with_stat_reader(
        terminal_pid,
        ppid_to_children,
        pid_to_name,
        read_process_stat,
    )
}

pub(crate) fn find_terminal_leaf_with_stat_reader(
    terminal_pid: i32,
    ppid_to_children: &HashMap<i32, Vec<i32>>,
    pid_to_name: &HashMap<i32, String>,
    mut stat_for_pid: impl FnMut(i32) -> Option<ProcessStat>,
) -> Option<(i32, String)> {
    // D-Bus can supply the foreground shell itself, not its terminal parent.
    // Keep that shell as the root so every sibling command is considered.
    let terminal_stat = if pid_to_name
        .get(&terminal_pid)
        .is_some_and(|name| is_shell(name))
    {
        stat_for_pid(terminal_pid).filter(|stat| !stat.exited)?
    } else {
        let mut candidates = ppid_to_children
            .get(&terminal_pid)?
            .iter()
            .filter_map(|pid| pid_to_name.get(pid).map(|name| (!is_shell(name), *pid)))
            .collect::<Vec<_>>();
        candidates.sort_unstable();
        candidates
            .into_iter()
            .find_map(|(_, pid)| stat_for_pid(pid).filter(|stat| !stat.exited))?
    };
    let root_pid = terminal_stat.pid;
    let root_name = pid_to_name.get(&root_pid)?.clone();

    let mut best_foreground = is_terminal_foreground_process(&terminal_stat, &terminal_stat)
        .then(|| (0_usize, root_pid, root_name.clone()));
    let mut pending = ppid_to_children
        .get(&root_pid)
        .into_iter()
        .flatten()
        .map(|pid| (*pid, 1_usize))
        .collect::<Vec<_>>();
    let mut visited = HashSet::new();

    while let Some((pid, depth)) = pending.pop() {
        if depth > 64 || !visited.insert(pid) {
            continue;
        }
        let Some(process_stat) = stat_for_pid(pid) else {
            continue;
        };

        // A process cannot return to the terminal's session after detaching from it,
        // so its entire subtree is irrelevant to foreground command selection.
        if process_stat.session != terminal_stat.session || process_stat.tty != terminal_stat.tty {
            continue;
        }

        if is_terminal_foreground_process(&process_stat, &terminal_stat) {
            let replace_best = best_foreground
                .as_ref()
                .is_none_or(|(best_depth, best_pid, _)| (depth, pid) > (*best_depth, *best_pid));
            if replace_best {
                if let Some(name) = pid_to_name.get(&pid) {
                    best_foreground = Some((depth, pid, name.clone()));
                }
            }
        }

        if let Some(children) = ppid_to_children.get(&pid) {
            pending.extend(
                children
                    .iter()
                    .take(4096usize.saturating_sub(visited.len()))
                    .map(|child| (*child, depth + 1)),
            );
        }
    }

    best_foreground
        .map(|(_, pid, name)| (pid, name))
        .or(Some((root_pid, root_name)))
}

pub(crate) fn build_process_chain(
    start_pid: i32,
    pid_to_name: &HashMap<i32, String>,
    pid_to_ppid: &HashMap<i32, i32>,
) -> Vec<ProcessChainEntry> {
    let mut chain = Vec::new();
    let mut current_pid = Some(start_pid);
    let mut visited = HashSet::new();

    while let Some(pid) = current_pid {
        if chain.len() >= 128 || !visited.insert(pid) {
            break;
        }
        let name = pid_to_name
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| pid.to_string());
        let exe_path = std::fs::read_link(format!("/proc/{}/exe", pid)).ok();
        chain.push(ProcessChainEntry {
            pid,
            name,
            exe_path,
        });

        current_pid = pid_to_ppid
            .get(&pid)
            .copied()
            .filter(|ppid| *ppid > 0 && *ppid != pid);
    }

    chain
}
pub(crate) fn display_path(path: &Path) -> String {
    if let Ok(home) = std::env::var("HOME") {
        let home_path = Path::new(&home);
        if let Ok(stripped) = path.strip_prefix(home_path) {
            if stripped.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!("~/{}", stripped.to_string_lossy());
        }
    }
    path.to_string_lossy().to_string()
}

pub(crate) fn normalize_metadata_search_value(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    for ch in value.chars() {
        let mapped = match ch {
            '—' | '–' | '−' => '-',
            '•' | '·' | '●' | '▪' | '◦' | '‣' => ' ',
            c if c.is_ascii() => c,
            _ => ' ',
        };
        normalized.push(mapped);
    }

    normalized.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn read_proc_cmdline(pid: i32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{}/cmdline", pid)).ok()?;
    let args = raw
        .split(|byte| *byte == 0)
        .filter_map(|part| {
            if part.is_empty() {
                return None;
            }
            std::str::from_utf8(part)
                .ok()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| value.to_string())
        })
        .collect::<Vec<_>>();
    (!args.is_empty()).then_some(args)
}

pub(crate) fn compact_command_part(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let candidate = trimmed.trim_end_matches('/');
    Path::new(candidate)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

pub(crate) fn summarize_command_line(args: &[String]) -> Option<String> {
    let first = args.first()?;
    let mut summary = vec![compact_command_part(first)];

    for arg in args.iter().skip(1) {
        if summary.len() >= 3 {
            break;
        }
        if arg.trim().is_empty() || arg.starts_with('-') {
            continue;
        }
        let compact = compact_command_part(arg);
        if compact.is_empty() || summary.iter().any(|part| part == &compact) {
            continue;
        }
        summary.push(compact);
    }

    (!summary.is_empty()).then_some(summary.join(" "))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_process_names_use_the_running_image_not_the_fd_number() {
        for (number, image, expected) in [
            (
                "11",
                "/home/lewis/repos/fish-shell/target/release/fish",
                "fish",
            ),
            (
                "13",
                "/home/lewis/repos/fish-shell/target/release/fish (deleted)",
                "fish",
            ),
            ("8", "/home/lewis/repos/codex/build/release/codex", "codex"),
            (
                "14",
                "/home/lewis/repos/xfce4-terminal/build/terminal/xfce4-terminal",
                "xfce4-terminal",
            ),
            ("123", "/usr/bin/123", "123"),
        ] {
            assert_eq!(
                process_display_name_with_image(number, || Some(image.into())),
                expected
            );
        }
        assert_eq!(process_display_name_with_image("11", || None), "11");
    }

    #[test]
    fn custom_process_names_are_preserved_without_reading_the_image() {
        for name in ["pi", "tmux: client", "codex-code-mode", "fish", "7z", ""] {
            assert_eq!(
                process_display_name_with_image(name, || panic!("not a descriptor name")),
                name
            );
        }
    }

    #[test]
    fn descriptor_launched_shell_finds_codex_and_keeps_its_window_title() {
        let stats = [
            "10 (14) S 1 10 10 0 -1",
            "20 (11) S 10 20 20 34840 20",
            "30 (8) S 20 20 20 34840 20",
        ]
        .map(|line| parse_proc_stat(line).unwrap())
        .into_iter()
        .map(|stat| (stat.pid, stat))
        .collect::<HashMap<_, _>>();
        let names = stats
            .iter()
            .map(|(&pid, stat)| {
                let image = match pid {
                    10 => "/fixture/xfce4-terminal",
                    20 => "/fixture/fish (deleted)",
                    30 => "/fixture/codex",
                    _ => unreachable!(),
                };
                (
                    pid,
                    process_display_name_with_image(&stat.name, || Some(image.into())),
                )
            })
            .collect();
        let children = HashMap::from([(10, vec![20]), (20, vec![30])]);
        for root in [10, 20] {
            let (pid, name) = find_terminal_leaf_with_stat_reader(root, &children, &names, |pid| {
                stats.get(&pid).cloned()
            })
            .unwrap();
            assert_eq!((pid, name.as_str()), (30, "codex"));
            let title =
                "codex - ~/Dev/sites/knowthatstuff - Fix MathJax rendering in PMD - Terminal";
            assert_eq!(
                crate::terminal_display_title(
                    title,
                    &name,
                    Some("codex resume"),
                    Some("~/Dev/sites/knowthatstuff"),
                    None,
                ),
                title
            );
        }
        assert_eq!(
            find_terminal_leaf_with_stat_reader(20, &HashMap::new(), &names, |pid| {
                stats.get(&pid).cloned()
            }),
            Some((20, "fish".into()))
        );
    }

    #[test]
    fn shell_foreground_scan_compares_all_sibling_programs() {
        let stats = [
            "20 (fish) S 10 20 20 34840 30",
            "30 (bash) S 20 30 20 34840 30",
            "40 (ssh) S 30 30 20 34840 30",
            "50 (pi) S 30 30 20 34840 30",
            "60 (electron) S 50 60 60 34841 60",
            "70 (background) S 30 70 20 34840 30",
        ]
        .map(|line| parse_proc_stat(line).unwrap())
        .into_iter()
        .map(|stat| (stat.pid, stat))
        .collect::<HashMap<_, _>>();
        let names = stats
            .iter()
            .map(|(&pid, stat)| (pid, stat.name.clone()))
            .collect();
        for siblings in [vec![40, 50, 70], vec![70, 50, 40]] {
            let children = HashMap::from([
                (10, vec![20]),
                (20, vec![30]),
                (30, siblings),
                (50, vec![60]),
            ]);
            for start in [30, 20, 10] {
                assert_eq!(
                    find_terminal_leaf_with_stat_reader(start, &children, &names, |pid| stats
                        .get(&pid)
                        .cloned()),
                    Some((50, "pi".into())),
                    "root={start}: the SSH sibling must not hide Pi; background/detached children must stay excluded"
                );
            }
        }
    }

    #[test]
    fn an_idle_shell_is_its_own_foreground_fallback() {
        let shell = parse_proc_stat("20 (fish) S 10 20 20 34840 20").unwrap();
        assert_eq!(
            find_terminal_leaf_with_stat_reader(
                20,
                &HashMap::new(),
                &HashMap::from([(20, "fish".into())]),
                |pid| (pid == 20).then(|| shell.clone())
            ),
            Some((20, "fish".into()))
        );
    }

    #[test]
    fn exited_children_cannot_replace_the_shell_in_the_window_title() {
        let shell = parse_proc_stat("20 (fish) S 10 20 20 34840 20").unwrap();
        let children = HashMap::from([(20, vec![30])]);
        let names = HashMap::from([(20, "fish".into()), (30, "wl-copy".into())]);

        for (state, expected_pid, expected_name) in [
            ("Z", 20, "fish"),
            ("X", 20, "fish"),
            ("x", 20, "fish"),
            ("R", 30, "wl-copy"),
        ] {
            let child =
                parse_proc_stat(&format!("30 (wl-copy) {state} 20 20 20 34840 20")).unwrap();
            assert_eq!(
                find_terminal_leaf_with_stat_reader(20, &children, &names, |pid| match pid {
                    20 => Some(shell.clone()),
                    30 => Some(child.clone()),
                    _ => None,
                }),
                Some((expected_pid, expected_name.into())),
                "process state {state}",
            );
        }
    }
}
