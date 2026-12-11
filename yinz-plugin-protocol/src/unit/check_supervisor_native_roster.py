"""Require the complete supervisor acceptance matrix to be runnable."""

import argparse
import json
import subprocess
import sys


EXPECTED = {
    "retire_live",
    "retire_natural_unobserved",
    "retire_natural_observed",
    "drop_live",
    "drop_natural_unobserved",
    "drop_natural_observed",
}


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate Nextest JSON key {key!r}")
        result[key] = value
    return result


def check_roster(listing):
    suites = [
        suite
        for suite in listing["rust-suites"].values()
        if suite["package-name"] == "yinz-plugin-protocol"
        and suite["binary-name"] == "supervisor_native"
        and suite["kind"] == "test"
    ]
    if len(suites) != 1 or suites[0]["status"] != "listed":
        raise ValueError("expected one listed yinz-plugin-protocol supervisor_native suite")
    cases = suites[0]["testcases"]
    missing = EXPECTED - cases.keys()
    ignored = set()
    filtered = set()
    runnable = set()
    for name, case in cases.items():
        is_ignored = case["ignored"]
        match = case["filter-match"]["status"]
        if case["kind"] != "test" or type(is_ignored) is not bool or match not in ("matches", "mismatch"):
            raise ValueError(f"invalid Nextest case record for {name!r}")
        if is_ignored:
            ignored.add(name)
        if match != "matches":
            filtered.add(name)
        if not is_ignored and match == "matches":
            runnable.add(name)
    if runnable != EXPECTED:
        raise ValueError(
            f"missing={sorted(missing)} ignored={sorted(ignored & EXPECTED)} "
            f"filtered={sorted(filtered & EXPECTED)} unexpected={sorted(runnable - EXPECTED)}"
        )
    return sorted(runnable)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("filterset", help="the filterset passed to the native test run")
    args = parser.parse_args()
    try:
        listing = subprocess.run(
            [
                "cargo", "nextest", "list", "--locked", "--offline", "--profile", "unit",
                "-p", "yinz-plugin-protocol", "--no-default-features",
                "--features", "process-supervisor,test-support", "--test", "supervisor_native",
                "-E", args.filterset, "--run-ignored", "default", "--message-format", "json",
            ],
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        )
        names = check_roster(json.loads(listing.stdout, object_pairs_hook=unique_object))
    except (OSError, subprocess.CalledProcessError, ValueError, KeyError, TypeError, AttributeError) as error:
        sys.exit(f"supervisor_native roster check failed: {error}")
    print("Runnable supervisor_native tests: " + ", ".join(names))


if __name__ == "__main__":
    main()
