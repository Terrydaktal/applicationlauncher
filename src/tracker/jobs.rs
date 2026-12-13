use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::TrackedWindow;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedTerminalJob {
    NpmDev {
        manifest_sha256: String,
    },
    Lsyncd {
        config: PathBuf,
        config_sha256: String,
    },
    Transcription {
        script_sha256: String,
    },
    SpiceViewer {
        socket: PathBuf,
        title: Option<String>,
        window_id: Option<String>,
    },
}

const MAX_INPUT: usize = 1024 * 1024;

#[derive(Deserialize)]
struct TranscriptionRecipe {
    program: String,
    executables: Vec<String>,
    capture_arguments: Vec<String>,
    restart_arguments: Vec<String>,
    script: String,
}

fn transcription_recipe() -> &'static TranscriptionRecipe {
    static RECIPE: OnceLock<TranscriptionRecipe> = OnceLock::new();
    RECIPE.get_or_init(|| {
        serde_json::from_str(include_str!("../lifecycle/transcription_recipe.json"))
            .expect("valid embedded transcription recipe")
    })
}

fn read_bounded(path: &Path, limit: usize, owned: bool) -> Option<Vec<u8>> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .ok()?;
    if owned {
        let metadata = file.metadata().ok()?;
        if !metadata.is_file()
            || metadata.uid() != rustix::process::getuid().as_raw()
            || metadata.mode() & 0o002 != 0
        {
            return None;
        }
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

fn fingerprint(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn npm_manifest(cwd: &Path) -> Option<String> {
    let bytes = read_bounded(&cwd.join("package.json"), MAX_INPUT, true)?;
    let manifest: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let script = manifest["scripts"]["dev"].as_str()?;
    (!script.trim().is_empty()).then(|| fingerprint(&bytes))
}

fn spice_socket(value: &str) -> Option<PathBuf> {
    let path = value.strip_prefix("spice+unix://")?;
    let path = Path::new(path);
    let valid = path.is_absolute()
        && path.as_os_str().as_encoded_bytes().len() < 108
        && path.components().all(|segment| {
            matches!(
                segment,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
        && path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(byte));
    valid.then(|| path.to_path_buf())
}

fn owned_display_socket(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|metadata| {
        metadata.file_type().is_socket() && metadata.uid() == rustix::process::getuid().as_raw()
    })
}

pub(super) fn capture(pid: i32, cwd: &Path, windows: &[TrackedWindow]) -> Option<SavedTerminalJob> {
    let process = PathBuf::from(format!("/proc/{pid}"));
    if pid <= 1
        || process.metadata().ok()?.uid() != rustix::process::getuid().as_raw()
        || std::fs::read_link(process.join("cwd")).ok()? != cwd
    {
        return None;
    }
    let image = std::fs::read_link(process.join("exe")).ok()?;
    let executable = image.file_name()?.to_str()?.trim_end_matches(" (deleted)");
    let args = read_bounded(&process.join("cmdline"), 16 * 1024, false)?;
    let argv_text = std::str::from_utf8(args.strip_suffix(b"\0")?).ok()?;
    // Node rewrites npm's process title and NUL-pads the original argv area.
    let argv = if matches!(executable, "node" | "nodejs")
        && argv_text.trim_end_matches('\0') == "npm run dev"
    {
        vec!["npm run dev"]
    } else {
        argv_text.split('\0').collect::<Vec<_>>()
    };
    let job = match (executable, argv.as_slice()) {
        ("node" | "nodejs", ["npm run dev"]) => SavedTerminalJob::NpmDev {
            manifest_sha256: npm_manifest(cwd)?,
        },
        ("lsyncd", [_, config]) => {
            let config = PathBuf::from(config);
            if !config.is_absolute() || config.extension()? != "lua" {
                return None;
            }
            let config_sha256 = fingerprint(&read_bounded(&config, MAX_INPUT, true)?);
            SavedTerminalJob::Lsyncd {
                config,
                config_sha256,
            }
        }
        (_, [_, arguments @ ..])
            if transcription_recipe()
                .executables
                .iter()
                .any(|name| name == executable)
                && (arguments == transcription_recipe().capture_arguments
                    || arguments == transcription_recipe().restart_arguments) =>
        {
            SavedTerminalJob::Transcription {
                script_sha256: fingerprint(&read_bounded(
                    &cwd.join(&transcription_recipe().script),
                    MAX_INPUT,
                    true,
                )?),
            }
        }
        ("remote-viewer", [_, uri] | [_, _, uri]) => {
            let socket = spice_socket(uri)?;
            if !owned_display_socket(&socket) {
                return None;
            }
            let title = match argv.as_slice() {
                [_, flag, _] => {
                    let title = flag.strip_prefix("--title=")?;
                    valid_title(title).then_some(title.to_owned())?
                }
                _ => String::new(),
            };
            let mut matching = windows
                .iter()
                .filter(|w| w.pid == pid && w.class == "remote-viewer");
            let window_id = matching
                .next()
                .filter(|_| matching.next().is_none())
                .map(|w| w.id.clone());
            SavedTerminalJob::SpiceViewer {
                socket,
                title: (!title.is_empty()).then_some(title),
                window_id,
            }
        }
        _ => return None,
    };
    (std::fs::read_link(process.join("exe")).ok()? == image
        && std::fs::read_link(process.join("cwd")).ok()? == cwd)
        .then_some(job)
}

fn valid_title(title: &str) -> bool {
    title.len() <= 256 && !title.chars().any(char::is_control)
}

impl SavedTerminalJob {
    pub(super) fn companion(&self) -> Option<&str> {
        match self {
            Self::SpiceViewer { window_id, .. } => window_id.as_deref(),
            _ => None,
        }
    }

    pub(super) fn argv(&self, cwd: &Path) -> Result<Vec<String>, String> {
        let (program, args): (&str, Vec<String>) = match self {
            Self::NpmDev { manifest_sha256 } => {
                if npm_manifest(cwd).as_ref() != Some(manifest_sha256) {
                    return Err("The saved npm project or its package.json changed".into());
                }
                ("npm", vec!["run".into(), "dev".into()])
            }
            Self::Lsyncd {
                config,
                config_sha256,
            } => {
                if !config.is_absolute()
                    || config.extension().is_none_or(|ext| ext != "lua")
                    || read_bounded(config, MAX_INPUT, true)
                        .map(|bytes| fingerprint(&bytes))
                        .as_ref()
                        != Some(config_sha256)
                {
                    return Err("The saved lsyncd configuration is missing or changed".into());
                }
                (
                    "lsyncd",
                    vec![config.to_str().ok_or("Invalid lsyncd path")?.into()],
                )
            }
            Self::Transcription { script_sha256 } => {
                let recipe = transcription_recipe();
                if !cwd.join(".venv/bin/python").is_file()
                    || read_bounded(&cwd.join(&recipe.script), MAX_INPUT, true)
                        .map(|bytes| fingerprint(&bytes))
                        .as_ref()
                        != Some(script_sha256)
                {
                    return Err("The saved transcription script changed or its virtual environment is unavailable".into());
                }
                (recipe.program.as_str(), recipe.restart_arguments.clone())
            }
            Self::SpiceViewer { socket, title, .. } => {
                let uri = format!(
                    "spice+unix://{}",
                    socket.to_str().ok_or("Invalid viewer socket path")?
                );
                if spice_socket(&uri).as_ref() != Some(socket) || !owned_display_socket(socket) {
                    return Err("The saved SPICE socket is unavailable; start its VM before restoring the viewer".into());
                }
                let mut args = Vec::new();
                if let Some(title) = title {
                    if !valid_title(title) {
                        return Err("The saved viewer title is invalid".into());
                    }
                    args.push(format!("--title={title}"));
                }
                args.push(uri);
                ("remote-viewer", args)
            }
        };
        let program = crate::process::executable_path(program)
            .and_then(|path| path.into_os_string().into_string().ok())
            .ok_or_else(|| format!("{program} is not installed"))?;
        Ok(std::iter::once(program).chain(args).collect())
    }

    pub(super) fn same_job(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::SpiceViewer { socket: left, .. }, Self::SpiceViewer { socket: right, .. }) => {
                left == right
            }
            _ => self == other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_replay_refuses_credentials_nonlocal_urls_and_traversal() {
        assert_eq!(
            spice_socket("spice+unix:///run/example/display.sock"),
            Some(PathBuf::from("/run/example/display.sock"))
        );
        for value in [
            "spice://localhost:1234",
            "spice+unix://another-host/run/display.sock",
            "spice+unix:///run/display.sock?password=value",
            "spice+unix:///run/../display.sock",
            "spice+unix:///run/display.sock;run-shell",
        ] {
            assert!(spice_socket(value).is_none(), "{value}");
        }
    }
}
