use std::collections::{HashMap, HashSet};
use std::time::Duration;
use zbus::blocking::{Connection, Proxy};

const TERMINAL_DBUS_SERVICE: &str = "org.xfce.Terminal5";
const TERMINAL_DBUS_PATH: &str = "/org/xfce/Terminal";

fn terminal_dbus_string(
    values: &HashMap<String, zbus::zvariant::OwnedValue>,
    key: &str,
) -> Option<String> {
    let value = zbus::zvariant::Value::try_from(values.get(key)?).ok()?;
    value.downcast_ref::<String>().ok()
}

fn terminal_dbus_bool(
    values: &HashMap<String, zbus::zvariant::OwnedValue>,
    key: &str,
) -> Option<bool> {
    let value = zbus::zvariant::Value::try_from(values.get(key)?).ok()?;
    value.downcast_ref::<bool>().ok()
}

fn terminal_dbus_u32(
    values: &HashMap<String, zbus::zvariant::OwnedValue>,
    key: &str,
) -> Option<u32> {
    let value = zbus::zvariant::Value::try_from(values.get(key)?).ok()?;
    value.downcast_ref::<u32>().ok()
}

pub fn parse_terminal_dbus_records(
    records: Vec<HashMap<String, zbus::zvariant::OwnedValue>>,
) -> Vec<TerminalDbusRecord> {
    records
        .into_iter()
        .filter_map(|values| {
            let tab_uuid = terminal_dbus_string(&values, "tab_uuid")?;
            if tab_uuid.is_empty() {
                return None;
            }

            Some(TerminalDbusRecord {
                terminal_pid: 0,
                window_uuid: terminal_dbus_string(&values, "window_uuid").unwrap_or_default(),
                tab_uuid,
                active: terminal_dbus_bool(&values, "active").unwrap_or(false),
                window_title: terminal_dbus_string(&values, "window_title").unwrap_or_default(),
                working_directory: terminal_dbus_string(&values, "working_directory")
                    .unwrap_or_default(),
                child_pid: terminal_dbus_u32(&values, "child_pid").unwrap_or(0),
                foreground_pid: terminal_dbus_u32(&values, "foreground_pid").unwrap_or(0),
                foreground_pgid: terminal_dbus_u32(&values, "foreground_pgid").unwrap_or(0),
                pty: terminal_dbus_string(&values, "pty").unwrap_or_default(),
            })
        })
        .collect()
}

pub fn fetch_terminal_dbus_records() -> Result<Vec<TerminalDbusRecord>, String> {
    Ok(discover(&connect()?, None)?
        .into_iter()
        .map(|(_, record)| record)
        .collect())
}

fn connect() -> Result<Connection, String> {
    zbus::blocking::connection::Builder::session()
        .map_err(|err| format!("Could not connect to the session D-Bus: {err}"))?
        .method_timeout(Duration::from_secs(3))
        .build()
        .map_err(|err| format!("Could not connect to the session D-Bus: {err}"))
}

fn terminal_proxy<'a>(connection: &Connection, owner: &'a str) -> zbus::Result<Proxy<'a>> {
    Proxy::new(connection, owner, TERMINAL_DBUS_PATH, TERMINAL_DBUS_SERVICE)
}

fn discover(
    connection: &Connection,
    required_pid: Option<u32>,
) -> Result<Vec<(String, TerminalDbusRecord)>, String> {
    let dbus_proxy = Proxy::new(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .map_err(|err| format!("Could not create the session D-Bus client: {err}"))?;
    let names: Vec<String> = dbus_proxy
        .call("ListNames", &())
        .map_err(|err| format!("Could not enumerate session D-Bus names: {err}"))?;

    let mut records = Vec::new();
    let mut owners = HashSet::new();
    for service in terminal_dbus_service_names(names) {
        let Ok(owner) = dbus_proxy.call::<_, _, String>("GetNameOwner", &(service.as_str(),))
        else {
            continue;
        };
        if !owners.insert(owner.clone()) {
            continue;
        }
        let terminal_pid = dbus_proxy
            .call::<_, _, u32>("GetConnectionUnixProcessID", &(owner.as_str(),))
            .unwrap_or(0);
        if required_pid.is_some_and(|pid| pid != terminal_pid) {
            continue;
        }
        let Ok(proxy) = terminal_proxy(connection, &owner) else {
            continue;
        };
        let Ok(raw_records) = proxy
            .call::<_, _, Vec<HashMap<String, zbus::zvariant::OwnedValue>>>("ListTerminals", &())
        else {
            continue;
        };
        records.extend(
            parse_terminal_dbus_records(raw_records)
                .into_iter()
                .map(|mut record| {
                    record.terminal_pid = terminal_pid;
                    (owner.clone(), record)
                }),
        );
    }
    records.sort_by(|left, right| left.1.tab_uuid.cmp(&right.1.tab_uuid));
    (!records.is_empty())
        .then_some(records)
        .ok_or_else(|| "XFCE4 Terminal's metadata API is unavailable".to_string())
}
pub fn terminal_dbus_service_names(names: Vec<String>) -> Vec<String> {
    let mut services: Vec<_> = names
        .into_iter()
        .filter(|name| {
            name == TERMINAL_DBUS_SERVICE || name.starts_with("org.xfce.Terminal5.Instance.")
        })
        .collect();
    services.sort();
    services.dedup();
    services
}

pub fn unique_titled_tab<'a, T: 'a>(
    candidates: impl IntoIterator<Item = &'a T>,
    record: impl Fn(&T) -> &TerminalDbusRecord,
    raw_title: &str,
    normalize: impl Fn(&str) -> String,
) -> Result<&'a T, &'static str> {
    let wanted = normalize(raw_title);
    let mut matched = candidates.into_iter().filter(|item| {
        let tab = record(item);
        tab.active && !wanted.is_empty() && normalize(&tab.window_title) == wanted
    });
    let tab = matched
        .next()
        .ok_or("No active terminal tab matched this window")?;
    if matched.next().is_some() {
        return Err("Multiple terminal tabs matched this window");
    }
    Ok(tab)
}

pub(crate) fn send_enter(
    pid: i32,
    title: &str,
    normalize: impl Fn(&str) -> String,
) -> Result<(), String> {
    let pid = u32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or("Missing terminal owner PID")?;
    let connection = connect()?;
    let records = discover(&connection, Some(pid))?;
    let (owner, tab) = unique_titled_tab(&records, |(_, tab)| tab, title, normalize)?;
    terminal_proxy(&connection, owner)
        .and_then(|proxy| proxy.call("SendEnter", &(tab.tab_uuid.as_str(),)))
        .map_err(|error| error.to_string())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalDbusRecord {
    pub terminal_pid: u32,
    pub window_uuid: String,
    pub tab_uuid: String,
    pub active: bool,
    pub window_title: String,
    pub working_directory: String,
    pub child_pid: u32,
    pub foreground_pid: u32,
    pub foreground_pgid: u32,
    pub pty: String,
}
