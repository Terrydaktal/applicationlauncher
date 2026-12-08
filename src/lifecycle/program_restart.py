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


def fish_command(executable, arguments, shell, receipt=None, *, environment=None):
    # A short exec shim preserves argv[0] independently of a pinned image path.
    # Fish remains the interactive parent, including after an interrupt/failed exit.
    command = ["/usr/bin/python3", "-I", "-c"]
    if environment is None:
        command += ["import os,sys;os.execv(sys.argv[1],sys.argv[2:])", executable, *arguments]
    else:
        # An ASCII envelope avoids shell-specific quoting of paths and bus addresses.
        encoded = base64.urlsafe_b64encode(json.dumps(environment).encode()).decode("ascii")
        if len(encoded) > 16384:
            raise Refused("The agy login context is too large for a safe handoff")
        command += ["import base64,json,os,sys\n"
                    "env = os.environ.copy()\n"
                    "for key,value in json.loads(base64.urlsafe_b64decode(sys.argv[1])).items():\n"
                    "    if value is None: env.pop(key,None)\n"
                    "    else: env[key] = value\n"
                    "os.execve(sys.argv[2],sys.argv[3:],env)", encoded, executable, *arguments]
    startup = shlex.join(command)
    if receipt is not None:
        startup += "; " + exit_receipt(receipt)
    return [shell, "--interactive", "--init-command", startup]


def pane_command(program, receipt=None):
    arguments = program["argv"]
    if program["kind"] in {"codex", "agy"}:
        argv0 = program["process"]["arguments"][0]
        return fish_command(arguments[0], [argv0, *arguments[1:]], latest_binary("fish"), receipt,
                            environment=program.get("agy_login_environment"))
    if program["kind"] == "pi":
        shell = latest_binary("fish")
        command = shlex.join(arguments)
        if receipt is not None:
            command += "; " + exit_receipt(receipt)
        return [shell, "-lc", command + "; exec " + shlex.quote(shell)]
    return arguments


def check_program(program, root_pid):
    try:
        root = process(root_pid)
    except (FileNotFoundError, ProcessLookupError) as error:
        raise ProcessLookupError("The recreated pane's process exited") from error
    _, active = foreground(root_pid, root["foreground"])
    if kind(active) != program["kind"]:
        raise Refused(f"Expected {program['kind']}; foreground program is {kind(active)}")
    if active["image"] != program["installed"]:
        raise Refused("The running executable does not match the planned installed image")
    if active["cwd"] != program["cwd"]:
        raise Refused("The application opened in a different working directory")
    if program["kind"] == "pi":
        # Restoring an exact local conversation does not require an idle model backend.
        restored = pi_plan(active, require_idle=False)
        if any(restored[key] != program[key] for key in ("argv", "session_id", "session_inode", "entry_point", "installed_entry", "installed_launcher")):
            raise Refused("Pi has not opened the planned exact conversation and installed entry point")
        if "launcher_profile" in program and restored.get("launcher_profile") != program["launcher_profile"]:
            raise Refused("Pi has not opened with the planned Radiance supervisor components")
    elif program["kind"] == "agy":
        if agy_session(active)["session_id"] != program["session_id"]:
            raise Refused("agy has not resumed the planned exact conversation")
        expected = program.get("agy_login_environment")
        if expected is not None and agy_login_environment(active) != expected:
            raise Refused("agy did not start with the preserved login context")
    elif program["kind"] == "codex" and active["arguments"][1:] != program["argv"][1:]:
        raise Refused("Codex has not resumed the planned exact conversation")


def verify_program(program, root_pid):
    deadline = time.monotonic() + {"pi": 120, "agy": 30}.get(program["kind"], 12)
    reason = "No running application was observed"
    while time.monotonic() < deadline:
        try:
            check_program(program, root_pid)
            return
        except (OSError, ProcessLookupError, ValueError, Refused) as error:
            reason = str(error)[:400]
        time.sleep(0.05)
    raise Refused("The restarted program did not reach its verified binary, directory and exact session: " + reason)


def stop_program(program):
    if program["kind"] == "agy":
        saved = program["process"]
        planned = dict(program)
        expected = planned.pop("agy_login_environment", None)
        descriptor = os.pidfd_open(saved["pid"])
        try:
            if not same_process(saved) or signature(agy_plan(process(saved["pid"]))) != signature(planned):
                raise Refused("The agy process, conversation or installed build changed; no interruption was attempted")
            if expected is not None and agy_login_environment(saved) != expected:
                raise Refused("The agy login context changed; no interruption was attempted")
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
    if not same_process(saved):
        if any(same_process(value) for value in [launcher, *program["helpers"]]):
            raise Refused("Pi exited but its launcher/tunnel is still running; refresh the preview")
        return  # An earlier interrupted server update already stopped the whole chain.
    if (not same_process(launcher) or children(saved["pid"])
            or set(children(launcher["pid"])) != {saved["pid"], *(helper["pid"] for helper in program["helpers"])}
            or any(not same_process(helper) for helper in program["helpers"])):
        raise Refused("Pi's launcher changed or a tool is running; no interruption was attempted")
    current = pi_plan(process(saved["pid"]))
    if signature(current) != signature(program):
        raise Refused("Pi's session, installed application or launcher changed; no interruption was attempted")
    descriptor = os.pidfd_open(saved["pid"])
    try:
        if not same_process(saved):
            raise Refused("Pi process identity changed before interruption")
        signal.pidfd_send_signal(descriptor, signal.SIGTERM)
    finally:
        os.close(descriptor)
    deadline = time.monotonic() + 5
    processes = [saved, launcher, *current["helpers"], *current.get("connection_descendants", [])]
    while time.monotonic() < deadline:
        if not any(same_process(value) for value in processes):
            return
        time.sleep(0.05)
    raise Refused("Pi or its launcher/tunnel did not exit gracefully; no force-kill was attempted")


def restart_pane(plan):
    server, pane, program = plan["server"], plan["pane_id"], plan["program"]
    program = with_launch_context(program)
    command = pane_command(program)
    previous_remain = run_tmux(server, "show-options", "-p", "-v", "-t", pane, "remain-on-exit").strip()
    try:
        run_tmux(server, "set-option", "-p", "-t", pane, "remain-on-exit", "on")
        stop_program(program)
        # The stopped process may have left a shell; only this pane is replaced.
        run_tmux(server, "respawn-pane", "-k", "-t", pane, "-c", program["cwd"], *command)
        pid = int(run_tmux(server, "display-message", "-p", "-t", pane, "#{pane_pid}").strip())
        verify_program(program, pid)
    finally:
        if previous_remain:
            run_tmux(server, "set-option", "-p", "-t", pane, "remain-on-exit", previous_remain)
        else:
            run_tmux(server, "set-option", "-p", "-t", pane, "-u", "remain-on-exit")
