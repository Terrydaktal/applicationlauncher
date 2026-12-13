"""Coordinator safety/ordering tests. No user's terminals or services are used."""
import copy
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import shlex
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

SOURCE = Path(__file__).resolve().parents[1] / "src/lifecycle"
spec = importlib.util.spec_from_file_location("lifecycle_worker", SOURCE / "worker.py")
worker = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = worker
spec.loader.exec_module(worker)
spec = importlib.util.spec_from_file_location("lifecycle_timing", SOURCE / "timing.py")
timing = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = timing
spec.loader.exec_module(timing)
spec = importlib.util.spec_from_file_location("lifecycle_window", SOURCE / "window.py")
window = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = window
spec.loader.exec_module(window)
OLD_WINDOW = "{96a5a8fe-eabe-4f2b-9f86-7659c1c7a8e2}"
NEW_WINDOW = "{39ddd2c0-660a-4428-b2ce-179a8bf430d0}"
UNDO_HISTORY = [dict(x=-150, y=80, width=520, height=440)]


class Coordinator(unittest.TestCase):
    def run_job(self, fault=None, application="codex", capabilities=True, external=False, timings=False, preview_scope=None, return_shell=False, parallel=None, resize=None):
        events, statuses = [], []
        saved = dict(pid=60, start=70, image=[1, 2, 3, 4], cwd="/fixture/project", executable=f"/fixture/{application}")
        record = dict(child_pid=50, foreground_pgid=50, active=True)
        program = dict(kind=application, process=saved, cwd=saved["cwd"], argv=[f"/fixture/{application}", "resume", "exact-session"], installed=saved["image"])
        if application == "tmux":
            program.update(server=dict(process=dict(pid=100)), session="$7")
        tab = dict(argv=program["argv"], cwd=program["cwd"], active=True, program=program, record=record)
        if return_shell:
            tab["argv"] = ["fish", "--interactive", "--init-command", "codex resume exact-session"]
        class System:
            def call(self, owner, path, interface, method, signature, arguments, timeout=0):
                token, action, value = arguments
                value = json.loads(value)
                events.append(action)
                if action == fault:
                    raise worker.Refused(f"injected {fault} failure")
                if action == "Capture":
                    result = dict(records=[record], capabilities=dict(hold=capabilities),
                                  owner=dict(pid=20), installed=saved["image"])
                    if resize:
                        result["window"] = dict(id=OLD_WINDOW, pid=20, geometry=dict(x=10, y=20, width=800, height=600))
                elif action == "Stage":
                    result = dict(pid=90)
                elif action == "Publish":
                    statuses.append(value)
                    result = {}
                elif action == "Records":
                    result = dict(records=[dict(child_pid=80)], pid=90)
                    if resize != "legacy":
                        result["replacement_window_id"] = NEW_WINDOW
                elif action == "Commit":
                    if "verified" not in events:
                        raise AssertionError("Original window was closed before the application was verified")
                    result = dict(original_closed=True, replacement_pid=90, replacement_window_id=NEW_WINDOW)
                else: result = {}
                return [json.dumps(dict(ok=result))]
        with tempfile.TemporaryDirectory(prefix="lifecycle-order-") as root, ExitStack() as patches:
            directory = str(Path(root) / "job")
            Path(directory).mkdir(mode=0o700)
            if timings:
                window.atomic_record(Path(directory) / "timing-request.json", dict(schema_version=1,
                    deadline_unix_ms=time.time_ns() // 1_000_000 + 120000, build_id="private-test-build"))
            patches.enter_context(patch.dict(os.environ, XDG_STATE_HOME=directory))
            captures = 0
            def capture(snapshot):
                nonlocal captures
                captures += 1
                result = copy.deepcopy(tab)
                if fault == "scope" and captures > 1:
                    result["program"]["argv"][2] = "different-session"
                return [result]
            patches.enter_context(patch.object(window.WindowUpdate, "capture_tabs", side_effect=capture))
            patches.enter_context(patch.object(window.WindowUpdate, "revalidate", side_effect=lambda: events.append("revalidated")))
            def stop(target, retire_tmux=False):
                events.append("retired-tmux-client" if retire_tmux else "stopped")
                job.interrupted = application != "tmux"
                if fault == "stop": raise worker.Refused("No graceful exit")
            patches.enter_context(patch.object(window.WindowUpdate, "stop_tab", side_effect=stop))
            def verify(*arguments, **options):
                events.append("verified")
                if fault == "verify": raise worker.Refused("Wrong conversation")
            patches.enter_context(patch.object(worker, "verify_program", side_effect=verify))
            patches.enter_context(patch.object(worker, "process",
                side_effect=lambda pid: dict(pid=pid, foreground=80, image=saved["image"])))
            patches.enter_context(patch.object(worker, "foreground", return_value=({}, saved)))
            patches.enter_context(patch.object(window.WindowUpdate, "verify_tmux", side_effect=verify))
            patches.enter_context(patch.object(window.WindowUpdate, "discard_tmux_viewer",
                side_effect=lambda staged: events.append(("rolled-back-viewer", staged["pid"]))))
            if resize:
                def history(action, identity, **payload):
                    events.append((action, identity, payload))
                    if action == "capture":
                        return dict(history=UNDO_HISTORY)
                    if resize == "retry" and sum(isinstance(event, tuple) and event[0] == "apply" for event in events) == 1:
                        raise worker.Refused("Temporary exchange failure")
                    return dict(applied=True)
                patches.enter_context(patch.object(window.WindowUpdate, "desktop",
                    return_value=Mock(resize_history=Mock(side_effect=history))))
            system = System()
            class Backend:
                def operate(self, action, value):
                    return json.loads(system.call("unused", "unused", "unused", "Operate", "(sss)", ["private", action, json.dumps(value)])[0])["ok"]
                def close(self):
                    events.append("compatibility-closed")
            def compatibility():
                events.append("compatibility-selected")
                if fault == "compatibility":
                    raise worker.Refused("The original tabs changed during compatibility handover")
                return Backend()
            patches.enter_context(patch.object(window.WindowUpdate, "compatibility_backend", side_effect=compatibility))
            backend = None
            if external:
                backend = Backend()
            request = dict(helper_owner=":1.2", token="private")
            if preview_scope is not None:
                request["scope_fingerprint"] = preview_scope
            if parallel is not None:
                request.update(transport="external" if external else "native", parallel_tmux=True,
                               scope_fingerprint=window.scope_fingerprint([tab]),
                               external=dict(parallel_scope=parallel, window=dict(id="original", pid=20)))
            job = window.WindowUpdate(request, system, directory, backend=backend)
            result = job.run()
            self.assertFalse((Path(directory) / "applicationlauncher/lifecycle/builds").exists(),
                             "A terminal update archived executable contents")
            records = {path.name: json.loads(path.read_text()) for path in Path(directory).glob("*.json")}
            if timings:
                path = Path(root) / "timings/job.jsonl"
                records["timing-events"] = [json.loads(line) for line in path.read_text().splitlines()]
            return result, events, statuses, records

    def test_shared_coordinator_verifies_before_closing_the_original_window(self):
        result, events, statuses, records = self.run_job()
        self.assertTrue(result["ok"], result)
        for first, second in [("AwaitConfirmation", "Stage"), ("Stage", "Hold"), ("Hold", "stopped"),
                              ("stopped", "Release"), ("Release", "verified"), ("verified", "Commit")]:
            self.assertLess(events.index(first), events.index(second), (first, second, events))
        self.assertEqual(records["restart-plan.json"]["scope"], "terminal and supported applications; preserve tmux servers and panes")
        self.assertEqual(statuses[-1]["phase"], "complete")
        self.assertTrue(statuses[-1]["original_closed"])

    def test_resize_history_is_saved_before_interruption_and_only_applied_to_verified_id(self):
        capture = ("capture", dict(id=OLD_WINDOW, pid=20), {})
        apply = ("apply", dict(id=NEW_WINDOW, pid=90), dict(source=OLD_WINDOW, history=UNDO_HISTORY))
        for mode, fault in (("current", None), ("legacy", None), ("retry", "Commit"), ("current", "verify")):
            with self.subTest(mode=mode, fault=fault):
                result, events, _, records = self.run_job(fault, resize=mode)
                self.assertEqual(result["ok"], fault is None)
                self.assertLess(events.index(capture), events.index("stopped"))
                self.assertEqual(records["restart-plan.json"]["resize_undo_history"], UNDO_HISTORY)
                self.assertEqual(records["restart-plan.json"]["snapshot"]["window"]["geometry"]["width"], 800)
                if fault == "verify":
                    self.assertNotIn(apply, events)
                elif mode == "legacy":
                    self.assertLess(events.index("Commit"), events.index(apply))
                else:
                    self.assertLess(events.index("verified"), events.index(apply))
                    self.assertLess(events.index(apply), events.index("Commit"))
                    if mode == "retry":
                        self.assertEqual(events.count(apply), 2)
                        self.assertLess(events.index(apply), events.index("Recover"))

    def test_confirmation_names_the_exact_codex_conversation_not_fish_options(self):
        result, _, statuses, _ = self.run_job(return_shell=True)
        self.assertTrue(result["ok"], result)
        ready = next(status for status in statuses if status["phase"] == "ready")
        self.assertIn("conversation exact-session", ready["message"])
        self.assertNotIn("--init-command", ready["message"])

    def test_decline_or_staging_failure_never_stops_an_application_or_closes_a_window(self):
        for fault in ("AwaitConfirmation", "Stage"):
            with self.subTest(fault=fault):
                result, events, statuses, _ = self.run_job(fault)
                self.assertFalse(result["ok"])
                self.assertNotIn("stopped", events)
                self.assertNotIn("Release", events)
                self.assertNotIn("Commit", events)
                self.assertIn("Discard", events)
                self.assertEqual(statuses[-1]["phase"], "failed")

    def test_shutdown_or_verification_failure_retains_the_original_and_never_replays(self):
        for fault in ("stop", "verify"):
            with self.subTest(fault=fault):
                result, events, statuses, records = self.run_job(fault)
                self.assertFalse(result["ok"])
                self.assertNotIn("Commit", events)
                self.assertIn("Recover", events)
                self.assertEqual(events.count("Stage"), 1)
                self.assertIn("restart-plan.json", records)
                self.assertFalse(statuses[-1]["original_closed"])
                if fault == "stop": self.assertNotIn("Release", events)

    def test_old_terminal_menu_uses_compatibility_before_staging_non_tmux_apps(self):
        for application in ("codex", "fish", "htop"):
            with self.subTest(application=application):
                result, events, _, _ = self.run_job(application=application, capabilities=False)
                self.assertTrue(result["ok"], result)
                self.assertLess(events.index("compatibility-selected"), events.index("AwaitConfirmation"))
                self.assertLess(events.index("Stage"), events.index("stopped"))
                self.assertLess(events.index("verified"), events.index("Commit"))
                self.assertNotIn("Hold", events)
                self.assertEqual(events.count("Stage"), 1)
                self.assertIn("compatibility-closed", events)

    def test_compatibility_menu_failure_never_stops_before_confirmation_and_staging(self):
        for fault in ("compatibility", "scope", "AwaitConfirmation", "Stage"):
            with self.subTest(fault=fault):
                result, events, statuses, _ = self.run_job(fault, capabilities=False)
                self.assertFalse(result["ok"])
                self.assertNotIn("stopped", events)
                self.assertNotIn("Release", events)
                self.assertNotIn("Commit", events)
                self.assertEqual(statuses[-1]["phase"], "failed")

    def test_compatibility_shutdown_or_verification_failure_does_not_replay(self):
        for fault in ("stop", "verify"):
            with self.subTest(fault=fault):
                result, events, _, records = self.run_job(fault, capabilities=False)
                self.assertFalse(result["ok"])
                self.assertIn("Recover", events)
                self.assertNotIn("Commit", events)
                self.assertEqual(events.count("Stage"), 1)
                self.assertIn("restart-plan.json", records)
                self.assertIn("compatibility-closed", events)

    def test_daemon_owned_compatibility_update_needs_no_native_hold(self):
        result, events, _, _ = self.run_job(capabilities=False, external=True)
        self.assertTrue(result["ok"], result)
        self.assertNotIn("Hold", events)
        self.assertNotIn("compatibility-selected", events)
        self.assertLess(events.index("Stage"), events.index("stopped"))
        self.assertLess(events.index("verified"), events.index("Commit"))

    def test_tmux_reattachment_does_not_require_stopping_a_server_or_pane(self):
        result, events, statuses, _ = self.run_job(application="tmux", capabilities=False)
        self.assertTrue(result["ok"], result)
        self.assertNotIn("Hold", events)
        self.assertNotIn("compatibility-selected", events)
        ready = next(status for status in statuses if status["phase"] == "ready")
        self.assertTrue(ready["preserves_processes"])

    def test_external_tmux_client_retires_only_after_replacement_verification(self):
        result, events, _, _ = self.run_job(application="tmux", capabilities=False, external=True)
        self.assertTrue(result["ok"], result)
        self.assertLess(events.index("verified"), events.index("retired-tmux-client"))
        self.assertLess(events.index("retired-tmux-client"), events.index("Commit"))
        result, events, _, _ = self.run_job(application="tmux", capabilities=False, external=True, fault="verify")
        self.assertFalse(result["ok"])
        self.assertNotIn("retired-tmux-client", events)

    def test_failed_tmux_handover_rolls_back_only_the_staged_viewer(self):
        for external in (False, True):
            for fault in ("Release", "verify"):
                with self.subTest(external=external, fault=fault):
                    result, events, _, _ = self.run_job(fault, application="tmux", external=external)
                    self.assertFalse(result["ok"])
                    self.assertIsNone(result["recovery_failure"])
                    self.assertIn(("rolled-back-viewer", 90), events)
                    self.assertNotIn("Recover", events)
                    self.assertNotIn("Commit", events)
                    self.assertNotIn("retired-tmux-client", events)

    def test_tmux_commit_failure_keeps_replacement_after_retirement_starts(self):
        result, events, _, _ = self.run_job("Commit", application="tmux", external=True)
        self.assertFalse(result["ok"])
        self.assertIn("Recover", events)
        self.assertNotIn(("rolled-back-viewer", 90), events)

    def test_parallel_workers_recheck_exact_session_and_terminal_before_staging(self):
        correct = dict(terminal_pid=20, sessions=[[100, 7]])
        result, events, _, _ = self.run_job(application="tmux", external=True, parallel=correct)
        self.assertTrue(result["ok"], result)
        self.assertIn("Commit", events)
        for application, external, scope in (
                ("tmux", True, dict(correct, sessions=[[100, 8]])),
                ("tmux", True, dict(correct, terminal_pid=21)),
                ("tmux", False, correct),
                ("codex", True, correct)):
            with self.subTest(application=application, external=external, scope=scope):
                result, events, _, _ = self.run_job(application=application, external=external, parallel=scope)
                self.assertFalse(result["ok"])
                self.assertIn("scope changed", result["message"])
                self.assertNotIn("Stage", events)
                self.assertNotIn("stopped", events)


class ParallelLocks(unittest.TestCase):
    def test_four_slots_and_resource_locks_with_real_independent_processes(self):
        child_code = """
import json, sys
from test_lifecycle_windows import worker
scope = json.loads(sys.argv[1])
try:
    with (worker.operation_lock() if scope is None else worker.parallel_window_lock(scope)):
        print("held", flush=True)
        sys.stdin.readline()
except worker.Refused as error:
    print(str(error), flush=True)
"""
        with tempfile.TemporaryDirectory() as directory:
            env = dict(os.environ, XDG_STATE_HOME=directory, PYTHONPATH=str(Path(__file__).resolve().parent))
            processes = []
            def start(pid=None, server=100, session=1):
                scope = None if pid is None else dict(terminal_pid=pid, sessions=[[server, session]])
                proc = subprocess.Popen([sys.executable, "-B", "-c", child_code, json.dumps(scope)],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
                processes.append(proc)
                self.assertTrue(select.select([proc.stdout], [], [], 5)[0], "lock attempt did not report back")
                return proc, proc.stdout.readline().strip()

            def release(proc):
                proc.stdin.close()
                self.assertEqual(proc.wait(timeout=5), 0)

            try:
                first, outcome = start(10)
                self.assertEqual(outcome, "held")
                self.assertIn("same terminal process or tmux session", start(10, session=2)[1])
                self.assertIn("same terminal process or tmux session", start(11)[1])
                self.assertIn("Another lifecycle operation", start()[1])
                for pid, server, session in [(11, 101, 1), (12, 100, 2), (13, 100, 3)]:
                    self.assertEqual(start(pid, server, session)[1], "held")
                self.assertIn("Four terminal updates", start(14, session=4)[1])
                release(first)
                self.assertEqual(start(14, session=4)[1], "held")
                for proc in processes:
                    release(proc)
                exclusive, outcome = start()
                self.assertEqual(outcome, "held")
                self.assertIn("Another lifecycle operation", start(10)[1])
                release(exclusive)
            finally:
                for proc in processes:
                    if proc.poll() is None:
                        proc.terminate()
                    proc.wait(timeout=5)
                    proc.stdin.close()
                    proc.stdout.close()


class SharedAdapters(unittest.TestCase):
    def test_rollback_signals_only_the_staged_process_when_original_window_survives(self):
        with tempfile.TemporaryDirectory() as directory:
            original = worker.process(os.getpid())
            child = subprocess.Popen(["/usr/bin/sleep", "20"])
            try:
                staged = worker.process(child.pid)
                backend = Mock()
                job = window.WindowUpdate({}, object(), directory, backend=backend)
                job.snapshot = dict(owner=dict(pid=original["pid"], start=original["start"],
                                               exe=original["executable"]), window=dict(id="original"))
                job.tabs = [dict(program=dict(process=original))]
                backend.desktop.call.return_value = dict(missing=True)
                with self.assertRaisesRegex(worker.Refused, "original window disappeared"):
                    job.discard_tmux_viewer(staged)
                self.assertIsNone(child.poll())
                backend.desktop.call.side_effect = [{}, {"windows": [{"id": "staged", "pid": child.pid}]}]
                job.discard_tmux_viewer(staged)
                self.assertEqual(child.wait(timeout=2), -signal.SIGTERM)
                self.assertTrue(worker.same_process(original))
            finally:
                if child.poll() is None:
                    child.terminate()
                    child.wait(timeout=2)

    def test_codex_return_shell_is_not_signalled_before_replacement_verification(self):
        codex = dict(pid=60, start=70, image=[1, 2, 3, 4], tty=1, parent=50, group=50,
                     executable="/fixture/codex")
        fish = dict(pid=50, start=65, image=[1, 3, 4, 5], tty=1, parent=40, group=50,
                    executable="/fixture/fish")
        bash = dict(pid=40, start=60, image=[1, 4, 5, 6], tty=1, parent=30, group=40,
                    executable="/fixture/bash")
        tab = dict(program=dict(kind="codex", process=codex), ancestors=[codex, fish, bash])
        processes = {50: fish, 40: bash}
        def process(pid):
            if pid not in processes: raise ProcessLookupError(pid)
            return processes[pid]
        job = window.WindowUpdate({}, object(), "/not-used")
        with patch.object(worker, "require_idle_codex"), patch.object(job, "event"), \
                patch.object(worker, "stop_program") as stop, \
                patch.object(worker, "process", side_effect=process), \
                patch.object(worker, "children", side_effect=lambda pid: [50] if pid == 40 else []), \
                patch.object(window.signal, "pidfd_send_signal", side_effect=AssertionError("Signalled a return shell")):
            job.stop_tab(tab)
            stop.assert_called_once_with(tab["program"])
            self.assertEqual(tab["retained_shells"], [fish, bash])
            job.verify_return_shells(tab)
        self.assertTrue(job.interrupted)

    def test_return_shell_starting_a_job_or_changing_image_blocks_handover(self):
        saved = dict(pid=50, start=65, image=[1, 3, 4, 5], tty=1, parent=40, group=50,
                     executable="/fixture/fish")
        job = window.WindowUpdate({}, object(), "/not-used")
        for changed, children in (({}, [999]), ({"start": 66}, []), ({"image": [9, 9, 9, 9]}, [])):
            with self.subTest(changed=changed, children=children), \
                    patch.object(worker, "process", return_value={**saved, **changed}), \
                    patch.object(worker, "children", return_value=children):
                with self.assertRaisesRegex(worker.Refused, "return shell"):
                    job.verify_return_shells(dict(retained_shells=[saved]))

    def test_return_shell_ignores_exited_children_waiting_to_be_reaped(self):
        saved = dict(pid=50, start=65, image=[1, 3, 4, 5], tty=1, parent=40, group=50,
                     executable="/fixture/fish")
        job = window.WindowUpdate({}, object(), "/not-used")
        for failure in (FileNotFoundError, ProcessLookupError):
            def process(pid):
                if pid == 50: return saved
                raise failure(pid)
            with self.subTest(failure=failure), patch.object(worker, "process", side_effect=process), \
                    patch.object(worker, "children", return_value=[60]):
                job.verify_return_shells(dict(retained_shells=[saved]))

    def test_return_shell_permission_failure_is_not_treated_as_process_exit(self):
        saved = dict(pid=50)
        job = window.WindowUpdate({}, object(), "/not-used")
        with patch.object(worker, "process", side_effect=PermissionError("Cannot inspect the return shell")):
            with self.assertRaises(PermissionError):
                job.verify_return_shells(dict(retained_shells=[saved]))

    def test_tmux_window_with_sibling_shell_jobs_is_refused_before_replacement(self):
        root = dict(pid=50)
        active = dict(pid=60, executable="/fixture/tmux", arguments=["tmux"], cwd="/fixture", image=[1, 2, 3, 4])
        record = dict(child_pid=50, foreground_pgid=60, active=True)
        with patch.object(worker, "foreground", return_value=(root, active)), \
                patch.object(window.WindowUpdate, "pin", return_value="/fixture/pinned"), \
                patch.object(window.WindowUpdate, "latest_image", return_value=({}, "/fixture/latest")), \
                patch.object(worker, "tmux_client", return_value=(dict(socket="/fixture/tmux.sock"), "$1", "fixture")), \
                patch.object(worker, "run_tmux", return_value="created"), \
                patch.object(worker, "require_dedicated_tree", side_effect=worker.Refused("The shell has other jobs")) as guard:
            with self.assertRaisesRegex(worker.Refused, "other jobs"):
                window.WindowUpdate({}, object(), "/not-used").capture_tabs(dict(records=[record]))
        self.assertEqual(guard.call_args.args[:2], (root, active))

    def test_window_planning_delegates_monitor_titles_to_the_shared_startup_helper(self):
        for name in ("htop", "nvtop"):
            with self.subTest(name=name), ExitStack() as patches:
                active = dict(pid=60, executable=f"/fixture/{name}", arguments=[name], cwd="/tmp/monitor")
                program = dict(kind=name, process=active, argv=["/fixture/pinned"], cwd=active["cwd"])
                record = dict(child_pid=60, foreground_pgid=60, active=True, terminal_title="Old title")
                patches.enter_context(patch.object(worker, "foreground", return_value=(active, active)))
                patches.enter_context(patch.object(worker, "program_plan", return_value=program))
                patches.enter_context(patch.object(worker, "require_dedicated_tree"))
                patches.enter_context(patch.object(worker, "terminal_environment", return_value={}))
                patches.enter_context(patch.object(window.WindowUpdate, "pin", return_value="/fixture/pinned"))
                patches.enter_context(patch.object(window.WindowUpdate, "latest_image", return_value=(
                    dict(source="/fixture/fish"), "/fixture/pinned-fish")))
                tab = window.WindowUpdate({}, object(), "/not-used").capture_tabs(dict(records=[record]))[0]
                args = shlex.split(tab["argv"][-1])
                self.assertNotIn("title", tab)
                self.assertEqual(args[3:7], [worker.START_PROGRAM, "", name, ""])
                self.assertEqual(args[7:], ["/fixture/pinned", name])

    def test_terminal_environment_preserves_only_allowlisted_values_and_absence(self):
        with patch.object(worker, "read_limited", return_value=b"NO_COLOR=\0COLORTERM=truecolor\0LANG=C.UTF-8\0SECRET_TOKEN=never-save-this\0"):
            environment = worker.terminal_environment(123)
        self.assertEqual(environment["NO_COLOR"], "")
        self.assertEqual(environment["COLORTERM"], "truecolor")
        self.assertEqual(environment["LANG"], "C.UTF-8")
        self.assertIsNone(environment["FORCE_COLOR"])
        self.assertNotIn("SECRET_TOKEN", environment)

    def test_window_planning_uses_latest_build_and_retains_the_original_image(self):
        with tempfile.TemporaryDirectory(prefix="lifecycle-pin-") as directory, patch.dict(os.environ, XDG_STATE_HOME=directory):
            executable = Path(directory) / "fish"
            shutil.copyfile("/bin/sleep", executable)
            executable.chmod(0o700)
            child = subprocess.Popen([str(executable), "30"])
            job = window.WindowUpdate(dict(job_id="private-test-job"), object(), directory)
            try:
                deadline = time.monotonic() + 3
                while True:
                    active = worker.process(child.pid)
                    if active["executable"] == str(executable): break
                    self.assertIsNone(child.poll(), "The private executable exited before readiness")
                    self.assertLess(time.monotonic(), deadline, "The private child never execed its fixture image")
                    time.sleep(0.01)
                binding = dict(child_pid=child.pid, foreground_pgid=active["group"], active=True)
                executable.unlink()
                shutil.copyfile("/bin/true", executable)
                executable.chmod(0o700)
                installed = worker.file_identity(executable)
                with patch.object(worker, "foreground", return_value=(active, active)), \
                        patch.object(worker, "children", return_value=[]), \
                        patch.object(worker, "program_plan", wraps=worker.program_plan) as adapter, \
                        patch.object(worker, "latest_binary", return_value=str(executable)):
                    tabs = job.capture_tabs(dict(records=[binding]))
                adapter.assert_called_once()
                pinned = tabs[0]["executable"]
                self.assertEqual(tabs[0]["argv"][0], active["arguments"][0])
                self.assertNotEqual(installed, active["image"])
                self.assertEqual(worker.file_identity(pinned), installed)
                self.assertEqual(tabs[0]["program"]["installed"], installed)
                original = tabs[0]["original_executable"]
                self.assertEqual(worker.file_identity(original), active["image"])
                executable.unlink()
                child.terminate()
                child.wait(timeout=3)
                self.assertEqual(worker.file_identity(pinned), installed)
                self.assertEqual(worker.file_identity(original), active["image"])
                replacement = subprocess.Popen(["updated-fish"], executable=pinned)
                self.assertEqual(replacement.wait(timeout=3), 0)
                self.assertFalse((Path(directory) / "applicationlauncher/lifecycle/builds").exists())
            finally:
                if child.poll() is None: child.terminate(); child.wait(timeout=3)
                for descriptor in job.descriptors: os.close(descriptor)

    def test_shared_lock_prevents_overlapping_restart_kinds(self):
        with tempfile.TemporaryDirectory(prefix="lifecycle-lock-") as directory, patch.dict(os.environ, XDG_STATE_HOME=directory):
            with worker.operation_lock():
                with self.assertRaisesRegex(worker.Refused, "Another lifecycle"):
                    with worker.operation_lock(): pass
            with worker.operation_lock(): pass

    def test_private_plan_storage_is_durable_and_rejects_symlinks_and_public_files(self):
        with tempfile.TemporaryDirectory(prefix="lifecycle-record-") as directory:
            path = Path(directory) / "plan.json"
            window.atomic_record(path, dict(phase="ready"))
            self.assertEqual(window.private_request(path), dict(phase="ready"))
            alias = Path(directory) / "alias.json"
            alias.symlink_to(path)
            with self.assertRaises(OSError): window.private_request(alias)
            path.chmod(0o644)
            with self.assertRaises(worker.Refused): window.private_request(path)

    def test_terminal_source_contains_no_application_detection_or_resume_policy(self):
        terminal = Path(__file__).resolve().parents[2] / "../repos/xfce4-terminal/terminal/update"
        if not terminal.exists():
            self.skipTest("The separate xfce4-terminal checkout is not available")
        for name in ("processes.py", "core.py"):
            source = (terminal / name).read_text()
            for removed in ("codex_session", "def capture_tab", "def tmux_plan", "resume", "--last"):
                self.assertNotIn(removed, source)


if __name__ == "__main__": unittest.main()
