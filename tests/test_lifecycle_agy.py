"""Verify exact agy identity using real locks without launching or stopping agy."""

from contextlib import ExitStack
import fcntl
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from test_application_updates import worker
from test_lifecycle_windows import window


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

    def test_whole_window_uses_the_same_agy_plan_and_keeps_login_context_out_of_records(self):
        self.presence_fd(self.session)
        requested = dict(pid=self.saved["pid"], start_ticks=self.saved["start"], application="agy")
        exact = worker.selected_program_plan(self.saved, requested)
        job_dir = Path(self.saved["cwd"]) / "update"
        job_dir.mkdir(mode=0o700)
        job = window.WindowUpdate({}, object(), job_dir)
        login = dict.fromkeys(worker.AGY_LOGIN_ENVIRONMENT)
        login["HOME"] = self.saved["cwd"]
        login["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/fixture-bus-for-agy"
        calls = []
        record = dict(child_pid=self.saved["pid"], foreground_pgid=self.saved["group"], active=True)
        read_process = worker.process

        def process(pid):
            if pid == self.saved["pid"] and "stopped" in calls:
                raise ProcessLookupError(pid)
            return read_process(pid)

        def remote(action, value=None, **kwargs):
            calls.append(action)
            if action == "Capture":
                return dict(records=[record], capabilities=dict(hold=True))
            if action == "Stage":
                staged = value["tabs"][0]
                args = shlex.split(staged["argv"][-1])
                self.assertEqual(args[-2:], exact["argv"][1:])
                self.assertEqual(json.loads(Path(args[4]).read_bytes()), login)
                self.assertNotIn(login["DBUS_SESSION_BUS_ADDRESS"], json.dumps(staged))
                self.assertEqual(args[5:7], ["agy", ""])
                self.assertNotIn("title", staged)
                probe = subprocess.check_output([*args[:7], "/usr/bin/python3", "python3", "-I", "-c",
                    "import os;print(os.environ['DBUS_SESSION_BUS_ADDRESS']);print('SSH_CONNECTION' in os.environ)"],
                    cwd=staged["cwd"], env=dict(os.environ, SSH_CONNECTION="stale-ssh-context"), text=True, timeout=5)
                self.assertEqual(probe.splitlines(), ["\x1b]2;agy ~\x07" + login["DBUS_SESSION_BUS_ADDRESS"], "False"])
            if action == "Records":
                return dict(records=[dict(child_pid=99)])
            return dict(original_closed=True) if action == "Commit" else {}

        def stopped(plan):
            self.assertEqual(plan["session_id"], exact["session_id"])
            self.assertEqual(plan["agy_login_environment"], login)
            calls.append("stopped")

        def verified(plan, pid):
            self.assertEqual(pid, 99)
            self.assertEqual(plan["session_id"], exact["session_id"])
            self.assertEqual(plan["agy_login_environment"], login)
            calls.append("verified")

        with (
            patch.object(window, "worker", worker),
            patch.dict(os.environ, XDG_STATE_HOME=str(job_dir)),
            patch.object(job, "remote", side_effect=remote),
            patch.object(worker, "foreground", return_value=(self.saved, self.saved)),
            patch.object(worker, "process", side_effect=process),
            patch.object(worker, "agy_login_environment", return_value=login),
            patch.object(worker, "stop_program", side_effect=stopped),
            patch.object(worker, "verify_program", side_effect=verified),
        ):
            result = job.run()
        self.assertTrue(result["ok"], result)
        self.assertLess(calls.index("Stage"), calls.index("stopped"))
        self.assertLess(calls.index("verified"), calls.index("Commit"))
        saved_plan = (job_dir / "restart-plan.json").read_text()
        self.assertNotIn("agy_login_environment", saved_plan)
        self.assertNotIn(login["DBUS_SESSION_BUS_ADDRESS"], saved_plan)
        self.assertEqual(json.loads(saved_plan)["tabs"][0]["program"]["session_id"], self.session)

    def test_tmux_server_and_selected_program_plan_the_same_verified_agy(self):
        self.presence_fd(self.session)
        plan = worker.selected_program_plan(self.saved, None)
        self.assertEqual(plan["argv"][-2:], ["--conversation", self.session])
        self.assertNotIn("agy_login_environment", plan)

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

    def test_only_login_context_is_carried_in_memory_to_the_child(self):
        self.presence_fd(self.session)
        saved_plan = worker.agy_plan(self.saved)
        original_read = worker.read_limited
        proc_environment = f"/proc/{self.saved['pid']}/environ"
        captured = b"HOME=/fixture/home\0DBUS_SESSION_BUS_ADDRESS=unix:path=/fixture/bus\0GEMINI_API_KEY=fixture-secret\0"
        with patch.object(worker, "read_limited", side_effect=lambda path, limit=worker.LIMIT:
                          captured if path == proc_environment else original_read(path, limit)):
            launch = worker.with_launch_context(saved_plan)
        self.assertNotIn("agy_login_environment", saved_plan)
        values = launch["agy_login_environment"]
        self.assertEqual(values["DBUS_SESSION_BUS_ADDRESS"], "unix:path=/fixture/bus")
        self.assertIsNone(values["SSH_CONNECTION"])
        self.assertNotIn("GEMINI_API_KEY", values)
        descriptors = []
        self.addCleanup(lambda: [os.close(descriptor) for descriptor in descriptors])
        with patch.object(worker, "agy_login_environment", return_value=values):
            prepared, command = worker.prepare_program_launch(saved_plan, descriptors)
        self.assertEqual(prepared, launch)
        self.assertNotIn("fixture-secret", command["argv"][-1])
        self.assertNotIn(values["DBUS_SESSION_BUS_ADDRESS"], command["argv"][-1])

    @unittest.skipUnless(shutil.which("fish"), "Fish is required for the child environment test")
    def test_fish_child_drops_stale_ssh_context_without_changing_its_parent(self):
        probe = Path(self.saved["cwd"]) / "environment-probe.py"
        probe.write_text("import json, os\nprint(json.dumps(dict(os.environ)))\n")
        inherited = dict(HOME=self.saved["cwd"], PATH="/usr/bin", TERM="dumb",
                         SSH_CONNECTION="inherited-from-tmux", DBUS_SESSION_BUS_ADDRESS="unix:path=/stale")
        for original_ssh in (None, "192.0.2.1 22 192.0.2.2 443"):
            with self.subTest(original_ssh=original_ssh):
                context = dict.fromkeys(worker.AGY_LOGIN_ENVIRONMENT)
                context.update(HOME=self.saved["cwd"], SSH_CONNECTION=original_ssh,
                               DBUS_SESSION_BUS_ADDRESS="unix:path=/fixture bus/with\\quotes'")
                descriptors = []
                reference = worker.login_context_file(context, descriptors)
                self.addCleanup(os.close, descriptors[0])
                command = worker.fish_command("/usr/bin/python3", ["python3", str(probe)], shutil.which("fish"),
                                              environment_file=reference)
                command.insert(1, "--no-config")
                command[-1] += "; echo parent:$SSH_CONNECTION; exit"
                result = subprocess.run(command, env=inherited, stdin=subprocess.DEVNULL,
                                        capture_output=True, text=True, check=True, timeout=5)
                child, parent = result.stdout.splitlines()
                self.assertEqual(json.loads(child).get("SSH_CONNECTION"), original_ssh)
                self.assertEqual(json.loads(child)["DBUS_SESSION_BUS_ADDRESS"], context["DBUS_SESSION_BUS_ADDRESS"])
                self.assertEqual(parent, "parent:inherited-from-tmux")

    def test_changed_login_context_refuses_to_stop_or_report_verified_restart(self):
        self.presence_fd(self.session)
        plan = worker.with_launch_context(worker.agy_plan(self.saved))
        context = dict(plan["agy_login_environment"], SSH_CONNECTION="changed")
        with patch.object(worker, "agy_login_environment", return_value=context), \
                patch.object(worker, "process", return_value=self.saved), \
                patch.object(worker.signal, "pidfd_send_signal") as sent:
            with self.assertRaisesRegex(worker.Refused, "login context changed; no interruption"):
                worker.stop_program(plan)
            sent.assert_not_called()
            plan["installed"] = self.saved["image"]
            with patch.object(worker, "foreground", return_value=(self.root, self.saved)):
                with self.assertRaisesRegex(worker.Refused, "did not start with the preserved login context"):
                    worker.check_program(plan, self.saved["pid"])
