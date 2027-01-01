import io
from contextlib import chdir
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from scripts import check_tool_tests as checks


class ToolTests(unittest.TestCase):
    def test_a_skipped_or_duplicated_case_cannot_count_as_passing(self):
        report = io.StringIO("""
        <testsuites>
          <testsuite>
            <testcase classname="./unit/example.ts" name="passing"/>
            <testcase classname="./unit/example.ts" name="filtered"><skipped/></testcase>
            <testcase classname="./unit/example.ts" name="broken"><failure/></testcase>
          </testsuite>
        </testsuites>
        """)
        passed = list(checks.deno_results(report))
        self.assertEqual(passed, ["extensions/unit/example.ts::passing"])
        checks.verify(set(passed), passed)
        for results in [[], passed + passed, ["extensions/unit/moved.ts::passing"]]:
            with self.assertRaisesRegex(SystemExit, "unit/example.ts::passing"):
                checks.verify(set(passed), results)

    def test_discovery_runs_each_suite_except_signed_in_smoke(self):
        with tempfile.TemporaryDirectory() as root, chdir(root):
            suites = ["scripts/a/b/unit/test_nested.py", "scripts/unit/test_top.py"]
            for name in [*suites, "scripts/unit/test_swamp_smoke.py", "scripts/test_other.py"]:
                path = Path(name)
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
            with patch.object(checks, "required", return_value=set()), patch("subprocess.run") as run:
                run.return_value.returncode = 0
                checks.run_python([])
            self.assertEqual([call.args[0][-1] for call in run.call_args_list],
                             [*suites, "src/unit/native_terminal/test_forward.py"])

    def test_missing_and_failed_suites_are_reported_together(self):
        files = ["first.py", "passing.py", "last.py"]
        with (
            patch.object(checks, "required", return_value={"missing.py::test_example"}),
            patch("subprocess.run") as run,
        ):
            run.side_effect = [subprocess.CompletedProcess([], code) for code in (1, 0, 2)]
            with self.assertRaises(SystemExit) as error:
                checks.run_python(files)
        for name in ("missing.py", "first.py", "last.py"):
            self.assertIn(name, str(error.exception))
        self.assertNotIn("passing.py", str(error.exception))
