use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use applicationlauncher::tracker::{LiveTmuxPane, LiveTmuxReader};
use eframe::egui;

use super::titles::{compact_tmux_caption_app, is_tmux_chat_path};
use crate::models::{ProcessChainEntry, WindowInfo};
use crate::windows::{
    display_path, is_codex_process, is_configured_codex_title, is_terminal_class,
    read_proc_cmdline, read_process_stat, resolve_window_icon, summarize_command_line,
    terminal_display_title, terminal_parent_program, tmux_codex_display_title,
};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const FAILURE_GRACE: Duration = Duration::from_secs(2);
const MAX_TARGETS: usize = 512;

#[derive(Clone, PartialEq, Eq)]
struct Target {
    id: String,
    owner_pid: Option<i32>,
    client_pid: Option<i32>,
    root_pid: i32,
    class: String,
    desktop_file_name: Option<String>,
    executable: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TmuxWindowMetadata {
    owner_pid: Option<i32>,
    pub(crate) pane: LiveTmuxPane,
    chain: Vec<ProcessChainEntry>,
    command_line: Option<String>,
    command_summary: Option<String>,
    icon_path: Option<PathBuf>,
}

impl TmuxWindowMetadata {
    pub(crate) fn apply(&self, window: &mut WindowInfo) {
        if window.pid != self.owner_pid || !is_terminal_class(&window.class.to_lowercase()) {
            return;
        }
        window.title = if is_compact_chat_title(&self.pane.session.session_name, &window.raw_title)
        {
            window.raw_title.clone()
        } else {
            detailed_title(&self.pane, &self.chain, self.command_summary.as_deref())
        };
        window.active_process = Some(self.pane.process_name.clone());
        window.cwd_path = Some(self.pane.cwd.clone());
        window.command_line = self.command_line.clone();
        window.command_summary = self.command_summary.clone();
        window.process_chain = self.chain.clone();
        window.icon_path = self.icon_path.clone();
        window.tmux_pane = Some(self.pane.clone());
    }
}

fn is_compact_chat_title(session: &str, caption: &str) -> bool {
    let Some((directory, app)) = session.rsplit_once('-') else {
        return false;
    };
    is_tmux_chat_path(directory)
        && matches!(app, "codex" | "agy" | "pi")
        && compact_tmux_caption_app(caption).is_some()
}

fn detailed_title(
    pane: &LiveTmuxPane,
    chain: &[ProcessChainEntry],
    summary: Option<&str>,
) -> String {
    let parent = terminal_parent_program(&pane.process_name, chain);
    let cwd = display_path(&pane.cwd);
    let mut title = if is_codex_process(&pane.process_name)
        || parent == Some("codex")
        || is_configured_codex_title(&pane.title)
    {
        tmux_codex_display_title(&pane.title, &cwd)
    } else {
        terminal_display_title(&pane.title, &pane.process_name, summary, Some(&cwd), parent)
    };
    // Match tmux's desktop-title separator conversion without changing the pane title.
    if title.contains(" | ") {
        title = title.replace(" | ", " - ");
    }
    format!("tmux: {} - {title}", pane.session.session_name)
}

pub(crate) fn compact_tmux_search_title(window: &WindowInfo) -> Option<String> {
    let pane = window.tmux_pane.as_ref()?;
    is_compact_chat_title(&pane.session.session_name, &window.raw_title).then(|| {
        detailed_title(
            pane,
            &window.process_chain,
            window.command_summary.as_deref(),
        )
    })
}

#[derive(Default)]
struct State {
    targets: Vec<Target>,
    latest: Option<HashMap<String, TmuxWindowMetadata>>,
    stopped: bool,
}

pub(crate) struct TmuxMonitor {
    shared: Arc<(Mutex<State>, Condvar)>,
    targets: Vec<Target>,
}

impl TmuxMonitor {
    pub(crate) fn new(ctx: egui::Context, theme: String) -> Self {
        let shared: Arc<(Mutex<State>, Condvar)> = Arc::default();
        let worker_state = Arc::clone(&shared);
        applicationlauncher::spawn_worker!("tmux-live-panes", move |worker| {
            let mut previous = HashMap::new();
            let mut successes = HashMap::new();
            let mut reader = LiveTmuxReader::default();
            applicationlauncher::observe! { worker.set_state("waiting"); }
            loop {
                let started = Instant::now();
                let targets = {
                    let (mutex, wake) = &*worker_state;
                    let mut state = mutex.lock().unwrap_or_else(|err| err.into_inner());
                    while !state.stopped && state.targets.is_empty() {
                        previous.clear();
                        successes.clear();
                        state = wake.wait(state).unwrap_or_else(|err| err.into_inner());
                    }
                    if state.stopped {
                        break;
                    }
                    state.targets.clone()
                };
                applicationlauncher::observe! { worker.set_state("checking-terminal-foreground"); }
                let mut stats = HashMap::new();
                let clients: HashMap<_, _> = targets
                    .iter()
                    .filter_map(|target| {
                        let pid = client_for_target(target, &mut stats)?;
                        Some((target.id.as_str(), pid))
                    })
                    .collect();
                let pids: Vec<_> = clients
                    .values()
                    .copied()
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                applicationlauncher::observe! { worker.set_state("reading-tmux-panes"); }
                let panes = reader.capture(&pids);
                let now = Instant::now();
                let mut current = HashMap::new();
                for target in &targets {
                    let Some(&client_pid) = clients.get(target.id.as_str()) else {
                        continue;
                    };
                    match panes.get(&client_pid) {
                        Some(Some(pane)) => {
                            let metadata = if let Some(old) =
                                previous
                                    .get(&target.id)
                                    .filter(|old: &&TmuxWindowMetadata| {
                                        same_process_context(&old.pane, pane)
                                    }) {
                                let mut metadata = old.clone();
                                metadata.pane = pane.clone();
                                metadata.owner_pid = target.owner_pid;
                                metadata
                            } else {
                                pane_metadata(target, pane, &theme)
                            };
                            current.insert(target.id.clone(), metadata);
                            successes.insert(target.id.clone(), now);
                        }
                        None if successes
                            .get(&target.id)
                            .is_some_and(|last| now.duration_since(*last) < FAILURE_GRACE) =>
                        {
                            if let Some(old) = previous.get(&target.id).filter(|old| {
                                old.pane.client_pid == client_pid
                                    && old.owner_pid == target.owner_pid
                            }) {
                                current.insert(target.id.clone(), old.clone());
                            }
                        }
                        _ => {}
                    }
                }
                successes.retain(|id, _| current.contains_key(id));
                let (mutex, wake) = &*worker_state;
                let mut state = mutex.lock().unwrap_or_else(|err| err.into_inner());
                if state.stopped {
                    break;
                }
                if state.targets != targets {
                    continue;
                }
                let changed = current != previous;
                if changed {
                    // Latest state only: hidden/minimized launchers never replay a backlog.
                    state.latest = Some(current.clone());
                    previous = current;
                }
                drop(state);
                if changed {
                    ctx.request_repaint();
                }
                let state = mutex.lock().unwrap_or_else(|err| err.into_inner());
                if state.stopped {
                    break;
                }
                if state.targets != targets {
                    continue;
                }
                // Discover a shell entering tmux without repeatedly scanning /proc.
                // Idle terminals need only a cheap foreground-group check every two seconds.
                let interval = if pids.is_empty() {
                    Duration::from_secs(2)
                } else {
                    POLL_INTERVAL
                };
                let delay = interval.saturating_sub(started.elapsed());
                applicationlauncher::observe! { worker.set_state("waiting"); }
                let _ = wake.wait_timeout(state, delay);
            }
        });
        Self {
            shared,
            targets: Vec::new(),
        }
    }

    pub(crate) fn sync_windows(&mut self, windows: &[WindowInfo]) {
        let previous_targets: HashMap<_, _> = self
            .targets
            .iter()
            .map(|target| (target.id.as_str(), target))
            .collect();
        let targets: Vec<_> = windows
            .iter()
            .filter_map(|window| {
                let previous = previous_targets
                    .get(window.id.as_str())
                    .copied()
                    .filter(|target| target.owner_pid == window.pid);
                let mut target = target_for_window(window).or_else(|| {
                    is_terminal_class(&window.class.to_lowercase())
                        .then(|| previous.cloned())
                        .flatten()
                })?;
                if window.tmux_pane.is_some()
                    && let Some(previous) = previous
                {
                    // Keep the outer shell's PTY even after the visible execution
                    // chain moves into the pane. It survives detach and server failure.
                    target.root_pid = previous.root_pid;
                }
                Some(target)
            })
            .take(MAX_TARGETS)
            .collect();
        if targets == self.targets {
            return;
        }
        let (mutex, wake) = &*self.shared;
        let mut state = mutex.lock().unwrap_or_else(|err| err.into_inner());
        state.targets = targets.clone();
        if targets.is_empty() {
            state.latest = Some(HashMap::new());
        }
        self.targets = targets;
        wake.notify_one();
    }

    pub(crate) fn take_latest(&self) -> Option<HashMap<String, TmuxWindowMetadata>> {
        self.shared
            .0
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .latest
            .take()
    }
}

impl Drop for TmuxMonitor {
    fn drop(&mut self) {
        let (mutex, wake) = &*self.shared;
        mutex.lock().unwrap_or_else(|err| err.into_inner()).stopped = true;
        wake.notify_one();
    }
}

fn target_for_window(window: &WindowInfo) -> Option<Target> {
    if !is_terminal_class(&window.class.to_lowercase()) {
        return None;
    }
    let client_pid = window
        .tmux_pane
        .as_ref()
        .map(|pane| pane.client_pid)
        .or_else(|| {
            window
                .process_chain
                .iter()
                .find(|entry| entry.name.starts_with("tmux") && !entry.name.contains("server"))
                .map(|entry| entry.pid)
        });
    let root_pid = if window.tmux_pane.is_some() {
        client_pid
    } else {
        window
            .process_chain
            .iter()
            .rev()
            .find(|entry| crate::windows::is_shell(&entry.name))
            .or_else(|| window.process_chain.first())
            .map(|entry| entry.pid)
            .or(client_pid)
    }?;
    Some(Target {
        id: window.id.clone(),
        owner_pid: window.pid,
        client_pid,
        root_pid,
        class: window.class.clone(),
        desktop_file_name: window.desktop_file_name.clone(),
        executable: window.exe_path.clone(),
    })
}

fn client_for_target(
    target: &Target,
    stats: &mut HashMap<i32, Option<crate::windows::process::ProcessStat>>,
) -> Option<i32> {
    let mut read = |pid| {
        stats
            .entry(pid)
            .or_insert_with(|| read_process_stat(pid))
            .clone()
    };
    let root = read(target.root_pid)?;
    // A relaunched Fish can lead the foreground group while its tmux child
    // uses that same group. The known client still needs the live PTY checks.
    let foreground = [Some(root.foreground_process_group), target.client_pid]
        .into_iter()
        .flatten()
        .filter_map(&mut read)
        .find(|candidate| {
            candidate.name.starts_with("tmux")
                && !candidate.name.contains("server")
                && crate::windows::is_terminal_foreground_process(candidate, &root)
        })?;
    let owner = target.owner_pid?;
    let mut pid = foreground.pid;
    let mut visited = HashSet::new();
    for _ in 0..64 {
        if pid == owner {
            return Some(foreground.pid);
        }
        if pid <= 0 || !visited.insert(pid) {
            break;
        }
        pid = read(pid)?.ppid;
    }
    None
}

pub(crate) fn capture_window_pane(window: &WindowInfo) -> Option<TmuxWindowMetadata> {
    if window.tmux_pane.is_some() {
        return None;
    }
    let target = target_for_window(window)?;
    let pid = client_for_target(&target, &mut HashMap::new())?;
    let pane = LiveTmuxReader::default().capture(&[pid]).remove(&pid)??;
    Some(pane_metadata(&target, &pane, "breeze-dark"))
}

fn same_process_context(old: &LiveTmuxPane, new: &LiveTmuxPane) -> bool {
    old.client_pid == new.client_pid
        && old.session == new.session
        && old.pane_id == new.pane_id
        && old.pane_pid == new.pane_pid
        && old.process_pid == new.process_pid
        && old.process_name == new.process_name
        && old.cwd == new.cwd
}

fn pane_metadata(target: &Target, pane: &LiveTmuxPane, theme: &str) -> TmuxWindowMetadata {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut pid = pane.process_pid;
    while pid > 0 && chain.len() < 64 && visited.insert(pid) {
        let Some(stat) = read_process_stat(pid) else {
            break;
        };
        chain.push(ProcessChainEntry {
            pid,
            name: stat.name,
            exe_path: std::fs::read_link(format!("/proc/{pid}/exe")).ok(),
        });
        pid = stat.ppid;
    }
    let args = read_proc_cmdline(pane.process_pid);
    TmuxWindowMetadata {
        owner_pid: target.owner_pid,
        pane: pane.clone(),
        chain,
        command_summary: args.as_deref().and_then(summarize_command_line),
        command_line: args.map(|args| args.join(" ")),
        icon_path: resolve_window_icon(
            theme,
            &target.class,
            target.desktop_file_name.as_deref(),
            Some(&pane.process_name),
            target.executable.as_deref(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> WindowInfo {
        WindowInfo {
            id: "window".into(),
            pid: Some(100),
            title: "tmux new-session -A ~ - Terminal".into(),
            raw_title: "tmux new-session -A ~ - Terminal".into(),
            class: "xfce4-terminal".into(),
            desktop_file_name: None,
            minimized: Some(false),
            demands_attention: false,
            icon_path: None,
            active_process: Some("tmux: client".into()),
            exe_path: Some("/usr/bin/xfce4-terminal".into()),
            cwd_path: Some("/home/lewis".into()),
            command_line: None,
            command_summary: None,
            geometry: Some((10, 20, 800, 600)),
            process_chain: vec![ProcessChainEntry {
                pid: 101,
                name: "tmux: client".into(),
                exe_path: Some("/usr/bin/tmux".into()),
            }],
            tmux_pane: None,
            last_activated_at_ms: Some(123),
            activation_sequence: 2,
        }
    }

    fn metadata() -> TmuxWindowMetadata {
        TmuxWindowMetadata {
            owner_pid: Some(100),
            pane: LiveTmuxPane {
                client_pid: 101,
                session: applicationlauncher::tracker::TmuxSession {
                    socket_path: "/tmp/server".into(),
                    server_pid: 200,
                    session_id: "$1".into(),
                    session_name: "diet".into(),
                    created_at: 123,
                },
                pane_id: "%1".into(),
                pane_pid: 300,
                process_pid: 301,
                process_name: "codex".into(),
                cwd: "/tasks/diet".into(),
                title: "\u{280b} diet".into(),
            },
            chain: vec![
                ProcessChainEntry {
                    pid: 301,
                    name: "codex".into(),
                    exe_path: Some("/repos/codex/codex".into()),
                },
                ProcessChainEntry {
                    pid: 200,
                    name: "tmux: server".into(),
                    exe_path: Some("/usr/bin/tmux".into()),
                },
            ],
            command_line: Some("codex resume --last".into()),
            command_summary: Some("codex resume".into()),
            icon_path: None,
        }
    }

    #[test]
    fn generated_sessions_keep_the_exact_xfce_caption_and_pane_metadata() {
        for (session, caption) in [
            (
                "~/Dev/netmgr-codex",
                "tmux - c\u{0336}o\u{0336}d\u{0336}e\u{0336}x\u{0336} - ~/Dev/netmgr - Terminal",
            ),
            (
                "~/tasks/phone-management-agy",
                "tmux - a\u{0335}g\u{0335}y\u{0335} - ~/tasks/phone-management - T\u{0336}erminal",
            ),
            (
                "/tasks/diet-pi",
                "tmux - \u{03c0}\u{0336} - /tasks/diet - Terminal",
            ),
            (
                "/tasks/diet-pi",
                "tmux - pi - cachyos - /tasks/diet - Terminal",
            ),
            ("~-codex", "tmux - codex - ~ - Terminal"),
            ("~/project-codex", "tmux - fish - ~/project - Terminal"),
            ("~/project-agy", "tmux - bash - ~/project - Terminal"),
            ("~/project-pi", "tmux - htop - ~/project - Terminal"),
            ("~/project-codex", "tmux - agy - ~/project - Terminal"),
        ] {
            let mut window = window();
            window.raw_title = caption.into();
            assert_eq!(
                terminal_display_title(caption, "tmux: client", None, Some("~"), None),
                caption,
            );
            let mut tmux = metadata();
            tmux.pane.session.session_name = session.into();
            tmux.apply(&mut window);
            assert_eq!(window.title, caption);
            assert_eq!(window.raw_title, caption);
            assert_eq!(window.tmux_pane.as_ref(), Some(&tmux.pane));
            assert_eq!(window.command_summary, tmux.command_summary);
        }
    }

    #[test]
    fn manual_sessions_and_noncompact_captions_still_use_the_detailed_formatter() {
        for (session, caption) in [
            ("diet-codex", "tmux - codex - /tasks/diet - Terminal"),
            ("/tasks/diet-codex", "tmux - pi - not-a-path - Terminal"),
            (
                "/tasks/diet-codex",
                "tmux: /tasks/diet-codex - Previous title",
            ),
        ] {
            let mut window = window();
            window.raw_title = caption.into();
            let mut tmux = metadata();
            tmux.pane.session.session_name = session.into();
            tmux.apply(&mut window);
            assert_eq!(
                window.title,
                format!("tmux: {session} - codex: \u{280b} /tasks/diet - Terminal")
            );
            assert!(compact_tmux_search_title(&window).is_none());
        }
    }

    #[test]
    fn compact_caption_keeps_the_task_searchable_and_attention_live() {
        let mut window = window();
        window.raw_title =
            "tmux - c\u{0336}o\u{0336}d\u{0336}e\u{0336}x\u{0336} - /tasks/diet - Terminal".into();
        let mut tmux = metadata();
        tmux.pane.session.session_name = "/tasks/diet-codex".into();
        tmux.pane.title = "[ ! ] Action Required - Snapshot reconciliation".into();
        tmux.apply(&mut window);
        assert_eq!(window.title, window.raw_title);
        assert!(crate::search::window_requires_attention(&window));
        let document = crate::search::window_search_document(&window);
        let query =
            fuzzy_rank::fields::fuzzy::MetadataQuery::new("Snapshot reconciliation").unwrap();
        assert!(
            query
                .search_rank_prepared(document.candidate(0.0))
                .is_some()
        );

        let mut updated = window.clone();
        tmux.pane.title = "Another task".into();
        tmux.apply(&mut updated);
        assert_eq!(window.title, updated.title);
        assert!(!crate::search::window_search_metadata_equal(
            &window, &updated
        ));
        assert!(!crate::search::window_requires_attention(&updated));
    }

    #[test]
    fn pi_panes_normalize_the_program_glyph_without_losing_strikethrough_or_spinner() {
        for mark in ['\u{0335}', '\u{0336}'] {
            let mut window = window();
            let raw_title = window.raw_title.clone();
            let mut metadata = metadata();
            metadata.pane.process_name = "pi".into();
            metadata.chain.clear();
            metadata.command_line = Some("pi".into());
            metadata.command_summary = Some("pi".into());
            for path in ["diet", "/tasks/diet"] {
                metadata.pane.title = format!("\u{03c0}{mark} - \u{280b} {path}");
                metadata.apply(&mut window);
                assert_eq!(
                    window.title,
                    format!("tmux: diet - p{mark}i{mark} - \u{280b} /tasks/diet - Terminal")
                );
                assert_eq!(window.raw_title, raw_title);
                assert_eq!(
                    window.tmux_pane.as_ref().unwrap().title,
                    metadata.pane.title
                );
            }
        }
    }

    #[test]
    fn searching_pi_tracks_the_caption_even_when_a_wrapper_owns_the_foreground() {
        let mut window = window();
        window.raw_title = "tmux: girls - \u{03c0}\u{0336} - ~/tasks/girls - Terminal".into();
        let mut metadata = metadata();
        metadata.pane.session.session_name = "girls".into();
        metadata.pane.process_name = "bash".into();
        metadata.pane.cwd = "/tasks/girls".into();
        metadata.pane.title = "\u{03c0}\u{0336} - ~/tasks/girls".into();
        metadata.chain.clear();
        metadata.command_line = Some("bash launcher".into());
        metadata.command_summary = Some("bash launcher".into());
        metadata.apply(&mut window);
        let (query, _) = crate::search::search_queries("pi").unwrap();
        let rank = |window| {
            crate::search::search_rank_for_values(
                &query,
                &crate::search::window_search_values(window),
            )
        };
        assert_eq!(window.active_process.as_deref(), Some("bash"));
        assert!(rank(&window).is_some());

        let mut next = window.clone();
        next.tmux_pane.as_mut().unwrap().title = "bash ~/tasks/girls".into();
        assert!(rank(&next).is_none());
        assert!(!crate::search::window_search_metadata_equal(&window, &next));
    }

    #[test]
    fn pane_overlays_only_inner_metadata_and_keeps_outer_client_mapping() {
        let mut window = window();
        metadata().apply(&mut window);
        assert_eq!(
            window.title,
            "tmux: diet - codex: \u{280b} /tasks/diet - Terminal"
        );
        assert_eq!(window.active_process.as_deref(), Some("codex"));
        assert_eq!(
            window.cwd_path.as_deref(),
            Some(std::path::Path::new("/tasks/diet"))
        );
        assert_eq!(window.pid, Some(100));
        assert_eq!(
            window.exe_path.as_deref(),
            Some(std::path::Path::new("/usr/bin/xfce4-terminal"))
        );
        assert_eq!(window.process_chain[0].pid, 301);
        assert_eq!(target_for_window(&window).unwrap().client_pid, Some(101));
        assert_eq!(window.raw_title, "tmux new-session -A ~ - Terminal");
        assert_eq!(window.geometry, Some((10, 20, 800, 600)));
    }

    #[test]
    fn spinner_frames_do_not_invalidate_search_but_pane_switches_do() {
        let mut window = window();
        let mut first = metadata();
        first.apply(&mut window);
        let previous = window.clone();
        first.pane.title = "\u{2834} diet".into();
        assert!(same_process_context(
            &previous.tmux_pane.as_ref().unwrap(),
            &first.pane
        ));
        first.apply(&mut window);
        assert_ne!(window.title, previous.title);
        assert!(crate::search::window_search_metadata_equal(
            &previous, &window
        ));
        first.pane.pane_id = "%2".into();
        first.pane.cwd = "/tasks/other".into();
        first.pane.title = "other".into();
        assert!(!same_process_context(
            previous.tmux_pane.as_ref().unwrap(),
            &first.pane
        ));
        first.apply(&mut window);
        assert!(!crate::search::window_search_metadata_equal(
            &previous, &window
        ));
    }

    #[test]
    fn session_label_is_searchable_and_updates_on_session_rename_without_duplication() {
        let mut window = window();
        let mut metadata = metadata();
        metadata.apply(&mut window);
        let previous = window.clone();
        metadata.apply(&mut window);
        assert_eq!(window, previous);

        metadata.pane.session.session_name = "opsec".into();
        metadata.apply(&mut window);
        assert_eq!(
            window.title,
            "tmux: opsec - codex: \u{280b} /tasks/diet - Terminal"
        );
        assert!(!crate::search::window_search_metadata_equal(
            &previous, &window
        ));
        assert!(
            crate::search::window_search_values(&window)
                .iter()
                .any(|(priority, value)| *priority == 0 && value.contains("tmux: opsec"))
        );
        let document = crate::search::window_search_document(&window);
        let query = fuzzy_rank::fields::fuzzy::MetadataQuery::new("opsec").unwrap();
        assert!(
            query
                .search_rank_prepared(document.candidate(0.0))
                .is_some()
        );
        assert_eq!(window.active_process.as_deref(), Some("codex"));
        assert_eq!(
            crate::search::terminal_window_subgroup_key(&window),
            "codex"
        );
    }

    #[test]
    fn session_label_preserves_attention_and_nonstandard_title_separators() {
        let mut window = window();
        let mut metadata = metadata();
        metadata.pane.session.session_name = "Terminal".into();
        metadata.pane.title = "[ . ] Action Required - diet".into();
        metadata.apply(&mut window);
        assert_eq!(
            window.title,
            "tmux: Terminal - codex: [ . ] Action Required /tasks/diet - Terminal"
        );
        assert!(crate::search::window_requires_attention(&window));
        let previous_sort_title = crate::search::window_sort_title_key(&window);
        metadata.pane.title = "[ ! ] Action Required - diet".into();
        metadata.apply(&mut window);
        assert_eq!(
            crate::search::window_sort_title_key(&window),
            previous_sort_title
        );

        metadata.pane.session.session_name = "opsec".into();
        metadata.pane.process_name = "fish".into();
        metadata.chain.clear();
        metadata.command_summary = Some("fish".into());
        metadata.pane.title = "diet | Terminal".into();
        metadata.apply(&mut window);
        assert_eq!(window.title, "tmux: opsec - fish - /tasks/diet - Terminal");
    }

    #[test]
    fn fish_command_directory_pane_titles_keep_session_and_full_cwd_without_duplication() {
        let mut window = window();
        let mut metadata = metadata();
        metadata.pane.session.session_name = "opsec".into();
        metadata.pane.process_name = "fish".into();
        metadata.pane.cwd = "/tasks/directory with spaces".into();
        metadata.chain.clear();
        metadata.command_summary = Some("fish".into());
        for pane_title in [
            "fish /t/directory with spaces",
            "fish /t/directory with spaces - Terminal",
        ] {
            metadata.pane.title = pane_title.into();
            metadata.apply(&mut window);
            assert_eq!(
                window.title,
                "tmux: opsec - fish - /tasks/directory with spaces - Terminal"
            );
            assert_eq!(window.active_process.as_deref(), Some("fish"));
            assert_eq!(window.tmux_pane.as_ref().unwrap().title, pane_title);
            let previous = window.clone();
            metadata.apply(&mut window);
            assert_eq!(window, previous);
        }
    }

    #[test]
    fn configured_codex_title_matches_the_actual_terminal_title_without_duplicate_fields() {
        let mut window = window();
        let mut metadata = metadata();
        for (title, status) in [
            ("codex | /tasks/diet | Check ChatGPT link access", ""),
            (
                "codex \u{280b} /tasks/diet | Check ChatGPT link access",
                "\u{280b} ",
            ),
            (
                "codex \u{2834} /tasks/diet | Check ChatGPT link access",
                "\u{2834} ",
            ),
            (
                "[ ! ] Action Required | codex | /tasks/diet | Check ChatGPT link access",
                "[ ! ] Action Required ",
            ),
            (
                "[ . ] Action Required | codex | /tasks/diet | Check ChatGPT link access",
                "[ . ] Action Required ",
            ),
            ("Check ChatGPT link access | diet", ""),
            ("\u{280b} Check ChatGPT link access | diet", "\u{280b} "),
            (
                "[ ! ] Action Required | Check ChatGPT link access | diet",
                "[ ! ] Action Required ",
            ),
        ] {
            metadata.pane.title = title.into();
            metadata.apply(&mut window);
            assert_eq!(
                window.title,
                format!(
                    "tmux: diet - codex: {status}/tasks/diet - Check ChatGPT link access - Terminal"
                )
            );
            assert_eq!(window.tmux_pane.as_ref().unwrap().title, title);
            assert_eq!(window.title.matches("tmux: diet").count(), 1);
            assert_eq!(window.title.matches("/tasks/diet").count(), 1);
            assert_eq!(window.active_process.as_deref(), Some("codex"));
            assert_eq!(
                crate::search::window_requires_attention(&window),
                title.contains("Action Required")
            );
        }

        metadata.pane.title = "codex \u{280b} /tasks/diet | Check ChatGPT link access".into();
        metadata.pane.process_name = "curl".into();
        metadata.chain.insert(
            0,
            ProcessChainEntry {
                pid: 302,
                name: "curl".into(),
                exe_path: Some("/usr/bin/curl".into()),
            },
        );
        metadata.apply(&mut window);
        assert_eq!(
            window.title,
            "tmux: diet - codex: \u{280b} /tasks/diet - Check ChatGPT link access - Terminal"
        );
        assert_eq!(window.active_process.as_deref(), Some("curl"));
    }

    #[test]
    fn configured_codex_spinner_changes_keep_search_and_order_stable() {
        let mut window = window();
        let mut metadata = metadata();
        metadata.pane.title = "codex \u{280b} /tasks/diet | Check ChatGPT link access".into();
        metadata.apply(&mut window);
        let previous = window.clone();
        metadata.pane.title = "codex \u{2834} /tasks/diet | Check ChatGPT link access".into();
        metadata.apply(&mut window);
        assert_ne!(window.title, previous.title);
        assert!(crate::search::window_search_metadata_equal(
            &previous, &window
        ));
        assert_eq!(
            crate::search::window_sort_title_key(&window),
            crate::search::window_sort_title_key(&previous)
        );
        let document = crate::search::window_search_document(&window);
        for text in ["diet", "Check ChatGPT link access"] {
            let query = fuzzy_rank::fields::fuzzy::MetadataQuery::new(text).unwrap();
            assert!(
                query
                    .search_rank_prepared(document.candidate(0.0))
                    .is_some()
            );
        }
    }

    #[test]
    fn reused_window_owner_does_not_receive_stale_pane_metadata() {
        let mut window = window();
        window.pid = Some(999);
        let original = window.clone();
        metadata().apply(&mut window);
        assert_eq!(window, original);
    }

    #[test]
    fn monitor_resolves_a_tmux_client_in_its_foreground_shells_group() {
        use crate::windows::process::{ProcessStat, parse_proc_stat};
        let stat = |line: &str| parse_proc_stat(line).unwrap();
        let mut window = window();
        window.process_chain.push(ProcessChainEntry {
            pid: 90,
            name: "fish".into(),
            exe_path: None,
        });
        let target = target_for_window(&window).unwrap();
        let mut stats = HashMap::from([
            (90, Some(stat("90 (fish) S 100 90 90 123 90"))),
            (101, Some(stat("101 (tmux: client) S 90 90 90 123 90"))),
        ]);
        assert_eq!(client_for_target(&target, &mut stats), Some(101));

        let client = stats[&101].clone().unwrap();
        for changed in [
            ProcessStat {
                process_group: 101,
                ..client.clone()
            },
            ProcessStat {
                tty: 321,
                ..client.clone()
            },
            ProcessStat {
                ppid: 1,
                ..client.clone()
            },
            ProcessStat {
                name: "tmux: server".into(),
                ..client.clone()
            },
        ] {
            stats.insert(101, Some(changed));
            assert_eq!(client_for_target(&target, &mut stats), None);
        }
    }

    #[test]
    fn monitoring_keeps_the_outer_shell_across_pane_overlays_and_temporary_failure() {
        let mut window = window();
        window.process_chain.push(ProcessChainEntry {
            pid: 90,
            name: "fish".into(),
            exe_path: Some("/usr/bin/fish".into()),
        });
        let mut monitor = TmuxMonitor::new(egui::Context::default(), "breeze-dark".into());
        monitor.sync_windows(std::slice::from_ref(&window));
        assert_eq!(monitor.targets[0].root_pid, 90);
        metadata().apply(&mut window);
        monitor.sync_windows(std::slice::from_ref(&window));
        assert_eq!(monitor.targets[0].root_pid, 90);
        window.tmux_pane = None;
        window.process_chain.clear();
        monitor.sync_windows(std::slice::from_ref(&window));
        assert_eq!(monitor.targets[0].root_pid, 90);
        monitor.sync_windows(&[]);
        assert!(monitor.targets.is_empty());
        assert!(monitor.take_latest().unwrap().is_empty());
    }

    #[test]
    #[ignore = "read-only live monitor; requires APPLICATIONLAUNCHER_TEST_TMUX_TERMINAL_PIDS"]
    fn live_window_monitor_resolves_real_terminal_owners_and_panes() {
        let pids: HashSet<i32> = std::env::var("APPLICATIONLAUNCHER_TEST_TMUX_TERMINAL_PIDS")
            .expect("provide exact existing terminal owner PIDs")
            .split(',')
            .map(|pid| pid.parse().unwrap())
            .collect();
        let tracked = applicationlauncher::tracker::TrackerClient::connect()
            .unwrap()
            .windows()
            .unwrap();
        let (children, names, parents) = crate::windows::get_process_tree();
        let records = applicationlauncher::terminal_dbus::fetch_terminal_dbus_records().unwrap();
        let mut icons = HashMap::new();
        let windows: Vec<_> = tracked
            .into_iter()
            .filter(|window| pids.contains(&window.pid))
            .map(|window| {
                // During replacement the metadata cache can still contain a
                // second viewer with this caption but not the new owner.
                let stale: Vec<_> = records
                    .iter()
                    .filter(|record| record.terminal_pid != window.pid as u32)
                    .cloned()
                    .collect();
                crate::windows::build_window_info(
                    window.id,
                    window.title,
                    window.class,
                    Some(window.desktop_file_name),
                    Some(window.pid),
                    None,
                    Some(window.minimized),
                    "breeze-dark",
                    &mut icons,
                    &children,
                    &names,
                    &parents,
                    &stale,
                )
                .unwrap()
            })
            .collect();
        assert_eq!(windows.len(), pids.len());
        let ctx = egui::Context::default();
        for window in &windows {
            assert!(window.tmux_pane.is_none());
            let mut lookup = crate::windows::WindowProcessTreeLookup::start(
                window.clone(),
                ctx.clone(),
                egui::ViewportId::ROOT,
            );
            let deadline = Instant::now() + Duration::from_secs(3);
            while lookup.result.is_none() {
                assert!(Instant::now() < deadline, "Show Info capture timed out");
                std::thread::sleep(Duration::from_millis(20));
                lookup.poll();
            }
            let mut resolved = window.clone();
            lookup.apply_captured_pane(&mut resolved);
            let pane = resolved
                .tmux_pane
                .as_ref()
                .expect("Show Info lost the pane");
            assert!(
                lookup.matches(&crate::windows::WindowProcessTreeTarget::for_window(
                    &resolved
                ))
            );
            let snapshot = lookup.result.as_ref().unwrap();
            for pid in [
                pane.client_pid,
                pane.session.server_pid,
                pane.pane_pid,
                pane.process_pid,
            ] {
                assert!(snapshot.nodes.iter().any(|node| node.identity.pid == pid));
            }
        }
        let mut monitor = TmuxMonitor::new(ctx, "breeze-dark".into());
        monitor.sync_windows(&windows);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(latest) = monitor.take_latest()
                && latest.len() == windows.len()
            {
                for mut window in windows {
                    let original_pid = window.pid;
                    let metadata = &latest[&window.id];
                    metadata.apply(&mut window);
                    assert_eq!(window.pid, original_pid);
                    assert_eq!(window.process_chain[0].pid, metadata.pane.process_pid);
                    assert_eq!(window.cwd_path.as_ref(), Some(&metadata.pane.cwd));
                    assert_eq!(
                        client_for_target(
                            &target_for_window(&window).unwrap(),
                            &mut HashMap::new()
                        ),
                        Some(metadata.pane.client_pid)
                    );
                    assert!(!window.title.contains("tmux new-session"));
                    applicationlauncher::diagnostic_log!(
                        "window_owner={:?} client={} session={} raw_title={:?} title={}",
                        window.pid,
                        metadata.pane.client_pid,
                        metadata.pane.session.session_name,
                        window.raw_title,
                        window.title
                    );
                }
                break;
            }
            assert!(
                Instant::now() < deadline,
                "live window monitor failed to resolve all exact owners"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
