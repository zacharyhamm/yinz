"""Exercise integration against real temporary Git worktrees and CLI stubs."""

from __future__ import annotations

import argparse
import base64
import fcntl
import hashlib
import io
import json
import os
import py_compile
import select
import shlex
import shutil
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock
import uuid
from contextlib import contextmanager, ExitStack, redirect_stderr, redirect_stdout


RUNNER = Path(__file__).resolve().parents[1] / "git_ops.py"
sys.path.insert(0, str(RUNNER.parent))
import git_ops  # noqa: E402
from fixture_environment import fixture_environment
import legacy_merge_bootstrap as bootstrap
import supervision


class GitIntegrationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="yinz-lifecycle-test-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.events = self.root / "events.jsonl"
        self.agenda = self.root / "agenda.json"
        self.item = {
            "id": 7, "kind": "task", "text": "Fix café rendering", "note": "Preserve tabs.\nTest widths.",
            "status": "pending", "completed": False, "blocked": False, "discarded_at": None,
            "assignments": [{"category": 30, "item": 7, "source": "explicit", "value": "standard"}],
        }
        self.agenda.write_text(json.dumps({"schema_version": 1, "item": self.item}))
        self.env = {
            **fixture_environment(self.root, self.bin),
            "YINZ_TEST_AGENDA": str(self.agenda),
            "YINZ_TEST_EVENTS": str(self.events),
            "YINZ_TEST_CONTROL": str(self.root),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "CARGO_HOME": str(self.root / "cargo-home"),
        }
        self.git(self.repo, "init", "--initial-branch=main")
        self.git(self.repo, "config", "user.email", "lifecycle@example.invalid")
        self.git(self.repo, "config", "user.name", "Lifecycle Test")
        (self.repo / ".gitignore").write_text("target/\n.worktrees/\n")
        (self.repo / "base.txt").write_text("base\n")
        self.git(self.repo, "add", ".")
        self.git(self.repo, "commit", "-m", "initial")
        self.stub("agenda", '''import json, os, pathlib, sys
assert sys.argv[1:6] == ["--workspace", "default", "--json", "item", "show"]
assert sys.argv[6] == "7"
print(pathlib.Path(os.environ["YINZ_TEST_AGENDA"]).read_text())
''')
        self.vault_workspace = self.root / "vault-workspace"
        self.vault_workspace.write_text("default")
        self.env["YINZ_TEST_VAULT_WORKSPACE"] = str(self.vault_workspace)
        self.stub("swamp", '''import json, os, pathlib, sys
assert sys.argv[1:6] == ["vault", "read-secret", "default", "AGENDA_WORKSPACE", "--force"]
assert not any(name in os.environ for name in ("SWAMP_SERVER_URL", "SWAMP_SERVE_URL", "SWAMP_REPO_DIR", "SWAMP_WORKFLOWS_DIR"))
print(json.dumps({"value": pathlib.Path(os.environ["YINZ_TEST_VAULT_WORKSPACE"]).read_text()}))
''')
        self.stub("cargo", '''import json, os, pathlib, subprocess, sys, time
assert sys.argv[1:] == ["x", "ci", "check"]
root = pathlib.Path(os.environ["YINZ_TEST_CONTROL"])
# A stacked merge tests on a detached HEAD. Fixture worktrees are named after their branches.
branch = subprocess.check_output(["git", "branch", "--show-current"], text=True).strip() or pathlib.Path.cwd().name
events = pathlib.Path(os.environ["YINZ_TEST_EVENTS"])
def event(name):
    with events.open("a") as file:
        file.write(json.dumps({"event": name, "branch": branch, "pid": os.getpid()}) + "\\n")
event("start")
if os.environ.get("YINZ_TEST_WAIT"):
    while not (root / (branch + ".release")).exists():
        time.sleep(0.01)
repo = pathlib.Path(os.environ.get("YINZ_TEST_MOVE_MAIN", "."))
if os.environ.get("YINZ_TEST_MOVE_MAIN") and not (repo / "manual.txt").exists():
    (repo / "manual.txt").write_text("manual concurrent change")
    subprocess.run(["git", "-C", str(repo), "add", "manual.txt"], check=True)
    subprocess.run(["git", "-C", str(repo), "commit", "-m", "manual"], check=True)
if os.environ.get("YINZ_TEST_DIRTY"):
    pathlib.Path("unexpected.txt").write_text("changed by test")
if os.environ.get("YINZ_TEST_EDIT_TRACKED"):
    pathlib.Path("base.txt").write_text("changed during CI")
if os.environ.get("YINZ_TEST_MOVE_HEAD"):
    subprocess.run(["git", "commit", "--allow-empty", "-m", "changed during CI"], check=True)
if os.environ.get("YINZ_TEST_SWITCH_BRANCH"):
    subprocess.run(["git", "switch", "-c", "replacement"], check=True)
if os.environ.get("YINZ_TEST_EDIT_ISSUE"):
    agenda = pathlib.Path(os.environ["YINZ_TEST_AGENDA"])
    item = json.loads(agenda.read_text())
    item["item"]["note"] = "New requirements"
    agenda.write_text(json.dumps(item))
if os.environ.get("YINZ_TEST_EDIT_WORKSPACE"):
    pathlib.Path(os.environ["YINZ_TEST_VAULT_WORKSPACE"]).write_text("other")
if os.environ.get("YINZ_TEST_RECURRING_ISSUE"):
    agenda = pathlib.Path(os.environ["YINZ_TEST_AGENDA"])
    item = json.loads(agenda.read_text())
    item["item"]["assignments"].append({"category": 2, "item": 7, "source": "explicit", "value": {"date": {"temporal": {"kind": "floating"}, "recurrence": {"frequency": "daily"}}}})
    agenda.write_text(json.dumps(item))
if os.environ.get("YINZ_TEST_CI_OUTPUT"):
    sys.stdout.write(os.environ["YINZ_TEST_CI_OUTPUT"])
    sys.stdout.flush()
event("end")
if (root / (branch + ".fail")).exists():
    sys.exit(3)
sys.exit(int(os.environ.get("YINZ_TEST_CI_EXIT", "0")))
''')

    def stub(self, name, source):
        path = self.bin / name
        path.write_text(f"#!{sys.executable}\n" + source)
        path.chmod(0o755)

    def git(self, path, *args):
        return subprocess.check_output(["git", "-C", str(path), *args], env=self.env, stderr=subprocess.PIPE, text=True).strip()

    def run_request(self, request, *, env=None, success=True):
        result = subprocess.run(
            [sys.executable, str(RUNNER)], input=json.dumps(request), text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, env={**self.env, **(env or {})}, timeout=30,
        )
        if success:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout)
        return json.loads(result.stdout)

    def start_request(self, request, env=None):
        process = subprocess.Popen(
            [sys.executable, str(RUNNER)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, env={**self.env, **(env or {})},
        )
        process.stdin.write(json.dumps(request))
        process.stdin.close()
        process.stdin = None
        self.addCleanup(self.stop, process)
        return process

    @staticmethod
    def stop(process):
        if process.poll() is None:
            process.terminate()
        process.communicate(timeout=10)

    def wait_for(self, description, predicate):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.01)
        self.fail(f"Timed out waiting for {description}")

    def event_rows(self):
        if not self.events.exists():
            return []
        return [json.loads(line) for line in self.events.read_text().splitlines()]

    def issue_digest(self):
        item = {"id": 7, "workspace": "default", "text": self.item["text"], "note": self.item["note"]}
        return hashlib.sha256(json.dumps(item, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()).hexdigest()

    def branch(self, name, *, nested=False):
        worktree = (self.repo / ".worktrees" if nested else self.root) / name
        self.run_request({"action": "prepare", "repoPath": str(self.repo), "worktree": str(worktree), "branch": name, "issueKey": "default:" + name})
        (worktree / f"{name}.txt").write_text(name)
        self.git(worktree, "add", ".")
        self.git(worktree, "commit", "-m", name)
        return worktree

    def request(self, worktree, **overrides):
        return {
            "action": "integrate", "repoPath": str(self.repo), "worktree": str(worktree),
            "expectedBranch": self.git(worktree, "branch", "--show-current"),
            "expectedHead": self.git(worktree, "rev-parse", "HEAD"),
            "attemptId": str(uuid.uuid4()), "issueKey": "default:" + worktree.name, "issueDigest": self.issue_digest(),
            "agendaWorkspace": "default", "agendaItemId": 7, **overrides,
        }

    def receipt(self, request):
        return self.run_request({"action": "receipt", "repoPath": str(self.repo), "attemptId": request["attemptId"]})

    def closeout_fixture(self, name="closeout"):
        worktree = self.branch(name)
        request = self.request(worktree)
        merged = self.run_request(request)
        request.update(action="closeout-preview")
        target = self.run_request(request)
        return worktree, {**request, "action": "closeout-cleanup", "cleanupId": str(uuid.uuid4()), "target": target}, merged

    def closeout_fault(self, stage):
        real_git = __import__("shutil").which("git")
        marker = self.root / "closeout-fault"
        self.stub("git", f'''import pathlib, subprocess, sys
args = sys.argv[1:]
marker = pathlib.Path({str(marker)!r})
remove = "worktree" in args and "remove" in args
branch = "update-ref" in args and "-d" in args
if {stage!r} == "before-branch" and branch and not marker.exists():
    marker.touch()
    raise SystemExit(71)
result = subprocess.run([{real_git!r}, *args])
if {stage!r} == "after-worktree" and remove and result.returncode == 0 and not marker.exists():
    marker.touch()
    raise SystemExit(71)
raise SystemExit(result.returncode)
''')

    def test_closeout_removes_worktree_then_exact_branch_and_replays_without_ci(self):
        worktree, request, merged = self.closeout_fixture()
        (worktree / "target").mkdir()
        (worktree / "target" / "ignored-build").write_text("outputs")
        result = self.run_request(request)
        self.assertEqual((result["worktree"], result["branch"]), ("removed", "removed"))
        self.assertFalse(worktree.exists())
        self.assertEqual(self.git(self.repo, "branch", "--list", "closeout"), "")
        self.assertEqual(self.run_request(request)["target"], request["target"])
        self.assertEqual(len(self.event_rows()), 2)
        self.assertEqual(self.receipt(request)["mergedCommit"], merged["mergedCommit"])
        owners = json.loads((self.repo / ".git/yinz-lifecycle/worktree-owners.json").read_text())["owners"]
        self.assertEqual(owners, [])

    def closeout_snapshot(self, request):
        directory = self.repo / ".git/yinz-lifecycle"
        paths = [directory / "worktree-owners.json",
                 directory / "closeouts" / f"{request['cleanupId']}.json",
                 directory / "merges" / f"{request['attemptId']}.json"]
        return (self.git(self.repo, "worktree", "list", "--porcelain"),
                self.git(self.repo, "rev-parse", f"refs/heads/{request['target']['branch']}"),
                [path.read_bytes() if path.exists() else None for path in paths])

    def assert_closeout_busy(self, request, name, stage, label):
        directory = self.repo / ".git/yinz-lifecycle"
        before = self.closeout_snapshot(request)
        with (directory / f"{name}.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            child = self.start_request({**request, "failIfBusy": True})
            try:
                # Completion while the parent STILL holds the lock proves this
                # optional attempt does not queue. Timeout is a deadlock guard.
                stdout, stderr = child.communicate(timeout=10)
                self.assertNotEqual(child.returncode, 0, stderr)
                result = json.loads(stdout)
                self.assertEqual((result["code"], result["stage"], result["lock"]),
                                 ("lock_busy", stage, label))
                self.assertIn("retry closeout or resume-closeout", result["error"])
                self.assertNotIn("Waiting for", stderr)
                self.assertEqual(self.closeout_snapshot(request), before)
                self.assertNotIn("merge/CI", result["error"])
                return result
            finally:
                self.stop(child)

    def test_closeout_receipt_preview_and_deletion_complete_while_merge_lock_is_held(self):
        worktree, request, merged = self.closeout_fixture()
        directory = self.repo / ".git/yinz-lifecycle"
        # Local main can advance for another issue while this receipt stays valid.
        self.git(self.repo, "commit", "--allow-empty", "-m", "another issue")
        before = self.closeout_snapshot(request)
        with (directory / "merge.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            # Read-only validation does not need even the ownership guard.
            with (directory / "worktree-ownership.lock").open("a+") as owner:
                fcntl.flock(owner, fcntl.LOCK_EX | fcntl.LOCK_NB)
                receipt = self.run_request({**request, "action": "closeout-receipt"})
                self.assertEqual(receipt, merged)
                self.assertEqual(self.closeout_snapshot(request), before)
            for policy in ({}, {"failIfBusy": False}, {"failIfBusy": True}):
                target = self.run_request({**request, **policy, "action": "closeout-preview"})
                self.assertEqual(target, request["target"])
                self.assertEqual(self.closeout_snapshot(request), before)
            result = self.run_request({**request, "failIfBusy": True})
            self.assertEqual((result["worktree"], result["branch"]), ("removed", "removed"))
            replay = self.run_request(request)
            self.assertEqual({key: value for key, value in replay.items() if key != "timestamp"},
                             {key: value for key, value in result.items() if key != "timestamp"})
        self.assertFalse(worktree.exists())
        self.assertEqual(len(self.event_rows()), 2, "cleanup must not run CI")

    def test_closeout_ownership_busy_defers_preview_and_cleanup_without_effects(self):
        worktree, request, _ = self.closeout_fixture()
        for action, stage in (("closeout-preview", "cleanup preview"),
                              ("closeout-cleanup", "Git cleanup")):
            with self.subTest(action=action):
                self.assert_closeout_busy({**request, "action": action}, "worktree-ownership", stage, "worktree ownership")
        self.assertTrue(worktree.exists())
        self.assertEqual(self.run_request({**request, "failIfBusy": True})["branch"], "removed")
        self.assertFalse(worktree.exists())
        self.assertEqual(len(self.event_rows()), 2)

    def test_closeout_partial_cleanup_recovers_while_merge_lock_is_held(self):
        for stage in ("after-worktree", "before-branch"):
            with self.subTest(stage=stage):
                worktree, request, _ = self.closeout_fixture(stage)
                marker = self.root / "closeout-fault"
                marker.unlink(missing_ok=True)
                self.closeout_fault(stage)
                with (self.repo / ".git/yinz-lifecycle/merge.lock").open("a+") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    partial = self.run_request(request, success=False)["closeout"]
                    self.assertIn(partial["worktree"], ("removing", "removed"))
                    self.assertFalse(worktree.exists())
                    result = self.run_request({**request, "failIfBusy": True})
                    self.assertEqual((result["worktree"], result["branch"]), ("removed", "removed"))
                    self.assertEqual(self.run_request({**request, "action": "closeout-receipt"})["status"], "merged")

    def test_closeout_busy_preserves_partial_receipt_and_reserved_operation(self):
        worktree, request, merged = self.closeout_fixture()
        self.closeout_fault("before-branch")
        partial = self.run_request(request, success=False)["closeout"]
        self.assertEqual((partial["worktree"], partial["branch"]), ("removed", "deleting"))
        self.assertFalse(worktree.exists())
        busy = self.assert_closeout_busy(request, "worktree-ownership", "Git cleanup", "worktree ownership")
        self.assertEqual(busy["closeout"], partial)
        # A precondition can also fail on resume, after the worktree was removed.
        self.git(self.repo, "reset", "--hard", merged["baseCommit"])
        retry = self.run_request(request, success=False)
        self.assertIn("no longer contained", retry["error"])
        self.assertNotEqual(retry.get("code"), "closeout_not_started")
        self.assertEqual(retry["closeout"], partial)
        self.git(self.repo, "merge", "--ff-only", merged["mergedCommit"])
        owners = json.loads((self.repo / ".git/yinz-lifecycle/worktree-owners.json").read_text())["owners"]
        self.assertEqual(owners, [{**request["target"]["owner"], "cleanupId": request["cleanupId"]}])
        # Resuming the original identity succeeds with the directory absent;
        # another worktree removal would fail native Git and cannot pass here.
        self.assertEqual(self.run_request({**request, "failIfBusy": True})["branch"], "removed")
        self.assertEqual(len(self.event_rows()), 2)

    def test_closeout_omitted_busy_policy_waits_for_ownership_and_receipt_still_waits_for_merge(self):
        _, request, _ = self.closeout_fixture()
        for action in ("receipt", "closeout-preview", "closeout-cleanup"):
            with self.subTest(action=action):
                name, label = ("merge", "repository merge") if action == "receipt" else ("worktree-ownership", "worktree ownership")
                with (self.repo / ".git/yinz-lifecycle" / f"{name}.lock").open("a+") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    # A merged receipt is read without the merge lock (see
                    # test_merged_receipt_is_readable_while_the_next_merge_holds_the_lock);
                    # one that may need reconciling still waits.
                    query = {**request, "action": action}
                    if action == "receipt":
                        query["attemptId"] = str(uuid.uuid4())
                    child = self.start_request(query)
                    try:
                        self.assertIn(f"Waiting for the {label} lock", child.stderr.readline())
                        self.assertIsNone(child.poll())
                        fcntl.flock(lock, fcntl.LOCK_UN)
                        stdout, stderr = child.communicate(timeout=10)
                        self.assertEqual(child.returncode, 0, stderr)
                        self.assertNotIn("error", json.loads(stdout))
                    finally:
                        fcntl.flock(lock, fcntl.LOCK_UN)
                        self.stop(child)

    def test_closeout_busy_policy_rejects_malformed_or_unrelated_requests(self):
        for action in ("receipt", "closeout-preview", "closeout-cleanup"):
            for value in (None, 0, 1, "true", [], {}):
                with self.subTest(action=action, value=value):
                    result = self.run_request({"action": action, "failIfBusy": value}, success=False)
                    self.assertIn("failIfBusy must be a boolean", result["error"])
        for action in ("inspect", "integrate", "prepare", "claim", "confirm", "check", "agenda-workspace", "closeout-receipt"):
            for value in (True, False):
                result = self.run_request({"action": action, "failIfBusy": value}, success=False)
                self.assertIn("for receipt, closeout-preview or closeout-cleanup only", result["error"])

    def test_closeout_missing_receipt_does_not_create_lifecycle_storage(self):
        directory = self.repo / ".git/yinz-lifecycle"
        error = self.run_request({"action": "closeout-receipt", "repoPath": str(self.repo),
                                  "attemptId": str(uuid.uuid4()), "issueKey": "default/7",
                                  "issueDigest": self.issue_digest()}, success=False)
        self.assertIn("durable merged receipt", error["error"])
        self.assertFalse(directory.exists())

    def test_closeout_rejects_unreconciled_mismatched_and_unmerged_receipts_without_writing(self):
        worktree, request, merged = self.closeout_fixture()
        path = self.repo / ".git/yinz-lifecycle/merges" / f"{request['attemptId']}.json"
        for mutation, message in (
            ({"status": "verified"}, "resume integration recovery"),
            ({"status": "failed"}, "resume integration recovery"),
            ({"issueKey": "other"}, "does not match"),
            ({"issueDigest": "other"}, "does not match"),
            ({"attemptId": str(uuid.uuid4())}, "does not match"),
            ({"mergedCommit": merged["baseCommit"]}, "different merged commit"),
            ({"ci": {"command": ["cargo", "x", "ci", "check"], "status": "failed"}}, "valid CI result"),
        ):
            with self.subTest(mutation=mutation):
                path.write_text(json.dumps({**merged, **mutation}))
                before = self.closeout_snapshot(request)
                for action in ("closeout-receipt", "closeout-preview", "closeout-cleanup"):
                    error = self.run_request({**request, "action": action}, success=False)
                    self.assertIn(message, error["error"])
                    self.assertEqual(self.closeout_snapshot(request), before)
        path.write_text(json.dumps(merged))
        self.git(self.repo, "reset", "--hard", merged["baseCommit"])
        before = self.closeout_snapshot(request)
        for action in ("closeout-receipt", "closeout-preview", "closeout-cleanup"):
            error = self.run_request({**request, "action": action}, success=False)
            self.assertIn("no longer contained", error["error"])
            self.assertEqual(self.closeout_snapshot(request), before)
        self.assertTrue(worktree.exists())

    def test_closeout_recognizes_an_issue_commit_merged_outside_the_lifecycle(self):
        worktree = self.branch("manual")
        request = self.request(worktree)
        request.update(action="closeout-cleanup", cleanupId=str(uuid.uuid4()), implementation={
            "worktree": str(worktree), "branch": "manual", "head": request["expectedHead"]})
        rejection = self.run_request(request, success=False)
        self.assertIn("not merged", rejection["error"])
        self.assertEqual((rejection["code"], rejection["cleanupId"]), ("closeout_not_started", request["cleanupId"]))
        prepared = self.run_request({"action": "prepare", "repoPath": str(self.repo), "issueKey": request["issueKey"],
                                     "worktree": str(worktree), "branch": "manual"})
        self.assertEqual(prepared["head"], request["expectedHead"])
        self.git(self.repo, "merge", "--ff-only", "manual")
        self.assertEqual(self.run_request(request)["worktree"], "removed")

    def test_closeout_preserves_unstaged_staged_and_untracked_files(self):
        worktree, request, _ = self.closeout_fixture()
        del request["target"]
        tracked = worktree / "closeout.txt"
        tracked.write_text("local edits")
        for change in ("unstaged", "staged", "untracked"):
            with self.subTest(change=change):
                if change == "staged":
                    self.git(worktree, "add", tracked.name)
                if change == "untracked":
                    self.git(worktree, "restore", "--staged", "--worktree", tracked.name)
                    (worktree / "new.txt").write_text("new file")
                name = "new.txt" if change == "untracked" else tracked.name
                self.assertIn(name, self.run_request(request, success=False)["error"])
                self.assertTrue((worktree / name).is_file())

    def test_closeout_accepts_a_new_branch_tip_only_once_merged(self):
        worktree, request, _ = self.closeout_fixture()
        del request["target"]
        self.git(worktree, "commit", "--allow-empty", "-m", "later")
        self.assertIn("unmerged", self.run_request(request, success=False)["error"])
        self.assertTrue(worktree.exists())
        self.git(self.repo, "merge", "--ff-only", "closeout")
        self.assertEqual(self.run_request(request)["branch"], "removed")

    def test_closeout_rejects_a_changed_worktree_branch(self):
        worktree, request, _ = self.closeout_fixture()
        self.git(worktree, "switch", "-c", "replacement")
        before = self.closeout_snapshot(request)
        for action in ("closeout-preview", "closeout-cleanup"):
            error = self.run_request({**request, "action": action}, success=False)
            self.assertIn("branch or HEAD changed", error["error"])
            self.assertEqual(self.closeout_snapshot(request), before)
        self.assertTrue(worktree.exists())

    def test_closeout_lost_worktree_ack_reserves_claim_and_resumes_without_opening_missing_path(self):
        worktree, request, _ = self.closeout_fixture()
        self.closeout_fault("after-worktree")
        self.run_request(request, success=False)
        self.assertFalse(worktree.exists())
        self.assertNotEqual(self.git(self.repo, "branch", "--list", "closeout"), "")
        blocked = self.run_request({"action": "prepare", "repoPath": str(self.repo), "worktree": str(worktree), "branch": "closeout", "issueKey": request["issueKey"]}, success=False)
        self.assertIn("reserved", blocked["error"])
        result = self.run_request(request)
        self.assertEqual(result["branch"], "removed")
        self.assertEqual(self.git(self.repo, "branch", "--list", "closeout"), "")

    def test_closeout_partial_branch_failure_blocks_moved_or_recreated_resources(self):
        worktree, request, _ = self.closeout_fixture()
        self.closeout_fault("before-branch")
        self.run_request(request, success=False)
        self.assertFalse(worktree.exists())
        worktree.mkdir()
        self.assertIn("reused", self.run_request(request, success=False)["error"])
        worktree.rmdir()
        self.git(self.repo, "update-ref", "refs/heads/closeout", self.git(self.repo, "rev-parse", "HEAD^"))
        self.assertIn("moved", self.run_request(request, success=False)["error"])
        self.git(self.repo, "update-ref", "refs/heads/closeout", request["target"]["head"])
        self.assertIn("identity changed", self.run_request(request, success=False)["error"])

    def test_closeout_same_oid_branch_recreation_during_partial_cleanup_is_stale(self):
        worktree, request, _ = self.closeout_fixture()
        self.closeout_fault("before-branch")
        self.run_request(request, success=False)
        self.assertFalse(worktree.exists())
        oid = request["target"]["head"]
        self.git(self.repo, "branch", "-d", "closeout")
        self.git(self.repo, "branch", "closeout", oid)
        self.assertIn("recreated", self.run_request(request, success=False)["error"])
        self.assertEqual(self.git(self.repo, "rev-parse", "refs/heads/closeout"), oid)

    def test_closeout_killed_helper_keeps_ownership_guard_and_concurrent_claim_prepare_cannot_recycle(self):
        worktree, request, _ = self.closeout_fixture()
        real_git = __import__("shutil").which("git")
        ready = self.root / "removal-ready"
        release = self.root / "removal-release"
        self.stub("git", f'''import os, pathlib, subprocess, sys, time
args = sys.argv[1:]
if "worktree" in args and "remove" in args:
    pathlib.Path({str(ready)!r}).write_text(str(os.getpid()))
    while not pathlib.Path({str(release)!r}).exists():
        time.sleep(0.01)
raise SystemExit(subprocess.run([{real_git!r}, *args]).returncode)
''')
        runner = self.start_request(request)
        # The fixture gates the child on a file, not elapsed time.
        self.addCleanup(release.touch)
        self.wait_for("worktree-removal child", ready.exists)
        waiting = []
        for action in ("claim", "prepare"):
            child = self.start_request({"action": action, "repoPath": str(self.repo), "worktree": str(worktree), "branch": "closeout", "issueKey": "another"})
            self.assertIn("Waiting for", child.stderr.readline())
            waiting.append(child)
        runner.kill()
        runner.wait(timeout=10)
        # The still-running native-command wrapper inherited the ownership FD.
        with (self.repo / ".git/yinz-lifecycle/worktree-ownership.lock").open("a+") as lock:
            with self.assertRaises(BlockingIOError):
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with (self.repo / ".git/yinz-lifecycle/merge.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        release.touch()
        runner.communicate(timeout=10)
        for child in waiting:
            stdout, stderr = child.communicate(timeout=10)
            self.assertNotEqual(child.returncode, 0, stderr)
            self.assertIn("reserved", json.loads(stdout)["error"])
        self.assertFalse(worktree.exists())
        self.assertEqual(self.run_request(request)["branch"], "removed")

    def test_closeout_dirty_locked_changed_identity_and_receipt_fail_closed(self):
        worktree, request, _ = self.closeout_fixture()
        (worktree / "untracked").write_text("preserve")
        self.assertIn("not clean", self.run_request(request, success=False)["error"])
        (worktree / "untracked").unlink()
        self.git(self.repo, "worktree", "lock", str(worktree))
        self.assertIn("locked", self.run_request(request, success=False)["error"])
        self.git(self.repo, "worktree", "unlock", str(worktree))
        wrong = {**request, "issueDigest": "wrong"}
        self.assertIn("does not match", self.run_request(wrong, success=False)["error"])
        # A renamed original inode still exists, so this cannot reuse its identity.
        link = worktree / ".git"
        link.rename(worktree / ".git-original")
        link.write_text(request["target"]["gitLink"])
        (worktree / ".git-original").unlink()
        self.assertIn("identity changed", self.run_request(request, success=False)["error"])
        self.assertTrue(worktree.exists())
        self.assertNotEqual(self.git(self.repo, "branch", "--list", "closeout"), "")

    def test_closeout_refuses_control_ancestor_other_checkout_and_submodules(self):
        worktree, request, _ = self.closeout_fixture()
        (worktree / ".gitmodules").write_text("")
        self.git(worktree, "add", ".gitmodules")
        # Even an ignored/empty submodule manifest requires manual inspection.
        self.git(worktree, "reset", "--", ".gitmodules")
        self.assertIn("not clean", self.run_request(request, success=False)["error"])
        (worktree / ".gitmodules").unlink()
        other = self.root / "duplicate"
        self.git(self.repo, "worktree", "add", "--force", str(other), "closeout")
        self.assertIn("another linked checkout", self.run_request(request, success=False)["error"])
        self.git(self.repo, "worktree", "remove", str(other))
        # Selecting the issue worktree as the control repo must never remove it.
        self.assertIn("control/store", self.run_request({**request, "repoPath": str(worktree)}, success=False)["error"])
        self.assertTrue(worktree.exists())

    def test_closeout_protects_a_control_store_symlink_into_ignored_build_outputs(self):
        worktree, request, _ = self.closeout_fixture()
        store = worktree / "target" / "store"
        store.mkdir(parents=True)
        (store / "durable-evidence").write_text("retain")
        (self.repo / ".swamp").symlink_to(store, target_is_directory=True)
        self.assertIn("control/store", self.run_request(request, success=False)["error"])
        self.assertTrue((store / "durable-evidence").is_file())
        self.assertTrue(worktree.exists())

    def test_closeout_symlink_alias_preview_pins_canonical_registered_path(self):
        worktree, request, _ = self.closeout_fixture()
        alias = self.root / "control-alias"
        alias.symlink_to(self.repo, target_is_directory=True)
        target = self.run_request({**request, "action": "closeout-preview", "repoPath": str(alias)})
        self.assertEqual(target, request["target"])
        self.run_request({**request, "repoPath": str(alias)})
        self.assertFalse(worktree.exists())

    def test_rebases_on_current_main_runs_full_ci_and_merges_exact_commit(self):
        worktree = self.branch("issue-a")
        original = self.git(worktree, "rev-parse", "HEAD")
        (self.repo / "main.txt").write_text("main advanced")
        self.git(self.repo, "add", ".")
        self.git(self.repo, "commit", "-m", "advance main")
        base = self.git(self.repo, "rev-parse", "HEAD")
        request = self.request(worktree)
        result = self.run_request(request)
        self.assertEqual(result["status"], "merged")
        self.assertEqual(result["baseCommit"], base)
        self.assertEqual(result["originalCommit"], original)
        self.assertNotEqual(result["rebasedCommit"], original)
        self.assertEqual(self.git(worktree, "rev-parse", "HEAD^"), base)
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), result["mergedCommit"])
        log = Path(result["ci"].pop("log"))
        self.assertEqual(log, self.repo / ".git" / "yinz-lifecycle" / "merges" / request["attemptId"] / "ci-check.log")
        self.assertTrue(log.is_file())
        self.assertEqual(result["ci"], {
            "command": ["cargo", "x", "ci", "check"], "status": "passed", "exitCode": 0,
            "phases": [], "failedTests": [], "summary": "no phase results; exit 0",
        })
        result["ci"]["log"] = str(log)
        self.assertEqual(self.run_request(request), result)
        self.assertEqual(len(self.event_rows()), 2, "retry must not rerun CI")

    def test_explicit_skip_is_recorded_without_running_ci(self):
        worktree = self.branch("issue-a")
        result = self.run_request(self.request(worktree, skipCiRequest="Skip the full CI check for this merge."))
        self.assertEqual(result["ci"]["status"], "skipped")
        self.assertIn("Skip", result["ci"]["request"])
        self.assertFalse(self.events.exists())

    def test_empty_skip_request_is_rejected(self):
        worktree = self.branch("issue-a")
        result = self.run_request(self.request(worktree, skipCiRequest=""), success=False)
        self.assertIn("explicit user request", result["error"])

    def test_same_attempt_cannot_change_the_skip_request(self):
        worktree = self.branch("issue-a")
        request = self.request(worktree, skipCiRequest="Skip this merge's full check.")
        self.run_request(request)
        result = self.run_request({**request, "skipCiRequest": "A different request"}, success=False)
        self.assertIn("skip request changed", result["error"])

    def test_agenda_reads_required_fields_across_schema_versions(self):
        request = {
            "agendaWorkspace": "default", "agendaItemId": 7,
            "issueDigest": git_ops.digest_issue("default", self.item),
        }
        item = {
            **self.item, "relationships": {"prerequisites": []},
            "assignments": [
                {"value": "standard", "category": 30, "source_details": {"inherited": True}},
                {"value": {"text": {"display": "label"}, "metadata": []}},
                {"value": {"number": None}},
                {"value": {"date": {"recurrence": None, "temporal": {"kind": "future", "timezone": {}}},
                           "metadata": {}}},
                {"value": {"date": {"recurrence": None}}},
            ],
        }
        with mock.patch.object(git_ops, "agenda_workspace", return_value="default"), \
                mock.patch.object(git_ops, "command") as command:
            for envelope in ({"schema_version": 1}, {"schema_version": 2}, {"schema_version": 99}, {}):
                for status in ("pending", "in-progress", "waiting"):
                    with self.subTest(envelope=envelope, status=status):
                        command.return_value = (0, json.dumps({
                            **envelope, "item": {**item, "status": status}, "extra": True,
                        }), "")
                        git_ops.check_issue(request, self.repo)

    def test_agenda_rejects_missing_fields_and_ineligible_items_before_integration(self):
        request = {
            "agendaWorkspace": "default", "agendaItemId": 7,
            "issueDigest": git_ops.digest_issue("default", self.item),
        }
        with mock.patch.object(git_ops, "agenda_workspace", return_value="default"), \
                mock.patch.object(git_ops, "command") as command:
            for field in self.item:
                with self.subTest(missing=field):
                    item = {key: value for key, value in self.item.items() if key != field}
                    command.return_value = (0, json.dumps({"item": item}), "")
                    with self.assertRaisesRegex(git_ops.LifecycleError, field):
                        git_ops.check_issue(request, self.repo)
            for patch, message in (
                ({"id": 8}, "different item ID"),
                ({"id": "7"}, "different item ID"),
                ({"text": ""}, "invalid task fields"),
                ({"note": []}, "invalid task fields"),
                ({"completed": "false"}, "invalid task fields"),
                ({"blocked": 0}, "invalid task fields"),
                ({"discarded_at": "yesterday"}, "invalid task fields"),
                ({"status": "cancelled"}, "cancelled"),
                ({"status": "unknown"}, "invalid task status"),
                ({"status": None}, "invalid task status"),
                ({"status": "done"}, "completion state"),
                ({"completed": True}, "completion state"),
                ({"status": "done", "completed": True}, "unblocked task outside Trash"),
                ({"kind": "note"}, "unblocked task outside Trash"),
                ({"discarded_at": 1}, "unblocked task outside Trash"),
                ({"blocked": True}, "unfinished prerequisites or open child tasks"),
                ({"assignments": {}}, "invalid task fields"),
                ({"assignments": [None]}, "invalid assignment"),
                ({"assignments": [{}]}, "invalid assignment value"),
                ({"assignments": [{"value": []}]}, "invalid assignment value"),
                ({"assignments": [{"value": {}}]}, "invalid assignment value"),
                ({"assignments": [{"value": {"date": None, "text": ""}}]}, "recurrence"),
                ({"assignments": [{"value": {"date": {}}}]}, "recurrence"),
                ({"assignments": [{"value": {"date": {"recurrence": False}}}]}, "Recurring"),
                ({"assignments": [{"value": {"date": {"recurrence": {"frequency": "daily"}}, "text": ""}}]},
                 "Recurring"),
            ):
                with self.subTest(patch=patch):
                    command.return_value = (0, json.dumps({
                        "schema_version": 2, "item": {**self.item, **patch},
                    }), "")
                    with self.assertRaisesRegex(git_ops.LifecycleError, message):
                        git_ops.check_issue(request, self.repo)
        self.assertFalse(self.events.exists())

    def test_blocker_diagnostics_share_a_deadline(self):
        request = {
            "agendaWorkspace": "default", "agendaItemId": 7,
            "issueDigest": git_ops.digest_issue("default", self.item),
        }
        blocked = (0, json.dumps({"item": {**self.item, "blocked": True}}), "")
        details = (0, json.dumps({"items": [self.item]}), "")
        generic = "unfinished prerequisites or open child tasks"
        known = f"prerequisites: #{self.item['id']} {self.item['text']}"
        timeout = subprocess.TimeoutExpired("agenda", 2)
        # Reading the issue itself has its own deadline, which takes the first reading of the clock.
        for replies, second_lookup_at, expected, budgets in (
            ([timeout], 11.5, generic, [2]),
            ([details, timeout], 11.5, known, [2, 0.5]),
            ([details], 12, known, [2]),
        ):
            with self.subTest(expected=expected, budgets=budgets), \
                    mock.patch.object(git_ops, "agenda_workspace", return_value="default"), \
                    mock.patch.object(git_ops.time, "monotonic", side_effect=[10, 10, 10, second_lookup_at]), \
                    mock.patch.object(git_ops, "command", side_effect=[blocked, *replies]) as command:
                with self.assertRaisesRegex(git_ops.LifecycleError, expected):
                    git_ops.check_issue(request, self.repo)
                self.assertEqual([call.kwargs["timeout"] for call in command.call_args_list[1:]], budgets)

    def test_recurring_or_malformed_live_agenda_item_is_rejected(self):
        worktree = self.branch("issue-a")
        item = {**self.item, "assignments": [{"value": {"date": {"recurrence": "daily"}}}]}
        self.agenda.write_text(json.dumps({"schema_version": 1, "item": item}))
        result = self.run_request(self.request(worktree), success=False)
        self.assertIn("Recurring", result["error"])
        item = {**self.item, "completed": "false"}
        self.agenda.write_text(json.dumps({"schema_version": 1, "item": item}))
        result = self.run_request(self.request(worktree), success=False)
        self.assertIn("invalid task fields", result["error"])
        self.assertFalse(self.events.exists())

    def test_inspect_reports_dirty_and_adopts_without_discarding(self):
        worktree = self.branch("issue-a")
        (worktree / "unfinished.txt").write_text("in progress")
        result = self.run_request({"action": "prepare", "repoPath": str(self.repo), "worktree": str(worktree), "branch": "issue-a", "issueKey": "default:issue-a"})
        self.assertFalse(result["clean"])
        self.assertEqual((worktree / "unfinished.txt").read_text(), "in progress")

    def test_different_issues_cannot_share_a_worktree_or_branch(self):
        worktree = self.branch("issue-a")
        request = {"action": "prepare", "repoPath": str(self.repo), "worktree": str(worktree), "branch": "issue-a", "issueKey": "default:different"}
        result = self.run_request(request, success=False)
        self.assertIn("already belongs to issue", result["error"])
        result = self.run_request({**request, "worktree": str(self.root / "another")}, success=False)
        self.assertIn("already belongs to issue", result["error"])
        result = self.run_request(self.request(worktree, issueKey="default:different"), success=False)
        self.assertIn("already belongs to issue", result["error"])
        self.assertFalse(self.events.exists())

    def owners(self):
        path = self.repo / ".git" / "yinz-lifecycle" / "worktree-owners.json"
        return json.loads(path.read_text())["owners"] if path.exists() else []

    def claim(self, worktree, issue_key, *, success=True, action="claim"):
        return self.run_request({"action": action, "repoPath": str(self.repo), "worktree": str(worktree),
                                 "issueKey": issue_key}, success=success)

    def confirm(self, worktree, issue_key, *, success=True):
        return self.claim(worktree, issue_key, success=success, action="confirm")

    def write_owners(self, owners):
        directory = self.repo / ".git" / "yinz-lifecycle"
        directory.mkdir(exist_ok=True)
        (directory / "worktree-owners.json").write_text(json.dumps({"owners": owners}))

    def feature_worktree(self, name):
        worktree = self.root / name
        self.git(self.repo, "worktree", "add", "-b", name, str(worktree))
        return worktree

    def test_review_context_captures_full_diff_and_pins_both_reviewers_when_main_moves(self):
        worktree = self.feature_worktree("review-context")
        base = self.git(self.repo, "rev-parse", "HEAD")
        (worktree / "feature.txt").write_text("feature\n")
        self.git(worktree, "add", ".")
        self.git(worktree, "commit", "-m", "feature")
        head = self.git(worktree, "rev-parse", "HEAD")
        request = {"action": "review-context", "repoPath": str(self.repo), "worktree": str(worktree), "head": head}
        baseline = self.run_request(request)
        self.assertEqual((baseline["main"], baseline["mergeBase"], baseline["head"]), (base, base, head))
        self.assertIn("+feature\n", baseline["featureDiff"])
        (self.repo / "main.txt").write_text("moved main\n")
        self.git(self.repo, "add", ".")
        self.git(self.repo, "commit", "-m", "main moved")
        ux = self.run_request({**request, "baseline": baseline})
        self.assertEqual(ux["featureDiff"], baseline["featureDiff"])
        self.assertEqual(ux["main"], base)
        self.assertTrue(ux["limitations"])
        moved = self.run_request({**request, "previous": baseline})
        self.assertTrue(moved["baselineChanged"])
        self.assertEqual(moved["ancestry"], "same")
        self.git(worktree, "rebase", "main")
        rebased = self.git(worktree, "rev-parse", "HEAD")
        divergent = self.run_request({**request, "head": rebased, "previous": baseline})
        self.assertEqual(divergent["ancestry"], "divergent")
        self.assertIn("+moved main", divergent["delta"])
        missing = self.run_request({**request, "head": rebased, "previous": {"head": "f" * 40}})
        self.assertEqual(missing["ancestry"], "missing")
        self.assertEqual(missing["baselineComparison"], "unknown")
        self.assertNotIn("delta", missing)
        self.assertTrue(missing["featureDiff"])
        error = self.run_request({**request, "head": rebased, "baseline": {**baseline, "main": "f" * 40}}, success=False)
        self.assertIn("unavailable", error["error"])
        stale = self.run_request(request, success=False)
        self.assertIn("HEAD changed", stale["error"])

    def test_review_rebase_only_carries_exact_replay_and_isolates_following_repairs(self):
        worktree = self.feature_worktree("review-replay")
        self.commit_file(worktree, "issue.txt", "feature\n", "replay fixture")
        self.git(worktree, "commit", "--allow-empty", "-m", "empty marker")
        self.commit_file(worktree, "other.txt", "more work\n", "replay fixture")
        self.git(worktree, "commit", "--allow-empty", "-m", "end marker")
        request = {"action": "review-context", "worktree": str(worktree), "repoPath": str(self.repo),
                   "head": self.git(worktree, "rev-parse", "HEAD")}
        previous = self.run_request(request)
        self.commit_file(self.repo, "landed.txt", "unrelated change\n", "replay fixture")
        self.git(worktree, "rebase", "main")
        rebased = self.git(worktree, "rev-parse", "HEAD")
        replay = {**request, "action": "review-rebase", "previous": previous,
                  "head": rebased, "branch": "review-replay"}
        proof = self.run_request(replay)["replay"]
        self.assertEqual(proof["rebased"], rebased)
        self.assertEqual(proof["tree"], self.git(worktree, "rev-parse", "HEAD^{tree}"))
        self.assertEqual(proof["from"], previous["head"])
        self.assertEqual(proof["onto"], self.git(self.repo, "rev-parse", "main"))
        self.commit_file(worktree, "fix.txt", "fixture fix\n", "replay fixture")
        replay["head"] = self.git(worktree, "rev-parse", "HEAD")
        self.assertEqual(self.run_request(replay), {})
        delta = self.run_request({**replay, "action": "review-context", "compareReplay": True})
        self.assertEqual(delta["replay"], proof)
        self.assertEqual(delta["deltaPaths"], ["fix.txt"])
        self.assertNotIn("landed.txt", delta["delta"])
        self.assertIn("issue.txt", delta["featureDiff"])

    def test_review_rebase_only_skips_cherry_picks_that_are_still_present(self):
        worktree = self.feature_worktree("review-picks")
        first = self.commit_file(worktree, "first.txt", "first\n", "first change")
        old = self.commit_file(worktree, "second.txt", "second\n", "second change")
        request = {"action": "review-context", "worktree": str(worktree), "repoPath": str(self.repo), "head": old}
        previous = self.run_request(request)
        self.commit_file(self.repo, "main.txt", "unrelated\n", "advance main")
        self.git(self.repo, "cherry-pick", first)
        self.git(worktree, "rebase", "main")
        replay = {**request, "action": "review-rebase", "previous": previous,
                  "head": self.git(worktree, "rev-parse", "HEAD"), "branch": "review-picks"}
        self.assertEqual(self.run_request(replay)["replay"]["rebased"], replay["head"])

        # Rebase the same reviewed series after main reverts the pick. Git
        # still skips the patch, but the branch has now lost a reviewed edit.
        self.git(self.repo, "revert", "--no-edit", "HEAD")
        self.git(worktree, "switch", "-c", "review-reverted", old)
        self.git(worktree, "rebase", "main")
        self.assertFalse((worktree / "first.txt").exists())
        self.assertTrue((worktree / "second.txt").exists())
        replay.update(branch="review-reverted", head=self.git(worktree, "rev-parse", "HEAD"))
        self.assertEqual(self.run_request(replay), {})
        self.commit_file(worktree, "fix.txt", "repair\n", "follow-up edit")
        delta = self.run_request({**replay, "head": self.git(worktree, "rev-parse", "HEAD"),
                                  "action": "review-context", "compareReplay": True})
        self.assertNotIn("replay", delta)

    def test_review_rebase_cannot_hide_conflicts_or_amended_changes(self):
        for conflict in (True, False):
            branch = f"review-edits-{conflict}"
            worktree = self.feature_worktree(branch)
            self.commit_file(worktree, "subject.txt", "feature\n", "replay fixture")
            request = {"action": "review-context", "worktree": str(worktree), "repoPath": str(self.repo),
                       "head": self.git(worktree, "rev-parse", "HEAD")}
            previous = self.run_request(request)
            self.commit_file(self.repo, "subject.txt" if conflict else "other.txt", "upstream\n", "replay fixture")
            # Model a manual conflict resolution, or an amended rebase, with
            # one replacement commit on top of the new main.
            self.git(worktree, "switch", "-c", branch + "-changed", "main")
            self.commit_file(worktree, "subject.txt", "feature\n" if conflict else "amended\n", "replay fixture")
            request.update(head=self.git(worktree, "rev-parse", "HEAD"), previous=previous, compareReplay=True)
            self.assertNotIn("replay", self.run_request(request))
            self.assertEqual(self.run_request({**request, "action": "review-rebase", "branch": branch + "-changed"}), {})

    def test_review_context_preserves_non_utf8_diff_bytes(self):
        worktree = self.feature_worktree("review-non-utf8")
        (worktree / "latin1.txt").write_bytes(b"caf\xe9\n")
        self.git(worktree, "add", ".")
        self.git(worktree, "commit", "-m", "latin1 fixture")
        head = self.git(worktree, "rev-parse", "HEAD")
        result = self.run_request({"action": "review-context", "repoPath": str(self.repo), "worktree": str(worktree), "head": head})
        self.assertEqual(result["featureDiffEncoding"], "base64")
        self.assertIn(b"+caf\xe9\n", base64.b64decode(result["featureDiff"]))

    def test_review_context_descendant_delta_does_not_replace_complete_feature_scope(self):
        worktree = self.feature_worktree("review-descendant")
        request = {"action": "review-context", "repoPath": str(self.repo), "worktree": str(worktree), "head": self.git(worktree, "rev-parse", "HEAD")}
        initial = self.run_request(request)
        (worktree / "later.txt").write_text("later\n")
        self.git(worktree, "add", ".")
        self.git(worktree, "commit", "-m", "later")
        current = self.run_request({**request, "head": self.git(worktree, "rev-parse", "HEAD"), "previous": initial})
        self.assertEqual(current["ancestry"], "descendant")
        self.assertIn("+later\n", current["delta"])
        self.assertIn("+later\n", current["featureDiff"])
        self.assertNotIn("deltaPaths", initial)
        self.assertEqual(current["deltaPaths"], ["later.txt"])

    def test_review_context_delta_paths_name_every_repaired_path_exactly(self):
        worktree = self.feature_worktree("review-delta-paths")
        request = {"action": "review-context", "repoPath": str(self.repo), "worktree": str(worktree), "head": self.git(worktree, "rev-parse", "HEAD")}
        initial = self.run_request(request)
        (worktree / "dir with space").mkdir()
        (worktree / "dir with space" / " padded.txt").write_text("x\n")
        (worktree / "caf\u00e9.txt").write_text("y\n")
        self.git(worktree, "add", ".")
        self.git(worktree, "commit", "-m", "repair")
        current = self.run_request({**request, "head": self.git(worktree, "rev-parse", "HEAD"), "previous": initial})
        self.assertEqual(current["deltaPaths"], sorted(["caf\u00e9.txt", "dir with space/ padded.txt"]))

    def test_claim_reserves_canonical_worktree_for_one_issue(self):
        worktree = self.feature_worktree("origin")
        nested = worktree / "nested"
        nested.mkdir()
        canonical = str(worktree.resolve())
        self.assertEqual(self.claim(nested, "default/1"), {"worktree": canonical})
        pending = [{"issueKey": "default/1", "worktree": canonical, "pending": True}]
        self.assertEqual(self.owners(), pending)
        self.claim(worktree, "default/1")
        self.assertEqual(self.owners(), pending)
        self.assertEqual(self.confirm(nested, "default/1"), {"worktree": canonical})
        self.assertEqual(self.owners(), [{"issueKey": "default/1", "worktree": canonical}])
        # Claiming again never downgrades a confirmed claim to a reclaimable one.
        self.claim(worktree, "default/1")
        self.assertEqual(self.owners(), [{"issueKey": "default/1", "worktree": canonical}])
        result = self.claim(worktree, "default/2", success=False)
        self.assertIn("already belongs to issue default/1", result["error"])
        # Another issue's prepare cannot adopt the claimed worktree on any branch.
        result = self.run_request({"action": "prepare", "repoPath": str(self.repo), "worktree": canonical,
                                   "branch": "origin", "issueKey": "default/2"}, success=False)
        self.assertIn("already belongs to issue default/1", result["error"])
        self.assertEqual(self.owners(), [{"issueKey": "default/1", "worktree": canonical}])

    def test_claim_rejects_worktrees_owned_by_prepared_issues(self):
        worktree = self.branch("issue-a")
        before = self.owners()
        result = self.claim(worktree, "default/other", success=False)
        self.assertIn("already belongs to issue default:issue-a", result["error"])
        self.assertEqual(self.owners(), before)
        # The owning legacy issue may claim its own prepared worktree without a new entry.
        self.claim(worktree, "default:issue-a")
        self.assertEqual(self.owners(), before)

    def test_claim_replaces_orphaned_start_claim_of_same_issue(self):
        first = self.feature_worktree("first")
        second = self.feature_worktree("second")
        self.claim(first, "default/1")
        self.claim(second, "default/1")
        self.assertEqual(self.owners(), [{"issueKey": "default/1", "worktree": str(second.resolve()), "pending": True}])
        self.claim(first, "default/2")

    def test_claim_reclaims_pending_claim_of_idle_issue(self):
        worktree = self.feature_worktree("origin")
        canonical = str(worktree.resolve())
        self.claim(worktree, "default/1")
        # Issue 1's start ended before confirming, so it never saved state.
        self.claim(worktree, "default/2")
        self.assertEqual(self.owners(), [{"issueKey": "default/2", "worktree": canonical, "pending": True}])
        # The abandoned issue learns it lost the worktree instead of sharing it.
        result = self.confirm(worktree, "default/1", success=False)
        self.assertIn("was lost; it may have been reclaimed by issue default/2", result["error"])
        self.confirm(worktree, "default/2")
        self.assertEqual(self.owners(), [{"issueKey": "default/2", "worktree": canonical}])

    def test_claim_refuses_pending_claim_of_running_issue(self):
        worktree = self.feature_worktree("origin")
        self.claim(worktree, "default/1")
        before = self.owners()
        issues = self.repo / ".git" / "yinz-lifecycle" / "issues"
        issues.mkdir(exist_ok=True)
        digest = hashlib.sha256("default/1".encode()).hexdigest()
        # Hold issue 1's lifecycle lock as its in-progress start would.
        with (issues / f"{digest}.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            result = self.claim(worktree, "default/2", success=False)
        self.assertIn("issue default/1's start in progress", result["error"])
        self.assertEqual(self.owners(), before)
        self.claim(worktree, "default/2")
        self.assertEqual([owner["issueKey"] for owner in self.owners()], ["default/2"])

    def test_claim_never_reclaims_confirmed_claim(self):
        worktree = self.feature_worktree("origin")
        self.claim(worktree, "default/1")
        self.confirm(worktree, "default/1")
        before = self.owners()
        result = self.claim(worktree, "default/2", success=False)
        self.assertIn("already belongs to issue default/1", result["error"])
        self.assertEqual(self.owners(), before)

    def test_confirm_requires_this_issues_claim(self):
        worktree = self.feature_worktree("origin")
        result = self.confirm(worktree, "default/1", success=False)
        self.assertIn("was lost; it may have been reclaimed by another issue", result["error"])
        self.assertEqual(self.owners(), [])

    def test_confirm_keeps_prepared_ownership(self):
        worktree = self.branch("issue-a")
        before = self.owners()
        self.confirm(worktree, "default:issue-a")
        self.assertEqual(self.owners(), before)

    def test_owner_registry_rejects_invalid_pending_entries(self):
        worktree = self.feature_worktree("origin")
        canonical = str(worktree.resolve())
        for entry in ({"issueKey": "default/1", "worktree": canonical, "pending": False},
                      {"issueKey": "default/1", "worktree": canonical, "branch": "origin", "pending": True}):
            self.write_owners([entry])
            result = self.claim(worktree, "default/2", success=False)
            self.assertIn("Invalid worktree ownership registry", result["error"])

    def test_claim_rejects_the_main_checkout(self):
        result = self.claim(self.repo, "default/1", success=False)
        self.assertIn("not the main checkout", result["error"])
        self.assertEqual(self.owners(), [])

    def test_claim_rejects_detached_head(self):
        worktree = self.root / "detached"
        self.git(self.repo, "worktree", "add", "--detach", str(worktree))
        result = self.claim(worktree, "default/1", success=False)
        self.assertIn("detached HEAD", result["error"])
        self.assertEqual(self.owners(), [])

    def test_claim_rejects_branch_owned_by_another_issue(self):
        owned = self.branch("issue-a")
        self.git(self.repo, "worktree", "remove", str(owned))
        moved = self.root / "moved"
        self.git(self.repo, "worktree", "add", str(moved), "issue-a")
        before = self.owners()
        result = self.claim(moved, "default/other", success=False)
        self.assertIn("already belongs to issue default:issue-a", result["error"])
        self.assertEqual(self.owners(), before)

    def claim_new(self, issue_key="default/7", *, item=7, repo=None, success=True, env=None):
        return self.run_request({"action": "claim-new", "repoPath": str(repo or self.repo), "itemId": item,
                                 "issueKey": issue_key}, success=success, env=env)

    def canonical_issue_worktree(self, item=7):
        return self.repo.resolve() / ".worktrees" / f"issue-{item}"

    def test_claim_new_creates_canonical_worktree_from_main(self):
        desired = self.canonical_issue_worktree()
        result = self.claim_new()
        self.assertEqual(result, {"worktree": str(desired), "branch": "issue-7", "created": True})
        self.assertEqual(self.git(desired, "branch", "--show-current"), "issue-7")
        self.assertEqual(self.git(self.repo, "rev-parse", "refs/heads/issue-7"),
                         self.git(self.repo, "rev-parse", "refs/heads/main"))
        self.assertEqual(self.owners(), [{"issueKey": "default/7", "worktree": str(desired), "pending": True}])
        self.confirm(desired, "default/7")
        self.assertEqual(self.owners(), [{"issueKey": "default/7", "worktree": str(desired)}])

    def test_claim_new_adopts_this_issues_worktree_idempotently(self):
        desired = self.canonical_issue_worktree()
        self.claim_new()
        before = self.owners()
        self.assertEqual(self.claim_new(), {"worktree": str(desired), "branch": "issue-7", "created": False})
        self.assertEqual(self.owners(), before)
        self.confirm(desired, "default/7")
        confirmed = self.owners()
        self.assertEqual(self.claim_new()["created"], False)
        self.assertEqual(self.owners(), confirmed)

    def test_claim_new_adopts_an_unclaimed_canonical_worktree(self):
        desired = self.canonical_issue_worktree()
        self.git(self.repo, "worktree", "add", "-b", "issue-7", str(desired))
        self.assertEqual(self.claim_new(), {"worktree": str(desired), "branch": "issue-7", "created": False})
        self.assertEqual(self.owners(), [{"issueKey": "default/7", "worktree": str(desired), "pending": True}])

    def test_claim_new_refuses_worktree_or_branch_of_another_issue(self):
        desired = self.canonical_issue_worktree()
        self.claim_new()
        self.confirm(desired, "default/7")
        before = self.owners()
        result = self.claim_new("other/7", success=False)
        self.assertIn("already belongs to issue default/7", result["error"])
        self.assertEqual(self.owners(), before)
        # A prepared claim pins the branch as well: issue-7 moved to another path stays owned.
        self.write_owners([{"issueKey": "default/7", "worktree": str(desired), "branch": "issue-7"}])
        before = self.owners()
        result = self.claim_new("other/7", success=False)
        self.assertIn("already belongs to issue default/7", result["error"])
        self.assertEqual(self.owners(), before)
        self.assertEqual(self.git(self.repo, "worktree", "list", "--porcelain").count("worktree "), 2)

    def test_claim_new_refuses_existing_branch_without_worktree(self):
        self.git(self.repo, "branch", "issue-7")
        result = self.claim_new(success=False)
        self.assertIn("Branch issue-7 already exists without", result["error"])
        self.assertEqual(self.owners(), [])
        self.assertFalse(self.canonical_issue_worktree().exists())

    def test_claim_new_refuses_path_on_other_branch(self):
        desired = self.canonical_issue_worktree()
        self.git(self.repo, "worktree", "add", "-b", "elsewhere", str(desired))
        result = self.claim_new(success=False)
        self.assertIn("is not a worktree on branch issue-7", result["error"])
        self.assertEqual(self.owners(), [])
        # A plain directory there is not a worktree either.
        plain = self.canonical_issue_worktree(8)
        plain.mkdir()
        result = self.claim_new("default/8", item=8, success=False)
        self.assertIn("is not a worktree on branch issue-8", result["error"])
        self.assertEqual(self.owners(), [])

    def test_claim_new_refuses_symlinked_worktrees_directory_before_creating(self):
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        (self.repo / ".worktrees").symlink_to(elsewhere)
        result = self.claim_new(success=False)
        self.assertIn("resolves elsewhere", result["error"])
        self.assertEqual(self.owners(), [])
        self.assertEqual(list(elsewhere.iterdir()), [])
        self.assertNotEqual(self.git(self.repo, "show-ref", "--verify", "refs/heads/main"), "")
        with self.assertRaises(subprocess.CalledProcessError):
            self.git(self.repo, "show-ref", "--verify", "refs/heads/issue-7")

    def test_claim_new_recovers_after_interrupted_worktree_add(self):
        real_git = subprocess.check_output(["sh", "-c", "command -v git"], text=True).strip()
        stub_bin = self.root / "failing-git"
        stub_bin.mkdir()
        failing = stub_bin / "git"
        failing.write_text(f"""#!{sys.executable}
import os, sys
if "worktree" in sys.argv and "add" in sys.argv:
    sys.exit("interrupted worktree add")
os.execv({real_git!r}, [{real_git!r}, *sys.argv[1:]])
""")
        failing.chmod(0o755)
        desired = self.canonical_issue_worktree()
        result = self.claim_new(success=False, env={"PATH": str(stub_bin) + os.pathsep + self.env["PATH"]})
        self.assertIn("interrupted worktree add", result["error"])
        # The durable pending claim survives; no state was saved, so it stays reclaimable.
        self.assertEqual(self.owners(), [{"issueKey": "default/7", "worktree": str(desired), "pending": True}])
        self.assertFalse(desired.exists())
        self.assertEqual(self.claim_new()["created"], True)
        self.assertEqual(self.git(desired, "branch", "--show-current"), "issue-7")
        self.assertEqual(self.owners(), [{"issueKey": "default/7", "worktree": str(desired), "pending": True}])

    def test_claim_new_attaches_branch_left_by_interrupted_add(self):
        desired = self.canonical_issue_worktree()
        # An add interrupted after creating its branch, before the checkout existed.
        self.write_owners([{"issueKey": "default/7", "worktree": str(desired), "pending": True}])
        self.git(self.repo, "branch", "issue-7")
        self.assertEqual(self.claim_new(), {"worktree": str(desired), "branch": "issue-7", "created": True})
        self.assertEqual(self.git(desired, "branch", "--show-current"), "issue-7")
        # Another issue's pending claim on the path does not let this issue attach the branch.
        self.git(self.repo, "worktree", "remove", str(desired))
        self.write_owners([{"issueKey": "other/7", "worktree": str(desired), "pending": True}])
        result = self.claim_new(success=False)
        self.assertIn("Branch issue-7 already exists without", result["error"])
        self.assertEqual(self.owners(), [{"issueKey": "other/7", "worktree": str(desired), "pending": True}])

    def test_claim_new_does_not_require_clean_main(self):
        (self.repo / "base.txt").write_text("dirty\n")
        (self.repo / "untracked.txt").write_text("untracked\n")
        self.assertEqual(self.claim_new()["created"], True)
        self.assertEqual((self.canonical_issue_worktree() / "base.txt").read_text(), "base\n")

    def test_claim_new_from_linked_control_uses_primary_checkout(self):
        linked = self.feature_worktree("control")
        desired = self.canonical_issue_worktree()
        self.assertEqual(self.claim_new(repo=linked)["worktree"], str(desired))
        self.assertFalse((linked / ".worktrees").exists())

    def test_claim_new_rejects_invalid_item_ids(self):
        for item in (0, -1, True, "7", 1.5, None):
            with self.subTest(item=item):
                result = self.claim_new(item=item, success=False)
                self.assertIn("itemId must be a positive integer", result["error"])
        self.assertEqual(self.owners(), [])

    def test_prepare_upgrades_start_claim_to_full_ownership(self):
        worktree = self.feature_worktree("origin")
        canonical = str(worktree.resolve())
        request = {"action": "prepare", "repoPath": str(self.repo), "worktree": canonical,
                   "branch": "origin", "issueKey": "default/1"}
        full = [{"issueKey": "default/1", "worktree": canonical, "branch": "origin"}]
        # A legacy confirmed claim, then a current pending one, both upgrade.
        for confirmed in (True, False):
            self.write_owners([])
            self.claim(worktree, "default/1")
            if confirmed:
                self.confirm(worktree, "default/1")
            self.run_request(request)
            self.run_request(request)
            self.assertEqual(self.owners(), full)
        # Confirming after the upgrade keeps the prepared entry unchanged.
        self.confirm(worktree, "default/1")
        self.assertEqual(self.owners(), full)

    def test_git_routing_environment_cannot_redirect_operations(self):
        worktree = self.branch("issue-a")
        result = self.run_request(
            self.request(worktree, skipCiRequest="Skip this merge's full check."),
            env={"GIT_DIR": "/missing/repo", "GIT_WORK_TREE": "/missing/worktree", "GIT_INDEX_FILE": "/missing/index"},
        )
        self.assertEqual(result["status"], "merged")

    def test_missing_receipt_is_readable_without_running_work(self):
        attempt = str(uuid.uuid4())
        result = self.run_request({"action": "receipt", "repoPath": str(self.repo), "attemptId": attempt})
        self.assertEqual(result, {"status": "missing", "attemptId": attempt})
        self.assertFalse(self.events.exists())

    def test_corrupt_receipt_cannot_claim_verified_or_merged(self):
        worktree = self.branch("issue-a")
        request = self.request(worktree, skipCiRequest="Skip this test merge.")
        result = self.run_request(request)
        path = self.repo / ".git" / "yinz-lifecycle" / "merges" / f"{request['attemptId']}.json"
        result["ci"] = {"status": "skipped", "command": ["cargo", "x", "ci", "check"]}
        path.write_text(json.dumps(result))
        error = self.run_request({"action": "receipt", "repoPath": str(self.repo), "attemptId": request["attemptId"]}, success=False)
        self.assertIn("without an explicit request", error["error"])

    def test_failed_ci_preserves_failure_and_never_merges(self):
        worktree = self.branch("issue-a")
        base = self.git(self.repo, "rev-parse", "HEAD")
        request = self.request(worktree)
        output = (
            ">> ci phase format --check: passed\n"
            "        FAIL [   0.019s] (1/4) yinz-server tests::flaky\n"
            ">> ci phase test: failed\n"
            "     Summary [   0.020s] 4 tests run: 3 passed, 1 failed\n"
            "        FAIL [   0.019s] (1/4) yinz-server tests::flaky\n"
            "\n>> Failed: test\n"
        )
        process = subprocess.run(
            [sys.executable, str(RUNNER)], input=json.dumps(request), text=True, capture_output=True,
            env={**self.env, "YINZ_TEST_CI_EXIT": "9", "YINZ_TEST_CI_OUTPUT": output}, timeout=30,
        )
        self.assertEqual(process.returncode, 1)
        self.assertIn("tests::flaky", process.stderr, "gate output must still stream")
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
        receipt = self.receipt(request)
        self.assertEqual(receipt["status"], "failed")
        ci = receipt["ci"]
        self.assertEqual(ci["status"], "failed")
        self.assertEqual(ci["exitCode"], 9)
        self.assertEqual(ci["phases"], [{"name": "format --check", "status": "passed"}, {"name": "test", "status": "failed"}])
        self.assertEqual(ci["failedTests"], ["yinz-server tests::flaky"])
        self.assertEqual(ci["summary"], "phases failed: test; tests: yinz-server tests::flaky; exit 9")
        self.assertEqual(Path(ci["log"]).read_text(), output)
        self.assertEqual(receipt["failure"], f"cargo x ci check failed: {ci['summary']}; log: {ci['log']}")
        self.assertEqual(json.loads(process.stdout)["error"], receipt["failure"])
        self.run_request(request, success=False)
        self.assertEqual(len(self.event_rows()), 2)

    def queued(self):
        """Labels of the live places in the merge queue, oldest first."""
        queue = self.repo / ".git/yinz-lifecycle/merge-queue"
        return [json.loads(path.read_text())["label"] for path in sorted(queue.glob("*.place"))
                if git_ops.merge_queue.alive(path)]

    @contextmanager
    def local_scheduler(self):
        resources = git_ops.resources
        with (mock.patch.dict(os.environ, self.env, clear=True),
              mock.patch.object(resources, "DIRECTORY", self.root / "locks"),
              mock.patch.object(resources, "prioritize", return_value=({}, "fixture")),
              mock.patch.object(resources, "report") as report):
            os.environ.pop(resources.ACTIVE, None)
            os.environ.pop("YINZ_LIFECYCLE_RESOURCES", None)
            yield report

    def test_focused_gate_uses_one_reservation_and_leaves_the_merge_lock_free(self):
        worktree = self.branch("issue-a")
        checks = [{"id": name, "command": ["printenv", git_ops.resources.ACTIVE], "covers": ["marker"]}
                  for name in ("first", "second")]
        request = self.request(worktree, focusedGate={
            "request": "Run both checks", "verificationId": str(uuid.uuid4()), "checks": checks,
        })
        with self.local_scheduler() as report:
            def observe(**fields):
                self.assertEqual(self.queued(), ["default:issue-a"])
                with git_ops.merge_lock(self.repo / ".git", busy_stage="the gate"):
                    pass
            report.side_effect = observe
            receipt = git_ops.integrate(request)
        self.assertEqual([call.kwargs["phase"] for call in report.call_args_list], ["start", "finish"])
        self.assertEqual(receipt["ci"]["checks"], checks)
        self.assertEqual([Path(check["log"]).read_text() for check in receipt["ci"]["outcomes"]],
                         ["merge\n", "merge\n"])
        self.assertEqual(receipt["status"], "merged")

    def test_main_moved_while_waiting_for_slots_is_the_base_that_gets_tested(self):
        worktree = self.branch("issue-a")
        request = self.request(worktree)
        with self.local_scheduler() as report, ExitStack() as holders:
            for _ in range(2):
                git_ops.resources.reserve("development", holders, self.fail)

            def release(**fields):
                if fields["phase"] == "waiting":
                    self.git(self.repo, "commit", "--allow-empty", "-m", "manual")
                    holders.close()

            report.side_effect = release
            receipt = git_ops.integrate(request)
        self.assertEqual(self.git(self.repo, "log", "-1", "--format=%s", receipt["baseCommit"]), "manual")
        self.assertEqual(receipt["status"], "merged")
        self.assertNotIn("restarts", receipt)
        self.assertEqual(len(self.event_rows()), 2, "nothing was tested on the old main")

    def test_issue_or_worktree_changed_while_waiting_for_slots_skips_the_gate(self):
        def move_head(worktree):
            self.git(worktree, "commit", "--allow-empty", "-m", "unreviewed")

        def edit_issue(_worktree):
            self.agenda.write_text(json.dumps({"schema_version": 1, "item": {**self.item, "note": "New"}}))

        checks = [{"id": "gate", "command": ["false"], "covers": ["marker"]}]
        focused = {"request": "Run it", "verificationId": str(uuid.uuid4()), "checks": checks}
        for name, change, options, message in (
            ("issue-b", move_head, {"focusedGate": focused}, "HEAD changed"),
            ("issue-c", move_head, {}, "HEAD changed"),
            ("issue-d", edit_issue, {}, "description changed"),
        ):
            with self.subTest(name=name), self.local_scheduler() as report, ExitStack() as holders:
                worktree = self.branch(name)
                request = self.request(worktree, **options)
                for _ in range(2):
                    git_ops.resources.reserve("development", holders, self.fail)

                def release(**fields):
                    if fields["phase"] == "waiting":
                        change(worktree)
                        holders.close()

                report.side_effect = release
                with self.assertRaisesRegex(git_ops.LifecycleError, message):
                    git_ops.integrate(request)
                receipt = self.receipt(request)
                self.assertEqual((receipt["ci"]["status"], receipt["rebasedCommit"]), ("not_run", None))
        self.assertEqual(self.event_rows(), [])

    def test_merge_cancelled_while_waiting_for_slots_can_run_again(self):
        checks = [{"id": "gate", "command": ["/usr/bin/true"], "covers": ["marker"]}]
        focused = {"request": "Run it", "verificationId": str(uuid.uuid4()), "checks": checks}
        for name, options in (("issue-a", {}), ("issue-b", {"focusedGate": focused})):
            with self.subTest(name=name), self.local_scheduler() as report:
                worktree = self.branch(name)
                request = self.request(worktree, **options)
                # A moved main means that the merge has to rebase the reviewed commit.
                self.git(self.repo, "commit", "--allow-empty", "-m", "manual")

                def interrupt(**fields):
                    if fields["phase"] == "waiting":
                        git_ops.cancel(signal.SIGINT, None)

                report.side_effect = interrupt
                with ExitStack() as holders, mock.patch.object(git_ops, "_cancelled", False):
                    for _ in range(2):
                        git_ops.resources.reserve("development", holders, self.fail)
                    with self.assertRaises(git_ops.Cancelled):
                        git_ops.integrate(request)
                self.assertEqual(self.receipt(request)["status"], "missing")
                self.assertEqual(self.git(worktree, "rev-parse", "HEAD"), request["expectedHead"])
                receipt = git_ops.integrate(request)
                self.assertEqual(receipt["status"], "merged")
                self.assertNotEqual(receipt["rebasedCommit"], request["expectedHead"])

    def test_failed_focused_check_never_merges(self):
        worktree = self.branch("issue-a")
        base = self.git(self.repo, "rev-parse", "HEAD")
        request = self.request(worktree, focusedGate={
            "request": "Use the approved fixture check",
            "verificationId": str(uuid.uuid4()),
            "checks": [{"id": "marker", "command": ["sh", "-c", "echo 'missing marker'; exit 7"],
                        "covers": ["marker"]}],
        })
        self.run_request(request, success=False)
        receipt = self.receipt(request)
        self.assertEqual((receipt["status"], receipt["ci"]["status"]), ("failed", "failed"))
        [outcome] = receipt["ci"]["outcomes"]
        self.assertEqual((outcome["exitCode"], outcome["failure"]), (7, "exit 7"))
        self.assertEqual(Path(outcome["log"]).read_text(), "missing marker\n")
        self.assertEqual(receipt["rebasedCommit"], request["expectedHead"])
        replay = self.run_request(request, success=False)
        self.assertIn("This attempt failed", replay["error"])
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
        self.assertEqual(self.event_rows(), [])

    def test_failed_ci_summary_names_recurring_tests_from_earlier_attempts(self):
        worktree = self.branch("issue-a")
        output = ">> ci phase test: failed\n        FAIL [   0.019s] (1/4) yinz-server tests::flaky\n"
        env = {"YINZ_TEST_CI_EXIT": "101", "YINZ_TEST_CI_OUTPUT": output}
        first = self.request(worktree)
        self.run_request(first, env=env, success=False)
        self.assertNotIn("recurringTests", self.receipt(first)["ci"])
        second = self.request(worktree)
        error = self.run_request(second, env=env, success=False)
        receipt = self.receipt(second)
        ci = receipt["ci"]
        self.assertEqual(ci["recurringTests"], [{"name": "yinz-server tests::flaky", "attempts": [{
            "attemptId": first["attemptId"], "issueKey": "default:issue-a", "status": "failed",
            "timestamp": self.receipt(first)["timestamp"],
        }]}])
        self.assertEqual(
            ci["summary"],
            "phases failed: test; tests: yinz-server tests::flaky; exit 101; recurring: yinz-server tests::flaky "
            f"(also failed in 1 earlier attempt: default:issue-a {first['attemptId']})",
        )
        self.assertIn(ci["summary"], receipt["failure"])
        self.assertEqual(error["error"], receipt["failure"])

    def test_failed_receipt_is_readable_while_the_merge_lock_is_held(self):
        worktree = self.branch("issue-a")
        failed = self.request(worktree)
        self.run_request(failed, env={"YINZ_TEST_CI_EXIT": "1"}, success=False)
        merged = self.run_request(self.request(worktree, skipCiRequest="Skip this test merge."))
        import fcntl
        peek = {"action": "receipt", "repoPath": str(self.repo), "failedOnly": True}
        with (self.repo / ".git" / "yinz-lifecycle" / "merge.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            for policy in ({}, {"failIfBusy": False}, {"failIfBusy": True}):
                query = {**peek, **policy}
                receipt = self.run_request({**query, "attemptId": failed["attemptId"]})
                other = self.run_request({**query, "attemptId": merged["attemptId"]})
                missing = self.run_request({**query, "attemptId": str(uuid.uuid4())})
                self.assertEqual(receipt["status"], "failed")
                self.assertEqual(other["status"], "not_failed")
                self.assertEqual(missing["status"], "missing")
        self.assertEqual(receipt, self.receipt(failed))

    def test_merged_receipt_is_readable_while_the_next_merge_holds_the_lock(self):
        # Completion after a merge re-checks the receipt; it must not wait on
        # the next queued merge's CI gate.
        worktree = self.branch("issue-a")
        merged = self.run_request(self.request(worktree, skipCiRequest="Skip this test merge."))
        self.git(self.repo, "commit", "--allow-empty", "-m", "another issue")
        import fcntl
        query = {"action": "receipt", "repoPath": str(self.repo)}
        with (self.repo / ".git" / "yinz-lifecycle" / "merge.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            for policy in ({}, {"failIfBusy": False}, {"failIfBusy": True}):
                receipt = self.run_request({**query, **policy, "attemptId": merged["attemptId"]})
                saved = self.repo / ".git" / "yinz-lifecycle" / "merges" / f"{merged['attemptId']}.json"
                self.assertEqual(receipt, json.loads(saved.read_text()))
                self.assertEqual(receipt["status"], "merged")
            # Anything that may need reconciling still takes the lock.
            busy = self.run_request({**query, "failIfBusy": True, "attemptId": str(uuid.uuid4())}, success=False)
            self.assertEqual((busy["code"], busy["stage"]), ("lock_busy", "merge-receipt validation"))

    def test_new_attempt_receipts_keep_earlier_failed_attempts_of_the_same_issue(self):
        worktree = self.branch("issue-a")
        other = self.branch("issue-b")
        failed = self.request(worktree)
        output = ">> ci phase test: failed\n     TIMEOUT [  60.004s] (2/9) yinz-screen tests::slow\n"
        self.run_request(failed, env={"YINZ_TEST_CI_EXIT": "101", "YINZ_TEST_CI_OUTPUT": output}, success=False)
        self.run_request(self.request(other), env={"YINZ_TEST_CI_EXIT": "1"}, success=False)
        first = self.receipt(failed)
        self.assertNotIn("previousAttempts", first)
        merges = self.repo / ".git" / "yinz-lifecycle" / "merges"
        (merges / f"{uuid.uuid4()}.json").write_text("not json")
        passed = self.run_request(self.request(worktree))
        self.assertEqual(passed["status"], "merged")
        self.assertEqual(passed["previousAttempts"], [{
            "attemptId": failed["attemptId"], "timestamp": first["timestamp"], "failure": first["failure"],
            "ci": {key: first["ci"][key] for key in ("status", "summary", "log", "exitCode", "phases", "failedTests")},
        }])
        self.assertEqual(passed["previousAttempts"][0]["ci"]["failedTests"], ["yinz-screen tests::slow"])
        self.assertTrue(Path(passed["previousAttempts"][0]["ci"]["log"]).is_file())
        self.assertEqual(self.receipt({"attemptId": passed["attemptId"]})["previousAttempts"], passed["previousAttempts"])

    def test_receipts_without_gate_details_remain_valid_and_malformed_details_are_rejected(self):
        worktree = self.branch("issue-a")
        request = self.request(worktree)
        result = self.run_request(request)
        path = self.repo / ".git" / "yinz-lifecycle" / "merges" / f"{request['attemptId']}.json"
        legacy = {**result, "ci": {"status": "passed", "command": ["cargo", "x", "ci", "check"]}}
        path.write_text(json.dumps(legacy))
        self.assertEqual(self.receipt(request)["ci"], legacy["ci"])
        for ci in ({"phases": [{"name": "lint", "status": "skipped"}]}, {"failedTests": [1]}, {"exitCode": "1"},
                   {"recurringTests": [{"name": "t"}]}, {"recurringTests": [{"name": 1, "attempts": []}]},
                   {"recurringTests": {}}):
            with self.subTest(ci=ci):
                path.write_text(json.dumps({**legacy, "ci": {**legacy["ci"], **ci}}))
                error = self.run_request({"action": "receipt", "repoPath": str(self.repo), "attemptId": request["attemptId"]}, success=False)
                self.assertIn("invalid CI", error["error"])
        path.write_text(json.dumps({**legacy, "previousAttempts": [{"ci": {}}]}))
        error = self.run_request({"action": "receipt", "repoPath": str(self.repo), "attemptId": request["attemptId"]}, success=False)
        self.assertIn("attempt history", error["error"])

    @contextmanager
    def bootstrap_fixture(self, argv=None):
        supervision.subreaper()
        worktree = self.branch("scoped")
        self.git(self.repo, "commit", "--allow-empty", "-m", "advance main")
        manifest = self.root / "pin" / "manifest.json"
        (manifest.parent / "scripts/issue_lifecycle").mkdir(parents=True)
        shutil.copytree(RUNNER.parent / "bootstrap-hooks",
                        manifest.parent / "scripts/issue_lifecycle/bootstrap-hooks")
        request = self.request(
            worktree, issueKey="default/7", skipCiRequest="Approved fixture waiver",
            generation="reviewed:0", planVersion=4, mergeRequest="Authorize the fixture",
            verificationId=str(uuid.uuid4()),
            checks=[{"id": "fixture", "command": argv or ["git", "rev-parse", "HEAD"]}],
        )
        common = self.repo / ".git"
        directory = common / "yinz-lifecycle"
        owners = directory / "worktree-owners.json"
        registry = bootstrap.read(owners)
        registry["owners"][0]["issueKey"] = request["issueKey"]
        bootstrap.publish(owners, registry)
        with mock.patch.dict(os.environ, self.env, clear=True), ExitStack() as locks:
            guard = bootstrap.Guard.__new__(bootstrap.Guard)
            guard.repo, guard.common, guard.directory = self.repo, common, directory
            guard.key, guard.model = request["issueKey"], "fixture-model"
            guard.manifest, guard.locks = manifest, locks
            guard.merge_locked, guard.deadline = False, None
            guard.pin = {"source": request["expectedHead"], "digest": "a" * 64,
                         "workspace": "default", "item": 7, "waiver": request["skipCiRequest"],
                         "tools": {"python3.12": {"path": sys.executable}}}

            def checkpoint(records, bindings, binding, receipt):
                # Installed smoke drives the private acknowledgement command.
                inspection = {**bindings, "tree": receipt["tree"], "checks": receipt["checks"],
                              "pin": guard.pin["digest"], "issueDigest": binding["issueDigest"],
                              "worktree": binding["worktree"], "expires": time.time() + 10,
                              "nonce": str(uuid.uuid4())}
                for file in ("inspection.json", "inspection-response.json", "inspection-consumed.json"):
                    bootstrap.publish(records / file, inspection, new=True)

            with mock.patch.object(guard, "check_pin", side_effect=lambda: bootstrap.no_replacements(self.repo)), (
                mock.patch.object(guard, "inspect_checkpoint", side_effect=checkpoint)
            ):
                yield guard, request, worktree

    @contextmanager
    def bootstrap_completion_fixture(self):
        with self.bootstrap_fixture() as (guard, request, worktree):
            guard.reserve(request)
            attempt = request["attemptId"]
            records, proof = guard.entry(attempt)
            binding = proof["binding"]
            base = self.git(self.repo, "rev-parse", "HEAD")
            # Stand in for a witnessed landing without moving the main ref.
            self.git(worktree, "reset", "--hard", base)
            tree = self.git(self.repo, "rev-parse", "HEAD^{tree}")
            transaction = {"attemptId": attempt, "baseCommit": base, "rebasedCommit": base,
                           "bindingDigest": bootstrap.digest(binding)}
            log = records / "checks/fixture.log"
            log.parent.mkdir()
            log.write_text(base + "\n")
            check = {"id": "fixture", "exitCode": 0, "argv": binding["checks"][0]["command"],
                     "cwd": str(worktree), "log": str(log), "logDigest": bootstrap.file_digest(log), **transaction}
            bootstrap.publish(log.with_suffix(".json"), check)
            receipt = {
                **transaction, "tree": tree, "checks": [check], "status": "merged", "mergedCommit": base,
                "bootstrapPin": guard.pin["digest"], "originalCommit": binding["expectedHead"],
                "issueKey": binding["issueKey"], "issueDigest": binding["issueDigest"],
                "worktree": str(worktree), "branch": binding["expectedBranch"],
                "ci": {"status": "skipped", "command": git_ops.CI_COMMAND, "request": guard.pin["waiver"]},
            }
            bootstrap.publish(records / "entry.json", {**proof, "spent": True})
            bootstrap.publish(records / "receipt.json", receipt)
            guard.inspect_checkpoint(records, transaction, binding, receipt)
            for phase in ("prepared", "committed"):
                bootstrap.publish(records / f"journal/{phase}.json", transaction)
            device = bootstrap.platform(self.repo, guard.common, worktree)
            bootstrap.publish(records / "checkout.json",
                              {**transaction, "tree": tree, "filesystem": device, "syncfs": "completed"})
            with mock.patch.object(bootstrap, "verify_pin", return_value=guard.pin):
                self.assertEqual(guard.receipt(attempt), receipt)
                yield guard, records, transaction

    def test_scoped_agenda_reaps_writer_on_lost_owner(self):
        with self.bootstrap_completion_fixture() as (guard, _, transaction):
            owners = guard.directory / "worktree-owners.json"
            tagged = bootstrap.read(owners)["owners"]
            unrelated = {"issueKey": "default/8", "worktree": str(self.root / "other"), "branch": "other"}
            started = self.root / "agenda-writer"
            applied = self.root / "agenda-applied"
            original = (self.bin / "agenda").read_text().split("\n", 1)[1]
            self.stub("agenda", f'''import os, signal, sys
from pathlib import Path
if sys.argv[4:6] == ["item", "add"]:
    signal.pthread_sigmask(signal.SIG_BLOCK, {{signal.SIGUSR1}})
    marker = Path({str(started)!r})
    pending = marker.with_suffix(".tmp")
    pending.write_text(str(os.getpid()))
    pending.rename(marker)
    signal.sigwait({{signal.SIGUSR1}})
    Path({str(applied)!r}).touch()
    print("{{}}")
    sys.exit(0)
''' + original)
            run = supervision.run
            owner_removed = False

            def supervise(*args, validate, **kwargs):
                def validate_during_write():
                    nonlocal owner_removed
                    validate()
                    if started.exists() and not owner_removed:
                        bootstrap.publish(owners, {"owners": tagged + [unrelated]})
                        validate()
                        bootstrap.publish(owners, {"owners": [unrelated]})
                        owner_removed = True
                        validate()
                        os.kill(int(started.read_text()), signal.SIGUSR1)

                return run(*args, validate=validate_during_write, **{**kwargs, "timeout": 5})

            with mock.patch.object(supervision, "run", side_effect=supervise):
                with self.assertRaisesRegex(git_ops.LifecycleError, "worktree owner changed"):
                    guard.follow_up({**transaction, "argv": [
                        "--workspace", "default", "--json", "item", "add", "Follow-up from #7: smoke", "--note", "note",
                    ]})
            self.assertTrue(owner_removed)
            self.assertFalse(Path(f"/proc/{started.read_text()}").exists())
            self.assertFalse(applied.exists())
            with self.assertRaisesRegex(git_ops.LifecycleError, "displaced bootstrap reservation"):
                guard.receipt(transaction["attemptId"])

    def test_scoped_agenda_uses_final_status_read(self):
        with self.bootstrap_completion_fixture() as (guard, records, transaction):
            status = {"schema_version": 1, "item": {**self.item, "status": "done", "completed": True}}
            prefix = ["--workspace", "default", "--json"]
            complete = {**transaction, "outcome": {"outcomeMet": True, "summary": "landed"}, "stateDigest": "state"}
            file = records / "completion.json"
            identity = bootstrap.record_identity
            run = supervision.run
            writer = mock.Mock(side_effect=AssertionError("launched an Agenda writer"))
            completion_ready = False

            def finish_at_final_receipt(path, **kwargs):
                nonlocal completion_ready
                if path == file:
                    completion_ready = True
                if (path == records / "receipt.json" and (argv is not None or completion_ready)
                        and not bootstrap.read(self.agenda)["item"]["completed"]):
                    bootstrap.publish(self.agenda, status)
                return identity(path, **kwargs)

            def supervise(argv, *args, **kwargs):
                if argv[0] == "agenda" and argv[4:6] in (["item", "add"], ["link", "add"], ["item", "done"]):
                    return writer(argv)
                return run(argv, *args, **kwargs)

            cases = [
                ("add", None, ["item", "add", "Follow-up from #7: smoke", "--note", "note"]),
                ("link", None, ["link", "add", "7", "8", "--kind", "related"]),
                ("fresh done", None, None),
                ("replayed done", "stopped", None),
            ]
            for case, saved, argv in cases:
                with self.subTest(case=case):
                    completion_ready = False
                    file.unlink(missing_ok=True)
                    bootstrap.publish(self.agenda, {"schema_version": 1, "item": self.item})
                    if saved:
                        bootstrap.publish(file, {"attemptId": transaction["attemptId"],
                                                 "bindingDigest": transaction["bindingDigest"],
                                                 "candidate": transaction["rebasedCommit"], "status": saved,
                                                 "outcome": complete["outcome"], "stateDigest": complete["stateDigest"]})
                    with mock.patch.object(bootstrap, "record_identity", side_effect=finish_at_final_receipt), (
                        mock.patch.object(supervision, "run", side_effect=supervise)
                    ):
                        if saved:
                            other_outcome = {"outcomeMet": True, "summary": "recomputed after replay"}
                            self.assertEqual(guard.complete({**complete, "outcome": other_outcome, "stateDigest": "retry"}), {
                                "outcome": complete["outcome"], "stateDigest": complete["stateDigest"],
                            })
                            self.assertEqual(bootstrap.read(file)["status"], "confirmed")
                        else:
                            with self.assertRaisesRegex(git_ops.LifecycleError, "already done|without an admitted writer"):
                                if argv:
                                    guard.follow_up({**transaction, "argv": prefix + argv})
                                else:
                                    guard.complete(complete)
                            if argv is None:
                                self.assertEqual(bootstrap.read(file)["status"], "pending")
                        writer.assert_not_called()

            def finish_pending_item(argv, *args, **kwargs):
                if argv[0] != "agenda" or argv[4:6] != ["item", "done"]:
                    return run(argv, *args, **kwargs)
                self.assertEqual(bootstrap.read(file)["status"], "running")
                kwargs["validate"]()
                bootstrap.publish(self.agenda, status)
                response = {"items": [status["item"]], "completion": {"created_items": []}}
                return subprocess.CompletedProcess(argv, 0, json.dumps(response).encode(), b"")

            file.unlink()
            bootstrap.publish(self.agenda, {"schema_version": 1, "item": self.item})
            with mock.patch.object(supervision, "run", side_effect=finish_pending_item):
                self.assertEqual(guard.complete(complete), {
                    "outcome": complete["outcome"], "stateDigest": complete["stateDigest"],
                })
            self.assertEqual(bootstrap.read(file)["status"], "confirmed")
            receipt = bootstrap.read(records / "receipt.json")
            scope = {"attemptId": transaction["attemptId"], "candidate": receipt["mergedCommit"],
                     "issueDigest": receipt["issueDigest"], "transition": "done", "payload": complete["stateDigest"]}
            self.assertEqual(guard.confirmation({**scope, "challenge": "confirm"}),
                             {"scope": bootstrap.digest(scope), "challenge": "confirm"})

    def test_scoped_agenda_refuses_changes_during_checkout_validation(self):
        with self.bootstrap_completion_fixture() as (guard, records, transaction):
            attempt = transaction["attemptId"]
            path = records / "receipt.json"
            merged = bootstrap.read(path)
            verified = {**merged, "status": "verified"}
            del verified["mergedCommit"]
            completion = records / "completion.json"
            exact_checkout = bootstrap.exact_checkout

            def edit_during_scan(path, *args, **kwargs):
                exact_checkout(path, *args, **kwargs)
                if path == self.repo and (operation != "complete" or completion.exists()):
                    bootstrap.publish(self.agenda, {"schema_version": 1, "item": {**self.item, **change}})

            for operation, call in (
                ("finalize", lambda: guard.receipt(attempt, finalize=True)),
                ("follow-up", lambda: guard.follow_up({"attemptId": attempt, "argv": [
                    "--workspace", "default", "--json", "item", "add", "Follow-up from #7: smoke", "--note", "note",
                ]})),
                ("complete", lambda: guard.complete({
                    "attemptId": attempt, "outcome": {"outcomeMet": True, "summary": "landed"}, "stateDigest": "state",
                })),
            ):
                for change in ({"note": "changed requirements"}, {"status": "waiting"}):
                    with self.subTest(operation=operation, change=change):
                        original = verified if operation == "finalize" else merged
                        bootstrap.publish(path, original)
                        bootstrap.publish(self.agenda, {"schema_version": 1, "item": self.item})
                        completion.unlink(missing_ok=True)
                        with (
                            mock.patch.object(bootstrap, "exact_checkout", side_effect=edit_during_scan),
                            mock.patch.object(
                                guard, "guarded_agenda", side_effect=AssertionError("launched an Agenda writer"),
                            ) as writer,
                        ):
                            with self.assertRaisesRegex(git_ops.LifecycleError, "Bootstrap Agenda item .*changed"):
                                call()
                            writer.assert_not_called()
                        self.assertEqual(bootstrap.read(path), original)
                        self.assertEqual(bootstrap.read(self.agenda)["item"], {**self.item, **change})
                        if operation == "complete":
                            self.assertEqual(bootstrap.read(completion)["status"], "pending")

    def test_scoped_checkout_identity_survives_final_agenda_read(self):
        with self.bootstrap_completion_fixture() as (guard, records, transaction):
            attempt = transaction["attemptId"]
            candidate = transaction["rebasedCommit"]
            receipt_path = records / "receipt.json"
            merged = bootstrap.read(receipt_path)
            verified = {key: value for key, value in merged.items() if key != "mergedCommit"}
            verified["status"] = "verified"
            completion = records / "completion.json"
            check_issue = guard.check_issue
            request = {"attemptId": attempt}
            operations = (
                ("finalize", lambda: guard.receipt(attempt, finalize=True)),
                ("follow-up add", lambda: guard.follow_up({**request, "argv": [
                    "--workspace", "default", "--json", "item", "add", "Follow-up from #7: smoke", "--note", "note",
                ]})),
                ("follow-up link", lambda: guard.follow_up({**request, "argv": [
                    "--workspace", "default", "--json", "link", "add", "7", "8", "--kind", "related",
                ]})),
                ("complete", lambda: guard.complete({**request,
                    "outcome": {"outcomeMet": True, "summary": "landed"}, "stateDigest": "state",
                })),
            )

            checkouts = (self.repo, Path(merged["worktree"]))
            for checkout in checkouts:
                self.git(checkout, "update-index", "--split-index")
            for checkout in checkouts:
                tracked = checkout / "base.txt"
                for operation, call in operations:
                    for edit in ("tracked bytes", "index flags"):
                        with self.subTest(checkout=checkout.name, operation=operation, edit=edit):
                            receipt = verified if operation == "finalize" else merged
                            bootstrap.publish(receipt_path, receipt)
                            completion.unlink(missing_ok=True)
                            reads = 0

                            def change_checkout(binding, *, allow_done=False):
                                nonlocal reads
                                status = check_issue(binding, allow_done=allow_done)
                                if allow_done and (operation != "complete" or completion.exists()):
                                    reads += 1
                                    if reads == 2:
                                        if edit == "tracked bytes":
                                            tracked.write_text("edit\n")
                                        else:
                                            self.git(checkout, "update-index", "--assume-unchanged", tracked.name)
                                return status

                            try:
                                with (
                                    mock.patch.object(guard, "check_issue", side_effect=change_checkout),
                                    mock.patch.object(
                                        guard, "guarded_agenda", side_effect=AssertionError("launched an Agenda writer"),
                                    ) as writer,
                                ):
                                    with self.assertRaisesRegex(git_ops.LifecycleError, "checkout or index changed in flight"):
                                        call()
                                    writer.assert_not_called()
                                self.assertEqual(reads, 2)
                                for path in checkouts:
                                    self.assertEqual(self.git(path, "rev-parse", "HEAD"), candidate)
                                self.assertEqual(bootstrap.read(receipt_path), receipt)
                                self.assertEqual(bootstrap.read(self.agenda)["item"], self.item)
                                if operation == "complete":
                                    self.assertEqual(bootstrap.read(completion)["status"], "pending")
                            finally:
                                if edit == "index flags":
                                    self.git(checkout, "update-index", "--no-assume-unchanged", tracked.name)
                                else:
                                    tracked.write_text("base\n")

    def test_scoped_agenda_writer_rechecks_checkout_at_launch(self):
        with self.bootstrap_completion_fixture() as (guard, _, transaction):
            tracked = guard.repo / "base.txt"
            guarded_agenda = guard.guarded_agenda
            launch = mock.Mock(side_effect=AssertionError("launched an Agenda writer"))

            def edit_before_launch(*args):
                tracked.write_text("edit\n")
                with mock.patch.object(subprocess, "Popen", launch):
                    return guarded_agenda(*args)

            with mock.patch.object(guard, "guarded_agenda", side_effect=edit_before_launch):
                with self.assertRaisesRegex(git_ops.LifecycleError, "checkout or index changed in flight"):
                    guard.follow_up({**transaction, "argv": [
                        "--workspace", "default", "--json", "item", "add", "Follow-up from #7: smoke", "--note", "note",
                    ]})
            launch.assert_not_called()
            self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), transaction["rebasedCommit"])

    def test_scoped_done_confirmation_refuses_reopen_during_intent_read(self):
        with self.bootstrap_completion_fixture() as (guard, records, transaction):
            receipt = bootstrap.read(records / "receipt.json")
            scope = {"attemptId": transaction["attemptId"], "candidate": receipt["mergedCommit"],
                     "issueDigest": receipt["issueDigest"], "transition": "done", "payload": "state"}
            request = {**scope, "challenge": "confirm"}
            completion = records / "completion.json"
            intent = {"attemptId": scope["attemptId"], "candidate": scope["candidate"],
                      "bindingDigest": receipt["bindingDigest"], "stateDigest": scope["payload"],
                      "outcome": {"outcomeMet": True, "summary": "landed"}, "status": "confirmed"}
            bootstrap.publish(completion, intent)
            bootstrap.publish(self.agenda, {"schema_version": 1, "item": {
                **self.item, "status": "done", "completed": True,
            }})
            self.assertEqual(guard.confirmation(request), {"scope": bootstrap.digest(scope), "challenge": "confirm"})
            for field in ("attemptId", "bindingDigest", "candidate", "stateDigest", "status"):
                with self.subTest(field=field):
                    bootstrap.publish(completion, {**intent, field: "unmatched"})
                    with self.assertRaisesRegex(git_ops.LifecycleError, "Done state differs"):
                        guard.confirmation(request)
            bootstrap.publish(completion, intent)
            read = bootstrap.read

            def reopen_on_intent(path):
                if path == completion:
                    bootstrap.publish(self.agenda, {"schema_version": 1, "item": self.item})
                return read(path)

            with mock.patch.object(bootstrap, "read", side_effect=reopen_on_intent):
                with self.assertRaisesRegex(git_ops.LifecycleError, "Done state differs"):
                    guard.confirmation(request)
            self.assertEqual(bootstrap.read(self.agenda)["item"], self.item)
            self.assertEqual(bootstrap.read(completion), intent)

    def test_scoped_agenda_refuses_guard_changes_during_final_status_read(self):
        with self.bootstrap_completion_fixture() as (guard, records, transaction):
            attempt = transaction["attemptId"]
            candidate = transaction["rebasedCommit"]
            worktree = Path(bootstrap.read(records / "entry.json")["binding"]["worktree"])
            journal = records / "journal/committed.json"
            check_issue = guard.check_issue
            reads = 0

            def change_guard(binding, *, allow_done=False):
                nonlocal reads
                status = check_issue(binding, allow_done=allow_done)
                reads += 1
                if reads == 2:
                    change()
                return status

            for change, error in (
                (lambda: self.git(worktree, "reset", "--hard", "HEAD^"), "issue branch or HEAD changed"),
                (journal.unlink, "evidence changed in flight"),
            ):
                with self.subTest(error=error):
                    reads = 0
                    try:
                        with (
                            mock.patch.object(guard, "check_issue", side_effect=change_guard),
                            mock.patch.object(
                                guard, "guarded_agenda", side_effect=AssertionError("launched an Agenda writer"),
                            ) as writer,
                        ):
                            with self.assertRaisesRegex(git_ops.LifecycleError, error):
                                guard.follow_up({"attemptId": attempt, "argv": [
                                    "--workspace", "default", "--json", "link", "add", "7", "8", "--kind", "related",
                                ]})
                            writer.assert_not_called()
                    finally:
                        self.git(worktree, "reset", "--hard", candidate)
                    self.assertEqual(reads, 2)

    def test_scoped_agenda_refuses_main_restored_during_final_status_read(self):
        with self.bootstrap_fixture() as (guard, request, _):
            guard.reserve(request)
            attempt = request["attemptId"]
            records = guard.attempt_directory(attempt)
            path = records / "receipt.json"
            publish = bootstrap.publish

            def interrupt_final_receipt(file, value, **kwargs):
                if file == path and value["status"] == "merged":
                    raise OSError("interrupted merged receipt write")
                return publish(file, value, **kwargs)

            with mock.patch.object(bootstrap, "publish", side_effect=interrupt_final_receipt):
                with self.assertRaisesRegex(git_ops.LifecycleError, "interrupted merged receipt write"):
                    guard.integrate(request)
            verified = bootstrap.read(path)
            self.assertEqual(verified["status"], "verified")
            base, candidate = verified["baseCommit"], verified["rebasedCommit"]
            self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), candidate)
            check_issue = guard.check_issue
            completion = records / "completion.json"
            reads = 0

            def restore_during_final_read(binding, *, allow_done=False):
                nonlocal reads
                status = check_issue(binding, allow_done=allow_done)
                # Completion writes its intent between the initial and final receipt reads.
                if allow_done and (operation != "complete" or completion.exists()):
                    reads += 1
                    if reads == 2:
                        self.git(self.repo, "reset", "--hard", base)
                return status

            operation = "replay"
            with mock.patch.object(guard, "check_issue", side_effect=restore_during_final_read):
                with self.assertRaisesRegex(git_ops.LifecycleError, "Local main changed"):
                    guard.integrate(request)
                self.assertEqual(bootstrap.read(path), verified)
                self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
                self.git(self.repo, "reset", "--hard", candidate)
            merged = guard.integrate(request)
            self.assertEqual(merged["status"], "merged")

            for operation, call, args in (
                ("follow-up", guard.follow_up, {"argv": [
                    "--workspace", "default", "--json", "item", "add", "Follow-up from #7: smoke", "--note", "note",
                ]}),
                ("complete", guard.complete, {
                    "outcome": {"outcomeMet": True, "summary": "landed"}, "stateDigest": "state",
                }),
            ):
                reads = 0
                with (
                    self.subTest(operation=operation),
                    mock.patch.object(guard, "check_issue", side_effect=restore_during_final_read),
                    mock.patch.object(
                        guard, "guarded_agenda", side_effect=AssertionError("launched an Agenda writer"),
                    ) as writer,
                ):
                    with self.assertRaisesRegex(git_ops.LifecycleError, "Local main changed"):
                        call({"attemptId": attempt, **args})
                    writer.assert_not_called()
                    self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
                    self.git(self.repo, "reset", "--hard", candidate)
            self.assertEqual(bootstrap.read(completion)["status"], "pending")
            self.assertFalse(bootstrap.read(self.agenda)["item"]["completed"])

    @contextmanager
    def unrelated_child(self):
        # A caller can already own children such as a multiprocessing resource
        # tracker. A pipe keeps this one alive until the caller closes it.
        with subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"],
                              stdin=subprocess.PIPE) as child:
            yield
            self.assertIsNone(child.poll(), "the transaction stopped a pre-existing child")

    def test_scoped_bootstrap_exact_ref_and_existing_hooks(self):
        with self.bootstrap_fixture() as (guard, request, worktree):
            hooks = self.root / "effective-hooks"
            hooks.mkdir()
            self.git(self.repo, "config", "core.hooksPath", str(hooks))
            events = self.root / "hook-events"
            ref_hook = hooks / "reference-transaction"
            ref_hook.write_text(
                '#!/bin/sh\n'
                f'printf "%s:%s:" "$1" "$(git config --get core.hooksPath)" >> "{events}"\n'
                f'cat >> "{events}"\n'
            )
            ref_hook.chmod(0o755)
            post = hooks / "post-merge"
            post.write_text(f'#!/bin/sh\nprintf "post:%s\n" "$1" >> "{events}"\n')
            post.chmod(0o755)
            base = self.git(self.repo, "rev-parse", "HEAD")
            guard.reserve(request)
            with self.unrelated_child():
                receipt = guard.integrate(request)
            candidate = self.git(worktree, "rev-parse", "HEAD")
            self.assertNotEqual(candidate, request["expectedHead"])
            self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), candidate)
            self.assertEqual(receipt["checks"][0]["logDigest"],
                             bootstrap.file_digest(Path(receipt["checks"][0]["log"])))
            self.assertEqual(Path(receipt["checks"][0]["log"]).read_text().strip(), candidate)
            log = events.read_text()
            for phase in ("prepared", "committed"):
                self.assertIn(f"{phase}:{hooks}:{base} {candidate} refs/heads/main", log)
            self.assertTrue(log.endswith("post:0\n"), log)

    def test_scoped_bootstrap_check_isolation_and_cancellation(self):
        with tempfile.TemporaryDirectory(dir=self.root) as directory:
            path = Path(directory)
            module = path / "cached_input.py"
            module.write_text("value = 'stale'\n")
            when = module.stat().st_mtime_ns
            py_compile.compile(str(module), doraise=True)
            module.write_text("value = 'fresh'\n")
            os.utime(module, ns=(when, when))
            check = ["python3.12", "-B", "-c", "import cached_input; print(cached_input.value)"]
            supervision.subreaper()
            with mock.patch.dict(os.environ, {**self.env, bootstrap.PIN: "private",
                                              "SWAMP_EXTENSIONS_DIR": "/hidden"}, clear=True):
                check[-1] += "; import os; assert not any(k.startswith(('SWAMP_', 'YINZ_LEGACY_BOOTSTRAP_')) for k in os.environ)"
                log = path / "check.log"
                self.assertEqual(bootstrap.run_argv(check, path, log, 10), 0)
                self.assertEqual(log.read_text(), "fresh\n")
                marker = path / "pid"
                argv = [sys.executable, "-c", "import os,sys,time,pathlib; os.setsid(); "
                        "pathlib.Path(sys.argv[1]).write_text(str(os.getpid())); time.sleep(30)", str(marker)]

                def cancel():
                    if marker.exists() and marker.stat().st_size:
                        raise git_ops.Cancelled("marker reached")

                with mock.patch.object(git_ops, "check_cancelled", side_effect=cancel):
                    with self.assertRaisesRegex(git_ops.Cancelled, "marker reached"):
                        bootstrap.run_argv(["sh", "-c", '"$@" & wait', "sh", *argv], path, path / "cancel.log", 10)
                self.assertFalse(Path(f"/proc/{marker.read_text()}").exists())

    def test_scoped_bootstrap_entry_and_receipt_matrix(self):
        with self.bootstrap_fixture() as (guard, request, worktree):
            pre_bootstrap = self.root / "legacy-helper"
            pre_bootstrap.mkdir()
            # Parent of the first scoped bootstrap in the published history.
            revision = "1dded1954964150287677f83e10b8d6781bcb579"
            for name in ("git_ops.py", "config.py", "workspace.py"):
                contents = subprocess.check_output(
                    ["git", "-C", str(RUNNER.parents[2]), "show", f"{revision}:scripts/issue_lifecycle/{name}"],
                    env=self.env,
                )
                (pre_bootstrap / name).write_bytes(contents)
            legacy_request = {**request, "attemptId": str(uuid.uuid4())}

            def old_refusal(main):
                old = subprocess.run([sys.executable, str(pre_bootstrap / "git_ops.py")],
                                     input=json.dumps(legacy_request), capture_output=True, text=True,
                                     env=self.env, timeout=10)
                self.assertNotEqual(old.returncode, 0, old.stdout)
                self.assertIn("Worktree or branch already belongs", json.loads(old.stdout)["error"])
                self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), main)
                self.assertFalse((guard.directory / "merges" / f"{legacy_request['attemptId']}.json").exists())

            guard.reserve(request)
            attempt = request["attemptId"]
            base = self.git(self.repo, "rev-parse", "HEAD")
            # The pre-feature executable's fresh alternate attempt also uses
            # the merge lock. Probe it while the guarded attempt is idle.
            guard.locks.close()
            guard.merge_locked = False
            old_refusal(base)
            self.assertEqual(guard.receipt(attempt)["status"], "unspent")
            merged = guard.integrate(request)
            records = guard.attempt_directory(attempt)
            (records / "receipt.json").unlink()
            shutil.rmtree(records / "journal")
            self.git(self.repo, "reset", "--hard", base)
            guard.locks.close()
            guard.merge_locked = False
            old_refusal(base)
            with self.assertRaisesRegex(git_ops.LifecycleError, "Missing receipt for spent"):
                guard.integrate(request)
            self.assertEqual(self.git(worktree, "rev-parse", "HEAD"), merged["rebasedCommit"])
            self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)

    def test_scoped_verification_timeout_retains_check_log(self):
        check = [sys.executable, "-B", "-c",
                 "from threading import Event; print('partial check output', flush=True); Event().wait()"]
        with self.bootstrap_fixture(check) as (guard, request, _):
            with mock.patch.object(git_ops, "CHECK_TIMEOUT_SECONDS", 2):
                result = guard.operation({**request, "action": "check", "argv": check})
            log = Path(result["bootstrapLog"])
            self.assertEqual(log.parent.parent, guard.directory / "bootstrap-verifications")
            self.assertEqual(log.name, "check.log")
            self.assertEqual(log.read_text(), "partial check output\n")
            self.assertIsNone(result["exitCode"])
            self.assertTrue(result["timedOut"])
            self.assertGreaterEqual(result["durationMs"], 2000)
            self.assertTrue(result["worktreeUnchanged"])

    def test_scoped_bootstrap_failed_check_or_log_blocks_prepare(self):
        with self.bootstrap_fixture(["sh", "-c", "echo failed; exit 7"]) as (guard, request, _):
            guard.reserve(request)
            base = self.git(self.repo, "rev-parse", "HEAD")
            with self.assertRaisesRegex(git_ops.LifecycleError, "Scoped check fixture failed"):
                guard.integrate(request)
            records = guard.attempt_directory(request["attemptId"])
            self.assertEqual((records / "checks/fixture.log").read_text(), "failed\n")
            status = bootstrap.bootstrap_status(guard.directory, guard.key, guard.manifest)
            self.assertEqual(status["records"], str(records))
            self.assertEqual(status["stage"], "scoped-checks")
            self.assertIn(str(records / "checks/fixture.log"), status["failure"])
            self.assertFalse((records / "journal").exists())
            self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)

    def test_scoped_bootstrap_fixture_environment_is_disposable(self):
        poisoned = {"GIT_DIR": "/poison", "GIT_CONFIG_COUNT": "42", "SWAMP_REPO_DIR": "/poison",
                    "SWAMP_API_KEY": "poison", "AGENDA_WORKSPACE": "poison", bootstrap.PIN: "/poison"}
        with mock.patch.dict(os.environ, poisoned):
            environment = fixture_environment(self.root, self.bin)
        self.assertTrue(poisoned.keys().isdisjoint(environment))
        self.assertEqual(Path(environment["HOME"]).parent, self.root)
        self.assertEqual(self.git(self.repo, "rev-parse", "--absolute-git-dir"), str(self.repo / ".git"))

        source = RUNNER.parents[2]
        for relative in ("scripts/issue-lifecycle", "extensions/behaviors/_lib/bootstrap_dispatch.ts",
                         *(f"workflows/workflow-yinz-issue-{kind}.yaml" for kind in bootstrap.ROUTES)):
            path = self.repo / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source / relative, path)
        shutil.copytree(RUNNER.parent, self.repo / "scripts/issue_lifecycle",
                        ignore=shutil.ignore_patterns("unit", "__pycache__"))
        (self.repo / ".swamp.yaml").write_text("fixture: true\n")
        self.git(self.repo, "add", ".")
        self.git(self.repo, "commit", "-m", "add reviewed bootstrap sources")
        oid = self.git(self.repo, "rev-parse", "HEAD")
        bundle = self.root / "pin"
        home = self.root / "home/.swamp"
        deno = home / "deno/deno"
        deno.parent.mkdir(parents=True)
        deno.write_text("#!/bin/sh\nexit 0\n")
        deno.chmod(0o755)
        package = home / "deno-cache/npm/registry.npmjs.org/zod/4.6.7"
        package.mkdir(parents=True)
        (package / "package.json").write_text("{}")
        with mock.patch.dict(os.environ, self.env, clear=True), redirect_stdout(io.StringIO()):
            supervision.subreaper()
            try:
                bootstrap.setup_bundle(argparse.Namespace(control=self.repo, bundle=bundle,
                                       source=oid, workspace="default", item=7, waiver="Fixture waiver"))
                manifest = bundle / "manifest.json"
                pin = bootstrap.verify_pin(manifest, routes=False)
                env = {**self.env, bootstrap.PIN: str(manifest), **bootstrap.swamp_routes(bundle)}
                args = [sys.executable, "-I", "-B", str(bundle / "scripts/issue_lifecycle/legacy_merge_bootstrap.py"),
                        "waiter", str(manifest)]
                request = {"action": "bootstrap-bind", "repoPath": str(self.repo),
                           "workspace": "default", "itemId": 7, "modelId": "fixture"}
                worktree = self.root / "linked"
                self.git(self.repo, "worktree", "add", "-b", "linked", str(worktree), oid)
                marker = self.root / "original-check-descendant"
                child_code = ("import os,pathlib,signal,sys,time; os.setsid(); "
                              "signal.signal(signal.SIGTERM,signal.SIG_IGN); "
                              "pathlib.Path(sys.argv[1]).write_text(str(os.getpid())); time.sleep(30)")
                issues = self.repo / ".git/yinz-lifecycle/issues"
                issues.mkdir(parents=True)
                lock = issues / (hashlib.sha256(b"default/7").hexdigest() + ".lock")
                with subprocess.Popen(args, cwd=self.repo, env=env,
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as waiter:
                    def send(data):
                        waiter.stdin.write(json.dumps({"repoPath": str(self.repo), **data}).encode() + b"\n")
                        waiter.stdin.flush()

                    def reply():
                        self.assertTrue(select.select([waiter.stdout], [], [], 10)[0])
                        return json.loads(waiter.stdout.readline())["result"]

                    try:
                        send(request)
                        self.assertEqual(reply()["pin"], pin["digest"])
                        send({"action": "check", "expectedHead": oid, "worktree": str(worktree),
                              "expectedBranch": "linked",
                              "argv": ["sh", "-c", '"$@" & wait', "sh", sys.executable,
                                       "-c", child_code, str(marker)]})
                        def started():
                            if select.select([waiter.stdout], [], [], 0)[0]:
                                self.fail(f"Check ended before starting the descendant: {waiter.stdout.readline()!r}")
                            return marker.exists() and marker.stat().st_size

                        self.wait_for("independent original-check descendant", started)
                        with lock.open("a") as contender:
                            with self.assertRaises(BlockingIOError):
                                fcntl.flock(contender, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            waiter.stdin.close()
                            waiter.stdin = None
                            _, errors = waiter.communicate(timeout=10)
                            self.assertIn(b"dispatcher channel closed", errors)
                            self.assertFalse(Path(f"/proc/{marker.read_text()}").exists())
                            fcntl.flock(contender, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    finally:
                        if waiter.stdin is not None:
                            waiter.stdin.close()
                            waiter.stdin = None
                            waiter.communicate(timeout=10)
            finally:
                for directory, _, _ in os.walk(bundle):
                    Path(directory).chmod(0o700)

    def test_scoped_bootstrap_rejects_replacement_objects(self):
        with self.bootstrap_fixture() as (guard, request, _):
            self.git(self.repo, "replace", request["expectedHead"], self.git(self.repo, "rev-parse", "HEAD"))
            with self.assertRaisesRegex(git_ops.LifecycleError, "replacement refs"):
                guard.reserve(request)
            self.assertEqual(guard.status()["status"], "unreserved")

    def test_scoped_bootstrap_rejects_another_device_before_reserving(self):
        with self.bootstrap_fixture() as (guard, request, worktree):
            stat = Path.stat
            device = self.repo.stat().st_dev

            def other_device(path, *args, **kwargs):
                result = stat(path, *args, **kwargs)
                if path == guard.common / "objects":
                    return mock.Mock(wraps=result, st_dev=device + 1)
                return result

            with mock.patch.object(Path, "stat", other_device):
                with self.assertRaisesRegex(git_ops.LifecycleError, "share one device"):
                    guard.reserve(request)
            self.assertEqual(guard.status()["status"], "unreserved")
            with self.assertRaisesRegex(git_ops.LifecycleError, "filesystem changed"):
                bootstrap.sync_git(self.repo, device + 1)

    def test_scoped_bootstrap_requires_git_durability(self):
        with self.bootstrap_fixture() as (guard, request, worktree):
            guard.reserve(request)
            with mock.patch.object(bootstrap, "sync_git", side_effect=OSError("fixture syncfs failure")):
                with self.assertRaisesRegex(git_ops.LifecycleError, "fixture syncfs failure"):
                    guard.integrate(request)
            self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), self.git(worktree, "rev-parse", "HEAD"))
            with self.assertRaises(FileNotFoundError):
                guard.receipt(request["attemptId"], finalize=True)

    def test_scoped_bootstrap_requires_exact_tracked_checkouts(self):
        with self.bootstrap_fixture() as (guard, request, worktree):
            for checkout in (self.repo, worktree):
                self.git(checkout, "update-index", "--assume-unchanged", "base.txt")
                original = (checkout / "base.txt").read_bytes()
                (checkout / "base.txt").write_bytes(b"masked")
                self.assertEqual(self.git(checkout, "status", "--porcelain"), "")
                with self.assertRaisesRegex(git_ops.LifecycleError, "Masked"):
                    guard.reserve(request)
                (checkout / "base.txt").write_bytes(original)
                self.git(checkout, "update-index", "--no-assume-unchanged", "base.txt")
            self.assertEqual(guard.status()["status"], "unreserved")

    def test_scoped_bootstrap_cancels_active_prepared_hook(self):
        with self.bootstrap_fixture() as (guard, request, _):
            hook = self.repo / ".git/hooks/reference-transaction"
            hook.parent.mkdir(exist_ok=True)
            marker = self.root / "nested-hook-pid"
            script = "import os,sys,time,pathlib; pathlib.Path(sys.argv[1]).write_text(str(os.getpid())); time.sleep(30)"
            hook.write_text('#!/bin/sh\ncase "$(cat)" in\n'
                            f'*refs/heads/main*) setsid {sys.executable} -c {shlex.quote(script)} "{marker}" ;;\n'
                            'esac\n')
            hook.chmod(0o755)
            guard.reserve(request)
            base = self.git(self.repo, "rev-parse", "HEAD")
            original = git_ops.check_cancelled

            def cancel():
                original()
                if marker.exists() and marker.stat().st_size:
                    raise git_ops.Cancelled("active prepared hook reached")

            with self.unrelated_child(), mock.patch.object(git_ops, "check_cancelled", side_effect=cancel):
                with self.assertRaisesRegex(git_ops.LifecycleError, "active prepared hook reached"):
                    guard.integrate(request)
            self.assertFalse(Path(f"/proc/{marker.read_text()}").exists())
            self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
            self.assertFalse((self.repo / ".git/refs/heads/main.lock").exists())

    def test_scoped_bootstrap_refuses_implementation_only_closeout(self):
        with self.bootstrap_fixture() as (guard, request, worktree):
            guard.reserve(request)
            merged = guard.integrate(request)
            refused = self.run_request({
                **request, "action": "closeout-cleanup", "attemptId": str(uuid.uuid4()),
                "cleanupId": str(uuid.uuid4()),
                "implementation": {"head": merged["rebasedCommit"], "worktree": str(worktree), "branch": "scoped"},
            }, success=False)
            self.assertIn("Guarded attempt", refused["error"])
            self.assertTrue(worktree.exists())

    def wait_for_output(self, process, marker):
        """Read a helper's stderr up to an observable message rather than waiting for a delay."""
        deadline = time.monotonic() + 10
        observed = b""
        while marker.encode() not in observed:
            self.assertTrue(select.select([process.stderr], [], [], max(0, deadline - time.monotonic()))[0],
                            f"Timed out waiting for {marker!r}: {observed!r}")
            block = os.read(process.stderr.fileno(), 4096)
            self.assertTrue(block, f"Helper exited before {marker!r}: {observed!r}")
            observed += block

    def gate_events(self, name):
        return [row["event"] for row in self.event_rows() if row["branch"] == name]

    def start_gate(self, name, *, starts=1, worktree=None):
        """Queue a merge whose gate runs until release(), and wait for it to be running."""
        worktree = worktree or self.branch(name)
        request = self.request(worktree)
        process = self.start_request(request, {"YINZ_TEST_WAIT": "1"})
        self.wait_for(f"{name} gate", lambda: self.gate_events(name).count("start") == starts)
        return worktree, request, process

    def release(self, name, *, failing=False):
        if failing:
            (self.root / f"{name}.fail").touch()
        (self.root / f"{name}.release").touch()

    def finish(self, process, code=0):
        stdout, stderr = process.communicate(timeout=15)
        self.assertEqual(process.returncode, code, stderr)
        return json.loads(stdout)

    def assert_reviewed(self, worktree, request):
        """The issue branch is checked out, clean and exactly as it was reviewed."""
        self.assertEqual(self.git(worktree, "branch", "--show-current"), request["expectedBranch"])
        self.assertEqual(self.git(worktree, "rev-parse", "HEAD"), request["expectedHead"])
        git_ops.clean(worktree)

    def assert_stacked(self, worktree, request, candidate):
        """The worktree tests on another merge's candidate while its branch stays as reviewed."""
        self.assertEqual(self.git(worktree, "branch", "--show-current"), "")
        self.assertEqual(self.git(worktree, "rev-parse", "HEAD^"), candidate)
        self.assertEqual(self.git(worktree, "rev-parse", request["expectedBranch"]), request["expectedHead"])

    def test_two_gates_run_at_once_and_land_in_queue_order(self):
        base = self.git(self.repo, "rev-parse", "main")
        first_tree, _, first = self.start_gate("issue-a")
        second_tree, second_request, second = self.start_gate("issue-b")
        self.assert_stacked(second_tree, second_request, self.git(first_tree, "rev-parse", "HEAD"))
        third_tree = self.branch("issue-c")
        third = self.start_request(self.request(third_tree), {"YINZ_TEST_WAIT": "1"})
        self.wait_for_output(third, "Waiting in the merge queue behind default:issue-a, default:issue-b\n")
        # A result that arrives early waits for its turn to land.
        self.release("issue-b")
        self.wait_for_output(second, "Gate passed; waiting behind default:issue-a\n")
        self.assertEqual(self.git(self.repo, "rev-parse", "main"), base)
        self.assertEqual(self.gate_events("issue-c"), [])
        self.release("issue-a")
        landed = self.finish(first)
        stacked = self.finish(second)
        self.assertEqual((landed["baseCommit"], stacked["baseCommit"]), (base, landed["mergedCommit"]))
        self.assertNotIn("restarts", stacked)
        self.assertEqual(self.git(second_tree, "branch", "--show-current"), "issue-b")
        self.assertEqual(self.git(second_tree, "rev-parse", "issue-b"), stacked["mergedCommit"])
        self.release("issue-c")
        last = self.finish(third)
        self.assertEqual(last["baseCommit"], stacked["mergedCommit"])
        self.assertEqual(self.git(self.repo, "rev-parse", "main"), last["mergedCommit"])
        self.assertEqual([self.gate_events(name) for name in ("issue-a", "issue-b", "issue-c")], [["start", "end"]] * 3)
        self.assertEqual(self.queued(), [])

    def test_failed_merge_ahead_restarts_the_next_one_without_its_commits(self):
        for stage in ("testing", "passed", "failed"):
            with self.subTest(stage=stage):
                base = self.git(self.repo, "rev-parse", "main")
                ahead, behind = f"ahead-{stage}", f"behind-{stage}"
                first_tree, _, first = self.start_gate(ahead)
                second_tree, _, second = self.start_gate(behind)
                gate = self.event_rows()[-1]["pid"]
                if stage != "testing":
                    self.release(behind, failing=stage == "failed")
                    self.wait_for_output(second, f"Gate {stage}; waiting behind default:{ahead}\n")
                    (self.root / f"{behind}.fail").unlink(missing_ok=True)
                self.release(ahead, failing=True)
                self.assertIn("exit 3", self.finish(first, 1)["error"])
                self.wait_for_output(second, "Restarting the merge: the merge ahead did not land\n")
                self.release(behind)
                merged = self.finish(second)
                self.assertEqual((merged["baseCommit"], merged["status"]), (base, "merged"))
                self.assertEqual(self.git(self.repo, "log", "--format=%s", f"{base}..main"), behind)
                self.assertFalse((self.repo / f"{ahead}.txt").exists())
                self.assertEqual(self.git(second_tree, "rev-parse", behind), merged["mergedCommit"])
                [restart] = merged["restarts"]
                self.assertEqual(restart["reason"], "the merge ahead did not land")
                self.assertEqual(restart["baseCommit"], self.git(first_tree, "rev-parse", ahead))
                self.assertEqual(restart["ci"]["status"], {"testing": "stopped"}.get(stage, stage))
                discarded = Path(merged["ci"]["log"]).parent
                self.assertTrue((discarded.with_name(f"{discarded.name}-restart-1") / "ci-check.log").is_file())
                self.assertEqual(self.gate_events(behind).count("start"), 2)
                if stage == "testing":
                    self.assertEqual(self.gate_events(behind).count("end"), 1, "the doomed gate was stopped")
                    with self.assertRaises(ProcessLookupError):
                        os.kill(gate, 0)

    def test_stacked_failure_counts_only_once_the_merge_ahead_lands(self):
        first_tree, _, first = self.start_gate("issue-a")
        second_tree, request, second = self.start_gate("issue-b")
        self.release("issue-b", failing=True)
        self.wait_for_output(second, "Gate failed; waiting behind default:issue-a\n")
        self.assertEqual(self.run_request({**request, "action": "receipt", "failedOnly": True})["status"], "missing")
        self.release("issue-a")
        landed = self.finish(first)
        self.assertIn("exit 3", self.finish(second, 1)["error"])
        receipt = self.receipt(request)
        self.assertEqual((receipt["status"], receipt["ci"]["status"], receipt["ci"]["exitCode"]), ("failed", "failed", 3))
        # Its base is part of main now, so repair starts from the rebased branch.
        self.assertEqual(self.git(second_tree, "branch", "--show-current"), "issue-b")
        self.assertEqual(self.git(second_tree, "rev-parse", "issue-b"), receipt["rebasedCommit"])
        self.assertEqual(self.git(second_tree, "rev-parse", "issue-b^"), landed["mergedCommit"])
        self.assertEqual(self.git(self.repo, "rev-parse", "main"), landed["mergedCommit"])

    def test_conflict_with_the_merge_ahead_matters_only_if_that_lands(self):
        for probed in (True, False):
            for lands in (True, False):
                with self.subTest(probed=probed, lands=lands):
                    ahead, behind = (f"{name}-{probed}-{lands}".lower() for name in ("ahead", "behind"))
                    trees = {name: self.branch(name) for name in (ahead, behind)}
                    for name, worktree in trees.items():
                        self.commit_file(worktree, "base.txt", name, "competing edit")
                    if not probed and lands:
                        self.disable_control_probe(trees[ahead])
                    _, _, first = self.start_gate(ahead, worktree=trees[ahead])
                    request = self.request(trees[behind])
                    second = self.start_request(request, {"YINZ_TEST_WAIT": "1"})
                    self.wait_for_output(second, f"{behind} conflicts with the merge ahead")
                    self.wait_for_output(second, f"Waiting in the merge queue behind default:{ahead}\n")
                    self.assertEqual(self.gate_events(behind), [])
                    self.assert_reviewed(trees[behind], request)
                    self.release(ahead, failing=not lands)
                    self.finish(first, 0 if lands else 1)
                    if not lands:
                        self.release(behind)
                        self.assertEqual(self.finish(second)["status"], "merged")
                        self.assertEqual((self.repo / "base.txt").read_text(), behind)
                        continue
                    self.finish(second, 1)
                    receipt = self.receipt(request)
                    self.assertEqual((receipt["status"], receipt["baseCommit"]),
                                     ("failed", self.git(self.repo, "rev-parse", "main")))
                    self.assertEqual(self.gate_events(behind), [])
                    if probed:
                        self.assertIn('conflicts with local main', receipt["failure"])
                        self.assert_reviewed(trees[behind], request)
                    else:
                        self.assertIn("UU base.txt", self.git(trees[behind], "status", "--porcelain"))

    def test_cancelled_stacked_merge_leaves_its_branch_as_reviewed(self):
        _, _, first = self.start_gate("issue-a")
        worktree, request, second = self.start_gate("issue-b")
        second.send_signal(signal.SIGTERM)
        self.assertIn("cancelled", self.finish(second, 130)["error"])
        self.assertEqual(self.receipt(request)["status"], "failed", "an interrupted gate ends the attempt")
        self.assert_reviewed(worktree, request)
        # With its gate finished, only the wait is cancelled and the same attempt can run again.
        worktree, request, waiting = self.start_gate("issue-c")
        self.release("issue-c")
        self.wait_for_output(waiting, "Gate passed; waiting behind default:issue-a\n")
        waiting.send_signal(signal.SIGTERM)
        self.finish(waiting, 130)
        self.assertEqual(self.receipt(request)["status"], "missing")
        self.assert_reviewed(worktree, request)
        self.assertEqual(self.queued(), ["default:issue-a"])
        self.release("issue-a")
        landed = self.finish(first)
        self.assertEqual(self.run_request(request)["baseCommit"], landed["mergedCommit"])

    def test_killed_stacked_merge_is_restored_before_anything_reads_its_worktree(self):
        first_tree, _, first = self.start_gate("issue-a")
        for name in ("receipt", "next-merge"):
            with self.subTest(restored_by=name):
                worktree, request, second = self.start_gate(name)
                candidate = self.git(worktree, "rev-parse", "HEAD")
                second.kill()
                second.wait(timeout=10)
                # Its gate still runs, so the place and the worktree are still in use.
                self.assertEqual(self.receipt(request)["status"], "missing")
                self.assert_stacked(worktree, request, self.git(first_tree, "rev-parse", "HEAD"))
                self.assertEqual(self.queued(), ["default:issue-a", f"default:{name}"])
                self.release(name)
                second.communicate(timeout=10)
                self.wait_for("the killed merge's gate", lambda: self.queued() == ["default:issue-a"])
                self.assertEqual(self.git(worktree, "rev-parse", "HEAD"), candidate)
                if name == "receipt":
                    self.assertEqual(self.receipt(request)["status"], "missing")
                else:
                    with git_ops.queue_lock(self.repo / ".git") as directory:
                        git_ops.clear_abandoned_places(directory)
                self.assert_reviewed(worktree, request)
        self.release("issue-a")
        self.finish(first)
        # The same attempt still has no result, so it can run again.
        self.assertEqual(self.run_request(request)["status"], "merged")

    def test_killed_merge_never_costs_later_work_in_its_worktree(self):
        worktree = self.branch("issue-a")
        original = self.git(worktree, "rev-parse", "HEAD")
        competing = self.branch("competing")
        self.commit_file(competing, "issue-a.txt", "competing", "competing edit")
        details = {"label": "default:issue-a", "worktree": str(worktree), "branch": "issue-a", "originalCommit": original}

        def abandon():
            with git_ops.queue_lock(self.repo / ".git") as directory:
                place = git_ops.merge_queue.join(directory, details)
                os.close(place.fd)  # As when its process dies.
                stderr = io.StringIO()
                with redirect_stderr(stderr):
                    git_ops.clear_abandoned_places(directory)
            self.assertFalse(place.path.exists())
            return stderr.getvalue()

        self.git(worktree, "switch", "--detach", original)
        (worktree / "issue-a.txt").write_text("edited since")
        self.assertIn("Cannot restore", abandon())
        self.assertEqual((worktree / "issue-a.txt").read_text(), "edited since")
        self.git(worktree, "restore", "issue-a.txt")
        self.assertNotEqual(subprocess.run(["git", "-C", str(worktree), "rebase", "competing"],
                                           capture_output=True).returncode, 0)
        (worktree / "issue-a.txt").write_text("resolved")
        self.git(worktree, "add", "issue-a.txt")
        self.assertIn("Cannot restore", abandon())
        self.assertEqual((worktree / "issue-a.txt").read_text(), "resolved")
        self.assertEqual(git_ops.unfinished_operation(worktree), "rebase-merge")
        self.git(worktree, "rebase", "--abort")
        self.assertIn("Returned", abandon())
        self.assertEqual(self.git(worktree, "branch", "--show-current"), "issue-a")

    def test_waived_merge_keeps_its_turn_and_nothing_stacks_on_it(self):
        _, _, first = self.start_gate("issue-a")
        waived = self.start_request(self.request(self.branch("waived"), skipCiRequest="Skip this test merge."))
        self.wait_for_output(waived, "Waiting in the merge queue behind default:issue-a\n")
        last_tree = self.branch("issue-b")
        last = self.start_request(self.request(last_tree))
        self.wait_for_output(last, "Waiting in the merge queue behind default:issue-a, default:waived\n")
        self.release("issue-a")
        landed, skipped, merged = map(self.finish, (first, waived, last))
        self.assertEqual((skipped["baseCommit"], merged["baseCommit"]), (landed["mergedCommit"], skipped["mergedCommit"]))

    def test_merge_waits_while_another_process_uses_agenda(self):
        """Agenda refuses at once instead of waiting, and a landing merge often uses it as the next one starts."""
        locked = "Cannot lock document (another session may be using it): lock acquisition failed"
        busy = self.root / "agenda-busy"
        source = (self.bin / "agenda").read_text().split("\n", 1)[1]
        self.stub("agenda", f'''import pathlib, sys
busy = pathlib.Path({str(busy)!r})
if remaining := int(busy.read_text()):
    busy.write_text(str(remaining - 1))
    sys.exit({locked!r})
''' + source)
        busy.write_text("3")
        self.assertEqual(self.run_request(self.request(self.branch("issue-a")))["status"], "merged")
        self.assertEqual(busy.read_text(), "0")
        busy.write_text("1")
        with (self.local_scheduler(), mock.patch.object(git_ops, "AGENDA_LOCK_SECONDS", 0),
              self.assertRaisesRegex(git_ops.LifecycleError, "Cannot lock document")):
            git_ops.check_issue(self.request(self.branch("issue-b")), self.repo)

    def test_one_configured_gate_serializes_rebase_ci_and_merge(self):
        (self.repo / ".yinz").mkdir()
        self.commit_file(self.repo, ".yinz/issue-lifecycle.json", '{"merge":{"concurrentGates":1}}', "one gate")
        _, _, first = self.start_gate("issue-a")
        second_tree = self.branch("issue-b")
        request = self.request(second_tree)
        second = self.start_request(request, {"YINZ_TEST_WAIT": "1"})
        self.wait_for_output(second, "Waiting in the merge queue behind default:issue-a\n")
        self.assertEqual(self.gate_events("issue-b"), [])
        self.assert_reviewed(second_tree, request)
        self.release("issue-a")
        landed = self.finish(first)
        self.release("issue-b")
        self.assertEqual(self.finish(second)["baseCommit"], landed["mergedCommit"])
        self.assertEqual([row["branch"] for row in self.event_rows()], ["issue-a", "issue-a", "issue-b", "issue-b"])

    def test_manual_main_movement_tests_the_reviewed_commit_again(self):
        worktree = self.branch("issue-a")
        base = self.git(self.repo, "rev-parse", "HEAD")
        result = self.run_request(self.request(worktree), env={"YINZ_TEST_MOVE_MAIN": str(self.repo)})
        self.assertEqual(self.git(self.repo, "log", "--format=%s", f"{base}.."), "issue-a\nmanual")
        [restart] = result["restarts"]
        self.assertEqual((restart["baseCommit"], restart["reason"]), (base, "local main changed"))
        self.assertEqual(result["status"], "merged")
        self.assertEqual(self.git(worktree, "rev-parse", "issue-a"), result["mergedCommit"])

    def test_main_that_keeps_moving_fails_the_attempt(self):
        worktree = self.branch("issue-a")
        move = ["git", "-C", str(self.repo), "commit", "--allow-empty", "-m", "manual"]
        request = self.request(worktree, focusedGate={
            "request": "Run it", "verificationId": str(uuid.uuid4()),
            "checks": [{"id": "gate", "command": move, "covers": ["marker"]}],
        })
        with (self.local_scheduler(), mock.patch.object(git_ops, "RESTART_LIMIT", 2),
              self.assertRaisesRegex(git_ops.LifecycleError, "restarted 2 times because local main changed")):
            git_ops.integrate(request)
        self.assertEqual(self.receipt(request)["status"], "failed")
        self.assertEqual(self.git(worktree, "rev-parse", "issue-a"), request["expectedHead"])

    def test_worktree_changed_by_ci_cannot_merge(self):
        worktree = self.branch("issue-a")
        result = self.run_request(self.request(worktree), env={"YINZ_TEST_DIRTY": "1"}, success=False)
        self.assertIn("not clean", result["error"])
        self.assertFalse((self.repo / "issue-a.txt").exists())

    def test_ci_changes_cannot_leave_reusable_verification(self):
        worktree = self.branch("issue-a")
        base = self.git(self.repo, "rev-parse", "HEAD")
        for control, message in (
            ("YINZ_TEST_EDIT_TRACKED", "not clean"),
            ("YINZ_TEST_MOVE_HEAD", "HEAD changed"),
            ("YINZ_TEST_SWITCH_BRANCH", "changed branches"),
        ):
            with self.subTest(control=control):
                request = self.request(worktree)
                result = self.run_request(request, env={control: "1"}, success=False)
                self.assertIn(message, result["error"])
                self.assertEqual(self.receipt(request)["status"], "failed")
                self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
                self.git(worktree, "switch", "issue-a")
                self.git(worktree, "reset", "--hard", request["expectedHead"])
                events = len(self.event_rows())
                retry = self.run_request(request, success=False)
                self.assertIn("create a new attempt", retry["error"])
                self.assertEqual(len(self.event_rows()), events)
                self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
        result = self.run_request(self.request(worktree))
        self.assertEqual(result["status"], "merged")
        self.assertEqual(len(self.event_rows()), 8, "a new attempt must rerun CI")

    def test_issue_changed_during_ci_cannot_merge(self):
        worktree = self.branch("issue-a")
        result = self.run_request(self.request(worktree), env={"YINZ_TEST_EDIT_ISSUE": "1"}, success=False)
        self.assertIn("description changed", result["error"])
        self.assertFalse((self.repo / "issue-a.txt").exists())

    def test_vault_workspace_changed_during_ci_cannot_merge(self):
        worktree = self.branch("issue-a")
        base = self.git(self.repo, "rev-parse", "HEAD")
        result = self.run_request(self.request(worktree), env={"YINZ_TEST_EDIT_WORKSPACE": "1"}, success=False)
        self.assertIn("Vault Agenda workspace does not match", result["error"])
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)

    def test_vault_workspace_mismatch_blocks_ci(self):
        worktree = self.branch("issue-a")
        self.vault_workspace.write_text("other")
        result = self.run_request(self.request(worktree), success=False)
        self.assertIn("Vault Agenda workspace does not match", result["error"])
        self.assertEqual(self.event_rows(), [])

    def test_recurrence_added_during_ci_cannot_merge(self):
        worktree = self.branch("issue-a")
        result = self.run_request(self.request(worktree), env={"YINZ_TEST_RECURRING_ISSUE": "1"}, success=False)
        self.assertIn("Recurring", result["error"])
        self.assertFalse((self.repo / "issue-a.txt").exists())

    def test_shared_target_and_target_environment_are_rejected(self):
        worktree = self.branch("issue-a")
        (worktree / "target").symlink_to(self.root / "shared-target")
        result = self.run_request(self.request(worktree), success=False)
        self.assertIn("real target", result["error"])
        (worktree / "target").unlink()
        result = self.run_request(self.request(worktree), env={"CARGO_TARGET_DIR": str(self.root / "shared")}, success=False)
        self.assertIn("target directory overrides", result["error"])

    def test_shared_build_dir_is_rejected_and_per_worktree_build_dir_is_allowed(self):
        for name, value, success in (("shared", "shared-build", False),
                                     ("hashed", "shared-build/{workspace-path-hash}", True),
                                     ("rooted", "{workspace-root}/target", True)):
            with self.subTest(value=value):
                self.cargo_config(self.root, f'[build]\nbuild-dir = "{value}"\n')
                worktree = self.branch(f"issue-{name}")
                result = self.run_request(self.request(worktree), success=success)
                if success:
                    self.assertEqual(result["status"], "merged")
                else:
                    self.assertIn("Cargo build-dir override", result["error"])

    def test_build_dir_is_isolated_only_when_cargo_separates_worktrees(self):
        worktree = self.branch("issue-a")
        (worktree / "linked").symlink_to(self.root / "shared")
        ancestor = self.root / ".cargo/config.toml"

        def error(environment):
            with mock.patch.dict(os.environ, {**self.env, **environment}, clear=True):
                try:
                    git_ops.isolated_target(worktree)
                except git_ops.LifecycleError as error:
                    return str(error)

        for value, isolated in (("{workspace-root}/build", True),
                                ("{workspace-root}/target/build", True),
                                (f"{self.root}/shared/{{workspace-path-hash}}", True),
                                (f"{self.root}/shared", False),
                                ("../shared", False),
                                ("{workspace-root}/../shared", False),
                                ("{workspace-root}-shared", False),
                                ("{workspace-root}/linked", False),
                                ("{cargo-cache-home}/build", False)):
            with self.subTest(value=value):
                self.cargo_config(self.root, f'[build]\nbuild-dir = "{value}"\n')
                message = "Cargo build-dir override in {} would break build isolation"
                self.assertEqual(error({}), None if isolated else message.format(ancestor))
                ancestor.unlink()
                self.assertEqual(error({"CARGO_BUILD_BUILD_DIR": value}),
                                 None if isolated else message.format("CARGO_BUILD_BUILD_DIR"))
        # Cargo resolves a relative path from its configuration's parent or, for the variable, where it runs.
        self.cargo_config(self.root, '[build]\nbuild-dir = "build"\n')
        self.assertIn(str(ancestor), error({}))
        self.assertIsNone(error({"CARGO_BUILD_BUILD_DIR": "build"}), "the variable overrides configuration")
        self.cargo_config(worktree, '[build]\nbuild-dir = "build"\n')
        self.assertIsNone(error({}))
        self.assertIn("CARGO_BUILD_BUILD_DIR", error({"CARGO_BUILD_BUILD_DIR": str(self.root / "shared")}))

    def cargo_config(self, root, contents, filename="config.toml"):
        directory = root / ".cargo"
        directory.mkdir(exist_ok=True)
        (directory / filename).write_text(contents)

    def commit_config(self, root):
        self.git(root, "add", ".cargo")
        self.git(root, "commit", "-m", "configure Cargo")

    def test_nested_worktree_target_shadows_parent_checkout_target(self):
        self.cargo_config(self.repo, '[build]\ntarget-dir = "target"\n')
        self.commit_config(self.repo)
        worktree = self.branch("issue-a", nested=True)
        result = self.run_request(self.request(worktree))
        self.assertEqual(result["status"], "merged")
        self.assertEqual(len(self.event_rows()), 2)

    def test_inherited_shared_target_is_rejected_without_local_target_setting(self):
        self.cargo_config(self.repo, '[build]\ntarget-dir = "target"\n')
        self.commit_config(self.repo)
        worktree = self.branch("issue-a", nested=True)
        self.cargo_config(worktree, "[build]\njobs = 2\n")
        self.commit_config(worktree)
        base = self.git(self.repo, "rev-parse", "HEAD")
        result = self.run_request(self.request(worktree), success=False)
        self.assertIn("break build isolation", result["error"])
        self.assertEqual(self.event_rows(), [])
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)

    def test_local_target_shadows_ancestor_and_cargo_home_targets(self):
        self.cargo_config(self.root, '[build]\ntarget-dir = "shared"\n')
        cargo_home = Path(self.env["CARGO_HOME"])
        cargo_home.mkdir()
        (cargo_home / "config.toml").write_text('[build]\ntarget-dir = "shared-home"\n')
        worktree = self.branch("issue-a")
        self.cargo_config(worktree, '[build]\ntarget-dir = "./target"\n')
        self.commit_config(worktree)
        self.assertEqual(self.run_request(self.request(worktree))["status"], "merged")

    def test_legacy_cargo_config_takes_precedence_over_config_toml(self):
        for legacy, modern, success in (("target", "../shared", True), ("../shared", "target", False)):
            with self.subTest(legacy=legacy):
                worktree = self.branch("issue-safe" if success else "issue-shared")
                self.cargo_config(worktree, f'[build]\ntarget-dir = "{legacy}"\n', "config")
                self.cargo_config(worktree, f'[build]\ntarget-dir = "{modern}"\n')
                self.commit_config(worktree)
                events = len(self.event_rows())
                result = self.run_request(self.request(worktree), success=success)
                if success:
                    self.assertEqual(result["status"], "merged")
                else:
                    self.assertIn("break build isolation", result["error"])
                    self.assertEqual(len(self.event_rows()), events)

    def test_malformed_ancestor_config_is_rejected_even_with_local_target(self):
        self.cargo_config(self.root, "[build\n")
        worktree = self.branch("issue-a")
        self.cargo_config(worktree, '[build]\ntarget-dir = "target"\n')
        self.commit_config(worktree)
        result = self.run_request(self.request(worktree), success=False)
        self.assertIn("Cannot inspect Cargo config", result["error"])
        self.assertEqual(self.event_rows(), [])

    def test_wrong_repository_and_reviewed_head_are_rejected(self):
        worktree = self.branch("issue-a")
        result = self.run_request(self.request(worktree, expectedHead="0" * 40), success=False)
        self.assertIn("reviewed commit", result["error"])
        other = self.root / "other"
        other.mkdir()
        self.git(other, "init", "--initial-branch=main")
        result = self.run_request({"action": "inspect", "repoPath": str(other), "worktree": str(worktree)}, success=False)
        self.assertIn("another Git repository", result["error"])

    def test_cancelled_ci_child_is_reaped_before_lock_is_released(self):
        first_tree = self.branch("issue-a")
        second_tree = self.branch("issue-b")
        request = self.request(first_tree)
        process = self.start_request(request, {"YINZ_TEST_WAIT": "1"})
        self.wait_for("CI child to start", lambda: bool(self.event_rows()))
        child_pid = self.event_rows()[0]["pid"]
        process.send_signal(signal.SIGTERM)
        stdout, stderr = process.communicate(timeout=10)
        self.assertEqual(process.returncode, 130, stderr)
        self.assertIn("cancelled", json.loads(stdout)["error"])
        with self.assertRaises(ProcessLookupError):
            os.kill(child_pid, 0)
        receipt = self.receipt(request)
        self.assertEqual(receipt["status"], "failed")
        self.assertIsNone(receipt["ci"]["exitCode"])
        self.assertTrue(receipt["ci"]["summary"].endswith("interrupted"))
        self.assertTrue(Path(receipt["ci"]["log"]).is_file(), "cancellation keeps the partial log")
        result = self.run_request(self.request(second_tree, skipCiRequest="Skip this test merge."))
        self.assertEqual(result["status"], "merged")

    def test_killed_runner_does_not_unlock_while_ci_child_is_alive(self):
        first_tree = self.branch("issue-a")
        second_tree = self.branch("issue-b")
        request = self.request(first_tree)
        first = self.start_request(request, {"YINZ_TEST_WAIT": "1"})
        self.wait_for("CI child to start", lambda: bool(self.event_rows()))
        first.kill()
        first.wait(timeout=10)
        second = self.start_request(self.request(second_tree, skipCiRequest="Skip this test merge."))
        self.wait_for_output(second, "Waiting in the merge queue behind default:issue-a\n")
        (self.root / "issue-a.release").touch()
        first.communicate(timeout=10)
        stdout, stderr = second.communicate(timeout=10)
        self.assertEqual(second.returncode, 0, stderr)
        self.assertEqual(json.loads(stdout)["status"], "merged")
        self.assertEqual(self.receipt(request)["status"], "missing")
        self.assertFalse((self.repo / "issue-a.txt").exists())

    def test_receipt_reconciles_merge_after_lost_final_write(self):
        worktree = self.branch("issue-a")
        request = self.request(worktree, skipCiRequest="Skip this test merge.")
        result = self.run_request(request)
        path = self.repo / ".git" / "yinz-lifecycle" / "merges" / f"{request['attemptId']}.json"
        result["status"] = "verified"
        result.pop("mergedCommit")
        path.write_text(json.dumps(result))
        # Unlike a terminal receipt, this read can publish a merged receipt.
        with (self.repo / ".git/yinz-lifecycle/merge.lock").open() as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            busy = self.run_request({**request, "action": "receipt", "failIfBusy": True}, success=False)
            self.assertEqual(busy["code"], "lock_busy")
            self.assertEqual(json.loads(path.read_text()), result)
        reconciled = self.receipt(request)
        self.assertEqual(reconciled["status"], "merged")
        self.assertEqual(reconciled["mergedCommit"], self.git(self.repo, "rev-parse", "HEAD"))
        self.assertFalse(self.events.exists())

    def disable_control_probe(self, worktree):
        (self.repo / ".yinz").mkdir(exist_ok=True)
        self.commit_file(self.repo, ".yinz/issue-lifecycle.json",
                         '{"verification":{"rebaseProbe":false}}', "disable probe on main")
        self.assertFalse(git_ops.configured_verification(self.repo)["rebaseProbe"])
        self.assertTrue(git_ops.configured_verification(worktree)["rebaseProbe"])
        for root in (self.repo, worktree):
            self.assertEqual(self.git(root, "status", "--porcelain"), "")

    def test_rebase_conflict_preserves_worktree_for_repair(self):
        worktree = self.branch("issue-a")
        (worktree / "base.txt").write_text("issue edit")
        self.git(worktree, "add", "base.txt")
        self.git(worktree, "commit", "-m", "issue conflict")
        request = self.request(worktree)
        (self.repo / "base.txt").write_text("main edit")
        self.git(self.repo, "add", "base.txt")
        self.disable_control_probe(worktree)
        base = self.git(self.repo, "rev-parse", "HEAD")
        self.run_request(request, success=False)
        self.assertEqual(self.receipt(request)["status"], "failed")
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
        self.assertIn("UU base.txt", self.git(worktree, "status", "--porcelain"))
        self.assertFalse(self.events.exists())

    def probe_request(self, worktree, **overrides):
        return {"action": "rebase-probe", "repoPath": str(self.repo),
                "expectedHead": self.git(worktree, "rev-parse", "HEAD"), **overrides}

    def conflicting_branch(self):
        worktree = self.branch("issue-a")
        for root, text in ((worktree, "issue edit"), (self.repo, "main edit")):
            (root / "base.txt").write_text(text)
            (root / "sp ace.txt").write_text(text)
            self.git(root, "add", "base.txt", "sp ace.txt")
            self.git(root, "commit", "-m", "conflict")
        return worktree

    def repository_snapshot(self, worktree):
        return {
            "refs": self.git(self.repo, "for-each-ref", "--format=%(refname) %(objectname)"),
            "main status": self.git(self.repo, "status", "--porcelain"),
            "issue status": self.git(worktree, "status", "--porcelain"),
            "issue head": self.git(worktree, "rev-parse", "HEAD"),
            "issue branch": self.git(worktree, "branch", "--show-current"),
            "worktrees": self.git(self.repo, "worktree", "list", "--porcelain"),
        }

    def assert_before_slots_failure(self, request, main, message, ci=None):
        worktree = Path(request["worktree"])
        before = self.repository_snapshot(worktree)
        events = self.event_rows()
        with (self.local_scheduler() as report,
              mock.patch.object(git_ops.resources, "scheduled", wraps=git_ops.resources.scheduled) as scheduled,
              mock.patch.object(git_ops, "git", wraps=git_ops.git) as git,
              self.assertRaises(git_ops.LifecycleError) as raised):
            git_ops.integrate(request)
        scheduled.assert_not_called()
        report.assert_not_called()
        self.assertFalse(any(call.args[1] == "rebase" for call in git.call_args_list))
        self.assertEqual(self.event_rows(), events)
        self.assertEqual(self.repository_snapshot(worktree), before)
        self.assertIsNone(git_ops.unfinished_operation(worktree))
        self.assertEqual((before["main status"], before["issue status"]), ("", ""))
        self.assertEqual((before["issue branch"], before["issue head"]),
                         (request["expectedBranch"], request["expectedHead"]))
        receipt = self.run_request({**request, "action": "receipt", "failedOnly": True})
        self.assertEqual(receipt["status"], "failed")
        self.assertEqual(receipt["originalCommit"], request["expectedHead"])
        self.assertEqual(receipt["baseCommit"], main)
        self.assertIsNone(receipt["rebasedCommit"])
        self.assertEqual(receipt["ci"], ci or {"status": "not_run", "command": git_ops.CI_COMMAND})
        self.assertFalse((self.repo / ".git/yinz-lifecycle/merges" / request["attemptId"]).exists())
        self.assertEqual(receipt["failure"], str(raised.exception))
        self.assertEqual(receipt["failure"], message)
        return receipt

    def test_queued_merge_conflict_before_slots(self):
        first, second, clean = (self.branch(name) for name in ("first", "second", "clean"))
        for worktree in (first, second):
            for name in ("base.txt", "one\rtwo", "one\ntwo", "sp ace.txt"):
                (worktree / name).write_text(worktree.name)
            self.git(worktree, "add", ".")
            self.git(worktree, "commit", "-m", "competing edits")
        winner, queued, sibling = map(self.request, (first, second, clean))
        self.assertEqual(self.run_request(self.probe_request(second))["status"], "clean")
        main = self.run_request(winner)["mergedCommit"]
        probe = git_ops.rebase_probe

        def in_turn(request):
            self.assertEqual(self.queued(), [request["issueKey"]])
            return probe(request)

        conflict = f"Issue {queued['expectedHead']} has rebase conflicts with local main {main}"
        names = r'''"base.txt", b'one\ntwo', b'one\rtwo', "sp ace.txt"'''
        with mock.patch.object(git_ops, "rebase_probe", side_effect=in_turn) as observed:
            failed = self.assert_before_slots_failure(queued, main, f"{conflict} in {names} (0 paths omitted)")
            observed.assert_called_once_with(queued)

        focused = {"request": "Run the fixture", "verificationId": str(uuid.uuid4()),
                   "checks": [{"id": "gate", "command": ["false"], "covers": ["marker"]}]}
        waiver = "Skip CI for this fixture."
        with mock.patch.object(git_ops, "REBASE_PROBE_PATH_LIMIT", 1):
            truncated = self.assert_before_slots_failure(
                self.request(second, focusedGate=focused), main, f'{conflict} in "base.txt" (3 paths omitted)',
                {"mode": "focused", "status": "not_run", "outcomes": [], **focused})
        self.assertEqual(truncated["previousAttempts"][0]["failure"], failed["failure"])
        # The next sibling can hold the lock before drive or repair reads the failure.
        with (self.repo / ".git/yinz-lifecycle/merge.lock").open() as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            query = {"action": "receipt", "repoPath": str(self.repo), "attemptId": queued["attemptId"]}
            self.assertEqual(self.run_request({**query, "failIfBusy": True}), failed)
            self.assertEqual(self.receipt(queued), failed)
        self.assert_before_slots_failure(
            self.request(second, skipCiRequest=waiver), main, f"{conflict} in {names} (0 paths omitted)",
            {"status": "skipped", "command": git_ops.CI_COMMAND, "request": waiver})

        # An independent writer can change main before the probe. Only a conflict with the current base counts.
        stale = {"status": "conflicts", "main": self.git(self.repo, "rev-parse", "main^"), "paths": ["stale.txt"]}
        retry = self.request(second)
        with mock.patch.object(git_ops, "rebase_probe", side_effect=[stale, probe(retry)]) as observed:
            self.assert_before_slots_failure(retry, main, f"{conflict} in {names} (0 paths omitted)")
            self.assertEqual(observed.call_count, 2)

        with self.local_scheduler() as report:
            landed = git_ops.integrate(sibling)
        self.assertEqual([call.kwargs["phase"] for call in report.call_args_list], ["start", "finish"])
        self.assertEqual((landed["status"], landed["baseCommit"]), ("merged", main))
        self.assertEqual(self.git(self.repo, "rev-parse", "main^"), main)
        self.assertEqual(self.git(self.repo, "rev-parse", "main"), landed["mergedCommit"])
        self.assertEqual([(row["branch"], row["event"]) for row in self.event_rows()],
                         [("first", "start"), ("first", "end"), ("clean", "start"), ("clean", "end")])

    def test_queued_merge_probe_path_bytes(self):
        worktree = self.branch("bytes")
        main = self.commit_file(self.repo, "other", "main", "advance main")
        tree = self.git(self.repo, "rev-parse", "main^{tree}").encode()
        names = [b"one\rtwo", b"one\ntwo", b"\xff", br"\xff", b"\xff",
                 "sp ace café".encode(), b" end ", b"b'file'"]
        output = b"\0".join([tree, *names, b"", b"ignored", b""])
        diagnostic = b""
        expected = [r"b'one\rtwo'", r"b'one\ntwo'", r"b'\xff'", r"b'\\xff'",
                    "sp ace café", "b' end '", '''b"b'file'"''']
        command = git_ops.command

        def produce_bytes(args, cwd, **options):
            if "merge-tree" in args:
                args = [sys.executable, "-c", f"import sys; sys.stdout.buffer.write({output!r}); "
                        f"sys.stderr.buffer.write({diagnostic!r}); sys.exit(1)"]
            return command(args, cwd, **options)

        with mock.patch.object(git_ops, "command", produce_bytes):
            probe = git_ops.rebase_probe(self.probe_request(worktree))
            encoded = json.dumps(probe, ensure_ascii=False).encode("utf-8")
            self.assertEqual(json.loads(encoded), {"status": "conflicts", "main": main, "paths": expected})
            quoted = [*expected[:4], '"sp ace café"', *expected[5:]]
            for limit in (100, 3, 0):
                with self.subTest(limit=limit), mock.patch.object(git_ops, "REBASE_PROBE_PATH_LIMIT", limit):
                    request = self.request(worktree)
                    conflict = f"Issue {request['expectedHead']} has rebase conflicts with local main {main}"
                    location = " in " + ", ".join(quoted[:limit]) if limit else ""
                    message = f"{conflict}{location} ({len(quoted[limit:])} paths omitted)"
                    self.assert_before_slots_failure(request, main, message)
            output = b"invalid tree \xff"
            for diagnostic, detail in ((b"", r"invalid tree \xff"), (b"error \xfe", r"error \xfe")):
                unavailable = git_ops.rebase_probe(self.probe_request(worktree))
                self.assertEqual(unavailable["status"], "unavailable")
                self.assertIn(detail, unavailable["reason"])

    def test_queued_merge_probe_fallbacks(self):
        original = git_ops.command

        def old_git(args, cwd, **options):
            if "merge-tree" in args:
                return 129, "", "unsupported merge-tree"
            return original(args, cwd, **options)

        for name in ("unavailable", "disabled"):
            with self.subTest(name=name), self.local_scheduler() as report:
                worktree = self.branch(name)
                request = self.request(worktree)
                if name == "disabled":
                    self.disable_control_probe(worktree)
                else:
                    self.commit_file(self.repo, "other", "main", "advance main")
                main = self.git(self.repo, "rev-parse", "main")
                probe = git_ops.rebase_probe

                def observe(value):
                    self.assertEqual(name, "unavailable")
                    result = probe(value)
                    self.assertEqual(result["status"], "unavailable")
                    self.assertIn("unsupported merge-tree", result["reason"])
                    return result

                with (mock.patch.object(git_ops, "command", old_git),
                      mock.patch.object(git_ops, "rebase_probe", side_effect=observe) as observed):
                    receipt = git_ops.integrate(request)
                self.assertEqual(observed.call_count, int(name == "unavailable"))
                self.assertEqual([call.kwargs["phase"] for call in report.call_args_list], ["start", "finish"])
                self.assertEqual((receipt["status"], receipt["ci"]["status"]), ("merged", "passed"))
                self.assertNotEqual(receipt["rebasedCommit"], request["expectedHead"])
                self.assertEqual(self.git(self.repo, "rev-parse", "main^"), main)
                self.assertEqual(self.git(self.repo, "rev-parse", "main"), receipt["rebasedCommit"])
                self.assertEqual([row["event"] for row in self.event_rows() if row["branch"] == name], ["start", "end"])

    def test_queued_merge_probe_cancel_and_retry(self):
        worktree = self.branch("retry")
        request = self.request(worktree)
        main = self.commit_file(self.repo, "other", "main", "advance main")
        before = self.repository_snapshot(worktree)

        def interrupt(_request):
            git_ops.cancel(signal.SIGINT, None)
            return {"status": "conflicts", "main": main, "paths": []}

        with self.local_scheduler() as report:
            with (mock.patch.object(git_ops, "_cancelled", False),
                  mock.patch.object(git_ops, "rebase_probe", interrupt),
                  mock.patch.object(git_ops.resources, "scheduled") as scheduled,
                  self.assertRaises(git_ops.Cancelled)):
                git_ops.integrate(request)
            scheduled.assert_not_called()
            report.assert_not_called()
            self.assertEqual(self.receipt(request)["status"], "missing")
            self.assertEqual(self.event_rows(), [])
            self.assertEqual(self.repository_snapshot(worktree), before)
            receipt = git_ops.integrate(request)
        self.assertEqual((receipt["status"], receipt["baseCommit"]), ("merged", main))
        self.assertEqual([row["event"] for row in self.event_rows()], ["start", "end"])

    def test_queued_merge_landed_replay(self):
        worktree = self.branch("landed")
        request = self.request(worktree)
        landed = self.run_request(request)
        self.commit_file(self.repo, "other", "main", "advance main")
        before = self.repository_snapshot(worktree)
        with (self.local_scheduler(),
              mock.patch.object(git_ops, "rebase_probe", side_effect=AssertionError("repeated probe")),
              mock.patch.object(git_ops.resources, "scheduled", side_effect=AssertionError("repeated reservation"))):
            self.assertEqual(git_ops.integrate(request), landed)
        self.assertEqual(self.repository_snapshot(worktree), before)
        self.assertEqual([row["event"] for row in self.event_rows()], ["start", "end"])

    def test_rebase_probe_reports_clean_and_touches_nothing(self):
        worktree = self.branch("issue-a")
        (self.repo / "main-only.txt").write_text("main\n")
        self.git(self.repo, "add", "main-only.txt")
        self.git(self.repo, "commit", "-m", "main moves")
        before = self.repository_snapshot(worktree)
        result = self.run_request(self.probe_request(worktree))
        self.assertEqual(result, {"main": self.git(self.repo, "rev-parse", "main"), "status": "clean"})
        self.assertEqual(self.repository_snapshot(worktree), before)
        self.assertEqual(before["main status"], "")
        self.assertEqual(before["issue status"], "")
        self.assertFalse((self.repo / ".git" / "yinz-lifecycle" / "merges").exists())

    def test_rebase_probe_lists_conflicting_paths_while_merge_lock_is_held(self):
        worktree = self.conflicting_branch()
        before = self.repository_snapshot(worktree)
        directory = self.repo / ".git" / "yinz-lifecycle"
        directory.mkdir(exist_ok=True)
        with (directory / "merge.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = self.run_request(self.probe_request(worktree))
        self.assertEqual(result, {"main": self.git(self.repo, "rev-parse", "main"), "status": "conflicts",
                                  "paths": ["base.txt", "sp ace.txt"]})
        self.assertEqual(self.repository_snapshot(worktree), before)
        self.assertEqual(before["issue status"], "")
        self.assertIsNone(git_ops.unfinished_operation(worktree))
        self.assertFalse((directory / "merges").exists())

    def test_rebase_probe_truncates_paths(self):
        worktree = self.conflicting_branch()
        with mock.patch.object(git_ops, "REBASE_PROBE_PATH_LIMIT", 1):
            result = git_ops.rebase_probe(self.probe_request(worktree))
        self.assertEqual((result["status"], result["paths"], result["pathsTruncated"]), ("conflicts", ["base.txt"], 1))

    def test_rebase_probe_reports_unsupported_git_as_unavailable(self):
        worktree = self.branch("issue-a")
        original = git_ops.command

        def old_git(args, cwd, **options):
            if "merge-tree" in args:
                return 129, "", "usage: git merge-tree [--write-tree] [<options>] <branch1> <branch2>"
            return original(args, cwd, **options)

        with mock.patch.object(git_ops, "command", old_git):
            result = git_ops.rebase_probe(self.probe_request(worktree))
        self.assertEqual(result, {
            "main": self.git(self.repo, "rev-parse", "main"), "status": "unavailable",
            "reason": "git merge-tree --write-tree --merge-base failed (exit 129; needs Git 2.40+ and full history): "
                      "usage: git merge-tree [--write-tree] [<options>] <branch1> <branch2>",
        })
        # Exit 1 without a tree OID is not evidence of conflicts.
        with mock.patch.object(git_ops, "command", lambda args, cwd, **options: (
            (1, "", "fatal: bad object") if "merge-tree" in args else original(args, cwd, **options)
        )):
            result = git_ops.rebase_probe(self.probe_request(worktree))
        self.assertEqual(result["status"], "unavailable")
        self.assertIn("fatal: bad object", result["reason"])
        self.git(self.repo, "branch", "-m", "main", "trunk")
        result = self.run_request(self.probe_request(worktree))
        self.assertEqual(result["status"], "unavailable")
        self.assertNotIn("main", result)

    def commit_file(self, root, name, text, message):
        (root / name).write_text(text)
        self.git(root, "add", name)
        self.git(root, "commit", "-m", message)
        return self.git(root, "rev-parse", "HEAD")

    def test_rebase_probe_skips_commits_already_on_main(self):
        # The audit scenario: the branch cherry-picked main's fix F, and main
        # then changed the same line again. One three-way merge conflicts, but
        # rebase drops the patch-equivalent pick and succeeds.
        self.commit_file(self.repo, "f", "a\nb\nc\n", "base f")
        worktree = self.branch("issue-a")
        fix = self.commit_file(self.repo, "f", "a\nX\nc\n", "fix")
        self.commit_file(self.repo, "f", "a\nY\nc\n", "later")
        self.git(worktree, "cherry-pick", fix)
        merge_tree = subprocess.run(["git", "-C", str(self.repo), "merge-tree", "--write-tree", "main",
                                     self.git(worktree, "rev-parse", "HEAD")], env=self.env, capture_output=True)
        self.assertEqual(merge_tree.returncode, 1, "the scenario needs a single merge to conflict")
        before = self.repository_snapshot(worktree)
        result = self.run_request(self.probe_request(worktree))
        self.assertEqual(result, {"main": self.git(self.repo, "rev-parse", "main"), "status": "clean"})
        self.assertEqual(self.repository_snapshot(worktree), before)
        self.git(worktree, "rebase", "main")  # The gate's rebase agrees.

    def test_rebase_probe_reports_paths_from_first_conflicting_commit(self):
        worktree = self.branch("issue-a")
        self.commit_file(worktree, "first.txt", "issue first", "first conflict")
        self.commit_file(worktree, "second.txt", "issue second", "second conflict")
        self.commit_file(self.repo, "first.txt", "main first", "main first")
        self.commit_file(self.repo, "second.txt", "main second", "main second")
        before = self.repository_snapshot(worktree)
        result = self.run_request(self.probe_request(worktree))
        self.assertEqual(result, {"main": self.git(self.repo, "rev-parse", "main"), "status": "conflicts",
                                  "paths": ["first.txt"]})
        self.assertEqual(self.repository_snapshot(worktree), before)

    def test_rebase_probe_replays_onto_earlier_replayed_commits(self):
        # The second commit edits a line the first commit added, so it only
        # applies on top of the replayed first commit, not on main.
        worktree = self.branch("issue-a")
        self.commit_file(worktree, "new.txt", "one\n", "add")
        self.commit_file(worktree, "new.txt", "two\n", "edit")
        self.commit_file(self.repo, "main-only.txt", "main\n", "main moves")
        # The intermediate commit objects do not need the user's identity.
        self.git(self.repo, "config", "--unset", "user.email")
        self.git(self.repo, "config", "--unset", "user.name")
        self.git(self.repo, "config", "user.useConfigOnly", "true")
        before = self.git(self.repo, "count-objects", "-v")
        result = self.run_request(self.probe_request(worktree))
        self.assertEqual(result, {"main": self.git(self.repo, "rev-parse", "main"), "status": "clean"})
        self.assertNotEqual(self.git(self.repo, "count-objects", "-v"), before, "the replay wrote commit objects")

    def test_rebase_probe_reports_merge_commits_as_unavailable(self):
        worktree = self.branch("issue-a")
        self.git(worktree, "checkout", "-b", "side")
        self.commit_file(worktree, "side.txt", "side", "side")
        self.git(worktree, "checkout", "issue-a")
        self.commit_file(worktree, "other.txt", "other", "other")
        self.git(worktree, "merge", "--no-ff", "-m", "merge side", "side")
        result = self.run_request(self.probe_request(worktree))
        self.assertEqual(result["status"], "unavailable")
        self.assertEqual(result["main"], self.git(self.repo, "rev-parse", "main"))
        self.assertIn("merge commit", result["reason"])

    def test_rebase_probe_reports_empty_branch_as_clean(self):
        worktree = self.branch("issue-a")
        self.git(worktree, "reset", "--hard", "main")
        self.commit_file(self.repo, "main-only.txt", "main\n", "main moves")
        result = self.run_request(self.probe_request(worktree))
        self.assertEqual(result, {"main": self.git(self.repo, "rev-parse", "main"), "status": "clean"})

    def test_rebase_probe_rejects_unknown_expected_head(self):
        worktree = self.branch("issue-a")
        for head, message in (("0" * 40, "not a commit"), ("main", "full commit hash")):
            with self.subTest(head=head):
                error = self.run_request(self.probe_request(worktree, expectedHead=head), success=False)
                self.assertIn(message, error["error"])

    def settings(self, config=None, *, success=True):
        path = self.repo / ".yinz" / "issue-lifecycle.json"
        if config is not None:
            path.parent.mkdir(exist_ok=True)
            path.write_text(config if isinstance(config, str) else json.dumps(config))
        result = subprocess.run(
            [sys.executable, str(RUNNER)], input=json.dumps({"action": "verification-settings", "repoPath": str(self.repo)}),
            text=True, capture_output=True, env=self.env, timeout=30,
        )
        if success:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(str(path), result.stderr)
        return json.loads(result.stdout)["error"]

    def test_verification_settings_defaults_overrides_and_opt_out(self):
        defaults = {"baselineChecks": [
            {"id": "format", "command": ["cargo", "x", "format", "--check"]},
            {"id": "dependency-boundaries", "command": [
                "cargo", "x", "test", "-p", "xtask", "--no-tests=warn", "-E",
                "test(=metadata::tests::current_workspace_respects_dependency_boundaries)"]},
            {"id": "lint", "command": ["cargo", "x", "lint"]},
        ], "rebaseProbe": True}
        self.assertEqual(self.settings(), defaults)
        self.assertEqual(self.settings({"agent": {"kind": "codex"}}), defaults)
        self.assertEqual(self.settings({"verification": {}}), defaults)
        self.assertEqual(self.settings({"verification": {"baselineChecks": [], "rebaseProbe": False}}),
                         {"baselineChecks": [], "rebaseProbe": False})
        custom = [{"id": "unit_1", "command": ["grep", "-q", "marker", "marker.txt"]}]
        self.assertEqual(self.settings({"verification": {"baselineChecks": custom}}),
                         {"baselineChecks": custom, "rebaseProbe": True})
        # A worktree reads its own checkout's configuration, not another one's.
        worktree = self.branch("issue-a")
        result = subprocess.run(
            [sys.executable, str(RUNNER)], input=json.dumps({"action": "verification-settings", "repoPath": str(worktree)}),
            text=True, capture_output=True, env=self.env, timeout=30, check=True,
        )
        self.assertEqual(json.loads(result.stdout), defaults)

    def test_default_boundary_check_passes_at_a_commit_without_its_test(self):
        # Emulates cargo-nextest at a commit that predates the boundary test: the
        # filter matches nothing, which fails with exit 4 unless --no-tests=warn.
        self.stub("cargo", '''import sys
args = sys.argv[1:]
assert args[:4] == ["x", "test", "-p", "xtask"], args
if "--no-tests=warn" in args:
    print("warning: no tests to run", file=sys.stderr)
    sys.exit(0)
print("error: no tests to run", file=sys.stderr)
sys.exit(4)
''')
        boundary = next(check for check in self.settings()["baselineChecks"]
                        if check["id"] == "dependency-boundaries")
        worktree = self.branch("issue-a")
        code, result, log = self.run_check(self.check_request(worktree, boundary["command"]))
        self.assertEqual((code, result["exitCode"]), (0, 0), log)
        self.assertIn("warning: no tests to run", log)
        without = [value for value in boundary["command"] if value != "--no-tests=warn"]
        code, result, log = self.run_check(self.check_request(worktree, without))
        self.assertEqual((code, result["exitCode"]), (0, 4), log)

    def test_verification_settings_rejects_invalid_config(self):
        check = {"id": "fmt", "command": ["cargo", "fmt"]}
        for config in (
            {"verification": {"baselineChecks": [{**check, "id": "Bad"}]}},
            {"verification": {"baselineChecks": [check, check]}},
            {"verification": {"baselineChecks": [{**check, "command": []}]}},
            {"verification": {"baselineChecks": [{**check, "command": ["cargo", "a\u0000b"]}]}},
            {"verification": {"baselineChecks": [{**check, "command": [" ", "fmt"]}]}},
            {"verification": {"baselineChecks": [{**check, "timeout": 1}]}},
            {"verification": {"baselineChecks": None}},
            {"verification": {"rebaseProbe": "yes"}},
            {"verification": {"baselineChecks": [{**check, "id": f"c{index}"} for index in range(17)]}},
            {"verification": {"other": 1}},
            {"verification": []},
            {"other": 1},
            [],
            "{",
        ):
            with self.subTest(config=config):
                self.settings(config, success=False)


    def check_request(self, worktree, argv, **overrides):
        return {
            "action": "check", "repoPath": str(self.repo), "worktree": str(worktree),
            "expectedBranch": self.git(worktree, "branch", "--show-current"),
            "expectedHead": self.git(worktree, "rev-parse", "HEAD"),
            "argv": argv, **overrides,
        }

    def run_check(self, request, *, env=None):
        result = subprocess.run(
            [sys.executable, str(RUNNER)], input=json.dumps(request), text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, env={**self.env, **(env or {})}, timeout=30,
        )
        return result.returncode, json.loads(result.stdout), result.stderr

    def test_check_reports_exit_code_duration_and_log_without_raising(self):
        worktree = self.branch("issue-a")
        code, result, log = self.run_check(self.check_request(
            worktree, ["sh", "-c", 'printf "%s|" "$0" "$1"; echo; exit 7', "a b", "$HOME;"]))
        self.assertEqual(code, 0, log)
        self.assertEqual(result["exitCode"], 7)
        self.assertTrue(result["worktreeUnchanged"])
        self.assertGreaterEqual(result["durationMs"], 0)
        # argv is passed verbatim: no shell splitting or expansion of arguments.
        self.assertIn("a b|$HOME;|", log)
        self.assertIn("exit 7 after", log)
        code, result, _ = self.run_check(self.check_request(worktree, ["/usr/bin/true"]))
        self.assertEqual((code, result["exitCode"]), (0, 0))

    def test_check_reports_a_missing_executable_as_a_failed_result(self):
        worktree = self.branch("issue-a")
        code, result, log = self.run_check(self.check_request(worktree, ["yinz-no-such-command"]))
        self.assertEqual(code, 0, log)
        self.assertIsNone(result["exitCode"])
        self.assertIn("Cannot start yinz-no-such-command", log)
        # A file without a shebang fails exec with ENOEXEC, which is also a result.
        script = self.root / "no-shebang"
        script.write_text("echo hi\n")
        script.chmod(0o755)
        code, result, log = self.run_check(self.check_request(worktree, [str(script)]))
        self.assertEqual(code, 0, log)
        self.assertIsNone(result["exitCode"])
        self.assertIn("Cannot start", log)

    def test_check_reaps_descendants_that_would_hold_its_log_open(self):
        worktree = self.branch("issue-a")
        started = time.monotonic()
        code, result, log = self.run_check(self.check_request(worktree, ["sh", "-c", "sleep 60 & exit 0"]))
        self.assertLess(time.monotonic() - started, 20, log)
        self.assertEqual((code, result["exitCode"]), (0, 0), log)
        self.assertNotIn("timedOut", result)

    def test_admission_is_excluded_from_check_timeout_and_duration(self):
        worktree = self.branch("issue-a")
        request = self.check_request(worktree, ["/usr/bin/true"], timeoutSeconds=10)
        clock = time.monotonic
        offset = 0
        with self.local_scheduler() as report, ExitStack() as holders:
            for _ in range(3):
                git_ops.resources.reserve("development", holders, self.fail)

            def release(**fields):
                nonlocal offset
                if fields["phase"] == "waiting":
                    offset += 60
                    holders.close()

            report.side_effect = release
            with mock.patch.object(time, "monotonic", lambda: clock() + offset):
                result = git_ops.run_check(request)
        self.assertGreaterEqual(report.call_args.kwargs["admissionMs"], 60000)
        self.assertEqual(result["exitCode"], 0)
        self.assertLess(result["durationMs"], 10000)

    def test_closed_terminal_stops_the_check(self):
        worktree = self.branch("issue-a")
        started = self.root / "started"
        # A suite run under nohup would pass its ignored hangup to the helper.
        self.addCleanup(signal.signal, signal.SIGHUP, signal.signal(signal.SIGHUP, signal.SIG_DFL))
        process = self.start_request(self.check_request(
            worktree, ["sh", "-c", f"echo $$ > {started}.new; mv {started}.new {started}; exec sleep 60"]))
        self.wait_for("check to start", started.exists)
        process.send_signal(signal.SIGHUP)
        _, stderr = process.communicate(timeout=10)
        self.assertEqual(process.returncode, 130, stderr)
        with self.assertRaises(ProcessLookupError):
            os.kill(int(started.read_text()), 0)

    def test_check_times_out_and_stops_its_process_group(self):
        worktree = self.branch("issue-a")
        for argv in (["sh", "-c", "sleep 60"], ["sh", "-c", "sleep 60 & sleep 60"]):
            started = time.monotonic()
            code, result, log = self.run_check(self.check_request(worktree, argv, timeoutSeconds=1))
            self.assertLess(time.monotonic() - started, 20, log)
            self.assertEqual(code, 0, log)
            self.assertIsNone(result["exitCode"])
            self.assertIs(result["timedOut"], True)
            self.assertTrue(result["worktreeUnchanged"])
            self.assertIn("Timed out after 1 s", log)

    def test_check_rejects_an_invalid_timeout(self):
        worktree = self.branch("issue-a")
        for value in (0, -1, "x", True):
            code, result, _ = self.run_check(self.check_request(worktree, ["/usr/bin/true"], timeoutSeconds=value))
            self.assertNotEqual(code, 0)
            self.assertIn("timeoutSeconds", result["error"])

    def test_check_detects_a_command_that_changes_the_worktree(self):
        worktree = self.branch("issue-a")
        for argv in (
            ["sh", "-c", "echo new > untracked.txt"],
            ["git", "commit", "--allow-empty", "-m", "moved"],
        ):
            request = self.check_request(worktree, argv)
            code, result, log = self.run_check(request)
            self.assertEqual((code, result["exitCode"]), (0, 0), log)
            self.assertFalse(result["worktreeUnchanged"])
            self.assertIn("changed the worktree", log)
            (worktree / "untracked.txt").unlink(missing_ok=True)

    def test_check_requires_the_clean_reviewed_commit_and_isolated_target(self):
        worktree = self.branch("issue-a")
        marker = self.root / "ran"
        argv = ["touch", str(marker)]
        cases = [
            (self.check_request(worktree, argv, expectedHead="0" * 40), {}, "reviewed commit"),
            (self.check_request(worktree, argv, expectedBranch="other"), {}, "reviewed branch"),
            (self.check_request(worktree, []), {}, "argv"),
            (self.check_request(worktree, ["cargo", "a\x00b"]), {}, "argv"),
            (self.check_request(worktree, argv), {"CARGO_TARGET_DIR": str(self.root / "shared")}, "target directory overrides"),
        ]
        for request, env, message in cases:
            code, result, _ = self.run_check(request, env=env)
            self.assertNotEqual(code, 0)
            self.assertIn(message, result["error"])
        (worktree / "dirty.txt").write_text("dirty")
        code, result, _ = self.run_check(self.check_request(worktree, argv))
        self.assertNotEqual(code, 0)
        self.assertIn("not clean", result["error"])
        (worktree / "dirty.txt").unlink()
        (worktree / "target").symlink_to(self.root / "shared-target")
        code, result, _ = self.run_check(self.check_request(worktree, argv))
        self.assertIn("real target", result["error"])
        self.assertFalse(marker.exists())

    def test_check_runs_while_the_merge_lock_is_held(self):
        worktree = self.branch("issue-a")
        directory = self.repo / ".git" / "yinz-lifecycle"
        directory.mkdir(exist_ok=True)
        import fcntl
        with (directory / "merge.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            code, result, log = self.run_check(self.check_request(worktree, ["/usr/bin/true"]))
        self.assertEqual((code, result["exitCode"]), (0, 0), log)
        self.assertNotIn("lock", log)


class CiLogSummaryTests(unittest.TestCase):
    def summarize(self, text, code=1):
        with tempfile.TemporaryDirectory(prefix="yinz-ci-log-") as directory:
            log = Path(directory) / "ci-check.log"
            log.write_bytes(text.encode())
            return git_ops.summarize_ci_log(log, code)

    def test_phase_markers_and_nextest_failures_are_extracted_once_in_order(self):
        result = self.summarize(
            ">> ci phase dependency boundaries: passed\n"
            "\x1b[1;31m        FAIL\x1b[0m [   0.019s] (1/4) nt-probe tests::bad\n"
            "    test tests::bad ... FAILED\n"
            "     SIGSEGV [   0.184s] (3/4) nt-probe tests::segv\n"
            "        SLOW [>  1.000s] (\u2500\u2500\u2500) nt-probe tests::slow\n"
            "     TIMEOUT [   2.007s] (4/4) nt-probe tests::slow\n"
            "  TRY 2 FAIL [   0.010s] (5/5) nt-probe tests::retried\n"
            "test src/lib.rs - f (line 1) ... FAILED\n"
            ">> ci phase test: failed\r\n"
            "     Summary [   2.008s] 4 tests run: 1 passed, 2 failed, 1 timed out, 0 skipped\n"
            "        FAIL [   0.019s] (1/4) nt-probe tests::bad\n"
            ">> ci phase integration-test: passed\n",
            101,
        )
        self.assertEqual(result["phases"], [
            {"name": "dependency boundaries", "status": "passed"},
            {"name": "test", "status": "failed"},
            {"name": "integration-test", "status": "passed"},
        ])
        self.assertEqual(result["failedTests"], [
            "nt-probe tests::bad", "nt-probe tests::segv", "nt-probe tests::slow",
            "nt-probe tests::retried", "src/lib.rs - f (line 1)",
        ])
        self.assertEqual(result["exitCode"], 101)
        self.assertEqual(
            result["summary"],
            "phases failed: test; tests: nt-probe tests::bad, nt-probe tests::segv, nt-probe tests::slow, "
            "nt-probe tests::retried, src/lib.rs - f (line 1); exit 101",
        )

    def test_passing_gate_counts_its_phases(self):
        result = self.summarize(">> ci phase lint: passed\n>> ci phase test: passed\n\n>> All checks passed\n", 0)
        self.assertEqual(result["summary"], "2 phases passed; exit 0")
        self.assertEqual(result["failedTests"], [])

    def test_missing_markers_fall_back_to_the_last_output_line(self):
        result = self.summarize("Compiling xtask\nerror: could not compile `xtask`\n\n", 101)
        self.assertEqual(result["phases"], [])
        self.assertEqual(result["summary"], "no phase results; last output: error: could not compile `xtask`; exit 101")

    def test_many_failures_are_truncated_with_a_count(self):
        lines = "".join(f"        FAIL [   0.001s] crate tests::t{index}\n" for index in range(git_ops.FAILED_TEST_LIMIT + 7))
        result = self.summarize(lines)
        self.assertEqual(len(result["failedTests"]), git_ops.FAILED_TEST_LIMIT)
        self.assertEqual(result["failedTestsTruncated"], 7)
        self.assertIn(f"(+{git_ops.FAILED_TEST_LIMIT + 2} more)", result["summary"])

    @staticmethod
    def write_receipt(directory, mtime, **fields):
        attempt = fields.setdefault("attemptId", str(uuid.uuid4()))
        path = directory / f"{attempt}.json"
        path.write_text(json.dumps(fields))
        os.utime(path, (mtime, mtime))
        return attempt

    def test_recurrence_spans_issues_excludes_current_and_skips_unreadable(self):
        with tempfile.TemporaryDirectory(prefix="yinz-merges-") as name:
            merges = Path(name)
            a = self.write_receipt(merges, 1000, issueKey="default/1", status="failed",
                                   timestamp="2026-11-01T00:00:00Z", ci={"failedTests": ["t1", "t2"]})
            # A merged attempt can record a test that failed before a passing retry.
            b = self.write_receipt(merges, 2000, issueKey="default/2", status="merged",
                                   timestamp="2026-11-02T00:00:00Z", ci={"failedTests": ["t1"]})
            self.write_receipt(merges, 3000, issueKey="default/3", status="failed", ci={"failedTests": ["other"]})
            self.write_receipt(merges, 3000, issueKey="default/4", status="failed", ci={"failedTests": [1, "t1"]})
            self.write_receipt(merges, 3000, issueKey="default/5", status="failed", ci="broken")
            current = self.write_receipt(merges, 4000, issueKey="default/1", status="failed",
                                         ci={"failedTests": ["t1", "t2", "t3"]})
            (merges / f"{uuid.uuid4()}.json").write_text("not json")
            (merges / f"{uuid.uuid4()}.json").write_text("[1]")
            stderr = tempfile.TemporaryFile("w+")
            with mock.patch.object(sys, "stderr", stderr):
                result = git_ops.recurring_test_failures(merges, current, ["t3", "t2", "t1", "t2"])
            stderr.seek(0)
            notes = stderr.read()
            stderr.close()
        self.assertEqual(result, [
            {"name": "t2", "attempts": [
                {"attemptId": a, "issueKey": "default/1", "status": "failed", "timestamp": "2026-11-01T00:00:00Z"}]},
            {"name": "t1", "attempts": [
                {"attemptId": b, "issueKey": "default/2", "status": "merged", "timestamp": "2026-11-02T00:00:00Z"},
                {"attemptId": a, "issueKey": "default/1", "status": "failed", "timestamp": "2026-11-01T00:00:00Z"}]},
        ])
        self.assertIn("Skipping unreadable merge receipt", notes)
        self.assertIn("Skipping malformed merge receipt", notes)
        self.assertEqual(git_ops.recurring_test_failures(Path("/nonexistent"), current, []), [])

    def test_recurrence_scans_only_the_newest_receipts(self):
        with tempfile.TemporaryDirectory(prefix="yinz-merges-") as name:
            merges = Path(name)
            old = self.write_receipt(merges, 1000, issueKey="default/1", status="failed", ci={"failedTests": ["t"]})
            new = self.write_receipt(merges, 2000, issueKey="default/2", status="failed", ci={"failedTests": ["t"]})
            with mock.patch.object(git_ops, "RECURRENCE_SCAN_LIMIT", 1):
                result = git_ops.recurring_test_failures(merges, str(uuid.uuid4()), ["t"])
        self.assertEqual([attempt["attemptId"] for attempt in result[0]["attempts"]], [new])
        self.assertNotEqual(old, new)

    def test_describe_recurrence_caps_tests_and_attempts(self):
        recurring = [
            {"name": f"t{test}", "attempts": [{"attemptId": f"a{test}{attempt}", "issueKey": f"default/{attempt}"}
                                              for attempt in range(5)]}
            for test in range(5)
        ]
        self.assertEqual(
            git_ops.describe_recurrence(recurring),
            "recurring: t0 (also failed in 5 earlier attempts: default/0 a00, default/1 a01, default/2 a02 +2 more); "
            "t1 (also failed in 5 earlier attempts: default/0 a10, default/1 a11, default/2 a12 +2 more); "
            "t2 (also failed in 5 earlier attempts: default/0 a20, default/1 a21, default/2 a22 +2 more) (+2 more tests)",
        )
        self.assertEqual(
            git_ops.describe_recurrence([{"name": "t", "attempts": [{"attemptId": "a", "issueKey": "default/1"}]}]),
            "recurring: t (also failed in 1 earlier attempt: default/1 a)",
        )

    def test_annotate_recurrence_never_raises(self):
        ci = {"summary": "exit 1", "failedTests": ["t"]}
        stderr = tempfile.TemporaryFile("w+")
        with mock.patch.object(git_ops, "recurring_test_failures", side_effect=RuntimeError("boom")), \
                mock.patch.object(sys, "stderr", stderr):
            git_ops.annotate_recurrence(ci, Path("/nonexistent"), "current")
        stderr.seek(0)
        self.assertIn("Cannot compare earlier attempts: boom", stderr.read())
        stderr.close()
        self.assertEqual(ci, {"summary": "exit 1", "failedTests": ["t"]})
        git_ops.annotate_recurrence(ci, Path("/nonexistent"), "current")
        self.assertEqual(ci, {"summary": "exit 1", "failedTests": ["t"]})

    def test_missing_log_is_an_interrupted_gate_without_results(self):
        result = git_ops.summarize_ci_log(Path("/nonexistent/ci-check.log"), None)
        self.assertEqual(result["summary"], "no phase results; interrupted")


if __name__ == "__main__":
    unittest.main()
