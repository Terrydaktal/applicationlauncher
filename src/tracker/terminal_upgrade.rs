//! Confirmed terminal updates, with optional native cooperation and a daemon-owned compatibility path.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::TrackedWindow;
use serde::{Deserialize, Serialize};

const TERMINAL_PATH: &str = "/org/xfce/Terminal";
const TERMINAL_INTERFACE: &str = "org.xfce.Terminal5";
const UPDATE_PATH: &str = "/org/xfce/Terminal/Update";
const UPDATE_INTERFACE: &str = "org.xfce.Terminal.Update1";
const MAX_JOBS: usize = 16;
const MAX_PARALLEL_WINDOWS: usize = 4;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TerminalUpgradePhase {
    #[default]
    Preparing,
    Ready,
    Running,
    Complete,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TerminalUpgradeWindow {
    pub window_id: String,
    #[serde(default)]
    pub terminal_window_uuid: String,
    #[serde(default)]
    pub owner_pid: i32,
    pub title: String,
    pub tabs: Vec<String>,
    pub eligible: bool,
    pub recommended: bool,
    pub preserves_processes: bool,
    pub executable: String,
    pub build_id: Option<String>,
    // Legacy report key for older clients; new previews do not calculate a hash.
    #[serde(default)]
    pub sha256: String,
    pub status: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct TerminalUpgradeReport {
    pub operation_id: String,
    pub phase: TerminalUpgradePhase,
    // Retained for report compatibility; lifecycle recovery plans are not tracker snapshots.
    pub backup_snapshot_id: Option<i64>,
    pub windows: Vec<TerminalUpgradeWindow>,
    pub message: String,
}

#[derive(Clone)]
struct Target {
    id: String,
    owner: String,
    uuid: String,
    external: Option<serde_json::Value>,
    external_job: String,
    parallel: Option<ParallelScope>,
}

#[derive(Clone, Debug, Deserialize)]
struct ParallelScope {
    terminal_pid: i32,
    sessions: Vec<(i32, u32)>,
}

impl ParallelScope {
    fn from_preview(row: &TerminalUpgradeWindow, plan: &serde_json::Value) -> Option<Self> {
        let scope: Self = serde_json::from_value(plan.get("parallel_scope")?.clone()).ok()?;
        (row.preserves_processes
            && scope.terminal_pid > 1
            && scope.terminal_pid == row.owner_pid
            && !scope.sessions.is_empty()
            && scope.sessions.len() <= 32
            && scope.sessions.iter().all(|(server, _)| *server > 1))
        .then_some(scope)
    }

    fn conflicts_with(&self, other: &Self) -> bool {
        self.terminal_pid == other.terminal_pid
            || self.sessions.iter().any(|key| other.sessions.contains(key))
    }
}

struct Job {
    created: Instant,
    report: TerminalUpgradeReport,
    targets: Vec<Target>,
}

#[derive(Default)]
pub(super) struct UpgradeRegistry {
    jobs: VecDeque<(String, Arc<Mutex<Job>>)>,
}

impl UpgradeRegistry {
    pub(super) fn begin(&mut self) -> (String, Option<UpgradePreparation>) {
        if let Some((id, _)) = self.jobs.iter().find(|(_, job)| {
            matches!(
                job.lock().unwrap().report.phase,
                TerminalUpgradePhase::Preparing | TerminalUpgradePhase::Running
            )
        }) {
            return (id.clone(), None);
        }
        for (_, job) in &self.jobs {
            let mut job = job.lock().unwrap();
            if job.report.phase == TerminalUpgradePhase::Ready {
                job.report.phase = TerminalUpgradePhase::Failed;
                job.report.message = "Preview superseded; inspect again".into();
                job.targets.clear();
            }
        }
        while self.jobs.len() >= MAX_JOBS {
            self.jobs.pop_front();
        }
        let id = format!(
            "terminal-request-{}-{}",
            super::now_ms(),
            crate::operation::next_id()
        );
        let job = Arc::new(Mutex::new(Job {
            created: Instant::now(),
            report: TerminalUpgradeReport {
                operation_id: id.clone(),
                message: "Inspecting terminal builds and safe replacement paths...".into(),
                ..Default::default()
            },
            targets: Vec::new(),
        }));
        self.jobs.push_back((id.clone(), job.clone()));
        (id, Some(UpgradePreparation(job)))
    }

    pub(super) fn report(&self, id: &str) -> Result<TerminalUpgradeReport, String> {
        self.jobs
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, job)| job.lock().unwrap().report.clone())
            .ok_or_else(|| "Terminal update request is unavailable; inspect again".into())
    }

    pub(super) fn start(
        &self,
        id: &str,
        selected: &[String],
        confirmed: bool,
    ) -> Result<Option<UpgradeWork>, String> {
        if !confirmed || selected.is_empty() {
            return Err("Explicit confirmation and at least one terminal are required".into());
        }
        let job = self
            .jobs
            .iter()
            .find(|(key, _)| key == id)
            .ok_or("Terminal update preview is unavailable")?
            .1
            .clone();
        let mut state = job.lock().unwrap();
        if matches!(
            state.report.phase,
            TerminalUpgradePhase::Running | TerminalUpgradePhase::Complete
        ) {
            return Ok(None);
        }
        if state.report.phase != TerminalUpgradePhase::Ready
            || state.created.elapsed() >= Duration::from_secs(300)
        {
            return Err("Terminal update preview is not ready or has expired".into());
        }
        let ids: HashSet<_> = selected.iter().collect();
        if ids.len() != selected.len()
            || ids.iter().any(|id| {
                !state
                    .report
                    .windows
                    .iter()
                    .any(|row| &row.window_id == *id && row.eligible)
            })
        {
            return Err("The selection contains duplicate, unknown or unsupported windows".into());
        }
        let targets = state
            .targets
            .iter()
            .filter(|target| ids.contains(&target.id))
            .cloned()
            .collect();
        state.report.phase = TerminalUpgradePhase::Running;
        for row in &mut state.report.windows {
            row.status = if ids.contains(&row.window_id) {
                "pending"
            } else {
                "skipped"
            }
            .into();
        }
        state.report.message =
            "Requesting confirmed terminal updates through the shared lifecycle backend".into();
        drop(state);
        Ok(Some(UpgradeWork { job, targets }))
    }
}

pub(super) struct UpgradePreparation(Arc<Mutex<Job>>);

impl UpgradePreparation {
    pub(super) fn prepare(self, windows: Vec<TrackedWindow>) {
        let result = inspect(&windows);
        let mut job = self.0.lock().unwrap();
        match result {
            Ok((rows, targets)) => {
                job.report.windows = rows;
                job.targets = targets;
                job.report.phase = TerminalUpgradePhase::Ready;
                job.report.message = "No windows changed. The daemon coordinates replacements; native terminal APIs are optional enhancements.".into();
            }
            Err(error) => {
                job.report.phase = TerminalUpgradePhase::Failed;
                job.report.message = error;
            }
        }
    }
}

impl Drop for UpgradePreparation {
    fn drop(&mut self) {
        let mut job = self.0.lock().unwrap();
        if job.report.phase == TerminalUpgradePhase::Preparing {
            job.report.phase = TerminalUpgradePhase::Failed;
            job.report.message = "Terminal inspection did not complete; no update requested".into();
        }
    }
}

fn connection() -> Result<zbus::blocking::Connection, String> {
    zbus::blocking::connection::Builder::session()
        .map_err(|error| error.to_string())?
        .method_timeout(Duration::from_secs(3))
        .build()
        .map_err(|error| error.to_string())
}

fn proxy<'a>(
    connection: &'a zbus::blocking::Connection,
    owner: &'a str,
    path: &'a str,
    interface: &'a str,
) -> Result<zbus::blocking::Proxy<'a>, String> {
    zbus::blocking::Proxy::new(connection, owner, path, interface)
        .map_err(|error| error.to_string())
}

fn json_call<B: serde::Serialize + zbus::zvariant::DynamicType>(
    proxy: &zbus::blocking::Proxy<'_>,
    method: &str,
    body: &B,
) -> Result<serde_json::Value, String> {
    let raw: String = proxy
        .call(method, body)
        .map_err(|error| error.to_string())?;
    if raw.len() > 65_536 {
        return Err("Terminal returned oversized update metadata".into());
    }
    serde_json::from_str(&raw).map_err(|error| error.to_string())
}

fn text(values: &HashMap<String, zbus::zvariant::OwnedValue>, key: &str) -> String {
    values
        .get(key)
        .and_then(|value| String::try_from(value.try_clone().ok()?).ok())
        .unwrap_or_default()
}

type Records = Vec<HashMap<String, zbus::zvariant::OwnedValue>>;

fn inspect(windows: &[TrackedWindow]) -> Result<(Vec<TerminalUpgradeWindow>, Vec<Target>), String> {
    let connection = connection()?;
    let bus =
        zbus::blocking::fdo::DBusProxy::new(&connection).map_err(|error| error.to_string())?;
    let mut owners = HashMap::<i32, Vec<(String, Records)>>::new();
    let mut seen = HashSet::new();
    for name in bus.list_names().map_err(|error| error.to_string())? {
        if name.as_str() != "org.xfce.Terminal5"
            && !name.as_str().starts_with("org.xfce.Terminal5.Instance.")
        {
            continue;
        }
        let Ok(owner) = bus.get_name_owner(name.clone().into()) else {
            continue;
        };
        if !seen.insert(owner.to_string()) {
            continue;
        }
        let Ok(pid) = bus.get_connection_unix_process_id(name.into()) else {
            continue;
        };
        let terminal = proxy(
            &connection,
            owner.as_str(),
            TERMINAL_PATH,
            TERMINAL_INTERFACE,
        )?;
        if let Ok(records) = terminal.call::<_, _, Records>("ListTerminals", &()) {
            if records.len() <= 512 {
                owners
                    .entry(pid as i32)
                    .or_default()
                    .push((owner.to_string(), records));
            }
        }
    }
    let mut rows = Vec::new();
    let mut targets = Vec::new();
    let mut inspect_windows = Vec::new();
    for window in windows
        .iter()
        .filter(|window| window.class.to_lowercase().contains("xfce4-terminal"))
        .take(512)
    {
        let mut row = TerminalUpgradeWindow {
            window_id: window.id.clone(),
            terminal_window_uuid: String::new(),
            owner_pid: window.pid,
            title: window.title.clone(),
            tabs: Vec::new(),
            eligible: false,
            recommended: false,
            preserves_processes: false,
            executable: String::new(),
            build_id: None,
            sha256: String::new(),
            status: "unsupported".into(),
            message: "Inspecting the daemon-owned compatibility path".into(),
        };
        let mut matches = Vec::new();
        if let Some(entries) = owners.get(&window.pid) {
            for (owner, records) in entries {
                let single_window = windows
                    .iter()
                    .filter(|other| other.pid == window.pid)
                    .count()
                    == 1;
                let matching: HashSet<_> = records
                    .iter()
                    .filter(|record| single_window || text(record, "window_title") == window.title)
                    .map(|record| text(record, "window_uuid"))
                    .filter(|uuid| !uuid.is_empty())
                    .collect();
                for uuid in matching {
                    // Identical captions in a shared process cannot identify one KWin window.
                    if windows
                        .iter()
                        .filter(|other| other.pid == window.pid && other.title == window.title)
                        .count()
                        != 1
                    {
                        continue;
                    }
                    matches.push((owner, uuid, records));
                }
            }
        }
        if let [(owner, uuid, records)] = matches.as_slice() {
            let terminal = proxy(&connection, owner, TERMINAL_PATH, TERMINAL_INTERFACE)?;
            if let Ok(status) = json_call(&terminal, "GetUpdateStatus", &(uuid.as_str(),)) {
                let has_hold = proxy(
                    &connection,
                    owner,
                    TERMINAL_PATH,
                    "org.freedesktop.DBus.Introspectable",
                )
                .ok()
                .and_then(|p| p.call::<_, _, String>("Introspect", &()).ok())
                .is_some_and(|xml| {
                    xml.contains("name=\"HoldForUpdate\"") || xml.contains("name='HoldForUpdate'")
                });
                row.terminal_window_uuid = uuid.clone();
                row.tabs = records
                    .iter()
                    .filter(|record| text(record, "window_uuid") == *uuid)
                    .map(|record| text(record, "working_directory"))
                    .collect();
                row.eligible = has_hold && status["updatable"] == true && status["pending"] != true;
                row.recommended = row.eligible;
                row.status = if row.eligible {
                    "ready"
                } else if status["pending"] == true {
                    "pending"
                } else if !has_hold {
                    "unsupported"
                } else {
                    "up_to_date"
                }
                .into();
                row.message = if row.eligible {
                    "The terminal will validate its tabs and request confirmation where necessary"
                } else {
                    "No available update, or the terminal is already updating"
                }
                .into();
                if row.eligible {
                    targets.push(Target {
                        id: window.id.clone(),
                        owner: (*owner).clone(),
                        uuid: uuid.clone(),
                        external: None,
                        external_job: String::new(),
                        parallel: None,
                    });
                }
            }
        }
        if row.eligible || row.status == "unsupported" {
            inspect_windows.push(window.clone());
        }
        rows.push(row);
    }
    if !inspect_windows.is_empty() {
        match crate::lifecycle::inspect_external_windows(&inspect_windows) {
            Ok(values) => {
                for value in values
                    .as_array()
                    .ok_or("Invalid daemon-owned terminal preview")?
                {
                    let mut row: TerminalUpgradeWindow =
                        serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
                    let Some(original) = rows
                        .iter_mut()
                        .find(|original| original.window_id == row.window_id)
                    else {
                        continue;
                    };
                    let parallel = ParallelScope::from_preview(&row, &value["external"]);
                    // The native route stays serial unless an independent tmux
                    // scope was proven by the daemon-managed preview.
                    if original.eligible && (!row.eligible || parallel.is_none()) {
                        continue;
                    }
                    if row.eligible {
                        let external = value
                            .get("external")
                            .filter(|v| v.is_object())
                            .ok_or("Missing terminal replacement scope")?
                            .clone();
                        let external_job = std::fs::read_to_string("/proc/sys/kernel/random/uuid")
                            .map_err(|e| e.to_string())?
                            .trim()
                            .to_owned();
                        let target = Target {
                            id: row.window_id.clone(),
                            owner: String::new(),
                            uuid: String::new(),
                            external: Some(external),
                            external_job,
                            parallel,
                        };
                        if let Some(native) =
                            targets.iter_mut().find(|item| item.id == row.window_id)
                        {
                            *native = target;
                            row.terminal_window_uuid = original.terminal_window_uuid.clone();
                        } else {
                            targets.push(target);
                        }
                    }
                    *original = row;
                }
            }
            Err(error) => {
                for row in rows.iter_mut().filter(|row| row.status == "unsupported") {
                    row.message = format!(
                        "Compatibility inspection failed before any window changed: {error}"
                    );
                }
            }
        }
    }
    Ok((rows, targets))
}

pub(super) struct UpgradeWork {
    job: Arc<Mutex<Job>>,
    targets: Vec<Target>,
}

fn next_batch<'a>(
    pending: &mut std::iter::Peekable<impl Iterator<Item = &'a Target>>,
) -> Vec<&'a Target> {
    let Some(first) = pending.next() else {
        return Vec::new();
    };
    let mut batch = vec![first];
    if first.parallel.is_none() {
        return batch;
    }
    while batch.len() < MAX_PARALLEL_WINDOWS
        && pending
            .peek()
            .and_then(|target| target.parallel.as_ref())
            .is_some_and(|scope| {
                batch.iter().all(|target| {
                    target
                        .parallel
                        .as_ref()
                        .is_some_and(|other| !scope.conflicts_with(other))
                })
            })
    {
        batch.push(pending.next().unwrap());
    }
    batch
}

impl UpgradeWork {
    pub(super) fn window_ids(&self) -> Vec<String> {
        self.targets
            .iter()
            .map(|target| target.id.clone())
            .collect()
    }

    pub(super) fn run(self) {
        let mut pending = self.targets.iter().peekable();
        while pending.peek().is_some() {
            if self.targets.len() > 1 {
                // The workers call back into the tracker before retiring originals.
                // Don't stage another batch if those callbacks cannot be served.
                let health = connection().and_then(|client| {
                    client
                        .call_method(
                            Some(super::SERVICE_NAME),
                            crate::lifecycle::PATH,
                            Some("com.terrydaktal.ApplicationLauncher.Lifecycle1"),
                            "GetCapabilities",
                            &(),
                        )
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                });
                if let Err(error) = health {
                    let message =
                        format!("Not started: the lifecycle backend is unavailable ({error}).");
                    let mut job = self.job.lock().unwrap();
                    let remaining: HashSet<_> = pending.map(|target| target.id.as_str()).collect();
                    for row in &mut job.report.windows {
                        if remaining.contains(row.window_id.as_str()) {
                            row.status = "not_started".into();
                            row.message.clone_from(&message);
                        }
                    }
                    break;
                }
            }
            let batch = next_batch(&mut pending);
            if let [target] = batch.as_slice() {
                self.complete_window(target, self.request(target, false));
            } else {
                let work = &self;
                std::thread::scope(|scope| {
                    for target in batch {
                        if let Err(error) = std::thread::Builder::new()
                            .name("terminal-window-update".into())
                            .spawn_scoped(scope, move || {
                                work.complete_window(target, work.request(target, true));
                            })
                        {
                            work.complete_window(
                                target,
                                Err(format!("Could not start terminal update: {error}")),
                            );
                        }
                    }
                });
            }
        }
        self.finish();
    }

    fn complete_window(&self, target: &Target, result: Result<String, String>) {
        let mut job = self.job.lock().unwrap();
        if let Some(row) = job
            .report
            .windows
            .iter_mut()
            .find(|row| row.window_id == target.id)
        {
            match result {
                Ok(message) => {
                    row.status = "restarted".into();
                    row.message = message;
                }
                Err(message) => {
                    row.status = "failed".into();
                    row.message = message;
                }
            }
        }
    }

    fn finish(&self) {
        let mut job = self.job.lock().unwrap();
        let results: Vec<_> = self
            .targets
            .iter()
            .filter_map(|target| {
                job.report
                    .windows
                    .iter()
                    .find(|row| row.window_id == target.id)
            })
            .collect();
        let updated = results
            .iter()
            .filter(|row| row.status == "restarted")
            .count();
        let failed = self.targets.is_empty() || updated != self.targets.len();
        let not_started = results
            .iter()
            .filter(|row| row.status == "not_started")
            .count();
        let message = if self.targets.len() == 1 {
            match results.first() {
                Some(row) if !failed => row.message.clone(),
                Some(row) => format!("Terminal update failed: {}", row.message),
                None => "Terminal update failed: the selected window has no result".into(),
            }
        } else if not_started > 0 {
            format!(
                "Updated {updated} of {} selected terminal windows; {} failed. The backend stopped responding; {not_started} not started. Review the results before retrying.",
                self.targets.len(),
                self.targets.len() - updated - not_started
            )
        } else {
            format!(
                "Updated {updated} of {} selected terminal windows; {} failed.{}",
                self.targets.len(),
                self.targets.len() - updated,
                if failed {
                    " Review the per-window errors before retrying."
                } else {
                    ""
                },
            )
        };
        job.report.phase = if failed {
            TerminalUpgradePhase::Failed
        } else {
            TerminalUpgradePhase::Complete
        };
        job.report.message = message;
    }

    fn request(&self, target: &Target, parallel: bool) -> Result<String, String> {
        if let Some(plan) = &target.external {
            let result =
                crate::lifecycle::execute_external_window(&target.external_job, plan, parallel)?;
            let message = result["message"]
                .as_str()
                .unwrap_or("Invalid replacement result; inspect recovery records")
                .to_owned();
            return if result["ok"] == true {
                Ok(message)
            } else {
                Err(message)
            };
        }
        let connection = connection()?;
        let terminal = proxy(
            &connection,
            &target.owner,
            TERMINAL_PATH,
            TERMINAL_INTERFACE,
        )?;
        let status = json_call(&terminal, "GetUpdateStatus", &(target.uuid.as_str(),))?;
        if status["updatable"] != true || status["pending"] == true {
            return Err("The terminal is no longer eligible for an update".into());
        }
        let service: String =
            if status["lifecycle_protocol"] == 1 && status["confirmed_updates"] == true {
                terminal.call("UpdateInPlaceWithConsent", &(target.uuid.as_str(), true))
            } else {
                terminal.call("UpdateInPlace", &(target.uuid.as_str(),))
            }
            .map_err(|error| error.to_string())?;
        if !valid_service(&service) {
            return Err("The terminal returned an invalid update service".into());
        }
        let bus =
            zbus::blocking::fdo::DBusProxy::new(&connection).map_err(|error| error.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(420);
        let discovery_deadline = Instant::now() + Duration::from_secs(10);
        let mut owner = None;
        while Instant::now() < deadline {
            let name = zbus::names::BusName::try_from(service.as_str())
                .map_err(|error| error.to_string())?;
            if let Ok(current) = bus.get_name_owner(name) {
                if owner.as_ref().is_some_and(|owner| owner != &current) {
                    return Err("Terminal update helper identity changed".into());
                }
                owner = Some(current.clone());
                let helper = proxy(&connection, current.as_str(), UPDATE_PATH, UPDATE_INTERFACE)?;
                let status = json_call(&helper, "GetStatus", &())?;
                if status["phase"] == "complete" {
                    return Ok(status["message"]
                        .as_str()
                        .unwrap_or("Terminal updated")
                        .into());
                }
                if status["phase"] == "failed" {
                    return Err(status["message"]
                        .as_str()
                        .unwrap_or("Terminal update failed")
                        .into());
                }
            } else if owner.is_some() {
                return Err("Terminal update helper exited before reporting completion".into());
            } else if Instant::now() >= discovery_deadline {
                return Err(
                    "The terminal update helper did not start; check the terminal's error dialog"
                        .into(),
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(
            "Timed out observing the terminal-owned update; it was not retried or force-killed"
                .into(),
        )
    }
}

impl Drop for UpgradeWork {
    fn drop(&mut self) {
        if let Ok(mut job) = self.job.lock()
            && job.report.phase == TerminalUpgradePhase::Running
        {
            job.report.phase = TerminalUpgradePhase::Failed;
            job.report.message =
                "Update observation stopped; terminal-owned helpers were not killed or retried"
                    .into();
        }
    }
}

fn valid_service(service: &str) -> bool {
    service
        .strip_prefix("org.xfce.Terminal5.Update.i")
        .is_some_and(|suffix| {
            suffix.len() == 36
                && suffix.bytes().enumerate().all(|(i, byte)| {
                    if [8, 13, 18, 23].contains(&i) {
                        byte == b'_'
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn batch_is_bounded_by_terminal_owners_sessions_and_serial_windows() {
        let target = |id: &str, pid, sessions: &[(i32, u32)]| Target {
            id: id.into(),
            owner: String::new(),
            uuid: String::new(),
            external: None,
            external_job: String::new(),
            parallel: (!sessions.is_empty()).then(|| ParallelScope {
                terminal_pid: pid,
                sessions: sessions.to_vec(),
            }),
        };
        let targets = [
            target("a", 10, &[(100, 1), (100, 2)]),
            target("b", 11, &[(101, 1)]),
            target("c", 12, &[(100, 3)]),
            target("d", 13, &[(100, 4)]),
            target("e", 14, &[(100, 5)]),
            target("same-owner", 14, &[(100, 6)]),
            target("same-session", 15, &[(100, 6), (100, 7)]),
            target("direct-app", 16, &[]),
            target("f", 17, &[(100, 8)]),
            target("g", 18, &[(100, 9)]),
        ];
        let mut pending = targets.iter().peekable();
        let mut actual = Vec::new();
        while pending.peek().is_some() {
            actual.push(
                next_batch(&mut pending)
                    .iter()
                    .map(|target| target.id.as_str())
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(
            actual,
            [
                vec!["a", "b", "c", "d"],
                vec!["e"],
                vec!["same-owner"],
                vec!["same-session"],
                vec!["direct-app"],
                vec!["f", "g"],
            ]
        );
    }

    const FIXTURE_UUID: &str = "21e67a7a-6f26-47c4-9b4b-fb6e3e7776c3";
    const FIXTURE_SERVICE: &str = "org.xfce.Terminal5.Update.i21e67a7a_6f26_47c4_9b4b_fb6e3e7776c3";

    struct TerminalFixture(Arc<AtomicUsize>, Arc<AtomicBool>);

    #[zbus::interface(name = "org.xfce.Terminal5")]
    impl TerminalFixture {
        fn hold_for_update(&self, _window_uuid: &str, _service: &str, _enabled: bool) {
            panic!("The preview must not acquire a native hold");
        }
        fn list_terminals(&self) -> Records {
            let mut record = HashMap::new();
            for (key, value) in [
                ("window_uuid", FIXTURE_UUID),
                ("window_title", "Terminal"),
                ("working_directory", "/tmp"),
            ] {
                record.insert(
                    key.to_string(),
                    zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::from(value))
                        .unwrap(),
                );
            }
            vec![record]
        }

        fn get_update_status(&self, window_uuid: &str) -> String {
            assert_eq!(window_uuid, FIXTURE_UUID);
            serde_json::json!({"updatable":true,"pending":false,"lifecycle_protocol":1,
                "confirmed_updates":self.1.load(Ordering::SeqCst)})
            .to_string()
        }

        fn update_in_place(&self, window_uuid: &str) -> String {
            assert!(!self.1.load(Ordering::SeqCst));
            assert_eq!(window_uuid, FIXTURE_UUID);
            self.0.fetch_add(1, Ordering::SeqCst);
            FIXTURE_SERVICE.into()
        }

        fn update_in_place_with_consent(&self, window_uuid: &str, confirmed: bool) -> String {
            assert_eq!(window_uuid, FIXTURE_UUID);
            assert!(confirmed);
            assert!(self.1.load(Ordering::SeqCst));
            self.0.fetch_add(1, Ordering::SeqCst);
            FIXTURE_SERVICE.into()
        }
    }

    struct HelperFixture(Arc<AtomicBool>);

    #[zbus::interface(name = "org.xfce.Terminal.Update1")]
    impl HelperFixture {
        fn get_status(&self) -> String {
            if self.0.load(Ordering::SeqCst) {
                r#"{"phase":"failed","message":"fixture recovery build could not be preserved"}"#
                    .into()
            } else {
                r#"{"phase":"complete","message":"terminal-owned update completed"}"#.into()
            }
        }
    }

    #[test]
    fn private_bus_update_requests_are_delegated_once_and_ambiguous_windows_are_refused() {
        const PRIVATE: &str = "APPLICATIONLAUNCHER_UPDATE_ADAPTER_TEST_PRIVATE";
        if std::env::var(PRIVATE).as_deref() != Ok("1") {
            let result = std::process::Command::new("dbus-run-session")
                .arg("--").arg(std::env::current_exe().unwrap())
                .args(["--exact", "tracker::terminal_upgrade::tests::private_bus_update_requests_are_delegated_once_and_ambiguous_windows_are_refused", "--nocapture"])
                .env(PRIVATE, "1").status().unwrap();
            assert!(result.success());
            return;
        }
        let requests = Arc::new(AtomicUsize::new(0));
        let supports_consent = Arc::new(AtomicBool::new(false));
        let fail_update = Arc::new(AtomicBool::new(false));
        let _fixture = zbus::blocking::connection::Builder::session()
            .unwrap()
            .name("org.xfce.Terminal5.Instance.ifixup")
            .unwrap()
            .name(FIXTURE_SERVICE)
            .unwrap()
            .serve_at(
                TERMINAL_PATH,
                TerminalFixture(requests.clone(), supports_consent.clone()),
            )
            .unwrap()
            .serve_at(UPDATE_PATH, HelperFixture(fail_update.clone()))
            .unwrap()
            .build()
            .unwrap();
        let window = TrackedWindow {
            id: "private-fixture".into(),
            title: "Terminal".into(),
            class: "xfce4-terminal".into(),
            pid: std::process::id() as i32,
            ..Default::default()
        };
        let mut duplicate = window.clone();
        duplicate.id = "other-fixture".into();
        let (rows, targets) = inspect(&[window.clone(), duplicate]).unwrap();
        assert!(targets.is_empty());
        assert!(rows.iter().all(|row| !row.eligible));
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        let mut registry = UpgradeRegistry::default();
        let (id, prepare) = registry.begin();
        // A changing caption must not hide a single UUID in a single-window process.
        let mut animated = window.clone();
        animated.title = "Terminal - animated".into();
        prepare.unwrap().prepare(vec![animated]);
        assert!(registry.report(&id).unwrap().windows[0].eligible);
        registry
            .start(&id, &[window.id.clone()], true)
            .unwrap()
            .unwrap()
            .run();
        let report = registry.report(&id).unwrap();
        assert_eq!(report.phase, TerminalUpgradePhase::Complete);
        assert_eq!(report.windows[0].status, "restarted");
        assert_eq!(report.message, "terminal-owned update completed");
        assert!(report.backup_snapshot_id.is_none());
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(
            registry
                .start(&id, &[window.id.clone()], true)
                .unwrap()
                .is_none()
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        supports_consent.store(true, Ordering::SeqCst);
        let (id, prepare) = registry.begin();
        prepare.unwrap().prepare(vec![window.clone()]);
        registry
            .start(&id, &[window.id.clone()], true)
            .unwrap()
            .unwrap()
            .run();
        assert_eq!(
            registry.report(&id).unwrap().phase,
            TerminalUpgradePhase::Complete
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert!(
            registry
                .start(&id, &[window.id.clone()], true)
                .unwrap()
                .is_none()
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        fail_update.store(true, Ordering::SeqCst);
        let (id, prepare) = registry.begin();
        prepare.unwrap().prepare(vec![window.clone()]);
        registry
            .start(&id, &[window.id.clone()], true)
            .unwrap()
            .unwrap()
            .run();
        let report = registry.report(&id).unwrap();
        assert_eq!(report.phase, TerminalUpgradePhase::Failed);
        assert_eq!(report.windows[0].status, "failed");
        assert_eq!(
            report.message,
            "Terminal update failed: fixture recovery build could not be preserved"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 3);
        assert!(registry.start(&id, &[window.id], true).is_err());
        assert_eq!(requests.load(Ordering::SeqCst), 3);

        // Only the terminal is on this bus, not the lifecycle backend. A bulk
        // request must not launch a helper (and error dialog) for every window.
        let (rows, targets) = inspect(&[TrackedWindow {
            id: "first".into(),
            title: "Terminal".into(),
            class: "xfce4-terminal".into(),
            pid: std::process::id() as i32,
            ..Default::default()
        }])
        .unwrap();
        let mut second = targets[0].clone();
        second.id = "second".into();
        let mut second_row = rows[0].clone();
        second_row.window_id = second.id.clone();
        let job = Arc::new(Mutex::new(Job {
            created: Instant::now(),
            report: TerminalUpgradeReport {
                phase: TerminalUpgradePhase::Running,
                windows: vec![rows[0].clone(), second_row],
                ..Default::default()
            },
            targets: vec![],
        }));
        UpgradeWork {
            job: job.clone(),
            targets: vec![targets[0].clone(), second],
        }
        .run();
        let job = job.lock().unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 3);
        assert!(
            job.report
                .windows
                .iter()
                .all(|row| row.status == "not_started")
        );
        assert!(job.report.message.contains("0 failed"));
        assert!(job.report.message.contains("2 not started"));
    }

    #[test]
    fn unhashed_previews_keep_the_legacy_report_key_empty_for_older_clients() {
        let preview = serde_json::json!({
            "window_id": "exact-window", "title": "private fixture", "tabs": [],
            "eligible": true, "recommended": true, "preserves_processes": false,
            "executable": "/fixture/xfce4-terminal", "build_id": null,
            "status": "ready", "message": "Metadata-only preview"
        });
        let row: TerminalUpgradeWindow = serde_json::from_value(preview).unwrap();
        assert!(row.sha256.is_empty());
        let report = serde_json::to_value(row).unwrap();
        assert_eq!(report["sha256"], "");
    }

    #[test]
    fn final_report_counts_only_selected_results_and_never_calls_a_failure_complete() {
        for statuses in [
            vec!["restarted", "restarted"],
            vec!["restarted", "failed"],
            vec!["failed", "failed"],
            vec!["pending", "restarted"],
        ] {
            let windows: Vec<_> = statuses
                .iter()
                .enumerate()
                .map(|(i, status)| TerminalUpgradeWindow {
                    window_id: i.to_string(),
                    terminal_window_uuid: String::new(),
                    owner_pid: 0,
                    title: "private fixture".into(),
                    tabs: vec![],
                    eligible: true,
                    recommended: true,
                    preserves_processes: false,
                    executable: String::new(),
                    build_id: None,
                    sha256: String::new(),
                    status: (*status).into(),
                    message: "fixture per-window result".into(),
                })
                .collect();
            let targets: Vec<_> = windows
                .iter()
                .map(|row| Target {
                    id: row.window_id.clone(),
                    owner: String::new(),
                    uuid: String::new(),
                    external: None,
                    external_job: String::new(),
                    parallel: None,
                })
                .collect();
            let job = Arc::new(Mutex::new(Job {
                created: Instant::now(),
                report: TerminalUpgradeReport {
                    phase: TerminalUpgradePhase::Running,
                    windows,
                    ..Default::default()
                },
                targets: vec![],
            }));
            let mut unselected = job.lock().unwrap().report.windows[0].clone();
            unselected.window_id = "not-selected".into();
            unselected.status = "failed".into();
            job.lock().unwrap().report.windows.push(unselected);
            let work = UpgradeWork {
                job: job.clone(),
                targets,
            };
            work.finish();
            let report = job.lock().unwrap().report.clone();
            let updated = statuses
                .iter()
                .filter(|status| **status == "restarted")
                .count();
            assert_eq!(
                report.phase,
                if updated == 2 {
                    TerminalUpgradePhase::Complete
                } else {
                    TerminalUpgradePhase::Failed
                }
            );
            assert!(report.message.starts_with(&format!(
                "Updated {updated} of 2 selected terminal windows; {} failed.",
                2 - updated
            )));
        }
    }
    #[test]
    fn delegated_update_service_is_bounded_and_cannot_target_an_arbitrary_bus_name() {
        assert!(valid_service(
            "org.xfce.Terminal5.Update.i21e67a7a_6f26_47c4_9b4b_fb6e3e7776c3"
        ));
        for name in [
            "org.kde.KWin",
            "org.xfce.Terminal5",
            "org.xfce.Terminal5.Update.i",
            "org.xfce.Terminal5.Update.i../../tmp",
        ] {
            assert!(!valid_service(name));
        }
    }
    #[test]
    fn delegated_previews_are_bounded_single_use_and_require_confirmation() {
        let mut registry = UpgradeRegistry::default();
        let (id, pending) = registry.begin();
        assert!(pending.is_some());
        assert_eq!(registry.begin().0, id);
        assert!(registry.start(&id, &["unknown".into()], false).is_err());
        drop(pending);
        assert_eq!(
            registry.report(&id).unwrap().phase,
            TerminalUpgradePhase::Failed
        );
        for _ in 0..32 {
            let (_, pending) = registry.begin();
            drop(pending);
        }
        assert_eq!(registry.jobs.len(), MAX_JOBS);
    }
}
