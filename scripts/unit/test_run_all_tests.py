"""Exercise the local gate runner with stubbed Cargo and Docker commands."""

from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "run-all-tests.sh"
CHECK = "cargo x ci check"
E2E_BUILD = "cargo x ci e2e --build"
E2E_UP = "docker compose up -d --build --wait"
E2E_TEST = "cargo x ci e2e --test tests::e2e::"
REMOTE_BUILD = "cargo x remote-test --build"
REMOTE_TEST = "cargo x remote-test --test"


class TestRunner(unittest.TestCase):
    def gates(self, *args, fail=()):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "scripts").mkdir()
            script = shutil.copy(SCRIPT, root / "scripts")
            # Keep real Cargo and Docker out of reach, even if a command changes.
            for tool in ("dirname", "date", "mkdir", "tee", "grep", "head"):
                (root / tool).symlink_to(shutil.which(tool))
            result = subprocess.run(
                [
                    shutil.which("bash"),
                    "-c",
                    r"""
                    record() {
                        echo "$*" >> calls
                        if grep -Fxq "$*" <<< "$FAIL"; then
                            echo "error: $* failed" >&2
                            return 17
                        fi
                    }
                    cargo() { record cargo "$@"; }
                    docker() { record docker "$@"; }
                    source "$0" "$@"
                    """,
                    script,
                    *args,
                ],
                env={"PATH": temp, "FAIL": "\n".join(fail)},
                cwd=root,
                capture_output=True,
                text=True,
            )
            self.assertEqual(result.returncode, int(bool(fail)), result.stdout + result.stderr)
            (summary,) = root.glob("target/test-logs/*/summary.txt")
            return (root / "calls").read_text().splitlines(), summary.read_text()

    def test_default_runs_the_merge_checks_without_containers(self):
        calls, _ = self.gates()
        self.assertEqual(calls, ["cargo x build", CHECK])

    def test_ignored_suites_run_only_with_their_fixtures(self):
        calls, _ = self.gates("--skip-build", "--with-ignored")
        self.assertEqual(calls, [CHECK, E2E_BUILD, E2E_UP, E2E_TEST, REMOTE_BUILD, REMOTE_TEST])

    def test_each_suite_can_run_independently(self):
        calls, _ = self.gates("--skip-build", "--with-e2e")
        self.assertEqual(calls, [CHECK, E2E_BUILD, E2E_UP, E2E_TEST])
        calls, _ = self.gates("--skip-build", "--with-remote")
        self.assertEqual(calls, [CHECK, REMOTE_BUILD, REMOTE_TEST])

    def test_failed_build_skips_the_guest_and_its_tests(self):
        calls, summary = self.gates("--with-ignored", fail=(E2E_BUILD,))
        self.assertEqual(calls, ["cargo x build", CHECK, E2E_BUILD, REMOTE_BUILD, REMOTE_TEST])
        self.assertIn("SKIP  e2e-up", summary)
        self.assertIn("SKIP  e2e ", summary)

    def test_reports_each_failure_and_continues_independent_work(self):
        failures = ("cargo x build", E2E_UP, REMOTE_BUILD)
        calls, summary = self.gates("--with-e2e", "--with-remote", fail=failures)
        self.assertEqual(calls, ["cargo x build", CHECK, E2E_BUILD, E2E_UP, REMOTE_BUILD])
        for command in failures:
            self.assertIn(f"error: {command} failed", summary)
        self.assertIn("SKIP  e2e ", summary)
        self.assertIn("SKIP  remote-test ", summary)
