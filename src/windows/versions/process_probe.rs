use super::*;

pub(super) fn probe_process_with_source_policy(
    target: &ProcessVersionTarget,
    identity_is_current: impl Fn() -> bool,
    details: bool,
    defer_source_check: bool,
) -> ProcessVersion {
    if target.launch_context.executable_unavailable.is_some() {
        return probe_on_disk_candidate(target, identity_is_current, details, defer_source_check);
    }
    let clean_path = clean_executable(&target.executable);
    let path = PathBuf::from(format!("/proc/{}/exe", target.pid));
    let running: Result<_, &'static str> = (|| {
        if target.pid <= 0 || !identity_is_current() {
            return Err("process exited, changed or is inaccessible since capture");
        }
        let executable = std::fs::read_link(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => "process exited before inspection",
            std::io::ErrorKind::PermissionDenied => "permission denied reading process executable",
            _ => "process executable cannot be inspected",
        })?;
        if clean_path != clean_executable(&executable) {
            return Err("process executable changed since capture");
        }
        let file = File::open(&path).map_err(|_| "cannot open the running executable")?;
        let identity = file
            .metadata()
            .map_err(|_| "cannot identify the running executable")?;
        Ok((file, identity))
    })();
    // Pin the current installation independently of the running image. A
    // self-updater can rename/unlink a regular executable as well as retarget a
    // symlink; the shared resolver validates the process before recovering it.
    let installed = match &running {
        Ok((file, _)) => {
            installation::installed_process_executable(target.pid as u32, &clean_path, file)
        }
        Err(_) => installation::installed_executable(&clean_path),
    };
    // Recovery corroborates the original command identity, including runtimes
    // whose retained filename no longer says node/python/java. This name only
    // selects classification/payload inspection: native probe authorization
    // still uses the independently pinned descriptor's actual path.
    let name = installed
        .as_ref()
        .filter(|installed| installed.recovered_from_process())
        .map_or(clean_path.as_path(), |installed| installed.launcher())
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let latest = installed
        .as_ref()
        .and_then(|installed| {
            File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&installed.path)
                .ok()
        })
        .filter(is_elf);
    let latest_identity = latest.as_ref().and_then(|file| file.metadata().ok());
    // An off-PATH native image can be current without sharing the desktop
    // owner's name. This is fresh, exact manager ownership of this pinned
    // artifact, not an inherited window/parent or a cached package label.
    let package_image = installed
        .as_ref()
        .zip(latest.as_ref())
        .and_then(|(installed, file)| {
            (details || !installed.is_published())
                .then(|| installation::installed_package_image(&installed.path, file))
                .flatten()
        });
    let package_image_is_current = || {
        package_image
            .as_ref()
            .zip(latest.as_ref())
            .is_some_and(|(proof, file)| proof.unchanged(file))
    };
    let same_file = running.as_ref().is_ok_and(|(_, identity)| {
        latest_identity
            .as_ref()
            .is_some_and(|disk| disk.dev() == identity.dev() && disk.ino() == identity.ino())
    });
    let inspect = |file: &File, path: &Path, context| {
        if details {
            probe_executable_context(file, path, context)
        } else if same_file {
            ExecutableVersion {
                components_required:
                    program_metadata::executable::pinned_requires_product_components(file, path),
                ..Default::default()
            }
        } else {
            ExecutableVersion {
                version: None,
                build_id: probe_build_id(file),
                components_required:
                    program_metadata::executable::pinned_requires_product_components(file, path),
                ..Default::default()
            }
        }
    };
    // A direct server self-report is stronger than executing another image.
    // Discovery is by this PID's owned listening descriptor, not TMUX/PATH or a
    // window's associated server: an attached tmux client is a distinct image.
    let runtime_version = if details && name == "tmux" && identity_is_current() {
        running.as_ref().ok().and_then(|(file, _)| {
            let mut stat = String::new();
            File::open(format!("/proc/{}/stat", target.pid))
                .ok()?
                .take(16_385)
                .read_to_string(&mut stat)
                .ok()?;
            if stat.len() > 16_384 {
                return None;
            }
            let ticks = stat
                .rsplit_once(')')?
                .1
                .split_whitespace()
                .nth(19)?
                .parse()
                .ok()?;
            program_metadata::runtime::tmux_server_version(
                target.pid,
                ticks,
                file,
                Instant::now() + Duration::from_millis(500),
            )
            .ok()
            .flatten()
        })
    } else {
        None
    };
    let running_info = running
        .as_ref()
        .map(|(file, _)| {
            running_executable_version(file, runtime_version.as_ref(), || {
                inspect(file, &clean_path, ExecutableContext::Process(target.pid))
            })
        })
        .unwrap_or_default();
    let latest_info = latest.as_ref().map(|file| {
        let path = installed
            .as_ref()
            .map_or(clean_path.as_path(), |installed| installed.path.as_path());
        let same_observation = path == clean_path
            && running.as_ref().is_ok_and(|(_, image)| {
                latest_identity
                    .as_ref()
                    .is_some_and(|disk| executable_identity(image) == executable_identity(disk))
            });
        disk_executable_version(&running_info, same_observation, || {
            inspect(file, path, ExecutableContext::OnDisk)
        })
    });
    // Header checks remain cheap: do not parse Electron payloads or scan native
    // marker bytes until details expand. Adjacent resources make whole-app
    // currency unproven without confusing that with the engine ELF identity.
    let application_assets_unverified = !details
        && installed.as_ref().is_some_and(|installed| {
            installed
                .path
                .parent()
                .is_some_and(|root| root.join("resources").is_dir())
        });
    let installed_metadata = if details {
        installed
            .as_ref()
            .map(|installed| installed_application_metadata(&installed.path))
            .transpose()
    } else {
        Ok(None)
    };
    let installed_metadata_error = installed_metadata.as_ref().err().cloned();
    let installed_application_metadata = installed_metadata.ok().flatten().flatten();
    let captured_launcher = running
        .as_ref()
        .ok()
        .and(latest_identity.as_ref())
        .and_then(|expected| process_launch_from_argv0(target, expected));
    let captured_launch_is_current = || {
        captured_launcher.as_ref().is_some_and(|resolved| {
            resolved.unchanged() && process_argv0(target.pid) == target.launch_context.raw_argv0
        })
    };
    let desktop_launch = || {
        target
            .application_entry
            .as_ref()
            .filter(|_| runtime_name(name).is_none())
            .map(|entry| application::process_launch(&clean_path, installed.as_ref(), Some(entry)))
    };
    // An exact captured absolute launch path also identifies a local build
    // outside PATH; merely finding a retained image at its old path does not.
    let launch_target_verified = |launch: Option<&ApplicationLaunch>| {
        installed
            .as_ref()
            .is_some_and(|installed| installed.is_published())
            || launch.is_some_and(|launch| launch.published_target_verified)
            || captured_launch_is_current()
    };
    let running_latest_binary = latest_info.as_ref().and_then(|latest| {
        running.as_ref().ok()?;
        same_executable_build(&running_info, latest, same_file)
    });
    if !details {
        let desktop_launch = desktop_launch();
        let launch_target_verified = launch_target_verified(desktop_launch.as_ref());
        let mut result = ProcessVersion {
            running_unavailable: running.as_ref().err().copied(),
            runtime_name: runtime_name(name),
            application_installed_metadata: installed_application_metadata,
            application_metadata_error: installed_metadata_error,
            application_assets_unverified,
            running_latest_binary: running_latest_binary
                .filter(|_| launch_target_verified || package_image_is_current()),
            ..Default::default()
        };
        if running.is_ok() {
            collect_node_identity(target, name, &mut result);
        }
        if latest_identity.as_ref().is_some_and(|disk| {
            !installed
                .as_ref()
                .is_some_and(|installed| installed.unchanged(disk))
        }) {
            result.running_latest_binary = None;
        }
        if (!launch_target_verified && !package_image_is_current())
            || (captured_launcher.is_some() && !captured_launch_is_current())
        {
            result.running_latest_binary = None;
        }
        if !identity_is_current() {
            result.discard_running_metadata("process exited or changed during inspection");
        }
        return result;
    }
    let (uncompiled_changes, disk) = collection::with_source_check(
        defer_source_check
            && latest.is_some()
            && installed.as_ref().is_some_and(|installed| {
                !package_image_is_current() && installation::uv_runtime(&installed.path).is_none()
            }),
        || match (&installed, &latest) {
            (Some(_), Some(_)) if package_image_is_current() => {
                "Not applicable (package-managed installation)".to_owned()
            }
            (Some(installed), Some(_)) if installation::uv_runtime(&installed.path).is_some() => {
                "Not applicable (prebuilt uv-managed runtime)".to_owned()
            }
            (Some(installed), Some(file)) => freshness::uncompiled_changes(&installed.path, file),
            (None, _) => {
                "Unknown (installed executable aliases identify different builds)".to_owned()
            }
            _ => "Unknown (on-disk binary unavailable)".to_owned(),
        },
        || {
            let disk_path = installed
                .as_ref()
                .map(|installed| installed.path.as_path())
                .unwrap_or(&clean_path);
            let package = package_image
                .as_ref()
                .filter(|_| package_image_is_current())
                .map(|proof| proof.package.clone())
                .or_else(|| installed_package(disk_path));
            let installation::InstallationDetails {
                label: installation,
                metadata: progs_metadata,
                desktops,
            } = installation::inspect_with_owner_details(disk_path, package.as_deref());
            let package_target = program_metadata::package::availability_target_with_desktops(
                disk_path,
                package.as_deref(),
                &desktops,
            );
            let npm_target = npm::target(
                disk_path,
                latest_info
                    .as_ref()
                    .and_then(|info| info.version.as_deref()),
            );
            let launch = desktop_launch().unwrap_or_else(|| {
                application::process_launch(&clean_path, installed.as_ref(), None)
            });
            let launch_target_verified = launch_target_verified(Some(&launch));
            let runtime_launcher = captured_launcher
                .as_ref()
                .filter(|_| runtime_name(name).is_some());
            let mut launch = if let Some(resolved) = runtime_launcher {
                ApplicationLaunch {
                    executable: Some(resolved.path.clone()),
                    chain: resolved.chain.clone(),
                    identification: "Current runtime launcher from captured argv[0]; the original process launch route is not proven".into(),
                    desktop_image: latest_identity.as_ref().map(executable_identity),
                    ..Default::default()
                }
            } else {
                launch
            };
            if runtime_name(name).is_none() {
                if let Some(file) = latest.as_ref() {
                    application::associate_installed_desktop_from_matches(
                        &mut launch,
                        file,
                        &desktops,
                    );
                }
                if let Ok((file, _)) = running.as_ref() {
                    application::associate_running_desktop(
                        &mut launch,
                        file,
                        target.application_entry.as_ref(),
                    );
                }
            }
            collection::DiskDetails {
                package,
                installation,
                progs_metadata,
                package_target,
                npm_target,
                launch,
                launch_target_verified,
            }
        },
    );
    let collection::DiskDetails {
        package,
        installation,
        progs_metadata,
        package_target,
        npm_target,
        launch,
        launch_target_verified,
    } = disk;
    let runtime_launcher = captured_launcher
        .as_ref()
        .filter(|_| runtime_name(name).is_some());
    let latest_version_issue =
        if installed_metadata_error.is_some() || installed_application_metadata.is_some() {
            None
        } else {
            latest_info.as_ref().and_then(|info| info.reason_kind)
        };
    let mut result = ProcessVersion {
        details_pending: false,
        source_check: None,
        development: None,
        latest_development: None,
        application_development: None,
        running_unavailable: running.as_ref().err().copied(),
        runtime_name: runtime_name(name),
        application: None,
        script_application: None,
        script_details: None,
        script_details_error: None,
        python_context: None,
        python_context_error: None,
        application_installed_metadata: installed_application_metadata.clone(),
        application_metadata_error: installed_metadata_error.clone(),
        application_assets_unverified: false,
        application_build: None,
        application_installation: None,
        application_progs_metadata: ProgsMetadata::default(),
        application_package_target: None,
        application_latest_package_version: None,
        application_npm_target: None,
        application_latest_npm_version: None,
        version: running_info.version,
        version_source: running_info.source,
        runtime_version,
        version_reason: running_info.reason,
        version_issue: running_info.reason_kind,
        latest_version: if installed_metadata_error.is_some() {
            None
        } else {
            installed_application_metadata
                .as_ref()
                .map(|metadata| metadata.version.clone())
                .or_else(|| latest_info.as_ref().and_then(|info| info.version.clone()))
        },
        latest_version_reason: installed_metadata_error.or_else(|| {
            if installed_application_metadata.is_some() {
                None
            } else {
                latest_info.as_ref().and_then(|info| info.reason.clone())
            }
        }),
        latest_version_issue,
        package_target,
        latest_package_version: None,
        npm_target,
        latest_npm_version: None,
        latest_build_id: latest_info.as_ref().and_then(|info| info.build_id.clone()),
        latest_build_id_reason: latest_info
            .as_ref()
            .and_then(|info| info.build_id_reason.clone()),
        running_latest_binary: running_latest_binary
            .filter(|_| launch_target_verified || package_image_is_current()),
        uncompiled_changes: Some(uncompiled_changes),
        package,
        installation: Some(installation),
        progs_metadata,
        build_id: running_info.build_id,
        build_id_reason: running_info.build_id_reason,
        on_disk_candidate: None,
        on_disk_candidate_reason: None,
        launch: Some(launch),
        application_launch: None,
    };
    if running.is_ok() {
        collect_hosted_program(target, name, &mut result);
    }
    // Detailed worker only: share one bounded budget across the independently
    // pinned running image, current installation and hosted entry point.
    development::inspect_process(
        &mut result,
        running.as_ref().ok().map(|(file, _)| file),
        latest.as_ref(),
        &clean_path,
        installed.as_ref().map(|installed| installed.path.as_path()),
        Instant::now() + Duration::from_millis(750),
    );
    if let Some(disk) = latest_identity.as_ref()
        && !installed
            .as_ref()
            .is_some_and(|installed| installed.unchanged(disk))
    {
        result.latest_version = None;
        development::retain_checkout(&mut result.latest_development);
        result.application_installed_metadata = None;
        result.latest_version_reason = Some("on-disk binary changed during inspection".into());
        result.latest_version_issue = Some(program_metadata::executable::MetadataIssue::Changed);
        result.latest_build_id = None;
        result.latest_build_id_reason = Some("On-disk binary changed during inspection".into());
        result.package = None;
        result.package_target = None;
        result.npm_target = None;
        result.installation = Some("Unknown (on-disk binary changed during inspection)".into());
        result.progs_metadata = ProgsMetadata::default();
        result.launch = Some(ApplicationLaunch {
            identification: "Unknown (on-disk binary changed during inspection)".into(),
            ..Default::default()
        });
        result.running_latest_binary = None;
        result.uncompiled_changes =
            Some("Unknown (on-disk binary changed during inspection)".into());
    }
    if target.window_declared_entry
        && let Some(entry) = &target.application_entry
    {
        let launch = if result.runtime_name.is_some() {
            result
                .application_launch
                .get_or_insert_with(Default::default)
        } else {
            result.launch.get_or_insert_with(Default::default)
        };
        launch.declare_window_entry(entry);
    }
    application::collect_desktop_files(&mut result);
    if package_image.is_some() && !package_image_is_current() {
        if !launch_target_verified {
            result.running_latest_binary = None;
        }
        result.uncompiled_changes =
            Some("Unknown (package ownership or image changed during inspection)".into());
        result.package = None;
        result.package_target = None;
    }
    if let Ok((_, identity)) = &running
        && (!identity_is_current()
            || !std::fs::metadata(&path).is_ok_and(|current| {
                current.dev() == identity.dev() && current.ino() == identity.ino()
            }))
    {
        result.discard_running_metadata("process exited or changed during inspection");
    }
    if captured_launcher.is_some() && !captured_launch_is_current() {
        result.running_latest_binary = None;
        if runtime_launcher.is_some() {
            result.launch = Some(ApplicationLaunch {
                identification: "Unknown (runtime argv[0] launch path changed during inspection)"
                    .into(),
                ..Default::default()
            });
        }
    }
    result.discard_changed_script_metadata();
    // Transfer the independently pinned installation only after all validation
    // above. A slow input check must not hold up this result or the next process.
    if result.uncompiled_changes.as_deref() == Some(freshness::PENDING)
        && let (Some(installed), Some(file), Some(disk)) = (installed, latest, latest_identity)
    {
        result.source_check = Some(std::sync::Arc::new(
            freshness::Check::installed(installed, file, captured_launcher)
                .with_expected_stamp(executable_identity(&disk)),
        ));
    }
    result
}

fn collect_hosted_program(target: &ProcessVersionTarget, name: &str, result: &mut ProcessVersion) {
    collect_node_identity(target, name, result);
    if let Some(application) = &result.application {
        let entry = &application.entry_point;
        let (installation, metadata) = installation::inspect(entry);
        result.application_installation = Some(installation);
        result.application_progs_metadata = metadata;
        result.application_launch = Some(application::process_launch(
            entry,
            installation::installed_executable(entry).as_ref(),
            target.application_entry.as_ref(),
        ));
        result.application_package_target =
            available::target(entry, installed_package(entry).as_deref());
        result.application_npm_target = NpmTarget::package(&application.package);
        return;
    }
    if result.application.is_none()
        && let Some(runtime @ ("Python" | "Java" | "Node.js" | "Shell")) =
            script::runtime_name(name)
    {
        result.script_application = script::probe(runtime, target.pid);
        if result.script_application.is_some() {
            result.runtime_name = Some(runtime);
        }
        if let Some(application) = result.script_application.as_ref()
            && let Some(source) = application.descriptor.as_ref()
        {
            let candidate = script_comparison_candidate(application);
            match source.inspect_details(
                candidate.as_deref(),
                Instant::now() + Duration::from_millis(750),
            ) {
                Ok(details) => result.script_details = Some(details),
                Err(reason) => result.script_details_error = Some(reason),
            }
        }
        if let Some(entry) = result
            .script_application
            .as_ref()
            .filter(|application| application.unchanged())
            .and_then(|app| app.entry_point.as_ref())
        {
            result.application_installed_metadata =
                program_metadata::interpreted::installed_version(entry);
            let (installation, metadata) = installation::inspect(entry);
            result.application_installation = Some(installation);
            result.application_progs_metadata = metadata;
            let package = installed_package(entry);
            result.application_package_target = available::target(entry, package.as_deref());
            result.application_launch = Some(application::process_launch(
                entry,
                installation::installed_executable(entry).as_ref(),
                target.application_entry.as_ref(),
            ));
        }
        result.discard_changed_script_metadata();
        if runtime == "Python"
            && let Some(script) = &result.script_application
        {
            match program_metadata::interpreted::python_process::inspect(
                target.pid,
                script,
                result.application_installed_metadata.as_ref(),
                result.application_progs_metadata.source_checkout.as_deref(),
                Instant::now() + Duration::from_millis(750),
            ) {
                Ok(context) => result.python_context = Some(context),
                Err(reason) => result.python_context_error = Some(reason),
            }
        }
    }
}

fn collect_node_identity(target: &ProcessVersionTarget, name: &str, result: &mut ProcessVersion) {
    if matches!(name, "node" | "nodejs")
        && let Some(program) = target.program.as_deref()
    {
        result.application = node::probe(target.pid, program);
        result.application_build = result
            .application
            .as_ref()
            .filter(|application| application.package == pi::PACKAGE)
            .map(|application| pi::probe(application, target.pid));
    }
}
