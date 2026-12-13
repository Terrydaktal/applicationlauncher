"""Agent session identity, quiescence and login context."""

def session_uuid(value):
    if not isinstance(value, str):
        raise ValueError("A session ID must be a UUID string")
    return str(uuid.UUID(value))


def rollout_session_identity(row):
    if not isinstance(row, dict) or row.get("type") != "session_meta":
        raise ValueError("The rollout header is not session metadata")
    payload = row.get("payload")
    if not isinstance(payload, dict):
        raise ValueError("The rollout session metadata is invalid")
    identity = session_uuid(payload.get("id"))
    parent_values = [payload.get("parent_thread_id")]
    source = payload.get("source")
    subagent = isinstance(source, dict) and "subagent" in source
    if subagent and isinstance(source["subagent"], dict) and "thread_spawn" in source["subagent"]:
        spawn = source["subagent"]["thread_spawn"]
        if not isinstance(spawn, dict):
            raise ValueError("The child-agent origin is invalid")
        parent_values.append(spawn.get("parent_thread_id"))
    subagent = subagent or payload.get("thread_source") == "subagent"
    parents = {session_uuid(parent) for parent in parent_values if parent is not None}
    if len(parents) > 1 or (subagent and not parents):
        raise ValueError("The child-agent parent is conflicting or unavailable")
    return identity, next(iter(parents), None)


def session_id(saved):
    return session_identity(saved)[0]


def session_identity(saved):
    found = set()
    parents = {}
    directories = {}
    arguments = saved["arguments"]
    for before, value in zip(arguments, arguments[1:]):
        if before == "resume":
            try:
                found.add(session_uuid(value))
            except ValueError:
                pass
    for index, entry in enumerate(Path(f"/proc/{saved['pid']}/fd").iterdir()):
        if index >= 512:
            raise Refused("Too many descriptors to identify the exact Codex session")
        try:
            target = Path(os.readlink(entry).removesuffix(" (deleted)"))
            if not target.name.startswith("rollout-") or target.suffix != ".jsonl":
                continue
            descriptor = os.open(entry, os.O_RDONLY | os.O_NONBLOCK)
            with os.fdopen(descriptor, "rb") as stream:
                if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                    raise Refused(CODEX_SESSION_ERROR + "; rollout metadata is not a regular file")
                line = stream.readline(1024 * 1024 + 1)
            if len(line) > 1024 * 1024:
                raise Refused(CODEX_SESSION_ERROR + "; rollout metadata exceeds its safety limit")
            header = json.loads(line)
            identity, parent = rollout_session_identity(header)
            if identity in parents and parents[identity] != parent:
                raise Refused(CODEX_SESSION_ERROR + "; conflicting rollout lineage")
            parents[identity] = parent
            if parent is None:
                found.add(identity)
                cwd = header["payload"].get("cwd")
                if isinstance(cwd, str) and cwd.startswith("/") and "\0" not in cwd:
                    directories.setdefault(identity, set()).add(cwd)
        except FileNotFoundError:
            continue
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise Refused(CODEX_SESSION_ERROR + "; rollout metadata could not be verified") from error
    if len(found) != 1:
        raise Refused(CODEX_SESSION_ERROR)
    root = found.pop()
    if parents.get(root) is not None:
        raise Refused(CODEX_SESSION_ERROR + "; the requested session is a child agent")
    # Ignore child logs only after their complete observed lineage reaches this main conversation.
    for identity in parents:
        seen = set()
        while identity != root:
            if identity in seen or parents.get(identity) is None:
                raise Refused(CODEX_SESSION_ERROR + "; child-agent lineage is incomplete or unrelated")
            seen.add(identity)
            identity = parents[identity]
    choices = directories.get(root, set())
    return root, next(iter(choices)) if len(choices) == 1 else None


def codex_index_directory(saved, session):
    # The first rollout header can still name a checkout moved since the
    # conversation started. Consult the exact thread's index, not a --last search.
    try:
        import sqlite3
    except ImportError:
        return None
    try:
        key = b"CODEX_HOME="
        environment = read_limited(f"/proc/{saved['pid']}/environ", 128 * 1024)
        homes = [entry.removeprefix(key) for entry in environment.split(b"\0") if entry.startswith(key)]
        if len(homes) > 1:
            return None
        home = Path(os.fsdecode(homes[0])) if homes else Path.home() / ".codex"
        if not home.is_absolute():
            return None
        index = home / "state_5.sqlite"
        metadata = index.lstat()
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid() or metadata.st_size > 512 * 1024 * 1024:
            return None
        database = sqlite3.connect(index.as_uri() + "?mode=ro", uri=True, timeout=0.05)
        try:
            database.execute("PRAGMA query_only=ON")
            row = database.execute("SELECT cwd, rollout_path FROM threads WHERE id = ?", (session,)).fetchone()
        finally:
            database.close()
        if not row:
            return None
        cwd, rollout = map(Path, row)
        if not cwd.is_absolute() or not cwd.is_dir() or not rollout.is_absolute():
            return None
        header, _ = owned_json(rollout, header=True, header_limit=1024 * 1024)
        if rollout_session_identity(header) != (session, None):
            return None
        return str(cwd)
    except (OSError, ValueError, TypeError, Refused, sqlite3.Error):
        return None


def codex_rollout_idle(stream, size, budget):
    header = stream.readline(min(budget, 1024 * 1024) + 1)
    if len(header) > min(budget, 1024 * 1024) or not header.endswith(b"\n"):
        raise ValueError("Incomplete rollout header")
    identity, parent = rollout_session_identity(json.loads(header))
    start = max(len(header), size - min(budget - len(header), 1024 * 1024))
    if start > len(header):
        stream.seek(start - 1)
        partial = stream.read(1) != b"\n"
    else:
        stream.seek(start)
        partial = False
    data = stream.read(size - start)
    if data and not data.endswith(b"\n"):
        raise ValueError("Codex is still publishing its activity")
    lines = data.splitlines()
    if partial:
        lines = lines[1:]
    idle = True if start == len(header) else None
    for line in reversed(lines):
        row = json.loads(line)
        if not isinstance(row, dict):
            raise ValueError("Invalid activity record")
        payload = row.get("payload")
        if row.get("type") != "event_msg" or not isinstance(payload, dict):
            continue
        event = payload.get("type")
        if event in {"task_started", "turn_started", "user_message"}:
            idle = False
            break
        if event in {"task_complete", "turn_complete", "turn_aborted"}:
            idle = True
            break
    return identity, parent, idle, len(header) + len(data)


def codex_activity(program, proc_root=Path("/proc"), *, deadline=None):
    """Classify a verified live session without deciding whether to interrupt it."""
    deadline = time.monotonic() + 1 if deadline is None else deadline
    try:
        if time.monotonic() >= deadline:
            return "unknown"
        saved, root = program["process"], program["argv"][2]
        if not same_process(saved) or session_id(saved) != root:
            return "unknown"
        budget, rollouts, stamps = 8 * 1024 * 1024, {}, []
        def stamp(value):
            return value.st_dev, value.st_ino, value.st_size, value.st_mtime_ns
        for index, entry in enumerate((proc_root / str(saved["pid"]) / "fd").iterdir()):
            if index >= 512 or time.monotonic() > deadline:
                return "unknown"
            try:
                target = Path(os.readlink(entry).removesuffix(" (deleted)"))
                if not target.name.startswith("rollout-") or target.suffix != ".jsonl":
                    continue
                descriptor = os.open(entry, os.O_RDONLY | os.O_NONBLOCK)
            except FileNotFoundError:
                continue
            with os.fdopen(descriptor, "rb") as stream:
                before = os.fstat(stream.fileno())
                if (not stat.S_ISREG(before.st_mode) or before.st_uid != os.getuid()
                        or budget <= 0 or len(rollouts) >= 64):
                    return "unknown"
                identity, parent, idle, used = codex_rollout_idle(stream, before.st_size, budget)
                after = os.fstat(stream.fileno())
            if stamp(before) != stamp(after):
                return "unknown"
            observed = (parent, idle, stamp(after))
            if identity in rollouts and rollouts[identity] != observed:
                return "unknown"
            rollouts[identity] = observed
            stamps.append((entry, stamp(after)))
            budget -= used
        if root not in rollouts or rollouts[root][0] is not None:
            return "unknown"
        for identity, (_, idle, _) in rollouts.items():
            seen, cursor = set(), identity
            while cursor != root:
                if cursor in seen or cursor not in rollouts:
                    return "unknown"
                seen.add(cursor)
                cursor = rollouts[cursor][0]
            if idle is None:
                return "unknown"
        if (not same_process(saved) or time.monotonic() > deadline
                or any(stamp(os.stat(entry)) != expected for entry, expected in stamps)):
            return "unknown"
    except (OSError, ValueError, KeyError, IndexError, TypeError, Refused):
        return "unknown"
    return "busy" if any(not row[1] for row in rollouts.values()) else "idle"


def require_idle_codex(program):
    if program["kind"] != "codex":
        return
    activity = codex_activity(program)
    if activity == "busy":
        raise Refused("Codex is working on a turn or tool; finish or cancel it before updating this terminal")
    if activity != "idle":
        raise Refused("Codex activity could not be verified; retry when it is idle")


def codex_interruption_note(programs):
    # Explicit program/server updates can interrupt work after confirmation.
    # A bulk preview does not spend a fresh activity timeout on every pane.
    deadline = time.monotonic() + 1
    activity = [codex_activity(program, deadline=deadline)
                for program in programs if program["kind"] == "codex"]
    messages = []
    for state, label in (("busy", "working"), ("unknown", "with unverified activity")):
        count = activity.count(state)
        if count:
            messages.append(f"{count} Codex session(s) {label}")
    return (" and ".join(messages) + " may be interrupted." if messages else None)


def codex_options(arguments, *, cwd=None):
    result, index, explicit_cwd = [], 1, False
    values = {"-m", "--model", "-p", "--profile", "-c", "--config", "--sandbox", "-a", "--ask-for-approval"}
    switches = {"--dangerously-bypass-approvals-and-sandbox", "--dangerously-bypass-all-permissions",
                "--yolo", "--full-auto", "--search", "--no-alt-screen", "--no-daemon"}
    while index < len(arguments):
        value = arguments[index]
        index += 1
        if value in ("resume", "--last"):
            continue
        try:
            uuid.UUID(value)
            continue
        except ValueError:
            pass
        if value in ("-C", "--cd") or value.startswith("--cd="):
            if value.startswith("--cd="):
                directory = value.removeprefix("--cd=")
            elif index < len(arguments):
                directory = arguments[index]
                index += 1
            else:
                directory = ""
            try:
                verified = cwd is not None and os.path.isabs(directory) and os.path.samefile(directory, cwd)
            except OSError:
                verified = False
            if not verified:
                raise Refused("Codex's launch directory could not be verified against its current working directory")
            explicit_cwd = True
        elif value in switches:
            result.append(value)
        elif value in values and index < len(arguments):
            result.extend([value, arguments[index]])
            index += 1
        elif any(value.startswith(option + "=") for option in values if option.startswith("--")):
            result.append(value)
        else:
            raise Refused(f"Codex launch option cannot be replayed safely: {value[:80]}")
    if explicit_cwd:
        # An explicit --cd takes precedence over Codex's resume directory preference.
        result.extend(["--cd", cwd])
    return result


def owned_directory(path):
    metadata = os.lstat(path)
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.getuid() or metadata.st_mode & 0o022:
        raise Refused(f"Unsafe Pi metadata directory: {path}")


def owned_json(path, header=False, private=False, header_limit=16384):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                or metadata.st_nlink != 1 or metadata.st_mode & 0o022
                or (private and stat.S_IMODE(metadata.st_mode) != 0o600)):
            raise Refused("Unsafe Pi session/activity metadata")
        limit = header_limit if header else 16384 if private else 512 * 1024
        data = stream.readline(limit + 1) if header else stream.read(limit + 1)
        if len(data) > limit:
            raise Refused("Pi session/activity metadata exceeds its safety limit")
    value = json.loads(data)
    if not isinstance(value, dict):
        raise Refused("Invalid Pi session/activity metadata")
    return value, [metadata.st_dev, metadata.st_ino]


def pi_activity(saved, port=None):
    root = Path.home() / PI_STATE_ROOT
    owned_directory(root)
    matches = []
    agents = (root / f"agent-{port}",) if port is not None else root.iterdir()
    for index, agent in enumerate(agents):
        if index >= 256:
            raise Refused("Pi activity directory exceeds its safety limit")
        if not agent.name.startswith("agent-") or not agent.name[6:].isdigit():
            continue
        directory = agent / "radiance-active"
        path = directory / f"{saved['pid']}.json"
        try:
            owned_directory(agent)
            owned_directory(directory)
            record, _ = owned_json(path)
        except FileNotFoundError:
            continue
        if (record.get("schema") != "urn:qwen-r9700:radiance-active-pi:v1"
                or record.get("pid") != saved["pid"]
                or record.get("process_start_ticks") != str(saved["start"])
                or type(record.get("port")) is not int
                or not 1 <= record["port"] <= 65535
                or agent.name != f"agent-{record['port']}"
                or not isinstance(record.get("chat_id"), str)
                or len(record["chat_id"]) != 64):
            raise Refused(PI_SESSION_ERROR + "; activity identity does not match the live process")
        matches.append(record)
    if len(matches) != 1:
        raise Refused(PI_SESSION_ERROR + "; one process-bound activity record is required")
    return matches[0]


def pi_session(saved, activity):
    directory = Path(saved["cwd"]) / ".pi/sessions"
    owned_directory(directory.parent)
    owned_directory(directory)
    try:
        index, _ = owned_json(directory / ".identity.json")
        if (index.get("schema") != "urn:qwen-r9700:pi-project-history:v1"
                or not isinstance(index.get("sessions"), dict)):
            raise Refused("Invalid Pi project history identity index")
        identities = index["sessions"]
    except FileNotFoundError:
        identities = {}
    matches = []
    for ordinal, path in enumerate(directory.iterdir()):
        if ordinal >= 512:
            raise Refused("Pi project session directory exceeds its safety limit")
        if path.suffix != ".jsonl":
            continue
        header, inode = owned_json(path, header=True)
        if header.get("type") != "session":
            raise Refused("Invalid Pi session header")
        identity = session_uuid(header.get("id"))
        original = str(path)
        if path.name in identities:
            record = identities[path.name]
            if (not isinstance(record, dict) or [record.get("device"), record.get("inode")] != inode
                    or not isinstance(record.get("identity_path"), str)
                    or not Path(record["identity_path"]).is_absolute()):
                raise Refused("Pi project history identity no longer matches the session file")
            original = os.path.normpath(record["identity_path"])
        digest = hashlib.sha256(json.dumps([original, identity], ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()
        if digest == activity["chat_id"]:
            matches.append(dict(session_file=str(path), session_id=identity, session_inode=inode))
    if len(matches) != 1:
        raise Refused(PI_SESSION_ERROR + "; the live chat fingerprint has no unique session-header match")
    return matches[0]


def pi_options(arguments):
    result, index, seen = ["--reuse-existing", "--no-install"], 0, set()
    while index < len(arguments):
        option = arguments[index]
        index += 1
        if option in seen:
            raise Refused("Duplicate Pi launcher option")
        seen.add(option)
        if option in {"--reuse-existing", "--no-install"}:
            continue
        if option.startswith("--session="):
            if index != len(arguments) or not option.partition("=")[2]:
                raise Refused("Unsupported Pi session launch arguments")
            break
        if option not in {"--thinking", "--remote", "--local-port", "--session"} or index >= len(arguments):
            raise Refused(f"Pi launch option cannot be replayed safely: {option[:80]}")
        value = arguments[index]
        index += 1
        if option == "--session":
            if index != len(arguments) or not value:
                raise Refused("Unsupported Pi session launch arguments")
            break
        if ((option == "--thinking" and value not in {"off", "low", "medium", "xhigh"})
                or (option == "--local-port" and (not value.isdigit() or not 1 <= int(value) <= 65535))
                or (option == "--remote" and (not value or value.startswith("-")
                    or any(character not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._@:-" for character in value)))):
            raise Refused("Unsupported Pi launcher configuration")
        result.extend([option, value])
    return result


def pi_launcher_image(launcher):
    arguments = launcher["arguments"]
    if (kind(launcher) != "bash" or len(arguments) < 2
            or not arguments[1].startswith("/proc/self/fd/")
            or not arguments[1].removeprefix("/proc/self/fd/").isdigit()):
        raise Refused("Pi requires its verified Radiance launcher; the Node process title alone is not a restart recipe")
    script = f"/proc/{launcher['pid']}/fd/{arguments[1].rsplit('/', 1)[1]}"
    if os.readlink(script) != f"/memfd:{PI_LAUNCHER} (deleted)":
        raise Refused("Pi's original launcher script is unavailable or unsupported")
    descriptor = os.open(script, os.O_RDONLY | os.O_NONBLOCK)
    try:
        seals = fcntl.F_SEAL_WRITE | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SEAL
        if fcntl.fcntl(descriptor, fcntl.F_GET_SEALS) & seals != seals:
            raise Refused("Pi's original launcher source is not sealed")
    finally:
        os.close(descriptor)
    return script


def pi_connection_path(environment):
    paths = [os.fsdecode(value.partition(b"=")[2]) for value in environment
             if value.startswith(b"QWEN_RADIANCE_CONNECTION_STATE=")]
    if len(paths) != 1 or not Path(paths[0]).is_absolute():
        raise Refused("Pi's backend connection state is unavailable or ambiguous")
    return Path(paths[0])


def pi_connection_receipt(path, supervisor, port):
    directory = path.parent.lstat()
    if (not stat.S_ISDIR(directory.st_mode) or directory.st_uid != os.getuid()
            or stat.S_IMODE(directory.st_mode) != 0o700):
        raise Refused("Unsafe Pi backend connection directory")
    record, _ = owned_json(path, private=True)
    timestamp = record.get("updated_at_unix_ms")
    age = time.time_ns() // 1_000_000 - timestamp if type(timestamp) is int else None
    if (record.get("schema") != "coherence.pi.backend-connection.v1"
            or record.get("state") not in {"offline", "checking", "ready"}
            or type(record.get("local_port")) is not int or record["local_port"] != port
            or type(record.get("supervisor_pid")) is not int or record["supervisor_pid"] != supervisor["pid"]
            or record.get("supervisor_start_ticks") != str(supervisor["start"])
            or age is None or not -1000 <= age <= 3000):
        raise Refused("Pi's backend connection receipt does not match its live supervisor")
    return record


def pi_connection(saved, launcher, supervisor, executable, remote, port):
    """Accept only the private supervisor and its idle, sealed tunnel worker."""
    environment = read_limited(f"/proc/{saved['pid']}/environ", 128 * 1024).split(b"\0")
    path = pi_connection_path(environment)
    pi_connection_receipt(path, supervisor, port)
    expected = [str(Path(executable).with_name("pi-radiance-connection")),
                "--state", str(path), "--parent-pid", str(launcher["pid"]),
                "--launcher", executable, "--remote", remote, "--local-port", str(port)]
    arguments = supervisor["arguments"][1:]
    extra = arguments[len(expected):]
    if extra:
        if (len(extra) != 2 or extra[0] != "--context-window"
                or not extra[1].isascii() or not extra[1].isdecimal() or not extra[1].lstrip("0")):
            raise Refused("The Pi launcher has an unrelated backend connection helper")
        arguments = arguments[:len(expected)]
    helper_file = os.lstat(expected[0])
    if (not stat.S_ISREG(helper_file.st_mode) or helper_file.st_uid != os.getuid()
            or helper_file.st_nlink != 1 or helper_file.st_mode & 0o022 or not helper_file.st_mode & 0o100
            or supervisor["image"] != file_identity("/usr/bin/python3")
            or arguments != expected
            or supervisor["parent"] != launcher["pid"]
            or any(supervisor[key] != launcher[key] for key in ("group", "tty", "cwd"))):
        raise Refused("The Pi launcher has an unrelated backend connection helper")
    descendants = []
    worker_pids = children(supervisor["pid"])
    if worker_pids:
        if len(worker_pids) != 1:
            raise Refused("Pi's backend connection has unrelated background jobs")
        worker = process(worker_pids[0])
        worker_script = pi_launcher_image(worker)
        if (worker["arguments"][2:] != ["--backend-connection", "--reuse-existing", "--no-install",
                                         "--remote", remote, "--local-port", str(port)]
                or worker["parent"] != supervisor["pid"] or worker["group"] != worker["pid"]
                or worker["tty"] != 0 or worker["cwd"] != launcher["cwd"]):
            raise Refused("Pi's backend connection worker identity is unsupported")
        tunnels = children(worker["pid"])
        if len(tunnels) != 1:
            raise Refused("Pi's backend connection is busy authenticating or warming up; retry when it settles")
        descendants = [worker]
        tunnel = process(tunnels[0])
        if kind(tunnel) == "bash":
            # A backgrounded ssh() shell function retains one launcher subshell.
            if (tunnel["parent"] != worker["pid"] or tunnel["image"] != worker["image"]
                    or tunnel["arguments"] != worker["arguments"]
                    or any(tunnel[key] != worker[key] for key in ("group", "tty", "cwd"))
                    or file_identity(pi_launcher_image(tunnel)) != file_identity(worker_script)):
                raise Refused("Pi's backend connection has an unrelated SSH wrapper")
            descendants.append(tunnel)
            tunnels = children(tunnel["pid"])
            if len(tunnels) != 1:
                raise Refused("Pi's backend connection has an unrelated or busy SSH wrapper")
            tunnel = process(tunnels[0])
        if (kind(tunnel) != "ssh" or tunnel["parent"] != descendants[-1]["pid"]
                or any(tunnel[key] != worker[key] for key in ("group", "tty", "cwd"))
                or tunnel["arguments"][1:] != ["-o", "BatchMode=yes", "-o", "ConnectTimeout=5",
                    "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2", "-N", "-T",
                    "-o", "ExitOnForwardFailure=yes", "-L", f"127.0.0.1:{port}:127.0.0.1:8080", remote]
                or children(tunnel["pid"])):
            raise Refused("Pi's backend connection has an unrelated or busy SSH worker")
        descendants.append(tunnel)
    if (children(supervisor["pid"]) != worker_pids
            or any(children(parent["pid"]) != [child["pid"]] for parent, child in zip(descendants, descendants[1:]))
            or (descendants and children(descendants[-1]["pid"]))
            or any(not same_process(value) for value in [supervisor, *descendants])):
        raise Refused("Pi's backend connection changed during inspection; retry the preview")
    return dict(state_path=str(path), supervisor_pid=supervisor["pid"],
                supervisor_start_ticks=str(supervisor["start"]), local_port=port), descendants


def descriptor_holds_write_lock(pid, descriptor, metadata):
    data = read_limited(f"/proc/{pid}/fdinfo/{descriptor}", 4096).decode("ascii")
    identity = (os.major(metadata.st_dev), os.minor(metadata.st_dev), metadata.st_ino)
    for line in data.splitlines():
        fields = line.split()
        if (len(fields) == 9 and fields[0] == "lock:" and fields[2:6] ==
                ["FLOCK", "ADVISORY", "WRITE", str(pid)] and fields[7:] == ["0", "EOF"]):
            major, minor, inode = fields[6].split(":")
            if (int(major, 16), int(minor, 16), int(inode)) == identity:
                return True
    return False


def pi_port_lease(launcher, port):
    directory = Path.home() / PI_STATE_ROOT / "port-locks"
    owned_directory(directory)
    path = directory / f"{port}.lock"
    metadata = path.lstat()
    identity = (metadata.st_dev, metadata.st_ino)
    if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
            or stat.S_IMODE(metadata.st_mode) != 0o600 or metadata.st_nlink != 1):
        raise Refused("Pi's Radiance port lease is unsafe")
    pid = launcher["pid"]
    with os.scandir(f"/proc/{pid}/fd") as descriptors:
        for index, descriptor in enumerate(descriptors):
            if index >= 512:
                break
            try:
                if os.readlink(descriptor.path) != str(path):
                    continue
                opened = descriptor.stat()
                if (opened.st_dev, opened.st_ino) == identity and descriptor_holds_write_lock(pid, descriptor.name, metadata):
                    return list(identity)
            except FileNotFoundError:
                continue
    raise Refused("Pi's Radiance launcher does not hold its recorded port lease")


def pi_leased_port(launcher):
    directory = Path.home() / PI_STATE_ROOT / "port-locks"
    paths = set()
    with os.scandir(f"/proc/{launcher['pid']}/fd") as descriptors:
        for index, descriptor in enumerate(descriptors):
            if index >= 512:
                raise Refused("Too many descriptors to identify Pi's port lease")
            try:
                path = Path(os.readlink(descriptor.path))
            except FileNotFoundError:
                continue
            if path.parent == directory and path.suffix == ".lock" and path.stem.isascii() and path.stem.isdigit():
                paths.add(int(path.stem))
    if len(paths) != 1 or not 1 <= (port := next(iter(paths))) <= 65535:
        raise Refused("Pi's Radiance launcher does not have one identifiable port lease")
    pi_port_lease(launcher, port)
    return port


def pi_legacy_activity_port(saved):
    # The sealed launcher exports this as a lookup hint. The resulting receipt
    # still has to match the exact PID, start time, port and session fingerprint.
    key = b"QWEN_RADIANCE_LOCAL_PORT="
    try:
        environment = read_limited(f"/proc/{saved['pid']}/environ", 128 * 1024)
    except OSError:
        return None
    ports = [entry.removeprefix(key) for entry in environment.split(b"\0") if entry.startswith(key)]
    if not ports:
        return None
    if len(ports) != 1 or not ports[0].isdigit() or len(ports[0]) > 5 or not 1 <= int(ports[0]) <= 65535:
        raise Refused("Pi's Radiance activity port is invalid or ambiguous")
    return int(ports[0])


def pi_python_connection(saved, launcher, executable, remote, port, *, require_idle):
    arguments = launcher["arguments"]
    if (launcher["image"] != file_identity("/usr/bin/python3") or len(arguments) < 2
            or not Path(arguments[1]).is_absolute() or Path(arguments[1]).resolve(strict=True) != Path(executable)):
        raise Refused("Pi's Python supervisor is not the installed Radiance launcher")
    environment = read_limited(f"/proc/{saved['pid']}/environ", 128 * 1024).split(b"\0")
    profile_key = b"QWEN_PI_BUILD_PROFILE_FILES="
    recorded = [json.loads(value.removeprefix(profile_key)) for value in environment if value.startswith(profile_key)]
    directory = Path(executable).parent
    profile = [executable, str(directory / "pi-radiance-launch-helper"), str(directory / "pi_radiance_connection.py")]
    if recorded != [profile]:
        raise Refused("Pi's startup profile does not match the installed Radiance supervisor")
    images = []
    for file in profile:
        metadata = Path(file).lstat()
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                or metadata.st_mode & 0o022 or metadata.st_nlink != 1):
            raise Refused("An installed Radiance supervisor component is unsafe")
        images.append(file_identity(file))
    path = pi_connection_path(environment)
    runtime = Path(os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"))
    if path.name != "status.json" or path.parent.parent != runtime or not path.parent.name.startswith("qwen-radiance-connection."):
        raise Refused("Pi's backend receipt is not in the Radiance runtime directory")
    owned_directory(runtime)
    record = pi_connection_receipt(path, launcher, port)
    lease = pi_port_lease(launcher, port)
    connection = dict(state_path=str(path), local_port=port, port_lease=lease)
    helpers = []
    if require_idle:
        pids = set(children(launcher["pid"]))
        siblings = pids - {saved["pid"]}
        if (saved["pid"] not in pids or record["state"] == "checking" or len(siblings) > 1
                or (record["state"] == "ready" and not siblings)):
            raise Refused("Pi's Radiance supervisor is busy or has unrelated jobs; retry when it is idle")
        for pid in siblings:
            tunnel = process(pid)
            options = tunnel["arguments"][1:]
            detached = tunnel["tty"] == 0
            expected = ["-N", "-T", *(["-o", "BatchMode=yes"] if detached else []),
                        "-o", "ConnectTimeout=5", "-o", "ServerAliveInterval=5",
                        "-o", "ServerAliveCountMax=2", "-o", "ExitOnForwardFailure=yes",
                        "-o", "ControlPath=none", "-o", "ControlMaster=no", "-o", "ForkAfterAuthentication=no",
                        "-L", f"127.0.0.1:{port}:127.0.0.1:8080", "--", remote]
            if (kind(tunnel) != "ssh" or tunnel["image"] != file_identity("/usr/bin/ssh")
                    or tunnel["parent"] != launcher["pid"] or tunnel["group"] != pid
                    or tunnel["tty"] not in {0, launcher["tty"]} or tunnel["cwd"] != launcher["cwd"]
                    or options != expected or children(pid) or not same_process(tunnel)):
                raise Refused("Pi's Radiance supervisor has an unrelated or busy SSH worker")
            helpers.append(tunnel)
        if set(children(launcher["pid"])) != pids:
            raise Refused("Pi's Radiance supervisor jobs changed during inspection")
    return dict(launcher_profile=images, connection=connection), helpers


def pi_plan(saved, *, require_idle=True):
    launcher = process(saved["parent"])
    arguments = launcher["arguments"]
    python_launcher = kind(launcher).startswith("python3")
    script = None if python_launcher else pi_launcher_image(launcher)
    if any(launcher[key] != saved[key] for key in ("group", "tty", "cwd")):
        raise Refused("Pi requires its verified Radiance launcher; the Node process title alone is not a restart recipe")
    port = pi_leased_port(launcher) if python_launcher else pi_legacy_activity_port(saved)
    activity = pi_activity(saved, port)
    session = pi_session(saved, activity)
    published = shutil.which(PI_LAUNCHER)
    if not published:
        raise Refused("No installed Pi Radiance launcher is available")
    executable = str(Path(published).resolve(strict=True))
    metadata = os.stat(executable)
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid() or metadata.st_mode & 0o022:
        raise Refused("The installed Pi launcher is unsafe")
    helpers, connection, descendants = [], None, []
    remote = next((value for option, value in zip(arguments, arguments[1:]) if option == "--remote"), "lewis@ai")
    python_details = {}
    if python_launcher:
        python_details, helpers = pi_python_connection(saved, launcher, executable, remote, activity["port"],
                                                        require_idle=require_idle)
    for pid in children(launcher["pid"]) if require_idle and not python_launcher else []:
        if pid == saved["pid"]:
            continue
        helper = process(pid)
        argv = helper["arguments"]
        if kind(helper).startswith("python3"):
            if connection is not None:
                raise Refused("The Pi launcher has unrelated background jobs; only one backend connection is supported")
            connection, descendants = pi_connection(saved, launcher, helper, executable, remote, activity["port"])
            helpers.append(helper)
            continue
        if (kind(helper) != "ssh" or helper["parent"] != launcher["pid"]
                or any(helper[key] != launcher[key] for key in ("group", "tty"))
                or argv[1:7] != ["-N", "-T", "-o", "ExitOnForwardFailure=yes", "-L", f"127.0.0.1:{activity['port']}:127.0.0.1:8080"]
                or len(argv) != 8 or argv[7] != remote
                or children(pid)):
            raise Refused("The Pi launcher has unrelated background jobs; only its verified SSH tunnel may be restarted")
        helpers.append(helper)
    if require_idle and (len(helpers) > 1 or children(saved["pid"])):
        raise Refused("Pi has active tool/background jobs; wait for it to become idle before restarting")
    entry = str((Path.home() / ".local/bin/pi").resolve(strict=True))
    result = dict(kind="pi", process=saved, launcher=launcher, helpers=helpers, cwd=saved["cwd"],
                  argv=agent_resume_argv("pi", session["session_file"], pi_options(arguments[2:]), executable=executable),
                  installed=file_identity(latest_binary("node")), launcher_image=file_identity(script) if script else launcher["image"],
                  installed_launcher=file_identity(executable), entry_point=entry, installed_entry=file_identity(entry),
                  **session, **python_details)
    if connection is not None:
        result.update(connection=connection, connection_descendants=descendants)
    if not same_process(saved) or not same_process(launcher):
        raise Refused("The Pi process or launcher changed during inspection")
    return result


def agy_uuid(value):
    try:
        return str(uuid.UUID(value)) == value
    except ValueError:
        return False


def agy_session(saved):
    # The last-conversation cache is workspace-wide. Only this process's
    # exclusive presence lock identifies the conversation it is using now.
    base = Path.home() / ".gemini/antigravity-cli"
    presence, conversations = base / "presence", base / "conversations"
    for directory in (base.parent, base, presence, conversations):
        owned_directory(directory)
    proc = Path(f"/proc/{saved['pid']}")
    matches = []
    with os.scandir(proc / "fd") as descriptors:
        for index, entry in enumerate(descriptors):
            if index >= 512:
                raise Refused("Too many agy descriptors to verify the active conversation")
            try:
                target = Path(os.readlink(entry.path))
                if target.parent != presence or target.suffix != ".lock" or not agy_uuid(target.stem):
                    continue
                lock = target.lstat()
                descriptor = entry.stat()
                if (not stat.S_ISREG(lock.st_mode) or lock.st_uid != os.getuid()
                        or lock.st_mode & 0o077 or lock.st_nlink != 1
                        or (lock.st_dev, lock.st_ino) != (descriptor.st_dev, descriptor.st_ino)):
                    continue
                if descriptor_holds_write_lock(saved["pid"], entry.name, lock):
                    matches.append((target.stem, [lock.st_dev, lock.st_ino]))
            except FileNotFoundError:
                continue
    if len(matches) != 1 or not same_process(saved):
        raise Refused("The exact agy conversation is unavailable or ambiguous; agy --continue is not used")
    session, lock_identity = matches[0]
    database = (conversations / f"{session}.db").lstat()
    if (not stat.S_ISREG(database.st_mode) or database.st_uid != os.getuid()
            or database.st_mode & 0o022 or database.st_nlink != 1 or database.st_size == 0):
        raise Refused("The exact agy conversation does not have a verified local save")
    return dict(session_id=session, lock_identity=lock_identity, database_identity=[database.st_dev, database.st_ino])


def agy_plan(saved):
    args = saved["arguments"][1:]
    if not (args in ([], ["-c"], ["--continue"])
            or len(args) == 2 and args[0] == "--conversation" and agy_uuid(args[1])
            or len(args) == 1 and args[0].startswith("--conversation=") and agy_uuid(args[0].partition("=")[2])):
        raise Refused("agy was started with arguments that cannot be safely replayed")
    try:
        with os.scandir(f"/proc/{saved['pid']}/task") as threads:
            for index, thread in enumerate(threads):
                if index >= 512:
                    raise Refused("Too many agy threads to verify background jobs")
                try:
                    if read_limited(Path(thread.path) / "children", 16384).split():
                        raise Refused("agy has running tool or background processes; finish them before updating")
                except FileNotFoundError:
                    continue
        session = agy_session(saved)
    except (OSError, ValueError) as error:
        raise Refused("The exact agy conversation could not be verified; no conversation was guessed") from error
    executable = latest_binary("agy")
    return dict(kind="agy", process=saved, cwd=saved["cwd"],
                argv=agent_resume_argv("agy", session["session_id"], [], executable=executable),
                installed=file_identity(executable), **session)


def agy_login_environment(saved):
    if not same_process(saved):
        raise Refused("The agy process changed before its login context could be read")
    values = dict.fromkeys(AGY_LOGIN_ENVIRONMENT)
    try:
        environment = read_limited(f"/proc/{saved['pid']}/environ", 128 * 1024)
        for entry in environment.split(b"\0"):
            name, separator, value = entry.partition(b"=")
            name = os.fsdecode(name)
            if separator and name in values:
                if values[name] is not None or len(value) > 4096:
                    raise Refused("An agy login environment setting is ambiguous or too large")
                values[name] = os.fsdecode(value)
    except OSError as error:
        raise Refused("Could not read agy's original login context") from error
    if not same_process(saved):
        raise Refused("The agy process changed while reading its login context")
    return values


def with_launch_context(program):
    if program["kind"] == "agy":
        # Read only at handoff. Keep this process metadata out of the recovery plan.
        return dict(program, agy_login_environment=agy_login_environment(program["process"]))
    return program


def require_launch_context(program):
    expected = program.get("agy_login_environment")
    if expected is not None and agy_login_environment(program["process"]) != expected:
        raise Refused("The agy login context changed; no interruption was attempted")
