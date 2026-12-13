"""Exercise the real uv/Python handover on private PTYs and a loopback listener."""

import fcntl
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import termios
import time
import unittest
from unittest.mock import patch

from test_lifecycle_windows import window, worker


class TranscriptionUpdates(unittest.TestCase):
    @staticmethod
    def controlling_terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    def spawn(self, command, executable, env):
        master, slave = os.openpty()
        self.addCleanup(os.close, master)
        try:
            child = subprocess.Popen(
                command, executable=executable, cwd=self.root, env=env,
                stdin=slave, stdout=slave, stderr=slave,
                preexec_fn=self.controlling_terminal,
            )
        finally:
            os.close(slave)
        self.addCleanup(self.stop_fixture, child)
        return child

    @staticmethod
    def stop_fixture(child):
        if child.poll() is None:
            os.killpg(child.pid, signal.SIGHUP)
            child.wait(timeout=5)

    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="transcription-window-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.uv = None
        for name in worker.TRANSCRIPTION_RECIPE["executables"]:
            try:
                candidate = worker.latest_binary(name)
            except (OSError, worker.Refused):
                continue
            if Path(candidate).name in worker.TRANSCRIPTION_RECIPE["executables"]:
                self.uv = candidate
                break
        if self.uv is None or not shutil.which("fish"):
            self.skipTest("native uv and Fish are required for the PTY handover test")
        self.env = dict(os.environ, HOME=str(self.root), XDG_CONFIG_HOME=str(self.root),
                        XDG_STATE_HOME=str(self.root), UV_CACHE_DIR=str(self.root / "uv-cache"),
                        UV_OFFLINE="1", UV_NO_SYNC="1", TERM="xterm")
        for key in ("UV_PROJECT_ENVIRONMENT", "VIRTUAL_ENV", "TMUX", "TMUX_PANE"):
            self.env.pop(key, None)
        (self.root / "pyproject.toml").write_text('[project]\nname = "fixture"\nversion = "0.1.0"\n')
        subprocess.run([self.uv, "venv", "--offline", "--python", sys.executable], cwd=self.root,
                       env=self.env, check=True, capture_output=True, timeout=10)
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            self.port = reservation.getsockname()[1]
        self.env["WHISPER_PORT"] = str(self.port)
        (self.root / "whisper_service.py").write_text(
            "import os, signal, socket, time\n"
            "signal.signal(signal.SIGTERM, lambda *_: exit(0))\n"
            "server = socket.socket()\n"
            "server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n"
            "server.bind(('127.0.0.1', int(os.environ['WHISPER_PORT'])))\n"
            "time.sleep(0.2)\n"
            "server.listen()\n"
            "while True: time.sleep(0.1)\n"
        )

    def original(self):
        child = self.spawn([self.uv, "run", "python", "whisper_service.py"], self.uv, self.env)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and child.poll() is None:
            try:
                plan = worker.program_plan(worker.process(child.pid), executable=self.uv)
            except (OSError, worker.Refused):
                time.sleep(0.04)
            else:
                return child, plan
        self.fail("The original disposable uv service did not start")

    def test_exact_server_is_restarted_before_commit_and_keeps_listener(self):
        original, plan = self.original()
        record = dict(child_pid=original.pid, foreground_pgid=original.pid, active=True)
        prepared = None
        replacement = None
        events = []

        def remote(action, value=None, **_):
            nonlocal prepared, replacement
            events.append(action)
            if action == "Capture":
                return dict(records=[record], capabilities=dict(hold=True))
            if action == "Stage":
                prepared, = value["tabs"]
                self.assertNotIn("WHISPER_PORT", json.dumps(prepared))
                self.assertIsNone(original.poll())
            if action == "Release":
                original.wait(timeout=3)
                self.assertFalse(worker.same_process(plan["child"]))
                # The new shell has the wrong inherited setting; the sealed
                # restart context must restore the original service port.
                env = dict(self.env, WHISPER_PORT="0")
                replacement = self.spawn(prepared["argv"], prepared["executable"], env)
            if action == "Records":
                return dict(records=[dict(child_pid=replacement.pid)])
            if action == "Commit":
                worker.check_program(plan, replacement.pid)
                return dict(original_closed=True)
            return {}

        job_dir = self.root / "job"
        job_dir.mkdir(mode=0o700)
        job = window.WindowUpdate({}, object(), job_dir)
        with patch.object(job, "remote", side_effect=remote), patch.dict(os.environ, self.env):
            result = job.run()
        self.assertTrue(result["ok"], result)
        self.assertLess(events.index("Records"), events.index("Commit"))
        self.assertNotIn("WHISPER_PORT", (job_dir / "restart-plan.json").read_text())

    def test_changed_script_refuses_before_signalling(self):
        original, plan = self.original()
        script = self.root / "whisper_service.py"
        script.write_text(script.read_text() + "# replaced after preview\n")
        with patch.object(worker.signal, "pidfd_send_signal") as send:
            with self.assertRaisesRegex(worker.Refused, "project changed"):
                worker.stop_program(plan)
        send.assert_not_called()
        self.assertIsNone(original.poll())

    def test_other_uv_jobs_are_not_recognized(self):
        for arguments in (
            ["uv", "run", "python", "other_service.py"],
            ["uv", "run", "python", "whisper_service.py", "--port", "8123"],
        ):
            self.assertFalse(worker.transcription_command(
                dict(executable=self.uv, arguments=arguments)))
