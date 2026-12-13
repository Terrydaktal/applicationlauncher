"""Capture, rebuild and verify tmux topology and client attachments."""

def run_tmux(server, *arguments, create=False, installed=False, timeout=5):
    environment = os.environ.copy()
    for name in ("TMUX", "TMUX_PANE", "XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"):
        environment.pop(name, None)
    if create and "colour_environment" in server:
        for name in COLOUR_ENVIRONMENT:
            environment.pop(name, None)
            value = server["colour_environment"].get(name)
            if value is not None:
                if not isinstance(value, str) or "\0" in value or len(value) > 8192:
                    raise Refused("Invalid captured tmux colour environment")
                environment[name] = value
    executable = server["binary"] if create or installed else f"/proc/{server['process']['pid']}/exe"
    command = [executable, *([] if create else ["-N"]), "-S", server["socket"], *arguments]
    try:
        output = subprocess.run(command, env=environment, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
    except subprocess.TimeoutExpired as error:
        raise Refused(f"tmux {arguments[0]} timed out; server state must be checked before retrying") from error
    if output.returncode or len(output.stdout) + len(output.stderr) > LIMIT:
        raise Refused(f"tmux {arguments[0]} failed: " + output.stderr.decode(errors="replace")[:1000])
    return output.stdout.decode()


def restart_event(directory, phase, **details):
    path = Path(directory) / "restart-events.jsonl"
    descriptor = os.open(path, os.O_CREAT | os.O_APPEND | os.O_WRONLY | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    with os.fdopen(descriptor, "w") as stream:
        metadata = os.fstat(stream.fileno())
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                or metadata.st_mode & 0o077 or metadata.st_nlink != 1 or metadata.st_size > LIMIT):
            raise Refused("The restart progress record must be a private regular file owned by this user")
        stream.write(json.dumps(dict(unix_ms=time.time_ns() // 1_000_000, phase=phase, **details)) + "\n")
        stream.flush()
        os.fsync(stream.fileno())
    descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def server_listening(server):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(1)
        try:
            connection.connect(server["socket"])
        except OSError as error:
            if error.errno in (errno.ENOENT, errno.ECONNREFUSED):
                return False
            raise Refused("Cannot prove the tmux listener is unused; no replacement will be started") from error
    return True


def tmux_socket_identity(server):
    try:
        metadata = os.stat(server["socket"], follow_symlinks=False)
    except FileNotFoundError:
        return None
    if not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.getuid():
        raise Refused("The tmux socket path no longer identifies a same-user socket")
    return [metadata.st_dev, metadata.st_ino]


def wait_for_tmux_exit(descriptor):
    # /proc/PID/exe can disappear before exit has closed the listening descriptor.
    poll = select.poll()
    poll.register(descriptor, select.POLLIN)
    return any(events & select.POLLIN for _, events in poll.poll(5000))


def wait_for_tmux_socket_release(server):
    deadline = time.monotonic() + 2
    while server_listening(server):
        identity = tmux_socket_identity(server)
        if identity is not None and identity != server["socket_identity"]:
            raise Refused("Another listener took over the tmux socket; it was not modified")
        if time.monotonic() >= deadline:
            raise Refused("The original tmux socket is still accepting connections after server exit")
        time.sleep(0.02)


def replacement_server(server):
    before = os.stat(server["socket"], follow_symlinks=False)
    if not stat.S_ISSOCK(before.st_mode) or before.st_uid != os.getuid():
        raise Refused("The replacement tmux socket is not owned by this user")
    pid = int(run_tmux(server, "display-message", "-p", "#{pid}", installed=True).strip())
    saved = process(pid)
    after = os.stat(server["socket"], follow_symlinks=False)
    if (saved["image"] != server["installed"] or (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino)):
        raise Refused("The replacement tmux server or socket changed; no other server will be modified")
    return dict(server, process=saved, socket_identity=[after.st_dev, after.st_ino])


def tmux_client_socket(saved):
    arguments = saved["arguments"][1:]
    label, explicit, index, explicit_label = "default", None, 0, False
    while index < len(arguments) and arguments[index].startswith("-"):
        option = arguments[index]
        index += 1
        if option in ("-S", "-L", "-f", "-T"):
            if index >= len(arguments):
                raise Refused("Incomplete tmux connection arguments")
            value = arguments[index]
            index += 1
            if option == "-S":
                explicit = value
            elif option == "-L":
                label = value
                explicit_label = True
        elif option.startswith("-S"):
            explicit = option[2:]
        elif option.startswith("-L"):
            label = option[2:]
            explicit_label = True
    environment = {}
    for value in read_limited(f"/proc/{saved['pid']}/environ", 128 * 1024).split(b"\0"):
        key, _, entry = value.partition(b"=")
        if key in (b"TMUX_TMPDIR", b"TMUX"):
            environment[key.decode()] = os.fsdecode(entry)
    if not explicit and not explicit_label and "TMUX" in environment:
        explicit = environment["TMUX"].rsplit(",", 2)[0]
    if not label or "/" in label:
        raise Refused("Invalid tmux socket label")
    return explicit or str(Path(environment.get("TMUX_TMPDIR", "/tmp")) / f"tmux-{os.getuid()}" / label)


def tmux_client(saved, *, expected_server=None, attachment_timeout=0):
    # A verified restart plan already identifies the listener. Confirm the
    # attachment by PID on that listener rather than re-inferring it from argv.
    socket = expected_server["socket"] if expected_server is not None else tmux_client_socket(saved)
    binary = latest_binary("tmux")
    deadline = time.monotonic() + attachment_timeout
    while True:
        try:
            metadata = os.stat(socket)
        except FileNotFoundError as error:
            raise Refused(f"The {'recorded' if expected_server is not None else 'selected'} tmux listener is unavailable: {socket}") from error
        if not Path(socket).is_absolute() or metadata.st_uid != os.getuid() or not stat.S_ISSOCK(metadata.st_mode):
            raise Refused("A same-user tmux socket is required")
        socket_identity = [metadata.st_dev, metadata.st_ino]
        if expected_server is not None and (socket_identity != expected_server["socket_identity"]
                or not same_process(expected_server["process"])):
            raise Refused("The tmux client did not attach to the exact existing server/session")
        server = dict(socket=socket, binary=binary, process=saved, socket_identity=socket_identity)
        timeout = 5
        if attachment_timeout:
            if not same_process(saved):
                raise Refused("The replacement tmux client exited or changed during attachment")
            timeout = min(timeout, deadline - time.monotonic())
            if timeout <= 0:
                raise Refused("The replacement tmux client did not attach before the startup timeout")
        output = run_tmux(server, "list-clients", "-F", "#{client_pid}\t#{pid}\t#{session_id}\t#{session_name}", timeout=timeout)
        rows = (line.split("\t") for line in output.splitlines())
        matches = [row for row in rows if row[0] == str(saved["pid"])]
        if matches or not attachment_timeout:
            break
        # The client can have exec'd tmux before the server registers its attachment.
        time.sleep(min(0.05, max(0, deadline - time.monotonic())))
    if len(matches) != 1 or len(matches[0]) != 4:
        raise Refused("The exact tmux client could not be identified")
    _, pid, session, name = matches[0]
    if expected_server is not None and pid != str(expected_server["process"]["pid"]):
        raise Refused("The tmux client did not attach to the exact existing server/session")
    server["process"] = process(int(pid))
    server["installed"] = file_identity(server["binary"])
    return server, session, name


def rows(text, width):
    result = [line.split("\t") for line in text.splitlines()]
    if len(result) > 1024 or any(len(row) != width for row in result):
        raise Refused("Unsupported control characters or oversized tmux session metadata")
    return result


def client_connection(server, pid, installed=False):
    values = rows(run_tmux(server, "list-clients", "-F",
        "#{client_pid}\t#{pid}\t#{session_id}\t#{session_name}\t#{session_created}\t#{client_tty}\t#{client_control_mode}\t#{client_readonly}\t#{client_flags}",
        installed=installed), 9)
    matches = [row for row in values if row[0] == str(pid)]
    if len(matches) != 1:
        raise Refused("The exact tmux client is no longer attached; reopen Show Info")
    _, server_pid, session, name, created, tty, control, readonly, flags = matches[0]
    flags = set(filter(None, flags.split(",")))
    supported = {"attached", "focused", "UTF-8", "read-only", "ignore-size", "no-detach-on-destroy"}
    if (server_pid != str(server["process"]["pid"]) or not session.startswith("$")
            or not session[1:].isascii() or not session[1:].isdigit()
            or not created.isascii() or not created.isdigit() or int(created) <= 0
            or not name or not tty.startswith("/dev/") or control != "0"
            or readonly not in {"0", "1"} or flags - supported
            or (readonly == "1") != ("read-only" in flags) or "attached" not in flags):
        raise Refused("Unsupported tmux client mode or incomplete connection identity; no client was detached")
    return dict(session_id=session, session_name=name, session_created=int(created), tty=tty,
                read_only=readonly == "1", flags=sorted(flags - {"attached", "focused"}))


def require_client_server(plan, installed=False):
    server, client = plan["server"], plan["client"]
    metadata = os.stat(server["socket"], follow_symlinks=False)
    if (not same_process(server["process"]) or not stat.S_ISSOCK(metadata.st_mode)
            or metadata.st_uid != os.getuid() or [metadata.st_dev, metadata.st_ino] != server["socket_identity"]
            or file_identity(server["binary"]) != server["installed"]):
        raise Refused("The tmux server, socket or installed client binary changed; no other server will be used")
    identity = run_tmux(server, "display-message", "-p", "-t", client["session_id"],
                        "#{pid}\t#{session_id}\t#{session_created}", installed=installed).strip()
    if identity != f"{server['process']['pid']}\t{client['session_id']}\t{client['session_created']}":
        raise Refused("The exact tmux session changed; no replacement session will be created")
    # Never alter session policy just to make a reconnect possible. Refuse even
    # with other clients present: they could disappear during the handover.
    for arguments in [("show-options", "-sv", "exit-unattached"),
                      ("show-options", "-Av", "-t", client["session_id"], "destroy-unattached")]:
        if run_tmux(server, *arguments, installed=installed).strip() not in {"off", "0"}:
            raise Refused("tmux exit-unattached and destroy-unattached must be off before updating a client; no options were changed")


def client_plan(server, binding, root, active):
    require_handoff(binding)
    require_dedicated_tree(root, active)
    if root["pid"] != active["pid"] and kind(root) not in {"fish", "bash"}:
        raise Refused("The tmux client has an unsupported terminal launcher; no process was stopped")
    client = client_connection(server, active["pid"])
    plan = dict(kind="tmux_client", server=server, binding=binding, root=root, client=client)
    # A real read-only command from the installed binary checks protocol
    # compatibility while the original client is still connected.
    require_client_server(plan, installed=True)
    if client_connection(server, active["pid"], installed=True) != client:
        raise Refused("The tmux client changed during its compatibility check; refresh the preview")
    plan["program"] = dict(kind="tmux", process=active, argv=client_attach_arguments(server, client),
                           cwd=active["cwd"], installed=server["installed"])
    return plan


def client_attach_arguments(server, client):
    attach = ["attach-session", "-E", "-t", client["session_id"]]
    flags = [flag for flag in client["flags"] if flag != "UTF-8"]
    if flags:
        attach += ["-f", ",".join(flags)]
    # -N forbids server creation. The server-side guard also rejects a different
    # server/session appearing at the same socket between validation and exec.
    condition = "#{&&:#{==:#{pid},%d},#{&&:#{==:#{session_id},%s},#{==:#{session_created},%d}}}" % (
        server["process"]["pid"], client["session_id"], client["session_created"])
    return [server["binary"], *(["-u"] if "UTF-8" in client["flags"] else []), "-N", "-S", server["socket"],
            "if-shell", "-F", "-t", client["session_id"], condition, shlex.join(attach),
            "display-message -p 'Original tmux server/session changed; client not attached'"]


def require_client_plan(plan):
    require_client_server(plan, installed=True)
    root, active = foreground(plan["binding"]["child_pid"], plan["binding"]["foreground_pgid"])
    if (not same_process(plan["root"]) or not same_process(plan["program"]["process"])
            or active["pid"] != plan["program"]["process"]["pid"]
            or client_connection(plan["server"], active["pid"], installed=True) != plan["client"]):
        raise Refused("The selected tmux client or terminal process chain changed; no client was detached")
    require_dedicated_tree(root, active)


def client_tab_command(plan, descriptors, directory):
    root, arguments = plan["root"], plan["program"]["argv"]
    if root["pid"] == plan["program"]["process"]["pid"]:
        return fish_command(arguments[0], arguments, latest_binary("fish"))
    descriptor = os.open(f"/proc/{root['pid']}/exe", os.O_RDONLY | os.O_CLOEXEC)
    descriptors.append(descriptor)
    shell = f"/proc/{os.getpid()}/fd/{descriptor}"
    if file_identity(shell) != root["image"]:
        raise Refused("The terminal's return shell changed before client replacement")
    aliases = Path(directory) / "return-shell"
    aliases.mkdir(mode=0o700)
    alias = aliases / kind(root)
    alias.symlink_to(shell)
    shell = str(alias)
    # Preserve the launcher's running shell image, not a newer installed shell.
    # The pinned descriptor survives its graceful exit until the new shell loads.
    if kind(root) == "fish":
        return fish_command(arguments[0], arguments, shell)
    startup = aliases / "bashrc"
    descriptor = os.open(startup, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "w") as stream:
        stream.write('if [[ -f "$HOME/.bashrc" ]]; then . "$HOME/.bashrc"; fi\n' + shlex.join(arguments) + "\n")
        stream.flush()
        os.fsync(stream.fileno())
    return [shell, "--noprofile", "--rcfile", str(startup), "-i"]


def verify_client(plan, root_pid):
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        require_client_server(plan, installed=True)
        try:
            root = process(root_pid)
            _, active = foreground(root_pid, root["foreground"])
            connection = client_connection(plan["server"], active["pid"], installed=True)
            expected = dict(plan["client"], tty=connection["tty"])
            if (active["image"] == plan["server"]["installed"] and kind(active) == "tmux"
                    and connection == expected
                    and str(plan["program"]["process"]["pid"]) not in run_tmux(
                        plan["server"], "list-clients", "-F", "#{client_pid}", installed=True).splitlines()):
                return active["pid"]
        except (OSError, ProcessLookupError, ValueError, Refused):
            pass
        time.sleep(0.05)
    raise Refused("The updated tmux client did not reattach to the exact original session; use the retained recovery plan")


SERVER_VIEWER_START = """
import os, pathlib, shlex, sys, time
gate, binary, listener, session = sys.argv[1:]
deadline = time.monotonic() + 120
while time.monotonic() < deadline:
    try:
        owner = pathlib.Path(gate).read_text().strip()
    except FileNotFoundError:
        time.sleep(0.05)
        continue
    if owner.isascii() and owner.isdecimal() and 1 < int(owner) < 2**31:
        attach = shlex.join(["attach-session", "-t", "=" + session])
        os.execv(binary, [binary, "-N", "-S", listener, "if-shell", "-F", "-t", "=" + session,
                          "#{==:#{pid}," + owner + "}", attach,
                          "display-message -p 'The tmux replacement server changed; not attached'"])
    break
print("tmux did not reattach; check the updater's recovery report", file=sys.stderr)
"""


def server_viewer_command(server, session, gate):
    python = "/usr/bin/python3"
    argv = [python, "-I", "-c", SERVER_VIEWER_START, str(gate), server["binary"], server["socket"], session]
    return fish_command(python, argv, latest_binary("fish"))


def release_server_viewers(gate, server=None):
    pending = gate.with_suffix(".tmp")
    with os.fdopen(os.open(pending, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600), "w") as output:
        output.write(str(server["process"]["pid"] if server else 0))
    os.replace(pending, gate)


def require_safe_viewer_detach(plan):
    sessions = sorted({row["session"] for row in plan["bindings"]})
    if not sessions:
        return
    options = ["show-options", "-sv", "exit-unattached"]
    for session in sessions:
        tmux_ids(session, "$")
        options.extend([";", "show-options", "-Av", "-t", session, "destroy-unattached"])
    values = run_tmux(plan["server"], *options).splitlines()
    if len(values) != 1 + len(sessions) or any(value not in {"off", "0"} for value in values):
        raise Refused("tmux exit-unattached and local sessions' destroy-unattached must be off before replacing the server")


def verify_viewer_sessions(server, bindings, roots):
    # The tab PID belongs to Fish; the attached foreground child belongs to tmux.
    pending = list(bindings)
    deadline = time.monotonic() + 10
    while pending and time.monotonic() < deadline:
        attached = dict(rows(run_tmux(server, "list-clients", "-F", "#{client_pid}\t#{session_name}"), 2))
        for row in pending.copy():
            root = process(roots[row["binding"]["tab_uuid"]])
            try:
                _, child = foreground(root["pid"], root["foreground"])
            except (OSError, Refused):
                continue
            session = attached.get(str(child["pid"]))
            if session is not None:
                if session != row["session_name"] or child["image"] != server["installed"]:
                    raise Refused("A replacement tmux client has the wrong build or session")
                pending.remove(row)
        if pending:
            time.sleep(0.05)
    if pending:
        raise Refused("A replacement tmux client failed to attach")


def pane_plan(server, pane_id, requested=None, *, allow_exited=False, preserve_pi_build=False):
    values = rows(run_tmux(server, "display-message", "-p", "-t", pane_id,
                          "#{pane_id}\t#{pane_pid}\t#{pane_dead}"), 3)
    if len(values) != 1 or values[0][0] != pane_id or values[0][2] not in {"0", "1"}:
        raise Refused("The tmux pane is missing or its state is unknown")
    if values[0][2] == "1":
        if not allow_exited:
            raise Refused("The tmux pane has already exited; there is no running program to update")
        state = rows(run_tmux(server, "display-message", "-p", "-t", pane_id,
                             "#{pane_id}\t#{pane_pid}\t#{pane_dead}\t#{pane_dead_status}\t#{pane_dead_signal}"), 5)
        if len(state) != 1 or state[0][:3] != values[0]:
            raise Refused("The exited pane changed during inspection")
        _, pid, _, status, signum = state[0]
        remain = run_tmux(server, "show-options", "-p", "-v", "-t", pane_id, "remain-on-exit").strip()
        code = 1
        if status.isascii() and status.isdecimal() and len(status) <= 3 and int(status) <= 255:
            code = int(status)
        elif signum.isascii() and signum.isdecimal() and len(signum) <= 3 and 0 < int(signum) < 128:
            code = 128 + int(signum)
        return dict(exited=dict(pid=pid, status=status, signal=signum, code=code), remain_on_exit=remain)
    root = process(int(values[0][1]))
    _, active = foreground(root["pid"], root["foreground"])
    program = selected_program_plan(active, requested, preserve_pi_build=preserve_pi_build)
    require_dedicated_tree(root, active, program)
    remain = run_tmux(server, "show-options", "-p", "-v", "-t", pane_id, "remain-on-exit").strip()
    return dict(pane_id=pane_id, root=root, program=program, remain_on_exit=remain)


def tab_for_client(client, records):
    candidates = []
    for binding in records:
        try:
            root = process(int(binding["child_pid"]))
            cursor = client
            for _ in range(32):
                if cursor["pid"] == root["pid"]:
                    require_handoff(binding)
                    require_dedicated_tree(root, client)
                    candidates.append(binding)
                    break
                if cursor["parent"] <= 1 or cursor["tty"] != root["tty"]:
                    break
                cursor = process(cursor["parent"])
        except (OSError, ProcessLookupError, KeyError):
            continue
    if len(candidates) != 1:
        raise Refused("Every tmux client must map unambiguously to a restart-capable xfce4-terminal tab")
    return candidates[0]


def remote_mosh_client(client, records=()):
    """Only verified mosh descendants may be disconnected without a local tab handoff."""
    local_pids = {str(record.get(key)) for record in records for key in ("owner_pid", "child_pid")}
    cursor, ancestry = client, []
    try:
        if kind(client) != "tmux" or not client["tty"]:
            return None
        for _ in range(32):
            if str(cursor["pid"]) in local_pids or kind(cursor) == "xfce4-terminal":
                return None
            ancestry.append({key: cursor[key] for key in ("pid", "start", "parent", "group", "tty", "image", "executable")})
            if kind(cursor) == "mosh-server":
                return dict(transport="mosh", ancestry=ancestry)
            if cursor["parent"] <= 1 or cursor["tty"] != client["tty"]:
                return None
            cursor = process(cursor["parent"])
    except (OSError, ValueError, KeyError, Refused):
        return None
    return None


def server_panes(server):
    return [list(row) for row in dict.fromkeys(tuple(row) for row in rows(run_tmux(
        server, "list-panes", "-a", "-F", "#{window_id}\t#{pane_id}\t#{pane_index}\t#{pane_active}"), 4))]


def server_plan(server, records):
    sessions = rows(run_tmux(server, "list-sessions", "-F",
        "#{session_id}\t#{session_name}\t#{session_created}\t#{session_group}\t#{window_id}"), 5)
    if not sessions or any(row[3] for row in sessions):
        raise Refused("Empty or grouped tmux sessions are not supported for server replacement")
    windows = rows(run_tmux(server, "list-windows", "-a", "-F",
        "#{session_id}\t#{window_id}\t#{window_index}\t#{window_name}\t#{window_layout}\t#{window_width}\t#{window_height}\t#{window_zoomed_flag}"), 8)
    window_ids = list(dict.fromkeys(row[1] for row in windows))
    sizing = {}
    if window_ids:
        queries = []
        for window_id in window_ids:
            tmux_ids(window_id, "@")
            queries.extend(["show-options", "-Aw", "-t", window_id, "window-size", ";"])
        options = run_tmux(server, *queries[:-1]).splitlines()
        if len(options) != len(window_ids):
            raise Refused("Could not identify tmux window sizing policy")
        for window_id, row in zip(window_ids, options):
            option, _, policy = row.partition(" ")
            if option not in {"window-size", "window-size*"} or policy not in {"manual", "latest", "largest", "smallest"}:
                raise Refused("Unknown tmux window sizing policy")
            sizing[window_id] = None if option.endswith("*") else policy
    panes = server_panes(server)
    if len(panes) > 128:
        raise Refused("More than 128 tmux panes exceed the bounded server-replacement limit")
    clients = rows(run_tmux(server, "list-clients", "-F", "#{client_pid}\t#{session_id}\t#{session_name}"), 3)
    programs, exited_panes, blockers = {}, {}, []
    session_names = {row[0]: row[1] for row in sessions}
    window_sessions = {row[1]: row[0] for row in windows}
    for window, pane, _, _ in panes:
        try:
            saved = pane_plan(server, pane, allow_exited=True, preserve_pi_build=True)
            (exited_panes if "exited" in saved else programs)[pane] = saved
        except (OSError, ValueError, Refused) as error:
            blockers.append(f"Pane {pane} ({session_names[window_sessions[window]]}): {error}")
    bindings, remote_clients = [], []
    for pid, session, name in clients:
        client = process(int(pid))
        try:
            binding = tab_for_client(client, records)
        except Refused as error:
            remote = remote_mosh_client(client, records)
            if remote is not None:
                remote_clients.append(dict(remote, client=client, session=session, session_name=name))
                continue
            blockers.append(f"Session {name!r} (tmux client PID {pid}): {error}")
            continue
        bindings.append(dict(binding=binding, client=client, session=session, session_name=name))
    if blockers:
        raise Refused("No sessions were stopped.\n" + "\n".join(blockers))
    if len({row["binding"]["tab_uuid"] for row in bindings}) != len(bindings):
        raise Refused("Multiple tmux clients share one terminal tab; server replacement refused")
    colours = {}
    for line in run_tmux(server, "show-environment", "-g").splitlines():
        name, separator, value = line.partition("=")
        if separator and name in COLOUR_ENVIRONMENT:
            colours[name] = value
    server = dict(server, colour_environment=colours)
    plan = dict(kind="tmux_server", server=server, sessions=sessions, windows=windows, panes=panes,
                programs=programs, exited_panes=exited_panes, bindings=bindings, remote_clients=remote_clients, sizing=sizing)
    require_safe_viewer_detach(plan)
    return plan


def server_restart_scope(plan):
    server = plan["server"]
    sessions = {row[0]: row[1] for row in plan["sessions"]}
    windows = {row[1]: row for row in plan["windows"]}
    panes = []
    for window, pane, index, _ in plan["panes"]:
        if pane in plan.get("exited_panes", {}):
            exited = plan["exited_panes"][pane]["exited"]
            reason = f"signal {exited['signal']}" if exited["signal"] else f"status {exited['status'] or 'unknown'}"
            application, cwd = f"Exited pane ({reason}); no program will start", ""
        else:
            program = plan["programs"][pane]["program"]
            application, cwd = program["kind"], program["cwd"]
        panes.append(dict(session=sessions[windows[window][0]], window_index=windows[window][2],
                          pane_index=index, application=application, cwd=cwd))
    return dict(identity=dict(pid=server["process"]["pid"], start_ticks=server["process"]["start"],
                              socket_path=server["socket"]), executable=server["binary"],
                sessions=list(sessions.values()), windows=len(windows),
                terminal_tabs=len(plan["bindings"]), panes=panes,
                remote_clients=[dict(pid=row["client"]["pid"], session=row["session_name"], transport=row["transport"])
                                for row in plan.get("remote_clients", [])])


def require_server_clients(plan):
    clients = plan["bindings"] + plan.get("remote_clients", [])
    current = rows(run_tmux(plan["server"], "list-clients", "-F", "#{client_pid}\t#{session_id}\t#{session_name}"), 3)
    expected = [[str(row["client"]["pid"]), row["session"], row["session_name"]] for row in clients]
    if sorted(current) != sorted(expected) or any(not same_process(row["client"]) for row in clients):
        raise Refused("The tmux client bindings changed before shutdown")
    for row in plan.get("remote_clients", []):
        current = remote_mosh_client(process(row["client"]["pid"]))
        if current != {key: row[key] for key in ("transport", "ancestry")}:
            raise Refused("A remote mosh client identity or ancestry changed before shutdown")


def restore_receipt(directory, old_pane):
    if not old_pane.startswith("%") or not old_pane[1:].isdigit():
        raise Refused("Invalid saved tmux pane identity")
    return Path(directory) / f"pane-{old_pane[1:]}.exit.json"


def verify_server_programs(plan, replacement, pane_map, directory):
    scope = server_restart_scope(plan)
    progress = dict(server_replaced=True, clients_reattached=len(plan["bindings"]), finished=False, panes=[])
    exited = plan.get("exited_panes", {})
    actual = {pane: (pid, dead, status) for pane, pid, dead, status in rows(run_tmux(
        replacement, "list-panes", "-a", "-F", "#{pane_id}\t#{pane_pid}\t#{pane_dead}\t#{pane_dead_status}"), 4)}
    for old_row, pane in zip(plan["panes"], scope["panes"]):
        old_pane = old_row[1]
        new_pane = pane_map[old_pane]
        status, message = "pending", "Waiting for application startup"
        if old_pane in exited:
            if actual.get(new_pane, (None, None, None))[1:] == ("1", str(exited[old_pane]["exited"]["code"])):
                status, message = "retained", "Recreated as an exited pane; no application was launched"
            else:
                status, message = "failed", "The exited pane could not be verified after reattachment"
        progress["panes"].append(dict(pane, pane_id=new_pane, status=status, message=message))
    records = {row[1]: record for row, record in zip(plan["panes"], progress["panes"])}
    roots = {pane: row[0] for pane, row in actual.items()}
    started = time.monotonic()
    pending = {old: pane_map[old] for old in plan["programs"]}
    atomic_record(Path(directory) / "restore-status.json", progress)
    while pending:
        if not same_process(replacement["process"]):
            raise Refused("The replacement tmux server exited during application restoration; inspect the recovery plan")
        changed = False
        for old_pane, new_pane in list(pending.items()):
            program = plan["programs"][old_pane]["program"]
            record = records[old_pane]
            previous = (record["status"], record["message"])
            try:
                if new_pane not in roots:
                    raise ProcessLookupError("The recreated pane is missing")
                check_program(program, int(roots[new_pane]))
                record.update(status="restored", message="Running executable, directory and exact session verified")
                del pending[old_pane]
            except (OSError, ValueError, Refused) as error:
                record["message"] = str(error)[:400]
                receipt = restore_receipt(directory, old_pane)
                exited = None
                try:
                    exited, _ = owned_json(receipt)
                except FileNotFoundError:
                    pass
                except (OSError, ValueError, Refused):
                    record.update(status="failed", message="The application exit receipt could not be verified; inspect this pane")
                if exited is not None:
                    record.update(status="failed", message=f"Application launcher exited (status {exited.get('exit_code', 'unknown')}); inspect this pane's error output and resume only this application")
                elif isinstance(error, ProcessLookupError):
                    record.update(status="failed", message="The recreated pane's process exited before restoration could be verified")
                elif time.monotonic() - started >= startup_timeout(program):
                    record.update(status="failed", message="Verification timed out: " + record["message"])
                if record["status"] == "failed":
                    del pending[old_pane]
            if previous != (record["status"], record["message"]):
                changed = True
                if record["status"] != "pending":
                    restart_event(directory, "application_restored" if record["status"] == "restored" else "application_restore_failed",
                                  pane=new_pane, session=record["session"], application=program["kind"], message=record["message"])
        if changed:
            atomic_record(Path(directory) / "restore-status.json", progress)
        if pending:
            time.sleep(0.1)
    progress["finished"] = True
    if not same_process(replacement["process"]) or not server_listening(replacement):
        raise Refused("The replacement tmux server is no longer running; inspect the recovery plan")
    atomic_record(Path(directory) / "restore-status.json", progress)
    return progress


def recreate_server(plan, directory, commands=None):
    server = plan["server"]
    exited = plan.get("exited_panes", {})
    replacement = None
    session_map, window_map, pane_map, gates = {}, {}, {}, []
    def creation(*arguments):
        nonlocal replacement
        if replacement is not None:
            metadata = os.stat(server["socket"], follow_symlinks=False)
            if (not same_process(replacement["process"])
                    or [metadata.st_dev, metadata.st_ino] != replacement["socket_identity"]):
                raise Refused("The gated replacement server disappeared or changed; no new server will be started")
            return run_tmux(replacement, *arguments).strip()
        if arguments[0] != "new-session":
            raise Refused("A replacement must start with the first captured session")
        for attempt in range(1, 4):
            if file_identity(server["binary"]) != server["installed"]:
                raise Refused("The selected tmux binary changed before startup")
            if server_listening(server):
                raise Refused("Another listener already owns this socket; it was not modified")
            restart_event(directory, "starting_server", attempt=attempt, session=arguments[arguments.index("-s") + 1])
            try:
                result = run_tmux(server, *arguments, create=True).strip()
            except Refused as error:
                restart_event(directory, "startup_failed", attempt=attempt, command=arguments[0], error=str(error))
                # Only a confirmed startup exit with no listener is safe to retry. Gates
                # are still closed, so no application/conversation has been started.
                if "server exited unexpectedly" not in str(error) or server_listening(server) or attempt == 3:
                    raise
                continue
            replacement = replacement_server(server)
            restart_event(directory, "server_started", pid=replacement["process"]["pid"],
                          start=replacement["process"]["start"], socket_identity=replacement["socket_identity"])
            return result
    def gated(pane):
        if pane in exited:
            # Keep layout construction independent of an exited pane's original command.
            return ["-c", "/", "/bin/sleep", "120"]
        program = plan["programs"][pane]["program"]
        gate = Path(directory) / ("gate-" + pane.removeprefix("%"))
        if gate.exists() or gate.is_symlink():
            raise Refused("A program startup gate already exists; the old operation cannot be replayed blindly")
        receipt = restore_receipt(directory, pane)
        if receipt.exists() or receipt.is_symlink():
            raise Refused("An application exit receipt already exists; inspect the previous operation")
        gates.append(gate)
        # A closed gate ensures no duplicate Codex session starts before every binding is rebuilt.
        command = 'while [ ! -f "$1" ]; do sleep 0.05; done; shift; exec "$@"'
        argv = commands[pane]["argv"] if commands is not None else pane_command(program, receipt)
        return ["-c", program["cwd"], "/bin/sh", "-c", command, "application-update-gate", str(gate), *argv]
    for old_session, name, _, _, active_window in plan["sessions"]:
        session_windows = [row for row in plan["windows"] if row[0] == old_session]
        if not session_windows:
            raise Refused("A captured tmux session has no windows")
        first_window = session_windows[0]
        returned = creation("new-session", "-d", "-P", "-F", "#{session_id}\t#{window_id}",
                            "-s", name, "-x", first_window[5], "-y", first_window[6], "/bin/sleep", "120")
        session, placeholder = tmux_ids(returned, "$@")
        session_map[old_session] = session
        windows, members_by_window = [], {}
        for row in session_windows:
            _, old_window, index, title, layout, width, height, zoomed = row
            members = sorted([pane for pane in plan["panes"] if pane[0] == old_window], key=lambda value: int(value[2]))
            if not members:
                raise Refused("A captured tmux window has no panes")
            members_by_window[old_window] = members
            windows.append(dict(source=old_window, index=index, name=title, layout=layout, width=width, height=height,
                                zoomed=zoomed == "1", size_policy=plan.get("sizing", {}).get(old_window),
                                active=next((i for i, pane in enumerate(members) if pane[3] == "1"), 0),
                                panes=[] if old_window in window_map else [gated(pane[1]) for pane in members]))
        for source, (_, panes) in replay_windows(creation, session, placeholder, windows, window_map).items():
            for (_, old_pane, _, _), pane in zip(members_by_window[source], panes, strict=True):
                pane_map[old_pane] = pane
                previous_remain = plan["programs"].get(old_pane, {}).get("remain_on_exit", "")
                if previous_remain:
                    creation("set-option", "-p", "-t", pane, "remain-on-exit", previous_remain)
        active_index = next(row[2] for row in session_windows if row[1] == active_window)
        creation("select-window", "-t", f"{session}:{active_index}", ";", "kill-window", "-t", placeholder)
        restart_event(directory, "session_gated", session=name, pane_map=pane_map, gates=[str(path) for path in gates])
    for old_pane, saved in exited.items():
        pane = pane_map[old_pane]
        code = str(saved["exited"]["code"])
        creation("set-option", "-p", "-t", pane, "remain-on-exit", "on", ";",
                 "respawn-pane", "-k", "-t", pane, "/bin/sh", "-c", 'exit "$1"', "exited-pane", code)
        deadline = time.monotonic() + 2
        while creation("display-message", "-p", "-t", pane, "#{pane_dead}:#{pane_dead_status}") != "1:" + code:
            if time.monotonic() >= deadline:
                raise Refused(f"Could not recreate exited pane {old_pane} without launching its application")
            time.sleep(0.02)
        remain = saved["remain_on_exit"]
        creation("set-option", "-p", "-t", pane, *(["remain-on-exit", remain] if remain else ["-u", "remain-on-exit"]))
    return gates, pane_map


def release_server_programs(plan, replacement, gates, directory):
    attached = {binding["session"] for binding in plan["bindings"]}
    viewers = {}
    for session, window, *_ in plan["windows"]:
        if session in attached:
            viewers.setdefault(window, set()).add(session)
    needs_palette = {pane: viewers.get(window, set()) for window, pane, *_ in plan["panes"]
                     if plan["programs"].get(pane, {}).get("program", {}).get("kind") in {"codex", "agy", "pi"}}
    pending = {}
    for gate in gates:
        pane = "%" + gate.name.removeprefix("gate-")
        pending[gate] = needs_palette.get(pane, set())
    session_ids = {}
    if any(pending.values()):
        try:
            actual = dict(rows(run_tmux(replacement, "list-sessions", "-F", "#{session_name}\t#{session_id}", timeout=1), 2))
            session_ids = {old: actual[name] for old, name, *_ in plan["sessions"] if old in attached and name in actual}
        except Refused:
            pass
    deadline = time.monotonic() + 5
    while pending:
        remaining = deadline - time.monotonic()
        statuses = {}
        if session_ids and remaining > 0 and any(pending.values()):
            try:
                records = run_tmux(replacement, "list-clients", "-F", PALETTE_FORMAT, timeout=min(remaining, 1))
            except Refused:
                records = ""
            statuses = {old: palette_status(records, replacement["process"]["pid"], current)
                        for old, current in session_ids.items()}
        for gate, sessions in list(pending.items()):
            states = {statuses.get(session, "waiting") if session in session_ids else "unavailable" for session in sessions}
            if states and "ready" not in states:
                if "waiting" in states and remaining > 0:
                    continue
                reason = "timeout" if remaining <= 0 else ("unsupported" if "unsupported" in states else "unavailable")
                restart_event(directory, "palette_unverified", pane=gate.name, reason=reason)
            descriptor = os.open(gate, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            os.close(descriptor)
            del pending[gate]
        if pending:
            time.sleep(min(0.05, max(0, remaining)))


def preflight_server(plan, directory):
    restart_event(directory, "startup_check")
    # A short private path also stays within the AF_UNIX socket-path limit.
    with tempfile.TemporaryDirectory(prefix="launcher-tmux-startup-") as temporary:
        probe = dict(plan, server=dict(plan["server"], socket=str(Path(temporary) / "server.sock")))
        try:
            gates, pane_map = recreate_server(probe, temporary)
            checked = replacement_server(probe["server"])
            sessions = run_tmux(checked, "list-sessions", "-F", "#{session_name}").splitlines()
            if (sorted(sessions) != sorted(row[1] for row in plan["sessions"])
                    or len(pane_map) != len(plan["programs"]) + len(plan.get("exited_panes", {}))
                    or any(gate.exists() for gate in gates)):
                raise Refused("The replacement tmux startup check did not preserve all gated sessions and panes")
        except Exception as error:
            restart_event(directory, "startup_check_failed", error=str(error))
            raise Refused(f"Replacement tmux startup check failed; original sessions were not stopped: {error}") from error
        finally:
            if server_listening(probe["server"]):
                checked = replacement_server(probe["server"])
                run_tmux(checked, "kill-server")
                deadline = time.monotonic() + 5
                while same_process(checked["process"]) and time.monotonic() < deadline:
                    time.sleep(0.05)
                if same_process(checked["process"]):
                    raise Refused("The private tmux startup check did not stop; original sessions were not stopped")
    restart_event(directory, "startup_check_complete")
