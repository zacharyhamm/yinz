"""Read-only preflight before xtask can regenerate either IPC contract."""
import argparse
import os
import subprocess
import sys
from pathlib import Path


def check(directory, include):
    source = Path(directory)
    output = Path(include)
    if source.is_symlink() or not source.is_dir() or output.is_symlink() or not output.is_file():
        raise SystemExit(f"invalid IPC contract paths {source}, {output}")
    generated = output.stat().st_mtime_ns
    schemas = [p for p in source.iterdir() if p.suffix == ".proto"]
    if not schemas:
        raise SystemExit(f"no immediate schemas in {source}")
    for schema in schemas:
        if schema.is_symlink() or not schema.is_file():
            raise SystemExit(f"invalid schema {schema}")
        if schema.stat().st_mtime_ns > generated:
            raise SystemExit(f"{schema} is newer than {output}")
    print(f"{len(schemas)} schemas current against {output}")


def validate(command):
    if command[:4] != ["cargo", "--locked", "--offline", "x"] or command[5:8] != [
        "--", "--locked", "--offline"
    ]:
        raise SystemExit("expected locked offline cargo x invocation")
    if command[4:] == ["build", "--", "--locked", "--offline"]:
        return
    args = command[8:]
    if command[4] == "integration-test":
        if len(args) < 2 or args[0] != "--test" or args[1] not in (
                "plugin_testing", "steel_plugins", "steel_scenarios", "cli", "plugins"):
            raise SystemExit("expected focused integration target")
        args = args[2:]
    elif command[4] == "test":
        targets = {
            "xtask": ["--bin", "xtask"],
            "yinz": ["--test", "portable_cli"],
            "yinz-steel": ["--lib"],
            "yinz-plugin-protocol": ["--lib", "--features", "process-supervisor,test-support"],
            "yinz-plugin-authoring": ["--lib"],
            "yinz-plugin-host": ["--lib"],
        }
        if len(args) < 2 or args[0] != "-p" or args[1] not in targets:
            raise SystemExit("expected focused package")
        target = targets[args[1]]
        if args[1:4] == ["yinz", "--bin", "yinz"]:
            target = ["--bin", "yinz"]
            if args[4:] != [
                "-E", "test(=builtin_packaging::fixture_tests::fixture_workers_keep_state_and_reply_through_the_parent_event)",
                "--user-config-file", "none", "--run-ignored", "default", "-j", "1",
                "--no-tests", "fail", "--retries", "0",
            ]:
                raise SystemExit("expected exact builtin worker fixture")
        if args[1] == "yinz-plugin-protocol" and args[2:3] == ["--test"]:
            target = ["--test", "v1_conformance", *target[1:]]
        if args[2:2+len(target)] != target:
            raise SystemExit("expected focused target")
        args = args[2+len(target):]
    else:
        raise SystemExit("unsupported xtask command")
    if len(args) < 12 or args[0] != "-E" or "test(" not in args[1] or args[1].startswith("-"):
        raise SystemExit("expected focused test filter")
    if (args[2:7] != ["--user-config-file", "none", "--run-ignored", "default", "-j"]
            or args[7] not in ("1", "4", "16")
            or args[8:12] != ["--no-tests", "fail", "--retries", "0"]
            or args[12:] not in ([], [
                "--success-output", "immediate", "--status-level", "pass",
                "--final-status-level", "none", "--color", "never", "--show-progress", "none"
            ])):
        raise SystemExit("unexpected nextest options")


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--freshness-only", action="store_true")
    mode.add_argument("--exec-xtask", action="store_true")
    command = argv[1:] if parser.parse_args(argv[:1]).exec_xtask else None
    if command is None and len(argv) != 1:
        parser.error("unexpected arguments")
    if command is not None:
        validate(command)
        subprocess.run(["cargo", "metadata", "--locked", "--offline", "--format-version", "1"],
                       check=True, stdout=subprocess.DEVNULL)
    check("yinz-ipc/src/client_server_contract",
          "yinz-ipc/assets/prost_ipc/generated_client_server_api.rs")
    check("yinz-ipc/src/nested_session_contract",
          "yinz-host-protocol/assets/prost_nested_session/generated_nested_session_api.rs")
    if command is not None:
        sys.stdout.flush()
        sys.stderr.flush()
        os.execvp(command[0], command)


if __name__ == "__main__":
    main(sys.argv[1:])
