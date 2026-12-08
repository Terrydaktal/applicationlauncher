"""Rebuild window/pane topology on an already identified tmux server."""

import json
import os
import subprocess
import sys


PALETTE_FORMAT = "#{pid}:#{session_id}:#{client_control_mode}:#{client_palette_ready}"


def palette_status(rows, server_pid, session_id):
    prefix = f"{server_pid}:{session_id}:0:"
    values = {line[len(prefix):] for line in rows.splitlines() if line.startswith(prefix)}
    if "1" in values:
        return "ready"
    return "unsupported" if "" in values and "0" not in values else "waiting"


def tmux_ids(output, prefixes):
    values = output.strip().split("\t")
    if len(values) != len(prefixes) or any(
        not (value.startswith(prefix) and 1 < len(value) <= 21
             and value[1:].isascii() and value[1:].isdigit())
        for value, prefix in zip(values, prefixes)
    ):
        raise ValueError("Invalid reconstructed tmux identity")
    return values


def replay_windows(call, session, placeholder, windows, linked):
    indices = {window["index"] for window in windows}
    scratch = next(index for index in range(65535, -1, -1) if str(index) not in indices)
    call("move-window", "-s", placeholder, "-t", f"{session}:{scratch}")
    built = {}
    for window in windows:
        source, target = window["source"], f'{session}:{window["index"]}'
        if source in linked:
            call("link-window", "-s", linked[source], "-t", target)
            continue
        first, *remaining = window["panes"]
        window_id, pane_id = tmux_ids(call(
            "new-window", "-d", "-P", "-F", "#{window_id}\t#{pane_id}",
            "-t", target, "-n", window["name"], *first), "@%")
        panes = [pane_id]
        for command in remaining:
            panes.extend(tmux_ids(call(
                "split-window", "-d", "-P", "-F", "#{pane_id}", "-t", window_id, *command), "%"))
        active = panes[window["active"]]
        commands = ["resize-window", "-t", window_id, "-x", window["width"], "-y", window["height"],
                    ";", "select-layout", "-t", window_id, window["layout"],
                    ";", "select-pane", "-t", active]
        if window["zoomed"]:
            commands.extend([";", "resize-pane", "-Z", "-t", active])
        # The staging resize pins window-size to manual; restore inheritance or its override.
        policy = window["size_policy"]
        commands.extend([";", "set-option", "-wu" if policy is None else "-w", "-t", window_id, "window-size"])
        if policy is not None:
            commands.append(policy)
        call(*commands)
        built[source] = window_id, panes
        linked[source] = window_id
    return built


def main():
    binary, socket, pid, start, device, inode = sys.argv[1:7]
    request = json.loads("".join(sys.argv[7:]))
    env = {key: value for key, value in os.environ.items() if key not in ("TMUX", "TMUX_PANE")}

    def call(*args):
        metadata = os.stat(socket, follow_symlinks=False)
        with open(f"/proc/{pid}/stat") as stream:
            current_start = stream.read().rsplit(")", 1)[1].split()[19]
        if (str(metadata.st_dev), str(metadata.st_ino), current_start) != (device, inode, start):
            raise ValueError("The newly created tmux server changed during restore")
        result = subprocess.run([binary, "-N", "-S", socket, *args], env=env,
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=2)
        if result.returncode or len(result.stdout) > 128 * 1024:
            raise ValueError(f"tmux {args[0]}: " + result.stderr.decode(errors="replace")[:240])
        return result.stdout.decode()

    try:
        print(json.dumps(replay_windows(call, **request)))
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        sys.exit(str(error))


if __name__ == "__main__":
    main()
