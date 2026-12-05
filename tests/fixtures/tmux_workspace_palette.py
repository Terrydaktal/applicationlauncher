"""Isolated one-shot application palette probe and two-stage terminal reply."""

import os
from pathlib import Path
import pty
import select
import signal
import subprocess
import sys
import time
import tty


def until(check, seconds=4):
    deadline = time.monotonic() + seconds
    while not check():
        if time.monotonic() >= deadline:
            raise AssertionError(f"timeout: {check.__doc__}")
        time.sleep(0.015)


def probe(root):
    output = root / os.environ["TMUX_PANE"]
    tty.setraw(0)
    os.write(1, b"\033]10;?\007\033]11;?\007")
    reply = b""
    deadline = time.monotonic() + 0.6
    while reply.count(b"\007") < 2:
        if not select.select([0], [], [], max(0, deadline - time.monotonic()))[0]:
            break
        reply += os.read(0, 1024)
    output.write_bytes(reply)


def viewer(root, socket, count):
    def clients():
        return subprocess.check_output(
            ["tmux", "-N", "-S", socket, "list-clients", "-F", "#{client_palette_ready}"],
            text=True, timeout=2,
        ).strip()

    pid, fd = pty.fork()
    if pid == 0:
        os.execlp("tmux", "tmux", "-N", "-S", socket, "attach", "-t", "workspace")
    try:
        seen = bytearray()

        def requested():
            """tmux asks the attached terminal for both default colours"""
            if select.select([fd], [], [], 0.05)[0]:
                seen.extend(os.read(fd, 16384))
            return b"\033]10;?" in seen and b"\033]11;?" in seen

        until(requested)
        assert clients() == "0"
        os.write(fd, b"\033]10;rgb:abab/cdcd/efef\033\\")
        time.sleep(0.15)
        assert clients() == "0"
        assert not list(root.glob("%*")), "started before the background reply"
        os.write(fd, b"\033]11;rgb:1212/3434/5656\033\\")
        until(lambda: clients() == "1")
        until(lambda: len(list(root.glob("%*"))) == count)
        for output in root.glob("%*"):
            reply = output.read_bytes()
            assert b"10;rgb:abab/cdcd/efef" in reply and b"11;rgb:1212/3434/5656" in reply, reply
    finally:
        os.close(fd)
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        os.waitpid(pid, 0)


if __name__ == "__main__":
    if sys.argv[1] == "probe":
        probe(Path(sys.argv[2]))
    else:
        viewer(Path(sys.argv[2]), sys.argv[3], int(sys.argv[4]))
