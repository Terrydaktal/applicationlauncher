"""Cooperative Pi updates never replace a live pane or inject terminal input."""
import copy
import hashlib
import json
import os
from pathlib import Path
import socket
import tempfile
import unittest
from unittest.mock import MagicMock, patch

import test_application_updates as updates

worker = updates.worker


class PiSupervisorRestart(unittest.TestCase):
    def setUp(self):
        self.program = dict(kind="pi", process=dict(pid=201, start=41), launcher=dict(pid=200, start=40),
                            pi_build=dict(running=["old", "ext"], latest=["new", "ext"]), session_file="/fixture/session")
        self.channel = MagicMock()
        self.channel.__enter__.return_value = self.channel
        self.channel.recv.return_value = b'{"ok":true}\n'
        self.identity = dict(schema="coherence.pi.restart.v1", pid=201, start_ticks="41",
                             session=self.program["session_file"], supervisor_fingerprint="f" * 64)

    def restart(self, same=None):
        same = same or (lambda value: value["pid"] != 201 or self.channel.sendall.call_count == 0)
        with patch.object(worker, "pi_restart_channel", return_value=(self.channel, self.identity)), \
                patch.object(worker, "same_process", side_effect=same), \
                patch.object(worker, "process", return_value=self.program["process"]), \
                patch.object(worker, "pi_plan", return_value=self.program), \
                patch.object(worker, "verify_program") as verify:
            result = worker.restart_pi_in_supervisor(self.program, 100)
            verify.assert_called_once_with(self.program, 100)
            return result

    def test_cooperative_restart_checks_exact_program_and_verifies_new_session(self):
        self.assertTrue(self.restart())
        self.assertEqual(json.loads(self.channel.sendall.call_args.args[0]), dict(self.identity, action="restart"))

    def test_refusal_and_lost_reply_do_not_fall_back_to_replacing_a_pane(self):
        for response in (b'{"ok":false,"message":"busy"}\n', b""):
            with self.subTest(response=response):
                self.channel.recv.return_value = response
                with self.assertRaises(worker.Refused), patch.object(worker, "run_tmux", side_effect=AssertionError("replaced a pane")):
                    self.restart()

    def test_changed_plan_refuses_before_sending_any_request(self):
        with patch.object(worker, "pi_restart_channel", return_value=(self.channel, self.identity)), \
                patch.object(worker, "same_process", return_value=True), \
                patch.object(worker, "process", return_value={}), \
                patch.object(worker, "pi_plan", return_value=dict(self.program, session_file="/another")):
            with self.assertRaisesRegex(worker.Refused, "session or installed build changed"):
                worker.restart_pi_in_supervisor(self.program, 100)
        self.channel.sendall.assert_not_called()

    def test_stale_preview_is_refused_when_a_completed_update_makes_pi_current(self):
        plan = dict(kind="tmux_pane", program=self.program, input={})
        with patch.object(worker, "inspect", return_value={"plans": {}}), \
                patch.object(worker, "restart_pi_in_supervisor", side_effect=AssertionError("repeated update")), \
                patch.object(worker, "restart_pane", side_effect=AssertionError("replaced current Pi")):
            with self.assertRaisesRegex(worker.Refused, "changed; refresh the preview"):
                worker.execute_locked(plan, MagicMock(), Path("/unused"))

    def test_legacy_or_pinned_launchers_keep_full_replacement(self):
        for program in ({"kind": "fish"}, dict(self.program, pi_update_from_pin=True)):
            self.assertIsNone(worker.pi_restart_channel(program))
        with patch.object(worker, "pi_restart_channel", return_value=None):
            self.assertFalse(worker.restart_pi_in_supervisor(self.program, 100))

    def test_tmux_fast_path_does_not_respawn_or_change_pane_options(self):
        plan = dict(server={}, pane_id="%1", root={"pid": 100}, program=self.program)
        with patch.object(worker, "restart_pi_in_supervisor", return_value=True) as restart, \
                patch.object(worker, "run_tmux", side_effect=AssertionError("touched the pane")):
            worker.restart_pane(plan)
        restart.assert_called_once_with(self.program, 100)

    def test_native_fast_path_does_not_prepare_or_commit_a_terminal_replacement(self):
        plan = dict(kind="terminal_program", binding={}, root={"pid": 100}, program=self.program, input={})
        system = MagicMock()
        with patch.object(worker, "inspect", return_value={"plans": {"program": plan}}), \
                patch.object(worker, "restart_pi_in_supervisor", return_value=True):
            self.assertTrue(worker.execute_locked(plan, system, Path("/unused"))["ok"])
        system.prepare.assert_not_called()
        system.tab.assert_not_called()

    def test_supervisor_content_digest_and_changes_since_start(self):
        with tempfile.TemporaryDirectory() as root:
            source = Path(root) / "supervisor.py"
            source.write_bytes(b"# fixture\n")
            # A profile descriptor is intentionally reselected by the supervisor.
            profile = Path(root) / "profile.json"
            environment = f"QWEN_PI_BUILD_PROFILE_FILES={json.dumps([str(source), str(profile)])}\0".encode()
            start = int(worker.time.clock_gettime(worker.time.CLOCK_BOOTTIME) * os.sysconf("SC_CLK_TCK")) + 100
            program = dict(self.program, launcher=dict(pid=200, start=start))
            read = worker.read_limited
            with patch.object(worker, "read_limited", side_effect=lambda path, limit: environment if str(path).startswith("/proc/") else read(path, limit)):
                digest, _ = worker.pi_supervisor_fingerprint(program)
                expected = hashlib.sha256(os.fsencode(source) + b"\0" + hashlib.sha256(source.read_bytes()).digest()).hexdigest()
                self.assertEqual(digest, expected)
                program["launcher"]["start"] = 1
                with self.assertRaisesRegex(worker.Refused, "full replacement required"):
                    worker.pi_supervisor_fingerprint(program)

    def test_desktop_selection_remaps_old_release_roots_and_keeps_user_extensions(self):
        with tempfile.TemporaryDirectory() as directory:
            runtime = Path(directory)
            desktop = runtime / "install/desktop"
            old, selected = (desktop / "releases" / (name * 64) for name in ("a", "b"))
            selected.mkdir(parents=True)
            member = "extension.mjs"
            extension = selected / member
            extension.write_text("// selected installed extension\n")
            descriptor = selected / "profile.json"
            descriptor.write_text(json.dumps(dict(schema="coherence.pi.desktop-profile.v1", files={member: []})))
            descriptor.chmod(0o600)
            (desktop / "current").symlink_to(selected)
            external = runtime / "user.mjs"
            external.write_text("// user extension\n")
            alias = runtime / "user-link.mjs"
            alias.symlink_to(external)
            roots = [str(old / member), str(alias)]
            record = {"running": {"extensions": roots}}
            environment = [f"QWEN_PI_STAGED_ROOT={runtime}".encode()]
            result = worker.pi_desktop_selection(record, environment)
            self.assertEqual(result["extensions"], [str(extension), str(alias)])
            self.assertEqual(result["files"], [worker.file_identity(extension), worker.file_identity(alias)])
            self.assertEqual(record["running"]["extensions"], roots)
            del_record = {"running": {"extensions": [str(old / "missing.mjs")]}}
            with self.assertRaisesRegex(worker.Refused, "missing a required extension"):
                worker.pi_desktop_selection(del_record, environment)
            external.chmod(0o666)
            with self.assertRaisesRegex(worker.Refused, "extension is unsafe"):
                worker.pi_desktop_selection(record, environment)

    def check_loaded_selection(self, mutate=None):
        selection = dict(profile="/fixture/selected-profile", manifest=[1, 2],
                         extensions=["/fixture/selected-profile/a.mjs", "/fixture/user.mjs"], files=[[3], [4]])
        build = dict(entry="/fixture/cli.js", manifest=[1], latest=["sdk", "old-roots-plus-current-profile"],
                     desktop_selection=selection)
        program = dict(kind="pi", installed=[1], cwd="/fixture", argv=["pi"], session_id="same-chat", session_inode=[2],
                       entry_point=build["entry"], installed_entry=[3], installed_launcher=[4], pi_build=build)
        observed = dict(manifest=[1], running_entry=build["entry"], current=True, desktop_selection=copy.deepcopy(selection),
                        running_extensions=list(selection["extensions"]), running=["sdk", "new-root-context"],
                        latest=["sdk", "new-root-context"])
        if mutate:
            mutate(observed)
        active = dict(executable="/fixture/pi", image=[1], cwd=program["cwd"], foreground=100)
        with patch.object(worker, "process", return_value=active), \
                patch.object(worker, "foreground", return_value=(active, active)), \
                patch.object(worker, "pi_plan", return_value=dict(program, pi_build=observed)):
            worker.check_program(program, 100)

    def test_current_selected_profile_is_accepted_across_process_specific_fingerprints(self):
        self.check_loaded_selection()

    def test_selected_profile_verification_still_rejects_wrong_code_or_extension_selection(self):
        mutations = [
            lambda row: row.update(running=["wrong-sdk", "new-root-context"]),
            lambda row: row.update(running_extensions=row["running_extensions"][:-1]),
            lambda row: row.update(running_extensions=list(reversed(row["running_extensions"]))),
            lambda row: row.update(current=False),
            lambda row: row["desktop_selection"].update(manifest=[999]),
            lambda row: row["desktop_selection"].update(files=[[999], [4]]),
            lambda row: row.update(latest=["sdk", "changed-again"]),
        ]
        for mutate in mutations:
            with self.subTest(mutate=mutate), self.assertRaisesRegex(worker.Refused, "selected installed runtime and extensions"):
                self.check_loaded_selection(mutate)


if __name__ == "__main__":
    unittest.main()
