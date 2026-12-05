use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::models::WindowInfo;
use crate::windows::is_terminal_class;

const METADATA_TIMEOUT: Duration = Duration::from_millis(120);

#[derive(Default)]
pub(super) struct WindowListAdmissions {
    initialized: bool,
    known: HashSet<String>,
    pending: HashMap<String, Instant>,
}

impl WindowListAdmissions {
    // Keep the live list available for enrichment and window actions while new
    // rows wait for ordering evidence. The initial snapshot is already a batch.
    pub(super) fn observe(&mut self, windows: &[WindowInfo], now: Instant) {
        let live: HashSet<_> = windows.iter().map(|window| window.id.as_str()).collect();
        self.known.retain(|id| live.contains(id.as_str()));
        self.pending.retain(|id, _| live.contains(id.as_str()));

        for window in windows {
            if !self.known.contains(&window.id) {
                self.known.insert(window.id.clone());
                if self.initialized && window.raw_title != crate::LAUNCHER_WINDOW_TITLE {
                    self.pending
                        .insert(window.id.clone(), now + METADATA_TIMEOUT);
                }
            }
        }
        self.initialized = true;
    }

    pub(super) fn includes(&self, id: &str) -> bool {
        !self.pending.contains_key(id)
    }

    pub(super) fn count(&self, total: usize) -> usize {
        total - self.pending.len()
    }

    pub(super) fn admit_ready(
        &mut self,
        windows: &[WindowInfo],
        ordering: OrderingEvidence,
        now: Instant,
    ) -> bool {
        let previous_count = self.pending.len();
        if previous_count == 0 {
            return false;
        }
        self.pending.retain(|_, deadline| *deadline > now);
        if !self.pending.is_empty() {
            for window in windows {
                if self.pending.contains_key(&window.id) && ordering.is_ready(window) {
                    self.pending.remove(&window.id);
                }
            }
        }
        self.pending.len() != previous_count
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.pending.values().copied().min()
    }
}

#[derive(Clone, Copy)]
pub(super) struct OrderingEvidence {
    pub(super) recent_first: bool,
    pub(super) activation_feed: bool,
    pub(super) searching: bool,
}

impl OrderingEvidence {
    fn is_ready(self, window: &WindowInfo) -> bool {
        if self.recent_first && self.activation_feed && window.last_activated_at_ms.is_none() {
            return false;
        }
        // Grouping and search can use the foreground pane's title and process.
        // Recent-first without a query does not need to wait for that context.
        if (self.recent_first && !self.searching)
            || !is_terminal_class(&window.class.trim().to_lowercase())
            || window.tmux_pane.is_some()
        {
            return true;
        }
        let is_tmux_client = |name: &str| name.starts_with("tmux") && !name.contains("server");
        window.active_process.as_deref().is_some_and(|name| {
            !name.trim().is_empty()
                && !is_tmux_client(name)
                && !window.raw_title.trim_start().starts_with("tmux:")
                && !window
                    .process_chain
                    .iter()
                    .any(|entry| is_tmux_client(&entry.name))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::helpers::DefaultWindowsCache;
    use crate::search::{ranked_window_matches, search_queries, window_search_document};

    const GROUPED: OrderingEvidence = OrderingEvidence {
        recent_first: false,
        activation_feed: true,
        searching: false,
    };
    const RECENT: OrderingEvidence = OrderingEvidence {
        recent_first: true,
        ..GROUPED
    };

    fn window(id: &str, title: &str, class: &str, activation: Option<i64>) -> WindowInfo {
        WindowInfo {
            id: id.into(),
            title: title.into(),
            raw_title: title.into(),
            class: class.into(),
            desktop_file_name: None,
            minimized: Some(false),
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
            last_activated_at_ms: activation,
            activation_sequence: activation.unwrap_or_default(),
        }
    }

    #[test]
    fn activation_releases_a_pending_window_directly_into_its_ranked_position() {
        let now = Instant::now();
        let mut admission = WindowListAdmissions::default();
        let mut windows = vec![
            window("old-a", "project alpha", "editor-a", Some(100)),
            window("old-b", "project beta", "editor-b", Some(200)),
        ];
        admission.observe(&windows, now);
        assert_eq!(admission.count(windows.len()), 2);
        assert!(admission.next_deadline().is_none());

        let added = now + Duration::from_millis(10);
        windows.push(window("new", "project", "editor-a", None));
        admission.observe(&windows, added);
        assert!(!admission.admit_ready(&windows, RECENT, added));

        let (base, typo) = search_queries("project").unwrap();
        let grouped = |admission: &WindowListAdmissions, windows: &[WindowInfo]| {
            DefaultWindowsCache::default()
                .get(
                    windows
                        .iter()
                        .filter(|window| admission.includes(&window.id)),
                    false,
                )
                .iter()
                .map(|window| window.id.clone())
                .collect::<Vec<_>>()
        };
        let searched = |admission: &WindowListAdmissions, windows: &[WindowInfo], recent| {
            let documents = windows
                .iter()
                .map(window_search_document)
                .collect::<Vec<_>>();
            ranked_window_matches(windows, &documents, &base, &typo, None, recent, |window| {
                admission.includes(&window.id)
            })
            .into_iter()
            .map(|result| result.window.id)
            .collect::<Vec<_>>()
        };
        assert_eq!(admission.count(windows.len()), 2);
        assert_eq!(grouped(&admission, &windows), ["old-a", "old-b"]);
        assert_eq!(searched(&admission, &windows, true), ["old-b", "old-a"]);
        assert!(
            !searched(&admission, &windows, false)
                .iter()
                .any(|id| id == "new")
        );

        let activated = added + Duration::from_millis(25);
        windows[2] = window("new", "project gamma", "editor-b", Some(300));
        admission.observe(&windows, activated);
        assert!(admission.admit_ready(&windows, RECENT, activated));
        assert!(admission.next_deadline().is_none());
        assert_eq!(admission.count(windows.len()), 3);
        assert_eq!(grouped(&admission, &windows), ["old-a", "old-b", "new"]);
        assert_eq!(
            searched(&admission, &windows, true),
            ["new", "old-b", "old-a"]
        );
        assert!(
            searched(&admission, &windows, false)
                .iter()
                .any(|id| id == "new")
        );
    }

    #[test]
    fn ordinary_windows_with_enough_information_are_admitted_on_the_first_frame() {
        let now = Instant::now();
        for order in [
            GROUPED,
            OrderingEvidence {
                activation_feed: false,
                ..RECENT
            },
        ] {
            let mut admission = WindowListAdmissions::default();
            admission.observe(&[], now);
            let windows = [window("editor", "Document", "editor", None)];
            admission.observe(&windows, now);
            assert!(admission.admit_ready(&windows, order, now));
            assert!(admission.includes("editor"));
            assert!(admission.next_deadline().is_none());
        }
    }

    #[test]
    fn terminal_grouping_and_search_wait_for_foreground_or_tmux_pane_metadata() {
        let now = Instant::now();
        let mut admission = WindowListAdmissions::default();
        admission.observe(&[], now);
        let mut windows = [
            window("shell", "Terminal", "xfce4-terminal", Some(100)),
            window("tmux", "tmux: work - Terminal", "xfce4-terminal", Some(200)),
        ];
        windows[1].active_process = Some("fish".into());
        admission.observe(&windows, now);
        assert!(!admission.admit_ready(&windows, GROUPED, now));
        assert!(RECENT.is_ready(&windows[1]));
        assert!(
            !OrderingEvidence {
                searching: true,
                ..RECENT
            }
            .is_ready(&windows[1])
        );

        windows[0].active_process = Some("fish".into());
        let shell_ready = now + Duration::from_millis(20);
        admission.observe(&windows, shell_ready);
        assert!(admission.admit_ready(&windows, GROUPED, shell_ready));
        assert!(admission.includes("shell"));
        assert!(!admission.includes("tmux"));

        windows[1].tmux_pane = Some(applicationlauncher::tracker::LiveTmuxPane {
            client_pid: 101,
            session: Default::default(),
            pane_id: "%1".into(),
            pane_pid: 102,
            process_pid: 102,
            process_name: "codex".into(),
            cwd: "/work".into(),
            title: "work".into(),
        });
        let pane_ready = now + Duration::from_millis(40);
        admission.observe(&windows, pane_ready);
        assert!(admission.admit_ready(&windows, GROUPED, pane_ready));
        assert!(admission.includes("tmux"));
    }

    #[test]
    fn pending_window_that_closes_never_enters_the_list() {
        let now = Instant::now();
        let mut admission = WindowListAdmissions::default();
        admission.observe(&[], now);
        let windows = [window("temporary", "Loading", "editor", None)];
        admission.observe(&windows, now);
        assert!(!admission.admit_ready(&windows, RECENT, now));
        assert_eq!(admission.count(1), 0);
        admission.observe(&[], now + Duration::from_millis(60));
        assert!(!admission.admit_ready(&[], RECENT, now + METADATA_TIMEOUT));
        assert!(admission.next_deadline().is_none());
    }

    #[test]
    fn missing_activation_falls_back_once_without_extending_the_deadline() {
        let now = Instant::now();
        let mut admission = WindowListAdmissions::default();
        admission.observe(&[], now);
        let mut windows = [window(
            "new",
            "codex \u{280b} project",
            "xfce4-terminal",
            None,
        )];
        admission.observe(&windows, now);
        for step in 1..=3 {
            windows[0].title = format!("project {step}");
            let observed = now + Duration::from_millis(step * 30);
            admission.observe(&windows, observed);
            assert_eq!(admission.next_deadline(), Some(now + METADATA_TIMEOUT));
            assert!(!admission.admit_ready(&windows, RECENT, observed));
        }
        assert!(admission.admit_ready(&windows, RECENT, now + METADATA_TIMEOUT));
        assert!(admission.includes("new"));
        windows[0].last_activated_at_ms = Some(100);
        admission.observe(&windows, now + METADATA_TIMEOUT + Duration::from_millis(10));
        assert!(admission.includes("new"));
        assert!(admission.next_deadline().is_none());
    }
}
