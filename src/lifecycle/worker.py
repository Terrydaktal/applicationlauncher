"""Shared application adapters and lifecycle worker, embedded in applicationlauncherd.

Inspection never sends input or signals. Execution requires a daemon-owned,
confirmed plan, revalidates it, and writes recovery metadata before disruption.
"""

import hashlib
from contextlib import contextmanager
import fcntl
import errno
import json
import os
from pathlib import Path
import re
import select
import shlex
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time
import uuid

LIMIT = 2 * 1024 * 1024
TERMINAL_PATH = "/org/xfce/Terminal"
TERMINAL_INTERFACE = "org.xfce.Terminal5"
SHELLS = {"fish", "bash", "zsh"}
COLOUR_ENVIRONMENT = {"NO_COLOR", "FORCE_COLOR", "CLICOLOR", "CLICOLOR_FORCE", "COLORTERM"}
TERMINAL_ENVIRONMENT = COLOUR_ENVIRONMENT | {"TERM", "LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "TZ"}
AGY_LOGIN_ENVIRONMENT = (
    "HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY", "WAYLAND_DISPLAY", "XDG_CURRENT_DESKTOP", "GNOME_KEYRING_CONTROL",
    "SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY",
)
RESTART_METHODS = ("PrepareTabRestart", "CommitTabRestart", "CancelTabRestart", "GetTabRestartStatus")
CODEX_SESSION_ERROR = "The exact Codex session is unavailable or ambiguous; resume --last is not used"
AGENT_RECIPES = json.loads(globals().get("_EMBEDDED_AGENT_RECIPES")
                          or Path(__file__).with_name("agent_recipes.json").read_text())
START_PROGRAM = globals().get("_EMBEDDED_START_PROGRAM") or Path(__file__).with_name("start_program.py").read_text()
_startup = {"__name__": "start_program"}
exec(START_PROGRAM, _startup)
title_hint = _startup["title_hint"]
fish_argv = _startup["fish_argv"]
_tmux_replay = {"__name__": "tmux_replay"}
exec(globals().get("_EMBEDDED_TMUX_REPLAY") or Path(__file__).with_name("tmux_replay.py").read_text(), _tmux_replay)
replay_windows = _tmux_replay["replay_windows"]
tmux_ids = _tmux_replay["tmux_ids"]
palette_status = _tmux_replay["palette_status"]
PALETTE_FORMAT = _tmux_replay["PALETTE_FORMAT"]
PI_LAUNCHER = AGENT_RECIPES["pi"]["program"]
PI_STATE_ROOT = ".local/state/qwen-r9700/pi-remote/radiance-public-clean-candidate"
PI_SESSION_ERROR = "The exact Pi session is unavailable or ambiguous; --session last is not used"


class Refused(Exception):
    pass


def agent_resume_argv(kind, session, options, *, executable=None):
    """Expand a launcher recipe after the caller verifies its session and options."""
    recipe = AGENT_RECIPES[kind]
    argv = [executable if executable is not None else recipe["program"]]
    for arg in recipe["arguments"]:
        if arg == "{session}":
            argv.append(session)
        elif arg == "{options}":
            argv.extend(options)
        else:
            argv.append(arg)
    return argv


def failure_details(error):
    """Required recovery result: preserve the first typed cause, without payloads."""
    code = ("policy-refused" if isinstance(error, Refused) else
            "timeout" if isinstance(error, (TimeoutError, subprocess.TimeoutExpired)) else
            "io" if isinstance(error, OSError) else
            "invalid-input" if isinstance(error, (ValueError, KeyError, TypeError)) else
            "internal")
    causes, seen = [], set()
    current = error
    while current is not None and id(current) not in seen and len(causes) < 8:
        seen.add(id(current))
        causes.append(dict(kind=type(current).__name__[:64],
                           errno=current.errno if isinstance(current, OSError) else None))
        current = current.__cause__ or (None if current.__suppress_context__ else current.__context__)
    return dict(schema_version=1, code=code, causes=causes, truncated=current is not None)


@contextmanager
def lifecycle_lock_file(name):
    base = Path(os.environ.get("XDG_STATE_HOME", str(Path.home() / ".local/state"))) / "applicationlauncher/lifecycle"
    base.mkdir(mode=0o700, parents=True, exist_ok=True)
    metadata = base.lstat()
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.getuid() or metadata.st_mode & 0o077:
        raise Refused("Lifecycle directory is not a private same-user directory")
    descriptor = os.open(base / name, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid() or metadata.st_mode & 0o077 or metadata.st_nlink != 1:
            raise Refused("Lifecycle lock is not private")
        yield descriptor
    finally:
        os.close(descriptor)


@contextmanager
def operation_lock(*, shared=False):
    with lifecycle_lock_file("operation.lock") as descriptor:
        try:
            mode = fcntl.LOCK_SH if shared else fcntl.LOCK_EX
            fcntl.flock(descriptor, mode | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise Refused("Another lifecycle operation is in progress; nothing was stopped") from error
        yield


@contextmanager
def parallel_window_lock(scope):
    with operation_lock(shared=True), lifecycle_lock_file("parallel-windows.lock") as descriptor:
        # Separate byte ranges for four slots, terminal PIDs, and tmux
        # server-PID/session-ID pairs. Closing this descriptor releases them all.
        def lock(offset):
            fcntl.lockf(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB, 1, offset)

        for slot in range(4):
            try:
                lock(slot)
                break
            except BlockingIOError:
                continue
        else:
            raise Refused("Four terminal updates are already in progress; nothing was stopped")
        try:
            lock(4 + scope["terminal_pid"])
            for server, session in scope["sessions"]:
                lock((server << 32) | session)
        except BlockingIOError as error:
            raise Refused("The same terminal process or tmux session is already updating; nothing was stopped") from error
        yield


def read_limited(path, limit=LIMIT):
    descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise Refused("Process or application metadata exceeds its safety limit")
    return data


def file_identity(path):
    metadata = os.stat(path)
    return [metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns]


def atomic_record(path, value):
    path = Path(path)
    data = json.dumps(value).encode()
    if len(data) > LIMIT:
        raise Refused("Lifecycle recovery metadata exceeds its bounded size limit")
    temporary = path.with_name(path.name + ".tmp-" + str(os.getpid()))
    descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
        descriptor = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    finally:
        temporary.unlink(missing_ok=True)


def terminal_environment(pid):
    result = dict.fromkeys(TERMINAL_ENVIRONMENT)
    for value in read_limited(f"/proc/{pid}/environ", 128 * 1024).split(b"\0"):
        key, separator, value = value.partition(b"=")
        name = os.fsdecode(key)
        if separator and name in result:
            result[name] = os.fsdecode(value)
    return result


def process(pid):
    if not isinstance(pid, int) or pid <= 1 or os.stat(f"/proc/{pid}").st_uid != os.getuid():
        raise Refused("A live same-user process is required")
    fields = read_limited(f"/proc/{pid}/stat", 16384).decode().rsplit(")", 1)[1].split()
    if fields[0] in ("Z", "X", "x"):
        raise ProcessLookupError(pid)
    executable = os.readlink(f"/proc/{pid}/exe")
    return dict(pid=pid, start=int(fields[19]), parent=int(fields[1]), group=int(fields[2]),
                tty=int(fields[4]), foreground=int(fields[5]), executable=executable,
                image=file_identity(f"/proc/{pid}/exe"),
                arguments=[os.fsdecode(arg) for arg in read_limited(f"/proc/{pid}/cmdline", 65536).split(b"\0") if arg],
                cwd=os.path.realpath(f"/proc/{pid}/cwd"))


def same_process(saved):
    try:
        current = process(saved["pid"])
        return all(current[key] == saved[key] for key in ("pid", "start", "image", "tty", "group"))
    except (OSError, ValueError, Refused):
        return False


def children(pid):
    result = [int(value) for value in read_limited(f"/proc/{pid}/task/{pid}/children", 16384).split()]
    if len(result) > 512:
        raise Refused("Too many child processes to identify this application safely")
    return result


def kind(saved):
    name = Path(saved["executable"].removesuffix(" (deleted)")).name
    if name in {"node", "nodejs"} and saved["arguments"] == ["pi"]:
        return "pi"
    if name.startswith("agy.") and name.endswith(".old"):
        stamp = name[4:-4]
        if stamp.isascii() and stamp.isdecimal():
            return "agy"
    return "codex" if name in ("codex", "codex-code-mode") else name


def foreground(root_pid, pgid, *, allow_transcription=False):
    root = process(root_pid)
    pending, seen, matches = [root_pid], set(), []
    while pending:
        pid = pending.pop()
        if pid in seen:
            continue
        seen.add(pid)
        if len(seen) > 512:
            raise Refused("Terminal process tree exceeds its safety limit")
        try:
            current = process(pid)
            if current["tty"] != root["tty"]:
                continue
            if current["group"] == pgid and (kind(current) in SHELLS | {"agy", "codex", "pi", "tmux", "htop", "nvtop"}
                    or (allow_transcription and transcription_command(current))):
                matches.append(current)
            if kind(current) != "tmux":
                pending.extend(children(pid))
        except (OSError, ProcessLookupError):
            continue
    applications = [saved for saved in matches if kind(saved) not in SHELLS]
    if len(applications) == 1:
        return root, applications[0]
    if not applications and root["group"] == pgid and kind(root) in SHELLS and not children(root_pid):
        return root, root
    if not applications and len(matches) == 1 and kind(root) in SHELLS:
        # tmux runs a single string command via its configured shell. A
        # plain absolute shell command can leave an extra shell waiting above
        # the actual foreground prompt; don't treat arbitrary scripts as wrappers.
        shell = matches[0]
        argv = shell["arguments"]
        if (shell["pid"] == pgid == root["foreground"] and shell["parent"] == root_pid
                and root["tty"] > 0 and len(argv) == 1 and os.path.isabs(argv[0])
                and shlex.quote(argv[0]) == argv[0] and root["arguments"][1:] == ["-c", argv[0]]
                and children(root_pid) == [shell["pid"]] and not children(shell["pid"])):
            return root, shell
    raise Refused("The active program is unsupported, ambiguous, or has background jobs")


def require_dedicated_tree(root, active, program=None):
    """Replacing a tab/pane must not terminate unrelated sibling shell jobs."""
    cursor = active
    for _ in range(32):
        if cursor["pid"] == root["pid"]:
            return
        parent = process(cursor["parent"])
        allowed = {cursor["pid"]}
        if program and program["kind"] == "pi" and parent["pid"] == program["launcher"]["pid"]:
            allowed.update(helper["pid"] for helper in program["helpers"])
        if set(children(parent["pid"])) != allowed:
            raise Refused("The terminal/pane shell has other jobs; restarting this program alone would interrupt them")
        cursor = parent
    raise Refused("The active program does not have a verified, dedicated terminal process chain")


def latest_binary(name):
    published = shutil.which(name)
    if published is None:
        raise Refused(f"No installed {name} executable is available")
    executable = str(Path(published).resolve(strict=True))
    with open(executable, "rb") as stream:
        if stream.read(4) != b"\x7fELF":
            raise Refused(f"The published {name} launcher is not a verified native binary")
    return executable


def program_plan(saved, executable=None, *, verify_pi_build=False, preserve_pi_build=False):
    name = kind(saved)
    if not os.path.isdir(saved["cwd"]):
        raise Refused("The program working directory is unavailable")
    if transcription_command(saved):
        return transcription_plan(saved, executable or latest_binary(name))
    if name == "pi":
        try:
            if preserve_pi_build:
                return pi_plan(saved, preserve_build=True)
            return pi_plan(saved, verify_build=True) if verify_pi_build else pi_plan(saved)
        except (OSError, ValueError, KeyError) as error:
            raise Refused(PI_SESSION_ERROR + f"; required launcher/activity metadata is invalid or inaccessible ({type(error).__name__})") from error
    if name == "agy":
        plan = agy_plan(saved)
        if executable is not None:
            if file_identity(executable) != plan["installed"]:
                raise Refused("The selected agy executable no longer matches the installed build")
            plan["argv"][0] = executable
        return plan
    executable = latest_binary(name) if executable is None else executable
    if name == "codex":
        arguments = agent_resume_argv("codex", session_id(saved), codex_options(saved["arguments"], cwd=saved["cwd"]),
                                      executable=executable)
    elif name in SHELLS:
        if children(saved["pid"]):
            raise Refused("This shell still has child/background jobs; it cannot be restarted alone")
        arguments = [executable, "-l"]
    elif name in {"htop", "nvtop"}:
        arguments = [executable, *saved["arguments"][1:]]
    else:
        raise Refused(f"No verified restart recipe for {name}")
    return dict(kind=name, process=saved, argv=arguments, cwd=saved["cwd"],
                installed=file_identity(executable))


def unpack(value):
    if hasattr(value, "unpack"):
        return unpack(value.unpack())
    if isinstance(value, dict):
        return {key: unpack(item) for key, item in value.items()}
    if isinstance(value, (tuple, list)):
        return [unpack(item) for item in value]
    return value


class System:
    def __init__(self):
        import gi
        gi.require_version("Gio", "2.0")
        from gi.repository import Gio, GLib
        self.Gio, self.GLib = Gio, GLib
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)

    def call(self, owner, path, interface, method, signature="()", arguments=(), timeout=2000):
        reply = self.bus.call_sync(owner, path, interface, method,
            self.GLib.Variant(signature, tuple(arguments)), None, self.Gio.DBusCallFlags.NO_AUTO_START, timeout, None)
        return unpack(reply)

    def dbus(self, method, signature="()", arguments=()):
        return self.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                         method, signature, arguments)

    def terminals(self):
        records, seen = [], set()
        for name in self.dbus("ListNames")[0]:
            if name != "org.xfce.Terminal5" and not name.startswith("org.xfce.Terminal5.Instance."):
                continue
            owner = self.dbus("GetNameOwner", "(s)", [name])[0]
            if owner in seen:
                continue
            seen.add(owner)
            if len(seen) > 256:
                raise Refused("Too many terminal owners to inspect safely")
            pid = self.dbus("GetConnectionUnixProcessID", "(s)", [owner])[0]
            if self.dbus("GetConnectionUnixUser", "(s)", [owner])[0] != os.getuid():
                continue
            values = self.call(owner, TERMINAL_PATH, TERMINAL_INTERFACE, "ListTerminals")[0]
            xml = self.call(owner, TERMINAL_PATH, "org.freedesktop.DBus.Introspectable", "Introspect")[0]
            supported = all(f'name="{method}"' in xml or f"name='{method}'" in xml for method in RESTART_METHODS)
            for record in values:
                records.append(dict(record, owner=owner, owner_pid=pid, restart_supported=supported))
            if len(records) > 1024:
                raise Refused("Too many terminal tabs to inspect safely")
        return records

    def prepare(self, binding, arguments, cwd):
        return self.call(binding["owner"], TERMINAL_PATH, TERMINAL_INTERFACE, "PrepareTabRestart", "(suass)",
                         [binding["tab_uuid"], binding["child_pid"], arguments, cwd])[0]

    def tab(self, binding, token, method):
        reply = self.call(binding["owner"], TERMINAL_PATH, TERMINAL_INTERFACE, method, "(ss)",
                          [binding["tab_uuid"], token])
        return json.loads(reply[0]) if method == "GetTabRestartStatus" else None


def binding_identity(binding):
    return {key: binding.get(key) for key in ("owner", "owner_pid", "window_uuid", "tab_uuid",
            "child_pid", "foreground_pgid", "pty", "active")}


def require_handoff(binding):
    if not binding.get("restart_supported"):
        raise Refused("Update this xfce4-terminal window first; it lacks the safe tab-replacement API")
    if not binding.get("input_enabled", True):
        raise Refused("The terminal tab input is disabled or another update is pending")


def opsec_connector():
    entry = Path.home() / ".local/bin/opsec-vm"
    if not entry.is_symlink():
        return None
    entry = entry.resolve(strict=False)
    if entry.name != "opsec-vm" or entry.parent.name != "bin":
        return None
    script = entry.parent.parent / "vm/client.py"
    if not script.is_file() or script.is_symlink():
        return None
    metadata = script.stat()
    if metadata.st_uid != os.getuid() or metadata.st_mode & 0o022:
        return None
    return ["/usr/bin/python3", "-I", str(script)]


def opsec_viewer_process(record):
    prefix = opsec_connector()
    if prefix is None or record["foreground_pgid"] <= 1:
        return None
    try:
        active = process(record["foreground_pgid"])
    except (OSError, Refused):
        return None
    argv = active.get("arguments", [])
    if argv[:3] != prefix or len(argv) < 5 or argv[3] not in {"pi", "pi-viewer-attach"}:
        return None
    root = process(record["child_pid"])
    if (active["image"] != file_identity(prefix[0]) or active["tty"] == 0 or active["tty"] != root["tty"]
            or active["foreground"] != active["group"] or active["group"] != active["pid"]):
        raise Refused("The Opsec viewer is not the terminal's foreground process")
    action, *args = argv[3:]
    if action == "pi":
        if "--legacy-terminal" in args or "--restart-terminal" in args:
            raise Refused("Opsec reattachment requires a known tmux-simple Pi workspace")
        if args[:1] == ["--workspace"]:
            if len(args) < 2:
                raise Refused("Missing Opsec viewer workspace")
            workspace, *tail = args[1:]
        else:
            workspace, tail = "/workspace", args
        if tail[:1] == ["--"]:
            tail = tail[1:]
        token = None
    else:
        if len(args) != 3:
            raise Refused("Invalid Opsec viewer attachment")
        workspace, *tail = args
        token = tail[1]
    if (not workspace.startswith("/") or len(workspace) > 4096 or ".." in Path(workspace).parts
            or any(ord(c) < 32 for c in workspace)):
        raise Refused("Invalid Opsec viewer workspace")
    if root["pid"] != active["pid"] and (kind(root) not in SHELLS
            or active["parent"] != root["pid"] or children(root["pid"]) != [active["pid"]]):
        raise Refused("The Opsec viewer shares its terminal with another job")
    pids = children(active["pid"])
    if len(pids) != 1:
        raise Refused("Cannot identify exactly one Opsec SSH viewer")
    ssh = process(pids[0])
    dispatcher = "opsec-guest" if action == "pi" else "opsec-pi-viewer"
    expected = ["/usr/bin/ssh", "-F", "/dev/null", "-o", "ControlPath=/run/opsec-whonix-terminal/master",
                "-o", "ControlMaster=no", "-o", "ProxyCommand=false", "-o", "BatchMode=yes",
                "-o", "ForwardAgent=no", "-o", "ForwardX11=no", "-o", "ClearAllForwardings=yes",
                "-t", "qwen@opsec-qwen", shlex.join(["/home/qwen/.local/bin/" + dispatcher, action, workspace, *tail])]
    if (ssh["image"] != file_identity("/usr/bin/ssh") or ssh["arguments"] != expected
            or ssh["parent"] != active["pid"] or ssh["group"] != active["group"]
            or ssh["tty"] != active["tty"] or children(ssh["pid"])):
        raise Refused("The Opsec viewer is not using its managed SSH connection")
    return dict(kind="opsec-viewer", process=active, ssh=ssh, workspace=workspace,
                script=file_identity(prefix[2]), argv=prefix, token=token)


def opsec_identity(program):
    token = [program["token"]] if program["token"] is not None else []
    try:
        result = subprocess.run([*program["argv"], "pi-viewer-identity", program["workspace"], *token],
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=4, check=True)
        if len(result.stdout) > 1024:
            raise ValueError("oversized Opsec viewer identity")
        value = json.loads(result.stdout)
        if (not isinstance(value, dict) or set(value) != {"boot", "server", "start", "session", "created",
                "pane", "pane_pid", "pane_start"} or any(not isinstance(v, str) for v in value.values())):
            raise ValueError("invalid Opsec viewer identity")
        return value
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        raise Refused("Cannot verify the existing Opsec Pi guest attachment") from error


def opsec_update_call(viewer, expected=None):
    command = "pi-viewer-update-status" if expected is None else "pi-viewer-update"
    arguments = [] if expected is None else [json.dumps(expected, separators=(",", ":"))]
    if viewer["token"] is not None:
        arguments.append(viewer["token"])
    if file_identity(viewer["argv"][2]) != viewer["script"]:
        raise Refused("The local Opsec connector changed")
    try:
        result = subprocess.run([*viewer["argv"], command, viewer["workspace"], *arguments],
                                stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=2 if expected is None else 75, check=True)
        if len(result.stdout) > 2048:
            raise ValueError("oversized guest Pi update status")
        value = json.loads(result.stdout)
        if expected is not None:
            if value != {"ok": True}:
                raise ValueError("invalid guest Pi update result")
            return value
        if (not isinstance(value, dict) or set(value) != {"pane", "running", "latest", "pid", "start", "session"}
                or not isinstance(value["pane"], dict) or type(value["pid"]) is not int or value["pid"] <= 1
                or not isinstance(value["start"], str) or not value["start"].isdecimal()
                or not all(isinstance(value[k], str) and re.fullmatch(r"[a-f0-9]{20}", value[k])
                           for k in ("running", "latest"))
                or (value["session"] is not None and (not isinstance(value["session"], str)
                    or not re.fullmatch(r"[a-f0-9]{64}", value["session"])))):
            raise ValueError("invalid guest Pi update status")
        return value
    except subprocess.CalledProcessError as error:
        if expected is not None and b"guest Pi is busy or could not save its restart" in error.stderr:
            raise Refused("Guest Pi is busy or could not save its restart; nothing was restarted") from error
        raise Refused("Could not verify guest Pi update state; no automatic restart retry was attempted") from error
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        raise Refused("Could not verify guest Pi update state; no automatic restart retry was attempted") from error


def opsec_status(pid, start):
    viewer = opsec_viewer_process(dict(child_pid=pid, foreground_pgid=pid))
    if viewer is None or viewer["process"]["start"] != start:
        raise Refused("No verified Pi Opsec viewer for this process")
    guest = opsec_update_call(viewer)
    if not same_process(viewer["process"]) or not same_process(viewer["ssh"]):
        raise Refused("The local Opsec viewer changed")
    if guest["running"] == guest["latest"]:
        return "current"
    return "outdated" if guest["session"] is not None else "unknown"


def inspect_opsec_update(window, binding, requested, payload):
    action = dict(id="program", label="Update Pi in this guest pane", eligible=False)
    plans = {}
    try:
        if not binding.get("input_enabled", True):
            raise Refused("The active terminal tab is read-only")
        viewer = opsec_viewer_process(binding)
        if viewer is None or (viewer["process"]["pid"], viewer["process"]["start"]) != (
                requested["pid"], requested["start_ticks"]):
            raise Refused("The selected Pi Opsec viewer changed")
        guest = opsec_update_call(viewer)
        if guest["running"] == guest["latest"]:
            raise Refused("Pi already runs the latest installed guest build; nothing was restarted")
        if guest["session"] is None:
            raise Refused("Guest Pi has no safe restart channel; use /restart in Pi once")
        plans["program"] = dict(kind="opsec_program", viewer=viewer, guest=guest, binding=binding, input=payload)
        action.update(eligible=True, message="Restart only Pi in its existing guest pane and chat.",
                      program=dict(identity=requested, executable=viewer["argv"][2], cwd=viewer["workspace"]))
    except (OSError, ValueError, Refused) as error:
        action["message"] = str(error)
    return dict(actions=[action], plans=plans, title=window["title"])


def require_requested_process(saved, requested):
    if requested is None:
        return
    if requested["application"] == "fish" and kind(saved) != "fish":
        raise Refused("Fish has a foreground application; update it from an idle Fish prompt. No other application will be restarted.")
    if (saved["pid"] != requested["pid"] or saved["start"] != requested["start_ticks"]
            or kind(saved) != requested["application"]):
        raise Refused("The selected process is no longer this tab or pane's active program; reopen Show Info. No other process will be restarted.")


def selected_program_plan(active, requested, *, preserve_pi_build=False):
    require_requested_process(active, requested)
    return program_plan(active, preserve_pi_build=True) if preserve_pi_build else program_plan(active)


def inspect(payload, system):
    requested = payload.get("process")
    if requested is not None and (not isinstance(requested, dict)
            or type(requested.get("pid")) is not int or requested["pid"] <= 1
            or type(requested.get("start_ticks")) is not int or requested["start_ticks"] <= 0
            or requested.get("application") not in ("fish", "codex", "pi", "agy", "tmux", "opsec-pi")):
        raise Refused("Select an exact supported application process")
    selected = [window for window in payload["windows"] if window["id"] == payload["window_id"]]
    if len(selected) != 1 or selected[0]["class"].lower() not in {"xfce4-terminal", "org.xfce.terminal"}:
        raise Refused("Select an existing xfce4-terminal window")
    window = selected[0]
    records = system.terminals()
    same_owner_windows = [other for other in payload["windows"] if other["pid"] == window["pid"]]
    candidates = [record for record in records if record["owner_pid"] == window["pid"]
                  and record.get("active") and (len(same_owner_windows) == 1 or record["window_title"] == window["title"])]
    if len(candidates) != 1:
        raise Refused("The selected window cannot be mapped unambiguously to its active terminal tab")
    binding = candidates[0]
    if requested is not None and requested["application"] == "opsec-pi":
        return inspect_opsec_update(window, binding, requested, payload)
    root, active = foreground(int(binding["child_pid"]), int(binding["foreground_pgid"]))
    actions, plans = [], {}

    def add(identifier, label, factory):
        try:
            plan = factory()
            program = plan.get("program", {})
            if requested is not None and requested["application"] == "pi":
                build = program.get("pi_build")
                if not build:
                    raise Refused("Pi has no verified installed build comparison; nothing was restarted")
                if build["running"] == build["latest"]:
                    raise Refused("Pi is already running the latest installed runtime and extensions; nothing was restarted")
            plan["input"] = payload
            plans[identifier] = plan
            activity_warning = None
            if plan["kind"] == "tmux_server":
                detail = f"{len(plan['sessions'])} sessions, {len(plan['panes'])} panes, {len(plan['bindings'])} terminal tabs. Running applications are interrupted; exited panes stay exited. Terminal windows stay in place. Scrollback, shell-local state and runtime-only tmux options are not preserved."
                activity_warning = codex_interruption_note(row["program"] for row in plan["programs"].values())
                if plan.get("remote_clients"):
                    detail += f" {len(plan['remote_clients'])} remote mosh tmux client(s) will be disconnected, not reattached; reconnect manually after the update."
            elif plan["kind"] == "tmux_client":
                detail = "Reconnect only this tmux client in the same terminal tab. The server, sessions, pane applications and other clients keep running."
            else:
                detail = f"Restart {plan['program']['kind']} at {plan['program']['cwd']}. Other terminal windows and tmux panes are left untouched. Shell-local state in this tab/pane is not preserved."
                activity_warning = codex_interruption_note([plan["program"]])
            action = dict(id=identifier, label=label, eligible=True, message=detail)
            if activity_warning is not None:
                action["activity_warning"] = activity_warning
            if plan["kind"] == "tmux_server":
                action["tmux_server"] = server_restart_scope(plan)
            else:
                program = plan["program"]
                saved = program["process"]
                action["program"] = dict(identity=dict(pid=saved["pid"], start_ticks=saved["start"], application=program["kind"]),
                                         executable=program["argv"][0], cwd=program["cwd"])
                if plan["kind"] == "tmux_pane":
                    action["program"].update(tmux_pane=plan["pane_id"], tmux_socket=plan["server"]["socket"])
                elif plan["kind"] == "tmux_client":
                    server, client = plan["server"], plan["client"]
                    action["program"]["tmux_client"] = dict(
                        server=dict(pid=server["process"]["pid"], start_ticks=server["process"]["start"], socket_path=server["socket"]),
                        **{key:client[key] for key in ("session_id", "session_name", "session_created", "read_only")})
            actions.append(action)
        except Exception as error:
            actions.append(dict(id=identifier, label=label, eligible=False, message=str(error)))

    if kind(active) == "tmux":
        server, session, _ = tmux_client(active)
        if requested is not None and requested["application"] == "tmux":
            def reconnect():
                require_requested_process(active, requested)
                return client_plan(server, binding, root, active)
            add("program", "Update only this tmux client", reconnect)
            return dict(actions=actions, plans=plans, title=window["title"])
        pane = run_tmux(server, "display-message", "-p", "-t", session, "#{pane_id}").strip()
        def pane_restart():
            value = pane_plan(server, pane, requested) if requested is not None else pane_plan(server, pane)
            return dict(kind="tmux_pane", server=server, **value)
        if requested is not None:
            add("program", f"Update only {requested['application']} in this tmux pane", pane_restart)
            return dict(actions=actions, plans=plans, title=window["title"])
        try:
            current = pane_plan(server, pane, allow_exited=True)
            name = current.get("program", {}).get("kind")
        except Exception:
            name = "active program"
        if name in SHELLS | {"codex", "pi"}:
            add("program", f"Update {name} in this tmux pane", lambda: dict(kind="tmux_pane", server=server, **current))
        if name is not None and name != "fish":
            try:
                pane_root = kind(process(int(run_tmux(server, "display-message", "-p", "-t", pane, "#{pane_pid}").strip())))
            except (OSError, ValueError):
                pane_root = None
        else:
            pane_root = None
        if pane_root == "fish":
            actions.append(dict(id="fish", label="Update fish in this tmux pane", eligible=False,
                                message="Fish has a foreground application; restart it from an idle fish prompt instead."))
        add("tmux_server", "Update this tmux server and recreate all its sessions", lambda: server_plan(server, records))
    elif requested is not None or kind(active) in SHELLS | {"codex", "pi"}:
        def native_restart():
            require_handoff(binding)
            program = selected_program_plan(active, requested)
            require_dedicated_tree(root, active, program)
            return dict(kind="terminal_program", binding=binding, root=root, program=program)
        add("program", f"Update {kind(active)} in this terminal tab", native_restart)
        if requested is None and kind(root) == "fish" and kind(active) != "fish":
            actions.append(dict(id="fish", label="Update fish in this terminal tab", eligible=False,
                                message="Fish has a foreground application; restart it from an idle fish prompt instead."))
    return dict(actions=actions, plans=plans, title=window["title"])


def plan_identity(plan):
    def strip(value):
        if isinstance(value, dict):
            result = {}
            for key, item in value.items():
                if key in {"input", "window_title", "terminal_title", "working_directory", "arguments", "title", "connection_descendants"}:
                    continue
                if key == "windows" and value.get("kind") == "tmux_server":
                    # tmux automatically renames windows; names do not change restart scope.
                    item = [row[:3] + row[4:] for row in item]
                result[key] = strip(item)
            return result
        if isinstance(value, list):
            return [strip(item) for item in value]
        return value
    return strip(plan)


def signature(plan):
    return hashlib.sha256(json.dumps(plan_identity(plan), sort_keys=True).encode()).hexdigest()


def wait_tabs(system, leases):
    deadline = time.monotonic() + 15
    pending = list(leases)
    completed = {}
    while pending and time.monotonic() < deadline:
        for binding, token in list(pending):
            status = system.tab(binding, token, "GetTabRestartStatus")
            if status["phase"] in ("failed", "cancelled"):
                raise Refused(status["message"])
            if status["phase"] == "complete":
                completed[binding["tab_uuid"]] = status["child_pid"]
                pending.remove((binding, token))
        if pending:
            time.sleep(0.05)
    if pending:
        raise Refused("Terminal tab replacement did not complete; inspect the retained backup before retrying")
    return completed


def execute(plan, system, directory):
    with operation_lock():
        return execute_locked(plan, system, directory)


def execute_locked(plan, system, directory):
    fresh = inspect(plan["input"], system)
    matches = [candidate for candidate in fresh["plans"].values() if signature(candidate) == signature(plan)]
    if len(matches) != 1:
        raise Refused("The application, installed binary, active tab, or tmux sessions changed; refresh the preview")
    plan = matches[0]
    # The daemon creates a private, fsynced plan file before starting this worker.
    leases, committed, interrupted, descriptors = [], False, [], []
    restoration = None
    viewer_gate, viewer_problem, viewer_commits = None, None, []
    try:
        if plan["kind"] == "opsec_program":
            if opsec_viewer_process(plan["binding"]) != plan["viewer"]:
                raise Refused("The local Opsec viewer changed before restart")
            opsec_update_call(plan["viewer"], plan["guest"])
            return dict(ok=True, message="Pi updated in its existing guest pane and chat.")
        if plan["kind"] == "terminal_program":
            binding, program = plan["binding"], plan["program"]
            if restart_pi_in_supervisor(program, plan["root"]["pid"]):
                return dict(ok=True, message="Pi updated in its existing supervisor. Backup retained.")
            program, command = prepare_program_launch(program, descriptors)
            token = system.prepare(binding, command["argv"], program["cwd"])
            leases.append((binding, token))
            stop_program(program)
            system.tab(binding, token, "CommitTabRestart")
            committed = True
            clients = wait_tabs(system, leases)
            verify_program(program, clients[binding["tab_uuid"]])
        elif plan["kind"] == "tmux_pane":
            restart_pane(plan)
        elif plan["kind"] == "tmux_client":
            binding, program = plan["binding"], plan["program"]
            require_client_plan(plan)
            token = system.prepare(binding, client_tab_command(plan, descriptors, directory), program["cwd"])
            leases.append((binding, token))
            require_client_plan(plan)
            if system.tab(binding, token, "GetTabRestartStatus")["phase"] != "prepared":
                raise Refused("The terminal tab replacement expired before client detachment")
            descriptor = os.pidfd_open(program["process"]["pid"])
            descriptors.append(descriptor)
            if not same_process(program["process"]):
                raise Refused("The selected tmux client changed before detachment")
            restart_event(directory, "reconnecting_client", pid=program["process"]["pid"])
            # Commit while a launcher shell is still waiting for tmux. Otherwise
            # Fish may enter first-prompt terminal queries with input held, delaying
            # graceful exit until after the native replacement deadline.
            committed = True
            system.tab(binding, token, "CommitTabRestart")
            try:
                signal.pidfd_send_signal(descriptor, signal.SIGTERM)
            except ProcessLookupError:
                pass  # The terminal's graceful hangup already detached this client.
            deadline = time.monotonic() + 5
            while same_process(program["process"]) and time.monotonic() < deadline:
                time.sleep(0.05)
            if same_process(program["process"]):
                raise Refused("The tmux client did not exit gracefully; no force-kill was attempted")
            require_client_server(plan, installed=True)
            clients = wait_tabs(system, leases)
            pid = verify_client(plan, clients[binding["tab_uuid"]])
            restart_event(directory, "client_reattached", pid=pid, session=plan["client"]["session_id"])
        elif plan["kind"] == "tmux_server":
            server = plan["server"]
            preflight_server(plan, directory)
            current = inspect(plan["input"], system)
            if not any(signature(candidate) == signature(plan) for candidate in current["plans"].values()):
                raise Refused("The application or terminal bindings changed during the startup check; refresh the preview")
            require_server_clients(plan)
            launches = {
                pane: prepare_program_launch(value["program"], descriptors, receipt=restore_receipt(directory, pane))
                for pane, value in plan["programs"].items()
            }
            if plan["bindings"]:
                viewer_gate = Path(directory) / "tmux-viewer-ready"
                if os.path.lexists(viewer_gate) or os.path.lexists(viewer_gate.with_suffix(".tmp")):
                    raise Refused("A tmux viewer gate already exists; inspect the previous operation")
            for row in plan["bindings"]:
                binding = row["binding"]
                argv = server_viewer_command(server, row["session_name"], viewer_gate)
                token = system.prepare(binding, argv, process(binding["child_pid"])["cwd"])
                leases.append((binding, token))
            restart_event(directory, "tabs_prepared", tabs=[binding_identity(binding) for binding, _ in leases])
            for value in plan["programs"].values():
                run_tmux(server, "set-option", "-p", "-t", value["pane_id"], "remain-on-exit", "on")
            for pane, (program, command) in launches.items():
                if program["kind"] in AGENT_RECIPES:
                    interrupted.append((pane, program, command))
                stop_program(program)
            if not same_process(server["process"]) or file_identity(server["binary"]) != server["installed"]:
                raise Refused("The tmux server or installed replacement changed before shutdown")
            require_server_clients(plan)
            require_safe_viewer_detach(plan)
            current_panes = server_panes(server)
            if sorted(current_panes) != sorted(plan["panes"]):
                raise Refused("The tmux pane topology changed before shutdown")
            for pane, saved in plan.get("exited_panes", {}).items():
                if pane_plan(server, pane, allow_exited=True) != saved:
                    raise Refused(f"Exited pane {pane} changed before shutdown; refresh the preview")
            for binding, token in leases:
                if system.tab(binding, token, "GetTabRestartStatus")["phase"] != "prepared":
                    raise Refused("A terminal tab replacement expired before server shutdown")
            descriptor = os.pidfd_open(server["process"]["pid"])
            descriptors.append(descriptor)
            if not same_process(server["process"]) or tmux_socket_identity(server) != server["socket_identity"]:
                raise Refused("The original tmux process or socket changed just before shutdown")
            # Arm the native replacement while Fish still waits for tmux.
            # Once detached, its first prompt may wait for disabled terminal input.
            for binding, token in leases:
                viewer_commits.append((binding, token))
                system.tab(binding, token, "CommitTabRestart")
            if (not same_process(server["process"]) or tmux_socket_identity(server) != server["socket_identity"]
                    or file_identity(server["binary"]) != server["installed"]):
                raise Refused("The original tmux server, socket or installed binary changed while preparing to reconnect tabs")
            restart_event(directory, "stopping_server", pid=server["process"]["pid"])
            committed = True
            shutdown_error = None
            try:
                run_tmux(server, "kill-server")
            except Refused as error:
                shutdown_error = error
            if not wait_for_tmux_exit(descriptor):
                raise shutdown_error or Refused("The tmux server did not exit; no force-kill was attempted")
            if shutdown_error is not None:
                # A lost command reply may precede actual process exit. Wait for
                # the captured identity to exit before deciding whether it failed.
                restart_event(directory, "shutdown_reply_lost", error=str(shutdown_error))
            restart_event(directory, "server_stopped")
            wait_for_tmux_socket_release(server)
            gates, pane_map = recreate_server(plan, directory, {pane: command for pane, (_, command) in launches.items()})
            replacement = replacement_server(server)
            try:
                if viewer_gate is not None:
                    release_server_viewers(viewer_gate, replacement)
                clients = wait_tabs(system, leases)
                verify_viewer_sessions(replacement, plan["bindings"], clients)
                restart_event(directory, "clients_reattached", clients=clients, pane_map=pane_map)
            except Exception as error:
                viewer_problem = str(error)
                restart_event(directory, "client_reattach_failed", error=viewer_problem, pane_map=pane_map)
            # Once the complete replacement topology exists, restore its programs
            # even if a terminal tab could not be reattached automatically.
            release_server_programs(plan, replacement, gates, directory)
            restart_event(directory, "programs_released")
            restoration = verify_server_programs(plan, replacement, pane_map, directory)
            warnings = sum(pane["status"] == "failed" for pane in restoration["panes"])
            restored = sum(pane["status"] == "restored" for pane in restoration["panes"])
            retained = sum(pane["status"] == "retained" for pane in restoration["panes"])
            restart_event(directory, "complete", restored=restored, retained=retained, warnings=warnings)
        else:
            raise Refused("Unknown application update scope")
        message = "Update completed in the existing terminal window(s). Backup retained."
        if plan["kind"] == "tmux_server" and plan.get("remote_clients"):
            message += f" {len(plan['remote_clients'])} remote mosh tmux client(s) were disconnected; reconnect manually."
        elif plan["kind"] == "tmux_client":
            message = "tmux client updated in the same terminal tab. The original server, sessions and pane applications were left running. Recovery plan retained."
        elif plan["kind"] in {"terminal_program", "tmux_pane"} and plan["program"]["kind"] == "agy":
            message = "agy updated and reopened the saved conversation. Sign-in was not verified; check the terminal if prompted. Recovery plan retained."
        if restoration is not None:
            failed = sum(pane["status"] == "failed" for pane in restoration["panes"])
            tabs = "local terminal tabs reattached" if viewer_problem is None else "some local tabs could not be verified"
            message = f"Tmux server updated; {tabs}. {restored} applications restored; {failed} panes need attention."
            if viewer_problem is not None:
                message += f" {viewer_problem}. Reattach affected tabs manually; do not repeat the server update."
            if retained:
                message += f" {retained} exited pane(s) retained without relaunching their commands."
            if failed:
                message += " Working sessions were left running. Recover only the affected applications; do not repeat the server update."
            if plan.get("remote_clients"):
                message += f" {len(plan['remote_clients'])} remote mosh tmux client(s) were disconnected; reconnect them manually."
            return dict(ok=True, message=message, restoration=restoration)
        return dict(ok=True, message=message)
    except Exception as error:
        recovered = True
        if plan["kind"] == "tmux_server" and same_process(plan["server"]["process"]):
            for pane, program, command in interrupted:
                if not same_process(program["process"]):
                    try:
                        rollback_program(plan["server"], plan["programs"][pane], program, command)
                    except Exception:
                        recovered = False
        detail = "; shutdown began: retain the backup and inspect affected tabs before retrying" if committed else "; work may have been interrupted; no force-kill was attempted"
        if plan["kind"] == "tmux_server" and not committed and not interrupted:
            detail = "; no application was stopped"
        elif plan["kind"] == "tmux_client":
            detail = ("; the client may be detached: use the retained reconnection command; the server and pane applications were not restarted"
                      if committed else "; no client or pane application was stopped")
        if not recovered:
            detail += "; some interrupted programs could not be resumed; use the retained recovery plan"
        if plan["kind"] in {"tmux_server", "tmux_client"}:
            try:
                progress = {"shutdown_began" if plan["kind"] == "tmux_server" else "client_handover_began": committed}
                restart_event(directory, "failed", **progress, error=str(error))
            except (OSError, Refused):
                pass
        if viewer_commits and not committed:
            detail += "; inspect any terminal tabs that began reattaching"
        return dict(ok=False, message=str(error) + detail)
    finally:
        if viewer_commits and viewer_gate is not None and not viewer_gate.exists():
            original = None
            try:
                if (same_process(server["process"]) and tmux_socket_identity(server) == server["socket_identity"]
                        and file_identity(server["binary"]) == server["installed"]
                        and run_tmux(server, "display-message", "-p", "#{pid}", installed=True).strip() == str(server["process"]["pid"])):
                    original = server
            except (OSError, Refused):
                pass
            try:
                release_server_viewers(viewer_gate, original)
                wait_tabs(system, viewer_commits)
            except Exception:
                pass
        if plan["kind"] == "tmux_server" and same_process(plan["server"]["process"]):
            for pane in plan["programs"].values():
                try:
                    previous = pane.get("remain_on_exit", "")
                    arguments = ["set-option", "-p", "-t", pane["pane_id"]]
                    run_tmux(plan["server"], *arguments, *(["remain-on-exit", previous] if previous else ["-u", "remain-on-exit"]))
                except Exception:
                    pass
        for binding, token in leases:
            try:
                status = system.tab(binding, token, "GetTabRestartStatus")
                if plan["kind"] == "tmux_client" and committed and not same_process(plan["root"]):
                    # Let the terminal's child watch observe exit before cancelling:
                    # cancellation must keep an already-empty tab held open.
                    deadline = time.monotonic() + 2
                    while status["phase"] == "prepared" and status["child_pid"] > 0 and time.monotonic() < deadline:
                        time.sleep(0.05)
                        status = system.tab(binding, token, "GetTabRestartStatus")
                    if status["phase"] == "prepared" and status["child_pid"] > 0:
                        continue
                if status["phase"] == "prepared":
                    system.tab(binding, token, "CancelTabRestart")
            except Exception:
                pass
        for descriptor in descriptors:
            os.close(descriptor)


def main(arguments):
    if len(arguments) == 3 and arguments[0] == "opsec-pi-status":
        print(json.dumps(opsec_status(int(arguments[1]), int(arguments[2]))))
        return
    if len(arguments) == 2 and arguments[0] == "snapshot-agents":
        print(json.dumps(snapshot_agents(json.loads(arguments[1]))))
        return
    if len(arguments) != 2 or arguments[0] not in ("preview", "run"):
        raise Refused("Expected preview/run and a private daemon request path")
    path = Path(arguments[1])
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid() or metadata.st_mode & 0o077 or metadata.st_nlink != 1:
            raise Refused("Application update request must be a private, same-user regular file")
        data = stream.read(LIMIT + 1)
    if len(data) > LIMIT:
        raise Refused("Application update request exceeds its safety limit")
    value = json.loads(data)
    system = System()
    result = inspect(value, system) if arguments[0] == "preview" else execute(value, system, path.parent)
    print(json.dumps(result))


def snapshot_agents(requests):
    """Read only proven saved state; a running turn need not be interrupted to capture it."""
    if not isinstance(requests, list) or len(requests) > 512:
        raise Refused("Too many agent snapshot requests")
    result = []
    for pid, start, expected in requests:
        try:
            saved = process(pid)
            if (saved["start"] != start or kind(saved) != expected
                    or saved["tty"] <= 0 or saved["group"] != saved["foreground"]):
                raise Refused("The agent's foreground identity changed")
            if expected == "codex":
                session, recorded_cwd = session_identity(saved)
                if not recorded_cwd or not Path(recorded_cwd).is_dir():
                    recorded_cwd = codex_index_directory(saved, session) or recorded_cwd
                agent = dict(kind=expected, id=session, recorded_cwd=recorded_cwd)
            elif expected == "agy":
                agent = dict(kind=expected, id=agy_session(saved)["session_id"])
            elif expected == "pi":
                plan = pi_plan(saved, require_idle=False, verify_build=False)
                agent = dict(kind=expected, id=plan["session_id"], file=plan["session_file"],
                             options=plan["argv"][1:-2])
            else:
                raise Refused("Unsupported agent")
            current = process(pid)
            if any(current[key] != saved[key] for key in ("image", "start", "cwd", "foreground", "group", "tty")):
                raise Refused("The agent changed during the snapshot")
            result.append(dict(cwd=saved["cwd"], agent=agent))
        except (Refused, OSError, ValueError, KeyError):
            result.append(None)
    return result


# The worker is embedded in one isolated interpreter with these implementation sections.
for _name in ("agent_sessions", "transcription", "program_restart", "tmux_update"):
    _source = globals().get("_EMBEDDED_" + _name.upper())
    if _source is None:
        _source = Path(__file__).with_name(_name + ".py").read_text()
    exec(compile(_source, _name + ".py", "exec"))


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except Exception as error:
        print(json.dumps(dict(error=str(error))))
        sys.exit(1)
