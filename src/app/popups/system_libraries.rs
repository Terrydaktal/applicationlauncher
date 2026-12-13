use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui;

use crate::models::{InfoFieldScope, InfoMetadataSection, InfoPopupRow, ProcessIdentity};
use crate::popups::process_info_section_is_open;

const MAP_LIMIT: u64 = 2 * 1024 * 1024;
const DISPLAY_LIMIT: usize = 32;

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Mapping {
    path: PathBuf,
    major: u64,
    minor: u64,
    inode: u64,
}

fn system_mapping(mut line: &str) -> Option<Mapping> {
    let mut field = || {
        let (value, rest) = line.split_once(' ')?;
        line = rest.trim_start_matches(' ');
        Some(value)
    };
    field()?; // Address range.
    if !field()?.contains('x') {
        return None;
    }
    field()?; // File offset.
    let (major, minor) = field()?.split_once(':')?;
    let inode = field()?.parse().ok()?;
    let path = Path::new(line.strip_suffix(" (deleted)").unwrap_or(line));
    if inode == 0
        || ![
            "/usr/lib",
            "/usr/lib32",
            "/usr/lib64",
            "/lib",
            "/lib32",
            "/lib64",
        ]
        .iter()
        .any(|root| path.starts_with(root))
        || path
            .components()
            .any(|part| part.as_os_str() == "xfce4-terminal")
    {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if !name.ends_with(".so") && !name.contains(".so.") {
        return None;
    }
    Some(Mapping {
        path: path.into(),
        major: u64::from_str_radix(major, 16).ok()?,
        minor: u64::from_str_radix(minor, 16).ok()?,
        inode,
    })
}

fn same_process(directory: &Path, owner: ProcessIdentity) -> bool {
    fs::metadata(directory).is_ok_and(|info| info.uid() == unsafe { libc::geteuid() })
        && fs::read_to_string(directory.join("stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(") ")?
                    .1
                    .split_whitespace()
                    .nth(19)?
                    .parse::<u64>()
                    .ok()
            })
            == Some(owner.start_ticks)
}

#[derive(Default)]
struct Report {
    checked: usize,
    unreadable: usize,
    changes: Vec<(PathBuf, &'static str)>,
}

fn inspect(owner: ProcessIdentity) -> Result<Report, String> {
    let directory = PathBuf::from(format!("/proc/{}", owner.pid));
    if !same_process(&directory, owner) {
        return Err("The selected terminal process changed or exited.".into());
    }
    let mut maps = Vec::new();
    File::open(directory.join("maps"))
        .and_then(|file| file.take(MAP_LIMIT + 1).read_to_end(&mut maps))
        .map_err(|error| format!("Could not read the terminal's library mappings: {error}"))?;
    if maps.len() as u64 > MAP_LIMIT {
        return Err("The terminal's memory map exceeds the inspection limit.".into());
    }
    let entries: BTreeSet<_> = String::from_utf8_lossy(&maps)
        .lines()
        .filter_map(system_mapping)
        .collect();
    let mut report = Report::default();
    for entry in entries {
        match fs::metadata(&entry.path) {
            Ok(info) => {
                report.checked += 1;
                if (
                    u64::from(libc::major(info.dev())),
                    u64::from(libc::minor(info.dev())),
                    info.ino(),
                ) != (entry.major, entry.minor, entry.inode)
                {
                    report.changes.push((entry.path, "Replaced on disk"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                report.checked += 1;
                report
                    .changes
                    .push((entry.path, "No longer present on disk"));
            }
            Err(_) => report.unreadable += 1,
        }
    }
    if !same_process(&directory, owner) {
        return Err("The terminal process changed during inspection.".into());
    }
    Ok(report)
}

type ResultCell = Arc<Mutex<Option<Result<Report, String>>>>;

fn row(label: &str, value: String) -> InfoPopupRow {
    InfoPopupRow {
        label: label.into(),
        value,
        scope: InfoFieldScope::RunningInstance,
        separator_before: false,
        binary_is_current: None,
    }
}

pub(super) fn section(
    ctx: &egui::Context,
    viewport: egui::ViewportId,
    process_section: egui::Id,
    owner: ProcessIdentity,
) -> InfoMetadataSection {
    let id = process_section.with("system-library-replacements");
    let mut rows = Vec::new();
    let cell = ctx.data_mut(|data| data.get_temp::<ResultCell>(id));
    if process_info_section_is_open(ctx, id, false) {
        let cell = cell.unwrap_or_else(|| {
            let cell: ResultCell = Arc::new(Mutex::new(None));
            let destination = cell.clone();
            let repaint = ctx.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("system-library-info".into())
                .spawn(move || {
                    *destination.lock().unwrap() = Some(inspect(owner));
                    repaint.request_repaint_of(viewport);
                })
            {
                *cell.lock().unwrap() = Some(Err(error.to_string()));
            }
            ctx.data_mut(|data| data.insert_temp(id, cell.clone()));
            cell
        });
        match cell.lock().unwrap().as_ref() {
            None => rows.push(row("Status", "Checking loaded system libraries...".into())),
            Some(Err(error)) => rows.push(row("Status", error.clone())),
            Some(Ok(report)) => {
                rows.push(row(
                    "Checked",
                    format!("{} system libraries", report.checked),
                ));
                if report.unreadable != 0 {
                    rows.push(row("Unavailable", format!("{} paths", report.unreadable)));
                }
                if report.changes.is_empty() {
                    rows.push(row(
                        "Status",
                        "No replaced system libraries detected.".into(),
                    ));
                } else {
                    rows.push(row(
                        "Status",
                        format!(
                            "{} replaced or removed. Restarting may pick up newer dependencies.",
                            report.changes.len()
                        ),
                    ));
                    rows.extend(
                        report
                            .changes
                            .iter()
                            .take(DISPLAY_LIMIT)
                            .map(|(path, status)| row(status, path.display().to_string())),
                    );
                }
            }
        }
    } else if cell.is_some() {
        ctx.data_mut(|data| data.remove::<ResultCell>(id));
    }
    InfoMetadataSection {
        id,
        header: "Check system libraries".into(),
        header_scope: None,
        field_header: None,
        binary_is_current: None,
        default_open: false,
        rows,
        children: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_only_loaded_system_library_files_and_keeps_old_inode() {
        let line = "72000-73000 r-xp 00001000 fd:0f 123   /usr/lib/libgtk.so.3 (deleted)";
        assert_eq!(
            system_mapping(line),
            Some(Mapping {
                path: "/usr/lib/libgtk.so.3".into(),
                major: 253,
                minor: 15,
                inode: 123,
            })
        );
        for unavailable in [
            line.replace("r-xp", "rw-p"),
            line.replace(
                "/usr/lib/libgtk.so.3",
                "/usr/lib/xfce4-terminal/libvte.so.0",
            ),
            line.replace("/usr/lib/libgtk.so.3", "/home/user/libgtk.so.3"),
            line.replace("/usr/lib/libgtk.so.3", "/usr/libexec/worker"),
            line.replace("/usr/lib/libgtk.so.3", "[vdso]"),
        ] {
            assert_eq!(system_mapping(&unavailable), None);
        }
    }
}
