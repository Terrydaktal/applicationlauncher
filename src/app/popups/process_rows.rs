use super::*;

pub(in crate::app) fn window_info_rows(
    window: &WindowInfo,
    window_version_rows: Vec<InfoPopupRow>,
) -> Vec<InfoPopupRow> {
    let app_key = window_application_key(window);
    let row = |label: &str, value: String| InfoPopupRow {
        label: label.to_string(),
        scope: InfoFieldScope::Window,
        value,
        separator_before: false,
        binary_is_current: None,
    };

    let mut rows = vec![
        row("Applicationlauncher title", window.title.clone()),
        row("Raw window title", window.raw_title.clone()),
        row("Application key", app_key),
        row("Class", window.class.clone()),
        row("Window ID", window.id.clone()),
        row(
            "Geometry",
            window
                .geometry
                .map(|(x, y, width, height)| {
                    format!("x={x}, y={y}, width={width}, height={height}")
                })
                .unwrap_or_else(|| "Unavailable".to_string()),
        ),
        row(
            "Minimized",
            window
                .minimized
                .map(|value| value.to_string())
                .unwrap_or_else(|| "Unavailable".to_string()),
        ),
        row(
            "Last activated",
            format_activation_time(window.last_activated_at_ms),
        ),
        row(
            "Activation sequence",
            window.activation_sequence.to_string(),
        ),
    ];
    rows.extend(window_version_rows);
    rows
}

pub(in crate::app) fn process_info_rows(
    window: &WindowInfo,
    node: &ProcessInfoNode,
    version_rows: Vec<InfoPopupRow>,
) -> Vec<InfoPopupRow> {
    let row = |label: &str, value: String| InfoPopupRow {
        label: label.to_string(),
        scope: InfoFieldScope::RunningInstance,
        value,
        separator_before: false,
        binary_is_current: None,
    };
    let mut rows = vec![
        row("Process name", node.name.clone()),
        row("PID", node.identity.pid.to_string()),
        row(
            "Running executable image original path",
            node.executable
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| {
                    node.executable_error
                        .map(metadata_issue_value)
                        .unwrap_or_else(|| "Unavailable".into())
                }),
        ),
        row(
            "Command line",
            node.command_line
                .clone()
                .unwrap_or_else(|| "Unavailable".into()),
        ),
        row(
            "Working directory",
            node.cwd.as_deref().map(display_path).unwrap_or_else(|| {
                node.cwd_error
                    .map(metadata_issue_value)
                    .unwrap_or_else(|| "Unavailable".into())
            }),
        ),
        row("Parent PID", node.parent_pid.to_string()),
        row(
            "Process start (ticks since boot)",
            node.identity.start_ticks.to_string(),
        ),
    ];
    rows.extend(tmux::process_rows(window, node));
    append_process_version_rows(&mut rows, version_rows);
    rows
}

pub(super) fn append_process_version_rows(
    rows: &mut Vec<InfoPopupRow>,
    mut versions: Vec<InfoPopupRow>,
) {
    if let Some(index) = versions.iter().position(|row| {
        row.scope == InfoFieldScope::RunningInstance && row.label == VERSION_FIELD_LABEL
    }) && let Some(path_index) = rows
        .iter()
        .position(|row| row.label == "Running executable image original path")
    {
        rows.insert(path_index + 1, versions.remove(index));
    }
    rows.extend(versions);
}
