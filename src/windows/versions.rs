use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
#[cfg(test)]
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

mod application;
mod available;
mod collection;
#[cfg(test)]
mod descriptor_tests;
mod development;
mod freshness;
mod installation;
mod lookup;
mod node;
mod npm;
mod pi;
mod process_probe;
use process_probe::probe_process_with_source_policy;
#[cfg(test)]
mod probe_reuse_tests;
mod script;

pub(crate) use application::{
    ApplicationInfo, ApplicationInfoUpdate, ApplicationLaunch, DesktopFileSearch,
    inspect_application,
};
#[cfg(test)]
pub(crate) use available::PackageVersionSource;
#[cfg(test)]
pub(crate) use available::fixture as available_package_fixture;
pub(crate) use available::{AvailablePackageVersion, PackageTarget};
pub(crate) use installation::ProgsMetadata;
pub(crate) use lookup::ProcessVersionCache;
pub(crate) use lookup::{PI_RECEIPT_REFRESH, SCRIPT_METADATA_REFRESH};
pub(crate) use node::NodeApplication;
pub(crate) use npm::NpmTarget;
pub(crate) use pi::{BuildStatus as PiBuildStatus, PiBuildEvidence};
pub(crate) use script::ScriptApplication;
pub(crate) fn runtime_name(name: &str) -> Option<&'static str> {
    // An interactive shell remains a native program. It becomes a script
    // runtime only after the passive argv parser finds a concrete file entry.
    script::runtime_name(name).filter(|runtime| *runtime != "Shell")
}

const CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_CACHE_ENTRIES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessVersionTarget {
    pid: i32,
    executable: PathBuf,
    launch_context: ProcessLaunchContext,
    program: Option<String>,
    application_entry: Option<crate::models::AppInfo>,
    window_declared_entry: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ProcessLaunchContext {
    raw_argv0: Option<PathBuf>,
    // Set only when the captured /proc executable was unreadable. argv[0]
    // remains a candidate, never evidence for the running image.
    executable_unavailable: Option<&'static str>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProcessVersion {
    pub(crate) details_pending: bool,
    pub(crate) source_check: Option<std::sync::Arc<freshness::Check>>,
    pub(crate) development: Option<program_metadata::development::Metadata>,
    pub(crate) latest_development: Option<program_metadata::development::Metadata>,
    pub(crate) application_development: Option<program_metadata::development::Metadata>,
    pub(crate) running_unavailable: Option<&'static str>,
    pub(crate) on_disk_candidate: Option<PathBuf>,
    pub(crate) on_disk_candidate_reason: Option<String>,
    pub(crate) runtime_name: Option<&'static str>,
    pub(crate) application: Option<NodeApplication>,
    pub(crate) script_application: Option<ScriptApplication>,
    pub(crate) script_details: Option<program_metadata::interpreted::script::DescriptorDetails>,
    pub(crate) script_details_error: Option<String>,
    pub(crate) python_context:
        Option<program_metadata::interpreted::python_process::PythonProcessMetadata>,
    pub(crate) python_context_error: Option<String>,
    pub(crate) application_installed_metadata:
        Option<program_metadata::interpreted::InstalledVersion>,
    pub(crate) application_metadata_error: Option<String>,
    pub(crate) application_assets_unverified: bool,
    pub(crate) application_build: Option<PiBuildEvidence>,
    pub(crate) application_installation: Option<String>,
    pub(crate) application_progs_metadata: ProgsMetadata,
    pub(crate) application_package_target: Option<PackageTarget>,
    pub(crate) application_latest_package_version: Option<AvailablePackageVersion>,
    pub(crate) application_npm_target: Option<NpmTarget>,
    pub(crate) application_latest_npm_version: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) version_source: Option<program_metadata::executable::VersionSource>,
    pub(crate) runtime_version: Option<program_metadata::runtime::RuntimeVersion>,
    pub(crate) version_reason: Option<String>,
    pub(crate) version_issue: Option<program_metadata::executable::MetadataIssue>,
    pub(crate) latest_version: Option<String>,
    pub(crate) latest_version_reason: Option<String>,
    pub(crate) latest_version_issue: Option<program_metadata::executable::MetadataIssue>,
    pub(crate) package_target: Option<PackageTarget>,
    pub(crate) latest_package_version: Option<AvailablePackageVersion>,
    pub(crate) npm_target: Option<NpmTarget>,
    pub(crate) latest_npm_version: Option<String>,
    pub(crate) latest_build_id: Option<String>,
    pub(crate) latest_build_id_reason: Option<String>,
    pub(crate) running_latest_binary: Option<bool>,
    pub(crate) uncompiled_changes: Option<String>,
    pub(crate) package: Option<String>,
    pub(crate) installation: Option<String>,
    pub(crate) progs_metadata: ProgsMetadata,
    pub(crate) build_id: Option<String>,
    pub(crate) build_id_reason: Option<String>,
    pub(crate) launch: Option<ApplicationLaunch>,
    pub(crate) application_launch: Option<ApplicationLaunch>,
}

impl ProcessVersion {
    /// Module lists describe one guarded on-disk source snapshot, not loaded
    /// code. Revalidate only on the worker before publishing; paint stays I/O-free.
    fn discard_changed_python_modules(&mut self) {
        let Some(context) = self.python_context.as_mut() else {
            return;
        };
        if context
            .project_modules
            .as_ref()
            .is_some_and(|modules| !modules.observations_current())
        {
            context.project_modules = None;
            context.notes.push(
                "Referenced project modules changed during inspection; awaiting refresh".into(),
            );
        }
    }

    /// A script descriptor can change while its interpreter remains the same
    /// process. Invalidate only metadata attributed through that descriptor.
    fn discard_changed_script_metadata(&mut self) -> bool {
        if self
            .script_application
            .as_ref()
            .is_none_or(ScriptApplication::unchanged)
        {
            self.discard_changed_script_details();
            return false;
        }
        self.script_application = None;
        self.script_details = None;
        self.script_details_error =
            Some("Script descriptor or process changed during inspection".into());
        self.python_context = None;
        self.python_context_error = None;
        self.application_installed_metadata = None;
        self.application_metadata_error =
            Some("Script descriptor or process changed during inspection".into());
        self.application_build = None;
        development::retain_checkout(&mut self.application_development);
        self.application_installation = None;
        self.application_progs_metadata = ProgsMetadata::default();
        self.application_package_target = None;
        self.application_latest_package_version = None;
        self.application_npm_target = None;
        self.application_latest_npm_version = None;
        self.application_launch = None;
        true
    }

    fn discard_changed_script_details(&mut self) {
        if self
            .script_details
            .as_ref()
            .is_some_and(|details| !details.unchanged())
        {
            self.script_details = None;
            self.script_details_error = Some(
                "Retained script or installed-wrapper candidate changed during inspection".into(),
            );
        }
    }

    pub(crate) fn process_header_is_current(&self) -> Option<bool> {
        // A shell process identifies the interpreter, even after expanded
        // inspection discovers its script. Its executable's verified status
        // must not disappear on expansion or certify the hosted script below.
        // Other hosted applications retain their existing receipt-based policy.
        if self.runtime_name == Some("Shell") && self.running_unavailable.is_none() {
            return self.running_latest_binary;
        }
        self.process_build_is_current()
    }

    pub(crate) fn process_build_is_current(&self) -> Option<bool> {
        if self.running_unavailable.is_some() {
            return None;
        }
        if let Some(build) = &self.application_build {
            return match build.status {
                PiBuildStatus::Current => Some(true),
                PiBuildStatus::RestartRequired | PiBuildStatus::InstallationUpdateRequired => {
                    Some(false)
                }
                PiBuildStatus::Unknown => None,
            };
        }
        // The interpreter's ELF identity does not prove which application code was loaded.
        if self.application.is_some()
            || self.script_application.is_some()
            || self.runtime_name.is_some()
            || self
                .application_installed_metadata
                .as_ref()
                .is_some_and(|metadata| metadata.kind == "Electron package")
            || self.application_metadata_error.is_some()
            || self.application_assets_unverified
        {
            return None;
        }
        self.running_latest_binary
    }

    fn discard_running_metadata(&mut self, reason: &'static str) {
        self.running_unavailable = Some(reason);
        development::retain_checkout(&mut self.development);
        development::retain_checkout(&mut self.application_development);
        self.version = None;
        self.version_source = None;
        self.runtime_version = None;
        self.version_reason = None;
        self.version_issue = None;
        self.build_id = None;
        self.build_id_reason = None;
        self.running_latest_binary = None;
        self.application = None;
        self.script_application = None;
        self.python_context = None;
        self.python_context_error = None;
        if self
            .application_installed_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.kind != "Electron package")
        {
            self.application_installed_metadata = None;
        }
        self.application_build = None;
        self.application_installation = None;
        self.application_progs_metadata = ProgsMetadata::default();
        self.application_package_target = None;
        self.application_latest_package_version = None;
        self.application_npm_target = None;
        self.application_latest_npm_version = None;
        self.application_launch = None;
    }
}

pub(crate) fn development_source_managed(
    installation: Option<&str>,
    metadata: Option<&ProgsMetadata>,
) -> bool {
    metadata.is_some_and(|metadata| metadata.source_checkout.is_some())
        || [
            installation,
            metadata.and_then(|metadata| metadata.package_type.as_deref()),
        ]
        .into_iter()
        .flatten()
        .filter_map(crate::popups::installation_badge)
        .any(|badge| matches!(badge, "FRK" | "DEV" | "CLO"))
}

#[derive(Clone, Debug, Default)]
struct ExecutableVersion {
    version: Option<String>,
    source: Option<program_metadata::executable::VersionSource>,
    reason: Option<String>,
    reason_kind: Option<program_metadata::executable::MetadataIssue>,
    build_id: Option<String>,
    build_id_reason: Option<String>,
    components: Vec<program_metadata::executable::ExecutableComponent>,
    components_required: bool,
}

type ExecutableIdentity = program_metadata::build_status::artifact::ArtifactStamp;

fn executable_identity(metadata: &std::fs::Metadata) -> ExecutableIdentity {
    ExecutableIdentity::from_metadata(metadata)
}

fn same_executable_build(
    running: &ExecutableVersion,
    latest: &ExecutableVersion,
    same_file: bool,
) -> Option<bool> {
    let main = applicationlauncher::freshness::same_native_build(
        running.build_id.as_deref(),
        latest.build_id.as_deref(),
        same_file,
    );
    if main == Some(false) {
        return main;
    }
    if !running.components_required
        && !latest.components_required
        && running.components.is_empty()
        && latest.components.is_empty()
    {
        return main;
    }
    if running.components.is_empty() || running.components.len() != latest.components.len() {
        return None;
    }
    // A private product image can change while the main executable stays the
    // same. Its pinned identity/build ID is independent evidence, never the
    // main image's build ID or a bare version-string comparison.
    let mut components_current = Some(true);
    for (running, latest) in running.components.iter().zip(&latest.components) {
        if running.path.file_name() != latest.path.file_name() {
            return None;
        }
        match applicationlauncher::freshness::same_native_build(
            running.build_id.as_deref(),
            latest.build_id.as_deref(),
            running.identity == latest.identity,
        ) {
            Some(false) => return Some(false),
            None => components_current = None,
            Some(true) => {}
        }
    }
    main.and(components_current)
}

fn clean_executable(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().trim_end_matches(" (deleted)"))
}

#[cfg(test)]
fn valid_package_name(name: &str) -> bool {
    program_metadata::package::valid_package_name(name)
}

fn installed_package(path: &Path) -> Option<String> {
    program_metadata::package::installed_owner(path)
}

fn is_elf(file: &File) -> bool {
    program_metadata::executable::is_elf(file)
}

#[derive(Clone, Copy)]
enum ExecutableContext {
    OnDisk,
    Process(i32),
}

#[cfg(test)]
fn probe_executable(file: &File, name: &str) -> ExecutableVersion {
    let descriptor = format!("/proc/self/fd/{}", file.as_raw_fd());
    let path = std::fs::read_link(descriptor)
        .map(|path| clean_executable(&path))
        .unwrap_or_else(|_| PathBuf::from(name));
    probe_executable_context(file, &path, ExecutableContext::OnDisk)
}

fn probe_executable_context(
    file: &File,
    path: &Path,
    context: ExecutableContext,
) -> ExecutableVersion {
    let Ok(identity) = file.metadata() else {
        return ExecutableVersion::default();
    };
    type CacheKey = (PathBuf, ExecutableIdentity);
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, (Instant, ExecutableVersion)>>> =
        OnceLock::new();
    let key = (path.to_owned(), executable_identity(&identity));
    // This inner cache is keyed only by the main image. Re-read supported
    // private version components on each worker query, and never share a
    // process-bound component observation with an installed-image query.
    // A local installation's explicit probe authorization can be granted or
    // revoked independently of the executable's inode. Reconsult that policy
    // on each bounded worker query instead of caching an old denial (or grant).
    let cacheable = identity.uid() == 0
        && (path.starts_with("/usr/") || path.starts_with("/bin/"))
        && !program_metadata::executable::pinned_requires_product_components(file, path);
    let cache = CACHE.get_or_init(Default::default);
    if cacheable
        && let Some(result) = cache.lock().ok().and_then(|cache| {
            cache
                .get(&key)
                .filter(|(checked, _)| checked.elapsed() < CACHE_TTL)
                .map(|(_, result)| result.clone())
        })
    {
        return result;
    }
    let policy = program_metadata::executable::ProbePolicy::TrustedInstallations;
    let metadata = match context {
        ExecutableContext::OnDisk => {
            program_metadata::executable::inspect_on_disk(file, path, policy)
        }
        ExecutableContext::Process(pid) => {
            program_metadata::executable::inspect_process(file, path, policy, pid)
        }
    };
    let result = ExecutableVersion {
        source: metadata.version.as_ref().map(|version| version.source),
        version: metadata.version.map(|version| version.value),
        reason: metadata.reason,
        reason_kind: metadata.reason_kind,
        build_id: metadata.build_id,
        build_id_reason: metadata
            .build_id_issue
            .map(|issue| issue.description().into()),
        components: metadata.components,
        components_required: metadata.components_required,
    };
    if cacheable && let Ok(mut cache) = cache.lock() {
        cache.retain(|_, (checked, _)| checked.elapsed() < CACHE_TTL);
        if cache.len() >= MAX_CACHE_ENTRIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (checked, _))| *checked)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(key, (Instant::now(), result.clone()));
    }
    result
}

fn process_argv0(pid: i32) -> Option<PathBuf> {
    let mut bytes = Vec::new();
    File::open(format!("/proc/{pid}/cmdline"))
        .ok()?
        .take(16_385)
        .read_to_end(&mut bytes)
        .ok()?;
    let end = bytes.iter().take(16_384).position(|byte| *byte == 0)?;
    (end > 0).then(|| PathBuf::from(std::ffi::OsString::from_vec(bytes[..end].to_vec())))
}

fn process_launch_from_argv0(
    target: &ProcessVersionTarget,
    expected: &std::fs::Metadata,
) -> Option<program_metadata::launch::PathResolution> {
    let launcher = target.launch_context.raw_argv0.as_ref()?;
    if !launcher.is_absolute() || process_argv0(target.pid).as_ref() != Some(launcher) {
        return None;
    }
    let resolved = program_metadata::launch::resolve_path(launcher);
    if !resolved.unchanged()
        || !std::fs::metadata(&resolved.path)
            .is_ok_and(|actual| executable_identity(&actual) == executable_identity(expected))
    {
        return None;
    }
    Some(resolved)
}

/// argv[0] is mutable process data, not an executable identity. Inspecting this
/// candidate is strictly passive and cannot establish a running version/build.
fn probe_on_disk_candidate(
    target: &ProcessVersionTarget,
    identity_is_current: impl Fn() -> bool,
    details: bool,
    defer_source_check: bool,
) -> ProcessVersion {
    let unavailable = target
        .launch_context
        .executable_unavailable
        .unwrap_or("process executable unavailable; absolute argv[0] is only an on-disk candidate");
    let mut result = ProcessVersion {
        running_unavailable: Some(unavailable),
        ..Default::default()
    };
    let context_current = || {
        target.pid > 0
            && identity_is_current()
            && target.launch_context.raw_argv0.as_ref() == Some(&target.executable)
            && process_argv0(target.pid).as_ref() == Some(&target.executable)
    };
    if !target.executable.is_absolute() || !context_current() {
        result.on_disk_candidate_reason = Some(
            "No current, complete absolute argv[0] candidate; running executable remains unverified"
                .into(),
        );
        return result;
    }
    let resolved = program_metadata::launch::resolve_path(&target.executable);
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&resolved.path)
        .ok();
    let Some((file, stamp)) = file.and_then(|file| {
        let metadata = file.metadata().ok()?;
        (metadata.is_file() && is_elf(&file)).then(|| (file, executable_identity(&metadata)))
    }) else {
        result.on_disk_candidate_reason =
            Some("Absolute argv[0] does not identify a readable regular ELF candidate".into());
        return result;
    };
    if resolved.problem.is_some() || !resolved.unchanged() {
        result.on_disk_candidate_reason =
            Some("On-disk candidate launch path changed or is unresolved".into());
        return result;
    }
    result.on_disk_candidate = Some(target.executable.clone());
    result.on_disk_candidate_reason =
        Some("Inferred from absolute argv[0]; not verified against the running executable".into());
    let package_image = details
        .then(|| installation::installed_package_image(&resolved.path, &file))
        .flatten();
    if details {
        let metadata = program_metadata::executable::inspect_on_disk(
            &file,
            &resolved.path,
            program_metadata::executable::ProbePolicy::Passive,
        );
        result.latest_version = metadata.version.map(|version| version.value);
        result.latest_version_reason = metadata.reason;
        result.latest_version_issue = metadata.reason_kind;
        result.latest_build_id = metadata.build_id;
        result.latest_build_id_reason = metadata
            .build_id_issue
            .map(|issue| issue.description().into());
        result.package = package_image
            .as_ref()
            .map(|proof| proof.package.clone())
            .or_else(|| installed_package(&resolved.path));
        let (installation, progs_metadata) =
            installation::inspect_with_owner(&resolved.path, result.package.as_deref());
        result.installation = Some(installation);
        result.progs_metadata = progs_metadata;
        result.latest_development = Some(development::inspect_selected(
            &file,
            &resolved.path,
            result.progs_metadata.source_checkout.as_deref(),
            development_source_managed(
                result.installation.as_deref(),
                Some(&result.progs_metadata),
            ),
            Instant::now() + Duration::from_millis(750),
        ));
        result.package_target = available::target(&resolved.path, result.package.as_deref());
        result.uncompiled_changes = Some(
            if package_image
                .as_ref()
                .is_some_and(|proof| proof.unchanged(&file))
            {
                "Not applicable (package-managed installation)".into()
            } else if defer_source_check {
                freshness::PENDING.into()
            } else {
                freshness::uncompiled_changes(&resolved.path, &file)
            },
        );
        result.launch = Some(ApplicationLaunch {
            executable: Some(resolved.path.clone()),
            chain: resolved.chain.clone(),
            identification:
                "On-disk argv[0] candidate only; the running executable is inaccessible".into(),
            desktop_image: Some(stamp),
            ..Default::default()
        });
        application::collect_desktop_files(&mut result);
    }
    let unchanged = resolved.unchanged()
        && file
            .metadata()
            .is_ok_and(|metadata| executable_identity(&metadata) == stamp)
        && std::fs::metadata(&resolved.path)
            .is_ok_and(|metadata| executable_identity(&metadata) == stamp);
    if !unchanged || !context_current() {
        return ProcessVersion {
            running_unavailable: Some(unavailable),
            on_disk_candidate_reason: Some(
                "On-disk candidate, process identity or argv[0] changed during inspection".into(),
            ),
            ..Default::default()
        };
    }
    if package_image
        .as_ref()
        .is_some_and(|proof| !proof.unchanged(&file))
    {
        result.uncompiled_changes =
            Some("Unknown (package ownership or image changed during inspection)".into());
        result.package = None;
        result.package_target = None;
    }
    if result.uncompiled_changes.as_deref() == Some(freshness::PENDING) {
        result.source_check = Some(std::sync::Arc::new(
            freshness::Check::candidate(resolved, file).with_expected_stamp(stamp),
        ));
    }
    result
}

fn probe_build_id(file: &File) -> Option<String> {
    program_metadata::executable::elf_build_id(file)
}

fn running_executable_version(
    file: &File,
    runtime: Option<&program_metadata::runtime::RuntimeVersion>,
    fallback: impl FnOnce() -> ExecutableVersion,
) -> ExecutableVersion {
    if let Some(version) = runtime {
        let build_id = probe_build_id(file);
        ExecutableVersion {
            version: Some(version.value.clone()),
            source: Some(program_metadata::executable::VersionSource::RunningApplicationApi),
            build_id_reason: build_id
                .is_none()
                .then(|| "No GNU build ID was embedded".into()),
            build_id,
            ..Default::default()
        }
    } else {
        fallback()
    }
}

fn disk_executable_version(
    running: &ExecutableVersion,
    same_observation: bool,
    inspect: impl FnOnce() -> ExecutableVersion,
) -> ExecutableVersion {
    use program_metadata::executable::VersionSource;
    // Reuse exact main-image evidence within this lookup, not cached authority.
    // Process APIs and private-library observations remain independent probes.
    if same_observation
        && running.version.is_some()
        && running.reason_kind.is_none()
        && !running.components_required
        && running.components.is_empty()
        && matches!(
            running.source,
            Some(
                VersionSource::ElfProductMetadata
                    | VersionSource::ElfProductBanner
                    | VersionSource::TrustedSystemProbe
                    | VersionSource::TrustedLocalProbe
                    | VersionSource::VerifiedInstallationProbe
            )
        )
    {
        running.clone()
    } else {
        inspect()
    }
}

fn installed_application_metadata(
    path: &Path,
) -> Result<Option<program_metadata::interpreted::InstalledVersion>, String> {
    program_metadata::interpreted::installed_version_until(
        path,
        Instant::now() + Duration::from_millis(750),
    )
}

#[cfg(test)]
fn probe_version(target: &ProcessVersionTarget) -> ProcessVersion {
    probe_version_checked(target, || true)
}

#[cfg(test)]
fn probe_version_checked(
    target: &ProcessVersionTarget,
    identity_is_current: impl Fn() -> bool,
) -> ProcessVersion {
    probe_process_checked(target, identity_is_current, true)
}

fn probe_version_deferred(
    target: &ProcessVersionTarget,
    identity_is_current: impl Fn() -> bool,
) -> ProcessVersion {
    probe_process_with_source_policy(target, identity_is_current, true, true)
}

fn probe_header_checked(
    target: &ProcessVersionTarget,
    identity_is_current: impl Fn() -> bool,
) -> ProcessVersion {
    probe_process_checked(target, identity_is_current, false)
}

fn probe_process_checked(
    target: &ProcessVersionTarget,
    identity_is_current: impl Fn() -> bool,
    details: bool,
) -> ProcessVersion {
    probe_process_with_source_policy(target, identity_is_current, details, false)
}

/// This is a current content-comparison hint, never the historical launch route
/// or permission to attribute the candidate's package/version to the process.
fn script_comparison_candidate(application: &ScriptApplication) -> Option<PathBuf> {
    let by_name =
        program_metadata::interpreted::script::installed_script_candidate(&application.name);
    let by_filename = || {
        let name = application.entry_point.as_ref()?.file_name()?.to_str()?;
        (name != application.name)
            .then(|| program_metadata::interpreted::script::installed_script_candidate(name))
            .flatten()
    };
    by_name
        .or_else(by_filename)
        .or_else(|| application.entry_point.clone())
}

#[cfg(test)]
mod tests;
