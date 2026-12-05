pub(crate) use crate::lifecycle::application_update;
mod client;
mod database;
mod install;
mod jobs;
mod model;
mod restore;
mod restore_capture;
mod service;
mod terminal_upgrade;
mod tmux;
mod workspace_tmux;

pub use application_update::{
    ApplicationRestoration, ApplicationRestorePane, ApplicationRestoreStatus,
    ApplicationUpdateAction, ApplicationUpdateReport, ProgramRestartScope, ProgramUpdateIdentity,
    TmuxClientRestartScope, TmuxRestartPane, TmuxRestartRemoteClient, TmuxServerIdentity,
    TmuxServerRestartScope,
};
pub use client::TrackerClient;
pub use install::{ensure_tracker_installed, restart_tracker_service, tracker_binary_path};
pub use model::*;
pub use restore::{restore_entries, restore_snapshot};
pub use service::run_tracker_daemon;
pub use terminal_upgrade::{TerminalUpgradePhase, TerminalUpgradeReport, TerminalUpgradeWindow};
pub use tmux::{LiveTmuxPane, LiveTmuxReader, capture_live_client_panes};

pub const SERVICE_NAME: &str = "com.terrydaktal.ApplicationLauncher";
pub const FEED_PATH: &str = "/WindowFeed";
pub const TRACKER_PATH: &str = "/Tracker";
pub const TRACKER_INTERFACE: &str = "com.terrydaktal.ApplicationLauncher.Tracker1";
pub const LAUNCHER_WINDOW_TITLE: &str = "Applicationlauncher";
pub const BORDER_OVERLAY_APP_ID: &str = "applicationlauncher-border-overlay";
pub const BORDER_OVERLAY_TITLE: &str = "Border Overlay";

pub fn is_border_overlay_window(class: &str, desktop_file: Option<&str>, title: &str) -> bool {
    let desktop_file = desktop_file
        .unwrap_or_default()
        .trim_end_matches(".desktop");
    class.eq_ignore_ascii_case(BORDER_OVERLAY_APP_ID)
        || desktop_file.eq_ignore_ascii_case(BORDER_OVERLAY_APP_ID)
        // Older launcher processes used an ordinary auxiliary window app ID.
        || (title == BORDER_OVERLAY_TITLE
            && (class.eq_ignore_ascii_case("applicationlauncher")
                || class.starts_with("applicationlauncher-info-")
                || desktop_file.eq_ignore_ascii_case("applicationlauncher")))
}

pub fn state_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .map(|home| home.join(".local/state"))
        })
        .or_else(|| std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from))
        .unwrap_or_else(|| {
            std::path::PathBuf::from(format!(
                "/tmp/applicationlauncher-{}",
                rustix::process::getuid().as_raw()
            ))
        })
        .join("applicationlauncher")
}
