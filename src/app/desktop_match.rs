use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DesktopMatch<'a> {
    Declared(&'a AppInfo),
    Unique(&'a AppInfo),
    Ambiguous,
    Missing,
}

impl<'a> DesktopMatch<'a> {
    pub(super) fn candidate(self) -> Option<(&'a AppInfo, bool)> {
        match self {
            Self::Declared(app) => Some((app, true)),
            Self::Unique(app) => Some((app, false)),
            Self::Ambiguous | Self::Missing => None,
        }
    }
}

pub(super) fn for_window<'a>(apps: &'a [AppInfo], window: &WindowInfo) -> DesktopMatch<'a> {
    if let Some(name) = window.desktop_file_name.as_deref() {
        let path = Path::new(name);
        let mut entries = apps.iter().filter(|entry| {
            if path.is_absolute() {
                entry.desktop_file_path == path
            } else {
                entry
                    .desktop_file_path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    == Some(name.trim_end_matches(".desktop"))
            }
        });
        if let Some(entry) = entries.next() {
            return if entries.next().is_none() {
                DesktopMatch::Declared(entry)
            } else {
                DesktopMatch::Ambiguous
            };
        }
    }

    let class = window.class.trim();
    let keys = [
        Some(class),
        class.rsplit('.').next(),
        window
            .exe_path
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str()),
        window.active_process.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(normalize_app_match_key)
    .filter(|key| !key.is_empty())
    .collect::<Vec<_>>();
    let mut best = None;
    let mut ambiguous = false;
    for app in apps {
        let Some(score) =
            best_app_match_score(&keys, app).map(|score| (score, app.is_settings_module))
        else {
            continue;
        };
        match best {
            Some((previous, _)) if previous < score => {}
            Some((previous, _)) if previous == score => ambiguous = true,
            _ => {
                best = Some((score, app));
                ambiguous = false;
            }
        }
    }
    match (best, ambiguous) {
        (_, true) => DesktopMatch::Ambiguous,
        (Some((_, app)), false) => DesktopMatch::Unique(app),
        (None, false) => DesktopMatch::Missing,
    }
}
