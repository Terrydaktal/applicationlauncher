"""Verify exact agy identity using real locks without launching or stopping agy."""

from contextlib import ExitStack
import fcntl
import os
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from test_application_updates import worker


class AgyUpdates(unittest.TestCase):
    session = "12345678-1234-5678-9abc-123456789abc"
    other_session = "abcdef12-1234-5678-9abc-123456789abc"

    def setUp(self):
        stack = self.enterContext(ExitStack())
        home = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="launcher-agy-update-")))
        stack.enter_context(patch.object(worker.Path, "home", return_value=home))
        stack.enter_context(patch.object(worker, "latest_binary", return_value="/usr/bin/true"))
        self.root = worker.process(os.getpid())
        self.saved = dict(self.root, executable="/fixture/agy.1795827596830400440.old (deleted)",
                          arguments=["agy", "-c"], cwd=str(home))
        store = home / ".gemini/antigravity-cli"
        self.presence = store / "presence"
        self.presence.mkdir(parents=True, mode=0o700)
        self.conversations = store / "conversations"
        self.conversations.mkdir(mode=0o700)
        self.database = self.conversations / f"{self.session}.db"
        self.database.write_bytes(b"fixture data; must not be read")
        self.database.chmod(0o644)
        self.stack = stack

    def presence_fd(self, session, *, locked=True):
        fd = os.open(self.presence / f"{session}.lock", os.O_RDWR | os.O_CREAT, 0o600)
        self.stack.callback(os.close, fd)
        if locked:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return fd

    def test_exact_update_previews_same_pane_or_native_tab_with_explicit_conversation(self):
        self.presence_fd(self.session)
        requested = dict(pid=self.saved["pid"], start_ticks=self.saved["start"], application="agy")
        payload = dict(window_id="fixture", windows=[dict(id="fixture", pid=90, title="fixture", **{"class": "xfce4-terminal"})],
                       process=requested)
        for tmux in (False, True):
            with self.subTest(tmux=tmux), ExitStack() as stack:
                binding = dict(owner_pid=90, child_pid=80 if tmux else self.saved["pid"],
                               foreground_pgid=90, active=True, restart_supported=True)
                system = SimpleNamespace(terminals=lambda: [binding])
                client = dict(pid=80, executable="/fixture/tmux")
                stack.enter_context(patch.object(worker, "foreground", side_effect=lambda pid, pgid:
                    (client, client) if tmux and pid == 80 else (self.saved, self.saved)))
                stack.enter_context(patch.object(worker, "tmux_client", return_value=(dict(socket="/fixture/server.sock"), "$1", "work")))
                replies = {"#{pane_id}": "%7\n", "#{pane_id}\t#{pane_pid}\t#{pane_dead}": f"%7\t{self.saved['pid']}\t0\n",
                           "remain-on-exit": "off\n"}
                stack.enter_context(patch.object(worker, "run_tmux", side_effect=lambda server, command, *args: replies[args[-1]]))
                stack.enter_context(patch.object(worker, "stop_program", side_effect=AssertionError("Preview attempted to stop agy")))
                report = worker.inspect(payload, system)
                self.assertEqual([action["id"] for action in report["actions"]], ["program"])
                action = report["actions"][0]
                self.assertTrue(action["eligible"], action)
                self.assertEqual(action["program"]["identity"], requested)
                self.assertEqual(action["program"].get("tmux_pane"), "%7" if tmux else None)
                plan = report["plans"]["program"]["program"]
                self.assertEqual(plan["argv"], ["/usr/bin/true", "--conversation", self.session])
                self.assertIn("--conversation", worker.pane_command(plan)[-1])

    def test_unlocked_ambiguous_and_unsafe_conversation_metadata_is_refused(self):
        fd = self.presence_fd(self.session, locked=False)
        with self.assertRaisesRegex(worker.Refused, "unavailable or ambiguous"):
            worker.agy_plan(self.saved)
        fcntl.flock(fd, fcntl.LOCK_EX)
        self.assertEqual(worker.agy_plan(self.saved)["session_id"], self.session)
        other = self.presence_fd(self.other_session)
        with self.assertRaisesRegex(worker.Refused, "unavailable or ambiguous"):
            worker.agy_plan(self.saved)
        fcntl.flock(other, fcntl.LOCK_UN)
        self.database.chmod(0o664)
        with self.assertRaisesRegex(worker.Refused, "verified local save"):
            worker.agy_plan(self.saved)
        self.database.unlink()
        self.database.symlink_to("/usr/bin/true")
        with self.assertRaisesRegex(worker.Refused, "verified local save"):
            worker.agy_plan(self.saved)

    def test_tools_and_unverified_launch_modes_block_restart(self):
        self.presence_fd(self.session)
        child = subprocess.Popen(["/usr/bin/sleep", "3"])
        try:
            with self.assertRaisesRegex(worker.Refused, "running tool or background"):
                worker.agy_plan(self.saved)
        finally:
            child.terminate()
            child.wait(timeout=3)
        with self.assertRaisesRegex(worker.Refused, "cannot be safely replayed"):
            worker.agy_plan(dict(self.saved, arguments=["agy", "--print", "untrusted text"]))

    def test_stop_revalidates_exact_save_identity_before_sending_any_signal(self):
        self.presence_fd(self.session)
        plan = worker.agy_plan(self.saved)
        self.database.rename(self.database.with_suffix(".original"))
        self.database.write_bytes(b"replacement fixture")
        with patch.object(worker, "process", return_value=self.saved), \
                patch.object(worker.signal, "pidfd_send_signal") as sent, \
                self.assertRaisesRegex(worker.Refused, "changed; no interruption"):
            worker.stop_program(plan)
        sent.assert_not_called()

    def test_replacement_needs_the_same_conversation_and_correct_binary(self):
        fd = self.presence_fd(self.session)
        plan = worker.agy_plan(self.saved)
        with patch.object(worker, "foreground", return_value=(self.root, self.saved)):
            with self.assertRaisesRegex(worker.Refused, "running executable does not match"):
                worker.check_program(plan, self.saved["pid"])
            plan["installed"] = self.saved["image"]
            worker.check_program(plan, self.saved["pid"])
            fcntl.flock(fd, fcntl.LOCK_UN)
            self.presence_fd(self.other_session)
            database = self.conversations / f"{self.other_session}.db"
            database.write_bytes(b"a different fixture")
            with self.assertRaisesRegex(worker.Refused, "has not resumed the planned exact conversation"):
                worker.check_program(plan, self.saved["pid"])
