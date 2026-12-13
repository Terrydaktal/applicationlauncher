use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{TmuxPaneRestore, TmuxSession, tmux};

const MAX_SERVERS: usize = 16;
const MAX_PANES: usize = 128;
const MAX_SNAPSHOT_PANES: usize = 512;
const MAX_SOCKET_LIST: usize = 2 * 1024 * 1024;
const CAPTURE_BUDGET: Duration = Duration::from_secs(2);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
const PLACEHOLDER: &[&str] = &["/bin/sleep", "120"];
const ORIGIN_OPTION: &str = "@applicationlauncher-snapshot-origin";

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedTmuxWorkspace {
    pub identity: TmuxSession,
    pub active_window: u32,
    pub windows: Vec<SavedTmuxWindow>,
    #[serde(default)]
    pub group: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedTmuxWindow {
    source: String,
    index: u32,
    name: String,
    layout: String,
    width: u32,
    height: u32,
    /// None inherits the server's global window option (also for older snapshots).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_size_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remain_on_exit: Option<RemainOnExit>,
    zoomed: bool,
    pub panes: Vec<SavedTmuxPane>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedTmuxPane {
    index: u32,
    active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remain_on_exit: Option<RemainOnExit>,
    pub restore: TmuxPaneRestore,
    #[serde(skip)]
    pub process: Option<i32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum RemainOnExit {
    Off,
    On,
    Failed,
    Key,
}

impl RemainOnExit {
    fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Failed => "failed",
            Self::Key => "key",
        }
    }

    fn from_option(row: &str) -> Option<Option<Self>> {
        let (name, value) = row.split_once(' ')?;
        let policy = [Self::Off, Self::On, Self::Failed, Self::Key]
            .into_iter()
            .find(|v| v.name() == value)?;
        match name {
            "remain-on-exit*" => Some(None),
            "remain-on-exit" => Some(Some(policy)),
            _ => None,
        }
    }
}

fn command(socket: &Path, create: bool, args: &[&str]) -> Result<String, String> {
    command_with_timeout(socket, create, args, COMMAND_TIMEOUT)
}

fn command_with_timeout(
    socket: &Path,
    create: bool,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let mut command =
        Command::new(crate::process::executable_path("tmux").ok_or("tmux is not installed")?);
    command.arg("-S").arg(socket);
    if !create {
        tmux::owned_socket(socket)?;
        command.arg("-N");
    }
    command
        .args(args)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .stdin(Stdio::null());
    let result =
        crate::process::output_with_timeout(command, timeout).map_err(|err| err.to_string())?;
    if !result.status.success() {
        let detail: String = String::from_utf8_lossy(&result.stderr)
            .trim()
            .chars()
            .take(240)
            .collect();
        return Err(format!("tmux {}: {detail}", args[0]));
    }
    if result.stdout.len() > 128 * 1024 {
        return Err("Oversized tmux response".into());
    }
    String::from_utf8(result.stdout).map_err(|_| "Non-UTF-8 tmux response".into())
}

type ReplayedWindows = HashMap<String, (String, Vec<String>)>;

fn replay_windows(
    socket: &Path,
    pid: i32,
    (device, inode): (u64, u64),
    request: serde_json::Value,
) -> Result<ReplayedWindows, String> {
    tmux::owned_socket(socket)?;
    let stat =
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|err| err.to_string())?;
    let start = stat
        .rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .ok_or("Could not identify the tmux server start time")?;
    let mut command = Command::new("/usr/bin/python3");
    command.args(["-I", "-c", crate::lifecycle::TMUX_REPLAY]);
    command.arg(crate::process::executable_path("tmux").ok_or("tmux is not installed")?);
    command.arg(socket).args([
        pid.to_string(),
        start.into(),
        device.to_string(),
        inode.to_string(),
    ]);
    let request = request.to_string();
    if request.len() > 256 * 1024 {
        return Err("Oversized tmux replay request".into());
    }
    let mut offset = 0;
    while offset < request.len() {
        let mut end = (offset + 32 * 1024).min(request.len());
        while !request.is_char_boundary(end) {
            end -= 1;
        }
        command.arg(&request[offset..end]);
        offset = end;
    }
    command.stdin(Stdio::null());
    let output = crate::process::output_with_timeout(command, Duration::from_secs(12))
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .chars()
            .take(240)
            .collect());
    }
    serde_json::from_slice(&output.stdout).map_err(|err| err.to_string())
}

fn sockets(deadline: Instant) -> Vec<(PathBuf, i32)> {
    let mut listing = String::new();
    let Ok(file) = std::fs::File::open("/proc/net/unix") else {
        return Vec::new();
    };
    if file
        .take((MAX_SOCKET_LIST + 1) as u64)
        .read_to_string(&mut listing)
        .is_err()
        || listing.len() > MAX_SOCKET_LIST
    {
        return Vec::new();
    }
    let listening: HashMap<&str, &str> = listing
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            (fields.len() == 8
                && fields[3] == "00010000"
                && fields[4] == "0001"
                && Path::new(fields[7]).is_absolute())
            .then(|| (fields[6], fields[7]))
        })
        .collect();
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in processes.take(65_536).flatten() {
        if found.len() >= MAX_SERVERS || Instant::now() >= deadline {
            break;
        }
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|pid| pid.parse::<i32>().ok())
        else {
            continue;
        };
        if !entry
            .metadata()
            .is_ok_and(|metadata| metadata.uid() == rustix::process::getuid().as_raw())
            || !std::fs::read_to_string(entry.path().join("comm"))
                .is_ok_and(|name| name.trim() == "tmux: server")
            || !std::fs::read_link(entry.path().join("exe")).is_ok_and(|path| {
                matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("tmux" | "tmux (deleted)")
                )
            })
        {
            continue;
        }
        let Ok(descriptors) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for descriptor in descriptors.take(1024).flatten() {
            let Ok(target) = std::fs::read_link(descriptor.path()) else {
                continue;
            };
            let Some(inode) = target
                .to_str()
                .and_then(|target| target.strip_prefix("socket:[")?.strip_suffix(']'))
            else {
                continue;
            };
            if let Some(socket) = listening.get(inode)
                && tmux::owned_socket(Path::new(socket)).is_ok()
                && !found
                    .iter()
                    .any(|(previous, _)| previous == Path::new(socket))
            {
                found.push((PathBuf::from(socket), pid));
                if found.len() >= MAX_SERVERS {
                    break;
                }
            }
        }
    }
    found
}

pub(super) fn capture() -> Vec<SavedTmuxWorkspace> {
    let deadline = Instant::now() + CAPTURE_BUDGET;
    let mut result = Vec::new();
    let mut pane_count = 0;
    for (socket, pid) in sockets(deadline) {
        let format = format!(
            "{}\t#{{window_index}}\t#{{session_group}}",
            tmux::SESSION_FORMAT
        );
        let Ok(sessions) = command(&socket, false, &["list-sessions", "-F", &format]) else {
            continue;
        };
        for line in sessions.lines() {
            if Instant::now() >= deadline || result.len() >= MAX_PANES {
                return result;
            }
            let f = line.split('\t').collect::<Vec<_>>();
            if f.len() != 6 {
                continue;
            }
            let Some(identity) =
                tmux::parse_session(&socket, &f[..4]).filter(|row| row.server_pid == pid)
            else {
                continue;
            };
            if let (Ok(active), Some(windows)) =
                (f[4].parse(), capture_windows(&socket, &identity.session_id))
            {
                pane_count += windows
                    .iter()
                    .map(|window| window.panes.len())
                    .sum::<usize>();
                if pane_count > MAX_SNAPSHOT_PANES {
                    return result;
                }
                result.push(SavedTmuxWorkspace {
                    identity,
                    active_window: active,
                    windows,
                    group: (!f[5].is_empty()).then(|| f[5].to_owned()),
                });
            }
        }
    }
    result
}

fn capture_windows(socket: &Path, session: &str) -> Option<Vec<SavedTmuxWindow>> {
    let windows = command(socket, false, &["list-windows", "-t", session, "-F",
        "#{window_id}\t#{window_index}\t#{window_name}\t#{window_layout}\t#{window_width}\t#{window_height}\t#{window_zoomed_flag}"]).ok()?;
    let count = windows.lines().count();
    if !(1..=MAX_PANES).contains(&count) {
        return None;
    }
    // Batch option queries with the pane inventory. #{window-size} alone
    // cannot distinguish a local override equal to the inherited value.
    let mut args = Vec::new();
    for row in windows.lines() {
        let id = row.split_once('\t')?.0;
        if !numeric_id(id, '@') {
            return None;
        }
        args.extend([
            "show-options",
            "-Aw",
            "-t",
            id,
            "window-size",
            ";",
            "show-options",
            "-Aw",
            "-t",
            id,
            "remain-on-exit",
            ";",
        ]);
    }
    args.extend(["list-panes", "-s", "-t", session, "-F",
        "#{window_id}\t#{pane_index}\t#{pane_active}\t#{pane_id}\t#{pane_pid}\t#{pane_current_path}\t#{pane_current_command}"]);
    let inventory = command(socket, false, &args).ok()?;
    let mut rows = inventory.lines();
    let policies: Vec<_> = (0..count)
        .map(|_| {
            Some((
                parse_window_size(rows.next()?)?,
                RemainOnExit::from_option(rows.next()?)?,
            ))
        })
        .collect::<Option<_>>()?;
    let mut by_window: HashMap<&str, Vec<SavedTmuxPane>> = HashMap::new();
    let pane_count = rows.clone().count();
    if !(1..=MAX_PANES).contains(&pane_count) {
        return None;
    }
    let mut args = Vec::new();
    for row in rows.clone() {
        let id = row.split('\t').nth(3)?;
        if !numeric_id(id, '%') {
            return None;
        }
        args.extend(["show-options", "-Ap", "-t", id, "remain-on-exit", ";"]);
    }
    args.pop();
    let pane_options = command(socket, false, &args).ok()?;
    if pane_options.lines().count() != pane_count {
        return None;
    }
    for (row, option) in rows.zip(pane_options.lines()) {
        let f = row.split('\t').collect::<Vec<_>>();
        if f.len() != 7 {
            return None;
        }
        let (restore, pid) =
            tmux::parse_pane_with_process(&f[4..].join("\t")).unwrap_or_else(|| {
                (
                    TmuxPaneRestore {
                        cwd: f[5].into(),
                        kind: "unsupported".into(),
                        ..Default::default()
                    },
                    0,
                )
            });
        by_window.entry(f[0]).or_default().push(SavedTmuxPane {
            index: f[1].parse().ok()?,
            active: f[2] == "1",
            remain_on_exit: RemainOnExit::from_option(option)?,
            restore,
            process: (pid > 0).then_some(pid),
        });
    }
    let capture = windows
        .lines()
        .zip(policies)
        .map(|(row, (window_size_override, remain_on_exit))| {
            let f = row.split('\t').collect::<Vec<_>>();
            if f.len() != 7 {
                return None;
            }
            let mut panes = by_window.remove(f[0])?;
            panes.sort_by_key(|pane| pane.index);
            Some(SavedTmuxWindow {
                source: f[0].to_owned(),
                index: f[1].parse().ok()?,
                name: f[2].into(),
                layout: f[3].into(),
                width: f[4].parse().ok()?,
                height: f[5].parse().ok()?,
                window_size_override,
                remain_on_exit,
                zoomed: f[6] == "1",
                panes,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    (!capture.is_empty() && by_window.is_empty()).then_some(capture)
}

fn valid_window_size(policy: &str) -> bool {
    matches!(policy, "latest" | "smallest" | "largest" | "manual")
}

fn parse_window_size(row: &str) -> Option<Option<String>> {
    let (option, policy) = row.split_once(' ')?;
    match option {
        "window-size*" => Some(None),
        "window-size" if valid_window_size(policy) => Some(Some(policy.to_owned())),
        _ => None,
    }
}

#[derive(Debug)]
pub(super) struct RecreatedWorkspace {
    pub identity: TmuxSession,
    pub issues: Vec<String>,
    deferred: Vec<DeferredPane>,
}

impl RecreatedWorkspace {
    pub fn has_deferred_programs(&self) -> bool {
        !self.deferred.is_empty()
    }
}

#[derive(Debug)]
struct DeferredPane {
    id: String,
    cwd: String,
    argv: Vec<String>,
    remain_on_exit: Option<RemainOnExit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewerPalette {
    Ready,
    Unsupported,
    Waiting,
}

fn viewer_palette(rows: &str, server_pid: i32, session_id: &str) -> ViewerPalette {
    let prefix = format!("{server_pid}:{session_id}:0:");
    let mut unsupported = false;
    let mut waiting = false;
    for value in rows.lines().filter_map(|line| line.strip_prefix(&prefix)) {
        match value {
            "1" => return ViewerPalette::Ready,
            "0" => waiting = true,
            "" => unsupported = true,
            _ => {}
        }
    }
    if unsupported && !waiting {
        ViewerPalette::Unsupported
    } else {
        ViewerPalette::Waiting
    }
}

/// All viewers have now been launched. Use one shared deadline, not a timeout per pane.
pub(super) fn start_viewed_programs(restores: &mut [RecreatedWorkspace], budget: Duration) {
    let deadline = Instant::now() + budget;
    while restores.iter().any(|r| !r.deferred.is_empty()) {
        let mut viewers = HashMap::new();
        for r in restores.iter_mut().filter(|r| !r.deferred.is_empty()) {
            let socket = Path::new(&r.identity.socket_path);
            let rows = viewers.entry(socket.to_owned()).or_insert_with(|| {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return String::new();
                }
                command_with_timeout(
                    socket,
                    false,
                    &[
                        "list-clients",
                        "-F",
                        "#{pid}:#{session_id}:#{client_control_mode}:#{client_palette_ready}",
                    ],
                    remaining.min(COMMAND_TIMEOUT),
                )
                .unwrap_or_default()
            });
            match viewer_palette(rows, r.identity.server_pid, &r.identity.session_id) {
                ViewerPalette::Ready => {}
                ViewerPalette::Unsupported => {
                    r.issues.push("Viewer attached, but this tmux server does not report palette readiness; starting panes without colour confirmation".into());
                }
                ViewerPalette::Waiting if Instant::now() < deadline => continue,
                ViewerPalette::Waiting => {
                    r.issues.push("Viewer did not confirm its foreground and background colours before timeout; starting panes anyway".into());
                }
            }
            if tmux::session_status(&r.identity) != Ok(tmux::SessionStatus::Exact) {
                r.issues.push("Restored tmux session changed while waiting for its viewer; did not start its deferred programs".into());
                r.deferred.clear();
                continue;
            }
            for pane in r.deferred.drain(..) {
                // No -k: never replace a process the user started during attachment.
                let mut args = vec!["respawn-pane", "-t", &pane.id, "-c", &pane.cwd];
                args.extend(pane.argv.iter().map(String::as_str));
                // Restore policy in the same command queue, only if respawn succeeded.
                args.push(";");
                match pane.remain_on_exit {
                    Some(value) => args.extend([
                        "set-option",
                        "-p",
                        "-t",
                        &pane.id,
                        "remain-on-exit",
                        value.name(),
                    ]),
                    None => args.extend(["set-option", "-pu", "-t", &pane.id, "remain-on-exit"]),
                }
                if let Err(error) = command(socket, false, &args) {
                    r.issues.push(format!("Pane {}: {error}", pane.id));
                }
            }
        }
        if restores.iter().any(|r| !r.deferred.is_empty()) {
            std::thread::sleep(
                Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

pub(super) type SharedWindows = HashMap<(String, i32, String), ((u64, u64), String)>;

pub(super) fn restore_inner(
    saved: &SavedTmuxWorkspace,
    shared: &mut SharedWindows,
    has_viewer: bool,
) -> Result<RecreatedWorkspace, String> {
    restore_with(
        saved,
        shared,
        None,
        has_viewer,
        super::restore::workspace_pane_arguments,
    )
}

fn origin_token(saved: &TmuxSession) -> Result<String, String> {
    let identity = serde_json::to_vec(saved).map_err(|err| err.to_string())?;
    Ok(format!("{:x}", Sha256::digest(identity)))
}

fn exact_reconstruction(saved: &TmuxSession, origin: &str) -> Option<TmuxSession> {
    let socket = Path::new(&saved.socket_path);
    let rows = command(
        socket,
        false,
        &["list-sessions", "-F", tmux::SESSION_FORMAT],
    )
    .ok()?;
    let mut matches = rows
        .lines()
        .filter_map(|line| tmux::parse_session(socket, &line.split('\t').collect::<Vec<_>>()))
        .filter(|session| session.session_name == saved.session_name);
    let candidate = matches.next()?;
    if matches.next().is_some()
        || !command(
            socket,
            false,
            &[
                "show-options",
                "-v",
                "-t",
                &candidate.session_id,
                ORIGIN_OPTION,
            ],
        )
        .is_ok_and(|value| value.trim() == origin)
        || tmux::session_status(&candidate).ok()? != tmux::SessionStatus::Exact
    {
        return None;
    }
    Some(candidate)
}

fn restore_with(
    saved: &SavedTmuxWorkspace,
    shared: &mut SharedWindows,
    config: Option<&str>,
    has_viewer: bool,
    pane_arguments: impl Fn(&TmuxPaneRestore) -> (String, Vec<String>, Option<String>, bool),
) -> Result<RecreatedWorkspace, String> {
    let socket = Path::new(&saved.identity.socket_path);
    let origin = origin_token(&saved.identity)?;
    match tmux::session_status(&saved.identity) {
        Ok(tmux::SessionStatus::Exact) => {
            return Ok(RecreatedWorkspace {
                identity: saved.identity.clone(),
                issues: Vec::new(),
                deferred: Vec::new(),
            });
        }
        Ok(tmux::SessionStatus::Missing) => {}
        Err(error) => {
            let identity = exact_reconstruction(&saved.identity, &origin).ok_or(error)?;
            return Ok(RecreatedWorkspace {
                identity, issues: vec!["Reused a tmux session previously recreated from this snapshot; left it running".into()], deferred: Vec::new(),
            });
        }
    }
    validate(saved)?;
    tmux::ensure_socket_parent(&saved.identity.socket_path)?;
    let first = &saved.windows[0];
    let allow_server_start = tmux::listener_absent(socket);
    let width = first.width.to_string();
    let height = first.height.to_string();
    let mut create = Vec::new();
    if allow_server_start && let Some(config) = config {
        create.extend(["-f", config]);
    }
    create.extend([
        "new-session",
        "-d",
        "-P",
        "-F",
        tmux::SESSION_FORMAT,
        "-s",
        &saved.identity.session_name,
        "-x",
        &width,
        "-y",
        &height,
        PLACEHOLDER[0],
        PLACEHOLDER[1],
    ]);
    let initial = command(socket, allow_server_start, &create)?;
    let identity = tmux::parse_session(socket, &initial.trim_end().split('\t').collect::<Vec<_>>())
        .filter(|current| current.session_name == saved.identity.session_name)
        .ok_or("Could not identify the newly created tmux session")?;
    let metadata = socket.symlink_metadata().map_err(|err| err.to_string())?;
    let socket_id = (metadata.dev(), metadata.ino());
    let call = |args: &[&str]| -> Result<String, String> {
        if !socket
            .symlink_metadata()
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == socket_id)
            || !Path::new(&format!("/proc/{}", identity.server_pid)).exists()
        {
            return Err("The newly created tmux server changed during restore".into());
        }
        command(socket, false, args)
    };
    let placeholder = call(&[
        "display-message",
        "-p",
        "-t",
        &identity.session_id,
        "#{window_id}",
    ])?
    .trim()
    .to_owned();
    if !numeric_id(&placeholder, '@') {
        return Err("Could not identify the new tmux placeholder window".into());
    }
    let mut issues = Vec::new();
    if saved.group.is_some() {
        issues.push("Session-group membership was not replayed".into());
    }
    let mut linked = Vec::new();
    let staged = (|| {
        let key = |source: &str| {
            (
                saved.identity.socket_path.clone(),
                saved.identity.server_pid,
                source.to_owned(),
            )
        };
        let mut already_built = HashMap::new();
        let windows = saved.windows.iter().map(|window| {
            if let Some((other_socket, source)) = shared.get(&key(&window.source))
                && *other_socket == socket_id
            {
                already_built.insert(window.source.clone(), source.clone());
            }
            serde_json::json!({
                "source": window.source, "index": window.index.to_string(), "name": window.name,
                "layout": window.layout, "width": window.width.to_string(), "height": window.height.to_string(),
                "zoomed": window.zoomed, "size_policy": window.window_size_override,
                "active": window.panes.iter().position(|pane| pane.active).expect("validated active pane"),
                "panes": vec![PLACEHOLDER; window.panes.len()],
            })
        }).collect::<Vec<_>>();
        let built = replay_windows(
            socket,
            identity.server_pid,
            socket_id,
            serde_json::json!({
                "session": identity.session_id, "placeholder": placeholder, "windows": windows, "linked": already_built,
            }),
        )?;
        let mut starts = Vec::new();
        for window in &saved.windows {
            if already_built.contains_key(&window.source) {
                continue;
            }
            let (id, panes) = built
                .get(&window.source)
                .ok_or("Missing reconstructed tmux window")?;
            if panes.len() != window.panes.len() {
                return Err("Wrong number of reconstructed tmux panes".into());
            }
            if let Some(value) = window.remain_on_exit {
                call(&["set-option", "-w", "-t", id, "remain-on-exit", value.name()])?;
            }
            linked.push((key(&window.source), (socket_id, id.clone())));
            starts.extend(
                window
                    .panes
                    .iter()
                    .zip(panes)
                    .map(|(pane, id)| (window.index, pane, id.clone())),
            );
        }
        call(&[
            "select-window",
            "-t",
            &format!("{}:{}", identity.session_id, saved.active_window),
            ";",
            "kill-window",
            "-t",
            &placeholder,
        ])?;
        Ok(starts)
    })();
    let starts = match staged {
        Ok(starts) => starts,
        Err(error) => {
            // Only retire our detached placeholder session. A client attaching
            // during staging takes ownership of the partial result.
            if call(&[
                "display-message",
                "-p",
                "-t",
                &identity.session_id,
                "#{session_attached}",
            ])
            .is_ok_and(|output| output.trim() == "0")
            {
                let _ = call(&["kill-session", "-t", &identity.session_id]);
            }
            return Err(error);
        }
    };
    let mut deferred = Vec::new();
    for (window, pane, id) in starts {
        let (cwd, argv, qualification, needs_palette) = pane_arguments(&pane.restore);
        if let Some(note) = qualification {
            issues.push(format!("Window {window}, pane {}: {note}", pane.index));
        }
        let deferred_start = has_viewer && needs_palette;
        // Only the short-lived palette placeholder must survive a successful exit.
        if let Some(policy) = if deferred_start {
            Some(RemainOnExit::On)
        } else {
            pane.remain_on_exit
        } && let Err(error) = call(&[
            "set-option",
            "-p",
            "-t",
            &id,
            "remain-on-exit",
            policy.name(),
        ]) {
            issues.push(format!("Window {window}, pane {}: {error}", pane.index));
            continue;
        }
        if deferred_start {
            match call(&["respawn-pane", "-k", "-t", &id, "/bin/true"]) {
                Ok(_) => deferred.push(DeferredPane {
                    id,
                    cwd,
                    argv,
                    remain_on_exit: pane.remain_on_exit,
                }),
                Err(error) => issues.push(format!("Window {window}, pane {}: {error}", pane.index)),
            }
            continue;
        }
        let mut args = vec!["respawn-pane", "-k", "-t", &id, "-c", cwd.as_str()];
        args.extend(argv.iter().map(String::as_str));
        if let Err(error) = call(&args) {
            issues.push(format!("Window {window}, pane {}: {error}", pane.index));
        }
    }
    if let Err(error) = call(&[
        "set-option",
        "-t",
        &identity.session_id,
        ORIGIN_OPTION,
        &origin,
    ]) {
        issues.push(format!("Could not mark reconstructed session: {error}"));
    }
    shared.extend(linked);
    Ok(RecreatedWorkspace {
        identity,
        issues,
        deferred,
    })
}

fn validate(saved: &SavedTmuxWorkspace) -> Result<(), String> {
    if !tmux::valid_session(&saved.identity)
        || !tmux::valid_session_name(&saved.identity.session_name)
        || saved.windows.is_empty()
        || !saved
            .windows
            .iter()
            .any(|window| window.index == saved.active_window)
        || saved
            .windows
            .iter()
            .map(|window| window.panes.len())
            .sum::<usize>()
            > MAX_PANES
    {
        return Err("Invalid or oversized saved tmux workspace".into());
    }
    let mut indices = HashSet::new();
    for window in &saved.windows {
        let mut panes = HashSet::new();
        if !indices.insert(window.index)
            || !numeric_id(&window.source, '@')
            || !tmux::valid_text(&window.name)
            || window.name.len() > 256
            || window.name == ";"
            || !tmux::valid_text(&window.layout)
            || !window
                .layout
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || b"x,[]{}".contains(&byte))
            || !(2..=1000).contains(&window.width)
            || !(2..=1000).contains(&window.height)
            || window
                .window_size_override
                .as_deref()
                .is_some_and(|p| !valid_window_size(p))
            || window.panes.iter().filter(|pane| pane.active).count() != 1
            || !window.panes.iter().all(|pane| panes.insert(pane.index))
        {
            return Err("Invalid saved tmux window or pane layout".into());
        }
    }
    Ok(())
}

fn numeric_id(id: &str, prefix: char) -> bool {
    id.strip_prefix(prefix).is_some_and(|id| {
        !id.is_empty() && id.len() <= 20 && id.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_readiness_uses_the_exact_session_and_ignores_control_clients() {
        let palette = |rows| viewer_palette(rows, 123, "$1");
        assert_eq!(palette(""), ViewerPalette::Waiting);
        assert_eq!(palette("123:$1:0:"), ViewerPalette::Unsupported);
        assert_eq!(palette("123:$1:0:0"), ViewerPalette::Waiting);
        assert_eq!(palette("123:$1:0:0\n123:$1:0:1"), ViewerPalette::Ready);
        assert_eq!(
            palette("123:$1:1:1\n123:$10:0:1\n321:$1:0:1"),
            ViewerPalette::Waiting
        );
    }

    #[test]
    fn snapshot_distinguishes_local_policies_from_inheritance() {
        for value in ["manual", "smallest", "largest", "latest"] {
            assert_eq!(
                parse_window_size(&format!("window-size* {value}")),
                Some(None)
            );
            assert_eq!(
                parse_window_size(&format!("window-size {value}")),
                Some(Some(value.into()))
            );
        }
        assert_eq!(parse_window_size("window-size unknown"), None);
        let legacy: SavedTmuxWindow = serde_json::from_value(serde_json::json!({
            "source": "@0", "index": 0, "name": "old", "layout": "b25d,80x24,0,0,0",
            "width": 80, "height": 24, "zoomed": false, "panes": []
        }))
        .unwrap();
        assert_eq!(legacy.window_size_override, None);
    }

    struct PrivateServer(PathBuf);

    impl PrivateServer {
        fn socket(&self) -> PathBuf {
            self.0.join("socket")
        }
    }

    impl Drop for PrivateServer {
        fn drop(&mut self) {
            let _ = command(&self.socket(), false, &["kill-server"]);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[ignore = "uses only a private tmux socket and harmless placeholder processes"]
    fn private_detached_workspace_replays_multiple_windows_and_panes_and_refuses_collision() {
        let directory = std::env::temp_dir().join(format!("al-workspace-{}", std::process::id()));
        let server = PrivateServer(directory);
        std::fs::create_dir(&server.0).unwrap();
        let socket = server.socket();
        let cwd = server.0.to_str().unwrap();
        let config = server.0.join("tmux.conf");
        std::fs::write(&config, "set -g status off\nset -g window-size latest\n").unwrap();
        let config = config.to_str().unwrap();
        let create = |name: &str| {
            let output = command(
                &socket,
                true,
                &[
                    "-f",
                    config,
                    "new-session",
                    "-d",
                    "-P",
                    "-F",
                    tmux::SESSION_FORMAT,
                    "-s",
                    name,
                    "-n",
                    "first",
                    "-c",
                    cwd,
                    "-x",
                    "100",
                    "-y",
                    "30",
                    PLACEHOLDER[0],
                    PLACEHOLDER[1],
                ],
            )
            .unwrap();
            tmux::parse_session(&socket, &output.trim_end().split('\t').collect::<Vec<_>>())
                .unwrap()
        };
        let identity = create("workspace");
        let target = format!("{}:3", identity.session_id);
        command(
            &socket,
            false,
            &[
                "new-window",
                "-d",
                "-t",
                &target,
                "-n",
                "second",
                "-c",
                cwd,
                PLACEHOLDER[0],
                PLACEHOLDER[1],
            ],
        )
        .unwrap();
        command(
            &socket,
            false,
            &[
                "split-window",
                "-h",
                "-t",
                &target,
                "-c",
                cwd,
                PLACEHOLDER[0],
                PLACEHOLDER[1],
            ],
        )
        .unwrap();
        command(&socket, false, &["select-window", "-t", &target]).unwrap();
        command(
            &socket,
            false,
            &["resize-window", "-t", &target, "-x", "86", "-y", "95"],
        )
        .unwrap();
        command(
            &socket,
            false,
            &[
                "new-window",
                "-d",
                "-t",
                "workspace:4",
                "-n",
                "override",
                PLACEHOLDER[0],
                PLACEHOLDER[1],
            ],
        )
        .unwrap();
        command(
            &socket,
            false,
            &[
                "set-option",
                "-w",
                "-t",
                "workspace:4",
                "window-size",
                "latest",
            ],
        )
        .unwrap();
        command(
            &socket,
            false,
            &[
                "set-option",
                "-w",
                "-t",
                "workspace:4",
                "remain-on-exit",
                "failed",
                ";",
                "set-option",
                "-p",
                "-t",
                "workspace:4",
                "remain-on-exit",
                "on",
            ],
        )
        .unwrap();
        let saved = SavedTmuxWorkspace {
            windows: capture_windows(&socket, &identity.session_id).unwrap(),
            identity,
            active_window: 3,
            group: None,
        };
        let stop = || {
            command(&socket, false, &["kill-server"]).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !tmux::listener_absent(&socket) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                tmux::listener_absent(&socket),
                "private tmux listener did not close"
            );
        };
        stop();
        let collision = create("workspace");
        assert!(
            restore_with(
                &saved,
                &mut SharedWindows::new(),
                Some("/dev/null"),
                false,
                |_| unreachable!()
            )
            .unwrap_err()
            .contains("unrelated tmux session")
        );
        assert_eq!(
            tmux::session_status(&collision),
            Ok(tmux::SessionStatus::Exact)
        );
        stop();
        let replay = |_: &TmuxPaneRestore| {
            (
                cwd.into(),
                PLACEHOLDER.iter().map(|arg| arg.to_string()).collect(),
                None,
                false,
            )
        };
        let restored = restore_with(
            &saved,
            &mut SharedWindows::new(),
            Some(config),
            true,
            replay,
        )
        .unwrap();
        assert!(
            restored.deferred.is_empty(),
            "plain panes should not wait for a viewer"
        );
        assert!(restored.issues.is_empty(), "{:?}", restored.issues);
        let captures = capture_windows(&socket, &restored.identity.session_id).unwrap();
        assert_eq!(captures[0].panes[0].remain_on_exit, None);
        assert_eq!(captures[2].remain_on_exit, Some(RemainOnExit::Failed));
        assert_eq!(captures[2].panes[0].remain_on_exit, Some(RemainOnExit::On));
        assert_eq!(
            captures
                .iter()
                .map(|window| (
                    window.index,
                    window.name.as_str(),
                    window.panes.len(),
                    window.window_size_override.as_deref()
                ))
                .collect::<Vec<_>>(),
            [
                (0, "first", 1, None),
                (3, "second", 2, Some("manual")),
                (4, "override", 1, Some("latest"))
            ]
        );
        let selected = command(
            &socket,
            false,
            &[
                "display-message",
                "-p",
                "-t",
                &restored.identity.session_id,
                "#{window_index}",
            ],
        )
        .unwrap();
        assert_eq!(selected.trim(), "3");
        let attach = super::super::restore::tmux_terminal_arguments(
            tmux::attach_arguments(&restored.identity).unwrap(),
        );
        let output = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/tmux_workspace_viewer.py"
            ))
            .arg(&socket)
            .args(&attach[1..])
            .env("HOME", cwd)
            .env("XDG_CONFIG_HOME", cwd)
            .env("XDG_DATA_HOME", cwd)
            .env("XDG_CACHE_HOME", cwd)
            .env("TERM", "xterm-256color")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reused = restore_with(
            &saved,
            &mut SharedWindows::new(),
            Some("/dev/null"),
            false,
            |_| unreachable!(),
        )
        .unwrap();
        assert!(tmux::same_session(&restored.identity, &reused.identity));

        const PALETTE: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/tmux_workspace_palette.py"
        );
        let probe = |_: &TmuxPaneRestore| {
            (
                cwd.into(),
                ["python3", PALETTE, "probe", cwd]
                    .map(String::from)
                    .to_vec(),
                None,
                true,
            )
        };
        let count = saved
            .windows
            .iter()
            .map(|window| window.panes.len())
            .sum::<usize>();
        stop();
        let mut restored =
            restore_with(&saved, &mut SharedWindows::new(), Some(config), true, probe).unwrap();
        assert_eq!(restored.deferred.len(), count);
        let viewer = Command::new("python3")
            .args([
                PALETTE,
                "view",
                cwd,
                socket.to_str().unwrap(),
                &count.to_string(),
            ])
            .env("TERM", "xterm-256color")
            .env_remove("TMUX")
            .spawn()
            .unwrap();
        start_viewed_programs(std::slice::from_mut(&mut restored), Duration::from_secs(5));
        assert!(viewer.wait_with_output().unwrap().status.success());
        assert!(restored.issues.is_empty(), "{:?}", restored.issues);
        // All palette probes exited successfully. Only the explicitly retained pane survives.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let panes = command(
                &socket,
                false,
                &[
                    "list-panes",
                    "-a",
                    "-F",
                    "#{window_index}:#{pane_dead}:#{remain-on-exit}",
                ],
            )
            .unwrap();
            if panes.trim() == "4:1:on" {
                break;
            }
            assert!(Instant::now() < deadline, "{panes}");
            std::thread::sleep(Duration::from_millis(10));
        }

        stop();
        let mut unviewed = restore_with(
            &saved,
            &mut SharedWindows::new(),
            Some(config),
            true,
            |pane| {
                let (cwd, argv, detail, _) = replay(pane);
                (cwd, argv, detail, true)
            },
        )
        .unwrap();
        start_viewed_programs(
            std::slice::from_mut(&mut unviewed),
            Duration::from_millis(200),
        );
        assert!(unviewed.deferred.is_empty());
        assert_eq!(unviewed.issues.len(), 1, "{:?}", unviewed.issues);
        assert!(unviewed.issues[0].contains("before timeout"));
    }
}
