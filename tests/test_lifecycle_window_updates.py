"""Latest-build selection and tmux reconnection, using disposable files/processes."""
import copy
import fcntl
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import termios
import time
import unittest
from unittest.mock import Mock, patch

from test_lifecycle_windows import worker, window


class OpsecApplicationUpdate(unittest.TestCase):
    def test_only_the_verified_outdated_guest_client_makes_a_restart_plan(self):
        binding = dict(input_enabled=True, child_pid=123, foreground_pgid=123)
        target = dict(pid=123, start_ticks=456, application='opsec-pi')
        viewer = dict(process=dict(pid=123, start=456), argv=['python3', '-I', '/repo/vm/client.py'],
                      workspace='/workspace/task')
        status = dict(running='a' * 20, latest='b' * 20, session='c' * 64)
        with patch.object(worker, 'opsec_viewer_process', return_value=viewer), \
                patch.object(worker, 'opsec_update_call', return_value=status) as probe:
            prepared = worker.inspect_opsec_update(dict(title='Pi'), binding, target, {})
            self.assertEqual(prepared['actions'][0]['program']['identity'], target)
            self.assertEqual(prepared['plans']['program']['guest'], status)
            probe.return_value = dict(status, latest=status['running'])
            self.assertEqual(worker.inspect_opsec_update(dict(title='Pi'), binding, target, {})['plans'], {})
            probe.return_value = dict(status, session=None)
            self.assertEqual(worker.inspect_opsec_update(dict(title='Pi'), binding, target, {})['plans'], {})
            probe.reset_mock()
            self.assertEqual(worker.inspect_opsec_update(dict(title='Pi'), binding, dict(target, start_ticks=1), {})['plans'], {})
            probe.assert_not_called()

    def test_execution_revalidates_the_viewer_before_requesting_a_guest_restart(self):
        plan = dict(kind='opsec_program', binding={}, viewer={'pid': 123}, guest={'session': 'chat'}, input={})
        with patch.object(worker, 'inspect', return_value={'plans': {'program': plan}}), \
                patch.object(worker, 'opsec_viewer_process', return_value=plan['viewer']) as inspect_viewer, \
                patch.object(worker, 'opsec_update_call', Mock()) as update:
            self.assertTrue(worker.execute_locked(plan, None, None)['ok'])
            update.assert_called_once_with(plan['viewer'], plan['guest'])
            inspect_viewer.return_value = None
            rejected = worker.execute_locked(plan, None, None)
            self.assertFalse(rejected['ok'])
            self.assertIn('viewer changed', rejected['message'])
            self.assertEqual(update.call_count, 1)


class InstalledImages(unittest.TestCase):
    def test_named_program_titles_ignore_previous_captions_in_every_path(self):
        title = worker._startup["startup_title"]
        for kind in ("agy", "htop", "nvtop"):
            for hint in (None, "", "Terminal", "outdated tab title", "unsafe\x07title"):
                self.assertEqual(worker.title_hint(kind, hint), "")
                self.assertEqual(title(kind, hint, "/home/fixture/watch stats", "/home/fixture"),
                                 f"{kind} ~/watch stats")
            self.assertEqual(title(kind, None, "/unsafe\x1b/path", "/home/fixture"), kind)
        self.assertEqual(worker.title_hint("codex", "Existing conversation"), "Existing conversation")
        self.assertEqual(worker.title_hint("codex", " - T\u0336erminal "), "")

    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="window-installed-images-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.job = window.WindowUpdate({}, object(), self.root)
        self.addCleanup(lambda: [os.close(descriptor) for descriptor in self.job.descriptors])

    def executable(self, name):
        path = self.root / name
        shutil.copyfile("/bin/true", path)
        path.chmod(0o700)
        return str(path)

    def test_opsec_viewer_is_staged_without_relaunching_the_remote_application(self):
        process = {"pid": 123, "cwd": str(self.root)}
        viewer = dict(kind="opsec-viewer", process=process, argv=["/usr/bin/python3", "-I", "/fixture/client.py"],
                      workspace="/workspace/project", script=[1], token=None)
        guest = dict(boot="boot", session="$0", pane="%0", server="123", start="1", created="2",
                     pane_pid="124", pane_start="3")
        record = dict(child_pid=123, foreground_pgid=123, active=True, tab_uuid="old")
        with patch.object(window, "opsec_viewer_process", return_value=viewer), \
                patch.object(window, "opsec_identity", return_value=guest), \
                patch.object(worker, "foreground", side_effect=AssertionError("Used the native application restart")):
            self.job.tabs = self.job.capture_tabs(dict(records=[record]))
        tab, = self.job.tabs
        self.assertTrue(window.preserves_program(tab))
        with patch.object(worker, "stop_program", side_effect=AssertionError("Stopped a viewer before handover")):
            self.job.stop_tab(tab)
        command, = self.job.stage_tabs()
        self.assertEqual(command["argv"][:-2], [*viewer["argv"], "pi-viewer-attach", viewer["workspace"]])
        token = self.job.opsec_viewers["old"]
        self.assertEqual(command["argv"][-1], token)
        replacement = dict(viewer, token=token)
        with patch.object(worker, "process", return_value=dict(foreground=456)), \
                patch.object(window, "opsec_viewer_process", return_value=replacement), \
                patch.object(window, "opsec_identity", return_value=guest):
            self.job.verify_opsec_replacement(tab, dict(child_pid=456))
        for actual, identity in ((dict(replacement, token="unrelated"), guest),
                                 (replacement, dict(guest, pane_pid="500"))):
            with patch.object(worker, "process", return_value=dict(foreground=456)), \
                    patch.object(window, "opsec_viewer_process", return_value=actual), \
                    patch.object(window, "opsec_identity", return_value=identity), \
                    patch.object(window.time, "monotonic", side_effect=[0, 9]):
                with self.assertRaisesRegex(worker.Refused, "exact Opsec Pi guest session"):
                    self.job.verify_opsec_replacement(tab, dict(child_pid=456))

    def test_latest_native_images_are_pinned_for_fish_codex_and_tmux(self):
        for name in ("fish", "codex", "tmux"):
            with self.subTest(name=name):
                source = self.executable(name)
                with patch.object(worker, "latest_binary", return_value=source) as latest:
                    target, pinned = self.job.latest_image(name)
                latest.assert_called_once_with(name)
                self.assertEqual(target, dict(name=name, source=source, image=worker.file_identity(source)))
                self.assertEqual(worker.file_identity(pinned), target["image"])
                self.assertEqual(subprocess.run([name], executable=pinned, timeout=3).returncode, 0)

    def test_replaced_target_is_refused_even_though_its_pinned_image_survives(self):
        source = self.executable("fish")
        with patch.object(worker, "latest_binary", return_value=source):
            target, pinned = self.job.latest_image("fish")
            Path(source).unlink()
            self.executable("fish")
            with self.assertRaisesRegex(worker.Refused, "application changed after preview"):
                self.job.require_target(target)
        self.assertEqual(worker.file_identity(pinned), target["image"])

    def test_republished_launch_path_is_not_silently_adopted(self):
        first, second = self.executable("fish"), self.executable("other-fish")
        with patch.object(worker, "latest_binary", return_value=first) as latest:
            target, _ = self.job.latest_image("fish")
            latest.return_value = second
            with self.assertRaisesRegex(worker.Refused, "application changed after preview"):
                self.job.require_target(target)

    def test_revalidation_checks_the_selected_build_before_touching_the_original(self):
        source = self.executable("fish")
        with patch.object(worker, "latest_binary", return_value=source):
            target, _ = self.job.latest_image("fish")
            self.job.tabs = [dict(application_target=target)]
            Path(source).unlink()
            self.executable("fish")
            with patch.object(self.job, "remote", return_value={}) as remote, \
                    patch.object(worker, "same_process", side_effect=AssertionError("Continued after a changed build")):
                with self.assertRaisesRegex(worker.Refused, "application changed after preview"):
                    self.job.revalidate()
            remote.assert_called_once_with("Preflight")

    def test_missing_target_never_falls_back_to_the_old_application(self):
        with patch.object(worker, "latest_binary", side_effect=worker.Refused("No installed fish executable")), \
                patch.object(self.job, "pin", side_effect=AssertionError("Retried the old executable")):
            with self.assertRaisesRegex(worker.Refused, "No installed fish"):
                self.job.latest_image("fish")

    def test_preview_binds_the_selected_application_image_and_path(self):
        source = self.executable("fish")
        target = dict(name="fish", source=source, image=worker.file_identity(source))
        tab = dict(program=dict(kind="fish", argv=["/proc/100/fd/4"], installed=target["image"]),
                   record={}, active=True, cwd=str(self.root), application_target=target)
        before = window.scope_fingerprint([tab])
        for key, value in (("source", "/another/fish"), ("image", [9, 8, 7, 6])):
            changed = copy.deepcopy(tab)
            changed["application_target"][key] = value
            self.assertNotEqual(before, window.scope_fingerprint([changed]))
        changed = copy.deepcopy(tab)
        changed["program"]["argv"][0] = "/proc/200/fd/8"
        self.assertEqual(before, window.scope_fingerprint([changed]))

    def test_tmux_verification_rejects_a_client_using_the_old_image(self):
        self.job.tabs = [dict(program=dict(kind="tmux", installed=[1, 2, 3, 4]))]
        with patch.object(self.job, "remote", return_value=dict(records=[dict(child_pid=123)])), \
                patch.object(worker, "process", return_value=dict(pid=123, foreground=123)), \
                patch.object(worker, "foreground", return_value=({}, dict(image=[5, 6, 7, 8]))), \
                patch.object(self.job, "verify_tmux", side_effect=AssertionError("Accepted the old client")):
            with self.assertRaisesRegex(worker.Refused, "not running the selected installed build"):
                self.job.verify_replacement()

    def test_unverified_pi_refuses_without_using_the_generic_executable_lookup(self):
        active = dict(executable="/fixture/node", arguments=["pi"])
        with patch.object(worker, "foreground", return_value=({}, active)), \
                patch.object(self.job, "pin", return_value="/fixture/node"), \
                patch.object(self.job, "latest_image", side_effect=AssertionError("Looked up an unrelated pi executable")), \
                patch.object(worker, "program_plan", side_effect=worker.Refused("No exact Pi conversation")) as plan:
            with self.assertRaisesRegex(worker.Refused, "No exact Pi conversation"):
                self.job.capture_tabs(dict(records=[dict(child_pid=123, foreground_pgid=123, active=True)]))
            plan.assert_called_once_with(active, verify_pi_build=True)

    def test_window_pi_uses_the_shared_plan_and_revalidates_before_stopping(self):
        active = dict(pid=123, start=50, executable="/fixture/node", arguments=["pi"], image=[1], cwd=str(self.root))
        program = dict(kind="pi", process=active, installed=[2], argv=["/fixture/radiance", "--session", "exact"],
                       cwd=str(self.root), session_id="exact", pi_build=dict(latest=["runtime", "extensions"]))
        shell = dict(source="/fixture/fish", executable="/fixture/fish-pinned", argv0="fish", image=[3])
        record = dict(child_pid=123, foreground_pgid=123, active=True)
        changed = dict(program, pi_build=dict(latest=["runtime", "changed"]))
        with patch.object(worker, "foreground", return_value=(active, active)), \
                patch.object(worker, "program_plan", side_effect=[program, changed]), \
                patch.object(worker, "terminal_environment", return_value={}), \
                patch.object(worker, "same_process", return_value=True), \
                patch.object(self.job, "pin", return_value="/fixture/node-pinned"), \
                patch.object(self.job, "return_shell", return_value=shell), \
                patch.object(self.job, "remote", return_value={}), \
                patch.object(self.job, "latest_image", side_effect=AssertionError("Used native executable selection")), \
                patch.object(worker, "stop_program") as stop:
            self.job.tabs = self.job.capture_tabs(dict(records=[record]))
            tab, = self.job.tabs
            self.assertIs(tab["program"], program)
            self.assertNotIn("application_target", tab)
            self.assertEqual(tab["executable"], shell["executable"])
            self.assertIn("/fixture/radiance", tab["argv"][-1])
            with self.assertRaisesRegex(worker.Refused, "changed"):
                self.job.revalidate()
            stop.assert_not_called()


class TmuxWindowUpdates(unittest.TestCase):
    def private_server(self):
        import test_application_updates as applications
        server = applications.PrivateTmux()
        server.setUp()
        self.addCleanup(server.tearDown)
        return server

    def test_window_launches_latest_client_and_preserves_server_panes_and_client_flags(self):
        for read_only in (False, True):
            with self.subTest(read_only=read_only):
                fixture = self.private_server()
                old = fixture.root / "old/tmux"
                old.parent.mkdir()
                shutil.copyfile(fixture.binary, old)
                old.chmod(0o700)
                job = window.WindowUpdate({}, object(), fixture.root)
                try:
                    with fixture.client_tab(binary=str(old), read_only=read_only) as original:
                        server = fixture.server()
                        panes = fixture.tmux("list-panes", "-a", "-F", "#{pane_id}:#{pane_pid}")
                        original_record = original.terminals()[0]
                        job.tabs = job.capture_tabs(dict(records=[original_record]))
                        tab = job.tabs[0]
                        installed = worker.file_identity(fixture.binary)
                        self.assertEqual(tab["program"]["installed"], installed)
                        self.assertNotEqual(installed, worker.process(original.child.pid)["image"])
                        master, slave = os.openpty()
                        replacement = None
                        try:
                            environment = dict(os.environ, TERM="xterm-256color")
                            for key in ("TMUX", "TMUX_PANE"):
                                environment.pop(key, None)
                            def controlling_terminal():
                                os.setsid()
                                fcntl.ioctl(0, termios.TIOCSCTTY, 0)
                            program = dict(tab["program"], argv=list(tab["program"]["argv"]))
                            attach_index = program["argv"].index("if-shell")
                            program["argv"][attach_index:attach_index] = ["wait-for", "allow-attachment", ";"]
                            launch = worker.program_launch_command(program, return_shell=tab["return_shell"])
                            environment.update(TMUX_TMPDIR=str(fixture.root), HOME=str(fixture.root),
                                               XDG_CONFIG_HOME=str(fixture.root), XDG_DATA_HOME=str(fixture.root))
                            replacement = subprocess.Popen(launch["argv"], executable=launch["executable"],
                                cwd=tab["cwd"], env=environment, stdin=slave, stdout=slave, stderr=slave,
                                preexec_fn=controlling_terminal)
                            self.assertEqual(worker.process(replacement.pid)["image"], tab["return_shell"]["image"])
                            read_process = worker.process
                            client_pids = set()
                            def without_replacement_arguments(pid):
                                saved = read_process(pid)
                                if saved["parent"] == replacement.pid and saved["image"] == installed:
                                    client_pids.add(pid)
                                    saved["arguments"] = ["tmux"]
                                return saved
                            run_tmux = worker.run_tmux
                            saw_pending = False
                            def query(*args, **options):
                                nonlocal saw_pending
                                self.assertEqual(args[0]["socket"], server["socket"])
                                result = run_tmux(*args, **options)
                                if args[1] == "list-clients" and not saw_pending:
                                    self.assertTrue(client_pids.isdisjoint(int(row.split("\t")[0]) for row in result.splitlines()))
                                    saw_pending = True
                                    fixture.tmux("wait-for", "-S", "allow-attachment")
                                return result
                            with patch.object(job, "remote", return_value=dict(records=[dict(child_pid=replacement.pid)])), \
                                    patch.object(worker, "process", side_effect=without_replacement_arguments), \
                                    patch.object(worker, "run_tmux", side_effect=query):
                                job.verify_replacement()
                            self.assertTrue(saw_pending)
                            self.assertTrue(worker.same_process(server["process"]))
                            self.assertEqual(fixture.tmux("list-panes", "-a", "-F", "#{pane_id}:#{pane_pid}"), panes)
                            self.assertIsNone(original.child.poll(), "The old client exited before verification")
                            client_pid, = client_pids
                            connection = worker.client_connection(server, client_pid)
                            self.assertEqual(connection["read_only"], read_only)

                            fixture.tmux("new-session", "-d", "-s", "wrong", "/bin/sleep", "60")
                            fixture.tmux("switch-client", "-c", connection["tty"], "-t", "=wrong")
                            with patch.object(job, "remote", return_value=dict(records=[dict(child_pid=replacement.pid)])), \
                                    patch.object(worker, "run_tmux", wraps=worker.run_tmux) as query:
                                with self.assertRaisesRegex(worker.Refused, "exact existing server/session"):
                                    job.verify_replacement()
                            query.assert_called_once()
                            fixture.tmux("respawn-pane", "-k", "-t", "=wrong:", "fish", "--no-config", "-c", "exit")
                            marker = fixture.root / "returned-to-fish"
                            deadline = time.monotonic() + 5
                            while os.tcgetpgrp(master) != replacement.pid and time.monotonic() < deadline:
                                time.sleep(0.02)
                            self.assertEqual(os.tcgetpgrp(master), replacement.pid)
                            # Reply to terminal queries like XFCE; Fish can flush input
                            # typed before it has initialized its interactive reader.
                            os.set_blocking(master, False)
                            transcript = bytearray()
                            while not marker.exists() and time.monotonic() < deadline:
                                try:
                                    output = os.read(master, 65536)
                                    transcript.extend(output)
                                    if b"\x1b[c" in output or b"\x1b[0c" in output:
                                        os.write(master, b"\x1b[?1;2c")
                                    if b"\x1b[6n" in output:
                                        os.write(master, b"\x1b[1;1R")
                                except BlockingIOError:
                                    pass
                                os.write(master, f"echo $fish_pid > {marker}\n".encode())
                                time.sleep(0.1)
                            self.assertTrue(marker.exists(), repr(transcript[-600:]))
                            self.assertEqual(marker.read_text().strip(), str(replacement.pid))
                        finally:
                            if replacement is not None:
                                if replacement.poll() is None:
                                    replacement.kill()
                                replacement.wait(timeout=5)
                            os.close(master)
                            os.close(slave)
                finally:
                    for descriptor in job.descriptors:
                        os.close(descriptor)

    def test_incompatible_installed_client_is_refused_while_original_stays_attached(self):
        fixture = self.private_server()
        job = window.WindowUpdate({}, object(), fixture.root)
        run_tmux = worker.run_tmux
        def incompatible(server, *arguments, **options):
            if options.get("installed"):
                raise worker.Refused("Protocol version mismatch")
            return run_tmux(server, *arguments, **options)
        try:
            with fixture.client_tab() as original:
                with patch.object(worker, "run_tmux", side_effect=incompatible):
                    with self.assertRaisesRegex(worker.Refused, "Protocol version mismatch"):
                        job.capture_tabs(dict(records=original.terminals()))
                self.assertIsNone(original.child.poll())
                self.assertIn(str(original.child.pid), fixture.tmux("list-clients", "-F", "#{client_pid}").splitlines())
        finally:
            for descriptor in job.descriptors:
                os.close(descriptor)


if __name__ == "__main__":
    unittest.main()
