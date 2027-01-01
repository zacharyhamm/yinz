#!/usr/bin/env python3
"""Local Git integration for the issue lifecycle; one JSON request per process.

The repository's common Git directory holds the merge queue, merge lock and
receipts, so every worktree shares them. A merge attempt keeps its queue place
through rebase, CI and fast-forward, and holds the OS lock only to land. Closeout
uses only the worktree ownership guard and Git's native locks. No remote is consulted.
"""

from __future__ import annotations

import base64
import fcntl
import hashlib
import itertools
import json
import os
from pathlib import Path
import re
import shlex
import signal
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import ExitStack, contextmanager, nullcontext
from datetime import datetime, timezone
import uuid

if __package__:
    from . import merge_queue, resources
    from .config import concurrent_gates, verification_settings as configured_verification
    from .workspace import agenda_workspace, local_environment
else:  # Direct JSON-protocol entry point.
    import merge_queue
    import resources
    from config import concurrent_gates, verification_settings as configured_verification
    from workspace import agenda_workspace, local_environment


class LifecycleError(Exception):
    """An operation failed without discarding the user's work."""


class Cancelled(LifecycleError):
    """The caller cancelled the active operation."""


class QueueTimeout(LifecycleError):
    """The merge never got its turn, so the same attempt can run again."""


class Superseded(LifecycleError):
    """Main will not become the commit that this merge was rebased onto, so test it again."""


class CloseoutRejected(LifecycleError):
    """A fresh cleanup failed validation before reserving or removing anything."""

    def __init__(self, cleanup_id, message):
        super().__init__(message)
        self.cleanup_id = cleanup_id


class LockBusy(LifecycleError):
    """Optional closeout defers instead of queuing behind another Git operation."""

    def __init__(self, stage, label):
        self.stage = stage
        self.label = label
        reason = (
            "another lifecycle operation holds the brief worktree ownership guard. "
            if label == "worktree ownership" else
            "another lifecycle Git operation (possibly merge/CI) may be running. "
        )
        super().__init__(
            f"Optional closeout deferred during {stage}: {label} lock is busy; {reason}"
            "The completed outcome and recorded cleanup progress are unchanged. "
            "Let that operation finish, then retry closeout or resume-closeout."
        )


def optional_lock_stage(request):
    stages = {"receipt": "merge-receipt validation", "closeout-preview": "cleanup preview",
              "closeout-cleanup": "Git cleanup"}
    if "failIfBusy" not in request:
        return None
    if type(request["failIfBusy"]) is not bool or request.get("action") not in stages:
        raise LifecycleError("failIfBusy must be a boolean for receipt, closeout-preview or closeout-cleanup only")
    return stages[request["action"]] if request["failIfBusy"] else None


_cancelled = False
# Set while a cancelled merge restores its worktree, which must run to completion.
_restoring = False
_lock_fds = []
_scoped_check_cancelled = None
_scoped_command = None
CI_COMMAND = ["cargo", "x", "ci", "check"]
AGENDA_LOCK_SECONDS = 10
QUEUE_WAIT_SECONDS = 14400
QUEUE_POLL_SECONDS = 0.1
# How often a running gate checks that its result can still count.
GATE_WATCH_SECONDS = 1
# Something other than the queue must be moving main after this many restarts.
RESTART_LIMIT = 10
# A hung plan check would otherwise hold the issue lock indefinitely.
CHECK_TIMEOUT_SECONDS = 3600
CI_LOG_NAME = "ci-check.log"
# Receipts and handoffs list failing tests; the log keeps every one.
FAILED_TEST_LIMIT = 50
# Flake hints compare a failed gate with this many of the newest receipts.
RECURRENCE_SCAN_LIMIT = 200
# Summaries name at most this many recurring tests, and attempts per test.
RECURRENCE_SHOWN = 3
# Verification records at most this many conflicting paths.
REBASE_PROBE_PATH_LIMIT = 100
ANSI_ESCAPE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
# `cargo x ci check` prints one marker per finished phase (xtask/src/ci.rs, phase_marker).
PHASE_MARKER = re.compile(r">> ci phase (.+): (passed|failed)")
# nextest final statuses, e.g. `FAIL [   0.019s] (1/4) yinz-server tests::name`.
NEXTEST_FAILURE = re.compile(
    r"\s*(?:TRY \d+ )?(FAIL|TIMEOUT|ABORT|LEAK-FAIL|SIG[A-Z0-9]+)\s+\[[^\]]*\]\s+(?:\([^)]*\)\s+)?(\S+)\s+(\S+)\s*"
)
# Unindented libtest results: doctests, or the fallback when nextest is missing.
LIBTEST_FAILURE = re.compile(r"test (.+?) \.\.\. FAILED")


def now():
    return datetime.now(timezone.utc).isoformat()


def cancel(_signum, _frame):
    global _cancelled
    _cancelled = True


def cancel_on_signals():
    """Stop the active command group on interruption, termination or a closed terminal."""
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        # Keep an inherited ignore, such as nohup's.
        if signal.getsignal(sig) != signal.SIG_IGN:
            signal.signal(sig, cancel)


def check_cancelled():
    if _scoped_check_cancelled is not None:
        _scoped_check_cancelled()
    if _cancelled and not _restoring:
        raise Cancelled("Operation cancelled; inspect the worktree before retrying")


def stop_process(process, *, drained=False):
    """Reap the command group before the caller releases its merge lock.

    A drained process has a pump thread reading its output, so only wait for it.
    """
    for sig, timeout in ((signal.SIGTERM, 3), (signal.SIGKILL, 3)):
        try:
            os.killpg(process.pid, sig)
        except ProcessLookupError:
            pass
        try:
            if drained:
                process.wait(timeout=timeout)
            else:
                process.communicate(timeout=timeout)
            # Descendants may outlive a shell which exits on SIGTERM.
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            return
        except subprocess.TimeoutExpired:
            continue
    if drained:
        process.wait()
    else:
        process.communicate()


def child_environment():
    environment = {**local_environment(), "GIT_EDITOR": "/usr/bin/true", "GIT_SEQUENCE_EDITOR": "/usr/bin/true"}
    for variable in (
        "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE",
    ):
        environment.pop(variable, None)
    return environment


def command(args, cwd, *, check=True, capture=True, reap_group=False, timeout=None, raw_stdout=False):
    if _scoped_command is not None:
        return _scoped_command(args, cwd, check=check, capture=capture, reap_group=reap_group, timeout=timeout)
    check_cancelled()
    # Children do not inherit stdin: every protocol request belongs to us.
    process = subprocess.Popen(
        args,
        cwd=cwd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE if capture else sys.stderr,
        stderr=subprocess.PIPE if capture else sys.stderr,
        text=not raw_stdout,
        start_new_session=True,
        pass_fds=tuple(_lock_fds),
        env=child_environment(),
    )
    deadline = None if timeout is None else time.monotonic() + timeout
    try:
        while True:
            check_cancelled()
            if deadline is not None and time.monotonic() >= deadline:
                raise subprocess.TimeoutExpired(args, timeout)
            try:
                stdout, stderr = process.communicate(timeout=0.1)
                break
            except subprocess.TimeoutExpired:
                continue
    except BaseException:
        stop_process(process)
        raise
    if reap_group:
        # A leftover descendant would hold our stderr, and with it the caller's
        # log stream, open after the command itself has exited.
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    if raw_stdout and capture:
        # NUL-delimited Git paths can contain CR, LF and arbitrary non-UTF-8 bytes.
        stdout = stdout.decode("utf-8", "surrogateescape")
        stderr = stderr.decode("utf-8", "backslashreplace")
    if check and process.returncode:
        detail = (stderr or stdout or "see command output").strip()
        raise LifecycleError(f"{' '.join(args)} failed ({process.returncode}): {detail}")
    if not (raw_stdout and capture):
        stdout = (stdout or "").strip()
    return process.returncode, stdout, (stderr or "").strip()


def copy_output(source, log, log_errors):
    """Copy a command's output to the log and to our stderr until end of file.

    The log is the durable record, so a closed or broken stderr stops only the
    stream, never the copy or the drain that keeps the command from blocking.
    """
    stream = getattr(sys.stderr, "buffer", None)
    try:
        while chunk := os.read(source.fileno(), 65536):
            try:
                log.write(chunk)
                log.flush()
            except (OSError, ValueError) as error:
                if not log_errors:
                    log_errors.append(error)
            if stream is not None:
                try:
                    stream.write(chunk)
                    stream.flush()
                except (OSError, ValueError):
                    stream = None
    except (OSError, ValueError) as error:
        log_errors.append(error)
    finally:
        source.close()


def wait_for_command(process, timeout=None, watch=None):
    """Wait for a command with inherited or separately drained output. `watch` can raise to stop it."""
    deadline = None if timeout is None else time.monotonic() + timeout
    try:
        while True:
            check_cancelled()
            if watch is not None:
                watch()
            try:
                return process.wait(timeout=0.1)
            except subprocess.TimeoutExpired:
                if deadline is not None and time.monotonic() >= deadline:
                    raise subprocess.TimeoutExpired(process.args, timeout)
    except BaseException:
        stop_process(process, drained=True)
        raise


def run_logged(args, cwd, log, *, timeout=None, require_complete_log=False, watch=None):
    """Run a command, streaming its combined output to stderr and to log.

    Returns the exit code. Cancellation, or an error from `watch`, stops the
    command's process group and keeps the partial log.
    """
    check_cancelled()
    with log.open("wb") as file:
        process = subprocess.Popen(
            args,
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            pass_fds=tuple(_lock_fds),
            env=child_environment(),
        )
        log_errors = []
        pump = threading.Thread(target=copy_output, args=(process.stdout, file, log_errors), daemon=True)
        pump.start()
        try:
            wait_for_command(process, timeout, watch)
        finally:
            # A leftover descendant would hold the pipe, and with it the pump, open.
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            pump.join(timeout=10)
            if pump.is_alive() and not require_complete_log:
                print(f"Output of {' '.join(args)} is still held open; the log may be incomplete",
                      file=sys.stderr, flush=True)
        if require_complete_log:
            check_cancelled()
            if pump.is_alive():
                raise LifecycleError("Timed out draining the focused check log")
            if log_errors:
                raise LifecycleError(f"Cannot retain the focused check log: {log_errors[0]}")
            os.fsync(file.fileno())
    return process.returncode


def summarize_ci_log(log, returncode):
    """Extract per-phase results and failing tests from a merge-gate log."""
    phases = []
    tests = []
    seen = set()
    last = ""
    try:
        with log.open(encoding="utf-8", errors="replace") as file:
            for raw in file:
                line = ANSI_ESCAPE.sub("", raw).rstrip("\r\n")
                if line.strip():
                    last = line.strip()
                if marker := PHASE_MARKER.fullmatch(line):
                    phases.append({"name": marker[1], "status": marker[2]})
                    continue
                if failure := NEXTEST_FAILURE.fullmatch(line):
                    name = f"{failure[2]} {failure[3]}"
                elif failure := LIBTEST_FAILURE.fullmatch(line):
                    name = failure[1]
                else:
                    continue
                # nextest repeats each failure in its final summary.
                if name not in seen:
                    seen.add(name)
                    tests.append(name)
    except FileNotFoundError:
        pass
    failed = [phase["name"] for phase in phases if phase["status"] == "failed"]
    parts = []
    if failed:
        parts.append("phases failed: " + ", ".join(failed))
    elif phases:
        parts.append(f"{len(phases)} phases passed")
    if tests:
        shown = ", ".join(tests[:5])
        parts.append(f"tests: {shown}" + (f" (+{len(tests) - 5} more)" if len(tests) > 5 else ""))
    if not phases:
        parts.append("no phase results" + (f"; last output: {last[:200]}" if last else ""))
    parts.append("interrupted" if returncode is None else f"exit {returncode}")
    result = {
        "exitCode": returncode,
        "phases": phases,
        "failedTests": tests[:FAILED_TEST_LIMIT],
        "summary": "; ".join(parts),
    }
    if len(tests) > FAILED_TEST_LIMIT:
        result["failedTestsTruncated"] = len(tests) - FAILED_TEST_LIMIT
    return result


def previous_attempts(receipts, issue_key, current):
    """Summaries of this issue's earlier failed attempts, oldest first."""
    found = []
    for candidate in sorted(receipts.glob("*.json")):
        if candidate.stem == current:
            continue
        try:
            value = json.loads(candidate.read_text())
        except (OSError, ValueError) as error:
            print(f"Skipping unreadable merge receipt {candidate.name}: {error}", file=sys.stderr, flush=True)
            continue
        if not isinstance(value, dict) or value.get("issueKey") != issue_key or value.get("status") != "failed":
            continue
        ci = value.get("ci") if isinstance(value.get("ci"), dict) else {}
        found.append({
            "attemptId": value.get("attemptId", candidate.stem),
            "timestamp": value.get("timestamp"),
            "failure": value.get("failure"),
            "ci": {key: ci[key] for key in ("status", "summary", "log", "exitCode", "phases", "failedTests") if key in ci},
        })
    return sorted(found, key=lambda entry: str(entry.get("timestamp") or ""))


def recurring_test_failures(receipts, current, failed_tests):
    """Earlier attempts, of any issue, whose merge gate failed the same tests.

    Scans the newest RECURRENCE_SCAN_LIMIT receipts, whatever their status: a
    merged receipt can still record a test that failed and passed on retry.
    Returns one entry per recurring test in failed_tests order, newest attempt first.
    """
    wanted = set(failed_tests)
    if not wanted:
        return []
    candidates = []
    for candidate in receipts.glob("*.json"):
        if candidate.stem == current:
            continue
        try:
            candidates.append((candidate.stat().st_mtime, candidate))
        except OSError:
            continue  # Replaced or removed while scanning.
    candidates.sort(key=lambda entry: entry[0], reverse=True)
    found = {}
    for _, candidate in candidates[:RECURRENCE_SCAN_LIMIT]:
        try:
            value = json.loads(candidate.read_text())
        except (OSError, ValueError) as error:
            print(f"Skipping unreadable merge receipt {candidate.name}: {error}", file=sys.stderr, flush=True)
            continue
        if not isinstance(value, dict):
            print(f"Skipping malformed merge receipt {candidate.name}", file=sys.stderr, flush=True)
            continue
        ci = value.get("ci")
        tests = ci.get("failedTests") if isinstance(ci, dict) else None
        if not is_text_list(tests):
            continue
        attempt = {key: value.get(key) for key in ("issueKey", "status", "timestamp")}
        attempt["attemptId"] = value.get("attemptId", candidate.stem)
        for name in wanted.intersection(tests):
            found.setdefault(name, []).append(attempt)
    return [
        {"name": name, "attempts": sorted(found[name], key=lambda entry: str(entry.get("timestamp") or ""),
                                          reverse=True)}
        for name in dict.fromkeys(failed_tests) if name in found
    ]


def describe_recurrence(recurring):
    parts = []
    for entry in recurring[:RECURRENCE_SHOWN]:
        attempts = entry["attempts"]
        shown = ", ".join(f"{attempt.get('issueKey')} {attempt.get('attemptId')}"
                          for attempt in attempts[:RECURRENCE_SHOWN])
        more = f" +{len(attempts) - RECURRENCE_SHOWN} more" if len(attempts) > RECURRENCE_SHOWN else ""
        noun = "attempt" if len(attempts) == 1 else "attempts"
        parts.append(f"{entry['name']} (also failed in {len(attempts)} earlier {noun}: {shown}{more})")
    extra = f" (+{len(recurring) - RECURRENCE_SHOWN} more tests)" if len(recurring) > RECURRENCE_SHOWN else ""
    return "recurring: " + "; ".join(parts) + extra


def annotate_recurrence(ci, receipts, current):
    """Add recurring-test evidence to a gate result; never raises."""
    try:
        recurring = recurring_test_failures(receipts, current, ci.get("failedTests") or [])
        if recurring:
            ci["recurringTests"] = recurring
            ci["summary"] = f"{ci.get('summary') or ''}; {describe_recurrence(recurring)}".lstrip("; ")
    except Exception as error:  # A hint must never mask the gate result.
        print(f"Cannot compare earlier attempts: {error}", file=sys.stderr, flush=True)


def git(path, *args, check=True):
    return command(["git", "-C", str(path), *args], path, check=check)


def text_field(request, name):
    value = request.get(name)
    if not isinstance(value, str) or not value.strip() or "\x00" in value:
        raise LifecycleError(f"{name} must be a nonempty string")
    return value


def canonical_repo(path):
    path = Path(path).resolve(strict=True)
    top = Path(git(path, "rev-parse", "--show-toplevel")[1]).resolve(strict=True)
    common = git(top, "rev-parse", "--path-format=absolute", "--git-common-dir")[1]
    return top, Path(common).resolve(strict=True)


def inspect(request):
    repo, common = canonical_repo(text_field(request, "repoPath"))
    worktree, other_common = canonical_repo(request.get("worktree", str(repo)))
    if other_common != common:
        raise LifecycleError("The worktree belongs to another Git repository")
    branch = git(worktree, "symbolic-ref", "--quiet", "--short", "HEAD", check=False)[1]
    return {
        "commonDir": str(common),
        "worktree": str(worktree),
        "branch": branch,
        "head": git(worktree, "rev-parse", "HEAD")[1],
        "main": git(repo, "rev-parse", "refs/heads/main")[1],
        "clean": not git(worktree, "status", "--porcelain", "--untracked-files=all")[1]
        and not unfinished_operation(worktree),
    }


def review_context(request):
    """Capture immutable endpoints and complete diffs; never substitute a missing object."""
    state = inspect(request)
    worktree = Path(state["worktree"])
    head = state["head"]
    if request.get("head") != head:
        raise LifecycleError("Review HEAD changed before baseline capture")

    def commit(value):
        if not isinstance(value, str) or not re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", value):
            raise LifecycleError("Review baseline requires full Git object IDs")
        code, resolved, _ = git(worktree, "rev-parse", "--verify", value + "^{commit}", check=False)
        if code or resolved != value:
            raise LifecycleError(f"Required review baseline object is unavailable: {value}")
        return value

    def capture_diff(before, after):
        # Git can classify non-UTF-8 files without NUL as text. Preserve every
        # byte rather than failing decoding or replacing source evidence.
        with tempfile.TemporaryDirectory(prefix="yinz-review-diff-") as directory:
            output = Path(directory) / "feature.diff"
            git(worktree, "diff", "--no-ext-diff", "--no-textconv", "--binary",
                "--output=" + str(output), before, after, "--")
            data = output.read_bytes()
        try:
            return data.decode("utf-8"), "utf8"
        except UnicodeDecodeError:
            return base64.b64encode(data).decode("ascii"), "base64"

    def changed_paths(before, after):
        # Read raw bytes: -z output is unquoted, and command() strips text.
        with tempfile.TemporaryDirectory(prefix="yinz-review-paths-") as directory:
            output = Path(directory) / "paths"
            git(worktree, "diff", "--no-ext-diff", "--name-only", "-z",
                "--output=" + str(output), before, after, "--")
            data = output.read_bytes()
        return sorted({name.decode("utf-8", "replace") for name in data.split(b"\0") if name})

    pinned = request.get("baseline")
    main = commit(pinned["main"] if pinned else state["main"])
    commit(head)
    merge_base = git(worktree, "merge-base", main, head)[1]
    commit(merge_base)
    if pinned and (pinned.get("head") != head or pinned.get("mergeBase") != merge_base):
        raise LifecycleError("Technical/UX baseline no longer matches reviewed HEAD")
    feature_diff, feature_encoding = capture_diff(merge_base, head)
    result = {
        "main": main, "mergeBase": merge_base, "head": head,
        "featureDiff": feature_diff, "featureDiffEncoding": feature_encoding,
        "ancestry": "initial", "baselineChanged": False, "baselineComparison": "initial", "limitations": [],
    }
    previous = request.get("previous")
    if previous:
        previous_head = previous.get("head")
        result["previousHead"] = previous_head
        if previous.get("main") and previous.get("mergeBase"):
            result["baselineChanged"] = previous["main"] != main or previous["mergeBase"] != merge_base
            result["baselineComparison"] = "changed" if result["baselineChanged"] else "same"
        else:
            result["baselineComparison"] = "unknown"
            result["limitations"].append("Prior baseline identity was not recorded; baseline changes cannot be established.")
        try:
            commit(previous_head)
        except LifecycleError:
            result["ancestry"] = "missing"
            result["limitations"].append("Prior commit unavailable; endpoint delta and advisory reuse assistance disabled. Review the complete available feature diff.")
        else:
            result["ancestry"] = "same" if previous_head == head else (
                "descendant" if git(worktree, "merge-base", "--is-ancestor", previous_head, head, check=False)[0] == 0 else "divergent")
            start = previous_head
            if result["ancestry"] == "divergent":
                replay = clean_replay(worktree, previous, merge_base, head) if request.get("compareReplay") else None
                if replay:
                    result["replay"] = replay
                    start = replay["rebased"]
                else:
                    result["limitations"].append("Divergent history without a proven clean replay. Review the full feature.")
            result["delta"], result["deltaEncoding"] = capture_diff(start, head)
            # Bounds a delta re-review's new findings to what the repair changed.
            result["deltaPaths"] = changed_paths(start, head)
    if pinned and state["main"] != main:
        result["limitations"].append("Local main moved after technical dispatch; UX retains the captured technical baseline.")
    if inspect(request)["head"] != head:
        raise LifecycleError("Review HEAD changed during baseline capture")
    return result


def branch_name(repo, branch):
    if branch == "main" or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._/-]*", branch):
        raise LifecycleError("The issue branch must be a safe local branch other than main")
    git(repo, "check-ref-format", "--branch", branch)


def unfinished_operation(path):
    for operation in ("rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"):
        marker = Path(git(path, "rev-parse", "--git-path", operation)[1])
        if not marker.is_absolute():
            marker = path / marker
        if marker.exists():
            return operation
    return None


def clean(path, *, optional_locks=True):
    options = () if optional_locks else ("--no-optional-locks",)
    changes = git(path, *options, "status", "--porcelain", "--untracked-files=all")[1]
    if changes:
        raise LifecycleError(f"Worktree is not clean: {path}\n{changes}")
    operation = unfinished_operation(path)
    if operation:
        raise LifecycleError(f"Unfinished Git operation in {path}: {operation}")


def prepare(request):
    repo, common = canonical_repo(text_field(request, "repoPath"))
    desired = Path(text_field(request, "worktree"))
    if not desired.is_absolute():
        raise LifecycleError("worktree must be an absolute path")
    desired = desired.resolve()
    branch = text_field(request, "branch")
    issue_key = text_field(request, "issueKey")
    branch_name(repo, branch)
    with merge_lock(common, 60, name="worktree-ownership", label="worktree ownership") as directory:
        owners = read_owners(directory)
        assert_not_closing(owners, issue_key, str(desired), branch)
        assert_owner(owners, issue_key, str(desired), branch)
        if desired.exists():
            state = inspect({**request, "worktree": str(desired)})
            if Path(state["worktree"]) != desired or state["branch"] != branch:
                raise LifecycleError("Existing worktree does not match the requested branch and path")
        else:
            if git(repo, "show-ref", "--verify", "--quiet", f"refs/heads/{branch}", check=False)[0] == 0:
                raise LifecycleError("Branch already exists; supply its existing worktree to adopt it")
            desired.parent.mkdir(parents=True, exist_ok=True)
            git(repo, "worktree", "add", "-b", branch, str(desired), "refs/heads/main")
            state = inspect(request)
        owner = {"issueKey": issue_key, "worktree": str(desired), "branch": branch}

        def superseded(entry):
            # The full entry supersedes this issue's start claim on the same worktree.
            return entry == owner or (
                "branch" not in entry and entry["issueKey"] == issue_key and entry["worktree"] == str(desired)
            )

        if owner not in owners or any(superseded(entry) and entry != owner for entry in owners):
            owners = [entry for entry in owners if not superseded(entry)] + [owner]
            save_receipt(directory / "worktree-owners.json", {"owners": owners})
        return state


def claim_target(request):
    _, common = canonical_repo(text_field(request, "repoPath"))
    worktree, other_common = canonical_repo(text_field(request, "worktree"))
    if other_common != common:
        raise LifecycleError("The worktree belongs to another Git repository")
    return common, worktree, text_field(request, "issueKey")


@contextmanager
def issue_lock(directory, issue_key, *, blocking=True):
    """Hold the same exclusive lock as withIssue, or yield False on a nonblocking miss."""
    issues = directory / "issues"
    issues.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256(issue_key.encode()).hexdigest()
    with (issues / f"{digest}.lock").open("a+") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX if blocking else fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if blocking:
                raise
            yield False
            return
        try:
            yield True
        finally:
            fcntl.flock(lock, fcntl.LOCK_UN)


def issue_idle(directory, issue_key):
    return issue_lock(directory, issue_key, blocking=False)


def _claim_locked(directory, owners, issue_key, worktree, branch):
    """Record this issue's pending start claim; the caller holds the ownership lock.

    Refuses another issue's confirmed or prepared claim on the worktree or
    branch, reclaims pending claims of idle issues, and drops this issue's
    orphaned start claims elsewhere. A pending entry never carries a branch.
    Raises before writing anything when the claim is refused.
    """
    conflicts = [
        owner for owner in owners
        if owner["issueKey"] != issue_key
        and (owner["worktree"] == str(worktree) or owner.get("branch") == branch)
    ]
    for owner in conflicts:
        if not owner.get("pending"):
            raise LifecycleError(
                f"Worktree or branch already belongs to issue {owner['issueKey']} at {owner['worktree']}"
            )
    with ExitStack() as held:
        # flock is per open file, so lock each owning issue once.
        for owner_key in dict.fromkeys(owner["issueKey"] for owner in conflicts):
            if not held.enter_context(issue_idle(directory, owner_key)):
                raise LifecycleError(
                    f"Worktree is being claimed by issue {owner_key}'s start in progress; retry later"
                )
        # Start claims only when no state exists, under the issue lock, so this
        # issue's start claims elsewhere are orphans from a failed state save.
        kept = [
            owner for owner in owners
            if owner not in conflicts
            and not (owner["issueKey"] == issue_key and "branch" not in owner
                     and owner["worktree"] != str(worktree))
        ]
        if not any(owner["issueKey"] == issue_key and owner["worktree"] == str(worktree) for owner in kept):
            kept.append({"issueKey": issue_key, "worktree": str(worktree), "pending": True})
        if kept != owners:
            save_receipt(directory / "worktree-owners.json", {"owners": kept})
        for owner in conflicts:
            print(f"Reclaimed worktree {worktree} from issue {owner['issueKey']}, whose start never saved state",
                  file=sys.stderr, flush=True)
    return kept


def claim(request):
    """Reserve the worker worktree for an issue before its lifecycle state exists.

    The claim stays pending until start saves state and confirms it. Another
    issue's start reclaims a pending claim whose issue is not running, because
    that issue's start ended without saving state.
    """
    common, worktree, issue_key = claim_target(request)
    branch = git(worktree, "symbolic-ref", "--quiet", "--short", "HEAD", check=False)[1]
    if branch == "main":
        raise LifecycleError("Run start from a feature worktree, not the main checkout")
    if not branch:
        # Implementation adopts this worktree's branch; a detached HEAD has none.
        raise LifecycleError("Run start from a worktree on a feature branch, not a detached HEAD")
    with merge_lock(common, 60, name="worktree-ownership", label="worktree ownership") as directory:
        owners = read_owners(directory)
        assert_not_closing(owners, issue_key, str(worktree), branch)
        _claim_locked(directory, owners, issue_key, worktree, branch)
    return {"worktree": str(worktree)}


def primary_worktree(repo):
    """The repository's main working tree; Git always lists it first.

    Unlike main_worktree(), this does not require the checkout to be clean or
    on main: start only needs a stable location for canonical issue worktrees.
    """
    entries = git(repo, "worktree", "list", "--porcelain", "-z")[1].split("\x00\x00")
    fields = entries[0].split("\x00") if entries else []
    paths = [field[9:] for field in fields if field.startswith("worktree ")]
    if not paths:
        raise LifecycleError("Git reported no main working tree")
    if "bare" in fields:
        raise LifecycleError("The repository's main working tree is bare; cannot place issue worktrees")
    return Path(paths[0]).resolve(strict=True)


def claim_new(request):
    """Create or adopt <primary checkout>/.worktrees/issue-<item> on branch issue-<item>.

    The worktree is claimed (pending) before it is created, so an interrupted
    creation is adopted on retry and stays reclaimable until start saves state
    and confirms the claim. Refusals happen before any registry write.
    """
    repo, common = canonical_repo(text_field(request, "repoPath"))
    issue_key = text_field(request, "issueKey")
    item = request.get("itemId")
    if isinstance(item, bool) or not isinstance(item, int) or item <= 0:
        raise LifecycleError("itemId must be a positive integer")
    branch = f"issue-{item}"
    branch_name(repo, branch)
    desired = primary_worktree(repo) / ".worktrees" / branch
    if git(repo, "show-ref", "--verify", "--quiet", "refs/heads/main", check=False)[0]:
        raise LifecycleError("Local main is missing; cannot create the issue worktree")
    with merge_lock(common, 60, name="worktree-ownership", label="worktree ownership") as directory:
        owners = read_owners(directory)
        assert_not_closing(owners, issue_key, str(desired), branch)
        # Every check below runs before any write, so a refusal leaves the registry
        # and the filesystem untouched. A symlinked .worktrees or issue path would
        # place the worktree somewhere other than the canonical location.
        parent = desired.parent
        if parent.is_symlink() or (parent.exists() and parent.resolve(strict=True) != parent):
            raise LifecycleError(f"{parent} resolves elsewhere; refusing a non-canonical issue worktree")
        if desired.is_symlink():
            raise LifecycleError(f"{desired} is a symbolic link; refusing a non-canonical issue worktree")
        attach = False
        if desired.exists():
            state = inspect({"repoPath": str(repo), "worktree": str(desired)})
            if Path(state["worktree"]) != desired or state["branch"] != branch:
                raise LifecycleError(
                    f"{desired} exists but is not a worktree on branch {branch}; remove or rename it, "
                    "or run start from the worktree you intend to use"
                )
        elif git(repo, "show-ref", "--verify", "--quiet", f"refs/heads/{branch}", check=False)[0] == 0:
            # Only this issue's earlier claim-new leaves a pending claim on the
            # canonical path while it is missing: its worktree add created the
            # branch and was interrupted before the checkout existed.
            attach = {"issueKey": issue_key, "worktree": str(desired), "pending": True} in owners
            if not attach:
                raise LifecycleError(
                    f"Branch {branch} already exists without {desired}; check it out there "
                    f"(git worktree add {desired} {branch}) and rerun start, or run start from its existing worktree"
                )
        # Refuses another issue's confirmed or prepared claim on the path or branch.
        _claim_locked(directory, owners, issue_key, desired, branch)
        created = False
        if not desired.exists():
            # The pending claim is already durable: an interrupted add is adopted on
            # retry, and the claim stays reclaimable because no state was saved.
            parent.mkdir(parents=True, exist_ok=True)
            if attach:
                git(repo, "worktree", "add", str(desired), branch)
            else:
                git(repo, "worktree", "add", "-b", branch, str(desired), "refs/heads/main")
            created = True
        if desired.resolve(strict=True) != desired:
            raise LifecycleError(f"{desired} resolves elsewhere; refusing a non-canonical issue worktree")
    return {"worktree": str(desired), "branch": branch, "created": created}


def confirm(request):
    """Make an issue's start claim permanent once its lifecycle state is saved."""
    common, worktree, issue_key = claim_target(request)
    with merge_lock(common, 60, name="worktree-ownership", label="worktree ownership") as directory:
        owners = read_owners(directory)
        assert_not_closing(owners, issue_key, str(worktree))
        mine = [owner for owner in owners if owner["issueKey"] == issue_key and owner["worktree"] == str(worktree)]
        if not mine:
            holder = next((owner["issueKey"] for owner in owners if owner["worktree"] == str(worktree)), None)
            raise LifecycleError(
                f"Worktree claim for issue {issue_key} at {worktree} was lost; it may have been reclaimed"
                + (f" by issue {holder}" if holder else " by another issue")
            )
        pending = [owner for owner in mine if owner.get("pending")]
        if pending:
            kept = [owner for owner in owners if owner not in pending]
            # A prepared or already confirmed entry keeps the claim permanent by itself.
            if len(pending) == len(mine):
                kept.append({"issueKey": issue_key, "worktree": str(worktree)})
            save_receipt(directory / "worktree-owners.json", {"owners": kept})
    return {"worktree": str(worktree)}


def read_owners(directory):
    path = directory / "worktree-owners.json"
    if not path.exists():
        return []
    value = json.loads(path.read_text())
    owners = value.get("owners") if isinstance(value, dict) else None
    # A start claim omits branch; prepare replaces it with a full entry. Only a
    # start claim may be pending, until start saves state and confirms it.
    if not isinstance(owners, list) or any(
        not isinstance(owner, dict) or any(
            not isinstance(owner.get(key), str) or not owner[key]
            for key in ("issueKey", "worktree", *(("branch",) if "branch" in owner else ()))
        ) or ("pending" in owner and (owner["pending"] is not True or "branch" in owner))
        or ("cleanupId" in owner and (not isinstance(owner["cleanupId"], str) or "branch" not in owner))
        or ("bootstrapAttemptId" in owner and (
            not isinstance(owner["bootstrapAttemptId"], str)
            or not re.fullmatch(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", owner["bootstrapAttemptId"])
            or "branch" not in owner or "cleanupId" in owner
        ))
        for owner in owners
    ):
        raise LifecycleError("Invalid worktree ownership registry")
    return owners


def assert_owner(owners, issue_key, worktree, branch):
    for owner in owners:
        if "branch" not in owner:
            if owner["worktree"] == worktree and owner["issueKey"] != issue_key:
                raise LifecycleError(
                    f"Worktree already belongs to issue {owner['issueKey']} at {owner['worktree']}"
                )
        elif owner["worktree"] == worktree or owner["branch"] == branch:
            if owner != {"issueKey": issue_key, "worktree": worktree, "branch": branch}:
                raise LifecycleError(
                    f"Worktree or branch already belongs to issue {owner['issueKey']} at {owner['worktree']}"
                )


def main_worktree(repo):
    entries = git(repo, "worktree", "list", "--porcelain", "-z")[1].split("\x00\x00")
    matches = []
    for entry in entries:
        fields = entry.split("\x00")
        if "branch refs/heads/main" in fields:
            paths = [field[9:] for field in fields if field.startswith("worktree ")]
            matches.extend(Path(path).resolve(strict=True) for path in paths)
    if len(matches) != 1:
        raise LifecycleError("Local main must be checked out in exactly one worktree")
    clean(matches[0])
    return matches[0]


def digest_issue(workspace, item):
    content = {"workspace": workspace, "id": item["id"], "text": item["text"], "note": item["note"]}
    encoded = json.dumps(content, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return hashlib.sha256(encoded.encode()).hexdigest()


def agenda(args, cwd):
    """Run Agenda and return its output, waiting while another process uses its store.

    Agenda itself refuses at once, before it reads or changes anything.
    """
    deadline = time.monotonic() + AGENDA_LOCK_SECONDS
    while True:
        try:
            return command(["agenda", *args], cwd)[1]
        except LifecycleError as error:
            if "Cannot lock document" not in str(error) or time.monotonic() >= deadline:
                raise
        time.sleep(0.05)


def agenda_blocker_message(repo, workspace, item_id):
    generic = "Agenda issue is blocked by unfinished prerequisites or open child tasks"
    deadline = time.monotonic() + 2
    groups = []
    for relation in ("prerequisites", "children"):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            code, output, _ = command(
                ["agenda", "--workspace", workspace, "--json", "item", "list", "--kind", "task",
                 "--related", f"{relation}:{item_id}"], repo, check=False, timeout=remaining,
            )
        except subprocess.TimeoutExpired:
            break
        if code:
            continue
        try:
            rows = json.loads(output)["items"]
            blockers = [f"#{row['id']} {row['text']} ({row['status']})" for row in rows
                        if row["discarded_at"] is None and not row["completed"]
                        and (relation == "prerequisites" or row["status"] != "cancelled")]
        except (ValueError, KeyError, TypeError):
            continue
        if blockers:
            groups.append(f"{relation}: {', '.join(blockers)}")
    return "Agenda issue is blocked by " + "; ".join(groups) if groups else generic


def check_issue(request, repo):
    workspace = text_field(request, "agendaWorkspace")
    agenda_workspace(repo, workspace, run=lambda args: command(args, repo)[1])
    item_id = request.get("agendaItemId")
    if isinstance(item_id, bool) or not isinstance(item_id, int) or item_id <= 0:
        raise LifecycleError("agendaItemId must be a positive integer")
    output = agenda(["--workspace", workspace, "--json", "item", "show", str(item_id)], repo)
    try:
        document = json.loads(output)
        item = document["item"]
        if type(item["id"]) is not int or item["id"] != item_id:
            raise LifecycleError("Agenda returned a different item ID")
        if (
            type(item["completed"]) is not bool
            or type(item["blocked"]) is not bool
            or not isinstance(item["text"], str)
            or not item["text"]
            or not isinstance(item["note"], str)
            or not isinstance(item["assignments"], list)
            or (item["discarded_at"] is not None and type(item["discarded_at"]) is not int)
        ):
            raise LifecycleError("Agenda returned invalid task fields")
        if item["status"] not in ("pending", "in-progress", "waiting", "done", "cancelled") or item["completed"] != (item["status"] == "done"):
            raise LifecycleError("Agenda returned invalid task status or completion state")
        if item["status"] == "cancelled":
            raise LifecycleError("Agenda issue is cancelled; reopen it before continuing")
        if item["kind"] != "task" or item["completed"] or item["discarded_at"] is not None:
            raise LifecycleError("Agenda issue must be a pending, unblocked task outside Trash")
        if item["blocked"]:
            raise LifecycleError(agenda_blocker_message(repo, workspace, item_id))
        for assignment in item["assignments"]:
            if not isinstance(assignment, dict):
                raise LifecycleError("Agenda returned an invalid assignment")
            value = assignment.get("value")
            if value == "standard":
                continue
            if not isinstance(value, dict):
                raise LifecycleError("Agenda returned an invalid assignment value")
            if "date" in value:
                date = value["date"]
                if not isinstance(date, dict) or "recurrence" not in date:
                    raise LifecycleError("Agenda date assignment is missing readable recurrence")
                if date["recurrence"] is not None:
                    raise LifecycleError("Recurring Agenda tasks cannot be development issues")
            elif "text" not in value and "number" not in value:
                raise LifecycleError("Agenda returned an invalid assignment value")
        if digest_issue(workspace, item) != text_field(request, "issueDigest"):
            raise LifecycleError("Agenda issue description changed; reassess the plan before merging")
    except (KeyError, TypeError, ValueError) as error:
        raise LifecycleError(f"Invalid Agenda response: {error}") from error


def configured_workspace(request):
    repo = text_field(request, "repoPath")
    return {"workspace": agenda_workspace(
        repo, request.get("expectedWorkspace"), run=lambda args: command(args, repo)[1])}


def isolated_build_dir(worktree, root, value):
    """True when Cargo gives this worktree its own build directory for this setting."""
    if "{workspace-path-hash}" in value:
        return True
    # Any other template, such as {cargo-cache-home}, is the same for every worktree.
    if "{" in value.replace("{workspace-root}", ""):
        return False
    path = root / value.replace("{workspace-root}", str(worktree))
    return path.resolve().is_relative_to(worktree.resolve())


def isolated_target(worktree):
    if any(os.environ.get(name) for name in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR")):
        raise LifecycleError("Unset Cargo target directory overrides before integration")
    target = worktree / "target"
    if target.is_symlink() or (target.exists() and not target.is_dir()):
        raise LifecycleError("The worktree needs its own real target directory")
    # Cargo merges scalar settings from the nearest configuration first, then
    # ancestors and Cargo home. Shadowed target settings do not affect isolation.
    import tomllib
    locations = [path / ".cargo" for path in (worktree, *worktree.parents)]
    locations.append(worktree / Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))))
    effective = {}
    for location in dict.fromkeys(locations):
        # Cargo prefers the legacy filename when both files exist.
        for filename in ("config", "config.toml"):
            config = location / filename
            if not config.is_file():
                continue
            try:
                build = tomllib.loads(config.read_text()).get("build", {})
                if not isinstance(build, dict):
                    raise ValueError("build must be a table")
                for key in ("target-dir", "build-dir"):
                    value = build.get(key)
                    if value is None:
                        continue
                    if not isinstance(value, str):
                        raise ValueError(f"build.{key} must be a string")
                    effective.setdefault(key, (config, location.parent, value))
            except (OSError, ValueError) as error:
                raise LifecycleError(f"Cannot inspect Cargo config {config}: {error}") from error
            break
    if value := os.environ.get("CARGO_BUILD_BUILD_DIR"):
        # The environment overrides every configuration file, relative to where Cargo runs.
        effective["build-dir"] = ("CARGO_BUILD_BUILD_DIR", worktree, value)
    for key, (source, root, value) in effective.items():
        if key == "build-dir":
            isolated = isolated_build_dir(worktree, root, value)
        else:
            isolated = (root / value).resolve() == target.resolve()
        if not isolated:
            raise LifecycleError(f"Cargo {key} override in {source} would break build isolation")


@contextmanager
def merge_lock(common, wait_seconds=14400, *, name="merge", label="repository merge", busy_stage=None):
    directory = common / "yinz-lifecycle"
    directory.mkdir(exist_ok=True)
    # Keep this inode permanently: unlinking a lock path creates two lock domains.
    with (directory / f"{name}.lock").open("a+") as lock:
        waiting = False
        deadline = time.monotonic() + wait_seconds
        while True:
            check_cancelled()
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if busy_stage is not None:
                    raise LockBusy(busy_stage, label)
                if time.monotonic() >= deadline:
                    raise LifecycleError(f"Timed out waiting for the {label} lock; retry later")
                if not waiting:
                    print(f"Waiting for the {label} lock", file=sys.stderr, flush=True)
                    waiting = True
                time.sleep(0.05)
        try:
            _lock_fds.append(lock.fileno())
            print(f"Acquired the {label} lock", file=sys.stderr, flush=True)
            yield directory
        finally:
            _lock_fds.pop()
            fcntl.flock(lock, fcntl.LOCK_UN)


def attempt_path(directory, request, *, create=True):
    attempt = text_field(request, "attemptId")
    try:
        if str(uuid.UUID(attempt)) != attempt:
            raise ValueError("must use canonical lowercase UUID spelling")
    except ValueError as error:
        raise LifecycleError(f"Invalid attemptId: {error}") from error
    receipts = directory / "merges"
    if create:
        receipts.mkdir(exist_ok=True)
    return receipts / f"{attempt}.json"


def attempt_log(path):
    """The merge-gate log beside an attempt's receipt."""
    directory = path.with_suffix("")
    directory.mkdir(exist_ok=True)
    return directory / CI_LOG_NAME


def save_receipt(path, receipt):
    receipt["timestamp"] = now()
    fd, temporary = tempfile.mkstemp(prefix=".receipt-", dir=path.parent)
    try:
        with os.fdopen(fd, "w") as file:
            json.dump(receipt, file, ensure_ascii=False, sort_keys=True)
            file.write("\n")
            file.flush()
            os.fsync(file.fileno())
        os.replace(temporary, path)
        directory = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def reconcile(repo, path):
    receipt = json.loads(path.read_text())
    validate_receipt(receipt)
    candidate = receipt.get("rebasedCommit")
    if receipt["status"] in ("verified", "merged") and candidate:
        contained = git(repo, "merge-base", "--is-ancestor", candidate, "refs/heads/main", check=False)[0] == 0
        if receipt["status"] == "merged" and not contained:
            raise LifecycleError("Recorded merge is no longer contained in local main")
        if contained and receipt["status"] == "verified":
            receipt.update(status="merged", mergedCommit=candidate, mergedAt=now())
            save_receipt(path, receipt)
    return receipt


def is_text_list(value):
    return isinstance(value, list) and all(isinstance(entry, str) for entry in value)


def valid_argv(argv):
    return (
        is_text_list(argv) and bool(argv) and bool(argv[0].strip())
        and all("\x00" not in arg for arg in argv)
    )


def focused_spec(gate):
    if not isinstance(gate, dict):
        raise LifecycleError("Invalid focused merge gate")
    request = text_field(gate, "request")
    verification = text_field(gate, "verificationId")
    try:
        if str(uuid.UUID(verification)) != verification:
            raise ValueError("must use canonical lowercase UUID spelling")
    except ValueError as error:
        raise LifecycleError(f"Invalid focused verificationId: {error}") from error
    checks = gate.get("checks")
    if not isinstance(checks, list) or not checks or any(
        not isinstance(check, dict) or set(check) != {"id", "command", "covers"}
        or not isinstance(check["id"], str) or not check["id"].strip()
        or not valid_argv(check["command"])
        or not is_text_list(check["covers"]) or not check["covers"]
        or any(not step.strip() for step in check["covers"])
        for check in checks
    ):
        raise LifecycleError("Focused merge requires ordered approved check specs")
    return {"request": request, "verificationId": verification, "checks": checks}


def validate_ci_details(ci):
    """Type-check the optional merge-gate details; older receipts omit them."""
    if not isinstance(ci, dict):
        raise LifecycleError("Merge receipt has an invalid CI result")
    for key, check in (
        ("log", lambda value: isinstance(value, str) and bool(value)),
        ("summary", lambda value: isinstance(value, str)),
        ("exitCode", lambda value: value is None or type(value) is int),
        ("failedTests", is_text_list),
        ("failedTestsTruncated", lambda value: type(value) is int and value > 0),
        ("recurringTests", lambda value: isinstance(value, list) and all(
            isinstance(entry, dict) and isinstance(entry.get("name"), str)
            and isinstance(entry.get("attempts"), list) for entry in value)),
        ("phases", lambda value: isinstance(value, list) and all(
            isinstance(phase, dict) and set(phase) == {"name", "status"} and isinstance(phase["name"], str)
            and phase["status"] in ("passed", "failed") for phase in value)),
    ):
        if key in ci and not check(ci[key]):
            raise LifecycleError(f"Merge receipt has an invalid CI {key}")


def validate_receipt(receipt):
    if not isinstance(receipt, dict) or receipt.get("status") not in ("verified", "merged", "failed"):
        raise LifecycleError("Invalid merge receipt status")
    if "ci" in receipt:
        validate_ci_details(receipt["ci"])
    history = receipt.get("previousAttempts", [])
    if not isinstance(history, list) or any(
        not isinstance(entry, dict) or not isinstance(entry.get("attemptId"), str) for entry in history
    ):
        raise LifecycleError("Merge receipt has an invalid attempt history")
    for entry in history:
        if "ci" in entry:
            validate_ci_details(entry["ci"])
    ci = receipt.get("ci", {})
    passed = receipt["status"] in ("verified", "merged")
    if ci.get("mode") == "focused":
        spec = focused_spec(ci)
        outcomes = ci.get("outcomes")
        if not isinstance(outcomes, list) or len(outcomes) > len(spec["checks"]):
            raise LifecycleError("Invalid focused check outcomes")
        for outcome in outcomes:
            if not isinstance(outcome, dict) or "exitCode" not in outcome or (
                outcome["exitCode"] is not None and type(outcome["exitCode"]) is not int
            ):
                raise LifecycleError("Invalid focused check exit code")
            text_field(outcome, "log")
            if "failure" in outcome:
                text_field(outcome, "failure")
        if passed and (
            ci.get("status") != "passed" or len(outcomes) != len(spec["checks"])
            or any(outcome["exitCode"] != 0 or "failure" in outcome for outcome in outcomes)
            or receipt.get("bootstrapPin") is not None
            or (receipt["status"] == "merged" and receipt.get("mergedCommit") != receipt.get("rebasedCommit"))
        ):
            raise LifecycleError("Merge receipt has no complete focused check pass at the candidate")
        if not passed and ci.get("status") not in ("not_run", "failed"):
            raise LifecycleError("Invalid failed focused merge result")
    elif passed:
        if ci.get("command") != CI_COMMAND or ci.get("status") not in ("passed", "skipped"):
            raise LifecycleError("Merge receipt has no valid CI result")
        if ci["status"] == "skipped" and (not isinstance(ci.get("request"), str) or not ci["request"].strip()):
            raise LifecycleError("Merge receipt skips CI without an explicit request")
    if passed:
        for field in ("baseCommit", "originalCommit", "rebasedCommit"):
            if not isinstance(receipt.get(field), str) or not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", receipt[field]):
                raise LifecycleError(f"Invalid commit in merge receipt: {field}")
        if receipt["rebasedCommit"] == receipt["baseCommit"]:
            raise LifecycleError("Merge receipt contains no changes beyond main")


def receipt_action(request):
    busy_stage = optional_lock_stage(request)
    repo, common = canonical_repo(text_field(request, "repoPath"))
    directory = common / "yinz-lifecycle"
    directory.mkdir(exist_ok=True)
    require_unfenced(directory, request)
    path = attempt_path(directory, request)
    failed_only = request.get("failedOnly") is True
    # Terminal receipts are published atomically. Neither drive nor repair
    # should wait for the next queued merge's gate to read one.
    if path.is_file():
        receipt = json.loads(path.read_text())
        validate_receipt(receipt)
        if receipt["status"] == "failed":
            return receipt
        if failed_only:
            return {"status": "not_failed", "attemptId": request["attemptId"]}
        if receipt["status"] == "merged":
            return reconcile(repo, path)  # Check containment in local main.
    elif failed_only:
        return {"status": "missing", "attemptId": request["attemptId"]}
    if merge_queue.dead_places(directory):
        # A killed merge can leave this issue's worktree on its unlanded candidate.
        with queue_lock(common, busy_stage):
            clear_abandoned_places(directory)
    # Re-read under the lock before reporting absence or upgrading verified to merged.
    with merge_lock(common, busy_stage=busy_stage):
        if not path.is_file():
            return {"status": "missing", "attemptId": request["attemptId"]}
        return reconcile(repo, path)


def current_branch(worktree):
    """The checked-out branch, or an empty string on a detached HEAD."""
    return git(worktree, "symbolic-ref", "--quiet", "--short", "HEAD", check=False)[1]


def check_verified_worktree(worktree, receipt, *, detached=False):
    clean(worktree)
    if current_branch(worktree) != ("" if detached else receipt["branch"]):
        raise LifecycleError("Issue worktree changed branches during integration")
    if git(worktree, "rev-parse", "HEAD")[1] != receipt["rebasedCommit"]:
        raise LifecycleError("Issue HEAD changed during integration")


def require_same_base(main, receipt):
    if main != receipt["baseCommit"]:
        raise LifecycleError("Local main changed during integration; rebase and verify a new attempt")


def check_base(repo, receipt):
    require_same_base(git(repo, "rev-parse", "refs/heads/main")[1], receipt)


def describe_conflict(probe, receipt):
    paths = ", ".join(
        path if path.startswith(("b'", 'b"')) else json.dumps(path, ensure_ascii=False)
        for path in probe["paths"]
    )
    location = f" in {paths}" if paths else ""
    return (
        f"Issue {receipt['originalCommit']} has rebase conflicts with local main {probe['main']}"
        f"{location} ({probe.get('pathsTruncated', 0)} paths omitted)"
    )


def finish_merge(request, repo, worktree, path, receipt):
    validate_receipt(receipt)
    check_issue(request, repo)
    check_verified_worktree(worktree, receipt)
    target = main_worktree(repo)
    check_base(repo, receipt)
    # Git updates the ref with its own compare-and-swap lock. ff-only additionally
    # refuses a conflicting manual main update outside the lifecycle's lock.
    git(target, "merge", "--ff-only", "--no-edit", receipt["rebasedCommit"])
    receipt.update(status="merged", mergedCommit=receipt["rebasedCommit"], mergedAt=now())
    save_receipt(path, receipt)
    return receipt


def run_focused_gate(worktree, path, receipt, *, detached, watch):
    ci = receipt["ci"]
    ci["status"] = "running"
    for index, check in enumerate(ci["checks"], 1):
        check_verified_worktree(worktree, receipt, detached=detached)
        isolated_target(worktree)
        log = attempt_log(path).with_name(f"focused-check-{index}.log")
        argv = check["command"]
        description = f"Focused check {check['id']} at {receipt['rebasedCommit']}: {shlex.join(argv)}"
        outcome = {"exitCode": None, "log": str(log)}
        ci["outcomes"].append(outcome)
        try:
            print(f"$ {description}", file=sys.stderr, flush=True)
            outcome["exitCode"] = run_logged(
                argv, worktree, log, timeout=CHECK_TIMEOUT_SECONDS, require_complete_log=True, watch=watch,
            )
            if outcome["exitCode"] != 0:
                raise LifecycleError(f"exit {outcome['exitCode']}")
            check_verified_worktree(worktree, receipt, detached=detached)
            isolated_target(worktree)
        except BaseException as error:
            outcome["failure"] = str(error) or type(error).__name__
            summary = f"{description} failed: {outcome['failure']}"
            ci.update(summary=summary, exitCode=outcome["exitCode"], log=str(log))
            if isinstance(error, (Cancelled, Superseded)):
                raise
            if isinstance(error, (LifecycleError, OSError, subprocess.TimeoutExpired)):
                raise LifecycleError(f"{summary}; log: {log}") from error
            raise
    ci["status"] = "passed"


def queue_lock(common, busy_stage=None):
    """Guard joining the queue and clearing abandoned places. Reading the queue needs no lock."""
    return merge_lock(common, 60, name="merge-queue", label="merge queue", busy_stage=busy_stage)


@contextmanager
def restoring():
    """Let worktree repairs finish even if the merge was cancelled."""
    global _restoring
    previous, _restoring = _restoring, True
    try:
        yield
    finally:
        _restoring = previous


def put_back(worktree, receipt):
    """Return a worktree from its candidate to the issue branch at the reviewed commit.

    Git refuses if that would overwrite uncommitted changes. A commit made on a
    detached candidate stays in the worktree's reflog.
    """
    if unfinished_operation(worktree) in ("rebase-merge", "rebase-apply"):
        git(worktree, "rebase", "--abort")
    if not current_branch(worktree):
        git(worktree, "switch", "--no-guess", receipt["branch"])
    elif git(worktree, "rev-parse", "HEAD")[1] == receipt.get("rebasedCommit"):
        git(worktree, "reset", "--keep", receipt["originalCommit"])
    check_verified_worktree(worktree, {**receipt, "rebasedCommit": receipt["originalCommit"]})


def attach_branch(worktree, receipt):
    """Move the issue branch from the reviewed commit to the candidate its worktree has checked out."""
    ref = f"refs/heads/{receipt['branch']}"
    # Fails if anything else moved the branch.
    git(worktree, "update-ref", ref, receipt["rebasedCommit"], receipt["originalCommit"])
    git(worktree, "symbolic-ref", "HEAD", ref)


def clear_abandoned_places(directory):
    """Forget merges whose processes died. The caller holds the queue lock.

    A merge that died while stacked left its worktree detached on a candidate
    that may never land. Its branch still names the reviewed commit.
    """
    for details in merge_queue.abandoned(directory):
        try:
            worktree = Path(details["worktree"]) if details.get("worktree") else None
            if worktree is not None and worktree.is_dir() and not current_branch(worktree):
                # Someone may have changed files or continued a rebase since the merge died.
                clean(worktree)
                put_back(worktree, details)
                print(f"Returned {worktree} to {details['branch']} after its merge died", file=sys.stderr, flush=True)
        except Cancelled:
            raise
        except (LifecycleError, OSError) as error:
            print(f"Cannot restore {details['worktree']} after its merge died: {error}", file=sys.stderr, flush=True)


class QueuedMerge:
    """One merge attempt: wait for a turn, test a candidate and land it in queue order.

    The first merge in the queue rebases its issue branch onto main. The second
    can test at the same time, on the first one's candidate. It is then stacked:
    its worktree has a detached HEAD, because an issue branch must never contain
    another issue's unlanded commits. If the first merge doesn't land, the
    second one's result means nothing, so it starts again from the reviewed commit.
    """

    def __init__(self, request, repo, common, path, state, place, *, skip, focused):
        self.request, self.repo, self.common, self.path, self.place = request, repo, common, path, place
        self.skip, self.focused = skip, focused
        self.worktree = Path(state["worktree"])
        self.gates = 1 if skip else concurrent_gates(repo)
        self.base = state["main"]
        self.stacked = False
        # A candidate this branch conflicts with. Wait to see whether it lands.
        self.unusable = None
        # The worktree may differ from the reviewed commit.
        self.moved = False
        # From rebase to gate result, an interruption fails the attempt.
        self.testing = False
        self.restarts = []
        self.result = {
            "attemptId": request["attemptId"],
            "issueKey": text_field(request, "issueKey"),
            "issueDigest": text_field(request, "issueDigest"),
            "agendaWorkspace": text_field(request, "agendaWorkspace"),
            "agendaItemId": request.get("agendaItemId"),
            "worktree": str(self.worktree),
            "branch": request["expectedBranch"],
            "baseCommit": self.base,
            "originalCommit": request["expectedHead"],
            "rebasedCommit": None,
            "ci": self.new_ci(),
        }
        if history := previous_attempts(path.parent, self.result["issueKey"], request["attemptId"]):
            self.result["previousAttempts"] = history

    def new_ci(self):
        if self.focused:
            return {"mode": "focused", "status": "not_run", **self.focused, "outcomes": []}
        if self.skip:
            return {"status": "skipped", "command": CI_COMMAND, "request": self.skip}
        return {"status": "not_run", "command": CI_COMMAND}

    def run(self):
        while True:
            self.base, self.stacked = self.wait_for_base()
            if self.path.exists():
                # Another process finished this attempt first.
                return resume_attempt(self.request, self.repo, self.common, self.path, self.skip, self.focused)
            try:
                try:
                    if self.test():
                        return self.land()
                except Superseded as reason:
                    self.restart(reason)
            except BaseException as error:
                self.fail(error)
                raise

    def main(self):
        return git(self.repo, "rev-parse", "refs/heads/main")[1]

    def next_base(self):
        """The commit to test on now and whether it is a candidate, or None while this merge must wait."""
        ahead = self.place.ahead()
        if not ahead:
            return self.main(), False
        candidate = ahead[-1].candidate
        # Never stack on another process running this same attempt.
        if (len(ahead) < self.gates and candidate and candidate != self.unusable
                and all(place.worktree != str(self.worktree) for place in ahead)):
            return candidate, True
        return None

    def wait_for_base(self):
        deadline = time.monotonic() + QUEUE_WAIT_SECONDS
        shown = None
        while (turn := self.next_base()) is None:
            check_cancelled()
            if time.monotonic() >= deadline:
                raise QueueTimeout("Timed out waiting in the merge queue; retry later")
            shown = self.show_wait("Waiting in the merge queue", shown)
            time.sleep(QUEUE_POLL_SECONDS)
        return turn

    def show_wait(self, message, shown):
        names = ", ".join(place.label for place in self.place.ahead())
        if names and names != shown:
            print(f"{message} behind {names}", file=sys.stderr, flush=True)
        return names

    def base_landed(self):
        """True once main is this candidate's base, False while the merge ahead can still land it."""
        ahead = self.place.ahead()
        # Read main second: a merge advances main before it gives up its place.
        if ahead and ahead[-1].candidate == self.base:
            return False
        if self.main() == self.base:
            return True
        raise Superseded("the merge ahead did not land" if self.stacked else "local main changed")

    def test(self):
        """Run the gate on a candidate. False means that the queue must be read again first."""
        request, repo, worktree, result = self.request, self.repo, self.worktree, self.result
        result.update(baseCommit=self.base, rebasedCommit=None)
        state = inspect(request)
        if state["branch"] != result["branch"] or state["head"] != result["originalCommit"]:
            raise LifecycleError("Issue branch or HEAD differs from the reviewed commit")
        isolated_target(worktree)
        clean(worktree)
        main_worktree(repo)
        check_issue(request, repo)
        # Another issue may have landed since verification. Check before reserving slots.
        if configured_verification(repo)["rebaseProbe"]:
            probe = rebase_probe({**request, "onto": self.base} if self.stacked else request)
            check_cancelled()
            if probe["status"] == "conflicts":
                if self.stacked:
                    return self.wait_out_conflict()
                if probe["main"] != self.base:
                    return False
                raise LifecycleError(describe_conflict(probe, result))
        # Wait for slots before the rebase, so cancelling the wait changes nothing.
        with nullcontext() if self.skip else resources.scheduled("merge", check_cancelled, _lock_fds):
            # Any of these may change while the merge waits.
            if self.next_base() != (self.base, self.stacked):
                return False
            check_issue(request, repo)
            check_verified_worktree(worktree, {**result, "rebasedCommit": result["originalCommit"]})
            check_cancelled()
            self.testing = self.moved = True
            if not self.rebase():
                return self.wait_out_conflict()
            check_verified_worktree(worktree, result, detached=self.stacked)
            isolated_target(worktree)
            self.place.publish(result["rebasedCommit"])
            failure = self.run_gate()
        self.testing = False
        if failure is None:
            # Only preserve reusable verification for the commit and clean
            # worktree that were checked, including changes made by CI itself.
            check_verified_worktree(worktree, result, detached=self.stacked)
        shown = None
        while not self.base_landed():
            check_cancelled()
            shown = self.show_wait(f"Gate {'failed' if failure else 'passed'}; waiting", shown)
            time.sleep(QUEUE_POLL_SECONDS)
        if failure is not None:
            raise failure
        return True

    def wait_out_conflict(self):
        """A conflict with a candidate matters only if that candidate lands."""
        print(f"{self.result['branch']} conflicts with the merge ahead; waiting to see whether that lands",
              file=sys.stderr, flush=True)
        self.unusable = self.base
        if self.moved:
            put_back(self.worktree, self.result)
        self.testing = self.moved = False
        return False

    def rebase(self):
        """Rebase onto the base. False means that a stacked rebase failed or left nothing to land."""
        worktree, result = self.worktree, self.result
        if self.stacked:
            git(worktree, "switch", "--detach", result["originalCommit"])
        try:
            git(worktree, "rebase", "--no-autostash", self.base)
        except Cancelled:
            raise
        except LifecycleError as error:
            if not self.stacked:
                raise  # Keep the conflict in the worktree for repair.
            print(error, file=sys.stderr, flush=True)
            return False
        result["rebasedCommit"] = git(worktree, "rev-parse", "HEAD")[1]
        if result["rebasedCommit"] != self.base:
            return True
        if self.stacked:
            return False
        raise LifecycleError("The issue branch has no changes beyond local main")

    def run_gate(self):
        """Return the gate's failure instead of raising it: it counts only if the base lands."""
        ci = self.result["ci"]
        next_check = 0

        def watch():
            nonlocal next_check
            if time.monotonic() >= next_check:
                self.base_landed()
                next_check = time.monotonic() + GATE_WATCH_SECONDS

        try:
            if self.focused:
                run_focused_gate(self.worktree, self.path, self.result, detached=self.stacked, watch=watch)
            elif not self.skip:
                log = attempt_log(self.path)
                ci.update(status="running", log=str(log))
                code = None
                try:
                    code = run_logged(CI_COMMAND, self.worktree, log, watch=watch)
                finally:
                    # Record what the log shows even when the gate was interrupted.
                    ci.update(summarize_ci_log(log, code))
                    annotate_recurrence(ci, self.path.parent, self.request["attemptId"])
                if code:
                    raise LifecycleError(f"{' '.join(CI_COMMAND)} failed: {ci['summary']}; log: {log}")
                ci["status"] = "passed"
        except (Cancelled, Superseded):
            raise
        except (LifecycleError, OSError) as error:
            ci["status"] = "failed"
            return error
        return None

    def land(self):
        """Fast-forward main to the tested candidate, in the only step that needs the merge lock."""
        with merge_lock(self.common) as directory:
            require_unfenced(directory, self.request)
            if self.main() != self.base:
                raise Superseded("local main changed")
            check_verified_worktree(self.worktree, self.result, detached=self.stacked)
            if self.focused:
                check_cancelled()
                validate_receipt({**self.result, "status": "verified"})
            if self.stacked:
                attach_branch(self.worktree, self.result)
                self.stacked = False
            self.result["status"] = "verified"
            save_receipt(self.path, self.result)
            return finish_merge(self.request, self.repo, self.worktree, self.path, self.result)

    def restart(self, reason):
        """Discard this round's result and return to the reviewed commit."""
        self.place.publish(None)
        self.testing = False
        ci = self.result["ci"]
        self.restarts.append({
            "at": now(), "reason": str(reason), "baseCommit": self.base,
            "rebasedCommit": self.result["rebasedCommit"],
            "ci": {**{key: ci[key] for key in ("status", "summary") if key in ci},
                   **({"status": "stopped"} if ci["status"] == "running" else {})},
        })
        print(f"Restarting the merge: {reason}", file=sys.stderr, flush=True)
        if self.moved:
            put_back(self.worktree, self.result)
            self.moved = False
        logs = self.path.with_suffix("")
        if logs.exists():
            logs.rename(logs.with_name(f"{logs.name}-restart-{len(self.restarts)}"))
        self.result.update(rebasedCommit=None, ci=self.new_ci(), restarts=self.restarts)
        if len(self.restarts) >= RESTART_LIMIT:
            raise LifecycleError(f"The merge restarted {RESTART_LIMIT} times because {reason}")

    def fail(self, error):
        """Record a failed attempt and leave its worktree ready for repair."""
        # A verified receipt is the write-ahead record for an interrupted
        # merge. Keep it so receipt reconciliation can determine the result.
        if self.result.get("status") in ("verified", "merged"):
            return
        # The merge behind can stop its gate right away.
        self.place.publish(None)
        retry = isinstance(error, Cancelled) and not self.testing
        try:
            with restoring():
                # A branch based on main keeps its rebase for the repair worker.
                if self.moved and (retry or self.stacked):
                    result = self.result
                    landed = git(self.repo, "merge-base", "--is-ancestor", self.base, "refs/heads/main", check=False)[0] == 0
                    if (landed and not retry and result["rebasedCommit"]
                            and git(self.worktree, "rev-parse", "HEAD")[1] == result["rebasedCommit"]):
                        attach_branch(self.worktree, result)
                    else:
                        put_back(self.worktree, result)
        except (LifecycleError, OSError) as problem:
            print(f"Cannot return {self.worktree} to {self.result['branch']}: {problem}", file=sys.stderr, flush=True)
        if retry:
            return  # Nothing changed, so the same attempt can run again.
        ci = self.result["ci"]
        if ci["status"] == "running" or (self.focused and ci["status"] == "passed"):
            ci["status"] = "failed"
        # The lifecycle rejects an empty failure, which would drop this evidence.
        self.result.update(status="failed", failure=str(error) or type(error).__name__)
        save_receipt(self.path, self.result)


def resume_attempt(request, repo, common, path, skip, focused):
    """Return an attempt that already landed, finish one that was verified, or refuse a failed one."""
    with merge_lock(common):
        previous = reconcile(repo, path)
        worktree = Path(inspect(request)["worktree"])
        identity = {
            "issueKey": text_field(request, "issueKey"),
            "issueDigest": text_field(request, "issueDigest"),
            "worktree": str(worktree),
            "branch": request["expectedBranch"],
            "originalCommit": request["expectedHead"],
        }
        if any(previous.get(key) != value for key, value in identity.items()):
            raise LifecycleError("Merge attempt belongs to different issue, worktree, or commit")
        previous_ci = previous.get("ci", {})
        if previous_ci.get("mode") == "focused":
            if focused_spec(previous_ci) != focused:
                raise LifecycleError("Focused verification changed for this merge attempt")
        elif focused or previous_ci.get("request") != skip:
            raise LifecycleError("The explicit CI skip request changed for this merge attempt")
        if previous["status"] == "merged":
            return previous
        if previous["status"] == "failed":
            raise LifecycleError("This attempt failed; repair the issue and create a new attempt")
        return finish_merge(request, repo, worktree, path, previous)


def integrate(request):
    repo, common = canonical_repo(text_field(request, "repoPath"))
    branch = text_field(request, "expectedBranch")
    branch_name(repo, branch)
    expected = text_field(request, "expectedHead")
    if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", expected):
        raise LifecycleError("expectedHead must be a full commit hash")
    skip = request.get("skipCiRequest")
    if skip is not None and (not isinstance(skip, str) or not skip.strip()):
        raise LifecycleError("skipCiRequest must contain the explicit user request")
    focused = focused_spec(request["focusedGate"]) if "focusedGate" in request else None
    if focused and skip:
        raise LifecycleError("A focused merge cannot use a CI waiver")
    directory = common / "yinz-lifecycle"
    directory.mkdir(exist_ok=True)
    require_unfenced(directory, request)
    path = attempt_path(directory, request)
    state = inspect(request)
    assert_owner(read_owners(directory), text_field(request, "issueKey"), state["worktree"], branch)
    if path.exists():
        return resume_attempt(request, repo, common, path, skip, focused)
    with queue_lock(common):
        clear_abandoned_places(directory)
        place = merge_queue.join(directory, {
            "label": request["issueKey"], "worktree": state["worktree"], "branch": branch, "originalCommit": expected,
        })
    # Commands inherit the place, so a killed merge keeps it until its gate has stopped.
    _lock_fds.append(place.fd)
    try:
        return QueuedMerge(request, repo, common, path, inspect(request), place, skip=skip, focused=focused).run()
    finally:
        _lock_fds.remove(place.fd)
        place.leave()


def worktree_matches(worktree, branch, head):
    """True when the worktree is still clean at the expected branch and commit."""
    try:
        clean(worktree)
        current = git(worktree, "symbolic-ref", "--quiet", "--short", "HEAD", check=False)[1]
        return current == branch and git(worktree, "rev-parse", "HEAD")[1] == head
    except Cancelled:
        raise
    except (LifecycleError, OSError):
        # An unborn HEAD, a removed worktree or a broken Git link is a change.
        return False


def run_check(request):
    """Run one approved plan check at the reviewed commit, outside the merge lock.

    A nonzero exit is a result, not a protocol failure. Output goes to stderr,
    which the caller stores as the check's log.
    """
    repo, common = canonical_repo(text_field(request, "repoPath"))
    worktree, other_common = canonical_repo(text_field(request, "worktree"))
    if other_common != common:
        raise LifecycleError("The worktree belongs to another Git repository")
    branch = text_field(request, "expectedBranch")
    branch_name(repo, branch)
    expected = text_field(request, "expectedHead")
    if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", expected):
        raise LifecycleError("expectedHead must be a full commit hash")
    argv = request.get("argv")
    if not valid_argv(argv):
        raise LifecycleError("argv must be a nonempty list of strings without NUL")
    timeout = request.get("timeoutSeconds", CHECK_TIMEOUT_SECONDS)
    if isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or not timeout > 0:
        raise LifecycleError("timeoutSeconds must be a positive number")
    with resources.scheduled("development", check_cancelled, _lock_fds):
        if git(worktree, "symbolic-ref", "--quiet", "--short", "HEAD", check=False)[1] != branch:
            raise LifecycleError("Issue worktree is not on the reviewed branch")
        if git(worktree, "rev-parse", "HEAD")[1] != expected:
            raise LifecycleError("Issue HEAD differs from the reviewed commit")
        isolated_target(worktree)
        clean(worktree)
        print(f"$ {shlex.join(argv)}", file=sys.stderr, flush=True)
        started = time.monotonic()
        timed_out = False
        try:
            code = command(argv, worktree, check=False, capture=False, reap_group=True, timeout=timeout)[0]
        except subprocess.TimeoutExpired:
            # command() has already stopped the check's whole process group.
            print(f"Timed out after {timeout:g} s; stopped the check's process group", file=sys.stderr, flush=True)
            code = None
            timed_out = True
        except OSError as error:
            # Includes ENOEXEC and E2BIG, not only a missing or non-executable file.
            print(f"Cannot start {argv[0]}: {error}", file=sys.stderr, flush=True)
            code = None
        duration = int((time.monotonic() - started) * 1000)
        print(f"exit {code} after {duration} ms", file=sys.stderr, flush=True)
    unchanged = worktree_matches(worktree, branch, expected)
    if not unchanged:
        print("The check changed the worktree, branch or HEAD", file=sys.stderr, flush=True)
    result = {"exitCode": code, "durationMs": duration, "worktreeUnchanged": unchanged}
    if timed_out:
        result["timedOut"] = True
    return result



def verification_settings_action(request):
    """Baseline checks and probe switch from this checkout's lifecycle configuration."""
    repo, _ = canonical_repo(text_field(request, "repoPath"))
    return configured_verification(repo)


OBJECT_ID = r"[0-9a-f]{40}|[0-9a-f]{64}"


class ProbeUnavailable(Exception):
    """The probe cannot predict the rebase; the merge gate stays authoritative."""


def probe_git(repo, *args, what):
    try:
        return command(["git", "-C", str(repo), *args], repo, check=False,
                       raw_stdout=args[0] == "merge-tree" and "-z" in args)
    except OSError as error:
        raise ProbeUnavailable(f"Cannot run git {what}: {error}") from error


def probe_failure(what, code, out, err, hint=""):
    lines = (err or out or f"exit {code}").strip().splitlines()
    detail = lines[0] if lines else f"exit {code}"
    detail = detail.encode("utf-8", "surrogateescape").decode("utf-8", "backslashreplace")
    return ProbeUnavailable(f"git {what} failed (exit {code}{hint}): {detail}")


def probe_path(path):
    # Reserve both bytes literal forms for escaped names, even for a filename
    # that itself looks like a bytes literal. Keep ordinary paths readable.
    if path.isprintable() and path == path.strip() and not any(c in path for c in "'\"\\"):
        return path
    return repr(path.encode("utf-8", "surrogateescape"))


def replay_commit(repo, current, current_tree, commit):
    """Cherry-pick one commit onto `current` in the object store, as rebase would.

    Returns the new (commit, tree), or the conflicting paths. A replay whose
    tree equals the current tree is dropped, like rebase drops commits that
    become empty.
    """
    what = "merge-tree --write-tree --merge-base"
    code, out, err = probe_git(repo, "merge-tree", "--write-tree", "--name-only", "--no-messages", "-z",
                               f"--merge-base={commit}^", current, commit, what=what)
    fields = out.split("\0")
    if code not in (0, 1) or not re.fullmatch(OBJECT_ID, fields[0]):
        # Exit 1 with a tree OID is a conflicted merge; an unknown object prints no tree.
        raise probe_failure(what, code, out, err, "; needs Git 2.40+ and full history")
    if code == 1:
        return None, None, list(dict.fromkeys(itertools.takewhile(bool, fields[1:])))
    tree = fields[0]
    if tree == current_tree:
        return current, current_tree, None
    # Object-only and unreachable: no ref, index or worktree changes. A fixed
    # identity and no signing keep it independent of the user's commit config.
    code, out, err = probe_git(repo, "-c", "user.name=yinz rebase probe", "-c", "user.email=probe@yinz.invalid",
                               "commit-tree", "--no-gpg-sign", "-p", current, "-m", f"rebase probe {commit}", tree,
                               what="commit-tree")
    if code or not re.fullmatch(OBJECT_ID, out):
        raise probe_failure("commit-tree", code, out, err)
    return out, tree, None


def replay_branch(repo, main, head, *, base=None, trees=None):
    """Replay the branch and optionally collect each nonempty replay's tree.

    A review proof must replay the entire recorded series, even if main
    picked a patch and later reverted it. Only the advisory probe predicts
    which patches Git will skip. A conflict at any commit stops the replay.
    """
    series = f"{base or main}..{head}"
    what = "rev-list"
    code, out, err = probe_git(repo, "rev-list", "--count", "--min-parents=2", series, what=what)
    if code or not out.isdigit():
        raise probe_failure(what, code, out, err)
    if int(out):
        raise ProbeUnavailable(f"the branch has {out} merge commit(s); only a linear branch is probed")
    picks = [series] if base else ["--cherry-pick", "--right-only", f"{main}...{head}"]
    code, out, err = probe_git(repo, "rev-list", "--reverse", "--topo-order", "--no-merges",
                               "--parents", *picks, what=what)
    if code:
        raise probe_failure(what, code, out, err)
    code, current_tree, err = probe_git(repo, "rev-parse", "--verify", f"{main}^{{tree}}", what="rev-parse")
    if code or not re.fullmatch(OBJECT_ID, current_tree):
        raise probe_failure("rev-parse", code, current_tree, err)
    current = main
    for line in out.splitlines():
        commit, *parents = line.split()
        if len(parents) != 1:
            raise ProbeUnavailable(f"commit {commit} has no parent; only a branch based on main is probed")
        previous = current_tree
        current, current_tree, paths = replay_commit(repo, current, current_tree, commit)
        if paths is not None:
            return paths
        if trees is not None and current_tree != previous:
            trees.append(current_tree)
    return None


def clean_replay(repo, previous, onto, head):
    """Find the reviewed prefix of the actual branch by exact Git tree IDs."""
    old, base = previous.get("head"), previous.get("mergeBase")
    if not all(isinstance(oid, str) and re.fullmatch(OBJECT_ID, oid) for oid in (old, base, onto, head)):
        return None
    if base == onto or old == head or git(repo, "merge-base", "--is-ancestor", base, old, check=False)[0]:
        return None
    trees = []
    try:
        if replay_branch(repo, onto, old, base=base, trees=trees) is not None or not trees:
            return None
    except ProbeUnavailable:
        return None
    # A different resolution, dropped edit or extra change in a replayed
    # commit must never acquire the old review. Later commits are the repair.
    commits = git(repo, "log", "--reverse", "--first-parent", "--no-notes", "--no-show-signature",
                  "--format=%H %T %P", f"{onto}..{head}")[1]
    tip = onto
    tree = git(repo, "rev-parse", f"{onto}^{{tree}}")[1]
    matched = 0
    for line in commits.splitlines():
        commit, candidate, *parents = line.split()
        if parents != [tip]:
            return None
        # Git preserves deliberately empty commits. They do not change the
        # reviewed tree, including at the end of the series.
        if candidate != tree:
            if matched == len(trees):
                break
            if candidate != trees[matched]:
                return None
            matched += 1
            tree = candidate
        tip = commit
    if matched == len(trees):
        return {"from": old, "base": base, "onto": onto, "rebased": tip, "tree": tree}
    return None


def review_rebase(request):
    """Only an exact, conflict-free replay with no further edits carries both reviews."""
    state = inspect(request)
    head = state["head"]
    if not state["clean"] or head != request.get("head") or state["branch"] != request.get("branch"):
        return {}
    repo = Path(state["worktree"])
    onto = git(repo, "merge-base", state["main"], head)[1]
    proof = clean_replay(repo, request["previous"], onto, head)
    if proof and proof["rebased"] == head and worktree_matches(repo, state["branch"], head):
        return {"replay": proof}
    return {}


def rebase_probe(request):
    """Report whether the reviewed commit would rebase onto local main cleanly.

    It matches `git rebase main`: the branch commits not patch-equivalent to a
    main commit are replayed one by one with merge-tree onto unreachable
    commit-tree objects. Conflicting paths come from the first commit that
    conflicts. Read-only apart from unreachable objects: it takes no lock and
    touches no worktree, index or ref. `onto` replaces main with the candidate of
    the merge ahead in the queue. Any result other than a resolved main
    hash and a completed replay is "unavailable", including a branch with merge
    commits, which is not a failure; the merge's own rebase
    stays authoritative.
    """
    repo, _ = canonical_repo(text_field(request, "repoPath"))
    head = text_field(request, "expectedHead")
    if not re.fullmatch(OBJECT_ID, head):
        raise LifecycleError("expectedHead must be a full commit hash")
    if git(repo, "cat-file", "-e", f"{head}^{{commit}}", check=False)[0]:
        raise LifecycleError("expectedHead is not a commit in this repository")
    onto = request.get("onto", "refs/heads/main")
    code, main, err = git(repo, "rev-parse", "--verify", "--quiet", f"{onto}^{{commit}}", check=False)
    if code or not re.fullmatch(OBJECT_ID, main):
        detail = (err or main or f"exit {code}").strip()
        return {"status": "unavailable", "reason": f"local main is not a commit: {detail}"[:400]}
    try:
        paths = replay_branch(repo, main, head)
    except ProbeUnavailable as error:
        return {"main": main, "status": "unavailable", "reason": str(error)[:400]}
    if paths is None:
        return {"main": main, "status": "clean"}
    result = {"main": main, "status": "conflicts",
              "paths": [probe_path(path) for path in paths[:REBASE_PROBE_PATH_LIMIT]]}
    if len(paths) > REBASE_PROBE_PATH_LIMIT:
        result["pathsTruncated"] = len(paths) - REBASE_PROBE_PATH_LIMIT
    return result


def require_unfenced(directory, request):
    implementation = request.get("implementation") or {}
    for owner in read_owners(directory):
        attempt = owner.get("bootstrapAttemptId")
        if attempt and (
            request.get("attemptId") == attempt
            or request.get("issueKey") == owner["issueKey"]
            or implementation.get("worktree") == owner["worktree"]
            or implementation.get("branch") == owner.get("branch")
        ):
            raise LifecycleError(f"Guarded attempt {attempt} retains {owner['worktree']}; "
                                 f"use pinned reconciliation or inspect {directory / 'bootstrap' / attempt}")


def bootstrap_fence(request):
    _, common = canonical_repo(text_field(request, "repoPath"))
    require_unfenced(common / "yinz-lifecycle", request)
    return {"status": "unfenced"}


def assert_not_closing(owners, issue_key, worktree, branch=None):
    for owner in owners:
        if owner.get("cleanupId") and (owner["worktree"] == worktree or owner.get("branch") == branch):
            raise LifecycleError("Worktree ownership is reserved by closeout; resume that cleanup first")


def registered_worktrees(repo):
    entries = []
    for record in git(repo, "worktree", "list", "--porcelain", "-z")[1].split("\x00\x00"):
        fields = dict(field.split(" ", 1) if " " in field else (field, "")
                      for field in record.split("\x00") if field)
        if "worktree" in fields:
            entries.append(fields)
    return entries


def filesystem_identity(path):
    stat = path.stat()
    return {"device": str(stat.st_dev), "inode": str(stat.st_ino)}


def branch_identity(common, branch):
    """Pin ref storage and reflog, including same-OID deletion/recreation on resume.

    Ref changes outside lifecycle locks are not excluded. Any storage change is
    conservatively stale; compare-and-delete still protects the final Git update.
    """
    entries = []
    loose = common / "refs" / "heads" / branch
    for path in [loose, common / "logs" / "refs" / "heads" / branch,
                 *([] if loose.exists() else [common / "packed-refs"])]:
        if path.is_symlink():
            raise LifecycleError("Closeout refuses symlinked ref storage")
        if path.exists():
            stat = path.stat()
            entries.append([str(path), stat.st_dev, stat.st_ino, stat.st_mtime_ns,
                            stat.st_ctime_ns, hashlib.sha256(path.read_bytes()).hexdigest()])
        else:
            entries.append([str(path), None])
    return hashlib.sha256(json.dumps(entries, sort_keys=True).encode()).hexdigest()


def closeout_receipt(request):
    """Validate a landed receipt without locking, writing or reconciling it."""
    repo, common = canonical_repo(text_field(request, "repoPath"))
    return closeout_merge(request, repo, common / "yinz-lifecycle")


def closeout_merge(request, repo, directory):
    path = attempt_path(directory, request, create=False)
    if not path.is_file():
        raise LifecycleError("Closeout requires a durable merged receipt")
    # Merge receipts are replaced atomically. Closeout only consumes an already
    # landed receipt; a verified receipt needs normal integration recovery first.
    receipt = json.loads(path.read_text())
    validate_receipt(receipt)
    if receipt["status"] != "merged":
        raise LifecycleError("Closeout requires a durable merged receipt; resume integration recovery before cleanup")
    if any(receipt.get(key) != text_field(request, key) for key in ("issueKey", "issueDigest", "attemptId")):
        raise LifecycleError("Closeout merge receipt does not match this issue and attempt")
    if receipt.get("mergedCommit") != receipt["rebasedCommit"]:
        raise LifecycleError("Closeout merge receipt has a different merged commit")
    if git(repo, "merge-base", "--is-ancestor", receipt["mergedCommit"], "refs/heads/main", check=False)[0] != 0:
        raise LifecycleError("Recorded merge is no longer contained in local main")
    branch_name(repo, text_field(receipt, "branch"))
    text_field(receipt, "worktree")
    return receipt


def closeout_target(request, repo, common, directory, receipt):
    desired = Path(receipt["worktree"])
    if not desired.is_absolute() or desired.resolve() != desired:
        raise LifecycleError("Closeout worktree must have its recorded canonical path")
    entries = registered_worktrees(repo)
    matches = [entry for entry in entries if Path(entry["worktree"]).resolve() == desired]
    if len(matches) != 1 or not desired.is_dir():
        raise LifecycleError("Closeout worktree is absent or not registered; cannot offer deletion")
    entry = matches[0]
    if any(key in entry for key in ("locked", "prunable", "bare")):
        raise LifecycleError("Closeout worktree is locked, prunable or bare")
    # Swamp holds the issue lock. Closeout takes only the ownership guard;
    # rebase/CI/merge can continue under the independent repository merge lock.
    # These locks do not exclude arbitrary manual Git or external processes.
    protected = [repo, common, (repo / ".swamp").resolve(), (repo / ".swamp.yaml").resolve(),
                 (repo / ".swamp" / "data").resolve(),
                 *[Path(e["worktree"]).resolve() for e in entries if e is not entry]]
    if any(target == desired or desired in target.parents for target in protected):
        raise LifecycleError("Closeout would remove the control/store, main or another worktree")
    worktree, other_common = canonical_repo(desired)
    gitdir = Path(git(worktree, "rev-parse", "--absolute-git-dir")[1]).resolve(strict=True)
    if worktree != desired or other_common != common or gitdir == common or gitdir.parent != common / "worktrees":
        raise LifecycleError("Closeout requires an exact registered linked worktree")
    branch = receipt["branch"]
    oid = entry.get("HEAD")
    if entry.get("branch") != f"refs/heads/{branch}" or not oid:
        raise LifecycleError("Closeout worktree branch or HEAD changed")
    if any(e is not entry and e.get("branch") == f"refs/heads/{branch}" for e in entries):
        raise LifecycleError("Closeout branch has another linked checkout")
    if (desired / ".git").is_symlink():
        raise LifecycleError("Closeout refuses a symlinked Git registration link")
    clean(desired)
    if git(repo, "merge-base", "--is-ancestor", oid, "refs/heads/main", check=False)[0] != 0:
        raise LifecycleError(f"Branch {branch} has unmerged commits")
    if git(repo, "rev-parse", f"refs/heads/{branch}")[1] != oid:
        raise LifecycleError("Closeout branch moved")
    owners = read_owners(directory)
    mine = {"issueKey": receipt["issueKey"], "worktree": str(desired), "branch": branch}
    matching = [owner for owner in owners if owner["worktree"] == str(desired) or owner.get("branch") == branch]
    if matching != [mine] and matching != [{**mine, "cleanupId": request.get("cleanupId")}]:
        raise LifecycleError("Closeout requires the exact prepared ownership claim")
    return {"worktree": str(desired), "branch": branch, "head": oid,
            "branchIdentity": branch_identity(common, branch),
            "gitDir": str(gitdir), "directoryIdentity": filesystem_identity(desired),
            "registrationIdentity": filesystem_identity(gitdir),
            "linkIdentity": filesystem_identity(desired / ".git"),
            "gitLink": (desired / ".git").read_text(), "owner": mine}


def closeout_preview(request):
    busy_stage = optional_lock_stage(request)
    repo, common = canonical_repo(text_field(request, "repoPath"))
    with merge_lock(common, 60, name="worktree-ownership", label="worktree ownership", busy_stage=busy_stage) as directory:
        require_unfenced(directory, request)
        receipt = closeout_merge(request, repo, directory)
        return closeout_target(request, repo, common, directory, receipt)


def closeout_cleanup_source(request, repo, directory):
    if "implementation" not in request:
        return closeout_merge(request, repo, directory)
    implementation = request["implementation"]
    head = text_field(implementation, "head")
    if not re.fullmatch(r"[0-9a-f]{40,64}", head) or git(
            repo, "merge-base", "--is-ancestor", head, "refs/heads/main", check=False)[0]:
        raise LifecycleError(f"Issue commit {head} is not merged into local main")
    branch = text_field(implementation, "branch")
    branch_name(repo, branch)
    return {"issueKey": text_field(request, "issueKey"),
            "worktree": text_field(implementation, "worktree"),
            "branch": branch}


def closeout_cleanup(request):
    busy_stage = optional_lock_stage(request)
    repo, common = canonical_repo(text_field(request, "repoPath"))
    cleanup_id = text_field(request, "cleanupId")
    if str(uuid.UUID(cleanup_id)) != cleanup_id:
        raise LifecycleError("cleanupId must be a canonical UUID")
    with merge_lock(common, 60, name="worktree-ownership", label="worktree ownership", busy_stage=busy_stage) as directory:
        require_unfenced(directory, request)
        path = directory / "closeouts" / f"{cleanup_id}.json"
        target = request.get("target")
        binding = {key: request.get(key) for key in ("issueKey", "issueDigest", "attemptId", "cleanupId")}
        try:
            contents = path.read_text()
        except FileNotFoundError:
            # Only a fresh authorization can establish that no earlier removal started.
            try:
                merge = closeout_cleanup_source(request, repo, directory)
                current = closeout_target(request, repo, common, directory, merge)
                if target is not None and current != target:
                    raise LifecycleError("Closeout offer is stale; worktree identity changed")
            except Cancelled:
                raise
            except LifecycleError as error:
                raise CloseoutRejected(cleanup_id, str(error)) from error
            saved = {**binding, "target": current, "worktree": "pending", "branch": "pending"}
            path.parent.mkdir(exist_ok=True)
            save_receipt(path, saved)
        else:
            merge = closeout_cleanup_source(request, repo, directory)
            saved = json.loads(contents)
            if any(saved.get(key) != value for key, value in binding.items()) or (target is not None and saved["target"] != target):
                raise LifecycleError("Closeout receipt belongs to another authorization or target")
        target = saved["target"]
        if target["worktree"] != merge["worktree"] or target["branch"] != merge["branch"]:
            raise LifecycleError("Closeout targets differ from the merged receipt")
        desired = Path(target["worktree"])
        branch = target["branch"]
        oid = target["head"]
        owners = read_owners(directory)
        mine = target["owner"]
        reserved = {**mine, "cleanupId": cleanup_id}
        if saved["branch"] != "removed":
            matches = [o for o in owners if o["worktree"] == str(desired) or o.get("branch") == branch]
            if matches not in ([mine], [reserved]):
                raise LifecycleError("Closeout ownership changed")
            if matches == [mine]:
                owners = [reserved if o == mine else o for o in owners]
                save_receipt(directory / "worktree-owners.json", {"owners": owners})
        # Never reconcile absence from the parent repository's HEAD.
        if desired.exists() or desired.is_symlink():
            if saved["worktree"] == "removed":
                raise LifecycleError("Closeout worktree path was reused")
            current = closeout_target(request, repo, common, directory, merge)
            if current != target:
                raise LifecycleError("Closeout worktree identity changed")
            saved["worktree"] = "removing"
            save_receipt(path, saved)
            git(repo, "worktree", "remove", "--", str(desired))
        elif saved["worktree"] not in ("removing", "removed"):
            raise LifecycleError("Worktree disappeared before closeout removal intent")
        if any(Path(e["worktree"]).resolve() == desired for e in registered_worktrees(repo)) or Path(target["gitDir"]).exists():
            raise LifecycleError("Closeout registration survived or was recreated")
        saved["worktree"] = "removed"
        save_receipt(path, saved)
        if desired.exists() or desired.is_symlink():
            raise LifecycleError("Closeout worktree path was reused before branch deletion")
        if any(e.get("branch") == f"refs/heads/{branch}" for e in registered_worktrees(repo)):
            raise LifecycleError("Closeout branch is checked out elsewhere")
        code, current, _ = git(repo, "rev-parse", "--verify", f"refs/heads/{branch}", check=False)
        if code == 0:
            if saved["branch"] == "removed" or current != oid:
                raise LifecycleError("Closeout branch moved or was recreated")
            if branch_identity(common, branch) != target["branchIdentity"]:
                raise LifecycleError("Closeout branch storage identity changed or was recreated")
            if git(repo, "merge-base", "--is-ancestor", oid, "refs/heads/main", check=False)[0] != 0:
                raise LifecycleError("Closeout branch is no longer merged in main")
            saved["branch"] = "deleting"
            save_receipt(path, saved)
            git(repo, "update-ref", "-d", f"refs/heads/{branch}", oid)
        elif saved["branch"] not in ("deleting", "removed"):
            raise LifecycleError("Branch disappeared before closeout deletion intent")
        saved["branch"] = "removed"
        save_receipt(path, saved)
        owners = read_owners(directory)
        if any(o != reserved and (o["worktree"] == str(desired) or o.get("branch") == branch) for o in owners):
            raise LifecycleError("Closeout ownership was reused")
        if reserved in owners:
            save_receipt(directory / "worktree-owners.json", {"owners": [o for o in owners if o != reserved]})
        return saved


def closeout_failure_receipt(request):
    """Return only this exact authorization's last atomic helper progress."""
    _, common = canonical_repo(text_field(request, "repoPath"))
    cleanup_id = text_field(request, "cleanupId")
    if str(uuid.UUID(cleanup_id)) != cleanup_id:
        return None
    path = common / "yinz-lifecycle" / "closeouts" / f"{cleanup_id}.json"
    if not path.is_file():
        return None
    saved = json.loads(path.read_text())
    if any(saved.get(key) != request.get(key) for key in ("issueKey", "issueDigest", "attemptId", "cleanupId")) or (
            request.get("target") is not None and saved.get("target") != request["target"]):
        return None
    return saved


def main():
    cancel_on_signals()
    request = {}
    try:
        request = json.load(sys.stdin)
        if not isinstance(request, dict):
            raise LifecycleError("Request must be a JSON object")
        actions = {"inspect": inspect, "review-context": review_context, "review-rebase": review_rebase, "claim": claim, "claim-new": claim_new, "confirm": confirm, "prepare": prepare, "integrate": integrate,
                   "receipt": receipt_action, "closeout-receipt": closeout_receipt,
                   "agenda-workspace": configured_workspace,
                   "check": run_check, "closeout-preview": closeout_preview, "closeout-cleanup": closeout_cleanup,
                   "verification-settings": verification_settings_action, "rebase-probe": rebase_probe,
                   "bootstrap-fence": bootstrap_fence}
        action = request.get("action")
        if not isinstance(action, str) or action not in actions:
            raise LifecycleError(f"Unknown action: {action}")
        optional_lock_stage(request)
        result = actions[action](request)
        print(json.dumps(result, ensure_ascii=False, sort_keys=True))
        return 0
    except (LifecycleError, OSError, ValueError, subprocess.SubprocessError) as error:
        print(str(error), file=sys.stderr)
        result = {"error": str(error)}
        if isinstance(error, LockBusy):
            result.update(code="lock_busy", stage=error.stage, lock=error.label)
        if isinstance(error, CloseoutRejected):
            result.update(code="closeout_not_started", cleanupId=error.cleanup_id)
        elif isinstance(request, dict) and request.get("action") == "closeout-cleanup":
            try:
                progress = closeout_failure_receipt(request)
                if progress is not None:
                    result["closeout"] = progress
            except (LifecycleError, OSError, ValueError, subprocess.SubprocessError):
                pass  # Failure to observe progress never guesses a completed step.
        print(json.dumps(result, ensure_ascii=False))
        return 130 if isinstance(error, Cancelled) else 1


if __name__ == "__main__":
    sys.exit(main())
