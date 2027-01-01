"""Resource admission uses real processes and private fixture locks, never live slots."""

from contextlib import ExitStack
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


SCRIPTS = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(SCRIPTS))
from issue_lifecycle import resources

WRAPPER = SCRIPTS / "issue-lifecycle-resource"
# Use the same lock directory from distinct worker directories, with no live user bus.
DRIVER = """
import sys, runpy
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from issue_lifecycle import resources, git_ops
resources.DIRECTORY = Path(sys.argv[2])
def unavailable(*args):
    raise OSError("no user bus")
resources.manager = unavailable
if sys.argv[3] == "merge":
    with resources.scheduled("merge", git_ops.check_cancelled, []):
        input()
else:
    sys.argv = sys.argv[3:]
    runpy.run_path(sys.argv[0], run_name="__main__")
"""


class ResourceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.locks = self.root / "locks"
        self.env = os.environ.copy()
        self.env.pop(resources.ACTIVE, None)
        self.env.pop("YINZ_LIFECYCLE_RESOURCES", None)

    def launch(self, *argv, merge=False):
        cwd = Path(tempfile.mkdtemp(dir=self.root))
        args = ["merge"] if merge else [WRAPPER, "--", *(argv or [sys.executable, "-c", "input()"])]
        process = subprocess.Popen([sys.executable, "-c", DRIVER, SCRIPTS, self.locks, *args],
                                   cwd=cwd, env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, text=True)
        self.addCleanup(self.stop, process)
        return process

    def stop(self, process):
        if process.poll() is None:
            process.terminate()
        process.communicate(timeout=10)

    def phase(self, process, expected="start"):
        self.assertTrue(select.select([process.stderr], [], [], 10)[0], f"waiting for {expected}")
        line = process.stderr.readline()
        self.assertTrue(line.startswith("{"), line)
        event = json.loads(line)
        self.assertEqual(event["phase"], expected)
        return event

    def release(self, process):
        _, err = process.communicate("\n", timeout=10)
        self.assertEqual(process.returncode, 0, err)
        self.assertGreaterEqual(json.loads(err)["executionMs"], 0)

    def test_merge_drains_both_extras_before_waiters_and_restores_capacity(self):
        base = self.launch()
        self.phase(base)
        first = self.launch()
        self.phase(first)
        second = self.launch()
        self.phase(second)
        queued = self.launch()
        self.phase(queued, "waiting")
        merge = self.launch(merge=True)
        self.phase(merge, "waiting")
        # Release in reverse slot order while the merge waits on slot 1.
        with (self.locks / "merge.lock").open() as intent:
            self.assertFalse(resources.try_lock(intent.fileno()))
        self.release(second)
        late = self.launch()
        self.phase(late, "waiting")
        self.release(first)
        self.assertEqual(self.phase(merge)["resourceClass"], "merge")
        self.assertIsNone(base.poll())
        self.release(base)
        # Either development waiter can take the permanently available slot.
        ready = select.select([queued.stderr, late.stderr], [], [], 10)[0]
        self.assertEqual(len(ready), 1)
        active, blocked = (queued, late) if ready[0] == queued.stderr else (late, queued)
        self.phase(active)
        self.release(merge)
        third = self.launch()
        self.phase(blocked)
        self.phase(third)
        for dev in (active, blocked, third):
            self.release(dev)

    def test_second_merge_runs_beside_the_first_and_leaves_a_development_slot(self):
        first = self.launch(merge=True)
        self.phase(first)
        second = self.launch(merge=True)
        self.phase(second)
        third = self.launch(merge=True)
        self.phase(third, "waiting")
        base = self.launch()
        self.phase(base)
        blocked = self.launch()
        self.phase(blocked, "waiting")
        # The second gate's own slot frees up without touching development slots.
        self.release(second)
        self.phase(third)
        self.assertEqual(select.select([blocked.stderr], [], [], 0)[0], [])
        # The first gate's slots return to development even while another gate runs.
        self.release(first)
        self.phase(blocked)
        for process in (third, base, blocked):
            self.release(process)

    def test_cancel_waiter_and_kill_supervisor_while_child_retains_slot(self):
        merge = self.launch(merge=True)
        self.phase(merge)
        dev = self.launch(sys.executable, "-c", "import os; print(os.getpid(), flush=True); input()")
        self.phase(dev)
        self.assertTrue(select.select([dev.stdout], [], [], 10)[0])
        child = int(dev.stdout.readline())
        dev.kill()
        dev.wait(timeout=10)
        blocked = self.launch()
        self.phase(blocked, "waiting")
        blocked.terminate()
        self.assertEqual(blocked.wait(timeout=10), 130)
        os.kill(child, signal.SIGKILL)
        dev.communicate(timeout=10)
        after = self.launch()
        self.phase(after)
        after.terminate()
        self.assertEqual(after.wait(timeout=10), 130)
        self.release(merge)

    def test_leftover_daemon_does_not_keep_the_slots(self):
        # The daemon leaves the command's process group and inherits its lock descriptors.
        code = ("import subprocess; print(subprocess.Popen(['sleep', '60'], start_new_session=True, "
                "close_fds=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).pid)")
        process = self.launch(sys.executable, "-c", code)
        out, err = process.communicate(timeout=10)
        self.assertEqual(process.returncode, 0, err)
        self.addCleanup(os.kill, int(out), signal.SIGKILL)
        with mock.patch.object(resources, "DIRECTORY", self.locks), ExitStack() as stack:
            resources.reserve("development", stack, self.fail)
            with (self.locks / "0.lock").open() as base:
                self.assertFalse(resources.try_lock(base.fileno()))
            if sys.platform == "linux":
                self.assertTrue(any("0.lock" in os.readlink(fd) for fd in Path(f"/proc/{int(out)}/fd").iterdir()))
                self.assertEqual([entry["pid"] for entry in resources.holders(["0.lock"])], [os.getpid()])

    def test_merge_stops_waiting_for_a_stuck_command(self):
        # A merge holds its gate lock, development intent and two slots, or runs beside stuck gates with none.
        for busy, held in ((["1.lock"], 3), (["merge.lock", "1.lock", "2.lock"], 1),
                           (["gate.lock", "second-gate.lock"], 0)):
            with (self.subTest(busy=busy), mock.patch.object(resources, "DIRECTORY", self.locks),
                  mock.patch.object(resources, "DRAIN_SECONDS", 0.2),
                  mock.patch.object(resources, "prioritize", return_value=({}, None)),
                  mock.patch.dict(os.environ, self.env, clear=True),
                  mock.patch.object(resources, "report") as report, ExitStack() as stuck):
                self.locks.mkdir(mode=0o700, exist_ok=True)
                for name in busy:
                    fd = os.open(self.locks / name, os.O_CREAT | os.O_RDWR, 0o600)
                    stuck.callback(os.close, fd)
                    self.assertTrue(resources.try_lock(fd))
                locks = [99]
                with resources.scheduled("merge", lambda: None, locks):
                    self.assertEqual(len(locks), 1 + held)
                self.assertEqual(locks, [99])
                phases = [call.kwargs["phase"] for call in report.call_args_list]
                self.assertEqual(phases, ["waiting", "timeout", "start", "finish"])
                timeout = report.call_args_list[1].kwargs
                self.assertEqual(timeout["busy"], busy)
                if sys.platform == "linux":
                    self.assertEqual({(entry["lock"], entry["pid"]) for entry in timeout["holders"]},
                                     {(name, os.getpid()) for name in busy})

    def test_nested_wrapper_preserves_arguments_streams_status_and_working_directory(self):
        merge = self.launch(merge=True)
        self.phase(merge)
        self.env["EXAMPLE"] = "env value"
        code = ('import os,sys; print(os.getcwd(), os.environ["EXAMPLE"], sys.argv[1], input()); '
                'print("error", file=sys.stderr); sys.exit(19)')
        process = self.launch(WRAPPER, "--", sys.executable, "-c", code, "$HOME; a b")
        out, err = process.communicate("input\n", timeout=10)
        self.assertEqual(process.returncode, 19, err)
        self.assertEqual(Path(out.split(" env value")[0]).parent, self.root.resolve())
        self.assertTrue(out.endswith(" env value $HOME; a b input\n"))
        start, message, finish = err.splitlines()
        self.assertEqual(message, "error")
        self.assertEqual(json.loads(start)["mode"], "cooperative")
        self.assertEqual(json.loads(finish)["phase"], "finish")
        self.release(merge)

    def test_off_is_direct_execution(self):
        self.env["YINZ_LIFECYCLE_RESOURCES"] = "off"
        process = self.launch("sh", "-c", "echo direct; exit 9")
        self.assertEqual(process.communicate(timeout=10), ("direct\n", ""))
        self.assertEqual(process.returncode, 9)
        self.assertFalse(self.locks.exists())

    @unittest.skipUnless(sys.platform == "linux", "reads /proc")
    def test_off_and_nested_commands_keep_default_signal_handling(self):
        for name, value in (("YINZ_LIFECYCLE_RESOURCES", "off"), (resources.ACTIVE, "merge")):
            with self.subTest(name=name), mock.patch.dict(self.env, {name: value}):
                process = self.launch("grep", "SigIgn", "/proc/self/status")
                out, err = process.communicate(timeout=10)
                self.assertEqual(int(out.split()[1], 16) & (1 << (signal.SIGPIPE - 1)), 0, err)

    def test_nohup_survives_a_closed_terminal(self):
        previous = signal.signal(signal.SIGHUP, signal.SIG_IGN)
        self.addCleanup(signal.signal, signal.SIGHUP, previous)
        process = self.launch()
        self.phase(process)
        process.send_signal(signal.SIGHUP)
        self.release(process)

    def test_wrapper_preserves_child_signal(self):
        process = self.launch("sh", "-c", "kill -TERM $$")
        _, err = process.communicate(timeout=10)
        self.assertEqual(process.returncode, -signal.SIGTERM, err)

    def test_cancel_during_drain_reopens_the_free_slot(self):
        with mock.patch.object(resources, "DIRECTORY", self.locks), ExitStack() as holders:
            for _ in range(2):
                resources.reserve("development", holders, self.fail)
            with self.assertRaises(InterruptedError), ExitStack() as merge:
                resources.reserve("merge", merge, mock.Mock(side_effect=InterruptedError))
            resources.reserve("development", holders, self.fail)

    def test_each_reservation_refreshes_lock_timestamps(self):
        with mock.patch.object(resources, "DIRECTORY", self.locks):
            for _ in range(2):
                with ExitStack() as stack:
                    resources.reserve("development", stack, self.fail)
                    for path in self.locks.iterdir():
                        self.assertGreater(path.stat().st_mtime, 1)
                        os.utime(path, (1, 1))

    def test_rejects_unsafe_directory_and_symlinks(self):
        self.locks.mkdir()
        self.locks.chmod(0o755)
        with mock.patch.object(resources, "DIRECTORY", self.locks), ExitStack() as stack:
            with self.assertRaises(PermissionError):
                resources.reserve("development", stack, self.fail)
            self.locks.chmod(0o700)
            (self.locks / "merge.lock").symlink_to(self.root / "other")
            with self.assertRaises(OSError):
                resources.reserve("merge", stack, self.fail)
            self.assertFalse((self.root / "other").exists())


class PriorityTests(unittest.TestCase):
    @mock.patch.object(sys, "platform", "linux")
    @mock.patch.object(resources.uuid, "uuid4", return_value="fixture")
    @mock.patch.object(resources, "manager", return_value="/user")
    def test_delegated_controllers_weight_the_aggregate_slice(self, manager, _uuid):
        for kind, weight, controllers in (("development", 250, "cpu memory"), ("merge", 1000, "cpu io"),
                                          ("development", 250, "io"), ("merge", 1000, "memory")):
            manager.reset_mock()
            group = f"yinzlifecycle-{kind}.slice"
            files = {"cgroup.controllers": controllers, "cgroup": f"0::/user/{group}/yinz-fixture.scope",
                     "cpu.weight": str(weight), "io.weight": f"default {weight}\n"}
            with mock.patch.object(Path, "read_text", lambda path: files[path.name]):
                weights, reason = resources.prioritize(kind)
            expected = {k: weight for k in ("cpu", "io") if k in controllers.split()}
            self.assertEqual(weights, expected)
            self.assertEqual(bool(reason), len(expected) < 2)
            settings = [call.args for call in manager.call_args_list if "set-property" in call.args]
            self.assertEqual(settings, [("systemctl", "--user", "set-property", "--runtime", group,
                                         f"{key.upper()}Weight={weight}") for key in expected])

    @mock.patch.object(resources, "manager", side_effect=FileNotFoundError("systemctl"))
    def test_unavailable_manager_and_unsupported_platform(self, manager):
        with mock.patch.object(sys, "platform", "darwin"):
            self.assertEqual(resources.prioritize("merge"), ({}, "unsupported platform"))
        manager.assert_not_called()
        with mock.patch.object(sys, "platform", "linux"):
            self.assertEqual(resources.prioritize("development"), ({}, "systemctl"))

    def test_ambiguous_scope_failure_executes_once(self):
        with (tempfile.TemporaryDirectory() as root, mock.patch.dict(os.environ, {}, clear=True),
              mock.patch.object(resources, "DIRECTORY", Path(root) / "locks"),
              mock.patch.object(sys, "platform", "linux"),
              mock.patch.object(Path, "read_text", return_value="cpu"),
              mock.patch.object(resources, "manager", side_effect=["/user", subprocess.TimeoutExpired("busctl", 3)]),
              mock.patch.object(resources, "report") as report):
            calls = []
            locks = [99]
            with resources.scheduled("development", lambda: None, locks):
                calls.append(subprocess.call(["/usr/bin/true"]))
            self.assertEqual(calls, [0])
            self.assertEqual(locks, [99])
            self.assertIn("timed out", report.call_args.kwargs["fallback"])
