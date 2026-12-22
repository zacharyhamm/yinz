#!/usr/bin/env python3
"""Submit one lifecycle worker's evidence and confirm acceptance in one step.

Run with ``python3 -I``. Standard library only. The helper is bound to the task
whose private assignment directory it is given: the Swamp behavior and control
directory come from that directory's ``target.json``, never from the command
line, and nothing is sent unless every assignment file matches its manifest and
the target's assignment digest equals ``--assignment-digest``.

Exit codes: 0 accepted; 1 rejected, superseded or error; 2 refused before
sending anything; 3 (``--status`` only) still open.
"""

from __future__ import annotations

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shlex
import signal
import socket
import stat
import subprocess
import sys
import time

TARGET_KEYS = {"protocol", "taskId", "role", "behaviorName", "controlDir", "assignmentDigest"}
ROLES = {
    "triage", "plan", "review_plan", "implement", "review_code", "review_ux",
    "plan_review_fixes", "implement_review_fixes",
}
FILE_NAMES = {
    "target": "target.json",
    "snapshot": "snapshot.json",
    "packet": "packet.json",
    "template": "evidence-template.json",
    "schema": "evidence-schema.json",
    "helper": "submit_evidence.py",
    "verificationLogs": "verification.log",
    "baseline": "baseline.json",
    "featureDiff": "feature.diff",
    "delta": "delta.diff",
}
REQUIRED_FILES = {"target", "snapshot", "packet", "template", "schema"}
UUID = re.compile(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
DIGEST = re.compile(r"^[0-9a-f]{64}$")
# A shell configured for a remote Swamp server must not redirect this task.
SWAMP_ENVIRONMENT = ("SWAMP_SERVE_URL", "SWAMP_SERVER_URL", "SWAMP_REPO_DIR", "SWAMP_WORKFLOWS_DIR")
OUTPUT_LIMIT = 4000
SOCKET = ".submit.sock"
MAX_REQUEST = 16 * 1024 * 1024
IDENTITY = ("taskId", "assignmentDigest", "role")


class Refused(Exception):
    """A check failed before anything was sent (exit 2)."""


def emit(value: dict) -> None:
    print(json.dumps(value, sort_keys=True), flush=True)


def load_target(task_dir: Path, digest: str, manifest_hash: str | None) -> tuple[dict, bool]:
    target, needs_controller = verify_manifest(task_dir, manifest_hash)
    if not isinstance(target, dict) or set(target) != TARGET_KEYS:
        raise Refused("target.json must contain exactly " + ", ".join(sorted(TARGET_KEYS)))
    task_id = target["taskId"]
    if target["protocol"] != 1:
        raise Refused("Unsupported submission protocol in target.json")
    if not isinstance(task_id, str) or not UUID.match(task_id):
        raise Refused("target.json taskId is not a UUID")
    if target["behaviorName"] != f"issue-evidence-{task_id}":
        raise Refused("target.json behaviorName does not belong to its task")
    if task_dir.name != task_id:
        raise Refused("The task directory does not belong to target.json's task")
    if target["role"] not in ROLES:
        raise Refused("target.json names an unknown role")
    if not isinstance(target["controlDir"], str) or not os.path.isabs(target["controlDir"]):
        raise Refused("target.json controlDir must be an absolute path")
    if not isinstance(target["assignmentDigest"], str) or not DIGEST.match(target["assignmentDigest"]):
        raise Refused("target.json assignmentDigest is malformed")
    if target["assignmentDigest"] != digest:
        raise Refused("--assignment-digest does not match this task's assignment; nothing was sent")
    return target, needs_controller


def verify_manifest(task_dir: Path, expected_hash: str | None) -> tuple[dict, bool]:
    try:
        data = (task_dir / "manifest.json").read_bytes()
        if expected_hash is not None and hashlib.sha256(data).hexdigest() != expected_hash:
            raise Refused("manifest.json differs from the controller's assignment")
        manifest = json.loads(data)
    except (OSError, ValueError) as error:
        raise Refused(f"Cannot read assignment manifest: {error}") from error
    if not isinstance(manifest, dict) or set(manifest) != {"version", "directory", "files"} or manifest["version"] != 1:
        raise Refused("manifest.json is not a version 1 assignment manifest")
    if manifest["directory"] != str(task_dir):
        raise Refused("manifest.json does not belong to this assignment directory")
    files = manifest["files"]
    if not isinstance(files, dict) or not REQUIRED_FILES <= set(files) or not set(files) <= set(FILE_NAMES):
        raise Refused("manifest.json lists unexpected assignment files")
    target = None
    for key, entry in sorted(files.items()):
        name = FILE_NAMES[key]
        if not isinstance(entry, dict) or set(entry) != {"path", "sha256", "bytes"} or entry["path"] != str(task_dir / name):
            raise Refused(f"manifest.json entry {key} is malformed")
        try:
            data = (task_dir / name).read_bytes()
        except OSError as error:
            raise Refused(f"Assignment file {name} is unreadable: {error}") from error
        if len(data) != entry["bytes"] or hashlib.sha256(data).hexdigest() != entry["sha256"]:
            raise Refused(f"Assignment file {name} differs from its manifest; nothing was sent")
        if key == "target":
            try:
                target = json.loads(data)
            except ValueError as error:
                raise Refused(f"Cannot read assignment target: {error}") from error
    # Only sandboxed AGY assignments carry their own copy of this helper.
    return target, "helper" in files


def load_evidence(source: str, target: dict) -> dict:
    try:
        text = sys.stdin.read() if source == "-" else Path(source).read_text()
        value = json.loads(text)
    except (OSError, ValueError) as error:
        raise Refused(f"Cannot read evidence JSON: {error}") from error
    return envelope_for(value, target)


def envelope_for(value, target: dict) -> dict:
    if not isinstance(value, dict):
        raise Refused("Evidence must be a JSON object {role, evidence}")
    unknown = set(value) - {"role", "evidence", "taskId", "assignmentDigest"}
    if unknown:
        raise Refused("Evidence has unexpected keys: " + ", ".join(sorted(unknown)))
    if value.get("role") != target["role"]:
        raise Refused(f"Evidence role must be {target['role']!r} for this task")
    if not isinstance(value.get("evidence"), dict):
        raise Refused("Evidence must contain an evidence object")
    for key in ("taskId", "assignmentDigest"):
        if key in value and value[key] != target[key]:
            raise Refused(f"Evidence {key} does not match this task")
    return {
        "taskId": target["taskId"],
        "assignmentDigest": target["assignmentDigest"],
        "role": target["role"],
        "evidence": value["evidence"],
    }


def commands(target: dict) -> tuple[list[str], list[str]]:
    repo = ["--repo-dir", target["controlDir"]]
    submit = ["swamp", "behavior", "run", target["behaviorName"], "submit", *repo, "--stdin", "--literal-inputs", "--json"]
    query_text = f'behavior("{target["behaviorName"]}") && name == "submission"'
    query = ["swamp", "data", "query", query_text, *repo, "--select", "content", "--single", "--json"]
    return submit, query


def environment() -> dict:
    return {key: value for key, value in os.environ.items() if key not in SWAMP_ENVIRONMENT}


def run(command: list[str], stdin: str | None = None) -> subprocess.CompletedProcess:
    # A command without input never inherits ours: an open caller pipe would
    # otherwise block a child that reads stdin until the timeout.
    source = {"input": stdin} if stdin is not None else {"stdin": subprocess.DEVNULL}
    try:
        return subprocess.run(command, **source, text=True, capture_output=True, env=environment(), timeout=600)
    except (OSError, subprocess.TimeoutExpired) as error:
        return subprocess.CompletedProcess(command, 1, "", str(error))


def error_message(result: subprocess.CompletedProcess) -> str:
    raw = (result.stdout + ("\n" if result.stdout and result.stderr else "") + result.stderr).strip()
    for text in (result.stdout, result.stderr, raw):
        try:
            value = json.loads(text)
        except ValueError:
            continue
        if isinstance(value, dict):
            error = value.get("error")
            if isinstance(error, dict) and isinstance(error.get("message"), str):
                return error["message"]
            if isinstance(error, str):
                return error
            if isinstance(value.get("message"), str):
                return value["message"]
    return raw[-OUTPUT_LIMIT:] or f"exit {result.returncode}"


def query_submission(target: dict):
    """Returns (status, submission or None, error or None)."""
    result = run(commands(target)[1])
    if result.returncode != 0:
        return "unknown", None, error_message(result)
    try:
        submission = json.loads(result.stdout)
    except ValueError:
        return "unknown", None, "Swamp returned no submission JSON: " + result.stdout.strip()[-OUTPUT_LIMIT:]
    if not isinstance(submission, dict) or submission.get("status") not in ("open", "accepted", "superseded"):
        return "unknown", None, "The submission slot has an unknown shape"
    return submission["status"], submission, None


def accepted_line(target: dict, submission: dict):
    receipt = submission.get("receipt")
    if (
        submission.get("status") != "accepted" or not isinstance(receipt, dict)
        or receipt.get("taskId") != target["taskId"]
        or receipt.get("assignmentDigest") != target["assignmentDigest"]
    ):
        return None
    return {
        "status": "accepted",
        "taskId": target["taskId"],
        "role": target["role"],
        "assignmentDigest": target["assignmentDigest"],
        "payloadDigest": receipt.get("payloadDigest"),
        "acceptedAt": receipt.get("acceptedAt"),
    }


def status(target: dict) -> tuple[int, dict]:
    state, submission, error = query_submission(target)
    line = accepted_line(target, submission) if submission else None
    if line:
        return 0, line
    if state == "open":
        return 3, {"status": "open", "taskId": target["taskId"], "role": target["role"]}
    return 1, {"status": state if state == "superseded" else "error", "error": error or f"Submission is {state} without this task's receipt", "submission": state}


def submit(target: dict, envelope: dict) -> tuple[int, dict]:
    result = run(commands(target)[0], json.dumps(envelope))
    if result.returncode != 0 and (result.stdout or result.stderr):
        sys.stderr.write(result.stdout + result.stderr)
    state, submission, query_error = query_submission(target)
    line = accepted_line(target, submission) if submission else None
    # Success needs both: an accepted receipt seen after a failed submit is a
    # conflict with earlier evidence (or a lost acknowledgement), never this one.
    if result.returncode == 0 and line:
        return 0, line
    if result.returncode != 0:
        error = error_message(result)
    elif query_error:
        error = "Submitted, but acceptance could not be confirmed: " + query_error + ". Rerun with --status."
    else:
        error = f"Submit returned without this task's accepted receipt (submission is {state})"
    return 1, {"status": "rejected", "error": error, "submission": state}


def serve(task_dir: Path, target: dict, manifest_hash: str) -> int:
    """Let a sandboxed worker submit to exactly this slot while its controller waits."""
    # Unwind subprocess.run so it kills and waits for Swamp before releasing the lock.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    directory = os.open(task_dir, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(directory)
        if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != 0o700:
            raise Refused("The submission directory must be private and owned locally")
        # Only one controller may replace a socket left behind after a crash.
        fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with socket.socket(socket.AF_UNIX) as listener:
            # A relative name fits the socket path limit. Run Swamp from the controller checkout.
            with contextlib.chdir(directory):
                if Path(SOCKET).is_socket():
                    os.unlink(SOCKET)
                listener.bind(SOCKET)
            try:
                listener.listen()
                sys.stdout.buffer.write(b"\x01")
                sys.stdout.flush()
                while sys.stdin not in select.select([sys.stdin, listener], [], [])[0]:
                    connection, _ = listener.accept()
                    with connection:
                        answer(connection, task_dir, target, manifest_hash)
            finally:
                os.unlink(SOCKET, dir_fd=directory)
    finally:
        os.close(directory)
    return 0


def answer(connection: socket.socket, task_dir: Path, target: dict, manifest_hash: str) -> None:
    # No commands, paths, environment or behavior names come from the worker.
    connection.settimeout(10)
    try:
        with connection.makefile("rb") as stream:
            request = stream.readline(MAX_REQUEST + 1)
        if not request.endswith(b"\n") or len(request) > MAX_REQUEST:
            raise Refused("Incomplete or oversized evidence request")
        value = json.loads(request)
        if not isinstance(value, dict) or any(value.get(key) != target[key] for key in IDENTITY):
            raise Refused("Evidence request belongs to another assignment")
        verify_manifest(task_dir, manifest_hash)
        result = status(target) if set(value) == set(IDENTITY) else submit(target, envelope_for(value, target))
    except (Refused, OSError, ValueError, RecursionError) as error:
        result = 2, {"status": "refused", "error": str(error)}
    # Losing the caller cannot undo an accepted submission or stop the next query.
    with contextlib.suppress(OSError):
        connection.sendall(json.dumps(result).encode())


def controller_result(task_dir: Path, target: dict, envelope: dict | None) -> tuple[int, dict] | None:
    try:
        info = (task_dir / SOCKET).lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISSOCK(info.st_mode) or info.st_uid != os.getuid():
        raise ValueError("Unexpected submission socket")
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(10)
        try:
            with contextlib.chdir(task_dir):
                connection.connect(SOCKET)
        except (FileNotFoundError, ConnectionRefusedError):
            return None  # Only retry before any request bytes have been sent.
        connection.settimeout(1210)  # One submit and one query, each bounded at 600 seconds.
        request = envelope or {key: target[key] for key in IDENTITY}
        connection.sendall(json.dumps(request).encode() + b"\n")
        with connection.makefile("rb") as stream:
            result = json.loads(stream.read(MAX_REQUEST))
        if not isinstance(result, list) or len(result) != 2 or not isinstance(result[1], dict):
            raise ValueError("Invalid controller response")
        code, reply = result
        if type(code) is not int or code not in (0, 1, 2, 3):
            raise ValueError("Invalid controller result code")
        if code == 0 and (reply.get("status") != "accepted" or any(
            reply.get(key) != target[key] for key in IDENTITY
        )):
            raise ValueError("Controller receipt does not match this task")
        return code, reply


def print_commands(target: dict, task_dir: Path) -> int:
    submit_command, query_command = commands(target)
    prefix = ["env"] + [part for name in SWAMP_ENVIRONMENT for part in ("-u", name)]
    envelope = {"taskId": target["taskId"], "assignmentDigest": target["assignmentDigest"], "role": target["role"], "evidence": "<the evidence object>"}
    print("# Write this envelope, with your evidence object, to a file outside the source tree:")
    print("# " + json.dumps(envelope))
    print(f"# Start from {task_dir / FILE_NAMES['template']} (its evidence value) and {task_dir / FILE_NAMES['schema']}.")
    print(shlex.join(prefix + submit_command) + " < ENVELOPE.json")
    print("# Acceptance, including after a lost acknowledgement:")
    print(shlex.join(prefix + query_command))
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Submit this task's lifecycle evidence and confirm acceptance.")
    parser.add_argument("--task-dir", required=True, help="this task's private assignment directory")
    parser.add_argument("--assignment-digest", required=True, help="the assignment digest from the task prompt")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("evidence", nargs="?", help="evidence JSON {role, evidence}, or - for stdin")
    mode.add_argument("--status", action="store_true", help="report acceptance without submitting")
    mode.add_argument("--print-commands", action="store_true", help="print the equivalent swamp commands; send nothing")
    mode.add_argument("--serve", metavar="MANIFEST_SHA256", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    try:
        if not DIGEST.match(args.assignment_digest):
            raise Refused("--assignment-digest must be 64 lowercase hex characters")
        try:
            task_dir = Path(args.task_dir).resolve(strict=True)
        except OSError as error:
            raise Refused(f"Task directory does not exist: {error}") from error
        if not task_dir.is_dir():
            raise Refused("Task directory is not a directory")
        target, needs_controller = load_target(task_dir, args.assignment_digest, args.serve)
        if args.serve is not None:
            return serve(task_dir, target, args.serve)
        if args.print_commands:
            return print_commands(target, task_dir)
        envelope = None if args.status else load_evidence(args.evidence, target)
    except (Refused, OSError) as error:
        sys.stderr.write(f"{error}\n")
        emit({"status": "refused", "error": str(error)})
        return 2
    try:
        deadline = time.monotonic() + 600
        result = controller_result(task_dir, target, envelope)
        if needs_controller and result is None:
            print("Waiting for the lifecycle controller to resume this task.", file=sys.stderr, flush=True)
            while result is None:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    emit({"status": "error", "error": "Controller unavailable. Resume this task and retry the helper."})
                    return 1
                time.sleep(min(1, remaining))
                result = controller_result(task_dir, target, envelope)
    except (OSError, ValueError, RecursionError) as error:
        emit({"status": "error", "error": f"Controller response unavailable: {error}. Check --status."})
        return 1
    code, reply = result or (status(target) if envelope is None else submit(target, envelope))
    emit(reply)
    return code


if __name__ == "__main__":
    sys.exit(main())
