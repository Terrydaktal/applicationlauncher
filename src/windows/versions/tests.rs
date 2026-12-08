use super::*;

#[test]
fn direct_runtime_version_precedes_executable_queries_without_replacing_build_identity() {
    let file = File::open("/proc/self/exe").unwrap();
    let report = program_metadata::runtime::RuntimeVersion {
        value: "tmux 3.7c-fork0.2.2-2".into(),
        token: "3.7c-fork0.2.2-2".into(),
        pid: 4123,
        start_ticks: 5678,
        socket: "/private/tmux.sock".into(),
    };
    let result = running_executable_version(&file, Some(&report), || {
        panic!("a successful direct API must not start a redundant executable version query")
    });
    assert_eq!(result.version.as_deref(), Some("tmux 3.7c-fork0.2.2-2"));
    assert_eq!(
        result.source,
        Some(program_metadata::executable::VersionSource::RunningApplicationApi)
    );
    assert_eq!(result.build_id, probe_build_id(&file));
    let mut process = ProcessVersion {
        version: result.version,
        version_source: result.source,
        runtime_version: Some(report),
        build_id: result.build_id,
        latest_version: Some("tmux 3.8-new-disk-build".into()),
        python_context: Some(Default::default()),
        python_context_error: Some("previous inspection failed".into()),
        ..Default::default()
    };
    process.discard_running_metadata("process identity changed");
    assert!(
        process.version.is_none()
            && process.version_source.is_none()
            && process.runtime_version.is_none()
            && process.python_context.is_none()
            && process.python_context_error.is_none()
    );
    assert_eq!(
        process.latest_version.as_deref(),
        Some("tmux 3.8-new-disk-build")
    );
}

#[test]
fn missing_runtime_endpoint_preserves_exact_client_executable_evidence() {
    let file = File::open("/proc/self/exe").unwrap();
    let expected = "tmux 3.7c-distinct-client-build";
    let result = running_executable_version(&file, None, || ExecutableVersion {
        version: Some(expected.into()),
        source: Some(program_metadata::executable::VersionSource::ElfProductBanner),
        ..Default::default()
    });
    assert_eq!(result.version.as_deref(), Some(expected));
    assert_eq!(
        result.source,
        Some(program_metadata::executable::VersionSource::ElfProductBanner)
    );
}

#[test]
#[ignore = "read-only direct tmux server acceptance; requires PROGRAM_METADATA_TMUX_SERVER_PID, _START_TICKS, _VERSION; optional APPLICATIONLAUNCHER_TEST_TMUX_CLIENT_PID proves clients never borrow the server's version"]
fn live_tmux_server_uses_direct_runtime_api_and_keeps_clients_separate() {
    let pid = std::env::var("PROGRAM_METADATA_TMUX_SERVER_PID")
        .unwrap()
        .parse()
        .unwrap();
    let start_ticks = std::env::var("PROGRAM_METADATA_TMUX_SERVER_START_TICKS")
        .unwrap()
        .parse()
        .unwrap();
    let expected = std::env::var("PROGRAM_METADATA_TMUX_SERVER_VERSION").unwrap();
    let image = std::fs::metadata(format!("/proc/{pid}/exe")).unwrap();
    let current = || {
        crate::windows::process_tree::process_identity_is_current(
            crate::models::ProcessIdentity { pid, start_ticks },
            Some((image.dev(), image.ino())),
        )
    };
    let result = probe_version_checked(
        &ProcessVersionTarget {
            pid,
            executable: std::fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
            launch_context: ProcessLaunchContext::default(),
            program: Some("tmux: server".into()),
            application_entry: None,
            window_declared_entry: false,
        },
        current,
    );
    assert_eq!(
        result.version.as_deref(),
        Some(expected.as_str()),
        "{result:?}"
    );
    assert_eq!(
        result.version_source,
        Some(program_metadata::executable::VersionSource::RunningApplicationApi),
        "{result:?}"
    );
    let direct = result.runtime_version.as_ref().unwrap();
    assert_eq!((direct.pid, direct.start_ticks), (pid, start_ticks));
    assert_eq!(
        result.build_id,
        probe_build_id(&File::open(format!("/proc/{pid}/exe")).unwrap())
    );
    assert!(current());
    applicationlauncher::diagnostic_log!(
        "Launcher direct runtime: pid={pid}, source={:?}, running={:?}, installed={:?}, server endpoint={}",
        result.version_source,
        result.version,
        result.latest_version,
        direct.socket.display()
    );
    if let Some(client) = std::env::var("APPLICATIONLAUNCHER_TEST_TMUX_CLIENT_PID")
        .ok()
        .map(|value| value.parse::<i32>().unwrap())
    {
        assert_ne!(client, pid);
        let client = probe_version(&ProcessVersionTarget {
            pid: client,
            executable: std::fs::read_link(format!("/proc/{client}/exe")).unwrap(),
            launch_context: ProcessLaunchContext::default(),
            program: Some("tmux: client".into()),
            application_entry: None,
            window_declared_entry: false,
        });
        assert!(client.runtime_version.is_none(), "{client:?}");
        assert_ne!(
            client.version_source,
            Some(program_metadata::executable::VersionSource::RunningApplicationApi)
        );
        applicationlauncher::diagnostic_log!(
            "Distinct client keeps its own executable evidence: {:?}, {:?}",
            client.version,
            client.version_source
        );
    }
}

fn wait_for_fixture_argv0(child: &mut std::process::Child, expected: &Path) {
    // posix_spawn/vfork may release the parent before /proc/PID/cmdline
    // exposes the newly installed argument range. The fixture must establish
    // the same complete-argv0 precondition as a captured production node.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if process_argv0(child.id() as i32).as_deref() == Some(expected) {
            return;
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "private fixture exited before argv[0] was ready"
        );
        assert!(
            Instant::now() < deadline,
            "private fixture argv[0] did not become ready: {:?}",
            std::fs::read(format!("/proc/{}/cmdline", child.id()))
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn native_process_metadata_survives_an_unresolved_same_name_wrapper() {
    use std::io::Write;
    use std::process::Stdio;
    const CHILD: &str = "APPLICATIONLAUNCHER_WRAPPER_IDENTITY_FIXTURE";
    if let Some(directory) = std::env::var_os(CHILD).map(PathBuf::from) {
        let executable = directory.join("checkout/target/release/tool");
        let mut child = Command::new(&executable)
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_for_fixture_argv0(&mut child, &executable);
        struct OwnedChild(std::process::Child);
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let child = OwnedChild(child);
        let mut target = ProcessVersionTarget {
            pid: child.0.id() as i32,
            executable: executable.clone(),
            launch_context: ProcessLaunchContext::default(),
            program: Some("tool".into()),
            application_entry: None,
            window_declared_entry: false,
        };
        let result = probe_version(&target);
        assert!(result.build_id.is_some(), "{result:?}");
        assert_eq!(result.latest_build_id, result.build_id, "{result:?}");
        assert_eq!(result.version.as_deref(), Some("tool 2.3.4"), "{result:?}");
        assert_eq!(result.latest_version, result.version, "{result:?}");
        assert_eq!(
            result.progs_metadata.capabilities.as_deref(),
            Some("GUI  •  Primary role: GUI application"),
            "{result:?}"
        );
        assert!(
            result
                .uncompiled_changes
                .as_deref()
                .is_some_and(|status| { !status.contains("on-disk binary unavailable") }),
            "{result:?}"
        );
        assert_eq!(
            result.process_build_is_current(),
            None,
            "an unresolved wrapper alone does not prove the current installation"
        );
        let launch = result.launch.unwrap();
        assert_eq!(launch.executable.as_ref(), Some(&executable));
        assert_eq!(launch.chain, vec![executable.clone()]);
        assert!(!launch.published_target_verified);
        target.launch_context.raw_argv0 = Some(executable.clone());
        for expected_current in [true, false] {
            if !expected_current {
                std::fs::rename(directory.join("tool-next"), &executable).unwrap();
            }
            let details = probe_version_checked(&target, || true);
            assert_eq!(details.version.as_deref(), Some("tool 2.3.4"));
            assert_eq!(details.latest_version, details.version);
            assert_eq!(
                details.build_id == details.latest_build_id,
                expected_current,
                "{details:?}"
            );
            assert_eq!(
                details.running_latest_binary,
                Some(expected_current),
                "an independently verified absolute launch path identifies the disk image: {details:?}"
            );
            assert_eq!(details.process_build_is_current(), Some(expected_current));
            let header = probe_header_checked(&target, || true);
            assert_eq!(header.process_build_is_current(), Some(expected_current));
            assert!(header.version.is_none() && header.latest_version.is_none());

            let mut unverified = target.clone();
            for argv0 in [
                PathBuf::from("tool"),
                directory.join("checkout/scripts/tool"),
            ] {
                unverified.launch_context.raw_argv0 = Some(argv0);
                assert_eq!(probe_version(&unverified).running_latest_binary, None);
                assert_eq!(
                    probe_header_checked(&unverified, || true).process_build_is_current(),
                    None
                );
            }
            assert_eq!(
                probe_version_checked(&target, || false).process_build_is_current(),
                None
            );
        }
        assert!(!directory.join("SHOULD_NOT_RUN").exists());
        return;
    }
    let directory = std::env::temp_dir().join(format!(
        "launcher-wrapper-identity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir(&directory).unwrap();
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let fixture = Fixture(directory);
    let checkout = fixture.0.join("checkout");
    let executable = checkout.join("target/release/tool");
    let wrapper = checkout.join("scripts/tool");
    let alias = fixture.0.join("bin/tool");
    let cache = fixture.0.join("cache/progs/scan-v1.json");
    for path in [&executable, &wrapper, &alias, &cache] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::create_dir_all(checkout.join(".git")).unwrap();
    // An owned native fixture publishes metadata and only waits. Neither
    // the user's application nor its deployment wrapper is executed.
    let source = r#"#include <unistd.h>
#define RECORD "PROGRAM-METADATA-V1\ntool\n2.3.4\ngui\n"
__attribute__((section(".program_metadata"), used))
const char metadata[sizeof(RECORD)-1] = RECORD;
__attribute__((used)) const int image_revision = IMAGE_REVISION;
int main(void) { for (;;) pause(); }
"#;
    for (path, revision) in [(&executable, 1), (&fixture.0.join("tool-next"), 2)] {
        let mut compiler = Command::new("cc")
            .args(["-x", "c", "-O2", "-Wl,--build-id", "-o"])
            .arg(path)
            .arg(format!("-DIMAGE_REVISION={revision}"))
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the wrapper regression requires the configured C compiler");
        compiler
            .stdin
            .take()
            .unwrap()
            .write_all(source.as_bytes())
            .unwrap();
        let compiled = compiler.wait_with_output().unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
    }
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ntouch '{}'\nexec \"$binary\" \"$@\"\n",
            fixture.0.join("SHOULD_NOT_RUN").display(),
        ),
    )
    .unwrap();
    std::os::unix::fs::symlink(&wrapper, &alias).unwrap();
    std::fs::write(
        &cache,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 4, "scan": {"apps": [{
                "name": "tool", "origin": "Local", "install_role": "Standalone",
                "state": {"dev": true},
                "desc": "Local custom tool sitting at an indexed wrapper",
                "capabilities": {"has_cli": true}, "binaries": [
                    {"name":"tool", "path":alias, "target":wrapper},
                    {"name":"tool", "path":executable}
                ]
            }]}
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "windows::versions::tests::native_process_metadata_survives_an_unresolved_same_name_wrapper", "--nocapture"])
        .env(CHILD, &fixture.0)
        .env("HOME", &fixture.0)
        .env("XDG_CACHE_HOME", fixture.0.join("cache"))
        .env("XDG_CONFIG_HOME", fixture.0.join("config"))
        .env("PATH", "/usr/bin:/bin")
        .output().unwrap();
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[test]
fn trusted_local_probe_consumers_recheck_grants_without_executing_inferred_candidates() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    const CHILD: &str = "APPLICATIONLAUNCHER_LOCAL_PROBE_FIXTURE";
    if let Some(directory) = std::env::var_os(CHILD).map(PathBuf::from) {
        let executable = directory.join("fish");
        let counter = directory.join("probe-count");
        let file = File::open(&executable).unwrap();
        let desktop = directory.join("fish.desktop");
        let config = directory.join("config/program-metadata/version-probes.toml");
        let query = || probe_executable_context(&file, &executable, ExecutableContext::OnDisk);
        assert!(
            query().version.is_none(),
            "an ungranted local image was executed"
        );
        assert!(!counter.exists());
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            format!(
                "schema_version = 1\n[[trusted_programs]]\nname = \"fish\"\npaths = [{}]\n",
                serde_json::to_string(&executable).unwrap()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(query().version.as_deref(), Some("fish, version 9.8.7"));
        let app = inspect_application(executable.to_str().unwrap(), &desktop);
        assert_eq!(
            app.version.as_deref(),
            Some("fish, version 9.8.7"),
            "{app:?}"
        );
        let count = std::fs::read(&counter).unwrap();
        assert_eq!(
            count.len(),
            2,
            "each exact-image consumer must query independently"
        );

        // An inferred argv[0] can name a granted executable without proving
        // that it is the process image. This path must remain passive.
        let mut child = Command::new("/usr/bin/sleep")
            .arg0(&executable)
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        struct OwnedChild(std::process::Child);
        impl Drop for OwnedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        wait_for_fixture_argv0(&mut child, &executable);
        let child = OwnedChild(child);
        let inferred = probe_version(&ProcessVersionTarget {
            pid: child.0.id() as i32,
            executable: executable.clone(),
            launch_context: ProcessLaunchContext {
                raw_argv0: Some(executable.clone()),
                executable_unavailable: Some("permission denied reading process executable"),
            },
            program: Some("fish".into()),
            application_entry: None,
            window_declared_entry: false,
        });
        assert!(
            inferred.version.is_none() && inferred.latest_version.is_none(),
            "{inferred:?}"
        );
        assert_eq!(inferred.on_disk_candidate.as_ref(), Some(&executable));
        assert_eq!(std::fs::read(&counter).unwrap(), count);

        std::fs::remove_file(&config).unwrap();
        assert!(query().version.is_none(), "a revoked grant was cached");
        assert!(
            inspect_application(executable.to_str().unwrap(), &desktop)
                .version
                .is_none()
        );
        assert_eq!(std::fs::read(&counter).unwrap(), count);
        return;
    }

    let directory = std::env::temp_dir().join(format!(
        "launcher-trusted-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let fixture = Fixture(directory);
    let counter = fixture.0.join("probe-count");
    let source = format!(
        r#"#include <stdio.h>
#include <string.h>
int main(int argc, char **argv) {{
if (argc != 3 || strcmp(argv[1], "--no-config") || strcmp(argv[2], "--version")) return 31;
FILE *counter = fopen({}, "a");
if (!counter) return 32;
fputc('x', counter); fclose(counter);
printf("fi%s, version %u.%u.%u\n", "sh", 9u, 8u, 7u);
return 0;
}}
"#,
        serde_json::to_string(&counter).unwrap()
    );
    let mut compiler = Command::new("cc")
        .args(["-x", "c", "-O0", "-Wl,--build-id", "-o"])
        .arg(fixture.0.join("fish"))
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the native probe regression requires the configured C compiler");
    compiler
        .stdin
        .take()
        .unwrap()
        .write_all(source.as_bytes())
        .unwrap();
    let compiled = compiler.wait_with_output().unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "windows::versions::tests::trusted_local_probe_consumers_recheck_grants_without_executing_inferred_candidates", "--nocapture"])
        .env(CHILD, &fixture.0)
        .env("XDG_CONFIG_HOME", fixture.0.join("config"))
        .env("XDG_CACHE_HOME", fixture.0.join("cache"))
        .env("HOME", &fixture.0)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "child stdout={}\nchild stderr={}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
}

#[test]
fn process_name_status_uses_running_build_identity_and_not_version_strings() {
    for status in [Some(true), Some(false), None] {
        let mut version = ProcessVersion {
            version: Some("tool 1.0".into()),
            latest_version: Some("tool 1.0".into()),
            running_latest_binary: status,
            ..Default::default()
        };
        assert_eq!(version.process_build_is_current(), status);
        assert_eq!(version.process_header_is_current(), status);
        version.running_unavailable = Some("process changed");
        assert_eq!(version.process_build_is_current(), None);
        assert_eq!(version.process_header_is_current(), None);
    }
}

#[test]
fn hosted_process_name_status_never_substitutes_the_interpreters_build() {
    let mut version = ProcessVersion {
        runtime_name: Some("Node.js"),
        running_latest_binary: Some(true),
        ..Default::default()
    };
    assert_eq!(version.process_build_is_current(), None);
    assert_eq!(version.process_header_is_current(), None);
    for (status, current) in [
        (PiBuildStatus::Current, Some(true)),
        (PiBuildStatus::RestartRequired, Some(false)),
        (PiBuildStatus::InstallationUpdateRequired, Some(false)),
        (PiBuildStatus::Unknown, None),
    ] {
        version.application_build = Some(PiBuildEvidence {
            status,
            ..Default::default()
        });
        assert_eq!(version.process_build_is_current(), current);
        assert_eq!(version.process_header_is_current(), current);
    }
}

#[test]
fn non_shell_hosted_headers_still_require_application_evidence_not_runtime_identity() {
    for runtime in ["Node.js", "Python", "Java", "Electron"] {
        for current in [Some(true), Some(false), None] {
            let version = ProcessVersion {
                runtime_name: Some(runtime),
                running_latest_binary: current,
                ..Default::default()
            };
            assert_eq!(version.process_header_is_current(), None);
        }
    }
}

#[test]
fn identical_version_strings_do_not_mean_identical_executable_builds() {
    let running = ExecutableVersion {
        version: Some("xfce4-terminal 1.2.0-dev-b3149143".into()),
        build_id: Some("7f024090".into()),
        ..Default::default()
    };
    let mut latest = running.clone();
    latest.build_id = Some("48d08f2b".into());
    assert_eq!(same_executable_build(&running, &latest, false), Some(false));
    latest.build_id = running.build_id.clone();
    assert_eq!(same_executable_build(&running, &latest, false), Some(true));
    latest.build_id = None;
    assert_eq!(same_executable_build(&running, &latest, false), None);
    assert_eq!(same_executable_build(&running, &latest, true), Some(true));
}

#[test]
fn private_version_components_are_independent_of_the_main_executable_build() {
    use program_metadata::executable::ExecutableComponent;
    let path = std::env::current_exe().unwrap();
    let identity = executable_identity(&std::fs::metadata(&path).unwrap());
    let other_identity = executable_identity(&std::fs::metadata("/usr/bin/env").unwrap());
    assert_ne!(identity, other_identity);
    let mut running = ExecutableVersion {
        version: Some("Mousepad 0.7.0-dev-same-token".into()),
        build_id: Some("same-main-build".into()),
        components_required: true,
        components: vec![ExecutableComponent {
            path: "/build/mousepad/libmousepad.so.0.0.0".into(),
            identity,
            build_id: Some("loaded-library-build".into()),
        }],
        ..Default::default()
    };
    let mut latest = running.clone();
    assert_eq!(same_executable_build(&running, &latest, true), Some(true));
    latest.components[0].identity = other_identity;
    latest.components[0].build_id = Some("replacement-library-build".into());
    assert_eq!(same_executable_build(&running, &latest, true), Some(false));
    latest.components[0].build_id = None;
    assert_eq!(same_executable_build(&running, &latest, true), None);
    latest.components[0].identity = identity;
    assert_eq!(same_executable_build(&running, &latest, true), Some(true));
    running.components.clear();
    assert_eq!(same_executable_build(&running, &latest, true), None);
    latest.components.clear();
    assert_eq!(same_executable_build(&running, &latest, true), None);
    running.components_required = false;
    latest.components_required = false;
    assert_eq!(same_executable_build(&running, &latest, true), Some(true));
}

#[test]
#[ignore = "passive installed fork checks; requires APPLICATIONLAUNCHER_TEST_MOUSEPAD and APPLICATIONLAUNCHER_TEST_COPYQ"]
fn installed_mousepad_and_copyq_versions_use_shared_passive_product_evidence() {
    for (variable, expected_version, expected_build_id, component_count) in [
        (
            "APPLICATIONLAUNCHER_TEST_MOUSEPAD",
            "Mousepad 0.7.0-dev-92e61131",
            "d1e2863bbd5acdbd5fe2af8f375c4b18b91cd008",
            1,
        ),
        (
            "APPLICATIONLAUNCHER_TEST_COPYQ",
            "CopyQ 15.0.0.21-gfb3f9622",
            "7a61e14139b9167dec2b45f7d1392cfa8cd574fc",
            0,
        ),
    ] {
        let path = PathBuf::from(std::env::var_os(variable).expect(variable));
        let file = File::open(&path).unwrap();
        for _ in 0..2 {
            let installed = probe_executable_context(&file, &path, ExecutableContext::OnDisk);
            assert_eq!(
                installed.version.as_deref(),
                Some(expected_version),
                "{installed:?}"
            );
            assert_eq!(installed.build_id.as_deref(), Some(expected_build_id));
            assert_eq!(installed.components.len(), component_count);
            let tile = application::inspect_application(
                path.to_str().unwrap(),
                &path.with_extension("desktop"),
            );
            assert_eq!(tile.version.as_deref(), Some(expected_version), "{tile:?}");
            assert_eq!(tile.build_id.as_deref(), Some(expected_build_id));
        }
        if component_count != 0 {
            // Installed component evidence must never be reused as a
            // running-version claim. No process with this PID exists.
            let running = probe_executable_context(&file, &path, ExecutableContext::Process(-1));
            assert!(running.version.is_none(), "{running:?}");
            assert!(running.components.is_empty(), "{running:?}");
            assert!(running.components_required);
            let installed = probe_executable_context(&file, &path, ExecutableContext::OnDisk);
            assert_eq!(installed.version.as_deref(), Some(expected_version));
        }
    }
}

#[test]
fn electron_process_details_prefer_installed_product_metadata_without_claiming_loaded_assets() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "launcher-electron-process-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(root.join("resources/app")).unwrap();
    let path = root.join("electron-app");
    let mut bytes = vec![0u8; 64];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[52..54].copy_from_slice(&64u16.to_le_bytes());
    bytes[54..56].copy_from_slice(&56u16.to_le_bytes());
    bytes.extend_from_slice(b"ELECTRON_RUN_AS_NODE");
    std::fs::write(&path, bytes).unwrap();
    std::fs::write(
        root.join("resources/app/package.json"),
        r#"{"name":"example-editor","version":"2.4.1"}"#,
    )
    .unwrap();
    let result = probe_version(&ProcessVersionTarget {
        pid: 0,
        executable: path.clone(),
        launch_context: ProcessLaunchContext::default(),
        program: None,
        application_entry: None,
        window_declared_entry: false,
    });
    assert_eq!(result.latest_version.as_deref(), Some("2.4.1"));
    assert_eq!(
        result.application_installed_metadata.as_ref().unwrap().kind,
        "Electron package"
    );
    assert!(
        result.version.is_none(),
        "an exited process has no observed running engine version"
    );
    let engine_same_but_assets_unknown = ProcessVersion {
        running_latest_binary: Some(true),
        application_installed_metadata: result.application_installed_metadata,
        ..Default::default()
    };
    assert_eq!(
        engine_same_but_assets_unknown.process_build_is_current(),
        None
    );
    std::fs::write(
        root.join("resources/app/package.json"),
        "malformed payload metadata",
    )
    .unwrap();
    let malformed = probe_version(&ProcessVersionTarget {
        pid: 0,
        executable: path.clone(),
        launch_context: ProcessLaunchContext::default(),
        program: None,
        application_entry: None,
        window_declared_entry: false,
    });
    assert!(malformed.latest_version.is_none());
    assert!(
        malformed
            .application_metadata_error
            .as_deref()
            .is_some_and(|reason| reason.contains("Electron"))
    );
    let header = probe_header_checked(
        &ProcessVersionTarget {
            pid: 0,
            executable: path.clone(),
            launch_context: ProcessLaunchContext::default(),
            program: None,
            application_entry: None,
            window_declared_entry: false,
        },
        || true,
    );
    assert!(header.application_assets_unverified);
    assert!(
        header.application_installed_metadata.is_none()
            && header.application_metadata_error.is_none(),
        "collapsed headers must not parse or scan application payloads"
    );
    let tile =
        application::inspect_application(path.to_str().unwrap(), &root.join("example.desktop"));
    assert!(
        tile.version.is_none()
            && tile
                .version_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("Electron"))
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unknown_executables_are_never_probed_as_programs() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "launcher-shared-version-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("xfce4-terminal");
    let sentinel = root.join("EXECUTED");
    std::fs::write(
        &path,
        format!("#!/bin/sh\ntouch '{}'\n", sentinel.display()),
    )
    .unwrap();
    let result = probe_executable(&File::open(&path).unwrap(), "xfce4-terminal");
    assert!(result.version.is_none() && result.build_id.is_none());
    assert!(!sentinel.exists());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "read-only archived tmux artifact checks; requires PROGRAM_METADATA_TEST_TMUX_OLD and PROGRAM_METADATA_TEST_TMUX_CURRENT"]
fn archived_tmux_versions_remain_distinct_through_shared_metadata_and_launcher_cache() {
    let old = File::open(
        std::env::var_os("PROGRAM_METADATA_TEST_TMUX_OLD")
            .expect("provide the archived tmux 3.7c-simple6 executable"),
    )
    .unwrap();
    let current = File::open(
        std::env::var_os("PROGRAM_METADATA_TEST_TMUX_CURRENT")
            .expect("provide the installed tmux 3.7c-fork0.2.2-2 executable"),
    )
    .unwrap();
    for _ in 0..2 {
        let running = probe_executable(&old, "tmux");
        let installed = probe_executable(&current, "tmux");
        assert_eq!(running.version.as_deref(), Some("tmux 3.7c-simple6"));
        assert_eq!(installed.version.as_deref(), Some("tmux 3.7c-fork0.2.2-2"));
        assert_eq!(
            running.build_id.as_deref(),
            Some("5d54545114a19c9065d441e3e2fbd101eb9b310f")
        );
        assert_eq!(
            installed.build_id.as_deref(),
            Some("3b856a405ee503651bbaee33f59f35f6de27a3c1")
        );
        assert_eq!(
            same_executable_build(&running, &installed, false),
            Some(false)
        );
    }
}

#[test]
#[ignore = "read-only tmux version checks; requires APPLICATIONLAUNCHER_TEST_TMUX_PID and APPLICATIONLAUNCHER_TEST_TMUX_INSTALLED"]
fn live_tmux_installed_alias_is_distinct_from_an_archived_running_build() {
    let pid = std::env::var("APPLICATIONLAUNCHER_TEST_TMUX_PID")
        .unwrap()
        .parse::<i32>()
        .unwrap();
    let installed =
        PathBuf::from(std::env::var_os("APPLICATIONLAUNCHER_TEST_TMUX_INSTALLED").unwrap());
    let executable = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    assert_eq!(clean_executable(&executable).file_name().unwrap(), "tmux");
    let expected = probe_executable(&File::open(&installed).unwrap(), "tmux");
    let result = probe_version(&ProcessVersionTarget {
        pid,
        executable,
        program: Some("tmux".into()),
        launch_context: ProcessLaunchContext::default(),
        application_entry: None,
        window_declared_entry: false,
    });
    assert_ne!(
        result.version, expected.version,
        "the live fixture must be running an older tmux build"
    );
    assert_eq!(result.latest_version, expected.version);
    assert_eq!(result.latest_build_id, expected.build_id);
    assert_eq!(result.running_latest_binary, Some(false));
    applicationlauncher::diagnostic_log!(
        "{}",
        serde_json::json!({"pid":pid,"running_version":result.version,"latest_installed_version":result.latest_version,"running_build_id":result.build_id,"latest_build_id":result.latest_build_id,"running_latest_binary":result.running_latest_binary})
    );
}

#[test]
fn versions_accept_known_multiline_output_but_not_errors_or_controls() {
    assert!(!valid_package_name("package\x1b[31m1.2"));
    assert!(!valid_package_name("package\nother"));
    assert_eq!(
        clean_executable(Path::new("/usr/bin/fish (deleted)")),
        PathBuf::from("/usr/bin/fish")
    );
}

#[test]
fn mismatched_or_missing_running_binary_is_not_reported() {
    let target = ProcessVersionTarget {
        pid: std::process::id() as i32,
        executable: "/definitely/not/the/running/binary".into(),
        launch_context: ProcessLaunchContext::default(),
        program: None,
        application_entry: None,
        window_declared_entry: false,
    };
    let result = probe_version(&target);
    assert!(result.version.is_none() && result.package.is_none() && result.build_id.is_none());
}

#[test]
fn inaccessible_running_image_recovers_only_passive_absolute_argv0_disk_metadata() {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    struct CandidateFixture {
        child: std::process::Child,
        directory: PathBuf,
    }
    impl Drop for CandidateFixture {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
    let directory = std::env::temp_dir().join(format!(
        "launcher-argv0-candidate-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&directory).unwrap();
    let candidate = directory.join("bash");
    std::fs::copy("/usr/bin/bash", &candidate).unwrap();
    // Launch a known system sleep, not the candidate. argv[0] deliberately
    // refers to a different image, proving it must not become running proof.
    let child = Command::new("/usr/bin/sleep")
        .arg0(&candidate)
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut fixture = CandidateFixture { child, directory };
    wait_for_fixture_argv0(&mut fixture.child, &candidate);
    let target = ProcessVersionTarget {
        pid: fixture.child.id() as i32,
        executable: candidate.clone(),
        launch_context: ProcessLaunchContext {
            raw_argv0: Some(candidate.clone()),
            executable_unavailable: Some("Permission denied reading process executable"),
        },
        program: Some("systemd".into()),
        application_entry: None,
        window_declared_entry: false,
    };
    let initial_argv0 = process_argv0(target.pid);
    let result = probe_version_checked(&target, || true);
    assert_eq!(
        result.on_disk_candidate,
        Some(candidate),
        "reason={:?}; initial argv0={initial_argv0:?}; current argv0={:?}; child status={:?}",
        result.on_disk_candidate_reason,
        process_argv0(target.pid),
        fixture.child.try_wait()
    );
    assert_eq!(
        result.running_unavailable,
        target.launch_context.executable_unavailable
    );
    assert!(result.version.is_none() && result.build_id.is_none());
    assert!(result.running_latest_binary.is_none());
    assert_eq!(result.process_build_is_current(), None);
    assert!(
        result
            .latest_version
            .as_deref()
            .is_some_and(|value| value.contains("bash"))
    );
    assert_eq!(
        result.latest_build_id,
        probe_build_id(&File::open(&target.executable).unwrap())
    );
    assert!(
        result
            .on_disk_candidate_reason
            .as_deref()
            .unwrap()
            .contains("not verified")
    );
    assert!(result.installation.is_some());
    let rejected = probe_version_checked(&target, || false);
    assert!(rejected.latest_build_id.is_none() && rejected.on_disk_candidate.is_none());
    let mut mismatched = target.clone();
    mismatched.executable = "/usr/bin/bash".into();
    mismatched.launch_context.raw_argv0 = Some(mismatched.executable.clone());
    let rejected = probe_version_checked(&mismatched, || true);
    assert!(rejected.latest_build_id.is_none() && rejected.on_disk_candidate.is_none());
    let calls = std::cell::Cell::new(0);
    let changed = probe_version_checked(&target, || {
        calls.set(calls.get() + 1);
        calls.get() == 1
    });
    assert!(changed.latest_build_id.is_none() && changed.on_disk_candidate.is_none());
    assert!(changed.package.is_none() && changed.progs_metadata.description.is_none());
    // An absolute argv[0] is not a license to execute a script or to block
    // on a device/FIFO. Its file must be independently pinned as ELF.
    let marker = fixture.directory.join("must-not-be-created");
    std::fs::write(
        &target.executable,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    let rejected = probe_version_checked(&target, || true);
    assert!(rejected.latest_build_id.is_none() && rejected.on_disk_candidate.is_none());
    assert!(!marker.exists());
    std::fs::remove_file(&target.executable).unwrap();
    let path = std::ffi::CString::new(target.executable.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let started = Instant::now();
    let rejected = probe_version_checked(&target, || true);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(rejected.on_disk_candidate.is_none());
}

#[test]
fn python_runtime_launch_keeps_exact_venv_argv0_without_claiming_a_different_image() {
    use std::os::unix::fs::symlink;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    struct RuntimeFixture {
        child: std::process::Child,
        directory: PathBuf,
    }
    impl Drop for RuntimeFixture {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
    let directory = std::env::temp_dir().join(format!(
        "launcher-venv-route-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(directory.join(".venv/bin")).unwrap();
    let launcher = directory.join(".venv/bin/python3");
    symlink("/usr/bin/python3", &launcher).unwrap();
    let child = Command::new("/usr/bin/python3")
        .arg0(&launcher)
        .args(["-c", "import sys; sys.stdin.buffer.read()"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut fixture = RuntimeFixture { child, directory };
    wait_for_fixture_argv0(&mut fixture.child, &launcher);
    let target = ProcessVersionTarget {
        pid: fixture.child.id() as i32,
        executable: std::fs::read_link(format!("/proc/{}/exe", fixture.child.id())).unwrap(),
        launch_context: ProcessLaunchContext {
            raw_argv0: Some(launcher.clone()),
            executable_unavailable: None,
        },
        program: Some("python3".into()),
        application_entry: None,
        window_declared_entry: false,
    };
    let result = probe_version_checked(&target, || true);
    assert_eq!(result.runtime_name, Some("Python"));
    let launch = result.launch.unwrap();
    assert_eq!(launch.chain.first(), Some(&launcher));
    assert_eq!(launch.executable.as_ref(), Some(&target.executable));
    assert!(
        launch
            .identification
            .contains("original process launch route is not proven")
    );
    let expected = std::fs::metadata(&target.executable).unwrap();
    let recorded = process_launch_from_argv0(&target, &expected).unwrap();
    std::fs::remove_file(&launcher).unwrap();
    symlink("/usr/bin/sleep", &launcher).unwrap();
    assert!(!recorded.unchanged());
    assert!(process_launch_from_argv0(&target, &expected).is_none());
    let mut mismatched = target.clone();
    mismatched.launch_context.raw_argv0 = Some("/usr/bin/python3".into());
    assert!(process_launch_from_argv0(&mismatched, &expected).is_none());
}

#[test]
fn exited_process_keeps_disk_metadata_without_claiming_a_running_binary() {
    let target = ProcessVersionTarget {
        pid: i32::MAX,
        executable: std::env::current_exe().unwrap(),
        launch_context: ProcessLaunchContext::default(),
        program: None,
        application_entry: None,
        window_declared_entry: false,
    };
    let result = probe_version(&target);
    assert!(
        result.installation.is_some(),
        "path metadata was lost when the PID exited"
    );
    assert!(result.uncompiled_changes.is_some());
    assert!(result.version.is_none());
    assert!(result.build_id.is_none());
    assert!(result.running_latest_binary.is_none());
    assert_eq!(
        result.running_unavailable,
        Some("process exited before inspection")
    );
}

#[test]
fn identity_change_during_inspection_discards_only_running_metadata() {
    let target = ProcessVersionTarget {
        pid: std::process::id() as i32,
        executable: std::fs::read_link("/proc/self/exe").unwrap(),
        launch_context: ProcessLaunchContext::default(),
        program: None,
        application_entry: None,
        window_declared_entry: false,
    };
    let checks = std::cell::Cell::new(0);
    let result = probe_version_checked(&target, || {
        checks.set(checks.get() + 1);
        checks.get() == 1
    });
    assert_eq!(checks.get(), 2);
    assert_eq!(
        result.running_unavailable,
        Some("process exited or changed during inspection")
    );
    assert!(result.installation.is_some());
    assert!(result.uncompiled_changes.is_some());
    assert!(result.version.is_none());
    assert!(result.build_id.is_none());
    assert!(result.running_latest_binary.is_none());
}

#[test]
#[ignore = "read-only Arch package ownership integration; optional APPLICATIONLAUNCHER_TEST_PACKAGE_COMPILATION_IMAGE must name the package-owned true executable"]
fn package_managed_compilation_status_is_consistent_across_native_info_consumers() {
    let executable = std::env::var_os("APPLICATIONLAUNCHER_TEST_PACKAGE_COMPILATION_IMAGE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/true"));
    assert_eq!(executable.file_name(), Some(std::ffi::OsStr::new("true")));
    let file = File::open(&executable).unwrap();
    let proof = installation::installed_package_image(&executable, &file)
        .expect("fixture must be a current exact package-owned native true image");
    let expected = "Not applicable (package-managed installation)";
    let inspect = |executable: PathBuf| {
        let target = ProcessVersionTarget {
            pid: -1,
            executable: executable.clone(),
            launch_context: ProcessLaunchContext::default(),
            program: Some("true".into()),
            application_entry: None,
            window_declared_entry: false,
        };
        let process = probe_version_checked(&target, || false);
        let application = inspect_application(
            executable.to_str().unwrap(),
            Path::new("/nonexistent/compilation-status-test.desktop"),
        );
        assert!(process.running_unavailable.is_some());
        assert!(process.version.is_none() && process.build_id.is_none());
        assert_eq!(process.process_build_is_current(), None);
        // No running process is attached. The package-owned on-disk true
        // may use its bounded --version recipe; the unmanaged copy cannot.
        (process, application)
    };
    let (process, application) = inspect(executable.clone());
    assert_eq!(
        process.uncompiled_changes.as_deref(),
        Some(expected),
        "{process:?}"
    );
    assert_eq!(
        application.uncompiled_changes.as_deref(),
        Some(expected),
        "{application:?}"
    );
    assert!(proof.unchanged(&file));

    struct CopyFixture(PathBuf);
    impl Drop for CopyFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let fixture = CopyFixture(std::env::temp_dir().join(format!(
        "launcher-package-compilation-{}-{nonce}",
        std::process::id()
    )));
    std::fs::create_dir(&fixture.0).unwrap();
    let copied = fixture.0.join("true");
    std::fs::copy(&executable, &copied).unwrap();
    assert!(
        installation::installed_package_image(&copied, &File::open(&copied).unwrap()).is_none()
    );
    let (process, application) = inspect(copied);
    assert_ne!(
        process.uncompiled_changes.as_deref(),
        Some(expected),
        "{process:?}"
    );
    assert_ne!(
        application.uncompiled_changes.as_deref(),
        Some(expected),
        "{application:?}"
    );
    applicationlauncher::diagnostic_log!(
        "native process and ApplicationInfo compilation status: exact package image=N/A; identical unmanaged true copy is not N/A; no wrapper or unmanaged image executed"
    );
}

#[test]
#[ignore = "Arch coreutils integration; requires APPLICATIONLAUNCHER_TEST_COREUTILS_VERSION, starts only an owned cat stdin fixture and bounded cat --version probes"]
fn package_owned_cat_versions_and_compilation_status_reach_native_info_consumers() {
    use std::process::Stdio;

    let version = std::env::var("APPLICATIONLAUNCHER_TEST_COREUTILS_VERSION")
        .expect("provide the independently established upstream GNU coreutils version");
    assert!(!version.is_empty() && !version.chars().any(char::is_whitespace));
    let expected_version = format!("cat (GNU coreutils) {version}");
    let executable = PathBuf::from("/usr/bin/cat");
    let file = File::open(&executable).unwrap();
    let proof = installation::installed_package_image(&executable, &file)
        .expect("fixture must be the exact current package-owned native cat image");
    assert!(proof.package.starts_with("coreutils "), "{proof:?}");

    struct OwnedCat(std::process::Child);
    impl Drop for OwnedCat {
        fn drop(&mut self) {
            // This guard owns the only persistent process started by the
            // test. Never attach, write to, or terminate a user's cat.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = OwnedCat(
        Command::new(&executable)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_fixture_argv0(&mut child.0, &executable);
    let pid = child.0.id() as i32;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let identity = crate::models::ProcessIdentity {
        pid,
        start_ticks: stat[stat.rfind(')').unwrap() + 1..]
            .split_whitespace()
            .nth(19)
            .unwrap()
            .parse()
            .unwrap(),
    };
    let pinned = std::fs::metadata(format!("/proc/{pid}/exe")).unwrap();
    let current = || {
        crate::windows::process_tree::process_identity_is_current(
            identity,
            Some((pinned.dev(), pinned.ino())),
        )
    };
    assert!(current() && proof.unchanged(&file));
    let target = ProcessVersionTarget {
        pid,
        executable: executable.clone(),
        launch_context: ProcessLaunchContext::default(),
        program: Some("cat".into()),
        application_entry: None,
        window_declared_entry: false,
    };
    let process = probe_version_checked(&target, current);
    assert_eq!(process.running_unavailable, None, "{process:?}");
    assert_eq!(
        process.version.as_deref(),
        Some(expected_version.as_str()),
        "{process:?}"
    );
    assert_eq!(process.latest_version, process.version, "{process:?}");
    assert_eq!(process.version_reason, None, "{process:?}");
    assert_eq!(process.latest_version_reason, None, "{process:?}");
    assert!(process.build_id.is_some(), "{process:?}");
    assert_eq!(process.latest_build_id, process.build_id, "{process:?}");
    assert_eq!(
        process.process_build_is_current(),
        Some(true),
        "{process:?}"
    );
    assert_eq!(process.package.as_deref(), Some(proof.package.as_str()));
    let expected_compilation = "Not applicable (package-managed installation)";
    assert_eq!(
        process.uncompiled_changes.as_deref(),
        Some(expected_compilation),
        "{process:?}"
    );

    let application = inspect_application(
        executable.to_str().unwrap(),
        Path::new("/nonexistent/coreutils-version-test.desktop"),
    );
    assert_eq!(
        application.version.as_deref(),
        Some(expected_version.as_str()),
        "{application:?}"
    );
    assert_eq!(application.version_reason, None, "{application:?}");
    assert_eq!(application.build_id, process.build_id, "{application:?}");
    assert_eq!(application.package, process.package, "{application:?}");
    assert_eq!(
        application.uncompiled_changes.as_deref(),
        Some(expected_compilation),
        "{application:?}"
    );

    let stale = probe_version_checked(&target, || false);
    assert!(stale.running_unavailable.is_some(), "{stale:?}");
    assert!(stale.version.is_none() && stale.build_id.is_none());
    assert_eq!(stale.process_build_is_current(), None, "{stale:?}");
    assert_eq!(stale.latest_version, process.latest_version, "{stale:?}");
    assert!(current() && proof.unchanged(&file));
    assert!(child.0.try_wait().unwrap().is_none());
    applicationlauncher::diagnostic_log!(
        "owned cat: running={:?}; disk={:?}; package={:?}; compilation=N/A; stale process retains only disk evidence",
        process.version,
        process.latest_version,
        process.package
    );
}

#[test]
#[ignore = "read-only installed bwrap and Progs inventory checks; requires this system's package metadata"]
fn installed_bwrap_metadata_survives_process_exit() {
    let target = ProcessVersionTarget {
        pid: i32::MAX,
        executable: "/usr/bin/bwrap".into(),
        launch_context: ProcessLaunchContext::default(),
        program: Some("bwrap".into()),
        application_entry: None,
        window_declared_entry: false,
    };
    let result = probe_version(&target);
    assert!(
        result
            .installation
            .as_deref()
            .unwrap()
            .contains("Pacman Dependency")
    );
    assert!(
        result
            .package
            .as_deref()
            .unwrap()
            .starts_with("bubblewrap ")
    );
    assert_eq!(
        result.progs_metadata.description.as_deref(),
        Some("Unprivileged sandboxing tool")
    );
    assert!(
        result
            .progs_metadata
            .capabilities
            .as_deref()
            .unwrap()
            .starts_with("CLI")
    );
    assert!(
        result
            .latest_version
            .as_deref()
            .unwrap()
            .starts_with("bubblewrap ")
    );
    assert!(result.latest_build_id.is_some());
    assert!(result.version.is_none() && result.build_id.is_none());
    let latest_package = available::query(result.package_target.as_ref().unwrap()).display();
    assert!(latest_package.contains("/bubblewrap "), "{latest_package}");
    applicationlauncher::diagnostic_log!(
        "installation={:?}; package={:?}; description={:?}; capabilities={:?}; disk_version={:?}; disk_build_id={:?}; latest_package={latest_package}; running_unavailable={:?}",
        result.installation,
        result.package,
        result.progs_metadata.description,
        result.progs_metadata.capabilities,
        result.latest_version,
        result.latest_build_id,
        result.running_unavailable
    );
}

#[test]
fn renamed_running_image_recovers_installation_without_a_backup_filename_pattern() {
    use std::process::Stdio;

    struct PrivateProcess {
        child: std::process::Child,
        directory: PathBuf,
    }
    impl Drop for PrivateProcess {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
    for (name, arguments, runtime) in [
        (
            "bash",
            &[
                "--noprofile",
                "--norc",
                "-c",
                "while IFS= read -r line; do :; done",
            ][..],
            None,
        ),
        (
            "python3",
            &["-c", "import sys; sys.stdin.buffer.read()"][..],
            Some("Python"),
        ),
    ] {
        let directory = std::env::temp_dir().join(format!(
            "al-renamed-image-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let published = directory.join(name);
        std::fs::copy(format!("/usr/bin/{name}"), &published).unwrap();
        let expected_running_id = probe_build_id(&File::open(&published).unwrap());
        let deadline = Instant::now() + Duration::from_secs(2);
        let child = loop {
            match Command::new(&published)
                .args(arguments)
                .env_clear()
                .env("LC_ALL", "C")
                .current_dir(&directory)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => break child,
                Err(error)
                    if error.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("private {name} did not start: {error}"),
            }
        };
        let process = PrivateProcess { child, directory };
        let proc_exe = format!("/proc/{}/exe", process.child.id());
        let deadline = Instant::now() + Duration::from_secs(2);
        while std::fs::read_link(&proc_exe).ok().as_deref() != Some(&published)
            || std::fs::read_to_string(format!("/proc/{}/comm", process.child.id()))
                .ok()
                .as_deref()
                .map(str::trim_end)
                != Some(name)
        {
            assert!(Instant::now() < deadline, "private {name} did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        let retained = process
            .directory
            .join("retired-image-with-no-conventional-suffix");
        std::fs::rename(&published, &retained).unwrap();
        std::fs::remove_file(&retained).unwrap();
        std::fs::copy("/usr/bin/sleep", &published).unwrap();
        let expected_installed_id = probe_build_id(&File::open(&published).unwrap());
        assert_ne!(expected_running_id, expected_installed_id);
        let target = ProcessVersionTarget {
            pid: process.child.id() as i32,
            executable: std::fs::read_link(&proc_exe).unwrap(),
            launch_context: ProcessLaunchContext::default(),
            program: Some(name.into()),
            application_entry: None,
            window_declared_entry: false,
        };
        let result = probe_version(&target);
        assert_eq!(result.build_id, expected_running_id, "{result:?}");
        assert_eq!(result.latest_build_id, expected_installed_id, "{result:?}");
        assert_eq!(result.runtime_name, runtime);
        let header = probe_header_checked(&target, || true);
        assert_eq!(header.runtime_name, runtime);
        if runtime.is_some() {
            assert!(result.process_build_is_current().is_none());
            assert!(header.process_build_is_current().is_none());
        }
        let launch = result.launch.as_ref().unwrap();
        assert_eq!(launch.executable.as_ref(), Some(&published));
        assert_eq!(launch.chain.first(), Some(&published));
        assert!(
            launch.identification.contains("process launch"),
            "{launch:?}"
        );
        assert!(!launch.identification.contains("installation symlink"));

        // Losing the captured process identity must not authorize this recovery.
        let changed = probe_version_checked(&target, || false);
        assert!(changed.build_id.is_none());
        assert!(changed.latest_build_id.is_none());
    }
}

#[test]
fn replaced_binary_reports_the_pinned_running_version_not_the_replacement() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    struct PrivateProcess {
        child: std::process::Child,
        directory: PathBuf,
    }
    impl Drop for PrivateProcess {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!("al-version-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("bash");
    std::fs::copy(
        applicationlauncher::process::executable_path("bash").unwrap(),
        &path,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let child = loop {
        match Command::new(&path)
            .args([
                "--noprofile",
                "--norc",
                "-c",
                "while IFS= read -r line; do :; done",
            ])
            .env_remove("BASH_ENV")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => break child,
            // Parallel subprocess tests can briefly inherit the copy's
            // writable descriptor before exec closes it.
            Err(error)
                if error.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("private bash did not start: {error}"),
        }
    };
    let process = PrivateProcess { child, directory };
    let deadline = Instant::now() + Duration::from_secs(2);
    while std::fs::read_link(format!("/proc/{}/exe", process.child.id()))
        .ok()
        .as_deref()
        != Some(path.as_path())
    {
        assert!(Instant::now() < deadline, "private bash did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"not the running ELF binary").unwrap();
    let target = ProcessVersionTarget {
        pid: process.child.id() as i32,
        executable: path.clone(),
        launch_context: ProcessLaunchContext::default(),
        program: None,
        application_entry: None,
        window_declared_entry: false,
    };
    let version = probe_version(&target);
    assert!(
        version
            .version
            .as_deref()
            .is_some_and(|value| value.contains("bash") && value.contains("version")),
        "{version:?}"
    );
    assert!(version.latest_version.is_none());
    assert!(version.running_latest_binary.is_none());
    assert!(version.build_id.is_some());

    // Changing only the disk image must refresh the latest version even
    // though the process keeps running the same deleted bash executable.
    std::fs::remove_file(&path).unwrap();
    std::fs::copy(
        applicationlauncher::process::executable_path("bash").unwrap(),
        &path,
    )
    .unwrap();
    let updated = probe_version(&target);
    assert_eq!(updated.version, version.version);
    assert_eq!(updated.latest_version, version.version);
    assert_eq!(updated.build_id, version.build_id);
    assert_eq!(updated.latest_build_id, version.build_id);
    // A fixture's retained off-PATH path is inspectable, but does not prove
    // which installation the user currently publishes by command name.
    assert_eq!(updated.running_latest_binary, None);
    let header = probe_header_checked(&target, || true);
    assert_eq!(header.process_build_is_current(), None);
    assert!(header.version.is_none() && header.latest_version.is_none());
    assert!(header.package.is_none() && header.package_target.is_none());
    assert!(header.uncompiled_changes.is_none());

    std::fs::remove_file(&path).unwrap();
    std::fs::copy(
        applicationlauncher::process::executable_path("python3").unwrap(),
        &path,
    )
    .unwrap();
    let different = probe_version(&target);
    assert_eq!(different.version, version.version);
    assert!(different.latest_build_id.is_some());
    assert_ne!(different.latest_version, different.version);
    assert_ne!(different.latest_build_id, different.build_id);
    assert_eq!(different.running_latest_binary, None);
    assert_eq!(
        probe_header_checked(&target, || true).process_build_is_current(),
        None
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ntouch '{}'\n",
            process.directory.join("MUST_NOT_RUN").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let wrapper = probe_version(&target);
    assert_eq!(wrapper.version, version.version);
    assert!(wrapper.latest_version.is_none());
    assert!(wrapper.running_latest_binary.is_none());
    assert!(!process.directory.join("MUST_NOT_RUN").exists());
}

#[test]
#[ignore = "passive exact old-process/current-publication regression; requires APPLICATIONLAUNCHER_TEST_MOUSEPAD_PID and APPLICATIONLAUNCHER_TEST_COPYQ_PID"]
fn running_mousepad_and_copyq_keep_old_versions_separate_from_current_published_builds() {
    for (
        variable,
        program,
        reported_start_ticks,
        running_version,
        running_id,
        latest_version,
        latest_id,
    ) in [
        (
            "APPLICATIONLAUNCHER_TEST_MOUSEPAD_PID",
            "mousepad",
            10678260,
            "Mousepad 0.7.0-dev-92e61131",
            "d1e2863bbd5acdbd5fe2af8f375c4b18b91cd008",
            "Mousepad 0.7.0-fork0.0.3-1",
            "72ceb10d59517c3b182c18591a405d31e223c7c1",
        ),
        (
            "APPLICATIONLAUNCHER_TEST_COPYQ_PID",
            "copyq",
            380944273,
            "CopyQ 15.0.0.21-gfb3f9622",
            "7a61e14139b9167dec2b45f7d1392cfa8cd574fc",
            "CopyQ 15.0.0-fork0.0.3-1",
            "555d2d63246ee86007cae3220be8b98f20539c39",
        ),
    ] {
        let pid = std::env::var(variable)
            .expect("provide the explicit unchanged fixture process PID")
            .parse::<i32>()
            .unwrap();
        assert!(pid > 0);
        let start_ticks = std::env::var(format!("{variable}_START_TICKS"))
            .ok()
            .map(|value| value.parse::<u64>().unwrap())
            .unwrap_or(reported_start_ticks);
        let identity = crate::models::ProcessIdentity { pid, start_ticks };
        let path = PathBuf::from(format!("/proc/{pid}/exe"));
        let executable = std::fs::read_link(&path).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let executable_identity = Some((metadata.dev(), metadata.ino()));
        let current = || {
            crate::windows::process_tree::process_identity_is_current(identity, executable_identity)
        };
        assert!(
            current(),
            "{program} fixture process changed or PID was reused"
        );
        let target = ProcessVersionTarget {
            pid,
            executable,
            launch_context: ProcessLaunchContext::default(),
            program: Some(program.into()),
            application_entry: None,
            window_declared_entry: false,
        };
        let result = probe_version_checked(&target, current);
        assert_eq!(result.running_unavailable, None, "{result:?}");
        assert_eq!(
            result.version.as_deref(),
            Some(running_version),
            "{result:?}"
        );
        assert_eq!(result.build_id.as_deref(), Some(running_id), "{result:?}");
        assert_eq!(
            result.latest_version.as_deref(),
            Some(latest_version),
            "{result:?}"
        );
        assert_eq!(
            result.latest_build_id.as_deref(),
            Some(latest_id),
            "{result:?}"
        );
        assert_eq!(result.running_latest_binary, Some(false), "{result:?}");
        assert_eq!(result.process_build_is_current(), Some(false));
        assert!(
            current(),
            "{program} fixture process changed during inspection"
        );
        applicationlauncher::diagnostic_log!(
            "{program}: running={:?} latest={:?} running_id={:?} latest_id={:?} current={:?}",
            result.version,
            result.latest_version,
            result.build_id,
            result.latest_build_id,
            result.running_latest_binary
        );
    }
}

#[test]
#[ignore = "controlled exact-image Fish regression; requires APPLICATIONLAUNCHER_TEST_FISH_PID and an explicit local probe grant"]
fn trusted_fish_keeps_deleted_running_version_separate_from_current_installation() {
    let pid = std::env::var("APPLICATIONLAUNCHER_TEST_FISH_PID")
        .expect("provide the exact reported Fish PID")
        .parse::<i32>()
        .unwrap();
    let start_ticks = std::env::var("APPLICATIONLAUNCHER_TEST_FISH_START_TICKS")
        .ok()
        .map(|value| value.parse::<u64>().unwrap())
        .unwrap_or(1646497);
    let identity = crate::models::ProcessIdentity { pid, start_ticks };
    let executable = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    let pinned = std::fs::metadata(format!("/proc/{pid}/exe")).unwrap();
    let current = || {
        crate::windows::process_tree::process_identity_is_current(
            identity,
            Some((pinned.dev(), pinned.ino())),
        )
    };
    assert!(
        current(),
        "the reported Fish process changed or PID was reused"
    );
    let target = ProcessVersionTarget {
        pid,
        executable,
        launch_context: ProcessLaunchContext::default(),
        program: Some("fish".into()),
        application_entry: None,
        window_declared_entry: false,
    };
    let result = probe_version_checked(&target, current);
    assert_eq!(result.running_unavailable, None, "{result:?}");
    assert_eq!(
        result.version.as_deref(),
        Some("fish, version 4.6.0-80-g86b86596a-dirty"),
        "{result:?}"
    );
    assert_eq!(
        result.build_id.as_deref(),
        Some("43b72e74f30bc0689bbbc1707e272a298d96fd7e"),
        "{result:?}"
    );
    assert_eq!(
        result.latest_version.as_deref(),
        Some("fish, version 4.6.0-fork0.0.3-0"),
        "{result:?}"
    );
    assert_eq!(
        result.latest_build_id.as_deref(),
        Some("5a72d02d41713713ad4a102de7ac9c00281fe000"),
        "{result:?}"
    );
    assert_eq!(result.process_build_is_current(), Some(false), "{result:?}");
    assert!(
        current(),
        "the reported Fish process changed during inspection"
    );
    applicationlauncher::diagnostic_log!(
        "fish: running={:?} latest={:?} running_id={:?} latest_id={:?}",
        result.version,
        result.latest_version,
        result.build_id,
        result.latest_build_id
    );
}

#[test]
#[ignore = "requires independent PID/start/product/path/version/full-build-ID oracle in APPLICATIONLAUNCHER_TEST_HISTORICAL_PROCESS_JSON; never changes grants, inventory, permissions or applications"]
fn trusted_historical_process_keeps_independent_running_and_current_image_evidence() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Case {
        pid: i32,
        start_ticks: u64,
        product: String,
        running_path: PathBuf,
        running_version: String,
        running_build_id: String,
        latest_path: PathBuf,
        latest_version: String,
        latest_build_id: String,
    }
    let text = std::env::var("APPLICATIONLAUNCHER_TEST_HISTORICAL_PROCESS_JSON")
        .expect("explicit independent process and installed-image oracle required");
    assert!(text.len() <= 16 * 1024);
    let case: Case = serde_json::from_str(&text).expect("complete exact-image oracle schema");
    assert!(case.pid > 0 && case.start_ticks > 0);
    assert!(case.product.len() <= 64 && !case.product.is_empty());
    assert!(
        case.product
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    );
    assert!(case.running_path.is_absolute() && case.latest_path.is_absolute());
    for id in [&case.running_build_id, &case.latest_build_id] {
        assert!((16..=128).contains(&id.len()));
        assert!(id.len().is_multiple_of(2));
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
    assert_ne!(case.running_build_id, case.latest_build_id);
    assert_ne!(case.running_version, case.latest_version);
    let identity = crate::models::ProcessIdentity {
        pid: case.pid,
        start_ticks: case.start_ticks,
    };
    let proc_path = PathBuf::from(format!("/proc/{}/exe", case.pid));
    let executable = std::fs::read_link(&proc_path).unwrap();
    assert_eq!(clean_executable(&executable), case.running_path);
    let pinned = std::fs::metadata(&proc_path).unwrap();
    let current = || {
        crate::windows::process_tree::process_identity_is_current(
            identity,
            Some((pinned.dev(), pinned.ino())),
        )
    };
    assert!(current(), "fixture process changed or PID was reused");
    let disk_identity = |metadata: &std::fs::Metadata| {
        (
            metadata.dev(),
            metadata.ino(),
            metadata.len(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        )
    };
    let disk_before = disk_identity(&std::fs::metadata(&case.latest_path).unwrap());
    assert_ne!((pinned.dev(), pinned.ino()), (disk_before.0, disk_before.1));
    let target = ProcessVersionTarget {
        pid: case.pid,
        executable,
        launch_context: ProcessLaunchContext::default(),
        program: Some(case.product),
        application_entry: None,
        window_declared_entry: false,
    };
    let result = probe_version_checked(&target, current);
    assert_eq!(result.running_unavailable, None, "{result:?}");
    assert_eq!(
        result.version.as_deref(),
        Some(case.running_version.as_str()),
        "{result:?}"
    );
    assert_eq!(
        result.build_id.as_deref(),
        Some(case.running_build_id.as_str()),
        "{result:?}"
    );
    assert_eq!(
        result.latest_version.as_deref(),
        Some(case.latest_version.as_str()),
        "{result:?}"
    );
    assert_eq!(
        result.latest_build_id.as_deref(),
        Some(case.latest_build_id.as_str()),
        "{result:?}"
    );
    assert_eq!(
        result.version_source,
        Some(program_metadata::executable::VersionSource::VerifiedInstallationProbe),
        "the retained running version must have its own exact-image query evidence: {result:?}"
    );
    assert_eq!(result.running_latest_binary, Some(false), "{result:?}");
    assert_eq!(result.process_build_is_current(), Some(false), "{result:?}");
    assert_eq!(
        result
            .launch
            .as_ref()
            .and_then(|launch| launch.executable.as_deref()),
        Some(case.latest_path.as_path()),
        "latest metadata must follow the independently identified installation: {result:?}"
    );
    assert!(current(), "fixture process changed during inspection");
    assert_eq!(
        clean_executable(&std::fs::read_link(&proc_path).unwrap()),
        case.running_path
    );
    assert_eq!(
        disk_identity(&std::fs::metadata(&case.latest_path).unwrap()),
        disk_before
    );
    eprintln!(
        "historical pid={}: running={:?} latest={:?} running_id={:?} latest_id={:?} current={:?}",
        case.pid,
        result.version,
        result.latest_version,
        result.build_id,
        result.latest_build_id,
        result.process_build_is_current()
    );
}

#[test]
#[ignore = "passive installed-image/header inspection; requires APPLICATIONLAUNCHER_TEST_PACKAGE_IMAGE_PROCESSES=pid:start_ticks,... and optional APPLICATIONLAUNCHER_TEST_PACKAGE_DESKTOP_FILE"]
fn package_owned_off_path_process_headers_use_independent_image_proofs() {
    let processes = std::env::var("APPLICATIONLAUNCHER_TEST_PACKAGE_IMAGE_PROCESSES")
        .expect("provide explicitly captured pid:start_ticks pairs");
    let entry = std::env::var_os("APPLICATIONLAUNCHER_TEST_PACKAGE_DESKTOP_FILE")
        .map(PathBuf::from)
        .map(|desktop_file_path| {
            let entry = program_metadata::desktop::read(
                &desktop_file_path,
                None,
                Instant::now() + Duration::from_millis(200),
            )
            .unwrap();
            crate::models::AppInfo {
                name: entry.name.expect("desktop Name"),
                exec: entry.exec.expect("desktop Exec"),
                desktop_file_path,
                icon_path: None,
                comment: entry.comment,
                is_settings_module: false,
            }
        });
    for process in processes.split(',') {
        let (pid, ticks) = process.split_once(':').expect("expected pid:start_ticks");
        let identity = crate::models::ProcessIdentity {
            pid: pid.parse().unwrap(),
            start_ticks: ticks.parse().unwrap(),
        };
        let proc_exe = PathBuf::from(format!("/proc/{}/exe", identity.pid));
        let running = File::open(&proc_exe).unwrap();
        let metadata = running.metadata().unwrap();
        let executable = std::fs::read_link(&proc_exe).unwrap();
        let current = || {
            crate::windows::process_tree::process_identity_is_current(
                identity,
                Some((metadata.dev(), metadata.ino())),
            )
        };
        assert!(current(), "explicit process changed or PID was reused");
        let installed =
            installation::installed_process_executable(identity.pid as u32, &executable, &running)
                .unwrap();
        assert!(
            !installed.is_published(),
            "fixture must exercise the off-PATH publication gap"
        );
        let disk = File::open(&installed.path).unwrap();
        let package = installation::installed_package_image(&installed.path, &disk)
            .expect("exact current package-owned native image");
        assert!(package.unchanged(&disk));
        let target = ProcessVersionTarget {
            pid: identity.pid,
            executable,
            launch_context: ProcessLaunchContext::default(),
            program: None,
            application_entry: None,
            window_declared_entry: false,
        };
        let header = probe_header_checked(&target, current);
        assert_eq!(header.process_build_is_current(), Some(true), "{header:?}");
        assert!(
            header.version.is_none() && header.latest_version.is_none(),
            "header inspection must remain passive"
        );
        if let Some(entry) = &entry {
            let launch =
                application::process_launch(&target.executable, Some(&installed), Some(entry));
            assert!(launch.published_target_verified, "{launch:?}");
            let actual = launch
                .desktop_entry
                .as_ref()
                .expect("verified current desktop");
            assert_eq!(actual.desktop_file_path, entry.desktop_file_path);
            let fresh = program_metadata::desktop::read(
                &actual.desktop_file_path,
                program_metadata::desktop::current_locale().as_deref(),
                Instant::now() + Duration::from_millis(200),
            )
            .unwrap();
            assert_eq!(Some(actual.name.as_str()), fresh.name.as_deref());
            assert_eq!(Some(actual.exec.as_str()), fresh.exec.as_deref());
            assert_eq!(actual.comment, fresh.comment);
            assert!(actual.icon_path.as_ref().is_none_or(|path| path.is_file()));
        }
        assert_eq!(
            probe_header_checked(&target, || false).process_build_is_current(),
            None
        );
        assert!(current() && package.unchanged(&disk));
        applicationlauncher::diagnostic_log!(
            "pid={} native_package={:?} header_current={:?}; no application or wrapper executed",
            identity.pid,
            package.package,
            header.process_build_is_current()
        );
    }
}

#[test]
#[ignore = "existing SSH tunnel metadata only; requires APPLICATIONLAUNCHER_TEST_SSH_PID, _START_TICKS, _VERSION and _BUILD_ID; may run only the trusted fixed ssh -V recipe"]
fn reported_ssh_keeps_exact_product_version_and_direct_tool_roles_without_touching_the_tunnel() {
    let pid: i32 = std::env::var("APPLICATIONLAUNCHER_TEST_SSH_PID")
        .expect("explicit existing SSH PID")
        .parse()
        .unwrap();
    let identity = crate::models::ProcessIdentity {
        pid,
        start_ticks: std::env::var("APPLICATIONLAUNCHER_TEST_SSH_START_TICKS")
            .expect("independently captured process start ticks")
            .parse()
            .unwrap(),
    };
    let pinned = std::fs::metadata(format!("/proc/{pid}/exe")).unwrap();
    let current = || {
        crate::windows::process_tree::process_identity_is_current(
            identity,
            Some((pinned.dev(), pinned.ino())),
        )
    };
    assert!(current());
    let cmdline_before = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap();
    let executable = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    assert_eq!(executable, Path::new("/usr/bin/ssh"));
    let expected = format!(
        "OpenSSH_{}",
        std::env::var("APPLICATIONLAUNCHER_TEST_SSH_VERSION").unwrap()
    );
    let expected_id = std::env::var("APPLICATIONLAUNCHER_TEST_SSH_BUILD_ID").unwrap();
    let process = probe_version_checked(
        &ProcessVersionTarget {
            pid,
            executable: executable.clone(),
            launch_context: ProcessLaunchContext::default(),
            program: Some("ssh".into()),
            application_entry: None,
            window_declared_entry: false,
        },
        current,
    );
    assert_eq!(
        process.version.as_deref(),
        Some(expected.as_str()),
        "{process:?}"
    );
    assert_eq!(process.latest_version, process.version);
    assert_eq!(process.build_id.as_deref(), Some(expected_id.as_str()));
    assert_eq!(process.latest_build_id, process.build_id);
    assert_eq!(process.process_build_is_current(), Some(true));
    assert!(process.package.as_deref().unwrap().starts_with("openssh "));
    assert!(
        process
            .installation
            .as_deref()
            .unwrap()
            .starts_with("[PET]")
    );
    assert!(
        process
            .progs_metadata
            .package_type
            .as_deref()
            .unwrap()
            .starts_with("[PEP]")
    );
    let capabilities = process.progs_metadata.capabilities.as_deref().unwrap();
    let tags = capabilities.split("  •").next().unwrap();
    assert!(tags.split(" · ").any(|tag| tag == "CLI"), "{capabilities}");
    assert!(
        tags.split(" · ").any(|tag| tag == "SERVICE"),
        "the reported host has direct SSH tunnel units: {capabilities}"
    );
    assert!(
        !tags
            .split(" · ")
            .any(|tag| matches!(tag, "JOB" | "GUI" | "LIB")),
        "sibling capabilities must not leak: {capabilities}"
    );
    assert!(
        process
            .uncompiled_changes
            .as_deref()
            .unwrap()
            .starts_with("Not applicable")
    );
    let application = inspect_application(
        executable.to_str().unwrap(),
        Path::new("/nonexistent/ssh-version-test.desktop"),
    );
    assert_eq!(application.version.as_deref(), Some(expected.as_str()));
    assert_eq!(
        application.metadata.capabilities.as_deref(),
        Some(capabilities)
    );
    assert_eq!(
        std::fs::read(format!("/proc/{pid}/cmdline")).unwrap(),
        cmdline_before
    );
    assert!(current(), "the original SSH tunnel must remain untouched");
    applicationlauncher::diagnostic_log!(
        "version={:?}; installation={:?}; capabilities={capabilities}; original PID/start/image unchanged",
        process.version,
        process.installation
    );
}

#[test]
#[ignore = "read-only Codex helper integration; requires APPLICATIONLAUNCHER_TEST_CODEX_HOST_PID, _START_TICKS, _VERSION, _BUILD_ID and _CHECKOUT; optional _NEWER_INPUT independently identifies a newer recorded configuration file"]
fn reported_codex_helper_preserves_pinned_version_source_and_missing_generated_evidence() {
    let pid: i32 = std::env::var("APPLICATIONLAUNCHER_TEST_CODEX_HOST_PID")
        .expect("explicit fixture PID")
        .parse()
        .unwrap();
    let identity = crate::models::ProcessIdentity {
        pid,
        start_ticks: std::env::var("APPLICATIONLAUNCHER_TEST_CODEX_HOST_START_TICKS")
            .expect("independently captured start ticks")
            .parse()
            .unwrap(),
    };
    let current = || crate::windows::process_tree::process_identity_is_current(identity, None);
    assert!(current(), "the original helper must still be running");
    let executable = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    assert!(
        executable
            .as_os_str()
            .as_encoded_bytes()
            .ends_with(b" (deleted)")
    );
    let disk_path = clean_executable(&executable);
    let expected_version = format!(
        "codex-code-mode-host {}",
        std::env::var("APPLICATIONLAUNCHER_TEST_CODEX_HOST_VERSION").unwrap()
    );
    let expected_id = std::env::var("APPLICATIONLAUNCHER_TEST_CODEX_HOST_BUILD_ID").unwrap();
    let expected_root = std::fs::canonicalize(
        std::env::var_os("APPLICATIONLAUNCHER_TEST_CODEX_HOST_CHECKOUT").unwrap(),
    )
    .unwrap();
    let result = probe_version(&ProcessVersionTarget {
        pid,
        executable,
        program: crate::windows::read_process_stat(pid).map(|stat| stat.name),
        launch_context: ProcessLaunchContext::default(),
        application_entry: None,
        window_declared_entry: false,
    });
    assert_eq!(
        result.version.as_deref(),
        Some(expected_version.as_str()),
        "{result:?}"
    );
    assert_eq!(
        result.latest_version, result.version,
        "the separately inspected disk image has the same embedded version"
    );
    assert_eq!(result.build_id.as_deref(), Some(expected_id.as_str()));
    assert_eq!(result.latest_build_id, result.build_id);
    assert!(result.installation.as_deref().unwrap().starts_with("[FRK]"));
    assert_eq!(
        result.progs_metadata.source_checkout.as_deref(),
        Some(expected_root.as_path())
    );
    assert_eq!(
        result.progs_metadata.description.as_deref(),
        Some("Codex code-mode host")
    );
    assert!(
        result
            .progs_metadata
            .capabilities
            .as_deref()
            .unwrap()
            .starts_with("CLI")
    );
    assert!(
        result.package.is_none(),
        "a source helper is not a package-managed executable"
    );
    let changes = result.uncompiled_changes.as_deref().unwrap();
    let report = program_metadata::build_status::inspect_artifact(
        &disk_path,
        Some(&expected_root),
        std::time::Instant::now() + std::time::Duration::from_millis(1500),
    );
    applicationlauncher::diagnostic_log!(
        "recorded input evidence: {:?}; {}",
        report.newer_files,
        report.explanation
    );
    assert_eq!(report.missing_count, 1);
    if let Some(newer) = std::env::var_os("APPLICATIONLAUNCHER_TEST_CODEX_HOST_NEWER_INPUT") {
        let newer = std::fs::canonicalize(newer).unwrap();
        assert!(newer.starts_with(&expected_root));
        let input_time = std::fs::metadata(&newer).unwrap().modified().unwrap();
        let binary_time = std::fs::metadata(&disk_path).unwrap().modified().unwrap();
        assert!(
            input_time > binary_time,
            "independent newer-input oracle must be real"
        );
        assert_eq!(report.newer_count, 1);
        assert!(report.newer_files.contains(&newer));
        assert!(changes.starts_with("1 newer · 1 missing ·"), "{changes}");
        assert!(changes.contains("1 newer · 1 missing"), "{changes}");
    } else {
        assert_eq!(report.newer_count, 0);
        assert!(changes.starts_with("0 newer · 1 missing ·"), "{changes}");
        assert!(changes.ends_with("full build status unknown"), "{changes}");
        assert!(changes.contains("0 newer · 1 missing"), "{changes}");
    }
    assert!(current());
    applicationlauncher::diagnostic_log!(
        "version={:?}; disk={:?}; type={:?}; source={:?}; changes={changes}",
        result.version,
        result.latest_version,
        result.installation,
        result.progs_metadata.source_checkout
    );
}

#[test]
#[ignore = "read-only reported uv/Python process integration; requires APPLICATIONLAUNCHER_TEST_UV_PID, _PYTHON_SOURCE_PID, their _START_TICKS, _PYTHON_SOURCE and _UV_VERSION"]
fn reported_uv_and_python_source_keep_product_runtime_and_source_evidence_separate() {
    let target = |key: &str| {
        let pid: i32 = std::env::var(key)
            .expect("explicit fixture PID")
            .parse()
            .unwrap();
        let identity = crate::models::ProcessIdentity {
            pid,
            start_ticks: std::env::var(format!("{key}_START_TICKS"))
                .expect("independently captured process start ticks")
                .parse()
                .unwrap(),
        };
        assert!(crate::windows::process_tree::process_identity_is_current(
            identity, None
        ));
        let stat = crate::windows::read_process_stat(pid).expect("fixture still running");
        (
            ProcessVersionTarget {
                pid,
                executable: std::fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
                launch_context: ProcessLaunchContext::default(),
                program: Some(stat.name),
                application_entry: None,
                window_declared_entry: false,
            },
            identity,
        )
    };
    let (uv_target, uv_start) = target("APPLICATIONLAUNCHER_TEST_UV_PID");
    let expected_uv = std::env::var("APPLICATIONLAUNCHER_TEST_UV_VERSION").unwrap();
    let uv = probe_version(&uv_target);
    assert_eq!(
        uv.version.as_deref(),
        Some(format!("uv {expected_uv}").as_str())
    );
    assert_eq!(uv.latest_version, uv.version);
    assert!(uv.build_id.is_some());
    assert_eq!(uv.latest_build_id, uv.build_id);
    assert!(uv.installation.as_deref().unwrap().starts_with("[UBI]"));
    assert!(crate::windows::process_tree::process_identity_is_current(
        uv_start, None
    ));

    let (python_target, python_start) = target("APPLICATIONLAUNCHER_TEST_PYTHON_SOURCE_PID");
    let source =
        std::fs::canonicalize(std::env::var_os("APPLICATIONLAUNCHER_TEST_PYTHON_SOURCE").unwrap())
            .unwrap();
    let python = probe_version(&python_target);
    assert_eq!(python.runtime_name, Some("Python"));
    assert!(python.version.as_deref().unwrap().starts_with("Python "));
    assert_eq!(python.latest_version, python.version);
    assert!(python.installation.as_deref().unwrap().starts_with("[UVR]"));
    assert!(
        python
            .uncompiled_changes
            .as_deref()
            .unwrap()
            .starts_with("Not applicable")
    );
    let application = python.script_application.as_ref().unwrap();
    assert_eq!(application.entry_point.as_deref(), Some(source.as_path()));
    assert!(
        python
            .application_installation
            .as_deref()
            .unwrap()
            .starts_with("[DEV]")
    );
    assert!(python.application_progs_metadata.source_checkout.is_some());
    assert!(python.application_progs_metadata.description.is_some());
    assert!(
        python
            .application_progs_metadata
            .capabilities
            .as_deref()
            .unwrap()
            .starts_with("CLI")
    );
    assert!(
        python.application_installed_metadata.is_none(),
        "an unrelated project version is not a helper version"
    );
    assert!(
        python.application_build.is_none(),
        "no startup build identity was published"
    );
    assert!(crate::windows::process_tree::process_identity_is_current(
        python_start,
        None
    ));
    applicationlauncher::diagnostic_log!(
        "uv={:?}; Python={:?}; source={}; attribution={:?}; description={:?}; capabilities={:?}",
        uv.version,
        python.version,
        source.display(),
        python.application_installation,
        python.application_progs_metadata.description,
        python.application_progs_metadata.capabilities,
    );
}

#[test]
#[ignore = "read-only cross-application acceptance; requires APPLICATIONLAUNCHER_TEST_SHARED_METADATA_JSON with independent process identities, versions and role expectations"]
fn cross_application_metadata_uses_the_shared_backend_without_losing_process_evidence() {
    #[derive(serde::Deserialize)]
    struct Case {
        pid: i32,
        start_ticks: u64,
        version: Option<String>,
        version_reason: Option<String>,
        disk_version: String,
        #[serde(default)]
        roles: Vec<String>,
        upstream: Option<String>,
        #[serde(default)]
        no_newer: bool,
        installation: Option<String>,
        uncompiled_display: Option<String>,
        description_contains: Option<String>,
    }
    let cases: Vec<Case> = serde_json::from_str(
        &std::env::var("APPLICATIONLAUNCHER_TEST_SHARED_METADATA_JSON")
            .expect("explicit existing processes and independent expected metadata"),
    )
    .unwrap();
    assert!(!cases.is_empty() && cases.len() <= 32);
    for case in cases {
        let identity = crate::models::ProcessIdentity {
            pid: case.pid,
            start_ticks: case.start_ticks,
        };
        let pinned = std::fs::metadata(format!("/proc/{}/exe", case.pid)).unwrap();
        let current = || {
            crate::windows::process_tree::process_identity_is_current(
                identity,
                Some((pinned.dev(), pinned.ino())),
            )
        };
        assert!(current());
        let command_line = std::fs::read(format!("/proc/{}/cmdline", case.pid)).unwrap();
        let target = ProcessVersionTarget {
            pid: case.pid,
            executable: std::fs::read_link(format!("/proc/{}/exe", case.pid)).unwrap(),
            launch_context: ProcessLaunchContext::default(),
            program: crate::windows::read_process_stat(case.pid).map(|stat| stat.name),
            application_entry: None,
            window_declared_entry: false,
        };
        let process = probe_version_checked(&target, current);
        assert_eq!(
            process.version.as_deref(),
            case.version.as_deref(),
            "{process:?}"
        );
        if let Some(reason) = case.version_reason {
            assert!(
                process
                    .version_reason
                    .as_deref()
                    .unwrap_or("")
                    .contains(&reason),
                "{process:?}"
            );
        } else {
            assert!(
                case.version.is_some(),
                "an expected unknown requires an independently specified reason"
            );
        }
        assert_eq!(
            process.latest_version.as_deref(),
            Some(case.disk_version.as_str()),
            "{process:?}"
        );
        for role in case.roles {
            assert!(
                process
                    .progs_metadata
                    .capabilities
                    .as_deref()
                    .unwrap_or("")
                    .split("  •")
                    .next()
                    .unwrap()
                    .split(" · ")
                    .any(|tag| tag == role),
                "missing {role}: {process:?}"
            );
        }
        if let Some(upstream) = case.upstream {
            let target = process.package_target.as_ref().unwrap();
            assert_eq!(target.name, upstream);
            assert!(target.inferred);
            assert!(
                process.package.is_none(),
                "comparison must not confer executable ownership"
            );
        }
        if case.no_newer {
            assert!(
                process
                    .uncompiled_changes
                    .as_deref()
                    .unwrap_or("")
                    .starts_with("0 newer · 0 missing ·"),
                "{process:?}"
            );
        }
        if let Some(expected) = case.installation {
            assert_eq!(
                process.installation.as_deref(),
                Some(expected.as_str()),
                "{process:?}"
            );
        }
        if let Some(expected) = case.uncompiled_display {
            assert_eq!(
                program_metadata::build_status::display_uncompiled_changes(
                    process
                        .uncompiled_changes
                        .as_deref()
                        .unwrap_or("Unavailable")
                ),
                expected,
                "{process:?}"
            );
        }
        if let Some(expected) = case.description_contains {
            assert!(
                process
                    .progs_metadata
                    .description
                    .as_deref()
                    .is_some_and(|description| description.contains(&expected)),
                "{process:?}"
            );
        }
        assert!(current(), "original process identity must remain unchanged");
        assert_eq!(
            std::fs::read(format!("/proc/{}/cmdline", case.pid)).unwrap(),
            command_line
        );
        applicationlauncher::diagnostic_log!(
            "pid={}: running={:?}; disk={:?}; installation={:?}; roles={:?}; inputs={:?}; current={:?}; original process unchanged",
            case.pid,
            process.version,
            process.latest_version,
            process.installation,
            process.progs_metadata.capabilities,
            process.uncompiled_changes,
            process.process_build_is_current()
        );
    }
}

#[test]
#[ignore = "read-only version probes; requires APPLICATIONLAUNCHER_TEST_VERSION_PIDS"]
fn live_process_versions() {
    let pids = std::env::var("APPLICATIONLAUNCHER_TEST_VERSION_PIDS")
        .expect("provide exact owner/active process PIDs");
    for pid in pids.split(',').map(|pid| pid.parse::<i32>().unwrap()) {
        let target = ProcessVersionTarget {
            pid,
            executable: std::fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
            launch_context: ProcessLaunchContext {
                raw_argv0: process_argv0(pid),
                executable_unavailable: None,
            },
            program: crate::windows::read_process_stat(pid).map(|stat| stat.name),
            application_entry: None,
            window_declared_entry: false,
        };
        let version = probe_version(&target);
        assert!(
            version.version.is_some(),
            "known running program should report its version: {pid}"
        );
        assert!(version.build_id.is_some());
        if let Some(latest) = &version.latest_build_id {
            assert_eq!(
                version.running_latest_binary,
                Some(version.build_id.as_ref() == Some(latest))
            );
        }
        applicationlauncher::diagnostic_log!(
            "pid={pid} version={:?} latest={:?} running_latest={:?} uncompiled_changes={:?} package={:?} build_id={:?} latest_build_id={:?}",
            version.version,
            version.latest_version,
            version.running_latest_binary,
            version.uncompiled_changes,
            version.package,
            version.build_id,
            version.latest_build_id
        );
        applicationlauncher::diagnostic_log!(
            "runtime={:?} application={:?} npm_target={:?} application_npm_target={:?}",
            version.runtime_name,
            version.application,
            version.npm_target,
            version.application_npm_target
        );
        applicationlauncher::diagnostic_log!(
            "current_launch={:?} hosted_launch={:?}",
            version.launch,
            version.application_launch
        );
    }
}
