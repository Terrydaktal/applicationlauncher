use super::*;

pub(super) fn terminal_update_window(
    window: &WindowInfo,
    node: &ProcessInfoNode,
    binary_is_current: Option<bool>,
) -> Option<String> {
    (binary_is_current == Some(false)
        && window.pid == Some(node.identity.pid)
        && window.class.to_ascii_lowercase().contains("xfce4-terminal")
        && node.executable.as_ref().is_some_and(|path| {
            path.file_name()
                .is_some_and(|name| name == "xfce4-terminal" || name == "xfce4-terminal (deleted)")
        }))
    .then(|| window.id.clone())
}

pub(super) fn process_version_update_target(
    window: &WindowInfo,
    node: &ProcessInfoNode,
    version: Option<&crate::windows::versions::ProcessVersion>,
) -> Option<InfoUpdateTarget> {
    if is_pi_update_process(node)
        && terminal_program_update_eligible(window, node)
        && version
            .and_then(|version| version.application_build.as_ref())
            .is_some_and(|build| {
                build.status == crate::windows::versions::PiBuildStatus::RestartRequired
            })
    {
        return Some(InfoUpdateTarget::Program {
            window: window.id.clone(),
            process: node.identity,
            application: InfoProgram::Pi,
        });
    }
    process_update_target(
        window,
        node,
        // Displaying the interpreter's status must not grant a script the
        // existing interactive-shell restart action.
        version.and_then(|version| version.process_build_is_current()),
    )
}

pub(super) fn is_pi_update_process(node: &ProcessInfoNode) -> bool {
    node.raw_argv0.as_deref() == Some(Path::new("pi"))
        && node.command_line.as_deref() == Some("pi")
        && node.executable.as_ref().is_some_and(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    matches!(name.trim_end_matches(" (deleted)"), "node" | "nodejs")
                })
        })
}

pub(super) fn is_agy_image_name(name: &str) -> bool {
    name == "agy"
        || name
            .strip_prefix("agy.")
            .and_then(|name| name.strip_suffix(".old"))
            .is_some_and(|stamp| {
                !stamp.is_empty() && stamp.bytes().all(|byte| byte.is_ascii_digit())
            })
}

pub(super) fn terminal_program_update_eligible(
    window: &WindowInfo,
    node: &ProcessInfoNode,
) -> bool {
    !window.id.is_empty()
        && window.pid.is_some_and(|pid| pid > 1)
        && matches!(
            window.class.to_ascii_lowercase().as_str(),
            "xfce4-terminal" | "org.xfce.terminal"
        )
        && node.identity.pid > 1
        && node.identity.start_ticks > 0
}

pub(super) fn captured_script_filename(
    version: &crate::windows::versions::ProcessVersion,
) -> Option<&str> {
    let application = version.script_application.as_ref()?;
    if application.descriptor.is_some() {
        let details = version.script_details.as_ref()?;
        let target = details.storage_target.to_str()?;
        target
            .strip_prefix("/memfd:")
            .or_else(|| target.strip_prefix("memfd:"))
            .map(|name| name.trim_end_matches(" (deleted)"))
            .or_else(|| {
                details
                    .storage_target
                    .file_name()
                    .and_then(|name| name.to_str())
            })
    } else {
        Path::new(&application.target).file_name()?.to_str()
    }
}

pub(super) fn process_script_header(
    node: &ProcessInfoNode,
    version: Option<&crate::windows::versions::ProcessVersion>,
) -> Option<InfoScriptHeader> {
    let runtime = version
        .and_then(|version| version.runtime_name)
        .or_else(|| {
            node.executable.as_ref().and_then(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| {
                        program_metadata::interpreted::script::runtime_name(
                            name.trim_end_matches(" (deleted)"),
                        )
                    })
            })
        });
    if !matches!(runtime, Some("Shell" | "Python"))
        || version
            .and_then(|version| version.script_application.as_ref())
            .is_some_and(|application| application.kind == "Python module")
    {
        return None;
    }
    let script = node.script_name.as_deref()?;
    let prefix = format!("{}: ", node.name);
    let suffix = node.header.strip_prefix(&prefix)?.strip_prefix(script)?;
    if !suffix.starts_with(" (pid ") {
        return None;
    }
    let compared_version = version.filter(|version| {
        // A refreshed script receipt can outlive the tree snapshot naming it.
        // Match the full captured basename (not a lossy application file stem)
        // before colouring that name from the receipt's content comparison.
        captured_script_filename(version) == Some(script)
    });
    Some(InfoScriptHeader {
        name_range: prefix.len()..prefix.len() + script.len(),
        is_current: retained_script_content_is_current(compared_version),
    })
}

pub(super) fn process_update_target(
    window: &WindowInfo,
    node: &ProcessInfoNode,
    binary_is_current: Option<bool>,
) -> Option<InfoUpdateTarget> {
    if let Some(window) = terminal_update_window(window, node, binary_is_current) {
        return Some(InfoUpdateTarget::TerminalWindow(window));
    }
    if window.pid == Some(node.identity.pid)
        && node.identity.pid > 1
        && node.identity.start_ticks > 0
        && node.executable.as_ref().is_some_and(|path| {
            path.file_name()
                .is_some_and(|name| name == "copyq" || name == "copyq (deleted)")
        })
    {
        return Some(InfoUpdateTarget::CopyQ(node.identity));
    }
    if binary_is_current == Some(false) && terminal_program_update_eligible(window, node) {
        let application = node.executable.as_ref().and_then(|path| {
            match path.file_name()?.to_str()?.trim_end_matches(" (deleted)") {
                "fish" => Some(InfoProgram::Fish),
                "codex" | "codex-code-mode" => Some(InfoProgram::Codex),
                name if is_agy_image_name(name) => Some(InfoProgram::Agy),
                "tmux"
                    if window.tmux_pane.as_ref().is_some_and(|pane| {
                        pane.client_pid == node.identity.pid
                            && pane.session.server_pid > 1
                            && pane.session.server_pid != node.identity.pid
                            && Path::new(&pane.session.socket_path).is_absolute()
                    }) =>
                {
                    Some(InfoProgram::TmuxClient)
                }
                _ => None,
            }
        });
        if let Some(application) = application {
            return Some(InfoUpdateTarget::Program {
                window: window.id.clone(),
                process: node.identity,
                application,
            });
        }
    }
    let pane = window.tmux_pane.as_ref()?;
    (binary_is_current == Some(false)
        && window.class.to_ascii_lowercase().contains("xfce4-terminal")
        && node.identity.pid == pane.session.server_pid
        && node.identity.pid != pane.client_pid
        && node.identity.start_ticks > 0
        && Path::new(&pane.session.socket_path).is_absolute()
        && node.executable.as_ref().is_some_and(|path| {
            path.file_name()
                .is_some_and(|name| name == "tmux" || name == "tmux (deleted)")
        }))
    .then(|| InfoUpdateTarget::TmuxServer {
        window: window.id.clone(),
        server: applicationlauncher::tracker::TmuxServerIdentity {
            pid: node.identity.pid,
            start_ticks: node.identity.start_ticks,
            socket_path: pane.session.socket_path.clone(),
        },
    })
}
