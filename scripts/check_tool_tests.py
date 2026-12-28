"""Require a passing result for each historical Python and Deno regression."""

from collections import Counter
from pathlib import Path
import subprocess
import sys
import tomllib
import unittest
import xml.etree.ElementTree as ET


def required(kind):
    with Path("docs/ci-history.toml").open("rb") as stream:
        checks = tomllib.load(stream)["checks"]
    return {key.removeprefix(kind + ".") for key in checks if key.startswith(kind + ".")}


def verify(expected, passed):
    counts = Counter(passed)
    missing = sorted(name for name in expected if counts[name] != 1)
    if missing:
        raise SystemExit("Missing, skipped or ambiguous regression tests\n" + "\n".join(missing))


def deno_results(report):
    for case in ET.parse(report).iter("testcase"):
        if not any(case.find(tag) is not None for tag in ("skipped", "failure", "error")):
            path = Path("extensions") / case.attrib["classname"]
            yield f"{path}::{case.attrib['name']}"


def run_file(path):
    passed = []

    class Results(unittest.TextTestResult):
        def addSuccess(self, test):
            super().addSuccess(test)
            passed.append(f"{path}::{test.id().rsplit('.', 1)[-1]}")

    runner = unittest.TextTestRunner(resultclass=Results)
    run = unittest.main(module=None, argv=["unittest", path], testRunner=runner, exit=False)
    if not run.result.wasSuccessful():
        raise SystemExit(1)
    verify({name for name in required("python") if name.startswith(path + "::")}, passed)


def run_python(files):
    # The opt-in smoke fixture requires a signed-in Swamp and Agenda.
    selected = [path for path in files if not path.endswith("/test_swamp_smoke.py")]
    missing = {name.split("::", 1)[0] for name in required("python")} - set(selected)
    if missing:
        raise SystemExit(f"Missing Python regression suites {sorted(missing)}")
    # Several suites change process state. Keep the original per-file isolation.
    for path in selected:
        subprocess.run([sys.executable, "-B", "-m", "scripts.check_tool_tests", "file", path], check=True)


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["python", *files]:
            run_python(files)
        case ["file", path]:
            run_file(path)
        case ["deno", report]:
            verify(required("deno"), deno_results(report))
        case _:
            raise SystemExit("expected python FILE... or deno REPORT")
