import io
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

    def test_a_python_module_missing_from_the_job_is_reported_before_running(self):
        with patch.object(checks, "required", return_value={"suite.py::test_example"}):
            with self.assertRaisesRegex(SystemExit, "suite.py"):
                checks.run_python([])
