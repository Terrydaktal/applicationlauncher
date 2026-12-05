use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::models::WindowInfo;
use crate::search::{window_grouping_key, window_search_metadata_equal};

const SETTLE_TIME: Duration = Duration::from_millis(150);
const MAX_WAIT: Duration = Duration::from_millis(500);

struct PendingRow {
    last: WindowInfo,
    ready_at: Instant,
    limit: Instant,
}

#[derive(Default)]
pub(super) struct WindowListAdmissions {
    initialized: bool,
    known: HashSet<String>,
    pending: HashMap<String, PendingRow>,
}

impl WindowListAdmissions {
    // Keep the live list available for enrichment and window actions while new
    // rows wait for their first stable ranking. The initial snapshot is already a batch.
    pub(super) fn observe(&mut self, windows: &[WindowInfo], now: Instant) {
        let live: HashSet<_> = windows.iter().map(|window| window.id.as_str()).collect();
        self.known.retain(|id| live.contains(id.as_str()));
        self.pending.retain(|id, _| live.contains(id.as_str()));

        for window in windows {
            if let Some(row) = self.pending.get_mut(&window.id) {
                if ordering_metadata_changed(&row.last, window) {
                    row.last.clone_from(window);
                    row.ready_at = (now + SETTLE_TIME).min(row.limit);
                }
            } else if !self.known.contains(&window.id) {
                self.known.insert(window.id.clone());
                if self.initialized && window.raw_title != crate::LAUNCHER_WINDOW_TITLE {
                    self.pending.insert(
                        window.id.clone(),
                        PendingRow {
                            last: window.clone(),
                            ready_at: now + SETTLE_TIME,
                            limit: now + MAX_WAIT,
                        },
                    );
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

    pub(super) fn admit_ready(&mut self, now: Instant) -> bool {
        let previous_count = self.pending.len();
        self.pending.retain(|_, row| row.ready_at > now);
        self.pending.len() != previous_count
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.pending.values().map(|row| row.ready_at).min()
    }
}

fn ordering_metadata_changed(old: &WindowInfo, new: &WindowInfo) -> bool {
    old.activation_sequence != new.activation_sequence
        || old.last_activated_at_ms != new.last_activated_at_ms
        || old.tmux_pane.is_some() != new.tmux_pane.is_some()
        || window_grouping_key(old) != window_grouping_key(new)
        || !window_search_metadata_equal(old, new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::helpers::DefaultWindowsCache;
    use crate::search::{ranked_window_matches, search_queries, window_search_document};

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
    fn new_window_enters_grouped_and_search_results_only_in_its_settled_position() {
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

        let activated = added + Duration::from_millis(70);
        windows[2] = window("new", "project gamma", "editor-b", Some(300));
        admission.observe(&windows, activated);
        assert!(!admission.admit_ready(added + SETTLE_TIME));
        assert_eq!(admission.next_deadline(), Some(activated + SETTLE_TIME));
        assert!(admission.admit_ready(activated + SETTLE_TIME));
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
    fn pending_window_that_closes_never_enters_the_list() {
        let now = Instant::now();
        let mut admission = WindowListAdmissions::default();
        admission.observe(&[], now);
        let windows = [window("temporary", "Loading", "editor", None)];
        admission.observe(&windows, now);
        assert_eq!(admission.count(1), 0);
        admission.observe(&[], now + Duration::from_millis(60));
        assert!(!admission.admit_ready(now + MAX_WAIT));
        assert!(admission.next_deadline().is_none());
    }

    #[test]
    fn unrelated_frames_do_not_extend_settling_and_churning_metadata_has_a_limit() {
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
        windows[0].geometry = Some((50, 100, 400, 300));
        windows[0].title = "codex \u{2819} project".into();
        admission.observe(&windows, now + Duration::from_millis(100));
        assert_eq!(admission.next_deadline(), Some(now + SETTLE_TIME));

        for step in 1..=5 {
            windows[0].title = format!("project {step}");
            let observed = now + Duration::from_millis(step * 90);
            admission.observe(&windows, observed);
            assert!(!admission.admit_ready(observed));
        }
        assert!(admission.admit_ready(now + MAX_WAIT));
        assert!(admission.includes("new"));
        windows[0].title = "another title".into();
        admission.observe(&windows, now + MAX_WAIT + SETTLE_TIME);
        assert!(admission.includes("new"));
        assert!(admission.next_deadline().is_none());
    }
}
