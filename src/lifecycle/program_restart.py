"""Build, stop and verify an exact application restart."""

def stop_codex(saved):
    if kind(saved) != "codex":
        return
    if not same_process(saved):
        raise Refused("Codex process identity changed before interruption")
    descriptor = os.pidfd_open(saved["pid"])
    try:
        if not same_process(saved):
            raise Refused("Codex process identity changed before interruption")
        for _ in range(2):
            signal.pidfd_send_signal(descriptor, signal.SIGINT)
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                if not same_process(saved):
                    return
                time.sleep(0.05)
        raise Refused("Codex did not exit after two graceful interrupts; no force-kill was attempted")
    finally:
        os.close(descriptor)


def exit_receipt(path):
    command = ["/usr/bin/python3", "-I", "-c",
               "import json,os,sys;fd=os.open(sys.argv[1],os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW,0o600);"
               "os.write(fd,json.dumps({'exit_code':int(sys.argv[2])}).encode());os.close(fd)", str(path)]
    return shlex.join(command) + " $status"


def returns_to_fish(program):
    return program["kind"] in {"codex", "agy", "htop", "nvtop", "pi", "tmux", "transcription-server"}


def fish_command(executable, arguments, shell, receipt=None, *, environment_file=None, title="", kind=""):
    return fish_argv(START_PROGRAM, shell, kind, executable, arguments,
                     environment_file or "", title or "", exit_receipt(receipt) if receipt is not None else None)


def program_launch_command(program, receipt=None, *, return_shell=None, preserve_argv0=False,
                           environment_file=None, title=""):
    arguments = program["argv"]
    executable, *options = arguments
    if returns_to_fish(program):
        if return_shell is None:
            shell = latest_binary("fish")
            return_shell = dict(executable=shell, argv0=shell)
        argv0 = executable if program["kind"] == "pi" else program["process"]["arguments"][0]
        argv = fish_command(executable, [argv0, *options],
                            return_shell["argv0"], receipt, environment_file=environment_file,
                            title=title, kind=program["kind"])
        executable = return_shell["executable"]
    else:
        argv = [program["process"]["arguments"][0], *options] if preserve_argv0 else arguments
    return dict(executable=executable, argv=argv)


def login_context_file(environment, descriptors):
    data = json.dumps(environment).encode("ascii")
    if len(data) > 16384:
        raise Refused("The restart environment is too large for a safe handoff")
    # Commands can be retained or passed to tmux. Only pass a descriptor path,
    # never encode the login settings in argv or serialize them into a plan.
    descriptor = os.memfd_create("agy-login-context", os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
    descriptors.append(descriptor)
    with os.fdopen(descriptor, "wb", closefd=False) as stream:
        stream.write(data)
    fcntl.fcntl(descriptor, fcntl.F_ADD_SEALS,
        fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL)
    return f"/proc/{os.getpid()}/fd/{descriptor}"


def prepare_program_launch(program, descriptors, *, prepared_command=None, **command_options):
    pin = program.get("pi_restore_pin")
    if pin:
        result = subprocess.run([program["argv"][0], *pi_pin_arguments(pin), "--check-pinned-client"],
                                cwd=program["cwd"], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                text=True, timeout=30)
        if result.returncode:
            raise Refused("Pi's pinned runtime failed its read-only launch check: " + result.stderr.strip()[:300])
    launch = with_launch_context(program)
    environment_file = None
    if "agy_login_environment" in launch:
        environment_file = login_context_file(launch["agy_login_environment"], descriptors)
    elif "transcription_environment" in launch:
        environment_file = login_context_file(launch["transcription_environment"], descriptors)
    elif prepared_command is not None:
        return launch, prepared_command
    return launch, program_launch_command(launch, environment_file=environment_file, **command_options)


def pane_command(program, receipt=None):
    return program_launch_command(program, receipt)["argv"]


def check_program(program, root_pid):
    try:
        root = process(root_pid)
    except (FileNotFoundError, ProcessLookupError) as error:
        raise ProcessLookupError("The recreated pane's process exited") from error
    if program["kind"] == "transcription-server":
        _, active = foreground(root_pid, root["foreground"], allow_transcription=True)
        if (not transcription_command(active) or active["arguments"][1:] != program["argv"][1:]
                or active["image"] != program["installed"] or active["cwd"] != program["cwd"]):
            raise Refused("The restarted transcription command does not match the planned uv job")
        restored = transcription_plan(active, program["argv"][0])
        if any(restored[key] != program[key] for key in ("python_image", "project_files", "listener")):
            raise Refused("The new transcription server has not reopened the verified listener and project")
        return
    _, active = foreground(root_pid, root["foreground"])
    if kind(active) != program["kind"]:
        raise Refused(f"Expected {program['kind']}; foreground program is {kind(active)}")
    if active["image"] != program["installed"]:
        raise Refused("The running executable does not match the planned installed image")
    if active["cwd"] != program["cwd"]:
        raise Refused("The application opened in a different working directory")
    if program["kind"] == "pi":
        # Restoring an exact local conversation does not require an idle model backend.
        build = program.get("pi_build")
        pin = program.get("pi_restore_pin")
        mode = {"preserve_build": True} if pin else {"verify_build": True} if build else {}
        restored = pi_plan(active, require_idle=False, **mode)
        if any(restored[key] != program[key] for key in ("argv", "session_id", "session_inode", "entry_point", "installed_entry", "installed_launcher")):
            raise Refused("Pi has not opened the planned exact conversation and installed entry point")
        if ("launcher_profile" in program and not program.get("pi_update_from_pin")
                and restored.get("launcher_profile") != program["launcher_profile"]):
            raise Refused("Pi has not opened with the planned Radiance supervisor components")
        if pin and restored.get("pi_restore_pin") != pin:
            raise Refused("Pi has not loaded its original runtime and ordered extension set")
        if build:
            observed = restored["pi_build"]
            selection = build.get("desktop_selection")
            # A receipt's composite hash includes its own absolute extension roots.
            # Old roots + a newer current/profile.json cannot predict a fresh process.
            selected_extensions = (selection is not None and observed.get("desktop_selection") == selection
                and observed.get("running_extensions") == selection["extensions"]
                and observed.get("current") is True and observed["running"] == observed["latest"])
            extensions_match = (selected_extensions if selection is not None else
                observed["running"] == build["latest"] and observed["latest"] == build["latest"])
            if (observed["manifest"] != build["manifest"] or observed["running_entry"] != build["entry"]
                    or observed["running"][0] != build["latest"][0] or observed["latest"][0] != build["latest"][0]
                    or not extensions_match):
                raise Refused("Pi has not loaded the selected installed runtime and extensions")
    elif program["kind"] == "agy":
        if agy_session(active)["session_id"] != program["session_id"]:
            raise Refused("agy has not resumed the planned exact conversation")
        expected = program.get("agy_login_environment")
        if expected is not None and agy_login_environment(active) != expected:
            raise Refused("agy did not start with the preserved login context")
    elif program["kind"] == "codex" and active["arguments"][1:] != program["argv"][1:]:
        raise Refused("Codex has not resumed the planned exact conversation")


def startup_timeout(program):
    return {"pi": 120, "agy": 30, "transcription-server": 120}.get(program["kind"], 12)


def verify_program(program, root_pid):
    deadline = time.monotonic() + startup_timeout(program)
    reason = "No running application was observed"
    while time.monotonic() < deadline:
        try:
            check_program(program, root_pid)
            return
        except (OSError, ProcessLookupError, ValueError, Refused) as error:
            reason = str(error)[:400]
        time.sleep(0.2 if program["kind"] == "transcription-server" else 0.05)
    raise Refused("The restarted program did not reach its verified binary, directory and exact session: " + reason)


def stop_program(program):
    if program["kind"] == "transcription-server":
        return stop_transcription(program)
    if program["kind"] == "agy":
        saved = program["process"]
        planned = {key: value for key, value in program.items() if key != "agy_login_environment"}
        descriptor = os.pidfd_open(saved["pid"])
        try:
            if (not same_process(saved) or plan_identity(program_plan(
                    process(saved["pid"]), executable=planned["argv"][0])) != plan_identity(planned)):
                raise Refused("The agy process, conversation or installed build changed; no interruption was attempted")
            require_launch_context(program)
            signal.pidfd_send_signal(descriptor, signal.SIGTERM)
        finally:
            os.close(descriptor)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if not same_process(saved):
                return
            time.sleep(0.05)
        raise Refused("agy did not exit after a termination request; no force-kill was attempted")
    if program["kind"] != "pi":
        return stop_codex(program["process"])
    saved, launcher = program["process"], program["launcher"]
    native = program.get("native_connection")
    managed = [native["process"], *native["descendants"]] if native is not None else []
    pi_children = {native["process"]["pid"]} if native is not None else set()
    if not same_process(saved):
        if any(same_process(value) for value in [launcher, *program["helpers"], *managed]):
            raise Refused("Pi exited but its launcher/tunnel is still running; refresh the preview")
        return  # An earlier interrupted server update already stopped the whole chain.
    if (not same_process(launcher) or set(children(saved["pid"])) != pi_children
            or set(children(launcher["pid"])) != {saved["pid"], *(helper["pid"] for helper in program["helpers"])}
            or any(not same_process(helper) for helper in program["helpers"])):
        raise Refused("Pi's launcher changed or a tool is running; no interruption was attempted")
    mode = ({"preserve_build": True} if "pi_restore_pin" in program else
            {"verify_build": True} if "pi_build" in program else {})
    current = pi_plan(process(saved["pid"]), **mode)
    if plan_identity(current) != plan_identity(program):
        raise Refused("Pi's session, installed application or launcher changed; no interruption was attempted")
    descriptor = os.pidfd_open(saved["pid"])
    try:
        if not same_process(saved):
            raise Refused("Pi process identity changed before interruption")
        signal.pidfd_send_signal(descriptor, signal.SIGTERM)
    finally:
        os.close(descriptor)
    deadline = time.monotonic() + (10 if managed else 5)
    processes = [saved, launcher, *current["helpers"], *current.get("connection_descendants", []), *managed]
    while time.monotonic() < deadline:
        if not any(same_process(value) for value in processes):
            return
        time.sleep(0.05)
    raise Refused("Pi or its launcher/tunnel did not exit gracefully; no force-kill was attempted")


def respawn_program(server, pane, program, command, replace_live=True):
    run_tmux(server, "respawn-pane", *(["-k"] if replace_live else []),
             "-t", pane, "-c", program["cwd"], *command["argv"])
    pid = int(run_tmux(server, "display-message", "-p", "-t", pane, "#{pane_pid}").strip())
    verify_program(program, pid)


def rollback_program(server, saved_pane, program, command):
    pane, root = saved_pane["pane_id"], saved_pane["root"]
    current = rows(run_tmux(server, "display-message", "-p", "-t", pane,
                            "#{pane_id}\t#{pane_pid}\t#{pane_dead}"), 3)
    if len(current) != 1 or current[0][:2] != [pane, str(root["pid"])]:
        raise Refused("The original pane changed before rollback")
    dead = current[0][2] == "1"
    if not dead and (not same_process(root) or kind(root) not in SHELLS or children(root["pid"])):
        raise Refused("A surviving pane has another job; it was not replaced during rollback")
    respawn_program(server, pane, program, command, replace_live=not dead)


def pi_supervisor_fingerprint(program):
    saved, launcher = program["process"], program["launcher"]
    environment = read_limited(f"/proc/{saved['pid']}/environ", 128 * 1024).split(b"\0")
    files = json.loads(pi_environment_value(environment, "QWEN_PI_BUILD_PROFILE_FILES") or "null")
    if not isinstance(files, list) or not 1 <= len(files) <= 64:
        raise Refused("Pi has no bounded supervisor profile")
    # A Node restart must not bless Python code changed since the supervisor loaded it.
    boot = time.time() - time.clock_gettime(time.CLOCK_BOOTTIME)
    started = boot + launcher["start"] / os.sysconf("SC_CLK_TCK")
    digest = hashlib.sha256()
    for name in files:
        if not isinstance(name, str) or not Path(name).is_absolute():
            raise Refused("Invalid Pi supervisor profile")
        if Path(name).name == "profile.json":
            continue  # The supervisor reselects the desktop profile on restart.
        metadata = os.lstat(name)
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                or metadata.st_mode & 0o022 or metadata.st_ctime > started):
            raise Refused("Pi's supervisor components changed; full replacement required")
        digest.update(os.fsencode(name) + b"\0")
        digest.update(hashlib.sha256(read_limited(name, 4 * 1024 * 1024)).digest())
    return digest.hexdigest(), environment


def pi_restart_channel(program):
    if (program.get("kind") != "pi" or "pi_build" not in program
            or program.get("pi_update_from_pin") or not kind(program["launcher"]).startswith("python3")):
        return None
    channel = None
    try:
        fingerprint, environment = pi_supervisor_fingerprint(program)
        request = pi_environment_value(environment, "QWEN_PI_RESTART_REQUEST")
        if not request or not Path(request).is_absolute():
            return None
        path = Path(request + ".sock")
        owned_directory(path.parent)
        metadata = path.lstat()
        if (path.parent.lstat().st_mode & 0o077 or not stat.S_ISSOCK(metadata.st_mode)
                or metadata.st_uid != os.getuid() or metadata.st_mode & 0o077):
            return None
        channel = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        channel.settimeout(2)
        channel.connect(str(path))
        import struct
        pid, uid, _ = struct.unpack("3i", channel.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if pid != program["process"]["pid"] or uid != os.getuid():
            raise Refused("Pi's restart socket belongs to another process")
        return channel, dict(schema="coherence.pi.restart.v1", pid=pid,
            start_ticks=str(program["process"]["start"]), session=program["session_file"],
            supervisor_fingerprint=fingerprint)
    except (OSError, ValueError, Refused):
        if channel is not None:
            channel.close()
        return None  # No request was sent; legacy/full replacement remains safe.


def restart_pi_in_supervisor(program, root_pid):
    prepared = pi_restart_channel(program)
    if prepared is None:
        return False
    channel, identity = prepared
    with channel:
        if not same_process(program["process"]) or not same_process(program["launcher"]):
            raise Refused("Pi or its supervisor changed before restart")
        # Recheck the complete plan immediately before the cooperative request.
        if plan_identity(pi_plan(process(program["process"]["pid"]))) != plan_identity(program):
            raise Refused("Pi's session or installed build changed before restart")
        channel.sendall((json.dumps(dict(identity, action="restart")) + "\n").encode())
        response = bytearray()
        while b"\n" not in response:
            part = channel.recv(4096 - len(response))
            if not part or len(response) + len(part) >= 4096:
                raise Refused("Pi restart reply was lost; inspect the session before retrying")
            response.extend(part)
        reply = json.loads(response)
        if reply.get("ok") is not True:
            raise Refused(reply.get("message", "Pi refused its cooperative restart"))
    # Never fall back to a disruptive replacement after a request was delivered.
    deadline = time.monotonic() + startup_timeout(program)
    while same_process(program["process"]) and time.monotonic() < deadline:
        time.sleep(0.05)
    if same_process(program["process"]) or not same_process(program["launcher"]):
        raise Refused("Pi did not restart within its original supervisor")
    verify_program(program, root_pid)
    return True


def restart_pane(plan):
    server, pane, program = plan["server"], plan["pane_id"], plan["program"]
    if restart_pi_in_supervisor(program, plan["root"]["pid"]):
        return
    previous_remain = run_tmux(server, "show-options", "-p", "-v", "-t", pane, "remain-on-exit").strip()
    descriptors = []
    try:
        program, command = prepare_program_launch(program, descriptors)
        run_tmux(server, "set-option", "-p", "-t", pane, "remain-on-exit", "on")
        stop_program(program)
        # The stopped process may have left a shell; only this pane is replaced.
        respawn_program(server, pane, program, command)
    finally:
        for descriptor in descriptors:
            os.close(descriptor)
        if previous_remain:
            run_tmux(server, "set-option", "-p", "-t", pane, "remain-on-exit", previous_remain)
        else:
            run_tmux(server, "set-option", "-p", "-t", pane, "-u", "remain-on-exit")
