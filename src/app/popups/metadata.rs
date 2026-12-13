use super::*;

pub(super) fn latest_npm_version_field(
    latest_version: Option<&str>,
    target: Option<&crate::windows::versions::NpmTarget>,
) -> Option<(&'static str, String)> {
    target.map(|target| {
        (
            "latest package version (npm)",
            latest_version
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Checking npm registry for {}...", target.name)),
        )
    })
}

pub(super) fn latest_package_version_field(
    latest_package_version: Option<&crate::windows::versions::AvailablePackageVersion>,
    has_package_target: bool,
) -> Option<(&'static str, String)> {
    has_package_target.then(|| {
        (
            latest_package_version.map_or("latest version (Pacman/AUR)", |version| {
                match version.source {
                    program_metadata::package::PackageVersionSource::Pacman => {
                        "latest package (in last Pacman sync)"
                    }
                    _ => version.field_label(),
                }
            }),
            latest_package_version
                .map(|version| version.display())
                .unwrap_or_else(|| "Checking available package version...".into()),
        )
    })
}

pub(super) fn development_languages_display(
    metadata: &program_metadata::development::Metadata,
) -> String {
    // Primary application attribution remains distinct from secondary component
    // evidence, without a separate empty-results row or stronger source claims.
    let application = metadata.application_languages_display();
    let grouped_entry = metadata.source_languages.is_empty()
        && metadata.application_languages.is_empty()
        && metadata.binary_languages.iter().any(|evidence| {
            evidence.kind == program_metadata::development::LanguageEvidenceKind::ScriptDeclaration
        });
    let application = development_language_roles(&application, "primary", grouped_entry);
    if metadata.is_source_checkout() {
        return application;
    }
    let components = metadata.component_languages_display();
    if components == "None detected" {
        application
    } else {
        format!(
            "{application} · {}",
            development_language_roles(&components, "secondary", true)
        )
    }
}

pub(super) fn development_language_roles(display: &str, role: &str, grouped: bool) -> String {
    // Shared component and declared-entry displays have one group qualifier;
    // application ownership instead carries confidence on individual languages.
    let (names, group_qualifier) = if grouped {
        development_language_qualifier(display)
    } else {
        (display, None)
    };
    let mut depth = 0usize;
    names
        .split(|character| match character {
            '(' => {
                depth += 1;
                false
            }
            ')' => {
                depth = depth.saturating_sub(1);
                false
            }
            ',' => depth == 0,
            _ => false,
        })
        .map(str::trim)
        .map(|item| {
            let (language, qualifier) = if group_qualifier.is_some() {
                (item, group_qualifier)
            } else {
                development_language_qualifier(item)
            };
            match qualifier {
                Some(qualifier) => {
                    let separator = if language == "Unknown" { ";" } else { "," };
                    format!("{language} ({role}{separator} {qualifier})")
                }
                None => format!("{language} ({role})"),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn development_language_qualifier(display: &str) -> (&str, Option<&str>) {
    if let Some((language, tail)) = display.split_once(" (")
        && let Some(qualifier) = tail.strip_suffix(')')
    {
        (language, Some(qualifier))
    } else {
        (display, None)
    }
}

pub(super) fn development_rows(
    role: &str,
    metadata: Option<&program_metadata::development::Metadata>,
    scope: InfoFieldScope,
    artifact: &str,
    pending: bool,
    unavailable: Option<&str>,
) -> Vec<InfoPopupRow> {
    // These shared formatters consume snapshots only. Never inspect source
    // paths, build directories or descriptor guards from the paint/copy path.
    let source_checkout = artifact == "source checkout"
        || metadata.is_some_and(program_metadata::development::Metadata::is_source_checkout);
    let metadata = metadata.filter(|metadata| !source_checkout || metadata.is_source_checkout());
    let artifact = if source_checkout {
        "source checkout"
    } else {
        artifact
    };
    let scope = if source_checkout {
        InfoFieldScope::Installation
    } else {
        scope
    };
    let unavailable = if source_checkout { None } else { unavailable };
    let languages = metadata
        .map(development_languages_display)
        .unwrap_or_else(|| "Unknown".into());
    let unknown = program_metadata::development::Metadata::default();
    let metadata = metadata.unwrap_or(&unknown);
    [
        ("application languages", languages),
        ("build system", metadata.build_system_display()),
    ]
    .into_iter()
    .map(|(label, value)| InfoPopupRow {
        label: info_metadata_label(role, &format!("{label} ({artifact})")),
        scope,
        value: if let Some(reason) = unavailable {
            format!("Unknown ({reason})")
        } else if pending {
            "Loading...".into()
        } else {
            value
        },
        separator_before: false,
        binary_is_current: None,
    })
    .collect()
}

pub(super) fn hosted_development_rows(
    role: &str,
    version: &crate::windows::versions::ProcessVersion,
) -> Vec<InfoPopupRow> {
    let retained = version
        .script_application
        .as_ref()
        .is_some_and(|script| script.descriptor.is_some());
    let source_checkout = crate::windows::versions::development_source_managed(
        version.application_installation.as_deref(),
        Some(&version.application_progs_metadata),
    ) || version
        .application_development
        .as_ref()
        .is_some_and(program_metadata::development::Metadata::is_source_checkout);
    let artifact = if source_checkout {
        "source checkout"
    } else if retained {
        "retained script"
    } else {
        "on disk"
    };
    let show_build_system = build_system_applicable(&InstalledApplicationFields {
        development: version.application_development.as_ref(),
        installation: version.application_installation.as_deref(),
        package: version
            .application_package_target
            .as_ref()
            .filter(|target| !target.inferred)
            .map(|target| target.name.as_str()),
        metadata: Some(&version.application_progs_metadata),
        ..Default::default()
    });
    let mut rows = development_rows(
        role,
        version.application_development.as_ref(),
        if retained {
            InfoFieldScope::InstanceContext
        } else {
            InfoFieldScope::Installation
        },
        artifact,
        false,
        version.running_unavailable,
    );
    if !show_build_system {
        let label = info_metadata_label(role, &format!("build system ({artifact})"));
        rows.retain(|row| row.label != label);
    }
    rows
}

pub(in crate::app) fn process_version_rows(
    role: &str,
    version: Option<&crate::windows::versions::ProcessVersion>,
    pending: bool,
) -> Vec<InfoPopupRow> {
    let pending = pending || version.is_some_and(|version| version.details_pending);
    let missing_version_display = version
        .filter(|version| {
            version.version.is_none()
                && (version.version_reason.is_some() || version.package.is_some())
        })
        .map(|version| {
            program_metadata::version_display::VersionDisplay::executable(
                None,
                version.version_issue,
                version.version_reason.as_deref(),
                version.package.as_deref(),
                program_metadata::version_display::VersionScope::Running,
            )
        });
    let mut rows: Vec<_> = [
        (
            "version",
            version.and_then(|version| version.version.as_deref()),
        ),
        (
            "ELF build ID",
            version.and_then(|version| version.build_id.as_deref()),
        ),
    ]
    .into_iter()
    .map(|(label, value)| InfoPopupRow {
        label: info_metadata_label(role, label),
        scope: InfoFieldScope::RunningInstance,
        value: value
            .map(|value| {
                if label == "version"
                    && version
                        .and_then(|version| version.application_installed_metadata.as_ref())
                        .is_some_and(|metadata| metadata.kind == "Electron package")
                {
                    format!("{value} (running native engine; loaded application version unknown)")
                } else {
                    value.to_owned()
                }
            })
            .unwrap_or_else(|| {
                if let Some(reason) = version.and_then(|version| version.running_unavailable) {
                    format!("Unavailable ({reason})")
                } else if label == "version"
                    && let Some(display) = &missing_version_display
                {
                    display.text.clone()
                } else if label == "ELF build ID"
                    && let Some(reason) =
                        version.and_then(|version| version.build_id_reason.as_deref())
                {
                    metadata_issue_value(reason)
                } else {
                    if pending { "Loading..." } else { "Unavailable" }.into()
                }
            }),
        separator_before: false,
        binary_is_current: if label == "ELF build ID"
            && value.is_some_and(|value| !value.trim().is_empty())
            && !missing_version_display.as_ref().is_some_and(|display| {
                display.evidence
                    == program_metadata::version_display::DisplayEvidence::InstalledPackage
            }) {
            version
                .filter(|version| version.running_unavailable.is_none())
                .and_then(|version| version.running_latest_binary)
        } else {
            None
        },
    })
    .collect();
    combine_version_build_id_rows(&mut rows, role, false);
    let launch = version.and_then(|version| version.launch.as_ref());
    if let Some(candidate) = version.and_then(|version| version.on_disk_candidate.as_ref()) {
        rows.push(InfoPopupRow {
            label: info_metadata_label(role, "on-disk candidate"),
            scope: InfoFieldScope::Installation,
            value: format!(
                "{} — {}",
                candidate.display(),
                version
                    .and_then(|version| version.on_disk_candidate_reason.as_deref())
                    .unwrap_or("absolute argv[0]; running executable unverified")
            ),
            separator_before: false,
            binary_is_current: None,
        });
    }
    rows.extend(installed_application_rows(
        role,
        InstalledApplicationFields {
            development: version.and_then(|version| version.latest_development.as_ref()),
            executable: launch.and_then(|launch| launch.executable.as_deref()),
            chain: launch.map(|launch| launch.chain.as_slice()),
            version: version.and_then(|version| version.latest_version.as_deref()),
            version_reason: version.and_then(|version| version.latest_version_reason.as_deref()),
            version_issue: version.and_then(|version| version.latest_version_issue),
            installed_metadata: version
                .and_then(|version| version.application_installed_metadata.as_ref()),
            build_id: version.and_then(|version| version.latest_build_id.as_deref()),
            build_id_reason: version.and_then(|version| version.latest_build_id_reason.as_deref()),
            package_target: version.is_some_and(|version| version.package_target.is_some()),
            latest_package_version: version
                .and_then(|version| version.latest_package_version.as_ref()),
            npm_target: version.and_then(|version| version.npm_target.as_ref()),
            latest_npm_version: version.and_then(|version| version.latest_npm_version.as_deref()),
            uncompiled_changes: version.and_then(|version| version.uncompiled_changes.as_deref()),
            installation: version.and_then(|version| version.installation.as_deref()),
            package: version.and_then(|version| version.package.as_deref()),
            metadata: version.map(|version| &version.progs_metadata),
            ..Default::default()
        },
        pending,
    ));
    rows
}

pub(in crate::app) fn application_version_rows(
    role: &str,
    version: Option<&crate::windows::versions::ProcessVersion>,
    pending: bool,
) -> Vec<InfoPopupRow> {
    let pending = pending || version.is_some_and(|version| version.details_pending);
    if let Some(version) = version
        && version.runtime_name == Some("Python")
        && let Some(script) = &version.script_application
    {
        return python_script_rows(role, version, script);
    }
    let Some(runtime) = version.and_then(|version| version.runtime_name) else {
        return process_version_rows(role, version, pending);
    };
    let package_applicable = package_fields_applicable(
        version.and_then(|version| version.application_installation.as_deref()),
        version.map(|version| &version.application_progs_metadata),
    );
    let mut rows = Vec::new();
    let mut installed_rows = Vec::new();
    let mut package_rows = Vec::new();
    let mut launch_rows = Vec::new();
    let row = |label: &str, value: String| InfoPopupRow {
        label: info_metadata_label(role, label),
        scope: if matches!(
            label,
            "runtime" | "interpreter" | "running entry point" | "launch target"
        ) {
            InfoFieldScope::InstanceContext
        } else {
            InfoFieldScope::RunningInstance
        },
        value,
        separator_before: false,
        binary_is_current: None,
    };
    rows.push(if runtime == "Shell" {
        // The runtime family does not establish which shell implementation is
        // running. The hosted process renderer supplies its captured identity.
        row("interpreter", "Unknown".into())
    } else if runtime == "Python" {
        row(
            "interpreter",
            version.map_or("Python", python::interpreter_name).into(),
        )
    } else {
        row("runtime", runtime.into())
    });
    if let Some(application) = version.and_then(|version| version.application.as_ref()) {
        let build = version.and_then(|version| version.application_build.as_ref());
        let package_field = latest_package_version_field(
            version.and_then(|version| version.application_latest_package_version.as_ref()),
            version.is_some_and(|version| version.application_package_target.is_some()),
        );
        rows.push(row(
            "running version",
            build
                .and_then(|build| build.running_version.clone())
                .unwrap_or_else(|| {
                    "Unknown (installed metadata does not prove the loaded version)".to_owned()
                }),
        ));
        if application.package == "@earendil-works/pi-coding-agent" {
            rows.push(row(
                "running entry point",
                build
                    .and_then(|build| build.running_entry.as_ref())
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "Unknown".into()),
            ));
        }
        launch_rows.push(row(
            "Launch chain",
            version
                .and_then(|version| version.application_launch.as_ref())
                .map(|launch| {
                    launch
                        .chain
                        .iter()
                        .map(|path| path.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(" -> ")
                })
                .filter(|chain| !chain.is_empty())
                .unwrap_or_else(|| "Unavailable".into()),
        ));
        installed_rows.push(row(
            "installed version",
            application.installed_version.clone(),
        ));
        if package_applicable && !application.package.trim().is_empty() {
            package_rows.push(row("package", application.package.clone()));
        }
        if let Some((label, value)) = package_field {
            package_rows.push(row(label, value));
        }
        if let Some((label, value)) = latest_npm_version_field(
            version.and_then(|version| version.application_latest_npm_version.as_deref()),
            version.and_then(|version| version.application_npm_target.as_ref()),
        ) {
            package_rows.push(row(label, value));
        }
        if application.package == "@earendil-works/pi-coding-agent" {
            append_pi_build_rows(role, build, &mut rows, &mut installed_rows);
        }
        launch_rows.push(row(
            "installed package manifest",
            application.manifest.display().to_string(),
        ));
    }
    if let Some(application) = version.and_then(|version| version.script_application.as_ref()) {
        let installed = version.and_then(|version| version.application_installed_metadata.as_ref());
        installed_rows.push(row(
            "installed version",
            installed
                .map(|metadata| metadata.version.clone())
                .unwrap_or_else(|| {
                    version
                        .and_then(|version| version.application_metadata_error.as_deref())
                        .map(|reason| format!("Unavailable ({reason})"))
                        .unwrap_or_else(|| {
                            "Unknown (no exact installed application version metadata)".into()
                        })
                }),
        ));
        if let Some(installed) = installed {
            launch_rows.push(row(
                "installed metadata",
                format!(
                    "{} — {}",
                    installed.metadata_path.display(),
                    installed.identification
                ),
            ));
        }
        let package_field = latest_package_version_field(
            version.and_then(|version| version.application_latest_package_version.as_ref()),
            version.is_some_and(|version| version.application_package_target.is_some()),
        );
        for (label, value) in [
            ("kind", application.kind.to_owned()),
            ("launch target", application.target.clone()),
        ] {
            rows.push(row(label, value));
        }
        if application.kind != "Shell script" {
            rows.push(row(
                "running version",
                "Unknown (no application build identity published)".into(),
            ));
        }
        if application.kind.starts_with("Python") {
            rows.push(row(
                "source changes since start",
                "Unknown (no startup source snapshot published)".into(),
            ));
        } else if application.kind != "Shell script" {
            rows.push(row(
                "build status",
                "Unknown (no application build identity published)".into(),
            ));
        }
        launch_rows.push(row(
            "Launch chain",
            version
                .and_then(|version| version.application_launch.as_ref())
                .map(|launch| {
                    launch
                        .chain
                        .iter()
                        .map(|path| path.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(" -> ")
                })
                .filter(|chain| !chain.is_empty())
                .unwrap_or_else(|| "Unavailable".into()),
        ));
        if package_applicable
            && let Some(package) = version
                .and_then(|version| version.application_package_target.as_ref())
                .filter(|package| !package.inferred && !package.name.trim().is_empty())
        {
            package_rows.push(row("package", package.name.clone()));
        }
        if let Some((label, value)) = package_field {
            package_rows.push(row(label, value));
        }
    }
    if let Some(version) = version {
        rows.extend(retained_script_rows(role, version));
    }
    if let Some(installation) =
        version.and_then(|version| version.application_installation.as_ref())
    {
        let mut field = row("installation", installation_type_value(installation));
        field.scope = InfoFieldScope::Installation;
        rows.push(field);
    }
    for (label, value) in [
        (
            "capabilities",
            version.and_then(|version| version.application_progs_metadata.capabilities.clone()),
        ),
        (
            "description",
            version.and_then(|version| version.application_progs_metadata.description.clone()),
        ),
    ] {
        let mut field = row(label, value.unwrap_or_else(|| "Unavailable".into()));
        field.scope = InfoFieldScope::Installation;
        rows.push(field);
    }
    if let Some(version) = version {
        rows.extend(hosted_development_rows(role, version));
    }
    if let Some(index) = package_rows
        .iter()
        .position(|row| row.label == info_metadata_label(role, "package"))
    {
        let mut package = package_rows.remove(index);
        package.scope = InfoFieldScope::Installation;
        rows.push(package);
    }
    installed_rows.extend(package_rows);
    installed_rows.extend(launch_rows);
    rows.extend(installed_rows.into_iter().map(|mut row| {
        row.scope = InfoFieldScope::Installation;
        row
    }));
    rows
}

/// Format already-captured observations only. Inspection, hashing and receipt
/// validation belong to the metadata worker, never the paint/copy path.
pub(super) fn retained_script_rows(
    role: &str,
    version: &crate::windows::versions::ProcessVersion,
) -> Vec<InfoPopupRow> {
    use program_metadata::interpreted::script::ScriptComparison;
    let context = InfoFieldScope::InstanceContext;
    let installation = InfoFieldScope::Installation;
    let row = |scope, label: &str, value: String| InfoPopupRow {
        label: info_metadata_label(role, label),
        scope,
        value,
        separator_before: false,
        binary_is_current: None,
    };
    let mut rows = Vec::new();
    if let Some(reason) = &version.script_details_error {
        rows.push(row(
            context,
            "retained script details",
            metadata_issue_value(reason),
        ));
    }
    let Some(details) = &version.script_details else {
        if rows.is_empty()
            && version
                .script_application
                .as_ref()
                .is_some_and(|script| script.descriptor.is_some())
        {
            rows.push(row(
                context,
                "retained script details",
                "Unknown (retained-script details unavailable)".into(),
            ));
        }
        return rows;
    };
    let seal = |value| match value {
        Some(true) => "Sealed",
        Some(false) => "Not sealed",
        None => "Unavailable (storage does not report seals)",
    };
    for (label, value) in [
        ("script storage", details.storage.clone()),
        (
            "retained script size",
            format!("{} bytes", details.size_bytes),
        ),
        (
            "retained descriptor path",
            details.retained_path.display().to_string(),
        ),
        (
            "retained storage target",
            details.storage_target.display().to_string(),
        ),
        ("write sealing", seal(details.sealed_write).into()),
        ("resize sealing", seal(details.sealed_resize).into()),
    ] {
        rows.push(row(context, label, value));
    }
    let comparison = match details.comparison {
        ScriptComparison::Same => Some(true),
        ScriptComparison::Different => Some(false),
        ScriptComparison::Unknown => None,
    };
    let mut hash = row(
        context,
        "retained SHA-256",
        details
            .sha256
            .clone()
            .unwrap_or_else(|| "Unavailable (hash not captured)".into()),
    );
    if details.sha256.is_some() {
        hash.binary_is_current = comparison;
    }
    rows.push(hash);
    if let Some(candidate) = &details.candidate {
        for (label, value) in [
            ("installed wrapper candidate", candidate.route.display().to_string()),
            ("resolved wrapper candidate", candidate.resolved_path.display().to_string()),
            ("current candidate SHA-256", candidate.sha256.clone().unwrap_or_else(|| "Unavailable (hash not captured)".into())),
            ("candidate association", "Candidate only; not proof of the original launch path, package ownership or application version".into()),
        ] {
            rows.push(row(installation, label, value));
        }
    } else {
        rows.push(row(
            installation,
            "installed wrapper candidate",
            "None identified (original launch path not inferred)".into(),
        ));
    }
    let status = match details.comparison {
        ScriptComparison::Same => {
            "Same (retained bytes match the current candidate; original launch path remains unproven)"
        }
        ScriptComparison::Different => {
            "Different (retained bytes differ from the current candidate; original launch path remains unproven)"
        }
        ScriptComparison::Unknown => "Unknown",
    };
    let mut status = row(
        context,
        "script content comparison",
        details.comparison_reason.as_ref().map_or_else(
            || status.to_owned(),
            |reason| format!("{status} — {reason}"),
        ),
    );
    status.binary_is_current = comparison;
    rows.push(status);
    rows
}

pub(super) fn python_script_rows(
    role: &str,
    version: &crate::windows::versions::ProcessVersion,
    script: &crate::windows::versions::ScriptApplication,
) -> Vec<InfoPopupRow> {
    let row = |scope, label: &str, value: String| InfoPopupRow {
        label: info_metadata_label(role, label),
        scope,
        value,
        separator_before: false,
        binary_is_current: None,
    };
    let context = InfoFieldScope::InstanceContext;
    let installation = InfoFieldScope::Installation;
    let mut rows = vec![row(
        context,
        "interpreter",
        python::interpreter_name(version).into(),
    )];
    if let Some(entry) = &script.entry_point {
        rows.push(row(context, "script path", entry.display().to_string()));
        if Path::new(&script.target) != entry {
            rows.push(row(context, "launch target", script.target.clone()));
        }
    } else if script.descriptor.is_some() {
        rows.push(row(context, "launch target", script.target.clone()));
    }
    rows.extend(retained_script_rows(role, version));
    rows.extend(python::context_rows(role, version));
    if let Some(value) = &version.application_installation {
        rows.push(row(
            installation,
            "installation",
            installation_type_value(value),
        ));
    }
    for (label, value) in [
        (
            "capabilities",
            &version.application_progs_metadata.capabilities,
        ),
        (
            "description",
            &version.application_progs_metadata.description,
        ),
    ] {
        if let Some(value) = value.as_ref().filter(|value| {
            !value.trim().is_empty() && !matches!(value.trim(), "Unavailable" | "-")
        }) {
            rows.push(row(installation, label, value.clone()));
        }
    }
    rows.extend(hosted_development_rows(role, version));
    if let Some(package) = &version.application_package_target
        && !package.inferred
        && !package.name.trim().is_empty()
        && package_fields_applicable(
            version.application_installation.as_deref(),
            Some(&version.application_progs_metadata),
        )
    {
        rows.push(row(installation, "package", package.name.clone()));
    }
    if let Some(metadata) = &version.application_installed_metadata {
        let source_project = metadata.kind == "Python source project";
        let script_entry = metadata.kind == "Stamped script entry";
        rows.push(row(
            installation,
            if script_entry {
                "script entry"
            } else if source_project {
                "project"
            } else {
                "distribution"
            },
            metadata.name.clone(),
        ));
        rows.push(row(
            installation,
            if source_project {
                "version (on disk)"
            } else {
                "installed version"
            },
            metadata.version.clone(),
        ));
        rows.push(row(
            installation,
            "version metadata",
            metadata.metadata_path.display().to_string(),
        ));
    } else if let Some(reason) = &version.application_metadata_error {
        rows.push(row(
            installation,
            "installed version",
            format!("Unavailable ({reason})"),
        ));
    }
    if let Some((label, value)) = latest_package_version_field(
        version.application_latest_package_version.as_ref(),
        version.application_package_target.is_some(),
    ) {
        rows.push(row(installation, label, value));
    }
    if let Some(launch) = &version.application_launch
        && launch.chain.len() > 1
    {
        rows.push(row(
            installation,
            "Launch chain",
            launch
                .chain
                .iter()
                .map(|path| path.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" -> "),
        ));
    }
    rows.extend(python::installation_rows(role, version));
    rows
}

pub(in crate::app) fn process_runtime_name(
    node: &ProcessInfoNode,
    version: Option<&crate::windows::versions::ProcessVersion>,
) -> Option<&'static str> {
    version
        .and_then(|version| version.runtime_name)
        .or_else(|| {
            let name = node
                .executable
                .as_ref()?
                .file_name()?
                .to_str()?
                .trim_end_matches(" (deleted)");
            crate::windows::versions::runtime_name(name)
        })
}

pub(super) fn shell_interpreter_name(
    node: &ProcessInfoNode,
    version: Option<&crate::windows::versions::ProcessVersion>,
) -> Option<&'static str> {
    let version = version?;
    if version.runtime_name != Some("Shell") || version.running_unavailable.is_some() {
        return None;
    }
    match node
        .executable
        .as_ref()?
        .file_name()?
        .to_str()?
        .trim_end_matches(" (deleted)")
    {
        "bash" => Some("Bash"),
        "dash" => Some("Dash"),
        "zsh" => Some("Zsh"),
        "fish" => Some("Fish"),
        "ksh" => Some("Ksh"),
        "mksh" => Some("Mksh"),
        "sh" => Some("sh"),
        _ => None,
    }
}

/// Content equality is independent of interpreter freshness and original launch
/// provenance. Only use the worker's captured comparison, never re-read files
/// while formatting a process or script heading.
pub(in crate::app) fn retained_script_content_is_current(
    version: Option<&crate::windows::versions::ProcessVersion>,
) -> Option<bool> {
    use program_metadata::interpreted::script::ScriptComparison;
    let version = version?;
    if version.running_unavailable.is_some() || version.script_details_error.is_some() {
        return None;
    }
    version.script_application.as_ref()?;
    match version.script_details.as_ref()?.comparison {
        ScriptComparison::Same => Some(true),
        ScriptComparison::Different => Some(false),
        ScriptComparison::Unknown => None,
    }
}

pub(in crate::app) fn hosted_metadata_sections(
    ctx: &egui::Context,
    id: egui::Id,
    node: &ProcessInfoNode,
    version: Option<&crate::windows::versions::ProcessVersion>,
) -> Vec<InfoMetadataSection> {
    let Some(runtime) = process_runtime_name(node, version) else {
        return Vec::new();
    };
    let python = runtime == "Python";
    let shell = runtime == "Shell";
    let script = version.and_then(|version| version.script_application.as_ref());
    let script_field =
        shell || (python && script.is_none_or(|script| script.kind != "Python module"));
    if python && script.is_none() && (version.is_some() || node.script_name.is_none()) {
        return Vec::new();
    }
    let name = version
        .and_then(|version| version.application.as_ref())
        .map(|app| {
            if app.package == "@earendil-works/pi-coding-agent" {
                "Pi"
            } else {
                app.package.rsplit('/').next().unwrap_or(&app.package)
            }
        })
        .or_else(|| {
            version
                .and_then(|version| version.script_application.as_ref())
                .map(|app| app.name.as_str())
        })
        .unwrap_or(if version.is_none() {
            "Loading..."
        } else {
            "Unknown"
        });
    let header = if shell {
        format!("Script  {name}")
    } else if python {
        if let Some(script) = script {
            if script.kind == "Python module" {
                format!("Module name: {}", script.target)
            } else {
                let filename = version
                    .and_then(captured_script_filename)
                    .unwrap_or(&script.name);
                format!("Script  {filename}")
            }
        } else {
            format!("Script  {}", node.script_name.as_deref().unwrap_or(name))
        }
    } else {
        format!("Application  {name}")
    };
    let app_id = id.with("hosted-application");
    let application_rows = if process_info_section_is_open(ctx, app_id, true) && version.is_some() {
        let mut rows = application_version_rows("Application", version, false);
        if shell && let Some(row) = rows.iter_mut().find(|row| row.label == "Interpreter") {
            row.value = shell_interpreter_name(node, version)
                .unwrap_or("Unknown")
                .into();
        }
        let launch = version.and_then(|version| {
            if version.runtime_name.is_some() {
                version.application_launch.as_ref()
            } else {
                version.launch.as_ref()
            }
        });
        if !python
            || launch
                .and_then(|launch| launch.desktop_entry.as_ref())
                .is_some_and(|entry| !entry.desktop_file_path.as_os_str().is_empty())
            || launch
                .and_then(|launch| launch.desktop_files.as_ref())
                .and_then(|result| result.as_ref().ok())
                .is_some_and(|files| !files.is_empty())
        {
            append_desktop_entry_rows(&mut rows, App::process_desktop_rows(launch, false));
        }
        rows
    } else {
        Vec::new()
    };
    let field_header = (script_field || !python).then(|| InfoMetadataFieldHeader {
        value_range: if script_field {
            "Script  ".len()..header.len()
        } else {
            "Application  ".len()..header.len()
        },
        label_scope: InfoFieldScope::InstanceContext,
        after_row: None,
    });
    vec![InfoMetadataSection {
        id: app_id,
        header: header.into(),
        header_scope: (python && !script_field).then_some(InfoFieldScope::InstanceContext),
        field_header,
        binary_is_current: if script_field {
            retained_script_content_is_current(version)
        } else {
            version.and_then(|version| version.process_build_is_current())
        },
        default_open: true,
        rows: application_rows,
        children: if python && process_info_section_is_open(ctx, app_id, true) {
            let mut sections = python::module_sections(ctx, app_id, version);
            sections.extend(python::dependency_sections(ctx, app_id, version));
            sections
        } else {
            Vec::new()
        },
    }]
}

pub(super) fn append_pi_build_rows(
    role: &str,
    build: Option<&crate::windows::versions::PiBuildEvidence>,
    running_rows: &mut Vec<InfoPopupRow>,
    installed_rows: &mut Vec<InfoPopupRow>,
) {
    let empty = crate::windows::versions::PiBuildEvidence::default();
    let build = build.unwrap_or(&empty);
    let valid_hash =
        |hash: &&str| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
    let compare = |running: Option<&str>, latest: Option<&str>| {
        if build.status == crate::windows::versions::PiBuildStatus::Unknown {
            return None;
        }
        let running = running.filter(valid_hash)?;
        let latest = latest.filter(valid_hash)?;
        Some(running.eq_ignore_ascii_case(latest))
    };
    let combine_version = |rows: &mut [InfoPopupRow],
                           label: &str,
                           fork_version: Option<&str>,
                           fingerprint: Option<&str>,
                           current: Option<bool>| {
        let label = info_metadata_label(role, label);
        if let Some(row) = rows.iter_mut().find(|row| row.label == label) {
            row.label = format!("{label} (code fingerprint)");
            row.value = format!(
                "{} ({})",
                fork_version.unwrap_or(&row.value),
                fingerprint.filter(valid_hash).unwrap_or("Unknown")
            );
            row.binary_is_current = current;
        }
    };
    combine_version(
        running_rows,
        "running version",
        build.running_fork_version.as_deref(),
        build.running_sdk.as_deref(),
        compare(build.running_sdk.as_deref(), build.latest_sdk.as_deref()),
    );
    combine_version(
        installed_rows,
        "installed version",
        build
            .latest_fork_version
            .as_deref()
            .filter(|_| build.status != crate::windows::versions::PiBuildStatus::Unknown),
        // An unknown comparison may retain hashes from a different installation
        // or a stale receipt. Do not pair those with the selected package version.
        build
            .latest_sdk
            .as_deref()
            .filter(|_| build.status != crate::windows::versions::PiBuildStatus::Unknown),
        None,
    );
    let row = |scope, (label, value): (&str, Option<String>)| {
        let binary_is_current = match label {
            "running extensions fingerprint" => compare(
                build.running_extensions.as_deref(),
                build.latest_extensions.as_deref(),
            ),
            _ => None,
        };
        InfoPopupRow {
            label: info_metadata_label(role, label),
            scope,
            value: value.unwrap_or_else(|| "Unknown".into()),
            separator_before: false,
            binary_is_current,
        }
    };
    running_rows.extend(
        [
            (
                "running extensions fingerprint",
                build.running_extensions.clone(),
            ),
            (
                "loaded extension roots",
                build.extension_count.map(|count| count.to_string()),
            ),
            (
                "startup build receipt",
                build
                    .record_path
                    .as_ref()
                    .map(|path| path.display().to_string()),
            ),
        ]
        .into_iter()
        .map(|field| {
            let scope = if matches!(field.0, "loaded extension roots" | "startup build receipt") {
                InfoFieldScope::InstanceContext
            } else {
                InfoFieldScope::RunningInstance
            };
            row(scope, field)
        }),
    );
    installed_rows.extend(
        [
            (
                "latest extensions fingerprint",
                build.latest_extensions.clone(),
            ),
            (
                "installed build manifest",
                build
                    .manifest_path
                    .as_ref()
                    .map(|path| path.display().to_string()),
            ),
        ]
        .into_iter()
        .map(|field| row(InfoFieldScope::Installation, field)),
    );
}
