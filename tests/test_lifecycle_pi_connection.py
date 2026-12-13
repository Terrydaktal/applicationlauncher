"""Restart planning recognizes only Pi's owned offline connection supervisor."""

import copy
import fcntl
import json
import os
from pathlib import Path
import socket
import unittest
from unittest.mock import patch

import test_application_updates as updates

worker = updates.worker


class PiConnections(unittest.TestCase):
    session_id = updates.PiSessions.session_id
    setUp = updates.PiSessions.setUp
    publish = updates.PiSessions.publish
    fingerprint = updates.PiSessions.fingerprint

    def connection(self, *, connected=False):
        self.state_directory = self.home / "connection"
        self.state_directory.mkdir(mode=0o700)
        self.state_path = self.state_directory / "status.json"
        helper_file = self.script.with_name("pi-radiance-connection")
        helper_file.write_text("synthetic connection supervisor; never execute\n")
        helper_file.chmod(0o700)
        self.supervisor = dict(self.helper, start=43, executable="/usr/bin/python3",
                               image=worker.file_identity("/usr/bin/python3"),
                               arguments=["python3", str(helper_file), "--state", str(self.state_path),
                                          "--parent-pid", str(self.launcher["pid"]), "--launcher", str(self.script),
                                          "--remote", "lewis@ai", "--local-port", "8014"])
        self.processes[self.supervisor["pid"]] = self.supervisor
        self.receipt = {"schema": "coherence.pi.backend-connection.v1", "state": "offline", "local_port": 8014,
                        "supervisor_pid": self.supervisor["pid"], "supervisor_start_ticks": "43",
                        "updated_at_unix_ms": worker.time.time_ns() // 1_000_000, "stage": "Backend offline"}
        self.publish_connection()
        read = worker.read_limited
        replacement = patch.object(worker, "read_limited", side_effect=lambda path, limit=worker.LIMIT:
            f"QWEN_RADIANCE_CONNECTION_STATE={self.state_path}\0".encode()
            if path == f"/proc/{self.saved['pid']}/environ" else read(path, limit))
        replacement.start()
        self.addCleanup(replacement.stop)
        if connected:
            self.worker = dict(self.launcher, pid=203, start=44, parent=self.supervisor["pid"], group=203, tty=0,
                               arguments=["/usr/bin/bash", f"/proc/self/fd/{self.fd}", "--backend-connection",
                                          "--reuse-existing", "--no-install", "--remote", "lewis@ai", "--local-port", "8014"])
            self.tunnel = dict(self.helper, pid=204, start=45, parent=203, group=203, tty=0,
                               arguments=["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "-o",
                                          "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2", "-N", "-T", "-o",
                                          "ExitOnForwardFailure=yes", "-L", "127.0.0.1:8014:127.0.0.1:8080", "lewis@ai"])
            self.processes.update({203: self.worker, 204: self.tunnel})
            self.children.update({self.supervisor["pid"]: [203], 203: [204], 204: []})
            actual = f"/proc/{os.getpid()}/fd/{self.fd}"
            self.launcher_sources = {f"/proc/203/fd/{self.fd}": actual}
            original_open, original_readlink, original_identity = os.open, os.readlink, worker.file_identity
            for replacement in [
                    patch.object(worker.os, "open", side_effect=lambda path, *args, **kwargs:
                        original_open(self.launcher_sources.get(path, path), *args, **kwargs)),
                    patch.object(worker.os, "readlink", side_effect=lambda path, *args, **kwargs:
                        original_readlink(self.launcher_sources.get(path, path), *args, **kwargs)),
                    patch.object(worker, "file_identity", side_effect=lambda path:
                        original_identity(self.launcher_sources.get(path, path)))]:
                replacement.start()
                self.addCleanup(replacement.stop)
            self.receipt.update(state="ready", stage="Backend ready")
            self.publish_connection()

    def wrap_tunnel(self):
        self.wrapper = dict(self.worker, pid=205, start=46, parent=self.worker["pid"])
        self.processes[self.wrapper["pid"]] = self.wrapper
        self.tunnel["parent"] = self.wrapper["pid"]
        self.children[self.worker["pid"]] = [self.wrapper["pid"]]
        self.children[self.wrapper["pid"]] = [self.tunnel["pid"]]
        self.launcher_sources[f"/proc/{self.wrapper['pid']}/fd/{self.fd}"] = f"/proc/{os.getpid()}/fd/{self.fd}"

    def publish_connection(self):
        self.state_path.write_text(json.dumps(self.receipt))
        self.state_path.chmod(0o600)

    def test_offline_supervisor_allows_an_exact_session_plan_without_network(self):
        self.connection()
        with patch.object(worker.subprocess, "run", side_effect=AssertionError("Planning contacted a backend")):
            plan = worker.pi_plan(self.saved)
            worker.require_dedicated_tree(self.root, self.saved, plan)
        self.assertEqual(plan["helpers"], [self.supervisor])
        self.assertEqual(plan["connection_descendants"], [])
        self.assertEqual(plan["session_file"], str(self.session))
        self.assertEqual(plan["argv"][-2:], ["--session", str(self.session)])

    def test_owned_sealed_worker_and_exact_tunnel_are_nested_not_launcher_siblings(self):
        self.connection(connected=True)
        plan = worker.pi_plan(self.saved)
        worker.require_dedicated_tree(self.root, self.saved, plan)
        self.assertEqual(plan["helpers"], [self.supervisor])
        self.assertEqual(plan["connection_descendants"], [self.worker, self.tunnel])
        self.receipt.update(state="offline", stage="Backend offline")
        self.publish_connection()
        self.assertEqual(worker.signature(plan), worker.signature(worker.pi_plan(self.saved)))

    def test_context_window_option_preserves_the_exact_session_and_verified_tunnel(self):
        self.connection(connected=True)
        self.wrap_tunnel()
        self.supervisor["arguments"].extend(["--context-window", "327952"])
        plan = worker.pi_plan(self.saved)
        self.assertEqual(plan["session_file"], str(self.session))
        self.assertEqual(plan["connection_descendants"], [self.worker, self.wrapper, self.tunnel])
        self.supervisor["arguments"][-3] = "8015"
        with self.assertRaisesRegex(worker.Refused, "unrelated backend connection helper"):
            worker.pi_plan(self.saved)

    def test_only_one_positive_decimal_context_window_option_is_allowed(self):
        self.connection()
        original = self.supervisor["arguments"]
        for extra in (["--unknown", "327952"], ["--context-window"], ["--context-window", "0"],
                      ["--context-window", "-1"], ["--context-window", "327.5"],
                      ["--context-window", "\u0661"], ["--context-window", "1", "--context-window", "2"]):
            with self.subTest(extra=extra):
                self.supervisor["arguments"] = [*original, *extra]
                with self.assertRaisesRegex(worker.Refused, "unrelated backend connection helper"):
                    worker.pi_plan(self.saved)

    def test_receipt_refresh_and_worker_reconnection_do_not_change_the_session_preview(self):
        self.connection(connected=True)
        plan = worker.pi_plan(self.saved)
        self.receipt["updated_at_unix_ms"] += 1
        self.publish_connection()
        self.worker["start"] += 1
        self.tunnel["start"] += 1
        self.assertEqual(worker.signature(plan), worker.signature(worker.pi_plan(self.saved)))

    def test_backgrounded_ssh_function_wrapper_is_owned_without_changing_the_session_scope(self):
        self.connection(connected=True)
        direct = worker.pi_plan(self.saved)
        self.wrap_tunnel()
        with patch.object(worker.subprocess, "run", side_effect=AssertionError("Planning contacted a backend")):
            plan = worker.pi_plan(self.saved)
            worker.require_dedicated_tree(self.root, self.saved, plan)
        self.assertEqual(plan["helpers"], [self.supervisor])
        self.assertEqual(plan["connection_descendants"], [self.worker, self.wrapper, self.tunnel])
        self.assertEqual(plan["argv"][-2:], ["--session", str(self.session)])
        self.assertEqual(worker.signature(direct), worker.signature(plan))

    def test_ssh_wrapper_must_match_the_worker_image_arguments_parent_and_session(self):
        self.connection(connected=True)
        self.wrap_tunnel()
        for field, value in [("image", [0, 0, 0, 0]), ("executable", "/usr/bin/sleep"),
                             ("parent", 999), ("group", 999), ("tty", 1), ("cwd", str(self.home)),
                             ("arguments", [*self.worker["arguments"], "unrelated"])]:
            with self.subTest(field=field):
                before = self.wrapper[field]
                self.wrapper[field] = value
                with self.assertRaises(worker.Refused):
                    worker.pi_plan(self.saved)
                self.wrapper[field] = before

    def test_ssh_wrapper_requires_the_same_sealed_launcher_not_just_its_memfd_name(self):
        self.connection(connected=True)
        self.wrap_tunnel()
        for sealed in (False, True):
            with self.subTest(sealed=sealed):
                descriptor = os.memfd_create(worker.PI_LAUNCHER, os.MFD_ALLOW_SEALING)
                self.addCleanup(os.close, descriptor)
                os.write(descriptor, b"different launcher with the same name; never execute\n")
                if sealed:
                    fcntl.fcntl(descriptor, fcntl.F_ADD_SEALS,
                                fcntl.F_SEAL_WRITE | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SEAL)
                self.launcher_sources[f"/proc/{self.wrapper['pid']}/fd/{self.fd}"] = f"/proc/{os.getpid()}/fd/{descriptor}"
                with self.assertRaises(worker.Refused):
                    worker.pi_plan(self.saved)

    def test_wrapped_tunnel_does_not_allow_tools_sibling_jobs_or_more_shell_layers(self):
        self.connection(connected=True)
        self.wrap_tunnel()
        self.processes[999] = dict(self.saved, pid=999, executable="/usr/bin/sleep")
        for parent in (self.launcher["pid"], self.saved["pid"], self.supervisor["pid"],
                       self.worker["pid"], self.wrapper["pid"], self.tunnel["pid"]):
            with self.subTest(parent=parent):
                self.children[parent].append(999)
                with self.assertRaises(worker.Refused):
                    worker.pi_plan(self.saved)
                self.children[parent].remove(999)
        self.processes[999] = dict(self.wrapper, pid=999, parent=self.wrapper["pid"])
        self.children[self.wrapper["pid"]] = [999]
        self.children[999] = [self.tunnel["pid"]]
        self.tunnel["parent"] = 999
        with self.assertRaises(worker.Refused):
            worker.pi_plan(self.saved)

    def test_ssh_wrapper_and_leaf_are_revalidated_after_inspection(self):
        self.connection(connected=True)
        self.wrap_tunnel()
        for parent in (self.worker, self.wrapper, self.tunnel):
            with self.subTest(changed_children=parent["pid"]):
                calls = 0
                def changing_children(pid):
                    nonlocal calls
                    if pid == parent["pid"]:
                        calls += 1
                        if calls > 1:
                            return [*self.children[pid], 999]
                    return self.children.get(pid, [])
                with patch.object(worker, "children", side_effect=changing_children):
                    with self.assertRaisesRegex(worker.Refused, "changed during inspection"):
                        worker.pi_plan(self.saved)
        with patch.object(worker, "same_process", side_effect=lambda value: value["pid"] != self.wrapper["pid"]):
            with self.assertRaisesRegex(worker.Refused, "changed during inspection"):
                worker.pi_plan(self.saved)

    def test_stop_signals_only_pi_and_waits_for_the_verified_ssh_wrapper_to_exit(self):
        self.connection(connected=True)
        self.wrap_tunnel()
        plan = worker.pi_plan(self.saved)
        running = {value["pid"] for value in [self.saved, self.launcher, self.supervisor,
                                              self.worker, self.wrapper, self.tunnel]}
        def stop(fd, sig):
            self.assertEqual((fd, sig), (999, worker.signal.SIGTERM))
            running.intersection_update({self.wrapper["pid"]})
        with patch.object(worker.os, "pidfd_open", return_value=999) as opened, \
                patch.object(worker.os, "close"), \
                patch.object(worker, "same_process", side_effect=lambda value: value["pid"] in running), \
                patch.object(worker.signal, "pidfd_send_signal", side_effect=stop) as sent, \
                patch.object(worker.time, "sleep", side_effect=lambda delay: running.clear()) as slept:
            worker.stop_program(plan)
        opened.assert_called_once_with(self.saved["pid"])
        sent.assert_called_once_with(999, worker.signal.SIGTERM)
        slept.assert_called_once_with(0.05)

    def test_receipt_must_bind_the_live_supervisor_port_and_fresh_private_file(self):
        self.connection()
        for key, value in [("schema", "wrong"), ("supervisor_pid", 999), ("supervisor_start_ticks", "44"),
                           ("local_port", 8015), ("updated_at_unix_ms", 1), ("updated_at_unix_ms", None)]:
            with self.subTest(field=key, value=value):
                original = copy.deepcopy(self.receipt)
                self.receipt[key] = value
                self.publish_connection()
                with self.assertRaises(worker.Refused):
                    worker.pi_plan(self.saved)
                self.receipt = original
        self.publish_connection()
        for path, mode, reset in [(self.state_path, 0o644, 0o600), (self.state_directory, 0o755, 0o700)]:
            with self.subTest(path=path):
                path.chmod(mode)
                with self.assertRaises(worker.Refused):
                    worker.pi_plan(self.saved)
                path.chmod(reset)
        original = self.state_path.with_suffix(".original")
        self.state_path.rename(original)
        self.state_path.symlink_to(original)
        with self.assertRaises(OSError):
            worker.pi_plan(self.saved)

    def test_unrelated_children_and_changed_supervisor_worker_or_tunnel_are_refused(self):
        self.connection(connected=True)
        for parent in (self.launcher["pid"], self.saved["pid"], self.supervisor["pid"], 203, 204):
            with self.subTest(parent=parent):
                self.processes[999] = dict(self.saved, pid=999, executable="/usr/bin/sleep")
                self.children[parent].append(999)
                with self.assertRaises(worker.Refused):
                    worker.pi_plan(self.saved)
                self.children[parent].remove(999)
        for process, field, value in [(self.supervisor, "image", [0, 0, 0, 0]),
                                      (self.supervisor, "group", 999), (self.worker, "tty", 1),
                                      (self.worker, "group", 999), (self.worker, "arguments", ["bash", "/tmp/job"]),
                                      (self.tunnel, "arguments", ["ssh", "unrelated-host"])]:
            with self.subTest(pid=process["pid"], field=field):
                before = process[field]
                process[field] = value
                with self.assertRaises(worker.Refused):
                    worker.pi_plan(self.saved)
                process[field] = before
        self.supervisor["arguments"][-1] = "8015"
        with self.assertRaises(worker.Refused):
            worker.pi_plan(self.saved)

    def test_connection_receipt_is_revalidated_before_signalling_only_pi(self):
        self.connection(connected=True)
        plan = worker.pi_plan(self.saved)
        self.receipt["supervisor_start_ticks"] = "stale"
        self.publish_connection()
        with self.assertRaises(worker.Refused):
            worker.stop_program(plan)
        self.receipt["supervisor_start_ticks"] = "43"
        self.publish_connection()
        running = {value["pid"] for value in [self.saved, self.launcher, self.supervisor, self.worker, self.tunnel]}
        def stop(fd, sig):
            self.assertEqual((fd, sig), (999, worker.signal.SIGTERM))
            running.clear()
        with patch.object(worker.os, "pidfd_open", return_value=999) as opened, \
                patch.object(worker.os, "close"), \
                patch.object(worker, "same_process", side_effect=lambda value: value["pid"] in running), \
                patch.object(worker.signal, "pidfd_send_signal", side_effect=stop) as sent:
            worker.stop_program(plan)
        opened.assert_called_once_with(self.saved["pid"])
        sent.assert_called_once_with(999, worker.signal.SIGTERM)




class PythonPiConnections(unittest.TestCase):
    session_id = updates.PiSessions.session_id
    publish = updates.PiSessions.publish
    fingerprint = updates.PiSessions.fingerprint

    def setUp(self):
        updates.PiSessions.setUp(self)
        alias = self.home / "published-launcher"
        alias.symlink_to(self.script)
        self.launcher.update(executable="/usr/bin/python3", image=worker.file_identity("/usr/bin/python3"),
                             arguments=["python3", str(alias), "--reuse-existing", "--session", "last"])
        self.profile = [self.script, self.script.with_name("pi-radiance-launch-helper"),
                        self.script.with_name("pi_radiance_connection.py")]
        for file in self.profile[1:]:
            file.write_text("fixture; never execute\n")
        runtime = self.home / "run"
        self.runtime = runtime
        runtime.mkdir(mode=0o700)
        directory = runtime / "qwen-radiance-connection.fixture"
        directory.mkdir(mode=0o700)
        self.path = directory / "status.json"
        self.receipt = dict(schema="coherence.pi.backend-connection.v1", state="ready", local_port=8014,
                            supervisor_pid=self.launcher["pid"], supervisor_start_ticks=str(self.launcher["start"]))
        self.publish_receipt()
        self.environment = b"\0".join([
            f"QWEN_RADIANCE_CONNECTION_STATE={self.path}".encode(),
            f"QWEN_PI_BUILD_PROFILE_FILES={json.dumps(list(map(str, self.profile)))}".encode(),
        ])
        lease_directory = self.activity_root / "port-locks"
        lease_directory.mkdir(mode=0o700)
        self.lease = os.open(lease_directory / "8014.lock", os.O_RDWR | os.O_CREAT, 0o600)
        self.addCleanup(os.close, self.lease)
        fcntl.flock(self.lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.helper.update(group=self.helper["pid"], tty=0, image=worker.file_identity("/usr/bin/ssh"),
                           arguments=["ssh", "-N", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5",
                                      "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2",
                                      "-o", "ExitOnForwardFailure=yes", "-o", "ControlPath=none",
                                      "-o", "ControlMaster=no", "-o", "ForkAfterAuthentication=no",
                                      "-L", "127.0.0.1:8014:127.0.0.1:8080", "--", "lewis@ai"])
        read = worker.read_limited
        self.enterContext(patch.object(worker, "read_limited", side_effect=lambda path, limit=worker.LIMIT:
            self.environment if path == f"/proc/{self.saved['pid']}/environ" else read(path, limit)))
        self.enterContext(patch.dict(worker.os.environ, XDG_RUNTIME_DIR=str(runtime)))

    def publish_receipt(self):
        self.receipt["updated_at_unix_ms"] = worker.time.time_ns() // 1_000_000
        self.path.write_text(json.dumps(self.receipt))
        self.path.chmod(0o600)

    def test_exact_session_and_verified_direct_tunnel_are_planned_without_network(self):
        with patch.object(worker.subprocess, "run", side_effect=AssertionError("Preview contacted a backend")):
            plan = worker.pi_plan(self.saved)
            worker.require_dedicated_tree(self.root, self.saved, plan)
        self.assertEqual(plan["helpers"], [self.helper])
        self.assertEqual(plan["argv"][-2:], ["--session", str(self.session)])
        self.assertEqual(plan["launcher_profile"], [worker.file_identity(path) for path in self.profile])
        self.assertEqual(plan["connection"]["local_port"], 8014)

    def test_offline_restore_requires_identity_but_not_backend_readiness(self):
        self.receipt["state"] = "offline"
        self.publish_receipt()
        self.children[self.launcher["pid"]] = [self.saved["pid"]]
        plan = worker.pi_plan(self.saved)
        self.assertEqual(plan["helpers"], [])
        self.receipt["state"] = "checking"
        self.publish_receipt()
        self.assertEqual(worker.pi_plan(self.saved, require_idle=False)["session_id"], self.session_id)
        with self.assertRaisesRegex(worker.Refused, "busy or has unrelated jobs"):
            worker.pi_plan(self.saved)

    def test_settled_offline_native_profile_does_not_require_a_tunnel_heartbeat(self):
        self.children[self.launcher["pid"]] = [self.saved["pid"]]
        self.receipt.update(state="offline", updated_at_unix_ms=worker.time.time_ns() // 1_000_000 - 60_000)
        self.path.write_text(json.dumps(self.receipt))
        self.assertEqual(worker.pi_plan(self.saved)["helpers"], [])
        self.children[self.launcher["pid"]].append(self.helper["pid"])
        with self.assertRaisesRegex(worker.Refused, "busy or has unrelated jobs"):
            worker.pi_plan(self.saved)
        self.receipt["state"] = "ready"
        self.path.write_text(json.dumps(self.receipt))
        with self.assertRaisesRegex(worker.Refused, "does not match its live supervisor"):
            worker.pi_plan(self.saved)

    def test_program_update_uses_the_configured_desktop_profile_and_build_receipt(self):
        runtime = self.home / "radiance"
        client = self.home / "client"
        desktop = runtime / "install/desktop"
        release = desktop / "releases/fixture"
        release.mkdir(parents=True)
        (desktop / "current").symlink_to(release)
        current = desktop / "current/profile.json"
        current.write_text(json.dumps(dict(schema="coherence.pi.desktop-profile.v1")))
        current.chmod(0o600)
        config_home = self.home / ".config"
        config = config_home / "qwen-r9700/pi-radiance/client.json"
        config.parent.mkdir(parents=True)
        config.write_text(json.dumps(dict(runtimeRoot=str(runtime), clientRoot=str(client))))
        config.chmod(0o600)
        (client / "scripts").mkdir(parents=True)
        tail = [client / "scripts/pi_client_restart.py",
                *(self.home / name for name in ("pi-session-launch-model.mjs", "pi_runtime_preload.py",
                                                "pi-restart-preload.mjs"))]
        for file in tail:
            file.write_text("fixture; never execute\n")
        staged_link = runtime / "bin/pi"
        expected_profile = [self.script, current, *self.profile[1:], *tail]
        entry = str(runtime / "install/dist/bundle/cli.js")
        Path(entry).parent.mkdir(parents=True)
        Path(entry).write_text("fixture; never execute\n")
        saved_env = self.environment.split(b"\0")[0]

        def write_profile(paths, *, native=False):
            self.environment = b"\0".join([
                saved_env,
                f"QWEN_PI_STAGED_ROOT={runtime}".encode(),
                f"COHERENCE_PI_CLIENT_ROOT={client}".encode(),
                f"QWEN_PI_LATEST_LAUNCHER={staged_link}".encode(),
                f"QWEN_PI_BUILD_PROFILE_FILES={json.dumps(list(map(str, paths)))}".encode(),
                *([f"QWEN_PI_NATIVE_CONNECTION_SOCKET={self.runtime / 'native.sock'}".encode()] if native else []),
            ])

        write_profile(expected_profile)
        with patch.dict(os.environ, XDG_CONFIG_HOME=str(config_home)), \
                patch.object(worker, "pi_restart_build", return_value={"entry": entry}) as build:
            plan = worker.program_plan(self.saved)
            build.assert_called_once_with(self.saved)
            self.assertEqual(plan["entry_point"], entry)
            self.assertEqual(plan["launcher_profile"], [worker.file_identity(path) for path in expected_profile])
            write_profile([*expected_profile[:-1], self.entry])
            with self.assertRaisesRegex(worker.Refused, "startup profile does not match"):
                worker.program_plan(self.saved)
            scripts = self.home / "supervisor/scripts"
            scripts.mkdir(parents=True)
            source = scripts / self.script.name
            managed = [scripts / "pi-qwen4-radiance", scripts / "pi_model_backend.py",
                       scripts.parent / "integrations/pi/backend-lifecycle.json"]
            managed[-1].parent.mkdir(parents=True, exist_ok=True)
            native_helper = scripts / "pi_native_connection.py"
            supervisor_tail = [scripts / file.name for file in self.profile[1:]]
            native_tail = [tail[0], *(scripts / file.name for file in tail[1:])]
            for file in [source, *managed, *supervisor_tail, native_helper, *native_tail[1:]]:
                file.write_text("fixture; never execute\n")
            native_profile = [source, current, *managed, *supervisor_tail, native_helper, *native_tail]
            write_profile(native_profile, native=True)
            plan = worker.pi_python_profile(source, self.environment.split(b"\0"))
            self.assertEqual(plan["launcher_profile"], [worker.file_identity(path) for path in native_profile])
            self.assertEqual(plan["managed_connector"], str(managed[0]))
            write_profile(native_profile, native=False)
            with self.assertRaisesRegex(worker.Refused, "startup profile does not match"):
                worker.pi_python_profile(source, self.environment.split(b"\0"))
            write_profile(native_profile, native=True)
            native_helper.chmod(0o622)
            with self.assertRaisesRegex(worker.Refused, "component is unsafe"):
                worker.pi_python_profile(source, self.environment.split(b"\0"))

    def retained_build(self):
        runtime = self.home / "radiance"
        client = self.home / "client"
        desktop = runtime / "install/desktop"
        profile = desktop / "releases" / ("a" * 64)
        extension = profile / "integrations/pi" / "extension.mjs"
        extension.parent.mkdir(parents=True)
        extension.write_text("// retained extension")
        external = self.home / "user-extension.mjs"
        external.write_text("// retained user tool")
        descriptor = profile / "profile.json"
        descriptor.write_text(json.dumps(dict(schema="coherence.pi.desktop-profile.v1")))
        descriptor.chmod(0o600)
        newest = desktop / "releases" / ("b" * 64)
        newest.mkdir()
        (desktop / "current").symlink_to(newest)
        (newest / "profile.json").write_text("{}")
        config_home = self.home / ".config"
        config = config_home / "qwen-r9700/pi-radiance/client.json"
        config.parent.mkdir(parents=True)
        config.write_text(json.dumps(dict(runtimeRoot=str(self.home / "different"), clientRoot=str(client))))
        config.chmod(0o600)
        relative = "dist/bundle/cli.js"
        original = runtime / "install/1.8.0/node_modules" / worker.PI_PACKAGE
        archive = runtime / "install/.pi-1.8.0.source.fixture/node_modules" / worker.PI_PACKAGE
        for package, fingerprint in [(original, "d" * 64), (archive, "c" * 64)]:
            entry = package / relative
            entry.parent.mkdir(parents=True)
            entry.write_text("// SDK fixture")
            (package / "coherence-build.json").write_text(json.dumps(dict(
                schema="coherence.pi.installed-build.v1", package=worker.PI_PACKAGE, entry_point=relative,
                sdk_fingerprint=fingerprint, patches_verified=True)))
        receipt_directory = self.runtime / "pi/processes"
        receipt_directory.mkdir(parents=True, mode=0o700)
        receipt_directory.parent.chmod(0o700)
        receipt = receipt_directory / f"{self.saved['pid']}-{self.saved['start']}.json"
        self.build_receipt = dict(
            schema="coherence.pi.process-build.v1", package=worker.PI_PACKAGE, uid=os.getuid(),
            pid=self.saved["pid"], start_ticks=str(self.saved["start"]), entry_point=str(original / relative),
            package_manifest=str(original / "package.json"),
            running=dict(sdk_fingerprint="c" * 64, extensions_fingerprint="e" * 64,
                         extensions=list(map(str, (extension, external)))))
        receipt.write_text(json.dumps(self.build_receipt))
        receipt.chmod(0o600)
        self.build_receipt_path = receipt
        (client / "scripts").mkdir(parents=True)
        tail = [client / "scripts/pi_client_restart.py",
                *(self.home / name for name in ("pi-session-launch-model.mjs", "pi_runtime_preload.py",
                                                "pi-restart-preload.mjs"))]
        for file in tail:
            file.write_text("fixture; never execute")
        recorded = [self.script, desktop / "current/profile.json", *self.profile[1:], *tail]
        self.environment = b"\0".join([
            self.environment.split(b"\0")[0],
            f"QWEN_PI_STAGED_ROOT={runtime}".encode(),
            f"COHERENCE_PI_CLIENT_ROOT={client}".encode(),
            f"QWEN_PI_LATEST_LAUNCHER={runtime / 'bin/pi'}".encode(),
            f"QWEN_PI_BUILD_PROFILE_FILES={json.dumps(list(map(str, recorded)))}".encode(),
        ])
        self.enterContext(patch.dict(os.environ, XDG_CONFIG_HOME=str(config_home)))
        return profile, archive / relative

    def test_tmux_server_preview_pins_original_pi_despite_different_default(self):
        profile, archived_entry = self.retained_build()
        server = dict(process=dict(pid=500, start=789), socket="/fixture/tmux.sock", binary="/fixture/tmux")
        responses = {"list-sessions": "$1\tgirls\t1\t\t@1\n",
                     "list-windows": "$1\t@1\t0\tbash\tlayout\t80\t24\t0\n",
                     "list-panes": "@1\t%3\t0\t1\n", "list-clients": "",
                     "display-message": "%3\t100\t0\n", "show-options": "off\n", "show-environment": ""}
        with patch.object(worker, "run_tmux", side_effect=lambda server, command, *args:
                          "window-size* latest\n" if args[:1] == ("-Aw",) else responses[command]), \
                patch.object(worker.subprocess, "run", side_effect=AssertionError("Preview started a process")):
            planned = worker.server_plan(server, [])["programs"]["%3"]["program"]
        pin = planned["pi_restore_pin"]
        self.assertEqual(pin["profile"], str(profile))
        self.assertEqual(pin["entry"], str(archived_entry))
        self.assertEqual(pin["extensions"], self.build_receipt["running"]["extensions"])
        self.assertEqual(planned["argv"][-2:], ["--session", str(self.session)])
        self.assertIn("--pinned-sdk-fingerprint", planned["argv"])
        self.assertEqual(planned["argv"][planned["argv"].index("--local-port") + 1], "8014")

    def test_tmux_restore_preflights_pinned_artifacts_and_checks_loaded_extensions(self):
        _, archived_entry = self.retained_build()
        planned = worker.pi_plan(self.saved, preserve_build=True)
        with patch.object(worker.subprocess, "run",
                          return_value=worker.subprocess.CompletedProcess([], 2, stderr="artifact changed")) as check:
            with self.assertRaisesRegex(worker.Refused, "artifact changed"):
                worker.prepare_program_launch(planned, [])
        self.assertEqual(check.call_args.args[0][-1], "--check-pinned-client")
        self.assertIn(str(archived_entry), check.call_args.args[0])
        # The new process can report a different composite extension hash
        # because the supervisor metadata changed; its loaded roots must agree.
        self.launcher["arguments"] = ["python3", *planned["argv"]]
        pin = planned["pi_restore_pin"]
        self.build_receipt["entry_point"] = str(archived_entry)
        self.build_receipt["package_manifest"] = str(archived_entry.parents[2] / "package.json")
        self.build_receipt["running"]["extensions_fingerprint"] = "f" * 64
        self.build_receipt_path.write_text(json.dumps(self.build_receipt))
        worker.check_program(planned, self.root["pid"])
        self.build_receipt["running"]["extensions"].pop()
        self.build_receipt_path.write_text(json.dumps(self.build_receipt))
        with self.assertRaisesRegex(worker.Refused, "has not (opened|loaded)"):
            worker.check_program(planned, self.root["pid"])

    def test_explicit_pi_update_from_a_pinned_pane_selects_the_current_install(self):
        _, archived_entry = self.retained_build()
        pinned = worker.pi_plan(self.saved, preserve_build=True)
        self.launcher["arguments"] = ["python3", *pinned["argv"]]
        current = self.home / "current-pi.js"
        current.write_text("// newly selected Pi SDK")
        with patch.object(worker, "pi_restart_build", return_value={"entry": str(current)}):
            update = worker.pi_plan(self.saved)
        self.assertEqual(pinned["entry_point"], str(archived_entry))
        self.assertEqual(update["entry_point"], str(current))
        self.assertTrue(update["pi_update_from_pin"])
        self.assertNotIn("pi_restore_pin", update)
        self.assertFalse(worker.PI_PIN_OPTIONS.intersection(update["argv"]))

    def test_unrelated_python_profile_receipt_and_unlocked_lease_are_refused(self):
        original = self.launcher["arguments"][1]
        self.launcher["arguments"][1] = str(self.profile[1])
        with self.assertRaisesRegex(worker.Refused, "not the installed Radiance launcher"):
            worker.pi_plan(self.saved)
        self.launcher["arguments"][1] = original
        original = self.environment
        self.environment += b"\0QWEN_PI_BUILD_PROFILE_FILES=[]"
        with self.assertRaisesRegex(worker.Refused, "ambiguous QWEN_PI_BUILD_PROFILE_FILES"):
            worker.pi_plan(self.saved)
        self.environment = original
        self.receipt["supervisor_start_ticks"] = "stale"
        self.publish_receipt()
        with self.assertRaisesRegex(worker.Refused, "does not match its live supervisor"):
            worker.pi_plan(self.saved)
        self.receipt["supervisor_start_ticks"] = str(self.launcher["start"])
        self.publish_receipt()
        fcntl.flock(self.lease, fcntl.LOCK_UN)
        with self.assertRaisesRegex(worker.Refused, "does not hold its recorded port lease"):
            worker.pi_plan(self.saved)

    def test_changed_direct_tunnel_or_launch_profile_prevents_interruption(self):
        plan = worker.pi_plan(self.saved)
        self.helper["arguments"][-3] = "127.0.0.1:8014:127.0.0.1:9999"
        with self.assertRaisesRegex(worker.Refused, "unrelated or busy SSH worker"):
            worker.pi_plan(self.saved)
        self.helper["arguments"][-3] = "127.0.0.1:8014:127.0.0.1:8080"
        self.profile[1].write_text("changed test component; never execute\n")
        with patch.object(worker.signal, "pidfd_send_signal") as sent, \
                self.assertRaisesRegex(worker.Refused, "session, installed application or launcher changed"):
            worker.stop_program(plan)
        sent.assert_not_called()


class NativePiConnection(unittest.TestCase):
    setUp = PythonPiConnections.setUp
    publish_receipt = PythonPiConnections.publish_receipt
    session_id = updates.PiSessions.session_id
    publish = updates.PiSessions.publish
    fingerprint = updates.PiSessions.fingerprint

    def connection(self):
        connector = self.script.with_name("pi-qwen4-radiance")
        connector.write_text("fixture; never execute\n")
        state = self.runtime / f"pi-qwen4-radiance-{os.getuid()}"
        state.mkdir(mode=0o700)
        hold_socket = state / "ssh"
        listener = self.enterContext(socket.socket(socket.AF_UNIX))
        listener.bind(str(hold_socket))
        hold_socket.chmod(0o600)
        args = ["bash", str(connector), "--backend-profile", "qwen4", "--backend-connection", "--start-if-idle"]
        root = dict(self.saved, pid=301, parent=self.saved["pid"], executable="/usr/bin/bash",
                    image=worker.file_identity("/usr/bin/bash"), arguments=args)
        ssh = dict(root, pid=302, parent=301, executable="/usr/bin/ssh", image=worker.file_identity("/usr/bin/ssh"),
                   arguments=["ssh", "-S", str(hold_socket), "-T", "-o", "BatchMode=yes", "-o",
                              "ConnectTimeout=6", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2",
                              "-o", "StrictHostKeyChecking=yes", "-o", "ProxyCommand=false", "ai", "cat"])
        reader = dict(root, pid=303, parent=301)
        self.processes.update({row["pid"]: row for row in [root, ssh, reader]})
        self.children.update({self.saved["pid"]: [301], 301: [302, 303], 302: [], 303: []})
        self.enterContext(patch.object(worker, "pi_python_profile", return_value={"managed_connector": str(connector)}))
        self.lease_check = self.enterContext(patch.object(worker, "pi_native_client_lease", return_value=True))
        identify = worker.file_identity
        self.enterContext(patch.object(worker, "file_identity", side_effect=lambda path:
            identify(connector) if path == "/proc/301/fd/255" else identify(path)))
        readlink = os.readlink
        descriptors = {"/proc/301/fd/0": "socket:[10]", "/proc/303/fd/0": "socket:[10]",
                       "/proc/302/fd/0": "pipe:[12]", "/proc/302/fd/1": "pipe:[13]"}
        self.enterContext(patch.object(worker.os, "readlink", side_effect=lambda path, *a, **kw:
            descriptors[path] if path in descriptors else readlink(path, *a, **kw)))

    def test_ready_managed_connection_does_not_block_and_only_pi_receives_the_signal(self):
        self.connection()
        plan = worker.pi_plan(self.saved)
        self.assertEqual(plan["native_connection"]["process"]["pid"], 301)
        self.assertEqual([child["pid"] for child in plan["native_connection"]["descendants"]], [302, 303])
        running = set(self.processes)

        def stop(descriptor, number):
            self.assertEqual((descriptor, number), (900, worker.signal.SIGTERM))
            running.clear()

        with patch.object(worker, "same_process", side_effect=lambda row: row["pid"] in running), \
                patch.object(worker.os, "pidfd_open", return_value=900) as opened, patch.object(worker.os, "close"), \
                patch.object(worker.signal, "pidfd_send_signal", side_effect=stop) as sent:
            worker.stop_program(plan)
            opened.assert_called_once_with(self.saved["pid"])
            sent.assert_called_once()

    def test_similar_ssh_commands_starting_helpers_and_extra_jobs_still_block(self):
        self.connection()
        plan = worker.pi_plan(self.saved)
        for parent in (self.saved["pid"], 301, 302, 303):
            self.children[parent].append(999)
            with self.assertRaisesRegex(worker.Refused, "tool/background jobs|a tool is running"):
                worker.stop_program(plan)
            self.children[parent].remove(999)
        self.processes[302]["arguments"][-1] = "unexpected-command"
        with self.assertRaisesRegex(worker.Refused, "tool/background jobs"):
            worker.pi_plan(self.saved)
        self.processes[302]["arguments"][-1] = "cat"
        self.lease_check.return_value = False
        with self.assertRaisesRegex(worker.Refused, "not ready"):
            worker.pi_plan(self.saved)


if __name__ == "__main__":
    unittest.main()
