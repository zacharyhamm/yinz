"""Exercise vault configuration and launcher dispatch without touching a real vault."""

import fcntl
import hashlib
import json
import os
import select
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


LAUNCHER = Path(__file__).resolve().parents[2] / "issue-lifecycle"


class WorkspaceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="yinz-lifecycle-vault-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.control = self.root / "control"
        self.control.mkdir()
        (self.control / ".swamp.yaml").write_text("tools: []\n")
        subprocess.run(["git", "init", "--initial-branch=main", str(self.control)],
                       check=True, capture_output=True)
        subprocess.run(["git", "-C", str(self.control), "-c", "user.name=Test",
                        "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false",
                        "commit", "--allow-empty", "-m", "Fixture"], check=True, capture_output=True)
        self.origin = self.root / "feature"
        subprocess.run(["git", "-C", str(self.control), "worktree", "add", "-b", "feature",
                        str(self.origin)], check=True, capture_output=True)
        self.subdir = self.origin / "nested"
        self.subdir.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "calls.jsonl"
        self.value = self.root / "vault.json"
        self.value.write_text(json.dumps({"value": "work"}))
        stub = self.bin / "swamp"
        stub.write_text(f'''#!{sys.executable}
import json, os, pathlib, sys
assert not any(key in os.environ for key in ("SWAMP_SERVE_URL", "SWAMP_SERVER_URL", "SWAMP_REPO_DIR", "SWAMP_WORKFLOWS_DIR"))
args = sys.argv[1:]
entry = {{"args": args, "cwd": os.getcwd()}}
if "--stdin" in args:
    entry["input"] = json.load(sys.stdin)
with pathlib.Path(os.environ["TEST_VAULT_LOG"]).open("a") as log:
    log.write(json.dumps(entry) + "\\n")
if args[:3] == ["workflow", "run", "yinz-issue-drive"] and "ATTENTION_FIXTURE" in os.environ:
    root = pathlib.Path(os.environ["ATTENTION_FIXTURE"])
    assert (root / "captured").exists()
    if "TEST_YIELD" in os.environ:
        (root / "replay").write_text(os.environ["TEST_YIELD"])
if args[:2] == ["vault", "read-secret"]:
    assert args[2:4] == ["default", "AGENDA_WORKSPACE"]
    print(pathlib.Path(os.environ["TEST_VAULT_VALUE"]).read_text())
elif args[:2] == ["data", "query"]:
    # TEST_QUEUE holds per-resource records, each answering one query in order.
    queue_file = pathlib.Path(os.environ.get("TEST_QUEUE", "/nonexistent"))
    queue = json.loads(queue_file.read_text()) if queue_file.exists() else {{}}
    resource = next((key for key in queue if f"name == {{json.dumps(key)}}" in args[2] and queue[key]), None)
    log_path = pathlib.Path(os.environ["TEST_VAULT_LOG"])
    started = [entry["input"] for entry in map(json.loads, log_path.read_text().splitlines())
               if entry["args"][:3] == ["workflow", "run", "yinz-issue-start"]]
    if resource:
        print(json.dumps({{"results": [queue[resource].pop(0)]}}))
        queue_file.write_text(json.dumps(queue))
    elif started and 'name == "state"' in args[2] and "TEST_DATA_JSON" not in os.environ:
        # Answer the launcher's post-start query with the origin the start recorded.
        origin = started[-1]
        worktree = origin["workerWorktree"] or os.environ["TEST_CANONICAL_ROOT"] + f"/.worktrees/issue-{{origin['itemId']}}"
        print(json.dumps({{"results": [{{"issue": {{}}, "phase": "triaging", "workerWorktree": worktree}}]}}))
    else:
        print(os.environ.get("TEST_DATA_JSON", json.dumps({{"results": [{{"status": "current", "presentation": "Fixture handoff"}}]}})))
elif args[:3] == ["workflow", "history", "search"]:
    print(os.environ.get("TEST_HISTORY_JSON", '{{"results": []}}'))
else:
    print("{{}}")
    run = {{"behavior": f"behavior:{{args[3]}}", "workflow": f"workflow:{{args[2]}}"}}.get(args[0]) if args[1:2] == ["run"] else None
    sys.exit(json.loads(os.environ.get("TEST_EXIT", "{{}}")).get(run, 0))
''')
        stub.chmod(0o755)
        self.env = {**os.environ, "PATH": str(self.bin) + os.pathsep + os.environ["PATH"],
                    "TEST_VAULT_LOG": str(self.log), "TEST_VAULT_VALUE": str(self.value),
                    "TEST_CANONICAL_ROOT": str(self.control),
                    "SWAMP_SERVER_URL": "http://must-not-use.invalid", "SWAMP_REPO_DIR": "/wrong"}
        # Tests opt in to an invoking pane; a Yinz pane running the suite must not leak one.
        for key in ("YINZ_SESSION_NAME", "YINZ_PANE_ID", "YINZ_PANE_REF"):
            self.env.pop(key, None)

    def launch(self, command="status", *args, cwd=None, stdin=None):
        return subprocess.run([sys.executable, str(LAUNCHER), "--control", str(self.control),
                               "--item", "7", command, *args], cwd=cwd or self.subdir, env=self.env,
                              input=stdin, capture_output=True, text=True, timeout=10)

    def calls(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []

    def runs(self):
        """(kind, name, input) for each behavior or workflow run, in order."""
        return [(call["args"][0], call["args"][3] if call["args"][0] == "behavior" else call["args"][2], call["input"])
                for call in self.calls() if call["args"][1:2] == ["run"]]

    def test_status_uses_control_vault_without_workspace_argument(self):
        result = self.launch()
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.calls()
        self.assertEqual(len(calls), 3)
        self.assertIn("issue-work-7", calls[1]["args"][2])
        self.assertTrue(all(call["cwd"] == str(self.control) for call in calls))
        self.assertTrue(all(call["args"][call["args"].index("--repo-dir") + 1] == str(self.control) for call in calls))

    def test_status_reports_exact_inconsistent_run_without_mutation(self):
        self.env["TEST_DATA_JSON"] = json.dumps({"results": [{"issue": {}, "phase": "done"}]})
        self.env["TEST_HISTORY_JSON"] = json.dumps({"results": [
            {"runId": "original-run", "status": "running", "inputs": {"issueName": "issue-work-7"}},
            {"runId": "other-run", "status": "running", "inputs": {"issueName": "other"}},
        ]})
        result = self.launch()
        self.assertEqual(result.returncode, 0, result.stderr)
        document = json.loads(result.stdout)
        diagnostics = document["diagnostics"]
        self.assertEqual([entry["runId"] for entry in diagnostics], ["original-run"])
        self.assertEqual(document["taskRecovery"]["kind"], "none")
        self.assertEqual([entry["args"][:2] for entry in self.calls()],
                         [["vault", "read-secret"], ["data", "query"], ["workflow", "history"]])

    def test_status_task_recovery_finishes_pending_rollback_first(self):
        state = {"issue": {}, "phase": "classified"}
        self.env["TEST_DATA_JSON"] = json.dumps({"results": [
            state, {"id": "recovery-1", "step": "plan", "request": "Replan", "status": "pending",
                    "before": state, "next": state}]})
        result = self.launch()
        self.assertEqual(result.returncode, 0, result.stderr)
        recovery = json.loads(result.stdout)["taskRecovery"]
        self.assertEqual((recovery["kind"], recovery["command"]), ("finish_rollback", {"method": "drive", "input": {}}))
        self.assertFalse(recovery["requiresUserRequest"])

    def test_status_identifies_a_compact_task_without_its_snapshot(self):
        state = {"issue": {}, "phase": "implementing"}
        task = {"id": "6f1e0c8a-2b1f-4d43-9a8e-1c3b5d7f9a0b", "behaviorName": "issue-agent-x", "role": "review_ux",
                "status": "completed", "cleanup": "done", "promptDigest": "p" * 64, "beforeDigest": "b" * 64,
                "config": {"session": "dev"}}
        handoff = {"id": "h", "status": "current", "decision": "authorize_merge", "stateDigest": "d" * 64,
                   "lifecycle": {"phase": "implementing"}, "presentation": "x"}
        self.env["TEST_DATA_JSON"] = json.dumps({"results": [state, task, handoff]})
        result = self.launch()
        self.assertEqual(result.returncode, 0, result.stderr)
        document = json.loads(result.stdout)
        self.assertEqual(document["taskRecovery"]["taskId"], task["id"])
        self.assertEqual(document["taskRecovery"]["kind"], "none")

    def test_compact_dispatches_without_inputs(self):
        result = self.launch("compact")
        self.assertEqual(result.returncode, 0, result.stderr)
        call = self.calls()[-1]
        self.assertEqual(call["args"][:4], ["behavior", "run", "issue-work-7", "compact"])
        self.assertEqual(call["input"], {})
        inputs = self.root / "compact.json"
        inputs.write_text(json.dumps({"unexpected": True}))
        self.assertNotEqual(self.launch("compact", "--input-file", str(inputs)).returncode, 0)

    def test_closeout_dispatch_is_thin_and_recovery_does_not_replace_target(self):
        self.env.update(YINZ_SESSION_NAME="recovery", YINZ_PANE_ID="99")
        self.env["YINZ_PANE_REF"] = "abcdef012345"
        expected = {"closeout": {"paneRef": "abcdef012345"}, "resume-closeout": {}}
        for method, inputs in expected.items():
            with self.subTest(method=method):
                result = self.launch(method)
                self.assertEqual(result.returncode, 0, result.stderr)
                call = self.calls()[-1]
                self.assertEqual(call["args"][:4], ["behavior", "run", "issue-work-7", method.replace("-", "_")])
                self.assertEqual(call["input"], inputs)

    def start_input(self):
        return next(call["input"] for call in reversed(self.calls())
                    if call["args"][:3] == ["workflow", "run", "yinz-issue-start"])

    def test_accept_submission_dispatches_operator_request_without_control_identity(self):
        self.env.update(YINZ_SESSION_NAME="dev", YINZ_PANE_ID="0")
        request = {"taskId": "a6da10b0-c980-4b82-b920-000000000001",
                   "request": "Accept the submitted implementation"}
        inputs = self.root / "accept.json"
        inputs.write_text(json.dumps(request))
        result = self.launch("accept-submission", "--input-file", str(inputs))
        self.assertEqual(result.returncode, 0, result.stderr)
        call = self.calls()[-1]
        self.assertEqual(call["args"][:4], ["behavior", "run", "issue-work-7", "accept_submission"])
        self.assertEqual(call["input"], request)

    def test_start_passes_vault_workspace_as_issue_identity(self):
        result = self.launch("start")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.start_input(), {"workspace": "work", "itemId": 7, "issueName": "issue-work-7",
                                              "workerWorktree": str(self.origin.resolve()), "newWorktree": False})
        self.assertTrue(all(call["cwd"] == str(self.control.resolve()) for call in self.calls()))
        self.assertTrue(all(call["args"][call["args"].index("--repo-dir") + 1] == str(self.control.resolve())
                            for call in self.calls()))
        # The workflow's own output goes to stderr; stdout is the recorded origin, read back from state.
        self.assertEqual(json.loads(result.stdout), {"issueName": "issue-work-7", "phase": "triaging",
                                                     "workerWorktree": str(self.origin.resolve())})
        self.assertEqual(self.calls()[-1]["args"][:2], ["data", "query"])
        self.assertIn('name == "state"', self.calls()[-1]["args"][2])
        self.assertIn(f"Issue issue-work-7: workers use {self.origin.resolve()}", result.stderr)

    def test_start_on_main_implies_new_worktree_and_flag_overrides_feature_origin(self):
        canonical = f"{self.control}/.worktrees/issue-7"
        result = self.launch("start", cwd=self.control)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("invoked on main; start creates or adopts the canonical issue worktree", result.stderr)
        self.assertEqual(self.start_input(), {"workspace": "work", "itemId": 7, "issueName": "issue-work-7",
                                              "workerWorktree": "", "newWorktree": True})
        self.assertEqual(json.loads(result.stdout)["workerWorktree"], canonical)
        result = self.launch("start", "--new-worktree")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("invoked on main", result.stderr)
        self.assertEqual(self.start_input()["workerWorktree"], "")
        self.assertTrue(self.start_input()["newWorktree"])
        # The flag needs no Git checkout at all.
        self.env["GIT_CEILING_DIRECTORIES"] = str(self.root.parent)
        result = self.launch("start", "--new-worktree", cwd=self.root)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.start_input()["newWorktree"])

    RECORD = {"title": "Adopt feature work", "note": "Acceptance: the feature exists",
              "plan": {"summary": "Added the feature", "testingStrategy": "Inspect it",
                       "steps": [{"id": "feature", "description": "Add it", "files": ["feature.txt"]}],
                       "checks": [{"id": "feature", "command": ["test", "-s", "feature.txt"], "covers": ["feature"]}]}}

    def commit_feature(self):
        (self.origin / "feature.txt").write_text("feature\n")
        for arguments in (["add", "feature.txt"], ["-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                                                   "-c", "commit.gpgsign=false", "commit", "-m", "Feature"]):
            subprocess.run(["git", "-C", str(self.origin), *arguments], check=True, capture_output=True)
        return subprocess.run(["git", "-C", str(self.origin), "rev-parse", "HEAD"], check=True,
                              capture_output=True, text=True).stdout.strip()

    def stub_agenda(self, items=()):
        """A fake Agenda whose items live in a file; returns a reader for them."""
        store = self.root / "agenda.json"
        store.write_text(json.dumps(list(items)))
        stub = self.bin / "agenda"
        stub.write_text(f"""#!{sys.executable}
import json, pathlib, sys
store = pathlib.Path({str(store)!r})
items = json.loads(store.read_text())
args = sys.argv[1:]
assert args[:4] == ["--workspace", "work", "--json", "item"], args
if args[4] == "list":
    marker = args[args.index("--search") + 1]
    print(json.dumps({{"items": [item for item in items if marker in item["note"]]}}))
else:
    assert args[4] == "add", args
    # Like clap, accept a leading hyphen only in --note=VALUE and after --.
    [note, separator, text] = args[5:]
    assert note.startswith("--note=") and separator == "--", args
    item = {{"id": 41 + len(items), "text": text, "note": note.removeprefix("--note="),
            "status": "pending", "completed": False, "discarded_at": None}}
    store.write_text(json.dumps([*items, item]))
    print(json.dumps({{"item": item}}))
""")
        stub.chmod(0o755)
        return lambda: json.loads(store.read_text())

    def adopt(self, record, *flags, item=None, cwd=None, request="Adopt this and review it"):
        command = [sys.executable, str(LAUNCHER), "--control", str(self.control), "adopt", "--input-file", "-", *flags]
        if item:
            command += ["--item", str(item)]
        if request:
            command += ["--request", request]
        return subprocess.run(command, cwd=cwd or self.root, env=self.env, input=json.dumps(record),
                              capture_output=True, text=True, timeout=20)

    def test_adopt_creates_an_issue_records_the_work_and_drives_without_merging(self):
        commit = self.commit_feature()
        items = self.stub_agenda()
        result = self.adopt({**self.RECORD, "agent": {"kind": "codex"}}, "--worktree", str(self.subdir))
        self.assertEqual(result.returncode, 0, result.stderr)
        [item] = items()
        self.assertEqual(item["text"], "Adopt feature work")
        self.assertRegex(item["note"], r"^Acceptance: the feature exists\n\nAdopted branch: feature\n"
                                       r"Marker: yinz-adoption-[0-9a-f]{24}$")
        self.assertIn("created Agenda issue 41", result.stderr)
        adopted, driven = self.runs()
        self.assertEqual(adopted, ("workflow", "yinz-issue-adopt", {
            "workspace": "work", "itemId": 41, "issueName": "issue-work-41", "workerWorktree": str(self.origin),
            "agent": {"kind": "codex"}, "adoption": {
                "request": "Adopt this and review it", "worktree": str(self.origin), "branch": "feature",
                "commit": commit, "plan": self.RECORD["plan"], "focusedChecks": False}}))
        self.assertEqual(driven[:2], ("workflow", "yinz-issue-drive"))
        # A retry's start keeps the saved selection, so drive receives the record's.
        self.assertEqual(driven[2]["drive"]["agent"], {"kind": "codex"})
        self.assertEqual(json.loads(result.stdout)["presentation"], "Fixture handoff")

    def stub_kinds(self, kinds):
        """A session `dev` whose launch-support reports these prompt kinds; None for an older server."""
        support = {"outcome": "ok", **({} if kinds is None else {"prompt_kinds": kinds})}
        stub = self.bin / "yinz"
        stub.write_text(f"""#!{sys.executable}
import sys
if sys.argv[1:] != ["--session", "dev", "agent", "launch-support", "--json"]:
    sys.exit(f"unexpected {{sys.argv[1:]}}")
print({json.dumps(support)!r})
""")
        stub.chmod(0o755)
        self.env.update(YINZ_SESSION_NAME="dev", YINZ_PANE_ID="3")

    def test_adopt_checks_a_plugin_kind_before_creating_an_item(self):
        self.commit_feature()
        items = self.stub_agenda()
        record = {**self.RECORD, "agent": {"kind": "echo-agent", "model": "echo-large"}}
        for kinds, message in ((["claude"], "available kinds: claude"), ([], "available kinds: none"),
                               (None, "update Yinz and restart the session")):
            with self.subTest(kinds=kinds):
                self.stub_kinds(kinds)
                result = self.adopt(record, "--no-drive", cwd=self.origin)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(message, result.stderr)
                self.assertEqual((items(), self.runs()), ([], []))
        self.env.pop("YINZ_SESSION_NAME")
        result = self.adopt(record, "--no-drive", cwd=self.origin)
        self.assertIn("a running Yinz session must confirm it", result.stderr)
        self.assertEqual((items(), self.runs()), ([], []))
        self.stub_kinds(["claude", "echo-agent"])
        result = self.adopt(record, "--no-drive", cwd=self.origin)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(items()), 1)
        [(_, _, inputs)] = self.runs()
        self.assertEqual(inputs["agent"], record["agent"])
        self.assertEqual(inputs["control"], {"session": "dev", "paneId": "terminal_3"})

    def test_adopt_checks_only_an_explicit_plugin_kind_for_an_existing_issue(self):
        self.commit_feature()
        items = self.stub_agenda()
        self.env["TEST_EXIT"] = json.dumps({"workflow:yinz-issue-adopt": 3})
        self.assertEqual(self.adopt(self.RECORD, cwd=self.origin).returncode, 3)
        del self.env["TEST_EXIT"]
        self.assertEqual(len(items()), 1, "the interrupted adopt left an issue to reuse")
        self.stub_kinds(["claude"])
        self.write_agent_config({"agent": {"kind": "echo-agent"}})
        existing = {"plan": self.RECORD["plan"]}
        for name, record, item in (("item", existing, 7), ("reused", self.RECORD, None)):
            with self.subTest(issue=name):
                self.log.unlink(missing_ok=True)
                result = self.adopt({**record, "agent": {"kind": "echo-agent"}}, "--no-drive",
                                    item=item, cwd=self.origin)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("available kinds: claude", result.stderr)
                self.assertEqual(self.runs(), [])
                # The configured default does not block it, nor does an override without a kind.
                for extra in ({}, {"agent": {"model": "echo-large"}}):
                    self.log.unlink(missing_ok=True)
                    result = self.adopt({**record, **extra}, "--no-drive", item=item, cwd=self.origin)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual([run[1] for run in self.runs()], ["yinz-issue-adopt"])
        self.assertEqual(len(items()), 1)

    def test_start_outside_a_pane_refuses_a_plugin_kind_only_without_saved_state(self):
        inputs = self.root / "start.json"
        inputs.write_text(json.dumps({"agent": {"kind": "echo-agent"}}))
        self.env["TEST_DATA_JSON"] = json.dumps({"results": []})
        result = self.launch("start", "--input-file", str(inputs))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("run this command from a Yinz pane", result.stderr)
        self.assertNotIn("control", result.stderr)
        self.assertEqual((result.stdout, self.runs()), ("", []))
        self.env["TEST_DATA_JSON"] = json.dumps({"results": [
            {"issue": {}, "phase": "planning", "workerWorktree": str(self.origin)}]})
        result = self.launch("start", "--input-file", str(inputs))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["phase"], "planning")
        self.assertEqual([run[1] for run in self.runs()], ["yinz-issue-start"])
        self.assertNotIn("control", self.start_input())

    def test_start_passes_the_control_pane_only_for_a_plugin_kind(self):
        self.env.update(YINZ_SESSION_NAME="dev", YINZ_PANE_ID="3")
        inputs = self.root / "start.json"
        for kind, control in (("echo-agent", {"session": "dev", "paneId": "terminal_3"}), ("codex", None)):
            with self.subTest(kind=kind):
                inputs.write_text(json.dumps({"agent": {"kind": kind}}))
                result = self.launch("start", "--input-file", str(inputs))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.start_input()["agent"], {"kind": kind})
                self.assertEqual(self.start_input().get("control"), control)

    def test_adopt_accepts_a_title_and_note_that_start_with_a_hyphen(self):
        self.commit_feature()
        items = self.stub_agenda()
        result = self.adopt({**self.RECORD, "title": "--worktree support", "note": "- the feature exists"},
                            "--no-drive", cwd=self.origin)
        self.assertEqual(result.returncode, 0, result.stderr)
        [item] = items()
        self.assertEqual(item["text"], "--worktree support")
        self.assertTrue(item["note"].startswith("- the feature exists\n\n"), item["note"])

    def test_adopt_never_merges_an_authorized_integrate(self):
        self.commit_feature()
        self.stub_agenda()
        self.env["TEST_DATA_JSON"] = json.dumps({"results": [{
            "status": "current", "decision": "integrate", "presentation": "Merge",
            "lifecycle": {"phase": "ready", "mergeAuthorization": {"commit": "a" * 40}}}]})
        result = self.adopt(self.RECORD, "--worktree", str(self.origin))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([run[1] for run in self.runs()], ["yinz-issue-adopt", "yinz-issue-drive"])

    def test_adopt_retry_reuses_its_unfinished_issue(self):
        self.commit_feature()
        items = self.stub_agenda()
        self.env["TEST_EXIT"] = json.dumps({"workflow:yinz-issue-adopt": 3})
        result = self.adopt(self.RECORD, cwd=self.subdir)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual([run[1] for run in self.runs()], ["yinz-issue-adopt"], "a failed adoption never drives")
        # The interrupted run's confirmed claim belongs to the same issue.
        owners = self.control / ".git/yinz-lifecycle/worktree-owners.json"
        owners.parent.mkdir(exist_ok=True)
        owners.write_text(json.dumps({"owners": [{"issueKey": "work/41", "worktree": str(self.origin)}]}))
        del self.env["TEST_EXIT"]
        result = self.adopt({**self.RECORD, "title": "Changed"}, "--no-drive", cwd=self.subdir)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([item["text"] for item in items()], ["Adopt feature work"])
        self.assertIn("its saved title and note are unchanged", result.stderr)
        self.assertEqual(json.loads(result.stdout)["itemId"], 41)
        # A finished issue is not reused for later work on the same branch.
        self.stub_agenda([{**items()[0], "completed": True, "status": "done"}])
        owners.unlink()
        result = self.adopt(self.RECORD, "--no-drive", cwd=self.subdir)
        self.assertEqual(json.loads(result.stdout)["itemId"], 42, result.stderr)

    def test_adopt_attaches_to_an_existing_item(self):
        self.commit_feature()
        items = self.stub_agenda()
        record = {"plan": self.RECORD["plan"], "focusedChecks": True}
        result = self.adopt(record, "--no-drive", item=7, cwd=self.origin)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(items(), [])
        [(_, _, inputs)] = self.runs()
        self.assertEqual((inputs["itemId"], inputs["issueName"]), (7, "issue-work-7"))
        self.assertTrue(inputs["adoption"]["focusedChecks"])
        result = self.adopt(self.RECORD, item=7, cwd=self.origin)
        self.assertEqual(result.returncode, 1)
        self.assertIn("omit title", result.stderr)

    def test_adopt_refuses_unreviewable_work_before_creating_anything(self):
        items = self.stub_agenda()

        def refuses(message, record=self.RECORD, cwd=self.origin, **options):
            result = self.adopt(record, cwd=cwd, **options)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn(message, result.stderr)
            self.assertEqual((items(), self.runs()), ([], []))

        refuses("no commits ahead of local main")
        self.commit_feature()
        refuses("needs --request", request=None)
        refuses("nonempty title", {key: value for key, value in self.RECORD.items() if key != "title"})
        refuses("nonempty steps and checks", {**self.RECORD, "plan": {"summary": "Work"}})
        refuses("unknown fields: checks", {**self.RECORD, "checks": []})
        refuses("safe local branch other than main", cwd=self.control)
        (self.origin / "leftover.txt").write_text("uncommitted\n")
        refuses("Worktree is not clean")
        (self.origin / "leftover.txt").unlink()
        owners = self.control / ".git/yinz-lifecycle/worktree-owners.json"
        owners.parent.mkdir(exist_ok=True)
        owners.write_text(json.dumps({"owners": [
            {"issueKey": "work/5", "worktree": str(self.root / "elsewhere"), "branch": "feature"}]}))
        refuses("already belongs to issue work/5")
        owners.unlink()
        subprocess.run(["git", "-C", str(self.origin), "checkout", "--detach"], check=True, capture_output=True)
        refuses("detached HEAD")

    def test_only_adopt_omits_the_item_or_takes_a_worktree(self):
        result = subprocess.run([sys.executable, str(LAUNCHER), "--control", str(self.control), "drive"],
                                cwd=self.origin, env=self.env, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 2)
        self.assertIn("required: --item", result.stderr)
        result = self.launch("start", "--worktree", str(self.origin))
        self.assertEqual(result.returncode, 2)
        self.assertIn("--worktree applies only to adopt", result.stderr)
        self.assertEqual(self.calls(), [])

    def test_start_from_detached_head_keeps_explicit_origin(self):
        detached = self.root / "detached"
        subprocess.run(["git", "-C", str(self.control), "worktree", "add", "--detach", str(detached)],
                       check=True, capture_output=True)
        result = self.launch("start", cwd=detached)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.start_input()["workerWorktree"], self.start_input()["newWorktree"]),
                         (str(detached.resolve()), False))

    def test_new_worktree_flag_is_start_only(self):
        for command in ("drive", "status", "approve"):
            with self.subTest(command=command):
                result = self.launch(command, "--new-worktree")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("--new-worktree applies only to start", result.stderr)
                self.assertFalse(self.log.exists())

    def test_failed_or_stateless_start_prints_no_origin(self):
        self.env["TEST_EXIT"] = json.dumps({"workflow:yinz-issue-start": 4})
        result = self.launch("start")
        self.assertEqual(result.returncode, 4)
        self.assertEqual(result.stdout, "")
        self.assertFalse(any(call["args"][:2] == ["data", "query"] for call in self.calls()))
        self.env.pop("TEST_EXIT")
        self.env["TEST_DATA_JSON"] = json.dumps({"results": []})
        self.log.unlink()
        result = self.launch("start")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "")
        self.assertIn("start recorded no lifecycle state", result.stderr)

    def write_agent_config(self, value, root=None):
        path = (root or self.control) / ".yinz" / "issue-lifecycle.json"
        path.parent.mkdir(exist_ok=True)
        path.write_text(json.dumps(value))
        return path

    def test_start_resolves_only_control_config_and_field_overrides(self):
        self.write_agent_config({"agent": {"kind": "claude", "model": "wrong"}}, self.origin)
        self.write_agent_config({"agent": {"kind": "codex", "model": "custom", "effort": "deep"}})
        for override, expected in (
            (None, {"kind": "codex", "model": "custom", "effort": "deep"}),
            ({"effort": "brief"}, {"kind": "codex", "model": "custom", "effort": "brief"}),
            ({"kind": "codex", "model": "other"}, {"kind": "codex", "model": "other", "effort": "deep"}),
            ({"kind": "claude"}, {"kind": "claude"}),
            ({"kind": "pi", "model": "pi-model"}, {"kind": "pi", "model": "pi-model"}),
            ({"model": None, "effort": None}, {"kind": "codex"}),
            ({"effort": None}, {"kind": "codex", "model": "custom"}),
        ):
            with self.subTest(override=override):
                args = []
                if override is not None:
                    inputs = self.root / "start.json"
                    inputs.write_text(json.dumps({"agent": override}))
                    args = ["--input-file", str(inputs)]
                result = self.launch("start", *args)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.start_input()["agent"], expected)

    def test_start_without_control_default_keeps_explicit_flow_or_uses_input(self):
        self.write_agent_config({"agent": {"kind": "claude"}}, self.origin)
        result = self.launch("start")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("agent", self.start_input())
        inputs = self.root / "start.json"
        inputs.write_text(json.dumps({"agent": {"kind": "agy", "model": None}}))
        result = self.launch("start", "--input-file", str(inputs))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.start_input()["agent"], {"kind": "agy"})

    def test_start_rejects_invalid_config_and_inputs_before_dispatch(self):
        for config in ([], None, {"agents": {}}, {"agent": None}, {"agent": {}},
                       {"agent": {"kind": "Not a kind"}}, {"agent": {"kind": ["codex"]}},
                       {"agent": {"kind": "codex", "session": "dev"}},
                       {"agent": {"kind": "codex", "model": 1}},
                       {"agent": {"kind": "codex", "effort": " "}},
                       {"verification": {"baselineChecks": [{"id": "Bad"}]}}, {"verification": 1}):
            with self.subTest(config=config):
                path = self.write_agent_config(config)
                result = self.launch("start")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(str(path), result.stderr)
                self.assertFalse(self.log.exists())
        path.write_text("{")
        result = self.launch("start")
        self.assertIn("Invalid JSON", result.stderr)
        path.unlink()
        for value in ({"agent": {"model": "missing-kind"}}, {"agent": None},
                      {"agent": {"kind": "codex", "effort": False}}, {"other": 1}):
            with self.subTest(value=value):
                inputs = self.root / "start.json"
                inputs.write_text(json.dumps(value))
                result = self.launch("start", "--input-file", str(inputs))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("start", result.stderr)
                self.assertFalse(self.log.exists())

    def test_start_accepts_verification_section_and_rejects_invalid_one(self):
        verification = {"baselineChecks": [{"id": "fixture", "command": ["/usr/bin/true"]}], "rebaseProbe": False}
        self.write_agent_config({"agent": {"kind": "codex"}, "verification": verification})
        result = self.launch("start")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.start_input()["agent"], {"kind": "codex"})
        self.write_agent_config({"verification": {"baselineChecks": []}})
        result = self.launch("start")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("agent", self.start_input())
        dispatched = len(self.calls())
        for config in ({"agent": {"kind": "codex"}, "verification": {"rebaseProbe": "yes"}},
                       {"verification": {"baselineChecks": [{"id": "a", "command": ["x"]}] * 2}},
                       {"verification": {"timeout": 1}}):
            with self.subTest(config=config):
                path = self.write_agent_config(config)
                result = self.launch("start")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{path}: verification", result.stderr)
                self.assertEqual(len(self.calls()), dispatched)
        for merge in ({"concurrentGates": 3}, {"concurrentGates": True}, {"gates": 1}, 2):
            with self.subTest(merge=merge):
                path = self.write_agent_config({"merge": merge})
                result = self.launch("start")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{path}: merge", result.stderr)
                self.assertEqual(len(self.calls()), dispatched)
        self.write_agent_config({"agents": {}})
        result = self.launch("start")
        self.assertIn("only optional 'agent', 'merge' and 'verification'", result.stderr)
        self.assertEqual(len(self.calls()), dispatched)

    def test_drive_does_not_reread_new_issue_configuration(self):
        path = self.write_agent_config({})
        path.write_text("invalid")
        result = self.launch("drive")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_later_invocations_do_not_supply_an_origin(self):
        self.launch("start")
        for command in ("drive", "agent", "restart-agent", "resume-agent", "resume-rollback"):
            with self.subTest(command=command):
                result = self.launch(command, cwd=self.control)
                self.assertEqual(result.returncode, 0, result.stderr)
                dispatched = next(call["input"] for call in reversed(self.calls()) if "input" in call)
                self.assertNotIn("workerWorktree", dispatched)
                self.assertNotIn("workerWorktree", dispatched.get("drive", {}))

    def test_start_outside_git_does_not_dispatch(self):
        # A temporary directory beneath an unrelated checkout must not be discovered.
        self.env["GIT_CEILING_DIRECTORIES"] = str(self.root.parent)
        result = self.launch("start", cwd=self.root)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("start must be invoked from a Git worktree, or pass --new-worktree", result.stderr)
        self.assertFalse(self.log.exists())

    def test_explicit_workspace_is_an_assertion(self):
        result = self.launch("status", "--workspace", "other")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match", result.stderr)
        self.assertEqual(len(self.calls()), 1)

    def test_invalid_or_missing_workspace_never_dispatches(self):
        for value in ({}, {"value": ""}, {"value": "bad/name"}, {"value": None}, {"value": "work\n"}):
            with self.subTest(value=value):
                self.value.write_text(json.dumps(value))
                self.log.unlink(missing_ok=True)
                result = self.launch()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Cannot read a valid Agenda workspace", result.stderr)
                self.assertEqual(len(self.calls()), 1)

    def test_missing_vault_fails_with_setup_instructions(self):
        self.value.unlink()
        result = self.launch()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("swamp vault put default AGENDA_WORKSPACE", result.stderr)
        self.assertEqual(len(self.calls()), 1)

    def test_worker_commands_capture_invoking_control_identity(self):
        self.env.update(YINZ_SESSION_NAME="dev", YINZ_PANE_ID="0")
        for command in ("drive", "agent", "restart-agent"):
            with self.subTest(command=command):
                result = self.launch(command)
                self.assertEqual(result.returncode, 0, result.stderr)
                dispatched = next(call["input"] for call in reversed(self.calls()) if "input" in call)
                if command == "drive":
                    dispatched = dispatched["drive"]
                self.assertEqual(dispatched["control"], {"session": "dev", "paneId": "terminal_0"})

    def check_controller_yield(self, replay=None, held_issue=None):
        # Real launcher/observer processes and a controlled provider event stream.
        for name in ("events", "delivery"):
            os.mkfifo(self.root / name)
        events = os.open(self.root / "events", os.O_RDWR)
        delivery = os.open(self.root / "delivery", os.O_RDWR)
        self.addCleanup(os.close, events)
        self.addCleanup(os.close, delivery)
        self.env.update(YINZ_SESSION_NAME="old", YINZ_PANE_ID="92", YINZ_PANE_REF="123456abcdef",
                        ATTENTION_FIXTURE=str(self.root))
        event = {"event_type": replay or "turn_completed", "pane_id": "terminal_3",
                 "conversation_id": "c", "turn_id": "t", "kind": "pi" if replay == "controller_question" else "codex"}
        if replay == "controller_question":
            event["question_token"] = "question-1"
        if replay:
            self.env["TEST_YIELD"] = json.dumps({"payload": event})
        owner = {"session": "dev", "paneId": "terminal_3", "paneRef": "123456abcdef"}
        state = {"phase": "planning", "issue": {"workspace": "work", "itemId": 7}}
        handoff = {"id": "approval", "status": "current", "presentation": "Review plan",
                   "decision": "approve_plan", "reason": "Plan ready", "state": state}
        queue = self.root / "queue"
        queue.write_text(json.dumps({"handoff": [handoff]}))
        self.env.update(TEST_QUEUE=str(queue), TEST_DATA_JSON=json.dumps({
            "results": [state, handoff, {"control": owner}]}))
        yinz = self.bin / "yinz"
        yinz.write_text(f"""#!{sys.executable}
import json, os, sys
from pathlib import Path
root = Path(os.environ["ATTENTION_FIXTURE"])
args = sys.argv[1:]
if args[:2] not in (["agent", "capture-controller"], ["agent", "notify-if-yielded"]):
    assert args[:2] == ["--session", "dev"], args
    args = args[2:]
args, flags = args[:2], args[2:]
if args == ["agent", "capture-controller"]:
    assert flags == ["--pane-ref", "123456abcdef", "--json"], flags
    (root / "captured").touch()
    result = {{"controller_location": ["dev", "terminal_3"], "ownership_verified": True, "outcome": "ok", "watch_cursor": "pre-dispatch", "closeout_target": {{
        "pane_id": "terminal_3", "provider": {event["kind"]!r}, "conversation": "c",
        "turn": "t", "server_instance": "s", "input_revision": 4}}}}
elif args == ["agent", "closeout-snapshot"]:
    assert flags == ["terminal_3", "--json"], flags
    result = {{"closeout_target": {{"pane_id": "terminal_3", "provider": {event["kind"]!r}, "conversation": "c",
                                   "turn": "t", "server_instance": "s", "input_revision": 4}}}}
elif args == ["agent", "watch"]:
    assert flags[:3] == ["--pane", "terminal_3", "--json"], flags
    assert flags[3:] == ["--cursor", "pre-dispatch"]
    with (root / "events").open() as events:
        if (root / "replay").exists():
            print((root / "replay").read_text(), flush=True)
        print(json.dumps({{"payload": {{"event_type": "ready", "cursor": "now"}}}}), flush=True)
        for event in events:
            print(event, end="", flush=True)
    sys.exit(0)
elif args == ["agent", "status"]:
    assert flags == ["terminal_3", "--conversation", "c", "--json"], flags
    assert {replay != "controller_question"}
    result = {{"agents": [{{"pane_id": "terminal_3", "agent": {{"state": "Idle"}}, "input_revision": 8}}]}}
elif args == ["agent", "notify-if-yielded"]:
    assert flags[:3] == ["--pane-ref", os.environ["YINZ_PANE_REF"], "--fence"]
    assert json.loads(flags[3]) == {{"pane_id": "terminal_3", "provider": {event["kind"]!r},
                                     "conversation": "c", "turn": "t", "server_instance": "s"}}
    assert flags[4:6] == {(["--question-token", "question-1"] if replay == "controller_question"
                          else ["--input-revision", "8"])!r}
    assert flags[6] == "--expires-at-unix-ms" and int(flags[7]) > 0
    assert flags[8:10] == ["--json", "--"]
    (root / "delivery").write_text(flags[10])
    result = {{"outcome": "ok", "server_instance": "s"}}
else:
    sys.exit(1)
print(json.dumps(result))
""")
        yinz.chmod(0o755)
        path = self.root / "drive.json"
        path.write_text(json.dumps({"control": {**owner, "session": "old", "paneId": "terminal_92"}}))
        result = self.launch("drive", "--input-file", str(path))
        self.assertEqual(result.returncode, 0, result.stderr)
        if held_issue:
            # The subscription must cross ready even with a replayed yield and
            # a lifecycle writer already inside the issue lock.
            self.assertNotIn("could not observe", result.stderr)
            self.assertFalse(select.select([delivery], [], [], 0)[0])
            fcntl.flock(held_issue, fcntl.LOCK_UN)
        self.assertEqual(json.loads(result.stdout), handoff)
        dispatched = next(call["input"]["drive"] for call in self.calls() if "input" in call)
        self.assertEqual(dispatched["control"], owner)
        if not replay:
            self.assertFalse(select.select([delivery], [], [], 0)[0])
            os.write(events, (json.dumps({"payload": event}) + "\n").encode())
        self.assertTrue(select.select([delivery], [], [], 10)[0],
                        (self.control / ".swamp/lifecycle-attention/errors.log").read_text())
        self.assertEqual(os.read(delivery, 512).decode(), "work/7: Plan approval needed. Plan ready")

    def test_controller_yield_delivers_after_launcher_exits(self):
        self.check_controller_yield()

    def test_question_during_dispatch_replays_at_handoff(self):
        common = self.control / ".git"
        self.control = self.origin  # A linked control checkout has a .git file.
        (self.control / ".swamp.yaml").write_text("tools: []\n")
        digest = hashlib.sha256(b"work/7").hexdigest()
        issues = common / "yinz-lifecycle/issues"
        issues.mkdir(parents=True)
        with (issues / f"{digest}.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.check_controller_yield("controller_question", held_issue=lock)

    def test_completion_during_dispatch_replays_at_handoff(self):
        self.check_controller_yield("turn_completed")

    def test_unresolved_full_ref_skips_inference_and_preserves_explicit_control(self):
        self.env.update(YINZ_SESSION_NAME="stale", YINZ_PANE_ID="3", YINZ_PANE_REF="123456abcdef")
        yinz = self.bin / "yinz"
        yinz.write_text("#!/bin/sh\nexit 1\n")
        yinz.chmod(0o755)
        for inputs in ({}, {"control": {"session": "explicit", "paneId": "terminal_2"}}):
            path = self.root / "drive.json"
            path.write_text(json.dumps(inputs))
            result = self.launch("drive", "--input-file", str(path))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("cannot resolve control pane ref", result.stderr)
            dispatched = next(call["input"]["drive"] for call in reversed(self.calls()) if "input" in call)
            self.assertEqual(dispatched, inputs)

    def test_moved_controller_skips_observer_and_returns_handoff(self):
        owner = {"session": "dev", "paneId": "terminal_3"}
        self.env.update(YINZ_PANE_REF="123456abcdef")
        declined = self.root / "capture-declined"
        yinz = self.bin / "yinz"
        yinz.write_text(f"""#!{sys.executable}
import json, sys
from pathlib import Path
args = sys.argv[1:]
if args == ["agent", "capture-controller", "--pane-ref", "123456abcdef", "--json"]:
    Path({str(declined)!r}).touch()
    print(json.dumps({{"outcome": "target_changed"}}))
    sys.exit(1)
else:
    sys.exit(2)
""")
        yinz.chmod(0o755)
        handoff = {"id": "stop", "status": "current", "decision": "blocked", "presentation": "Choose a provider"}
        self.env["TEST_DATA_JSON"] = json.dumps({"results": [handoff]})
        path = self.root / "drive.json"
        stale = {**owner, "paneRef": self.env["YINZ_PANE_REF"]}
        for inputs, expected in [({}, {}), ({"control": owner}, {"control": owner}), ({"control": stale}, {})]:
            declined.unlink(missing_ok=True)
            path.write_text(json.dumps(inputs))
            result = self.launch("drive", "--input-file", str(path))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(declined.exists())
            self.assertEqual(json.loads(result.stdout), handoff)
            self.assertEqual(self.runs()[-1][2]["drive"], expected)
            self.assertFalse((self.control / ".swamp/lifecycle-attention").exists())

        result = self.launch("approve", "--handoff", self.HANDOFF, "--request", "Approve this plan")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.runs()[-1][2]["drive"], {})
        self.assertFalse((self.control / ".swamp/lifecycle-attention").exists())

    def test_unavailable_turn_or_missing_capture_cursor_preserves_resolved_driver_and_handoff(self):
        self.env.update(YINZ_SESSION_NAME="old", YINZ_PANE_ID="92", YINZ_PANE_REF="123456abcdef")
        yinz = self.bin / "yinz"
        target = {"pane_id": "terminal_3", "provider": "pi", "conversation": "c", "turn": "t", "server_instance": "s"}
        replies = [(None, False), ({"outcome": "failed"}, False), ({"outcome": "rejected"}, False),
                   ({"outcome": "status_unavailable"}, False),
                   ({"outcome": "status_unavailable", "ownership_verified": True}, True), ({"outcome": "ok", "closeout_target": target}, True)]
        handoff = {"id": "stop", "status": "current", "decision": "blocked", "presentation": "Choose a provider"}
        self.env["TEST_DATA_JSON"] = json.dumps({"results": [handoff]})
        for reply, verified in replies:
            if verified:
                reply.update(ownership_verified=True, controller_location=["dev", "terminal_3"])
            yinz.write_text(f"""#!{sys.executable}
import json, sys
if sys.argv[1:] == ["agent", "capture-controller", "--pane-ref", "123456abcdef", "--json"]:
    print({(json.dumps(reply) if reply else "invalid JSON")!r})
    sys.exit({0 if reply and reply["outcome"] == "ok" else 1})
else:
    sys.exit(2)
""")
            yinz.chmod(0o755)
            result = self.launch("drive")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("control turn unavailable" if verified else "cannot resolve control pane ref", result.stderr)
            self.assertEqual(json.loads(result.stdout), handoff)
            expected = {"session": "dev", "paneId": "terminal_3", "paneRef": "123456abcdef"}
            self.assertEqual(self.runs()[-1][2]["drive"], {"control": expected} if verified else {})
            self.assertFalse((self.control / ".swamp/lifecycle-attention").exists())

    def test_drive_without_pane_environment_preserves_saved_settings(self):
        self.env.pop("YINZ_SESSION_NAME", None)
        self.env.pop("YINZ_PANE_ID", None)
        result = self.launch("drive")
        self.assertEqual(result.returncode, 0, result.stderr)
        dispatched = next(call["input"] for call in self.calls() if "input" in call)
        self.assertEqual(dispatched["drive"], {})

    def test_drive_forwards_one_revision_approval_and_rejects_unknown_inputs(self):
        approval = {"handoffId": "a6da10b0-c980-4b82-b920-000000000001", "request": "Revise this plan once"}
        inputs = self.root / "drive.json"
        inputs.write_text(json.dumps({"revisionApproval": approval}))
        result = self.launch("drive", "--input-file", str(inputs))
        self.assertEqual(result.returncode, 0, result.stderr)
        dispatched = next(call["input"] for call in self.calls() if "input" in call)
        self.assertEqual(dispatched["drive"]["revisionApproval"], approval)
        self.log.unlink()
        inputs.write_text(json.dumps({"approveAllRevisions": True}))
        result = self.launch("drive", "--input-file", str(inputs))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("revisionApproval", result.stderr)
        self.assertFalse(any("input" in call for call in self.calls()))

    HANDOFF = "a6da10b0-c980-4b82-b920-000000000002"

    def queue(self, **records):
        path = self.root / "queue.json"
        path.write_text(json.dumps(records))
        self.env["TEST_QUEUE"] = str(path)

    @staticmethod
    def handoff(decision, phase, **state):
        return {"id": decision, "status": "current", "decision": decision, "presentation": f"Presented {decision}",
                "state": {"phase": phase, **state}}

    def integrate(self):
        return self.handoff("integrate", "ready", mergeAuthorization={"commit": "c" * 40, "request": "Merge"})

    def test_chained_decision_records_then_drives_and_prints_one_handoff(self):
        self.env.update(YINZ_SESSION_NAME="dev", YINZ_PANE_ID="4")
        self.queue(handoff=[self.handoff("authorize_merge", "implementing")])
        result = self.launch("approve", "--handoff", self.HANDOFF, "--request", "Approve plan 1")
        self.assertEqual(result.returncode, 0, result.stderr)
        control = {"session": "dev", "paneId": "terminal_4"}
        self.assertEqual(self.runs(), [
            ("behavior", "approve", {"handoffId": self.HANDOFF, "request": "Approve plan 1"}),
            ("workflow", "yinz-issue-drive", {"issueName": "issue-work-7", "drive": {"control": control}}),
        ])
        self.assertEqual(json.loads(result.stdout)["decision"], "authorize_merge")
        self.assertIn("recorded approve; continuing with drive", result.stderr)
        self.assertIn("Presented authorize_merge", result.stderr)
        # The behavior's and workflow's own output never reaches stdout.
        self.assertEqual(result.stdout.count("\n"), 1)

    def test_no_drive_or_failed_decision_never_drives(self):
        result = self.launch("decide-review", "--handoff", self.HANDOFF, "--request", "Fix it",
                             "--repair", "review_code/a", "--ignore-remaining", "--no-drive")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.runs(), [("behavior", "decide_review", {
            "handoffId": self.HANDOFF, "request": "Fix it",
            "repair": [{"role": "review_code", "findingId": "a"}], "ignoreRemaining": True})])
        self.log.unlink()
        self.env["TEST_EXIT"] = json.dumps({"behavior:approve": 3})
        result = self.launch("approve", "--handoff", self.HANDOFF, "--request", "Approve")
        self.assertEqual(result.returncode, 3)
        self.assertEqual([run[:2] for run in self.runs()], [("behavior", "approve")])
        self.assertEqual(result.stdout, "")

    def test_drive_merges_an_authorized_integrate_once_then_drives_again(self):
        self.env.update(YINZ_SESSION_NAME="dev", YINZ_PANE_ID="4")
        summarize = self.handoff("summarize", "merged")
        self.queue(handoff=[self.integrate(), summarize, self.integrate()])
        agent = self.root / "drive.json"
        agent.write_text(json.dumps({"agent": {"kind": "claude", "session": "dev"}}))
        result = self.launch("drive", "--input-file", str(agent), "--skip-ci-request", "The user waived CI")
        self.assertEqual(result.returncode, 0, result.stderr)
        control = {"session": "dev", "paneId": "terminal_4"}
        self.assertEqual(self.runs(), [
            ("workflow", "yinz-issue-drive", {"issueName": "issue-work-7",
                                              "drive": {"agent": {"kind": "claude", "session": "dev"}, "control": control}}),
            ("workflow", "yinz-issue-merge", {"issueName": "issue-work-7", "skipCiRequest": "The user waived CI"}),
            ("workflow", "yinz-issue-drive", {"issueName": "issue-work-7", "drive": {"control": control}}),
        ])
        validations = [call["args"][2] for call in self.calls() if call["args"][:2] == ["workflow", "validate"]]
        self.assertEqual(validations, ["yinz-issue-drive", "yinz-issue-merge"])
        self.assertEqual(json.loads(result.stdout), summarize)
        self.assertIn("running merge (rebase, selected gate, fast-forward)", result.stderr)
        self.assertNotIn("CI waiver was not used", result.stderr)

    def test_followup_drive_resolves_controller_after_merge(self):
        self.env["YINZ_PANE_REF"] = "123456abcdef"
        yinz = self.bin / "yinz"
        yinz.write_text(f"""#!{sys.executable}
import json, os, sys
from pathlib import Path
if sys.argv[1:] == ["agent", "capture-controller", "--pane-ref", "123456abcdef", "--json"]:
    moved = 'yinz-issue-merge' in Path({str(self.log)!r}).read_text()
    if moved and os.environ.get("TEST_CONTROLLER_GONE"):
        sys.exit(1)
    print(json.dumps({{"outcome":"status_unavailable","ownership_verified":True,
                      "controller_location": ["next", "terminal_7"] if moved else ["dev", "terminal_4"]}}))
else:
    sys.exit(2)
""")
        yinz.chmod(0o755)
        initial = {"session": "dev", "paneId": "terminal_4"}
        other = {"session": "other", "paneId": "terminal_4"}
        ref = {"paneRef": self.env["YINZ_PANE_REF"]}
        moved = {"session": "next", "paneId": "terminal_7", **ref}
        final = self.handoff("summarize", "merged")
        path = self.root / "drive.json"
        pinned = {**initial, **ref}
        for explicit, gone, first_owner, later_owner in [
            (None, False, pinned, moved), (initial, False, pinned, moved),
            (initial, True, pinned, None), (other, False, other, other),
            ({**initial, "paneRef": "abcdef123456"}, False,
             {**initial, "paneRef": "abcdef123456"}, {**initial, "paneRef": "abcdef123456"}),
        ]:
            with self.subTest(explicit=explicit, gone=gone):
                self.log.write_text("")
                self.env["TEST_CONTROLLER_GONE"] = "1" if gone else ""
                path.write_text(json.dumps({"control": explicit} if explicit else {}))
                self.queue(handoff=[self.integrate(), final])
                result = self.launch("drive", "--input-file", str(path))
                self.assertEqual(result.returncode, 0, result.stderr)
                first, merge, followup = self.runs()
                self.assertEqual(first[2]["drive"], {"control": first_owner})
                self.assertEqual(merge[1], "yinz-issue-merge")
                self.assertEqual(followup[2]["drive"], {"control": later_owner} if later_owner else {})
                self.assertEqual(json.loads(result.stdout), final)

    def test_no_merge_and_unused_waiver_are_reported(self):
        self.queue(handoff=[self.integrate()])
        result = self.launch("ready", "--handoff", self.HANDOFF, "--request", "Merge it", "--no-merge",
                             "--skip-ci-request", "The user waived CI")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([run[:2] for run in self.runs()],
                         [("behavior", "ready"), ("workflow", "yinz-issue-drive")])
        self.assertEqual(self.runs()[0][2], {"handoffId": self.HANDOFF, "mergeRequest": "Merge it"})
        self.assertEqual(json.loads(result.stdout)["decision"], "integrate")
        self.assertIn("the CI waiver was not used; no merge ran", result.stderr)

    def test_non_merging_chained_commands_stop_at_an_authorized_integrate(self):
        for command in (["decide-review", "--handoff", self.HANDOFF, "--request", "Ignore the rest",
                         "--ignore-remaining"], ["resume-rollback"]):
            with self.subTest(command=command[0]):
                self.log.unlink(missing_ok=True)
                self.queue(handoff=[self.integrate()])
                result = self.launch(*command)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([run[:2] for run in self.runs()],
                                 [("behavior", command[0].replace("-", "_")), ("workflow", "yinz-issue-drive")])
                self.assertEqual(json.loads(result.stdout)["decision"], "integrate")
                self.assertNotIn("running merge", result.stderr)

    def test_existing_attempt_is_never_merged_automatically(self):
        attempted = self.integrate()
        attempted["state"]["attempt"] = {"id": "earlier"}
        self.queue(handoff=[attempted])
        result = self.launch("drive")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([run[1] for run in self.runs()], ["yinz-issue-drive"])

    def test_failed_auto_merge_exits_with_its_code_and_prints_the_blocked_handoff(self):
        blocked = self.handoff("blocked", "ready", attempt={"id": "attempt-1"})
        failure = {"attemptId": "attempt-1", "summary": "phases failed: test", "phases": [], "logResource": "merge-log"}
        self.queue(handoff=[self.integrate(), blocked],
                   state=[{"issue": {}, "phase": "ready", "attempt": {"id": "attempt-1"}, "mergeFailures": [failure]}])
        self.env["TEST_EXIT"] = json.dumps({"workflow:yinz-issue-merge": 7})
        result = self.launch("drive")
        self.assertEqual(result.returncode, 7, result.stderr)
        self.assertEqual([run[1] for run in self.runs()], ["yinz-issue-drive", "yinz-issue-merge", "yinz-issue-drive"])
        self.assertIn("Merge attempt attempt-1 failed: phases failed: test", result.stderr)
        self.assertEqual(json.loads(result.stdout), blocked)

    def test_merge_command_drives_afterwards_without_a_second_merge(self):
        self.env.pop("YINZ_SESSION_NAME", None)
        self.env.pop("YINZ_PANE_ID", None)
        self.queue(handoff=[self.integrate()])
        result = self.launch("merge", "--skip-ci-request", "The user waived CI")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.runs(), [
            ("workflow", "yinz-issue-merge", {"issueName": "issue-work-7", "skipCiRequest": "The user waived CI"}),
            ("workflow", "yinz-issue-drive", {"issueName": "issue-work-7", "drive": {}}),
        ])
        self.assertEqual(json.loads(result.stdout)["decision"], "integrate")
        self.log.unlink()
        result = self.launch("merge", "--no-drive")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.runs(), [("workflow", "yinz-issue-merge", {"issueName": "issue-work-7"})])
        self.assertEqual(result.stdout, "{}\n")

    def test_request_file_reads_the_user_words(self):
        result = self.launch("approve", "--handoff", self.HANDOFF, "--request-file", "-", "--no-drive",
                             stdin="Approve plan 1, it's \"fine\"\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.runs()[0][2], {"handoffId": self.HANDOFF, "request": "Approve plan 1, it's \"fine\""})

    def test_invalid_decision_flags_never_dispatch(self):
        cases = (
            ("approve", "--handoff", self.HANDOFF, "--request", "x", "--skip-ci-request", "waive"),
            ("approve", "--handoff", self.HANDOFF, "--request", "x", "--repair", "review_code/a"),
            ("approve", "--handoff", "not-a-uuid", "--request", "x"),
            ("approve", "--request", "x", "--request-file", "-"),
            ("approve", "--input-file", "-", "--request-file", "-"),
            ("drive", "--handoff", self.HANDOFF),
            ("drive", "--no-drive"),
            ("closeout", "--no-drive"),
            ("implement", "--handoff", self.HANDOFF),
            ("decide-review", "--handoff", self.HANDOFF, "--request", "x", "--ignore", "ux/a"),
        )
        for args in cases:
            with self.subTest(args=args):
                result = self.launch(*args, stdin="{}")
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertFalse(self.log.exists(), result.stderr)
