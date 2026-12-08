use super::*;

#[derive(Default)]
pub(super) struct InstalledApplicationFields<'a> {
    pub(super) development: Option<&'a program_metadata::development::Metadata>,
    pub(super) executable: Option<&'a Path>,
    pub(super) chain: Option<&'a [PathBuf]>,
    pub(super) version: Option<&'a str>,
    pub(super) version_reason: Option<&'a str>,
    pub(super) version_issue: Option<program_metadata::executable::MetadataIssue>,
    pub(super) installed_metadata: Option<&'a program_metadata::interpreted::InstalledVersion>,
    pub(super) build_id: Option<&'a str>,
    pub(super) build_id_reason: Option<&'a str>,
    pub(super) native: Option<bool>,
    pub(super) package_target: bool,
    pub(super) latest_package_version:
        Option<&'a crate::windows::versions::AvailablePackageVersion>,
    pub(super) npm_target: Option<&'a crate::windows::versions::NpmTarget>,
    pub(super) latest_npm_version: Option<&'a str>,
    pub(super) uncompiled_changes: Option<&'a str>,
    pub(super) installation: Option<&'a str>,
    pub(super) package: Option<&'a str>,
    pub(super) metadata: Option<&'a crate::windows::versions::ProgsMetadata>,
}

pub(in crate::app) fn info_metadata_label(role: &str, label: &str) -> String {
    if !matches!(role, "Application" | "Runtime") {
        return format!("{role} {label}");
    }
    let mut label = if label == "installation" {
        "Type"
    } else {
        label
    }
    .to_owned();
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    label
}

pub(super) fn installation_type_value(value: &str) -> String {
    crate::popups::installation_badge(value)
        .unwrap_or(value)
        .to_owned()
}

pub(super) fn package_fields_applicable(
    installation: Option<&str>,
    metadata: Option<&crate::windows::versions::ProgsMetadata>,
) -> bool {
    ![
        installation,
        metadata.and_then(|metadata| metadata.package_type.as_deref()),
    ]
    .into_iter()
    .flatten()
    .filter_map(crate::popups::installation_badge)
    .any(|badge| matches!(badge, "FRK" | "DEV" | "CLO" | "OPT" | "USC" | "UBI"))
}

pub(super) fn uncompiled_changes_applicable(fields: &InstalledApplicationFields<'_>) -> bool {
    if fields.native == Some(false)
        || fields.uncompiled_changes.is_some_and(|value| {
            program_metadata::build_status::display_uncompiled_changes(value) == "-"
        })
    {
        return false;
    }
    !system_package_installation(fields)
}

pub(super) fn system_package_installation(fields: &InstalledApplicationFields<'_>) -> bool {
    let package_managed = fields
        .package
        .is_some_and(|package| !package.trim().is_empty())
        || [
            fields.installation,
            fields
                .metadata
                .and_then(|metadata| metadata.package_type.as_deref()),
        ]
        .into_iter()
        .flatten()
        .filter_map(crate::popups::installation_badge)
        .any(|badge| {
            matches!(
                badge,
                "PEP"
                    | "PET"
                    | "PEL"
                    | "PSP"
                    | "PPT"
                    | "PDP"
                    | "PDT"
                    | "PDL"
                    | "POP"
                    | "AEP"
                    | "ASP"
                    | "AET"
                    | "AEL"
                    | "APT"
                    | "ADP"
                    | "ADT"
                    | "ADL"
                    | "AOP"
            )
        });
    package_managed && package_fields_applicable(fields.installation, fields.metadata)
}

pub(super) fn build_system_applicable(fields: &InstalledApplicationFields<'_>) -> bool {
    fields
        .development
        .is_some_and(program_metadata::development::Metadata::is_source_checkout)
        || crate::windows::versions::development_source_managed(
            fields.installation,
            fields.metadata,
        )
        || (!system_package_installation(fields)
            && fields
                .development
                .is_some_and(|metadata| !metadata.build_system.is_empty()))
}

pub(super) fn metadata_issue_value(reason: &str) -> String {
    if ["Not embedded", "Not applicable", "Unavailable", "Unknown"]
        .iter()
        .any(|prefix| reason.starts_with(prefix))
    {
        reason.to_owned()
    } else {
        format!("Unavailable ({reason})")
    }
}

pub(super) const VERSION_FIELD_LABEL: &str = "Executable Version (ELF build ID)";
pub(super) const LATEST_VERSION_FIELD_LABEL: &str = "Latest version on disk (ELF build ID)";

pub(super) fn combine_version_build_id_rows(
    rows: &mut Vec<InfoPopupRow>,
    role: &str,
    latest: bool,
) {
    let (version_label, build_label, combined_label) = if latest {
        (
            "latest version (on disk)",
            "latest ELF build ID (on disk)",
            LATEST_VERSION_FIELD_LABEL,
        )
    } else {
        ("version", "ELF build ID", VERSION_FIELD_LABEL)
    };
    let version_label = info_metadata_label(role, version_label);
    let build_label = info_metadata_label(role, build_label);
    if !rows.iter().any(|row| row.label == version_label) {
        return;
    }
    let Some(index) = rows.iter().position(|row| row.label == build_label) else {
        return;
    };
    let build = rows.remove(index);
    let version = rows
        .iter_mut()
        .find(|row| row.label == version_label)
        .unwrap();
    version.label = info_metadata_label(role, combined_label);
    let build_value = if build.value.trim().is_empty() {
        "Unavailable"
    } else {
        &build.value
    };
    let same_failure = version.value == build_value
        && (version.value == "Loading..." || version.value.starts_with("Unavailable"));
    if !same_failure {
        version.value = format!("{} ({build_value})", version.value);
    }
    version.binary_is_current = build.binary_is_current;
}

pub(super) fn installed_application_rows(
    role: &str,
    fields: InstalledApplicationFields<'_>,
    pending: bool,
) -> Vec<InfoPopupRow> {
    let chain = fields.chain.filter(|chain| !chain.is_empty()).map(|chain| {
        let text = chain
            .iter()
            .map(|path| path.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" -> ");
        if fields.executable.is_some() {
            text
        } else {
            format!("{text} (unresolved)")
        }
    });
    let package =
        latest_package_version_field(fields.latest_package_version, fields.package_target);
    let npm = latest_npm_version_field(fields.latest_npm_version, fields.npm_target);
    let package_applicable = package_fields_applicable(fields.installation, fields.metadata);
    let owning_package = fields
        .package
        .filter(|package| !package.trim().is_empty())
        .filter(|_| package_applicable)
        .map(|package| {
            match fields
                .metadata
                .and_then(|metadata| metadata.package_type.as_deref())
                .and_then(crate::popups::installation_badge)
            {
                Some(badge) => format!("{package} [{badge}]"),
                None => package.to_owned(),
            }
        });
    let root_package = owning_package.as_ref().map(|_| {
        (
            "root package",
            Some(
                fields
                    .metadata
                    .and_then(|metadata| metadata.root_packages.clone())
                    .unwrap_or_else(|| {
                        "Unknown (package dependency/history metadata unavailable)".into()
                    }),
            ),
        )
    });
    let source_checkout = fields
        .development
        .is_some_and(program_metadata::development::Metadata::is_source_checkout)
        || crate::windows::versions::development_source_managed(
            fields.installation,
            fields.metadata,
        );
    let development = fields
        .development
        .filter(|metadata| !source_checkout || metadata.is_source_checkout());
    let show_uncompiled_changes = uncompiled_changes_applicable(&fields);
    let show_build_system = build_system_applicable(&fields);
    let language_label = if source_checkout {
        "application languages (source checkout)"
    } else {
        "application languages (on disk)"
    };
    let build_label = if source_checkout {
        "build system (source checkout)"
    } else {
        "build system (on disk)"
    };
    let mut rows = [
        (
            "installation",
            fields.installation.map(installation_type_value),
        ),
        (
            "capabilities",
            fields
                .metadata
                .and_then(|metadata| metadata.capabilities.clone()),
        ),
        (
            "description",
            fields
                .metadata
                .and_then(|metadata| metadata.description.clone()),
        ),
        (
            language_label,
            development.map(development_languages_display),
        ),
        (
            build_label,
            development.map(program_metadata::development::Metadata::build_system_display),
        ),
        (
            "uncompiled changes",
            fields
                .uncompiled_changes
                .map(program_metadata::build_status::display_uncompiled_changes)
                .map(str::to_owned),
        ),
    ]
    .into_iter()
    .filter(|(label, _)| {
        (*label != "uncompiled changes" || show_uncompiled_changes)
            && (*label != build_label || show_build_system)
    })
    .chain([
        (
            "latest version (on disk)",
            fields
                .version
                .map(|version| match fields.installed_metadata {
                    Some(metadata) => format!(
                        "{version} ({}; installed metadata, not a running-version receipt)",
                        metadata.kind
                    ),
                    None => version.to_owned(),
                })
                .or_else(|| {
                    (fields.version_reason.is_some() || fields.package.is_some()).then(|| {
                        program_metadata::version_display::VersionDisplay::executable(
                            None,
                            fields.version_issue,
                            fields.version_reason,
                            fields.package,
                            program_metadata::version_display::VersionScope::OnDisk,
                        )
                        .text
                    })
                }),
        ),
        (
            "latest ELF build ID (on disk)",
            if fields.native == Some(false) {
                Some("Not applicable (interpreted application entry point)".into())
            } else {
                fields
                    .build_id
                    .map(str::to_owned)
                    .or_else(|| fields.build_id_reason.map(metadata_issue_value))
            },
        ),
    ])
    .chain(
        (owning_package.is_some() || (pending && package_applicable))
            .then_some(("package", owning_package)),
    )
    .chain(package.map(|(label, value)| (label, Some(value))))
    .chain(npm.map(|(label, value)| (label, Some(value))))
    .chain(root_package)
    .chain([("Launch chain", chain)])
    .map(|(label, value)| InfoPopupRow {
        label: info_metadata_label(role, label),
        scope: InfoFieldScope::Installation,
        value: value.unwrap_or_else(|| {
            if pending {
                "Loading..."
            } else if label == "package" {
                "-"
            } else if matches!(
                label,
                "application languages (on disk)"
                    | "build system (on disk)"
                    | "application languages (source checkout)"
                    | "build system (source checkout)"
            ) {
                "Unknown"
            } else {
                "Unavailable"
            }
            .into()
        }),
        separator_before: false,
        binary_is_current: None,
    })
    .collect();
    combine_version_build_id_rows(&mut rows, role, true);
    rows
}

pub(super) fn desktop_file_value(
    path: Option<&Path>,
    exists: Option<bool>,
    pending: bool,
) -> String {
    let Some(path) = path.filter(|path| !path.as_os_str().is_empty()) else {
        return "None".into();
    };
    let path = path.to_string_lossy();
    match exists {
        Some(true) => path.into_owned(),
        Some(false) => format!("{path} (missing)"),
        None if pending => format!("{path} (checking...)"),
        None => format!("{path} (existence unknown)"),
    }
}

pub(super) fn desktop_entry_rows(
    entry: Option<&AppInfo>,
    exists: Option<bool>,
    pending: bool,
    fallback_icon: Option<&Path>,
) -> Vec<InfoPopupRow> {
    let pending_entry = entry.is_none() && pending;
    let entry = entry.filter(|entry| !entry.desktop_file_path.as_os_str().is_empty());
    let fallback_icon = fallback_icon.filter(|_| entry.is_some() || pending_entry);
    [
        (
            "Desktop file",
            desktop_file_value(
                entry.map(|entry| entry.desktop_file_path.as_path()),
                exists,
                pending,
            ),
        ),
        (
            "Icon path",
            entry
                .and_then(|entry| entry.icon_path.as_deref())
                .or(fallback_icon)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "-".into()),
        ),
        (
            "Name",
            entry
                .map(|entry| entry.name.clone())
                .unwrap_or_else(|| "-".into()),
        ),
        (
            "Comment",
            entry
                .and_then(|entry| entry.comment.clone())
                .unwrap_or_else(|| "-".into()),
        ),
    ]
    .into_iter()
    .filter(|(label, _)| *label == "Desktop file" || entry.is_some())
    .map(|(label, value)| InfoPopupRow {
        label: label.into(),
        scope: InfoFieldScope::Installation,
        value: if pending_entry && label != "Icon path" {
            "Loading...".into()
        } else {
            value
        },
        separator_before: false,
        binary_is_current: None,
    })
    .collect()
}

pub(super) fn append_desktop_entry_rows(
    rows: &mut Vec<InfoPopupRow>,
    desktop_rows: Vec<InfoPopupRow>,
) {
    for row in desktop_rows {
        let index = match row.label.as_str() {
            "Name" => rows.iter().position(|row| {
                matches!(row.label.as_str(), "Type" | "Description" | "Capabilities")
            }),
            "Comment" => rows
                .iter()
                .position(|row| row.label == "Capabilities")
                .or_else(|| rows.iter().position(|row| row.label == "Type"))
                .map(|index| index + 1)
                .or_else(|| {
                    rows.iter().position(|row| {
                        matches!(row.label.as_str(), "Description" | "Capabilities")
                    })
                }),
            _ => None,
        };
        rows.insert(index.unwrap_or(rows.len()), row);
    }
}

pub(super) fn application_info_rows(state: &AppInfoPopup) -> Vec<InfoPopupRow> {
    let details = state.metadata.as_ref();
    let mut rows = installed_application_rows(
        "Application",
        InstalledApplicationFields {
            development: details.and_then(|info| info.development.as_ref()),
            executable: details.and_then(|info| info.executable.as_deref()),
            chain: details.map(|info| info.chain.as_slice()),
            version: details.and_then(|info| info.version.as_deref()),
            version_reason: details.and_then(|info| info.version_reason.as_deref()),
            version_issue: details.and_then(|info| info.version_issue),
            installed_metadata: details.and_then(|info| info.installed_metadata.as_ref()),
            build_id: details.and_then(|info| info.build_id.as_deref()),
            build_id_reason: details.and_then(|info| info.build_id_reason.as_deref()),
            native: details.and_then(|info| info.native),
            package_target: details.is_some_and(|info| info.package_target.is_some()),
            latest_package_version: details.and_then(|info| info.latest_package_version.as_ref()),
            npm_target: details.and_then(|info| info.npm_target.as_ref()),
            latest_npm_version: details.and_then(|info| info.latest_npm_version.as_deref()),
            uncompiled_changes: details.and_then(|info| info.uncompiled_changes.as_deref()),
            installation: details.and_then(|info| info.installation.as_deref()),
            package: details.and_then(|info| info.package.as_deref()),
            metadata: details.map(|info| &info.metadata),
        },
        details.is_none(),
    );
    append_desktop_entry_rows(
        &mut rows,
        desktop_entry_rows(
            Some(&state.app),
            details.and_then(|info| info.desktop_exists),
            details.is_none(),
            None,
        ),
    );
    desktop_files::append(
        &mut rows,
        Some(&state.app.desktop_file_path),
        details.and_then(|info| info.desktop_files.as_ref()),
    );
    rows
}
