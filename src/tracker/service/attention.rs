use super::*;

impl Runtime {
    pub(super) fn process_attention(&self) {
        let targets = {
            let mut state = self.0.state.lock().unwrap();
            if !state.auto_enter_enabled {
                return;
            }
            let now = Instant::now();
            let State {
                windows,
                attention,
                terminal_upgrade_windows,
                ..
            } = &mut *state;
            reconcile_attention_states(windows, attention, now);
            applicationlauncher::observe! { crate::observability::set_gauge(
                crate::observability::Gauge::AttentionPending,
                attention.len(),
            ); }
            attention
                .iter()
                .filter_map(|(id, attention)| {
                    let window = windows.get(id)?;
                    (attention.due <= now && !terminal_upgrade_windows.contains(id))
                        .then_some(window.clone())
                })
                .collect::<Vec<_>>()
        };
        for window in targets {
            applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::AttentionAttempts); }
            let result = send_enter_to_terminal(&window);
            applicationlauncher::observe! { crate::observability::record_boundary(
                crate::replay::BoundaryKind::Attention,
                "send-enter",
                &serde_json::json!({
                    "window_id": window.id,
                    "succeeded": result.is_ok(),
                    "error": result.as_ref().err().map(ToString::to_string),
                })
                .to_string(),
            ); }
            if result.is_err() {
                applicationlauncher::observe! { crate::observability::increment(crate::observability::Counter::AttentionFailures); }
            }
            let mut state = self.0.state.lock().unwrap();
            if !state
                .windows
                .get(&window.id)
                .is_some_and(is_attention_terminal)
            {
                state.attention.remove(&window.id);
                continue;
            }
            if let Some(attention) = state.attention.get_mut(&window.id) {
                let signature = attention_signature(&window);
                if attention.signature == signature {
                    record_attention_attempt(attention, Instant::now(), result.is_ok());
                }
            }
            if let Err(err) = result {
                applicationlauncher::diagnostic_log!(
                    "Automatic terminal Enter failed for {}: {err}",
                    window.title
                );
            }
        }
    }
}

pub(super) fn is_attention_terminal(window: &TrackedWindow) -> bool {
    window
        .class
        .to_lowercase()
        .replace(['-', '_'], "")
        .contains("xfce4terminal")
        && window.title.to_lowercase().contains("action required")
}

pub(super) fn attention_signature(window: &TrackedWindow) -> String {
    let title = window.title.to_lowercase();
    let Some(action_start) = title.find("action required") else {
        return String::new();
    };

    title[action_start..]
        .chars()
        .filter(|character| !('\u{2800}'..='\u{28ff}').contains(character))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn normalized_terminal_title(title: &str) -> String {
    title
        .chars()
        .filter(|character| !matches!(*character as u32, 0x2800..=0x28ff))
        .collect::<String>()
        .replace("[ ! ]", "")
        .replace("[ . ]", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
pub(super) use crate::terminal_dbus::terminal_dbus_service_names;

pub(super) fn send_enter_to_terminal(window: &TrackedWindow) -> Result<(), String> {
    #[cfg(feature = "diagnostic-build")]
    let operation_id = crate::observability::next_operation_id();
    #[cfg(feature = "diagnostic-build")]
    if crate::replay::environment_should_inject(
        crate::replay::FaultPoint::TerminalSendFailure,
        operation_id,
    ) {
        let error = "fault injection: terminal SendEnter failure".to_string();
        applicationlauncher::observe! { crate::observability::record_boundary(
            crate::replay::BoundaryKind::FaultInjection,
            "terminal-send-failure",
            &serde_json::json!({ "operation_id": operation_id }).to_string(),
        ); }
        return Err(error);
    }
    let result =
        crate::terminal_dbus::send_enter(window.pid, &window.title, normalized_terminal_title);
    applicationlauncher::observe! { crate::observability::record_boundary(
        crate::replay::BoundaryKind::TerminalAction,
        "send-enter-dbus",
        &serde_json::json!({
            "window_id": window.id,
            "succeeded": result.is_ok(),
            "error": result.as_ref().err(),
        })
        .to_string(),
    ); }
    result
}
