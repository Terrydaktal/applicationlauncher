"""Exact uv/Whisper service adapter for terminal-window updates."""

TRANSCRIPTION_RECIPE = json.loads(globals().get("_EMBEDDED_TRANSCRIPTION_RECIPE")
                                  or Path(__file__).with_name("transcription_recipe.json").read_text())


def transcription_command(saved):
    image = Path(saved["executable"].removesuffix(" (deleted)")).name
    return (image in TRANSCRIPTION_RECIPE["executables"]
            and saved["arguments"][1:] in (TRANSCRIPTION_RECIPE["capture_arguments"],
                                           TRANSCRIPTION_RECIPE["restart_arguments"]))


def transcription_environment(saved):
    selected = {}
    for item in read_limited(f"/proc/{saved['pid']}/environ", 128 * 1024).split(b"\0"):
        key, separator, value = item.partition(b"=")
        name = os.fsdecode(key)
        if separator and _startup["transcription_variable"](name):
            selected[name] = os.fsdecode(value)
    return selected


def transcription_fingerprint(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o002:
            raise Refused("The transcription project file is not a private-user-owned regular file")
        data = stream.read(1024 * 1024 + 1)
        if len(data) > 1024 * 1024:
            raise Refused("The transcription project file exceeds its safety limit")
    return hashlib.sha256(data).hexdigest()


def transcription_children(pid):
    # uv spawns its child from a runtime thread, not necessarily the thread leader.
    pids = set()
    for index, thread in enumerate(Path(f"/proc/{pid}/task").iterdir()):
        if index >= 512:
            raise Refused("Too many threads to verify transcription child processes")
        try:
            pids.update(map(int, read_limited(thread / "children", 16384).split()))
        except FileNotFoundError:
            continue
        if len(pids) > 512:
            raise Refused("Too many child processes to verify this transcription job")
    return pids


def transcription_child(uv, python_image):
    pids = transcription_children(uv["pid"])
    if len(pids) != 1:
        raise Refused("The transcription job must have exactly one Python server child")
    child = process(next(iter(pids)))
    if (child["parent"] != uv["pid"] or child["tty"] != uv["tty"]
            or child["group"] != uv["group"] or child["cwd"] != uv["cwd"]
            or child["arguments"][1:] != [TRANSCRIPTION_RECIPE["script"]]
            or not os.path.isabs(child["arguments"][0])
            or Path(child["arguments"][0]).parent.resolve() != (Path(uv["cwd"]) / ".venv/bin").resolve()
            or child["image"] != python_image or transcription_children(child["pid"])):
        raise Refused("The transcription Python server or its process tree could not be verified")
    return child


def transcription_listeners(child):
    proc = Path(f"/proc/{child['pid']}")
    inodes = set()
    for index, fd in enumerate((proc / "fd").iterdir()):
        if index >= 1024:
            raise Refused("Too many descriptors to verify the transcription listener")
        try:
            link = os.readlink(fd)
        except FileNotFoundError:
            continue
        if link.startswith("socket:[") and link.endswith("]"):
            inodes.add(link[8:-1])
    listeners = []
    for table in ("tcp", "tcp6"):
        try:
            rows = read_limited(proc / "net" / table).decode("ascii").splitlines()[1:]
        except FileNotFoundError:
            continue
        for row in rows:
            fields = row.split()
            if len(fields) >= 10 and fields[3] == "0A" and fields[9] in inodes:
                listeners.append([table, fields[1]])
    if not same_process(child):
        raise Refused("The transcription server changed during listener verification")
    if len(listeners) != 1:
        raise Refused("The transcription server is not listening on exactly one verified TCP endpoint")
    return listeners[0]


def transcription_plan(saved, executable):
    if not transcription_command(saved):
        raise Refused("The transcription launch no longer matches its exact uv recipe")
    project = Path(saved["cwd"])
    python_image = file_identity(project / ".venv/bin/python")
    child = transcription_child(saved, python_image)
    listener = transcription_listeners(child)
    project_files = {name: transcription_fingerprint(project / name)
                     for name in (TRANSCRIPTION_RECIPE["script"], "pyproject.toml")}
    lock = project / "uv.lock"
    if os.path.lexists(lock):
        project_files["uv.lock"] = transcription_fingerprint(lock)
    return dict(kind="transcription-server", process=saved, child=child, cwd=saved["cwd"],
                argv=[executable, *TRANSCRIPTION_RECIPE["restart_arguments"]],
                installed=file_identity(executable), python_image=python_image,
                project_files=project_files, listener=listener)


def stop_transcription(program):
    saved, child = program["process"], program["child"]
    supervisor = os.pidfd_open(saved["pid"])
    try:
        descriptor = os.pidfd_open(child["pid"])
        try:
            require_launch_context(program)
            planned = {key: value for key, value in program.items()
                       if key != "transcription_environment"}
            if (not same_process(saved)
                    or plan_identity(transcription_plan(process(saved["pid"]), program["argv"][0]))
                    != plan_identity(planned) or not same_process(child)):
                raise Refused("The transcription server or its project changed; no interruption was attempted")
            signal.pidfd_send_signal(descriptor, signal.SIGTERM)
            pending, deadline = {supervisor, descriptor}, time.monotonic() + 20
            while pending:
                exited, _, _ = select.select(pending, [], [], max(0, deadline - time.monotonic()))
                if not exited:
                    raise Refused("The transcription server did not exit gracefully; no force-kill was attempted")
                pending.difference_update(exited)
        finally:
            os.close(descriptor)
    finally:
        os.close(supervisor)
