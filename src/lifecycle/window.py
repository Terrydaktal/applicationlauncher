"""Daemon-owned window update coordinator. Terminal helpers contain no app adapters."""
from contextlib import ExitStack
import json
import copy
import os
from pathlib import Path
import select
import signal
import stat
import time
import uuid

import lifecycle_worker as worker
import lifecycle_timing as update_timing


def private_request(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                or metadata.st_mode & 0o077 or metadata.st_nlink != 1):
            raise worker.Refused("Lifecycle request must be a private same-user regular file")
        data = stream.read(worker.LIMIT + 1)
    if len(data) > worker.LIMIT:
        raise worker.Refused("Lifecycle request exceeds its size limit")
    return json.loads(data)


def atomic_record(path, value):
    worker.atomic_record(path, value)


def compositor_window(identifier, pid):
    if not isinstance(identifier, str) or type(pid) is not int or pid <= 1:
        return None
    try:
        uuid.UUID(identifier)
    except ValueError:
        return None
    return dict(id=identifier, pid=pid)


def scope_fingerprint(tabs):
    values = []
    for tab in tabs:
        program = copy.deepcopy(tab["program"])
        if program["kind"] != "pi":
            program["argv"][0] = "captured-running-image"
        values.append(dict(program=program, record=worker.binding_identity(tab["record"]),
                           active=tab["active"], cwd=tab["cwd"], environment=tab.get("environment", {}),
                           application_target=tab.get("application_target"),
                           return_shell={key: tab["return_shell"][key] for key in ("source", "image", "argv0")}
                               if "return_shell" in tab else None))
    return worker.plan_identity(values)


def parallel_tmux_scope(snapshot, tabs):
    owner = snapshot.get("owner", {}).get("pid")
    if type(owner) is not int or not 1 < owner < (1 << 31) - 1 or not tabs:
        return None
    sessions = set()
    for tab in tabs:
        program = tab["program"]
        if program["kind"] != "tmux":
            return None
        server = program.get("server", {}).get("process", {}).get("pid")
        token = program.get("session")
        if (type(server) is not int or not 1 < server < (1 << 31) - 1
                or not isinstance(token, str) or not token.startswith("$")
                or not 2 <= len(token) <= 11 or not token[1:].isascii() or not token[1:].isdigit()):
            return None
        session = int(token[1:])
        if not 0 <= session < (1 << 32) or token != f"${session}":
            return None
        sessions.add((server, session))
    return dict(terminal_pid=owner, sessions=[list(key) for key in sorted(sessions)])


def preserves_program(tab):
    return tab["program"]["kind"] in {"tmux", "opsec-viewer"}


opsec_viewer_process = worker.opsec_viewer_process
opsec_identity = worker.opsec_identity


class WindowUpdate:
    def __init__(self, request, system, directory, backend=None):
        self.request, self.system, self.directory = request, system, Path(directory)
        self.backend = backend
        self.owns_backend = False
        self.descriptors = []
        self.interrupted = False
        self.released = False
        self.original_closed = False
        self.snapshot = None
        self.tabs = []
        self.launch_contexts = {}
        self.opsec_viewers = {}
        self.timings = update_timing.from_directory(self.directory)

    def remote(self, action, value=None, timeout=45000):
        if self.backend is not None:
            return self.backend.operate(action, value or {})
        return self.native_remote(action, value, timeout)

    def native_remote(self, action, value=None, timeout=45000):
        request = self.request
        reply = self.system.call(request["helper_owner"], "/org/xfce/Terminal/Update",
            "org.xfce.Terminal.Update1", "Operate", "(sss)",
            [request["token"], action, json.dumps(value or {})], timeout=timeout)
        result = json.loads(reply[0])
        if "error" in result:
            raise worker.Refused(result["error"])
        return result["ok"]

    def compatibility_backend(self):
        from lifecycle_external import MenuBackend
        return MenuBackend(self.request, self.system, self.directory, self.snapshot, self.native_remote)

    def publish(self, phase, message, **values):
        status = dict(protocol=1, phase=phase, message=message, original_closed=self.original_closed,
                      backup=str(self.directory / "restart-plan.json"))
        for key in ("job_id", "window_uuid", "owner_pid"):
            if key in self.request: status["operation_id" if key == "job_id" else key] = self.request[key]
        if "external" in self.request:
            status["window_id"] = self.request["external"]["window"]["id"]
            status["owner_pid"] = self.request["external"]["window"]["pid"]
        status.update(values)
        if self.timings is not update_timing.DISABLED:
            status["timing"] = self.timings.status()
        atomic_record(self.directory / "status.json", status)
        self.remote("Publish", status)

    def event(self, phase, **details):
        worker.restart_event(self.directory, phase, **details)

    def pin(self, saved):
        return self.pin_image(f"/proc/{saved['pid']}/exe", saved["image"])

    def pin_image(self, source, image):
        descriptor = os.open(source, os.O_RDONLY | os.O_CLOEXEC)
        self.descriptors.append(descriptor)
        path = f"/proc/{os.getpid()}/fd/{descriptor}"
        if worker.file_identity(path) != image:
            raise worker.Refused("An executable changed while preparing its restart")
        return path

    def return_shell(self, ancestors):
        saved = next((process for process in ancestors if worker.kind(process) == "fish"), None)
        target, pinned = self.latest_image("fish")
        result = dict(target, argv0=saved["arguments"][0] if saved else target["source"], executable=pinned)
        if saved:
            result["original_executable"] = self.pin(saved)
        return result

    def latest_image(self, name):
        source = worker.latest_binary(name)
        image = worker.file_identity(source)
        return dict(name=name, source=source, image=image), self.pin_image(source, image)

    def require_target(self, target):
        if (worker.latest_binary(target["name"]) != target["source"]
                or worker.file_identity(target["source"]) != target["image"]):
            raise worker.Refused("An installed application changed after preview; nothing further was stopped")

    def capture_tabs(self, snapshot):
        records = snapshot["records"]
        if not 0 < len(records) <= 32 or sum(bool(row["active"]) for row in records) != 1:
            raise worker.Refused("The terminal tab topology is ambiguous")
        tabs = []
        for record in records:
            program = opsec_viewer_process(record)
            if program is not None:
                program = dict(program, guest=opsec_identity(program))
                tabs.append(dict(program=program, record=record, active=record["active"],
                                 cwd=program["process"]["cwd"]))
                continue
            root, active = worker.foreground(record["child_pid"], record["foreground_pgid"],
                                             allow_transcription=True)
            application = worker.kind(active)
            if application == "pi":
                program = worker.program_plan(active, verify_pi_build=True)
            original = self.pin(active)
            target, pinned = self.latest_image(application) if application != "pi" else (None, None)
            if application == "tmux":
                worker.require_dedicated_tree(root, active)
                server, session, name = worker.tmux_client(active)
                if server["binary"] != target["source"] or server["installed"] != target["image"]:
                    raise worker.Refused("The installed tmux client changed during planning; no application was stopped")
                client = worker.client_connection(server, active["pid"])
                worker.require_client_server(dict(server=server, client=client), installed=True)
                if worker.client_connection(server, active["pid"], installed=True) != client:
                    raise worker.Refused("The tmux client changed during its compatibility check; no client was detached")
                program = dict(kind="tmux", process=active, installed=target["image"], cwd=active["cwd"],
                    argv=[pinned, *worker.client_attach_arguments(server, client)[1:]],
                    server=server, session=session, session_name=name, created=str(client["session_created"]), client=client)
            elif application != "pi":
                program = worker.program_plan(active, executable=pinned)
                worker.require_idle_codex(program)
            worker.require_dedicated_tree(root, active, program)
            ancestors, cursor = [], active
            for _ in range(32):
                ancestors.append(cursor)
                if cursor["pid"] == root["pid"]:
                    break
                cursor = worker.process(cursor["parent"])
            else:
                raise worker.Refused("The application ancestry is not bounded")
            shell = self.return_shell(ancestors) if worker.returns_to_fish(program) else None
            # Titles for these programs are generated by the startup helper from
            # the actual cwd, not copied out of a live tab or snapshot.
            title = worker.title_hint(program["kind"], record.get("terminal_title"))
            command = worker.program_launch_command(program, return_shell=shell, preserve_argv0=True, title=title)
            tab = dict(**command, cwd=program["cwd"], active=record["active"],
                       program=program, record=record, ancestors=ancestors,
                       original_executable=original,
                       environment=worker.terminal_environment(active["pid"]))
            if target is not None:
                tab["application_target"] = target
            if shell is not None:
                tab["return_shell"] = shell
            if title:
                tab["title"] = title
            tabs.append(tab)
        if (any(tab["program"]["kind"] == "opsec-viewer" for tab in tabs)
                and not all(preserves_program(tab) for tab in tabs)):
            raise worker.Refused("Move restarting programs to another window before updating this Opsec viewer")
        return tabs

    def stage_tabs(self):
        staged = []
        for tab in self.tabs:
            program = tab["program"]
            if program["kind"] == "opsec-viewer":
                token = uuid.uuid4().hex
                self.opsec_viewers[tab["record"]["tab_uuid"]] = token
                identity = json.dumps(program["guest"], sort_keys=True, separators=(",", ":"))
                staged.append(dict(argv=[*program["argv"], "pi-viewer-attach", program["workspace"], identity, token],
                                   executable=program["argv"][0], cwd=tab["cwd"], active=tab["active"]))
                continue
            command = {key: tab[key] for key in ("argv", "executable", "cwd", "active", "title", "environment") if key in tab}
            shell = tab.get("return_shell")
            # Fish may update the title during startup. Its child shim sets the
            # title at application launch instead of the earlier terminal gate.
            title = command.pop("title", None) if shell is not None else None
            launch, launch_command = worker.prepare_program_launch(
                program, self.descriptors, prepared_command=command,
                return_shell=shell, preserve_argv0=True, title=title)
            command.update(launch_command)
            if launch is not program:
                self.launch_contexts[program["process"]["pid"]] = launch
            staged.append(command)
        return staged

    def handoff_program(self, tab):
        program = tab["program"]
        # Only applications that need a transient context have a second plan.
        return self.launch_contexts.get(program.get("process", {}).get("pid"), program)

    def revalidate(self):
        self.remote("Preflight")
        for tab in self.tabs:
            if "application_target" in tab:
                self.require_target(tab["application_target"])
            if tab["program"]["kind"] == "opsec-viewer":
                self.verify_original_opsec_viewer(tab)
                continue
            saved = tab["program"]["process"]
            if not worker.same_process(saved):
                raise worker.Refused("An application changed after preview; nothing further was stopped")
            root, active = worker.foreground(tab["record"]["child_pid"], tab["record"]["foreground_pgid"],
                                             allow_transcription=tab["program"]["kind"] == "transcription-server")
            if (active["pid"], active["start"], active["image"], active["cwd"]) != (
                    saved["pid"], saved["start"], saved["image"], saved["cwd"]):
                raise worker.Refused("The foreground application changed after preview")
            if tab["program"]["kind"] == "tmux":
                self.verify_tmux(tab["program"], active)
            else:
                if tab["program"]["kind"] == "pi":
                    fresh = worker.program_plan(active, verify_pi_build=True)
                else:
                    fresh = worker.program_plan(active, executable=tab["program"]["argv"][0])
                if worker.plan_identity(fresh) != worker.plan_identity(tab["program"]):
                    raise worker.Refused("The exact application session or restart options changed")
                worker.require_idle_codex(fresh)
            worker.require_dedicated_tree(root, active, tab["program"])
            worker.require_launch_context(self.handoff_program(tab))
            if "return_shell" in tab:
                shell = tab["return_shell"]
                self.require_target(dict(shell, name="fish"))

    def verify_original_opsec_viewer(self, tab):
        program = tab["program"]
        viewer = opsec_viewer_process(tab["record"])
        if (viewer != {key: value for key, value in program.items() if key != "guest"}
                or opsec_identity(viewer) != program["guest"]):
            raise worker.Refused("The original Opsec viewer or its guest session changed")

    def verify_tmux(self, program, active, *, attachment_timeout=0):
        original = program["server"]
        server, session, _ = worker.tmux_client(active, expected_server=original, attachment_timeout=attachment_timeout)
        if (server["socket"], server["process"], session) != (original["socket"], original["process"], program["session"]):
            raise worker.Refused("The tmux client did not attach to the exact existing server/session")
        if worker.run_tmux(server, "display-message", "-p", "-t", session, "#{session_created}").strip() != program["created"]:
            raise worker.Refused("The tmux session identity changed")
        if "client" in program:
            worker.require_client_server(program, installed=True)
            connection = worker.client_connection(server, active["pid"], installed=True)
            if connection != dict(program["client"], tty=connection["tty"]):
                raise worker.Refused("The tmux client attachment options changed")

    def stop_tab(self, tab, retire_tmux=False):
        program = self.handoff_program(tab)
        if program["kind"] == "opsec-viewer":
            return  # Close only the old local window, after verifying the replacement attachment.
        worker.require_idle_codex(program)
        if program["kind"] == "tmux":
            if not retire_tmux: return
            saved = program["process"]
            if not worker.same_process(saved): raise worker.Refused("The original tmux client changed before detachment")
            root, active = worker.foreground(tab["record"]["child_pid"], tab["record"]["foreground_pgid"])
            if (active["pid"], active["start"], active["image"], active["cwd"]) != (
                    saved["pid"], saved["start"], saved["image"], saved["cwd"]):
                raise worker.Refused("The original tab changed before tmux detachment")
            worker.require_dedicated_tree(root, active, program)
            self.verify_tmux(program, active)
        self.event("stopping_application", pid=program["process"]["pid"], application=program["kind"])
        self.interrupted = True
        worker.stop_program(program)
        # Keep dedicated return shells until the verified terminal handover.
        # Fish can be waiting for terminal replies with input held; signalling it
        # here can time out after Codex has already exited and destroy recovery.
        tab["retained_shells"] = []
        for saved in tab["ancestors"]:
            try:
                current = worker.process(saved["pid"])
            except (FileNotFoundError, ProcessLookupError):
                continue
            if current["start"] != saved["start"] or current["tty"] != saved["tty"]:
                raise worker.Refused("A captured process identity changed during graceful shutdown")
            allowed = worker.SHELLS | {"htop", "nvtop"} | ({"tmux"} if retire_tmux else set())
            returning = worker.kind(current) in worker.SHELLS and (
                saved["pid"] != program["process"]["pid"] or program["kind"] in {"codex", "pi", "tmux"})
            if returning:
                tab["retained_shells"].append(current)
                continue
            if worker.kind(current) not in allowed or worker.children(current["pid"]):
                raise worker.Refused("A shell started another job; the original window was retained")
            descriptor = os.pidfd_open(current["pid"])
            try:
                if worker.process(current["pid"])["start"] != saved["start"]:
                    raise worker.Refused("Process identity changed before graceful shutdown")
                signal.pidfd_send_signal(descriptor, signal.SIGHUP)
            finally:
                os.close(descriptor)
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                try:
                    if worker.process(saved["pid"])["start"] != saved["start"]:
                        break
                except (OSError, ProcessLookupError):
                    break
                time.sleep(0.05)
            else:
                raise worker.Refused("The application/shell did not exit gracefully; no force-kill was attempted")
        self.verify_return_shells(tab)

    def verify_return_shells(self, tab):
        remaining = []
        for saved in tab.get("retained_shells", []):
            try:
                current = worker.process(saved["pid"])
            except (FileNotFoundError, ProcessLookupError):
                continue
            if (any(current[key] != saved[key] for key in ("start", "image", "tty", "parent", "group"))
                    or worker.kind(current) not in worker.SHELLS):
                raise worker.Refused("A return shell changed before terminal handover; the original was retained")
            remaining.append(current)
        for current in remaining:
            allowed = {other["pid"] for other in remaining if other["parent"] == current["pid"]}
            for child in set(worker.children(current["pid"])) - allowed:
                try:
                    worker.process(child)
                except (FileNotFoundError, ProcessLookupError):
                    continue  # The stopped application can await its shell's waitpid.
                raise worker.Refused(f"A return shell started another job (shell pid {current['pid']}, child pid {child}); the original window was retained")

    def verify_replacement(self):
        result = self.remote("Records")
        records = result["records"]
        if len(records) != len(self.tabs):
            raise worker.Refused("The replacement tab topology changed")
        for tab, record in zip(self.tabs, records, strict=True):
            program = self.handoff_program(tab)
            if program["kind"] == "opsec-viewer":
                self.verify_opsec_replacement(tab, record)
            elif program["kind"] == "tmux":
                deadline = time.monotonic() + 5
                while True:
                    root = worker.process(record["child_pid"])
                    try:
                        _, active = worker.foreground(root["pid"], root["foreground"])
                    except (OSError, worker.Refused):
                        if "return_shell" not in tab or time.monotonic() >= deadline:
                            raise
                    else:
                        if ("return_shell" not in tab or worker.kind(active) == "tmux"
                                or time.monotonic() >= deadline):
                            break
                    time.sleep(0.05)
                if active["image"] != program["installed"]:
                    raise worker.Refused("The replacement tmux client is not running the selected installed build")
                self.verify_tmux(program, active, attachment_timeout=5)
            else:
                worker.verify_program(program, record["child_pid"])
        self.event("applications_verified")
        return result

    def verify_opsec_replacement(self, tab, record):
        program = tab["program"]
        token = self.opsec_viewers[tab["record"]["tab_uuid"]]
        deadline = time.monotonic() + 8
        while True:
            try:
                root = worker.process(record["child_pid"])
                viewer = opsec_viewer_process(dict(record, foreground_pgid=root["foreground"]))
                if (viewer is not None and viewer["token"] == token and viewer["argv"] == program["argv"]
                        and viewer["workspace"] == program["workspace"] and viewer["script"] == program["script"]
                        and opsec_identity(viewer) == program["guest"]):
                    return
            except (OSError, worker.Refused):
                pass  # The replacement may still be starting up.
            if time.monotonic() >= deadline:
                raise worker.Refused("The replacement did not attach to the exact Opsec Pi guest session")
            time.sleep(0.1)

    def track_closure(self, window, closing=True):
        job = self.request.get("job_id")
        if not job or not window:
            return
        service = "com.terrydaktal.ApplicationLauncher"
        try:
            self.system.call(service, "/Tracker", service + ".Tracker1", "SetLifecycleWindowClosing",
                             "(ssib)", [job, window["id"], window["pid"], closing])
        except Exception as error:
            if not any(name in str(error) for name in ("UnknownMethod", "NameHasNoOwner", "ServiceUnknown")):
                raise

    def desktop(self, stack):
        if self.backend is not None:
            return self.backend.desktop
        from lifecycle_external import Desktop
        desktop = Desktop(self.system)
        stack.callback(desktop.close)
        return desktop

    def capture_resize_history(self, window):
        if not window:
            return None
        try:
            with ExitStack() as stack:
                result = self.desktop(stack).resize_history("capture", window)
            if result is None or result.get("missing"):
                return None
            history = result["history"]
            if not isinstance(history, list) or len(history) > 5 or any(
                    not isinstance(rect, dict) or set(rect) != {"x", "y", "width", "height"}
                    or any(type(value) not in (float, int) or not -1e7 <= value <= 1e7 for value in rect.values())
                    or rect["width"] <= 0 or rect["height"] <= 0 for rect in history):
                raise worker.Refused("Invalid resize history from the compositor")
            return history
        except Exception as error:
            self.event("resize_history_unavailable", action="capture", error=str(error))
            return None

    def apply_resize_history(self, original, replacement, history):
        if not history or not replacement or original["id"] == replacement["id"]:
            return False
        try:
            with ExitStack() as stack:
                result = self.desktop(stack).resize_history("apply", replacement, source=original["id"], history=history)
            if not result or result.get("applied") is not True:
                raise worker.Refused("The replacement window did not accept the resize history")
            self.event("resize_history_transferred", window_id=replacement["id"], count=len(history))
            return True
        except Exception as error:
            self.event("resize_history_unavailable", action="apply", error=str(error))
            return False

    def discard_tmux_viewer(self, staged):
        saved = self.snapshot["owner"]
        if staged["pid"] == saved["pid"]:
            raise worker.Refused("The staged terminal is not distinct from the original")
        original = worker.process(saved["pid"])
        if (original["start"] != saved["start"]
                or original["executable"] != saved.get("exe", saved.get("executable"))
                or not all(worker.same_process(tab["program"]["process"]) for tab in self.tabs)):
            raise worker.Refused("The original terminal or tmux attachment changed; replacement retained for recovery")
        with ExitStack() as stack:
            desktop = self.desktop(stack)
            original_id = self.snapshot["window"]["id"]
            if desktop.call("capture", pid=original["pid"], id=original_id, allowMissing=True).get("missing"):
                raise worker.Refused("The original window disappeared; replacement retained for recovery")
            if not worker.same_process(staged):
                return  # This exact staged terminal has already exited.
            windows = desktop.call("list", pid=staged["pid"])["windows"]
            if len(windows) > 1:
                raise worker.Refused("The replacement has additional windows; retained for recovery")
            descriptor = os.pidfd_open(staged["pid"])
            try:
                if not worker.same_process(staged):
                    return
                if windows:
                    self.track_closure(windows[0])
                signal.pidfd_send_signal(descriptor, signal.SIGTERM)
                if not select.select([descriptor], [], [], 5)[0]:
                    raise worker.Refused("The staged tmux viewer did not close; no force-kill was attempted")
            finally:
                os.close(descriptor)
        self.event("replacement_discarded", pid=staged["pid"])

    def run(self):
        with ExitStack() as lock:
            return self.run_locked(lock)

    def run_locked(self, lock):
        staged = None
        attachment_only = release_attempted = retiring = False
        original_window = resize_source = resize_history = resize_target = None
        history_transferred = False
        marked_original = False
        try:
            self.publish("preparing", "The lifecycle backend is preparing this exact terminal update")
            with self.timings.span("capture", route="compatibility" if self.backend else "native"):
                self.snapshot = self.remote("Capture")
            with self.timings.span("tab_plan"):
                self.tabs = self.capture_tabs(self.snapshot)
            if (self.backend is None and not self.snapshot.get("capabilities", {}).get("hold")
                    and any(not preserves_program(tab) for tab in self.tabs)):
                original_scope = scope_fingerprint(self.tabs)
                with self.timings.span("fallback_select", route="compatibility"):
                    self.backend = self.compatibility_backend()
                    self.owns_backend = True
                    self.snapshot = self.remote("Capture")
                    self.tabs = self.capture_tabs(self.snapshot)
                if scope_fingerprint(self.tabs) != original_scope:
                    raise worker.Refused("The exact application/session scope changed during compatibility handover; nothing was stopped")
                self.event("compatibility_selected", reason="missing-window-hold-api")
            if (self.request.get("scope_fingerprint") is not None
                    and scope_fingerprint(self.tabs) != self.request["scope_fingerprint"]):
                raise worker.Refused("The exact application/session scope changed after preview; nothing was stopped")
            descriptions = []
            for tab in self.tabs:
                program = tab["program"]
                description = f"{program['kind']}: {tab['cwd']}"
                if program["kind"] == "codex":
                    description += f"; conversation {program['argv'][2]}"
                elif program["kind"] in {"agy", "pi"}:
                    description += f"; conversation {program['session_id']}"
                descriptions.append(description)
            attachment_only = all(preserves_program(tab) for tab in self.tabs)
            self.publish("ready", "\n".join(descriptions) + "\nThe terminal and supported applications use the latest installed builds. tmux servers and pane applications stay running.",
                         preserves_processes=attachment_only)
            with self.timings.span("confirmation_wait"):
                self.remote("AwaitConfirmation", timeout=310000)
            if self.request.get("parallel_tmux") is True:
                scope = parallel_tmux_scope(self.snapshot, self.tabs)
                if (not attachment_only or self.request.get("transport") != "external"
                        or self.backend is None or self.owns_backend or not self.request.get("scope_fingerprint")
                        or scope is None or scope != self.request.get("external", {}).get("parallel_scope")):
                    raise worker.Refused("The independent tmux window scope changed; nothing was stopped")
                lock.enter_context(worker.parallel_window_lock(scope))
            else:
                lock.enter_context(worker.operation_lock())
            with self.timings.span("revalidate", attempt=1):
                self.revalidate()
            original_window = self.snapshot.get("window")
            if original_window:
                resize_source = compositor_window(original_window.get("id"), original_window.get("pid"))
                resize_history = self.capture_resize_history(resize_source)
            with self.timings.span("restart_plan"):
                atomic_record(self.directory / "restart-plan.json", dict(protocol=1, request=self.request,
                    snapshot=self.snapshot, tabs=self.tabs, scope="terminal and supported applications; preserve tmux servers and panes",
                    resize_undo_history=resize_history,
                    image_retention="Open descriptors during handover only; no executable backups"))
            self.event("confirmed")
            self.publish("running", "Staging the replacement terminal; original window remains open")
            with self.timings.span("stage_replacement"):
                stage = self.remote("Stage", dict(tabs=self.stage_tabs()))
                if attachment_only:
                    staged = worker.process(stage["pid"])
                    if (staged["pid"] == self.snapshot["owner"]["pid"]
                            or staged["image"] != self.snapshot.get("pinned", self.snapshot.get("installed"))):
                        raise worker.Refused("Cannot verify the staged terminal for a reversible tmux handover")
            with self.timings.span("revalidate", attempt=2):
                self.revalidate()
            if (any(not preserves_program(tab) for tab in self.tabs)
                    and self.snapshot.get("capabilities", {}).get("hold")):
                self.remote("Hold")
            if not attachment_only:
                self.track_closure(original_window)
                marked_original = bool(original_window and self.request.get("job_id"))
            for tab in self.tabs:
                with self.timings.span("stop_application"):
                    self.stop_tab(tab)
            self.event("applications_stopped")
            with self.timings.span("release"):
                release_attempted = True
                self.remote("Release", {"present": not attachment_only})
            self.released = True
            with self.timings.span("verify"):
                verified = self.verify_replacement() or {}
                for tab in self.tabs:
                    if tab["program"]["kind"] == "opsec-viewer":
                        self.verify_original_opsec_viewer(tab)
            if resize_history:
                resize_target = compositor_window(verified.get("replacement_window_id"), verified.get("pid"))
                history_transferred = self.apply_resize_history(resize_source, resize_target, resize_history)
            self.track_closure(original_window)
            marked_original = bool(original_window and self.request.get("job_id"))
            retiring = True
            if self.backend is not None:
                # Retire old clients only after their replacement attachment
                # is verified. The server and its pane applications stay live.
                for tab in self.tabs:
                    if tab["program"]["kind"] == "tmux": self.stop_tab(tab, retire_tmux=True)
            for tab in self.tabs:
                self.verify_return_shells(tab)
            self.publish("closing", "Applications verified; handing over to the replacement window")
            with self.timings.span("commit"):
                committed = self.remote("Commit")
            self.original_closed = bool(committed.get("original_closed"))
            if resize_history and not history_transferred:
                target = compositor_window(committed.get("replacement_window_id"), committed.get("replacement_pid"))
                self.apply_resize_history(resize_source, target, resize_history)
            message = "Terminal and applications updated in place; exact application sessions preserved"
            if any(tab["program"]["kind"] == "agy" for tab in self.tabs):
                message += ". agy sign-in was not verified."
            self.publish("complete", message, **committed)
            self.event("complete")
            return dict(ok=True, message="Terminal update completed and verified")
        except Exception as error:
            message = str(error)
            failure = worker.failure_details(error)
            recovery_failure = None
            self.event("failed", interrupted=self.interrupted, released=self.released, error=message, failure=failure)
            try:
                with self.timings.span("recover"):
                    if attachment_only and release_attempted and not retiring and not self.interrupted:
                        self.discard_tmux_viewer(staged)
                        recovery = {}
                    else:
                        recovery = self.remote("Recover" if self.interrupted or self.released else "Discard")
                        if self.released and not history_transferred:
                            self.apply_resize_history(resize_source, resize_target, resize_history)
                self.original_closed = bool(recovery.get("original_closed", self.original_closed))
                if marked_original and not self.original_closed:
                    with ExitStack() as stack:
                        actual = self.desktop(stack).call("capture", pid=original_window["pid"],
                                                         id=original_window["id"], allowMissing=True)
                        if not actual.get("missing"):
                            self.track_closure(original_window, closing=False)
            except Exception as recovery_error:
                recovery_failure = worker.failure_details(recovery_error)
            try:
                self.publish("failed", message + "; original window retained when possible; inspect recovery records before retrying")
            except Exception:
                pass
            return dict(ok=False, message=message, failure=failure, recovery_failure=recovery_failure)
        finally:
            self.timings.close()
            try:
                if self.owns_backend:
                    self.backend.close()
            finally:
                for descriptor in self.descriptors:
                    os.close(descriptor)
