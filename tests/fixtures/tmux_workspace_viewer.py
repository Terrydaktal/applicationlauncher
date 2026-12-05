"""Exercise the launcher's actual viewer argv on the Rust test's private tmux socket."""

import os
import pty
import signal
import subprocess
import sys
import time


def query(*args):
    return subprocess.check_output(
        ["tmux", "-N", "-S", sys.argv[1], *args], text=True, timeout=2
    ).strip()


def wait_for(check):
    deadline = time.monotonic() + 4
    while not check():
        if time.monotonic() >= deadline:
            raise AssertionError(f"timed out waiting for {check.__doc__}")
        time.sleep(0.02)


def main():
    shell, master = pty.fork()
    if shell == 0:
        os.execvp(sys.argv[2], sys.argv[2:])
    try:
        def attached():
            """the restored tmux client to own the viewer tty, as required for XFCE image paste"""
            client = query("list-clients", "-F", "#{client_pid}")
            return client.isdecimal() and os.tcgetpgrp(master) == int(client) != shell

        wait_for(attached)
        query("detach-client", "-s", "workspace")
        wait_for(lambda: os.tcgetpgrp(master) == shell)
    finally:
        os.close(master)
        try:
            os.kill(shell, signal.SIGKILL)
        except ProcessLookupError:
            pass
        os.waitpid(shell, 0)


if __name__ == "__main__":
    main()
