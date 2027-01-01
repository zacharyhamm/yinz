"""Exercise installed Swamp and Agenda in a disposable repository/workspace.

Cargo and Yinz are explicit protocol stubs: this checks workflow dispatch and
merge/agent wiring, not Rust CI or a live coding agent. Run this file explicitly
when the installed Swamp binary and its local authentication are available.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid
import unittest
from unittest.mock import patch


SOURCE = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(SOURCE / "scripts"))
from issue_lifecycle.attention import current_handoff
from issue_lifecycle.decisions import CHAINED
from issue_lifecycle.fixture_environment import fixture_environment
from issue_lifecycle import legacy_merge_bootstrap as bootstrap, supervision
from issue_lifecycle.observations import state_digest

# Fixture verifications run no default (cargo) baseline check.
OPT_OUT_CONFIG = {"verification": {"baselineChecks": []}}


def seed_swamp_config(destination):
    config_seed = os.environ.get("YINZ_SMOKE_SWAMP_CONFIG")
    if config_seed:
        seed = Path(config_seed).resolve(strict=True)
        canonical_configs = [Path.home() / ".config/swamp", Path.home() / ".swamp"]
        if os.environ.get("XDG_CONFIG_HOME"):
            canonical_configs.append(Path(os.environ["XDG_CONFIG_HOME"]) / "swamp")
        if os.environ.get("SWAMP_HOME"):
            canonical_configs.append(Path(os.environ["SWAMP_HOME"]))
        if seed.is_relative_to(SOURCE) or any(seed.is_relative_to(path.resolve()) for path in canonical_configs):
            raise AssertionError("Provide fixture-owned Swamp config explicitly")
    else:
        seed = (Path(os.environ["SWAMP_HOME"]) / "config" if os.environ.get("SWAMP_HOME")
                else Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "swamp")
        if not seed.is_dir():
            return
    # Copy sign-in state, dereferencing links so CLI writes stay in the fixture.
    shutil.copytree(seed, destination)


class SwampConfigTest(unittest.TestCase):
    def test_config_writes_stay_in_fixture(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            installed = root / "xdg/swamp"
            installed.mkdir(parents=True)
            (root / "settings").write_text("installed")
            (installed / "settings").symlink_to(root / "settings")
            explicit = root / "explicit"
            explicit.mkdir()
            (explicit / "settings").write_text("explicit")
            with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(root / "xdg")}, clear=True):
                for seed, expected in [(installed, "installed"), (explicit, "explicit")]:
                    if seed == explicit:
                        os.environ["YINZ_SMOKE_SWAMP_CONFIG"] = str(seed)
                    destination = root / "fixture" / expected
                    seed_swamp_config(destination)
                    self.assertEqual((destination / "settings").read_text(), expected)
                    (destination / "settings").write_text("changed")
                    (destination / "new").touch()
                    self.assertEqual((seed / "settings").read_text(), expected)
                    self.assertFalse((seed / "new").exists())


class SwampFixture(unittest.TestCase):
    issue_note = "Acceptance: marker.txt exists on local main. No production issue is involved."

    def setUp(self):
        missing = [tool for tool in ("git", "swamp", "agenda", "python3.12") if not shutil.which(tool)]
        if missing:
            reason = "Missing installed smoke tools: " + ", ".join(missing)
            if os.environ.get("YINZ_SMOKE_REQUIRE_TOOLS") == "1":
                self.fail(reason)
            self.skipTest(reason)
        supervision.subreaper()
        self.temporary = tempfile.TemporaryDirectory(prefix="yinz-swamp-smoke-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        # A version-manager shim cannot resolve its installation in a disposable HOME.
        python = sys.executable if sys.version_info[:2] == (3, 12) else shutil.which("python3.12")
        (self.bin / "python3").symlink_to(Path(python).resolve())
        if self._testMethodName == "test_direct_fixture_timeout_reaps_nested_session":
            self.env = fixture_environment(self.root, self.bin)
            return
        for directory in ("extensions", "models", "workflows", ".agents"):
            if (SOURCE / directory).exists():
                shutil.copytree(SOURCE / directory, self.repo / directory, ignore=shutil.ignore_patterns("unit", "__pycache__"))
        shutil.copy2(SOURCE / ".gitignore", self.repo / ".gitignore")
        self.swamp_repo_id = str(uuid.uuid4())
        config = (SOURCE / ".swamp.yaml").read_text().splitlines()
        self.assertEqual(sum(line.startswith("repoId:") for line in config), 1)
        (self.repo / ".swamp.yaml").write_text("\n".join(
            f"repoId: {self.swamp_repo_id}" if line.startswith("repoId:") else line for line in config
        ) + "\n")
        (self.repo / "scripts" / "issue_lifecycle").mkdir(parents=True)
        shutil.copy2(SOURCE / "scripts" / "issue-lifecycle", self.repo / "scripts" / "issue-lifecycle")
        # Every launcher module, so newly added helpers are never missing from the fixture.
        shutil.copytree(SOURCE / "scripts/issue_lifecycle/bootstrap-hooks",
                        self.repo / "scripts/issue_lifecycle/bootstrap-hooks")
        for module in sorted((SOURCE / "scripts" / "issue_lifecycle").glob("*.py")):
            shutil.copy2(module, self.repo / "scripts" / "issue_lifecycle" / module.name)
        self.xdg_data = self.root / "data"
        self.xdg_state = self.root / "state"
        self.xdg_data.mkdir()
        self.xdg_state.mkdir()
        self.cargo_log = self.root / "cargo.jsonl"
        self.yinz_log = self.root / "yinz.jsonl"
        self.yinz_panes = self.root / "yinz-panes"
        self.yinz_panes.mkdir()
        self.env = {
            **fixture_environment(self.root, self.bin),
            "XDG_DATA_HOME": str(self.xdg_data),
            "XDG_STATE_HOME": str(self.xdg_state),
            "SWAMP_NO_INBOX_NOTICE": "1",
            "SWAMP_NO_TELEMETRY": "1",
            "SWAMP_NO_UPDATE_CHECK": "1",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "CARGO_HOME": str(self.root / "cargo-home"),
            "YINZ_SMOKE_CARGO_LOG": str(self.cargo_log),
            "YINZ_SMOKE_AGENT_LOG": str(self.yinz_log),
            "YINZ_SMOKE_AGENT_PANES": str(self.yinz_panes),
            "YINZ_SESSION_NAME": "smoke",
            "YINZ_PANE_ID": "0",
            "YINZ_SMOKE_CLOSEOUT_EVENTS": str(self.root / "closeout-events.jsonl"),
        }
        seed_swamp_config(self.root / "config/swamp")
        deno_seed = self.root / "home/.swamp/deno-cache"
        deno_cache = Path(self.env["DENO_DIR"])
        for pattern in ("npm/registry.npmjs.org/zod", "dl/esbuild-*"):
            for cached in deno_cache.glob(pattern):
                if cached.is_dir():
                    shutil.copytree(cached, deno_seed / cached.relative_to(deno_cache))
        seed_deno = Path(os.environ.get("YINZ_SMOKE_DENO_BIN", str(Path.home() / ".swamp/deno/deno")))
        if seed_deno.is_file():
            embedded = self.root / "home/.swamp/deno/deno"
            embedded.parent.mkdir(parents=True)
            shutil.copy2(seed_deno, embedded)
        self.install_workers()
        self.seed_issue()

    def install_workers(self):
        self.stub("cargo", '''import json, os, pathlib, subprocess, sys, time
assert sys.argv[1:] == ["x", "ci", "check"], sys.argv
head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
with pathlib.Path(os.environ["YINZ_SMOKE_CARGO_LOG"]).open("a") as log:
    log.write(json.dumps({"args":sys.argv[1:],"head":head,"cwd":os.getcwd(),"stub":True}) + "\\n")
# Gates that must overlap wait for each other, so a serialized merge fails here.
together = int(os.environ.get("YINZ_SMOKE_CARGO_TOGETHER", "1"))
deadline = time.monotonic() + 90
while len(pathlib.Path(os.environ["YINZ_SMOKE_CARGO_LOG"]).read_text().splitlines()) < together:
    assert time.monotonic() < deadline, "The other gate did not start"
    time.sleep(0.05)
print(">> ci phase format --check: passed")
fail_once = os.environ.get("YINZ_SMOKE_CARGO_FAIL_ONCE")
if fail_once and not pathlib.Path(fail_once).exists():
    pathlib.Path(fail_once).touch()
    print("        FAIL [   0.019s] (1/4) smoke-fixture tests::flaky_marker")
    print(">> ci phase test: failed")
    print("\\n>> Failed: test")
    sys.exit(101)
print(">> ci phase test: passed")
''')
        for program in ("claude", "codex", "muse", "pi", "agy"):
            self.stub(program, 'import sys\nraise SystemExit("A coding CLI must be launched through Yinz, never headlessly, in this smoke test")\n')
        self.stub("yinz", '''import json, os, pathlib, subprocess, sys, time
args = sys.argv[1:]
if args == ["action", "close-pane", "--pane-ref", "abcdef012345"]:
    with pathlib.Path(os.environ["YINZ_SMOKE_CLOSEOUT_EVENTS"]).open("a") as log:
        log.write(json.dumps({"effect":"pane"}) + "\\n")
    sys.exit(0)
assert args[:2] == ["--session", "smoke"], args
assert args[-1] == "--json", args
operation = args[3]
if operation == "launch-support":
    print(json.dumps({"outcome":"ok", "output":"agent-launch-transaction-v2", "server_instance":"smoke-server", "launch_features":["pane-metadata"], "prompt_kinds":["claude", "echo-agent"]}))
    sys.exit(0)
stdin = sys.stdin.read() if operation == "prompt" else None
with pathlib.Path(os.environ["YINZ_SMOKE_AGENT_LOG"]).open("a") as log:
    log.write(json.dumps({"args":args,"stdin":stdin,"stub":True}) + "\\n")
# One record per pane: two reviewers run at once.
panes_dir = pathlib.Path(os.environ["YINZ_SMOKE_AGENT_PANES"])
def pane_file(number):
    return panes_dir / f"{number}.json"
if operation == "list-panes":
    assert args == ["--session", "smoke", "action", "list-panes", "--json"], args
    panes = [{"id":0,"is_plugin":False,"tab_id":int(os.environ.get("YINZ_SMOKE_CONTROL_TAB", "0"))}]
    for path in sorted(panes_dir.glob("*.json")):
        if not json.loads(path.read_text()).get("closed"):
            panes.append({"id":int(path.stem),"is_plugin":False,"tab_id":3})
    print(json.dumps(panes))
    sys.exit(0)
assert args[2] == "agent", args
response = {"outcome":"ok","agents":[],"spawned":None,"output":None,"message":None,"acknowledged":False,"turn_id":None}
if operation == "spawn":
    kind = args[args.index("--kind")+1]
    assert kind in ("claude", "echo-agent"), kind
    assert "--allow-outside-worktree" in args
    assert args[args.index("--stack-for")+1] == "terminal_0"
    assert "--tab" not in args
    key, marker = args[args.index("--metadata")+1].split("=", 1)
    marker = json.loads(marker)
    assert key == "yinz.lifecycle.worker", key
    assert marker["controller"] == {"session":"smoke","paneId":"terminal_0"}, marker
    assert marker["issue"]["itemId"] == int(os.environ.get("YINZ_SMOKE_ITEM", "1")) and marker["taskId"] and marker["behavior"].startswith("issue-agent-"), marker
    state = {"cwd":args[args.index("--cwd")+1], "kind":kind}
    number = 17
    while True:
        try:
            # Linking a complete record claims its number atomically.
            claim = panes_dir / f"claim-{os.getpid()}"
            claim.write_text(json.dumps(state))
            os.link(claim, pane_file(number))
            break
        except FileExistsError:
            number += 1
        finally:
            claim.unlink()
    response["spawned"] = {"pane_id":f"terminal_{number}","tab_id":3,"branch":None,"cwd":state["cwd"]}
    response["launch"] = {"version":2,"launch_id":args[args.index("--launch-id")+1], "request_digest":"a"*64,
                          "server_instance":"smoke-server", "outcome":"started", "phase":"finished", "reason":None,
                          "process":"running", "resources":{"cleanup_pending":False}, "disposition":"available"}
else:
    number = int(args[4].removeprefix("terminal_"))
    conversation = f"smoke-conversation-{number}"
    state = json.loads(pane_file(number).read_text())
    def save():
        update = panes_dir / f"update-{os.getpid()}"
        update.write_text(json.dumps(state))
        update.replace(pane_file(number))
    response["agents"] = [{"pane_id":f"terminal_{number}","session":"smoke","host_id":"smoke-host","tab_id":3,"is_suppressed":False,"target":"Local","agent":{"kind":state["kind"],"session_id":conversation,"state":"Idle","source":"Reported"},"cwd":state["cwd"],"branch":"main","ready":True,"status_available":True,"prompt_supported":True,"not_ready_reason":None,"readiness":None,"input_revision":None,"clear_draft_supported":False,"background":False}]
    if operation == "close-completed":
        assert args[args.index("--conversation")+1] == conversation
        assert args[args.index("--submission")+1] == state["submission"]
        state["closed"] = True
        save()
    elif operation == "wait":
        if "--until" in args:
            assert args[args.index("--until")+1] == "idle", args
        else:
            assert args[args.index("--submission")+1] == state["submission"], args
            assert args[args.index("--conversation")+1] == conversation
            response.update(outcome="completed", acknowledged=True, submission_id=state["submission"], turn_id="smoke-turn", message=os.environ.get("YINZ_SMOKE_FINAL_TEXT", '{"findings":['))
    elif operation == "prompt":
        assert args[args.index("--file")+1] == "-"
        assert args[args.index("--conversation")+1] == conversation
        assert "--wait" in args
        # Contract 3: the prompt binds a manifest of this task's private,
        # read-only assignment files; dispatch on the target's role.
        manifest = json.loads(stdin.split("Assignment manifest (", 1)[1].split(":\\n", 1)[1].split("\\n\\n", 1)[0])
        files = manifest["files"]
        def read(key):
            return json.loads(pathlib.Path(files[key]["path"]).read_text())
        target = read("target")
        template = read("template")
        packet = read("packet")
        assert target == json.loads(stdin.split("Swamp submission target:\\n", 1)[1].split("\\n\\n", 1)[0]), target
        assert template["role"] == target["role"] and "requirements" in packet, template
        if "base" in packet:
            assert "delta" in files and "reviewArchives" not in packet and packet["head"] == template["evidence"]["commit"]
        for entry in files.values():
            assert pathlib.Path(entry["path"]).stat().st_mode & 0o777 == 0o400, entry
        role = target["role"]
        evidence = template["evidence"]
        together = os.environ.get("YINZ_SMOKE_REVIEWS_TOGETHER")
        if together and role in ("review_code", "review_ux"):
            # Each reviewer waits for the other, so a sequential drive fails here.
            (pathlib.Path(together) / role).touch()
            deadline = time.monotonic() + 90
            while len(list(pathlib.Path(together).iterdir())) < 2:
                assert time.monotonic() < deadline, "The other reviewer did not start"
                time.sleep(0.05)
        if "Finish submission of the findings already established" in stdin:
            evidence = state["evidence"]
        elif role == "review_code":
            evidence["steps"] = [{**step, "status":"implemented"} for step in evidence["steps"]]
            evidence["priorFindings"] = [{**entry, "outcome":"verified_fixed", "rationale":"The fixture change resolves this prior finding", "evidence":["marker.txt"]} for entry in evidence["priorFindings"]]
            # The assignment determines both; omitting them exercises the server fill.
            evidence.pop("planVersion")
            evidence.pop("commit")
        elif role == "review_ux":
            block = bool(os.environ.get("YINZ_SMOKE_BLOCK_UX"))
            evidence["assessment"] = {"impact":"no_material_impact","summary":"The marker is internal fixture data; command discovery, output and repeat use are unchanged.","assessedPaths":["marker.txt: internal fixture data and repeat CLI use"],"limitations":["Protocol stub; no real interaction evaluation"]}
            evidence["priorFindings"] = [{**entry, "outcome":"persists" if block else "verified_fixed", "rationale":"Fixture feedback still claims completion before settlement" if block else "The repair marker resolves the fixture feedback", "evidence":["fixture.ts:42" if block else "marker.txt"]} for entry in evidence["priorFindings"]]
            if block:
                finding = {"id":"ux-feedback","severity":"high","description":"Fixture cancellation hides continuing work", "requirement":"Understand progress", "mechanism":"Feedback claims completion before settlement", "affectedPaths":["fixture.ts"], "evidence":["fixture.ts:42"]}
                origin = next((entry["finding"] for entry in evidence["priorFindings"] if entry["finding"]["findingId"] == finding["id"]), None)
                if origin is not None:
                    finding["origin"] = origin
                evidence["findings"] = [finding]
        elif role == "plan_review_fixes":
            evidence = {"summary":"Repair selected UX feedback", "steps":[{"id":"feedback","description":"Add repair marker for feedback", "files":["marker.txt"]}], "testingStrategy":"Check the repair marker", "checks":[{"id":"feedback","command":["grep","-q","repaired feedback","marker.txt"],"covers":["feedback"]}],
                        "findingMappings":[{**mapping, "steps":["feedback"], "checks":["feedback"]} for mapping in evidence["findingMappings"]]}
        elif role == "implement":
            (pathlib.Path(state["cwd"]) / "marker.txt").write_text("smoke marker\\n")
            subprocess.run(["git", "-C", state["cwd"], "add", "marker.txt"], check=True)
            subprocess.run(["git", "-C", state["cwd"], "commit", "-m", "Add fixture marker"], check=True, capture_output=True)
            evidence = {"summary":"Added the fixture marker", "commit":subprocess.check_output(["git", "-C", state["cwd"], "rev-parse", "HEAD"], text=True).strip()}
        elif role == "implement_review_fixes":
            marker = pathlib.Path(state["cwd"]) / "marker.txt"
            marker.write_text(marker.read_text() + "repaired feedback\\n")
            subprocess.run(["git", "-C", state["cwd"], "add", "marker.txt"], check=True)
            subprocess.run(["git", "-C", state["cwd"], "commit", "-m", "Repair fixture feedback"], check=True, capture_output=True)
            # No repair plan: the worker adds its own focused check for the repair.
            evidence = {"summary":"Repaired selected UX feedback", "commit":subprocess.check_output(["git", "-C", state["cwd"], "rev-parse", "HEAD"], text=True).strip(),
                        "checks":[{"id":"feedback","command":["grep","-q","repaired feedback","marker.txt"],"covers":["review_ux/ux-feedback"]}],
                        "responses":[{**response, "status":"addressed", "rationale":"Added the repair marker for the selected feedback", "affectedPaths":["marker.txt"], "evidence":["marker.txt: repaired feedback"], "checkIds":["feedback"]} for response in evidence["responses"]]}
        elif role == "review_plan":
            evidence["revisedPlan"]["steps"][0]["description"] = "Write the smoke marker to marker.txt"
            evidence["checks"] = [{"id":"marker","command":["grep","-q","smoke marker","marker.txt"],"covers":["marker"]}]
            if os.environ.get("YINZ_SMOKE_PLAN_BLOCKER"):
                evidence["findings"] = [{"id":"coverage", "severity":"high", "description":"Cover the missing caller", "requirement":"Marker covers caller", "mechanism":"Caller can miss the marker", "evidence":["marker.txt"]}]
        elif role == "plan":
            assert set(evidence) == {"summary", "constraints", "steps"}
            evidence = {"summary":"The disposable fixture marker exists.", "constraints":["Keep the marker local."], "steps":[{"id":"marker","description":"Create marker.txt"}]}
        else:
            assert role == "triage", role
            evidence = {"classification":"maintenance","summary":"Add a smoke marker; acceptance requires the marker on local main."}
        if os.environ.get("YINZ_SMOKE_NO_SUBMISSION") not in ("1", role):
            submit_env = {**os.environ, "SWAMP_LOCK_TIMEOUT_MS":"3000"}
            # Outside the source tree, as the prompt requires.
            evidence_file = panes_dir.parent / ("evidence-" + target["taskId"] + ".json")
            evidence_file.write_text(json.dumps({"role":role, "evidence":evidence}))
            submitted = subprocess.run([sys.executable, "-I", target["controlDir"] + "/scripts/issue_lifecycle/submit_evidence.py", "--task-dir", manifest["directory"], "--assignment-digest", target["assignmentDigest"], str(evidence_file)], text=True, capture_output=True, env=submit_env, timeout=60)
            assert submitted.returncode == 0, submitted.stderr + submitted.stdout
            receipt = json.loads(submitted.stdout.strip().splitlines()[-1])
            assert receipt["status"] == "accepted" and receipt["taskId"] == target["taskId"] and receipt["assignmentDigest"] == target["assignmentDigest"], receipt
        state.update(submission=args[args.index("--submission")+1], evidence=evidence, evidence_target=target)
        save()
        if os.environ.get("YINZ_SMOKE_DROP_ACK") and role == "plan":
            raise SystemExit("Lost provider response after Swamp accepted the evidence")
        response.update(outcome="completed", acknowledged=True, submission_id=state["submission"], turn_id="smoke-turn", message=os.environ.get("YINZ_SMOKE_FINAL_TEXT", '{"findings":['))
        if os.environ.get("YINZ_SMOKE_TIMEOUT") and role == "plan":
            response.update(outcome="timed_out", message=None)
            response["agents"][0]["agent"]["state"] = "Busy"
            response["agents"][0]["not_ready_reason"] = "unresolved_turn"
    else:
        raise AssertionError("Unexpected Yinz operation: " + operation)
print(json.dumps(response))
''')

    def seed_issue(self):
        # The Cargo stub accepts only the merge gate, so no default baseline check
        # may run; the rebase probe stays on because it is real Git. Committed
        # with the fixture: integrate requires a clean main.
        (self.repo / ".yinz").mkdir()
        (self.repo / ".yinz" / "issue-lifecycle.json").write_text(json.dumps(OPT_OUT_CONFIG))
        self.git(self.repo, "init", "--initial-branch=main")
        self.assertEqual(self.git(self.repo, "rev-parse", "--show-toplevel"), str(self.repo))
        self.assertEqual(self.git(self.repo, "rev-parse", "--absolute-git-dir"), str(self.repo / ".git"))
        self.git(self.repo, "config", "user.name", "Lifecycle Smoke")
        self.git(self.repo, "config", "user.email", "lifecycle@example.invalid")
        # Git can detach automatic maintenance after a commit. The fixture's
        # subreaper correctly refuses commands that leave a child running.
        self.git(self.repo, "config", "maintenance.auto", "false")
        self.git(self.repo, "add", ".")
        self.git(self.repo, "commit", "-m", "smoke fixture")
        self.agenda("workspace", "create", "lifecycle-test", workspace=False)
        self.command(["swamp", "vault", "create", "local_encryption", "default", "--json"])
        self.command(["swamp", "vault", "put", "default", "AGENDA_WORKSPACE", "--json"], stdin="lifecycle-test\n")
        self.git(self.repo, "add", "vaults")
        self.git(self.repo, "commit", "-m", "configure fixture vault")
        category = self.agenda("category", "add", "yinz", "--matching", "false")
        self.category_id = category["category"]["id"]
        captured = self.agenda("item", "add", "Add lifecycle smoke marker", "--note", self.issue_note)
        self.item_id = captured["item"]["id"]
        self.agenda("category", "assign", str(self.category_id), str(self.item_id))

    def stub(self, name, source):
        path = self.bin / name
        path.write_text(f"#!{sys.executable}\n" + source)
        path.chmod(0o755)

    def run_command(self, args, *, cwd=None, stdin=None, timeout=120, validate=lambda: None, env=None):
        result = supervision.run(args, cwd or self.repo, self.env if env is None else env, timeout=timeout, validate=validate,
                                 input_bytes=stdin.encode() if stdin is not None else None)
        return subprocess.CompletedProcess(args, result.returncode,
                                           result.stdout.decode(), result.stderr.decode())

    def command(self, args, *, cwd=None, stdin=None, timeout=120):
        result = self.run_command(args, cwd=cwd, stdin=stdin, timeout=timeout)
        self.assertEqual(result.returncode, 0, f"Command failed: {args}\n{result.stdout}\n{result.stderr}")
        return result.stdout

    def git(self, path, *args):
        return self.command(["git", "-C", str(path), *args]).strip()

    def agenda(self, *args, workspace=True):
        selection = ["--workspace", "lifecycle-test"] if workspace else []
        return json.loads(self.command(["agenda", "--json", *selection, *args]))

    def lifecycle(self, method, inputs=None, cwd=None, flags=(), chain=False):
        """Run one launcher command. Chained commands stop after themselves unless chain=True,
        so each test keeps its explicit step sequence."""
        command = [sys.executable, str(self.repo / "scripts" / "issue-lifecycle"), "--control", str(self.repo), "--item", str(self.item_id), method, *flags]
        if method in CHAINED and not chain:
            command.append("--no-drive")
        if inputs is not None:
            command.extend(["--input-file", "-"])
        return self.command(command, stdin=json.dumps(inputs) if inputs is not None else None, cwd=cwd)

    def agenda_status(self):
        return self.agenda("item", "show", str(self.item_id))["item"]["status"]

    def state(self):
        document = json.loads(self.lifecycle("status"))
        records = document["results"]
        states = [record for record in records if "issue" in record and "phase" in record]
        self.assertEqual(len(states), 1, document)
        return states[0]

    def handoff_state(self, handoff):
        """The lifecycle state a compact handoff names by digest; it must be current."""
        cache = self.__dict__.setdefault("_handoff_states", {})
        if handoff["stateDigest"] not in cache:
            state = self.state()
            self.assertEqual(state_digest(state), handoff["stateDigest"], "handoff is not for the current state")
            self.assertNotIn("state", handoff)
            cache[handoff["stateDigest"]] = state
        return cache[handoff["stateDigest"]]


class InstalledSwampSmokeTest(SwampFixture):
    def test_installed_provider_selection_blocker_belongs_to_invoking_pane(self):
        issue = json.loads(self.lifecycle("start"))["issueName"]
        handoff = json.loads(self.lifecycle("drive"))
        self.assertEqual(handoff["decision"], "blocked")
        self.assertIn("provider", handoff["reason"])
        with patch.dict(os.environ, self.env, clear=True):
            owner = {"session": "smoke", "paneId": "terminal_0"}
            self.assertEqual(current_handoff(self.repo, issue, owner, handoff["id"]), handoff)
            other = {**owner, "paneId": "terminal_1"}
            self.assertIsNone(current_handoff(self.repo, issue, other, handoff["id"]))

    def test_installed_foreground_planning_handoff_and_resume(self):
        self.command(["swamp", "workflow", "validate", "yinz-issue-drive", "--json"])
        worktree = self.root / "origin"
        self.git(self.repo, "worktree", "add", "-b", "origin", str(worktree))
        nested = worktree / "nested"
        nested.mkdir()
        self.lifecycle("start", cwd=nested)
        self.assertEqual(self.agenda_status(), "in-progress")
        self.lifecycle("start")  # A later caller in control cannot replace the origin.
        self.assertEqual(self.state()["workerWorktree"], str(worktree.resolve()))
        self.env["YINZ_SMOKE_TIMEOUT"] = "1"
        handoff = json.loads(self.lifecycle("drive", {"agent": {"session": "smoke", "kind": "claude"}}))
        self.assertEqual(handoff["decision"], "approve_plan", handoff)
        self.assertEqual(self.agenda_status(), "waiting")
        self.assertEqual(handoff["planVersion"], 2)
        self.assertEqual(self.handoff_state(handoff)["planReview"], {"planVersion": 2, "findings": []})
        for label in ("Desired outcome", "Required constraints", "Implementation steps", "Write the smoke marker", "Verification checks", "grep"):
            self.assertIn(label, handoff["presentation"])
        self.assertNotIn("approval", self.state())
        self.assertNotIn("implementation", self.state())
        calls = [json.loads(line) for line in self.yinz_log.read_text().splitlines()]
        self.assertEqual([call["args"][3] for call in calls], ["list-panes", "spawn", "wait", "prompt", "wait", "list-panes", "close-completed"] + ["list-panes", "spawn", "wait", "prompt", "list-panes", "close-completed"])
        spawns = [call["args"] for call in calls if call["args"][3] == "spawn"]
        self.assertTrue(all(args[args.index("--cwd") + 1] == str(worktree.resolve()) for args in spawns))
        prompts = [call for call in calls if call["args"][3] == "prompt"]
        observed = calls[4]["args"]
        submitted = prompts[0]["args"]
        self.assertEqual(observed[observed.index("--submission") + 1], submitted[submitted.index("--submission") + 1])
        resumed = json.loads(self.lifecycle("drive"))
        self.assertEqual(resumed["id"], handoff["id"])
        self.assertEqual(self.agenda_status(), "waiting")
        self.assertEqual(len(self.yinz_log.read_text().splitlines()), len(calls))
        self.lifecycle("approve", {"planVersion": 2, "request": "Approve this disposable fixture plan"})
        self.assertEqual(self.agenda_status(), "in-progress")
        self.assertEqual(len(self.yinz_log.read_text().splitlines()), len(calls))
        # drive adopts the recorded origin and its checked-out branch, then implements there.
        implemented = json.loads(self.lifecycle("drive"))
        self.assertEqual(implemented["decision"], "authorize_merge", implemented)
        adopted = self.state()["implementation"]
        self.assertEqual((adopted["worktree"], adopted["branch"]), (str(worktree.resolve()), "origin"))
        later = [json.loads(line) for line in self.yinz_log.read_text().splitlines()][len(calls):]
        spawns = [call["args"] for call in later if call["args"][3] == "spawn"]
        self.assertEqual(len(spawns), 3)
        self.assertTrue(all(args[args.index("--cwd") + 1] == str(worktree.resolve()) for args in spawns))

    def test_agenda_blockers_and_external_cancellation(self):
        parent = str(self.item_id)
        child = self.agenda("item", "add", "Fix child", "--parent", parent)["item"]["id"]
        prerequisite = self.agenda("item", "add", "Fix prerequisite")["item"]["id"]
        self.agenda("dependency", "add", parent, str(prerequisite))
        self.agenda("item", "status", "cancelled", str(prerequisite))
        with self.assertRaises(AssertionError) as failure:
            self.lifecycle("start")
        self.assertIn(f"prerequisites: #{prerequisite} Fix prerequisite (cancelled)", str(failure.exception))
        self.assertIn(f"children: #{child} Fix child (pending)", str(failure.exception))
        self.assertEqual(self.agenda_status(), "pending")
        self.assertFalse((self.repo / ".worktrees" / f"issue-{parent}").exists())
        self.agenda("dependency", "remove", parent, str(prerequisite))
        self.agenda("item", "status", "cancelled", str(child))
        self.lifecycle("start")
        self.assertEqual(self.agenda_status(), "in-progress")
        self.agenda("item", "status", "cancelled", parent)
        handoff = json.loads(self.lifecycle("drive"))
        self.assertEqual(handoff["decision"], "blocked")
        self.assertEqual(self.agenda_status(), "cancelled")

    def test_installed_start_on_main_creates_canonical_issue_worktree(self):
        # The control checkout is on main, so start creates the canonical issue worktree there.
        started = json.loads(self.lifecycle("start"))
        canonical = self.repo.resolve() / ".worktrees" / f"issue-{self.item_id}"
        self.assertEqual(started["workerWorktree"], str(canonical), started)
        self.assertEqual(started["phase"], "planning")
        self.assertTrue(started["issueName"].endswith(f"-{self.item_id}"))
        self.assertEqual(self.state()["workerWorktree"], str(canonical))
        self.assertEqual(self.git(canonical, "symbolic-ref", "--short", "HEAD"), f"issue-{self.item_id}")
        self.assertEqual(self.git(self.repo, "rev-parse", f"refs/heads/issue-{self.item_id}"),
                         self.git(self.repo, "rev-parse", "refs/heads/main"))
        owners = json.loads((self.repo / ".git" / "yinz-lifecycle" / "worktree-owners.json").read_text())["owners"]
        self.assertEqual([owner["worktree"] for owner in owners if not owner.get("pending")], [str(canonical)])
        # .worktrees/ is ignored, so the control checkout stays clean for later merges.
        self.assertEqual(self.git(self.repo, "status", "--porcelain", "--untracked-files=all"), "")
        # A repeated start from main resumes the same origin without creating anything.
        self.assertEqual(json.loads(self.lifecycle("start")), started)
        self.assertEqual(json.loads(self.lifecycle("start", flags=("--new-worktree",), cwd=canonical)), started)
        self.assertEqual(self.git(self.repo, "worktree", "list", "--porcelain").count("worktree "), 2)

    def test_installed_saved_worker_choice_survives_config_changes_and_resume(self):
        worktree = self.root / "configured-origin"
        self.git(self.repo, "worktree", "add", "-b", "configured-origin", str(worktree))
        config = self.repo / ".yinz" / "issue-lifecycle.json"
        config.parent.mkdir(exist_ok=True)
        config.write_text(json.dumps({**OPT_OUT_CONFIG, "agent": {"kind": "claude", "model": "fixture-model", "effort": "deep"}}))
        self.lifecycle("start", {"agent": {"effort": None}}, cwd=worktree)
        expected = {"kind": "claude", "model": "fixture-model"}
        self.assertEqual(self.state()["workerAgent"], expected)
        config.write_text(json.dumps({**OPT_OUT_CONFIG, "agent": {"kind": "codex", "model": "changed"}}))
        self.lifecycle("start")
        self.assertEqual(self.state()["workerAgent"], expected)
        handoff = json.loads(self.lifecycle("drive", {"agent": {"timeoutSeconds": 42}}))
        self.assertEqual(handoff["decision"], "approve_plan", handoff)
        self.assertEqual(self.handoff_state(handoff)["workerAgent"], expected)
        self.assertNotIn("Saved worker choice:", handoff["presentation"])
        calls = self.yinz_log.read_text()
        spawns = [json.loads(line)["args"] for line in calls.splitlines()
                  if json.loads(line)["args"][3] == "spawn"]
        self.assertEqual(len(spawns), 2)
        for args in spawns:
            self.assertEqual(args[args.index("--model") + 1], "fixture-model")
            self.assertNotIn("--effort", args)
        self.assertEqual(json.loads(self.lifecycle("drive"))["id"], handoff["id"])
        self.assertEqual(self.yinz_log.read_text(), calls)

    def test_installed_plugin_kind_plans_and_unregistered_kind_leaves_nothing(self):
        launcher = [sys.executable, str(self.repo / "scripts/issue-lifecycle"), "--control", str(self.repo),
                    "--item", str(self.item_id), "start", "--input-file", "-"]
        refused = self.run_command(launcher, stdin=json.dumps({"agent": {"kind": "reports-only"}}))
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("not registered with prompt support", refused.stdout + refused.stderr)
        self.assertFalse((self.repo / ".worktrees").exists())
        self.assertFalse((self.repo / ".git/yinz-lifecycle/worktree-owners.json").exists())
        self.lifecycle("start", {"agent": {"kind": "echo-agent", "model": "echo-large"}})
        self.assertEqual(self.state()["workerAgent"], {"kind": "echo-agent", "model": "echo-large"})
        handoff = json.loads(self.lifecycle("drive"))
        self.assertEqual(handoff["decision"], "approve_plan", handoff)
        spawns = [args for args in (json.loads(line)["args"] for line in self.yinz_log.read_text().splitlines())
                  if args[3] == "spawn"]
        self.assertEqual({args[args.index("--kind") + 1] for args in spawns}, {"echo-agent"})
        self.assertEqual({args[args.index("--model") + 1] for args in spawns}, {"echo-large"})

    def start_submission_fixture(self):
        worktree = self.root / "typed-worker"
        self.git(self.repo, "worktree", "add", "-b", "typed-worker", str(worktree))
        self.lifecycle("start", cwd=worktree)
        return worktree

    def test_installed_submission_boundary_and_concurrent_replay(self):
        from concurrent.futures import ThreadPoolExecutor

        self.start_submission_fixture()
        self.env["YINZ_SMOKE_NO_SUBMISSION"] = "1"
        handoff = json.loads(self.lifecycle("drive", {"agent": {"session": "smoke", "kind": "claude"}}))
        self.assertEqual(handoff["decision"], "blocked")
        self.assertIn("submission_required", handoff["reason"])
        worker = json.loads((self.yinz_panes / "17.json").read_text())
        target = worker["evidence_target"]
        command = ["swamp", "behavior", "run", target["behaviorName"], "submit", "--repo-dir", str(self.repo), "--stdin", "--literal-inputs", "--json", "--no-telemetry"]
        envelope = {"taskId": target["taskId"], "assignmentDigest": target["assignmentDigest"], "role": target["role"], "evidence": worker["evidence"]}
        def submit(body):
            return subprocess.run(command, input=body, cwd=self.repo, env=self.env, text=True, capture_output=True, timeout=30)
        for body in ('{"evidence":[', json.dumps({**envelope, "evidence": {"summary": "Missing steps"}})):
            rejected = submit(body)
            self.assertNotEqual(rejected.returncode, 0, rejected.stdout)
        query = ["swamp", "data", "query", f'behavior("{target["behaviorName"]}") && name == "submission"', "--select", "content", "--single", "--json"]
        self.assertEqual(json.loads(self.command(query))["status"], "open")
        # Real independent CLI processes contend on the same Swamp behavior lock.
        with ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(submit, [json.dumps(envelope)] * 2))
        for result in results:
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        original = json.loads(self.command(query))
        self.assertEqual(original["status"], "accepted")
        # Losing an acknowledgement does not require another provider prompt.
        replay = submit(json.dumps(envelope))
        self.assertEqual(replay.returncode, 0, replay.stderr + replay.stdout)
        self.assertEqual(json.loads(self.command(query)), original)
        conflict = submit(json.dumps({**envelope, "evidence": {**worker["evidence"], "summary": "Different findings"}}))
        self.assertNotEqual(conflict.returncode, 0)
        self.assertIn("Submission conflict", conflict.stderr + conflict.stdout)
        self.lifecycle("resume-agent")
        self.assertEqual(self.state()["phase"], "planning")
        calls = [json.loads(line) for line in self.yinz_log.read_text().splitlines()]
        self.assertEqual(sum(call["args"][3] == "prompt" for call in calls), 1)
        self.assertEqual(sum(call["args"][3] == "spawn" for call in calls), 1)

    def test_installed_submission_only_continuation_uses_retained_worker(self):
        self.start_submission_fixture()
        self.env["YINZ_SMOKE_NO_SUBMISSION"] = "1"
        handoff = json.loads(self.lifecycle("drive", {"agent": {"session": "smoke", "kind": "claude"}}))
        self.assertEqual(handoff["decision"], "blocked")
        task_id = handoff["assignmentRef"]["id"]
        del self.env["YINZ_SMOKE_NO_SUBMISSION"]
        self.lifecycle("continue-agent", {"taskId": task_id, "request": "Submit the findings already established, without repeating the investigation"})
        self.assertEqual(self.state()["phase"], "planning")
        completed = json.loads(self.lifecycle("drive"))
        self.assertEqual(completed["decision"], "approve_plan")
        calls = [json.loads(line) for line in self.yinz_log.read_text().splitlines()]
        prompts = [call for call in calls if call["args"][3] == "prompt"]
        self.assertEqual(len(prompts), 3)
        self.assertEqual(sum(call["args"][3] == "spawn" for call in calls), 2)
        self.assertIn("Finish submission of the findings already established", prompts[1]["stdin"])
        self.assertNotIn("Investigate the issue against source", prompts[1]["stdin"])
        self.assertEqual(prompts[0]["args"][4], prompts[1]["args"][4])
        self.assertNotEqual(prompts[0]["args"][prompts[0]["args"].index("--submission") + 1], prompts[1]["args"][prompts[1]["args"].index("--submission") + 1])

    def test_installed_accepted_evidence_survives_lost_provider_response(self):
        self.start_submission_fixture()
        self.env["YINZ_SMOKE_DROP_ACK"] = "1"
        # The lost acknowledgement is a recorded transport error after submission, so drive
        # re-observes the original task once and continues without resending or respawning.
        recovered = json.loads(self.lifecycle("drive", {"agent": {"session": "smoke", "kind": "claude"}}))
        self.assertEqual(recovered["decision"], "approve_plan")
        records = json.loads(self.lifecycle("status"))["results"]
        self.assertTrue(any(record.get("status") == "accepted" and "receipt" in record for record in records))
        calls = [json.loads(line) for line in self.yinz_log.read_text().splitlines()]
        self.assertEqual(sum(call["args"][3] == "prompt" for call in calls), 2)
        self.assertEqual(sum(call["args"][3] == "spawn" for call in calls), 2)
        log = self.yinz_log.read_text()
        self.assertEqual(json.loads(self.lifecycle("drive"))["id"], recovered["id"])
        self.assertEqual(self.yinz_log.read_text(), log)

    def test_installed_correctness_pass_stops_with_unresolved_findings(self):
        worktree = self.root / "revision"
        self.git(self.repo, "worktree", "add", "-b", "revision", str(worktree))
        self.lifecycle("start", cwd=worktree)
        self.env["YINZ_SMOKE_PLAN_BLOCKER"] = "1"
        handoff = json.loads(self.lifecycle("drive", {"agent": {"session": "smoke", "kind": "claude"}}))
        self.assertEqual(handoff["decision"], "approve_plan", handoff)
        self.assertEqual(handoff["planVersion"], 2)
        self.assertIn("Cover the missing caller", handoff["presentation"])
        self.assertIn("adjudicate-plan", handoff["presentation"])
        calls = self.yinz_log.read_text()
        self.assertEqual(json.loads(self.lifecycle("drive"))["id"], handoff["id"])
        self.assertEqual(self.yinz_log.read_text(), calls)
        self.lifecycle("adjudicate-plan", {
            "handoffId": handoff["id"],
            "dispositions": [{"findingId": "coverage", "disposition": "rejected",
                              "rationale": "The marker is the entire caller contract",
                              "evidence": ["marker.txt and the smoke fixture acceptance requirement"]}],
        })
        reviewed = json.loads(self.lifecycle("drive"))
        self.assertEqual(reviewed["decision"], "approve_plan")
        self.assertEqual(reviewed["planVersion"], 2)
        self.assertNotIn("approval", self.state())
        self.assertNotIn("implementation", self.state())
        self.assertEqual(sum(json.loads(line)["args"][3] == "prompt" for line in calls.splitlines()), 2)
        self.assertEqual(self.yinz_log.read_text(), calls)
        self.assertNotIn("Cover the missing caller", reviewed["presentation"])
        self.assertEqual(self.handoff_state(reviewed)["planReview"]["findings"][0]["severity"], "high")
        self.lifecycle("approve", {"handoffId": reviewed["id"], "request": "Implement the reviewed fixture plan"})
        implemented = json.loads(self.lifecycle("drive"))
        self.assertEqual(implemented["decision"], "authorize_merge", implemented)

    def closeout_fixture(self, agenda_open=False):
        worktree = self.dispatch_completion_fixture(replay=False, agenda_open=agenda_open)
        # Record actual Git effects in this disposable fixture, keeping the real Git checks.
        real_git = __import__("shutil").which("git")
        self.stub("git", f'''import json, os, pathlib, subprocess, sys
args = sys.argv[1:]
remove = "worktree" in args and "remove" in args
branch = "update-ref" in args and "-d" in args
if branch and os.environ.get("YINZ_SMOKE_CLOSEOUT_FAIL_BRANCH"):
    raise SystemExit("Injected branch failure")
result = subprocess.run([{real_git!r}, *args])
if result.returncode == 0 and (remove or branch):
    with pathlib.Path(os.environ["YINZ_SMOKE_CLOSEOUT_EVENTS"]).open("a") as log:
        log.write(json.dumps({{"effect":"worktree" if remove else "branch"}}) + "\\n")
raise SystemExit(result.returncode)
''')
        if not agenda_open:
            handoff = json.loads(self.lifecycle("drive"))
            self.assertEqual(handoff["decision"], "complete", handoff)
        self.assertTrue(worktree.exists())
        self.env["YINZ_PANE_REF"] = "abcdef012345"
        return worktree

    def closeout_events(self):
        path = Path(self.env["YINZ_SMOKE_CLOSEOUT_EVENTS"])
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def test_installed_closeout_accept_orders_git_before_pane_while_agenda_open(self):
        worktree = self.closeout_fixture(agenda_open=True)
        self.lifecycle("closeout")
        self.assertFalse(worktree.exists())
        self.assertEqual(self.git(self.repo, "branch", "--list", "smoke-issue"), "")
        self.assertEqual([e["effect"] for e in self.closeout_events()], ["worktree", "branch", "pane"])
        saved = self.state()
        self.assertEqual((saved["phase"], saved["closeout"]["pane"]), ("merged", "closed"))
        self.assertFalse(self.agenda("item", "show", str(self.item_id))["item"]["completed"])
        self.assertEqual(json.loads(self.lifecycle("drive"))["decision"], "complete")
        self.assertTrue(self.agenda("item", "show", str(self.item_id))["item"]["completed"])
        self.lifecycle("start")
        self.lifecycle("summarize", {"outcomeMet":True, "summary":"Replay"})
        self.lifecycle("resume-closeout")
        self.assertEqual(len(self.closeout_events()), 3)
        self.assertTrue((self.repo / "marker.txt").is_file())

    def test_installed_closeout_decline_preserves_all_resources_and_is_not_reoffered(self):
        worktree = self.closeout_fixture()
        self.lifecycle("closeout", {"decision":"decline", "request":"Keep the fixture resources"})
        self.assertTrue(worktree.exists())
        self.assertNotEqual(self.git(self.repo, "branch", "--list", "smoke-issue"), "")
        self.assertEqual(json.loads(self.lifecycle("drive"))["decision"], "complete")
        self.assertEqual(self.closeout_events(), [])

    def test_installed_closeout_git_failure_keeps_pane_and_resumes_partial_removal(self):
        worktree = self.closeout_fixture()
        self.env["YINZ_SMOKE_CLOSEOUT_FAIL_BRANCH"] = "1"
        result = subprocess.run([sys.executable, str(self.repo / "scripts/issue-lifecycle"), "--item", str(self.item_id),
                                 "closeout", "--decision", "accept", "--request", "cleanup"],
                                cwd=self.repo, env=self.env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(worktree.exists())
        self.assertEqual([e["effect"] for e in self.closeout_events()], ["worktree"])
        self.assertEqual(self.state()["closeout"]["failure"]["stage"], "git")
        self.assertEqual(self.state()["closeout"]["gitResult"]["worktree"], "removed")
        self.assertEqual(self.state()["closeout"]["gitResult"]["branch"], "deleting")
        self.env["YINZ_PANE_REF"] = "aaaaaa222222"
        self.env.pop("YINZ_SMOKE_CLOSEOUT_FAIL_BRANCH")
        self.lifecycle("resume-closeout")
        self.assertEqual([e["effect"] for e in self.closeout_events()], ["worktree", "branch", "pane"])

    def test_installed_dispatch_agents_rebase_ci_merge_and_agenda_completion(self):
        self.dispatch_completion_fixture()

    def dispatch_completion_fixture(self, replay=True, agenda_open=False):
        self.command(["swamp", "workflow", "validate", "yinz-issue-start", "--json"])
        # A direct workflow call cannot bypass the configured vault workspace.
        rejected = subprocess.run(
            ["swamp", "workflow", "run", "yinz-issue-start", "--stdin"],
            input=json.dumps({"workspace": "other", "itemId": self.item_id,
                              "issueName": f"issue-other-{self.item_id}", "workerWorktree": str(self.repo)}),
            cwd=self.repo, env=self.env, text=True, capture_output=True, timeout=30,
        )
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("Vault Agenda workspace does not match", rejected.stdout + rejected.stderr)
        worktree = self.root / "issue-worktree"
        self.git(self.repo, "worktree", "add", "-b", "smoke-issue", str(worktree))
        self.lifecycle("start", cwd=worktree)
        self.assertEqual(self.state()["phase"], "planning")
        self.lifecycle("agent", {"role": "triage", "session": "smoke", "kind": "claude"})
        state = self.state()
        self.assertEqual(state["phase"], "classified")
        self.assertEqual(state["classification"]["classification"], "maintenance")
        calls = [json.loads(line) for line in self.yinz_log.read_text().splitlines()]
        self.assertEqual([call["args"][3] for call in calls], ["list-panes", "spawn", "wait", "prompt", "list-panes", "close-completed"])
        self.assertIn("Submit evidence with this task's helper before ending this task", next(call["stdin"] for call in calls if call["args"][3] == "prompt"))
        # The helper's private assignment files outlive the closed worker pane.
        task = next(record for record in json.loads(self.lifecycle("status"))["results"] if "behaviorName" in record)
        assignment = self.repo / ".git" / "yinz-lifecycle" / "assignments" / task["id"]
        self.assertEqual(Path(task["assignmentFiles"]["directory"]), assignment.resolve())
        self.assertEqual(assignment.stat().st_mode & 0o777, 0o700)
        for entry in task["assignmentFiles"]["files"].values():
            self.assertEqual(Path(entry["path"]).stat().st_mode & 0o777, 0o400, entry)
        status = subprocess.run([sys.executable, "-I", str(self.repo / "scripts" / "issue_lifecycle" / "submit_evidence.py"),
                                 "--task-dir", str(assignment), "--assignment-digest", task["submission"]["assignmentDigest"], "--status"],
                                cwd=self.repo, env=self.env, text=True, capture_output=True, timeout=60)
        self.assertEqual(status.returncode, 0, status.stderr + status.stdout)
        self.assertEqual(json.loads(status.stdout)["status"], "accepted")
        records = json.loads(self.lifecycle("status"))["results"]
        task = next(record for record in records if "behaviorName" in record)
        restart = {"taskId": task["id"], "role": "triage", "session": "smoke",
                   "kind": "claude", "request": "Restart triage in the disposable fixture"}
        self.env["YINZ_SMOKE_CONTROL_TAB"] = "8"
        self.lifecycle("restart-agent", restart)
        self.lifecycle("restart-agent", restart)
        self.lifecycle("resume-rollback")
        calls = [json.loads(line) for line in self.yinz_log.read_text().splitlines()]
        self.assertEqual([call["args"][3] for call in calls], ["list-panes", "spawn", "wait", "prompt", "list-panes", "close-completed"] * 2)
        self.lifecycle("plan", {
            "summary": "Add the disposable fixture's marker.",
            "steps": [{"id": "marker", "description": "Create marker.txt", "files": ["marker.txt"]}],
            "testingStrategy": "Exercise the merge protocol using an explicit Cargo stub; this is not Rust verification.",
            "checks": [{"id": "marker", "command": ["grep", "-c", "smoke marker", "marker.txt"], "covers": ["marker"]}],
        })
        self.lifecycle("review-plan", {"planVersion": 1, "findings": []})
        self.lifecycle("approve", {"planVersion": 1, "request": "Approve the disposable smoke fixture plan."})
        self.lifecycle("implement", {"worktree": str(worktree), "branch": "smoke-issue"})
        (worktree / "marker.txt").write_text("smoke marker\n")
        self.git(worktree, "add", "marker.txt")
        self.git(worktree, "commit", "-m", "add smoke marker")
        original = self.git(worktree, "rev-parse", "HEAD")
        # Move local main after development so the merge workflow must rebase.
        # The same commit adds a baseline check; verification reads it live.
        (self.repo / "base-change.txt").write_text("main advanced\n")
        (self.repo / ".yinz" / "issue-lifecycle.json").write_text(json.dumps({"verification": {"baselineChecks": [
            {"id": "fixture-baseline", "command": ["grep", "-q", "smoke marker", "marker.txt"]}]}}))
        self.git(self.repo, "add", "base-change.txt", ".yinz/issue-lifecycle.json")
        self.git(self.repo, "commit", "-m", "advance main before merge")
        base = self.git(self.repo, "rev-parse", "HEAD")
        self.lifecycle("review-code", {
            "planVersion": 1, "commit": original,
            "steps": [{"id": "marker", "status": "implemented"}], "findings": [],
            "preliminaryChecks": [{"command": "inspect fixture marker", "result": "passed", "summary": "marker.txt contains the expected fixture text."}],
        })
        self.record_ux(original)
        self.assertEqual(self.git(self.repo, "status", "--short"), "")
        ready = {"commit": original, "mergeRequest": "Merge the disposable smoke fixture locally."}
        launcher = [sys.executable, str(self.repo / "scripts" / "issue-lifecycle"), "--control", str(self.repo), "--item", str(self.item_id)]
        refused = self.run_command([*launcher, "ready", "--input-file", "-"], stdin=json.dumps(ready))
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("Run verify for the reviewed commit", refused.stdout + refused.stderr)
        verification = json.loads(self.lifecycle("verify"))
        self.assertEqual(verification["status"], "passed")
        self.assertEqual(verification["commit"], original)
        self.assertEqual(self.state()["verification"], verification)
        [check] = verification["checks"]
        self.assertEqual((check["id"], check["exitCode"]), ("marker", 0))
        name = f"issue-lifecycle-test-{self.item_id}"
        log = json.loads(self.command(["swamp", "data", "query", f"modelName == {json.dumps(name)} && name == {json.dumps(check['log'])}", "--select", "content", "--json"]))
        self.assertEqual(len(log["results"]), 1)
        self.assertIn("$ grep -c 'smoke marker' marker.txt\n1\nexit 0 after", log["results"][0])
        # The rebase probe compared against the advanced local main, then the baseline check ran.
        self.assertEqual(verification["rebaseProbe"], {"main": base, "status": "clean"})
        [baseline] = verification["baseline"]
        self.assertEqual((baseline["id"], baseline["status"], baseline["exitCode"]), ("fixture-baseline", "passed", 0))
        self.assertEqual(baseline["log"], f"baseline-log-{verification['id']}-fixture-baseline")
        baseline_log = json.loads(self.command(["swamp", "data", "query", f"modelName == {json.dumps(name)} && name == {json.dumps(baseline['log'])}", "--select", "content", "--json"]))
        self.assertEqual(len(baseline_log["results"]), 1)
        self.assertIn("$ grep -q 'smoke marker' marker.txt\nexit 0 after", baseline_log["results"][0])
        self.lifecycle("ready", ready)
        self.lifecycle("merge")
        merged = self.state()
        self.assertEqual(merged["phase"], "merged")
        self.assertEqual(merged["receipt"]["ciStatus"], "passed")
        self.assertEqual(merged["receipt"]["baseCommit"], base)
        self.assertNotEqual(merged["receipt"]["rebasedCommit"], original)
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), merged["receipt"]["mergedCommit"])
        cargo = [json.loads(line) for line in self.cargo_log.read_text().splitlines()]
        self.assertEqual(len(cargo), 1)
        self.assertEqual(cargo[0]["args"], ["x", "ci", "check"])
        self.assertEqual(cargo[0]["head"], merged["receipt"]["mergedCommit"])
        self.assertEqual((self.repo / "marker.txt").read_text(), "smoke marker\n")
        self.assertFalse(self.agenda("item", "show", str(self.item_id))["item"]["completed"])
        if agenda_open:
            return worktree
        self.lifecycle("summarize", {"outcomeMet": True, "summary": "The disposable marker reached local main; dispatch and Cargo/Yinz stub protocols passed."})
        self.assertEqual(self.state()["phase"], "done")
        # The restarted triage task is completed and cleaned up: no recovery applies.
        self.assertEqual(json.loads(self.lifecycle("status"))["taskRecovery"]["kind"], "none")
        self.assertTrue(self.agenda("item", "show", str(self.item_id))["item"]["completed"])
        receipt = self.state()["receipt"]
        if not replay:
            self.assertNotIn("closeout", self.state())
            return worktree
        self.lifecycle("rollback", {"step": "summarize", "request": "Repeat close-out in the fixture"})
        self.assertEqual(self.state()["phase"], "merged")
        self.assertEqual(self.state()["receipt"], receipt)
        self.assertEqual(self.agenda_status(), "waiting")
        self.lifecycle("merge")
        self.assertEqual(len(self.cargo_log.read_text().splitlines()), 1)
        self.lifecycle("summarize", {"outcomeMet": True, "summary": "Close-out replay verified."})
        self.lifecycle("rollback", {"step": "plan", "request": "Replan the fixture after completion"})
        self.assertEqual(self.state()["phase"], "planning")
        self.assertEqual(self.state()["planVersion"], 1)
        self.assertNotIn("plan", self.state())
        self.assertEqual(self.agenda_status(), "in-progress")
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), receipt["mergedCommit"])
        self.assertEqual(self.git(self.repo, "status", "--short"), "")

    def test_installed_review_sequence_and_resume(self):
        worktree = self.root / "review-worktree"
        self.git(self.repo, "worktree", "add", "-b", "review-issue", str(worktree))
        self.lifecycle("start", cwd=worktree)
        handoff = json.loads(self.lifecycle("drive", {"agent": {"session": "smoke", "kind": "claude"}}))
        self.assertEqual(handoff["decision"], "approve_plan", handoff)
        self.lifecycle("approve", {"planVersion": 2, "request": "Implement fixture"})
        self.lifecycle("implement", {"worktree": str(worktree), "branch": "review-issue"})
        (worktree / "marker.txt").write_text("smoke marker\n")
        self.git(worktree, "add", "marker.txt")
        self.git(worktree, "commit", "-m", "fixture marker")
        commit = self.git(worktree, "rev-parse", "HEAD")
        self.lifecycle("review-code", {"planVersion": 2, "commit": commit,
                                      "steps": [{"id": "marker", "status": "implemented"}], "findings": []})
        # Technical approval alone cannot run a check or authorize merging.
        launcher = [sys.executable, str(self.repo / "scripts" / "issue-lifecycle"), "--control", str(self.repo), "--item", str(self.item_id)]
        refused = subprocess.run([*launcher, "verify"], cwd=self.repo, env=self.env, text=True, capture_output=True, timeout=120)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("Current UX review", refused.stdout + refused.stderr)
        self.assertNotIn("verification", self.state())
        self.env["YINZ_SMOKE_BLOCK_UX"] = "1"
        blocked = json.loads(self.lifecycle("drive"))
        self.assertEqual(blocked["decision"], "address_review_findings")
        self.assertIn("ux-feedback", blocked["presentation"])
        self.assertNotIn("verification", self.state())
        selection = {"id": blocked["id"], "reviewFingerprint": blocked["codeReviewFingerprint"],
                     "request": "Accept this UX risk", "repair": [], "ignore": [{"role":"review_ux", "findingId":"ux-feedback"}]}
        # The public controller rejects stale selections before recording them.
        stale = subprocess.run([*launcher, "decide-review", "--input-file", "-"], input=json.dumps({**selection, "id":"00000000-0000-4000-8000-000000000000"}),
                               cwd=self.repo, env=self.env, text=True, capture_output=True, timeout=120)
        self.assertNotEqual(stale.returncode, 0)
        self.assertIn("stale", stale.stdout + stale.stderr)
        self.lifecycle("decide-review", selection)
        accepted = json.loads(self.lifecycle("drive"))
        self.assertEqual(accepted["decision"], "authorize_merge")
        self.assertNotIn("resolution", self.handoff_state(accepted)["uxReview"]["findings"][0])
        # A new review invalidates acceptance and can be selected for repair.
        self.lifecycle("rollback", {"step": "review_code", "request": "Repeat both fixture reviews and repair UX"})
        findings = json.loads(self.lifecycle("drive"))
        self.assertEqual(findings["decision"], "address_review_findings")
        # The selection goes straight to the repair worker: no plan or approval.
        self.lifecycle("decide-review", {"id":findings["id"], "reviewFingerprint":findings["codeReviewFingerprint"],
                                        "request":"Repair the feedback", "repair":[{"role":"review_ux","findingId":"ux-feedback"}], "ignore":[]})
        del self.env["YINZ_SMOKE_BLOCK_UX"]
        clean = json.loads(self.lifecycle("drive"))
        self.assertNotEqual(clean["commit"], commit)
        self.assertEqual(len(self.handoff_state(clean)["verification"]["checks"]), 2)
        self.assertEqual(self.handoff_state(clean)["reviewDecisions"][-1]["result"]["commit"], clean["commit"])
        self.assertNotIn("plan", self.handoff_state(clean)["reviewDecisions"][-1])
        # Both re-reviews cover only the repair diff from the reviewed commit.
        for review in ("codeReview", "uxReview"):
            self.assertEqual(self.handoff_state(clean)[review]["scope"]["kind"], "delta", review)
            self.assertEqual(self.handoff_state(clean)[review]["scope"]["base"], commit, review)
            self.assertEqual(self.handoff_state(clean)[review]["scope"]["paths"], ["marker.txt"], review)
        self.assertEqual(clean["decision"], "authorize_merge")
        self.assertEqual(self.handoff_state(clean)["uxReview"]["assessment"]["impact"], "no_material_impact")
        self.assertEqual(self.handoff_state(clean)["verification"]["status"], "passed")
        for label in ("Code review findings", "UX review findings", "UX assessment", "UX limitations"):
            self.assertIn(label, clean["presentation"])
        def roles():
            calls = [json.loads(line) for line in self.yinz_log.read_text().splitlines()]
            return [json.loads(call["stdin"].split("Swamp submission target:\n", 1)[1].split("\n\n", 1)[0])["role"]
                    for call in calls if call["args"][3] == "prompt"]
        both = ["review_code", "review_ux"]
        dispatched = roles()
        # Reviewers of one commit start together, in no particular order.
        self.assertEqual([*dispatched[:3], sorted(dispatched[3:5]), dispatched[5], sorted(dispatched[6:])],
                         ["plan", "review_plan", "review_ux", both, "implement_review_fixes", both])
        replay = json.loads(self.lifecycle("drive"))
        self.assertEqual(replay["id"], clean["id"])
        self.assertEqual(roles(), dispatched)
        # Repeat from technical review: neither reviewer finishes until both run.
        self.lifecycle("rollback", {"step": "review_code", "request": "Repeat both fixture reviews"})
        together = self.root / "reviews-together"
        together.mkdir()
        self.env["YINZ_SMOKE_REVIEWS_TOGETHER"] = str(together)
        self.env["YINZ_SMOKE_NO_SUBMISSION"] = "review_code"
        blocked = json.loads(self.lifecycle("drive"))
        del self.env["YINZ_SMOKE_REVIEWS_TOGETHER"]
        del self.env["YINZ_SMOKE_NO_SUBMISSION"]
        # The technical review needs recovery. Accepted UX evidence waits for it.
        self.assertEqual(blocked["decision"], "blocked", blocked)
        self.assertEqual(blocked["assignmentRef"]["role"], "review_code")
        beside = json.loads(self.lifecycle("status"))["parallelReview"]
        self.assertEqual((beside["taskId"], beside["role"]), (blocked["parallelRef"]["id"], "review_ux"))
        self.assertEqual(beside["submission"]["status"], "accepted")
        self.assertEqual([entry["code"] for entry in beside["diagnostics"]], ["completion_unreconciled"])
        self.lifecycle("continue-agent", {"taskId": blocked["assignmentRef"]["id"], "request": "Submit your findings"})
        again = json.loads(self.lifecycle("drive"))
        self.assertEqual(again["decision"], "authorize_merge", again)
        self.assertEqual(sorted(path.name for path in together.iterdir()), both)
        # Continuing prompts the technical reviewer again; the UX review is only imported.
        self.assertEqual(sorted(roles()[len(dispatched):]), ["review_code", *both])
        self.assertNotIn("parallelReview", json.loads(self.lifecycle("status")))
        # A rollback asks for a full re-audit, not a delta.
        self.assertEqual(self.handoff_state(again)["codeReview"]["scope"], {"kind": "full"})
        # The standing auto-repair instruction passes the workflow's input schema.
        def driver():
            document = json.loads(self.lifecycle("status"))
            return next((r for r in document["results"] if "autoRepair" in r or "agent" in r and "assignmentId" in r), {})
        auto = json.loads(self.lifecycle("drive", flags=("--auto-repair", "--request", "Repair every blocking finding")))
        self.assertEqual(auto["id"], again["id"])
        self.assertEqual(driver().get("autoRepair", {}).get("request"), "Repair every blocking finding")
        self.lifecycle("drive", flags=("--no-auto-repair",))
        withdrawn = driver()
        self.assertIn("assignmentId", withdrawn)
        self.assertNotIn("autoRepair", withdrawn)

    def record_ux(self, commit):
        self.lifecycle("review-ux", {
            "planVersion": 1, "commit": commit, "findings": [],
            "assessment": {"impact": "no_material_impact", "summary": "Internal fixture marker does not change command interaction or output.",
                           "assessedPaths": ["marker.txt: internal data and repeated CLI checks"], "limitations": ["Protocol fixture"]},
        })

    def reviewed_and_ready(self, worktree, request):
        commit = self.git(worktree, "rev-parse", "HEAD")
        self.lifecycle("review-code", {
            "planVersion": 1, "commit": commit,
            "steps": [{"id": "marker", "status": "implemented"}], "findings": [],
        })
        self.record_ux(commit)
        self.assertEqual(json.loads(self.lifecycle("verify"))["status"], "passed")
        self.lifecycle("ready", {"commit": commit, "mergeRequest": request})
        return commit

    def direct_through_reviews(self, name, findings=(), *, command=None, focused_request=None, marker="marker.txt"):
        """Record triage through both reviews directly, without worker launches."""
        worktree = self.root / f"{name}-worktree"
        self.git(self.repo, "worktree", "add", "-b", f"{name}-issue", str(worktree))
        self.lifecycle("start", cwd=worktree)
        self.lifecycle("triage", {"classification": "maintenance", "summary": "Add the smoke marker."})
        self.lifecycle("plan", {
            "summary": "Add the disposable fixture's marker.",
            "steps": [{"id": "marker", "description": f"Create {marker}", "files": [marker]}],
            "testingStrategy": "Exercise launcher chaining with an explicit Cargo stub.",
            "checks": [{"id": "marker", "command": command or ["grep", "-c", "smoke marker", marker], "covers": ["marker"]}],
        })
        self.lifecycle("review-plan", {"planVersion": 1, "findings": []})
        if focused_request:
            handoff = json.loads(self.lifecycle("drive"))
            self.assertEqual(handoff["decision"], "approve_plan")
            self.lifecycle("approve", {"focusedChecks": True},
                           flags=("--handoff", handoff["id"], "--request", focused_request))
        else:
            self.lifecycle("approve", {"planVersion": 1, "request": "Approve the disposable smoke fixture plan."})
        self.lifecycle("implement", {"worktree": str(worktree), "branch": f"{name}-issue"})
        (worktree / marker).write_text("smoke marker\n")
        self.git(worktree, "add", ".")
        self.git(worktree, "commit", "-m", "add smoke marker")
        commit = self.git(worktree, "rev-parse", "HEAD")
        self.lifecycle("review-code", {
            "planVersion": 1, "commit": commit,
            "steps": [{"id": "marker", "status": "implemented"}], "findings": list(findings),
        })
        self.record_ux(commit)
        return worktree, commit

    def scoped_fixture(self, *, verify="verify", fail_after_rebase=False, instrument=None, followups=()):
        self.waiver = "Use the disposable fixture's scoped checks in place of full merge CI."
        self.adapter = self.repo / "scripts/issue_lifecycle/legacy_merge_bootstrap.py"
        self.bundle = self.root / "bootstrap-bundle"
        self.manifest = self.bundle / "manifest.json"
        seen = self.root / "checked-heads"
        script = self.repo / "record_check.py"
        script.write_text(
            'import os, pathlib, subprocess\n'
            "assert not any(k.startswith(('SWAMP_', 'AGENDA_', 'YINZ_LEGACY_BOOTSTRAP_')) for k in os.environ)\n"
            "assert os.environ['GIT_NO_REPLACE_OBJECTS'] == '1'\n"
            "head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True)\n"
            f"with open({str(seen)!r}, 'a') as out: out.write(head)\n"
            + ("assert not pathlib.Path('advanced.txt').exists()\n" if fail_after_rebase else "")
        )
        baseline = self.root / "baseline-ran"
        (self.repo / ".yinz/issue-lifecycle.json").write_text(json.dumps({"verification": {"baselineChecks": [
            {"id": "observe-baseline", "command": ["touch", str(baseline)]},
        ]}}))
        if instrument:
            instrument()
        self.git(self.repo, "add", ".")
        self.git(self.repo, "commit", "-m", "set scoped fixture checks and instrumentation")
        worktree, commit = self.direct_through_reviews(
            "scoped", findings=followups, command=["python3.12", "-B", "record_check.py"],
        )
        self.command([sys.executable, "-I", "-B", str(self.adapter), "pin", "--control", str(self.repo),
                      "--bundle", str(self.bundle), "--source", commit, "--workspace", "lifecycle-test",
                      "--item", str(self.item_id), "--waiver", self.waiver])
        self.addCleanup(self.release_bundle)
        (self.repo / "advanced.txt").write_text("independent main content")
        candidate_sources = (
            "scripts/issue-lifecycle", "scripts/issue_lifecycle/git_ops.py",
            "workflows/workflow-yinz-issue-merge.yaml", "extensions/behaviors/issue_lifecycle.ts",
        )
        for relative in candidate_sources:
            path = self.repo / relative
            path.write_text(path.read_text() + "\n" + ("#" if path.suffix != ".ts" else "//")
                            + " Unrelated candidate source update.\n")
        self.git(self.repo, "add", "advanced.txt", *candidate_sources)
        self.git(self.repo, "commit", "-m", "advance fixture main")
        base = self.git(self.repo, "rev-parse", "HEAD")
        if verify is None:
            return worktree, base, commit, seen
        if verify == "drive":
            self.assertEqual(json.loads(self.scoped_command("drive", "--no-merge"))["decision"], "authorize_merge")
        else:
            self.assertEqual(json.loads(self.scoped_command("verify"))["status"], "passed")
        scoped = self.state()["verification"]["bootstrap"]
        self.assertEqual(scoped["omittedBaseline"], ["observe-baseline"])
        self.assertFalse(baseline.exists())
        self.assertEqual(seen.read_text().splitlines(), [commit])
        self.scoped_command("ready", "--no-merge", "--no-drive", "--input-file", "-",
                            stdin=json.dumps({"commit": commit, "mergeRequest": "Authorize disposable local landing."}))
        return worktree, base, commit, seen

    def release_bundle(self):
        if self.bundle.is_dir():
            for directory, _, _ in os.walk(self.bundle):
                Path(directory).chmod(0o700)

    def scoped_argv(self, action, *flags):
        pinned = self.bundle / "scripts/issue_lifecycle/legacy_merge_bootstrap.py"
        return [sys.executable, "-I", "-B", str(pinned), "dispatch", str(self.manifest),
                "--item", str(self.item_id), action, *flags]

    def scoped_command(self, action, *flags, stdin=None):
        return self.command(self.scoped_argv(action, *flags), stdin=stdin)

    def assert_scoped_drive_blocked(self, result, reason):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        handoff = json.loads(result.stdout)
        self.assertEqual(handoff["decision"], "blocked", handoff)
        self.assertIn(reason, handoff["reason"])
        self.assertNotEqual(self.agenda_status(), "done")

    def scoped_merge(self, respond="accept", *, expected=True):
        def checkpoint():
            for path in (self.repo / ".git/yinz-lifecycle/bootstrap").glob("*/inspection.json"):
                response = path.with_name("inspection-response.json")
                if not response.exists() and respond != "none":
                    inspection = json.loads(path.read_text())
                    if respond == "stale":
                        bootstrap.publish(response, {**inspection, "nonce": str(uuid.uuid4())}, new=True)
                    else:
                        bootstrap.acknowledge(path, inspection["attemptId"], inspection["nonce"],
                                              inspection["rebasedCommit"])

        result = self.run_command(
            self.scoped_argv("merge", "--no-drive", "--skip-ci-request", self.waiver),
            validate=checkpoint,
        )
        self.assertEqual(result.returncode == 0, expected, result.stdout + result.stderr)
        return result

    def records(self):
        [records] = (self.repo / ".git/yinz-lifecycle/bootstrap").iterdir()
        return records

    def test_installed_scoped_bootstrap_checks_pinned_self_merge(self):
        worktree, base, original, seen = self.scoped_fixture(verify="drive")
        primary = self.item_id
        primary_state = self.state()
        self.item_id = self.agenda("item", "add", "Ordinary neighbor issue")["item"]["id"]
        try:
            self.direct_through_reviews("ordinary")
            ordinary_state = self.state()
            env = {**self.env, bootstrap.PIN: str(self.manifest), **bootstrap.swamp_routes(self.bundle)}
            pin = bootstrap.read(self.manifest)
            for kind in ("verify", "drive", "merge"):
                result = self.run_command(
                    ["swamp", "workflow", "run", pin["workflows"][kind]["id"], "--stdin",
                     "--repo-dir", str(self.repo), "--no-telemetry"],
                    env=env, stdin=json.dumps({"issueName": f"issue-lifecycle-test-{self.item_id}"}),
                )
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("Bootstrap issue name mismatch", result.stdout + result.stderr)
            self.assertEqual(self.state(), ordinary_state)
            self.assertFalse((self.root / "baseline-ran").exists())
            self.assertNotEqual(self.agenda_status(), "done")
            self.assertEqual(json.loads(self.lifecycle("verify"))["status"], "passed")
            self.assertTrue((self.root / "baseline-ran").exists())
        finally:
            self.item_id = primary
        self.assertEqual(self.state(), primary_state)
        self.assertNotEqual(self.agenda_status(), "done")
        self.scoped_merge()
        state = self.state()
        candidate = self.git(worktree, "rev-parse", "HEAD")
        self.assertNotEqual(candidate, original)
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), candidate)
        self.assertEqual(seen.read_text().splitlines(), [original, candidate])
        self.assertEqual(state["receipt"]["baseCommit"], base)
        self.assertEqual(state["receipt"]["mergedCommit"], candidate)
        self.assertEqual(state["receipt"]["ciStatus"], "skipped")
        self.assertFalse(self.cargo_log.exists())
        self.assertEqual(json.loads(self.scoped_command("drive", "--no-merge"))["decision"], "complete")
        self.assertEqual(self.agenda_status(), "done")

    def test_installed_scoped_bootstrap_blocks_guard_loss(self):
        worktree, base, _, _ = self.scoped_fixture()
        self.scoped_merge()
        records = self.records()
        receipt = bootstrap.read(records / "receipt.json")
        (records / "receipt.json").unlink()
        shutil.rmtree(records / "journal")
        self.git(self.repo, "reset", "--hard", base)
        blocked = self.run_command(self.scoped_argv("drive", "--no-merge"))
        self.assert_scoped_drive_blocked(blocked, f"Missing receipt for spent bootstrap {receipt['attemptId']}")
        state = self.state()
        self.assertEqual(state["phase"], "merged")
        self.assertEqual(state["receipt"]["attemptId"], receipt["attemptId"])
        self.assertEqual(self.git(worktree, "rev-parse", "HEAD"), receipt["rebasedCommit"])

    def test_installed_scoped_bootstrap_rebased_check_failure_keeps_issue_open(self):
        _, base, _, seen = self.scoped_fixture(fail_after_rebase=True)
        failed = self.scoped_merge(expected=False)
        self.assertIn("scoped-checks", failed.stdout + failed.stderr)
        self.assertEqual(len(seen.read_text().splitlines()), 2)
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
        self.assertEqual(self.state()["phase"], "ready")
        self.assertNotEqual(self.agenda_status(), "done")

    def test_installed_scoped_bootstrap_refuses_missing_or_stale_inspection(self):
        def shorten_checkpoint():
            self.adapter_path_for_fixture("INSPECTION_SECONDS = 900", "INSPECTION_SECONDS = 2")

        _, base, _, _ = self.scoped_fixture(instrument=shorten_checkpoint)
        refused = self.scoped_merge("stale", expected=False)
        self.assertIn("mismatched bootstrap inspection", refused.stdout + refused.stderr)
        self.assertFalse((self.records() / "journal").exists())
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
        self.assertNotEqual(self.agenda_status(), "done")

    def adapter_path_for_fixture(self, old, replacement):
        file = self.repo / "scripts/issue_lifecycle/legacy_merge_bootstrap.py"
        source = file.read_text()
        self.assertIn(old, source)
        file.write_text(source.replace(old, replacement, 1))

    def test_installed_scoped_bootstrap_recovers_final_receipt(self):
        once = self.root / "finalization-lost"

        def interrupt_finalization():
            self.adapter_path_for_fixture(
                "            publish(path, receipt)\n",
                f"            if not Path({str(once)!r}).exists():\n"
                f"                Path({str(once)!r}).touch()\n"
                '                raise git.LifecycleError("fixture interrupted final receipt")\n'
                "            publish(path, receipt)\n",
            )

        worktree, _, _, seen = self.scoped_fixture(instrument=interrupt_finalization)
        self.scoped_merge(expected=False)
        records = self.records()
        attempt = self.state()["attempt"]["id"]
        candidate = self.git(worktree, "rev-parse", "HEAD")
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), candidate)
        self.assertEqual(bootstrap.read(records / "receipt.json")["status"], "verified")
        self.assertNotEqual(self.agenda_status(), "done")
        self.scoped_merge(respond="none")
        self.assertEqual(self.state()["receipt"]["attemptId"], attempt)
        self.assertEqual(self.state()["receipt"]["mergedCommit"], candidate)
        self.assertEqual(len(seen.read_text().splitlines()), 2)

    def test_installed_scoped_bootstrap_revalidates_at_agenda_write(self):
        once = self.root / "agenda-refused"
        followup = self.root / "followup-writer"
        agenda = shutil.which("agenda")
        self.stub("agenda", f'''import os, pathlib, signal, sys
marker = pathlib.Path({str(followup)!r})
args = sys.argv[1:]
if args[3:5] == ["item", "add"] and args[5].startswith("Follow-up from #") and not marker.exists():
    pending = marker.with_suffix(".tmp")
    pending.write_text(str(os.getpid()))
    pending.rename(marker)
    signal.pause()
os.execv({agenda!r}, [{agenda!r}, *args])
''')

        def interrupt_completion():
            self.adapter_path_for_fixture(
                '            publish(file, {**intent, "status": "running"})',
                f"            if not Path({str(once)!r}).exists():\n"
                f"                Path({str(once)!r}).touch()\n"
                '                raise git.LifecycleError("fixture lost guard before Agenda launch")\n'
                '            publish(file, {**intent, "status": "running"})',
            )

        self.scoped_fixture(instrument=interrupt_completion, followups=[
            {"id": "fixture-follow-up", "severity": "low", "description": "Record related work"},
        ])
        self.scoped_merge()
        log = self.records() / "checks/marker.log"
        stashed = self.root / "stashed-check.log"

        def remove_log_during_add():
            if followup.exists() and not stashed.exists():
                log.rename(stashed)

        try:
            result = self.run_command(self.scoped_argv("drive", "--no-merge"), validate=remove_log_during_add)
            self.assert_scoped_drive_blocked(result, f"Bootstrap completion evidence changed in flight: {log}")
            self.assertFalse(Path(f"/proc/{followup.read_text()}").exists())
            self.assertNotIn("Follow-up from #", self.command(
                ["agenda", "--workspace", "lifecycle-test", "--json", "item", "list"],
            ))
        finally:
            if stashed.exists():
                stashed.rename(log)
        self.assertFalse(once.exists())
        self.assertEqual(self.state()["phase"], "merged")
        result = self.run_command(self.scoped_argv("drive", "--no-merge"))
        self.assert_scoped_drive_blocked(result, "fixture lost guard before Agenda launch")
        self.assertTrue(once.exists())
        self.assertEqual(json.loads(self.scoped_command("drive", "--no-merge"))["decision"], "complete")
        self.assertEqual(self.agenda_status(), "done")

    def test_installed_scoped_bootstrap_reaps_nested_check_sessions(self):
        marker = self.root / "nested-check"
        inner = self.root / "nested_check.py"
        inner.write_text(
            'import os, pathlib, time\n'
            f'pathlib.Path({str(marker)!r}).write_text(str(os.getpid()))\n'
            'time.sleep(90)\n'
        )

        def start_nested_on_rebase():
            self.adapter_path_for_fixture(
                '    env = check_environment()\n',
                '    env = check_environment()\n'
                "    if (worktree / 'advanced.txt').exists():\n"
                f"        argv = ['sh', '-c', 'setsid python3.12 {inner} & wait']\n",
            )

        self.scoped_fixture(instrument=start_nested_on_rebase)

        def cancel_after_marker():
            if marker.exists() and marker.stat().st_size:
                raise subprocess.TimeoutExpired("fixture nested check", 0)

        with self.assertRaises(subprocess.TimeoutExpired):
            self.run_command(self.scoped_argv("merge", "--no-drive", "--skip-ci-request", self.waiver),
                             validate=cancel_after_marker)
        self.assertFalse(Path(f"/proc/{marker.read_text()}").exists())
        self.assertNotEqual(self.agenda_status(), "done")

    def test_installed_scoped_bootstrap_retains_legacy_issue_lock(self):
        descendant = self.root / "original-check"
        waiting = self.root / "legacy-lock-waiting"
        acquired = self.root / "legacy-lock-acquired"
        child = self.root / "original_check.py"
        child.write_text(
            'import os, pathlib, signal\n'
            'os.setsid()\n'
            'signal.signal(signal.SIGTERM, signal.SIG_IGN)\n'
            f'marker = pathlib.Path({str(descendant)!r})\n'
            'pending = marker.with_suffix(".tmp")\n'
            'pending.write_text(str(os.getpid()))\n'
            'pending.rename(marker)\n'
            'signal.pause()\n'
        )

        worktree, _, commit, _ = self.scoped_fixture(verify=None)
        # Exercise the lifecycle verifier available on pre-feature main, sharing the fixture's store.
        legacy = self.root / "legacy"
        archive = self.root / "legacy.tar"
        self.git(SOURCE, "archive", "--output", str(archive), "1dded1954964150287677f83e10b8d6781bcb579",
                 "extensions/behaviors")
        with tarfile.open(archive) as source:
            source.extractall(legacy, filter="data")
        behaviors = legacy / "extensions/behaviors"
        runtime = behaviors / "_lib/runtime.ts"
        source = runtime.read_text()
        lock_attempt = "    if (await lock.tryLock(true)) return;"
        self.assertIn(lock_attempt, source)
        runtime.write_text(source.replace(
            lock_attempt,
            '    if (await lock.tryLock(true)) {\n'
            f'      const pid = await Deno.readTextFile({json.dumps(str(descendant))});\n'
            '      const live = await Deno.stat(`/proc/${pid}`).then(() => true, () => false);\n'
            f'      await Deno.writeTextFile({json.dumps(str(acquired))}, String(live));\n'
            '      return;\n'
            '    }\n'
            f'    await Deno.writeTextFile({json.dumps(str(waiting))}, "waiting");',
            1,
        ))
        [owner_file] = (self.repo / ".git/yinz-lifecycle/issues").glob("*.json")
        owner = bootstrap.read(owner_file)
        verifier = self.root / "legacy_verify.ts"
        deno_config = self.root / "legacy-deno.json"
        zod = self.root / "home/.swamp/deno-cache/npm/registry.npmjs.org/zod/4.6.7/index.js"
        deno_config.write_text(json.dumps({"imports": {"npm:zod@4.6.7": zod.as_uri()}}))
        verifier.write_text(
            f'import {{ behavior }} from {json.dumps(str(behaviors / "issue_lifecycle.ts"))};\n'
            'const entered = new Error("Reached the legacy verification state read");\n'
            'try {\n'
            '  await behavior.methods.verify.execute({}, {\n'
            f'    repoDir: {json.dumps(str(self.repo))}, modelId: {json.dumps(owner["modelId"])},\n'
            f'    definition: {{ name: "issue-lifecycle-test-{self.item_id}" }},\n'
            f'    globalArgs: {{ workspace: "lifecycle-test", itemId: {self.item_id} }},\n'
            '    signal: new AbortController().signal,\n'
            '    readResource(name: string) { if (name === "state") throw entered; },\n'
            '  } as never);\n'
            '  throw new Error("Legacy verification never read its state");\n'
            '} catch (error) { if (error !== entered) throw error; }\n',
        )
        env = {**self.env, bootstrap.PIN: str(self.manifest), **bootstrap.swamp_routes(self.bundle)}
        pinned = self.bundle / "scripts/issue_lifecycle/legacy_merge_bootstrap.py"
        argv = [sys.executable, "-I", "-B", str(pinned), "waiter", str(self.manifest)]
        with subprocess.Popen(argv, cwd=self.repo, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, start_new_session=True) as waiter:
            def send(**data):
                waiter.stdin.write(json.dumps({"repoPath": str(self.repo), **data}).encode() + b"\n")
                waiter.stdin.flush()

            def disconnect():
                if waiter.stdin is not None:
                    waiter.stdin.close()
                    waiter.stdin = None

            def cancel_when_legacy_waits():
                if waiting.exists() and waiter.stdin is not None:
                    self.assertTrue(Path(f"/proc/{descendant.read_text()}").exists())
                    disconnect()

            try:
                send(action="bootstrap-bind", workspace="lifecycle-test", itemId=self.item_id, modelId=owner["modelId"])
                self.assertTrue(select.select([waiter.stdout], [], [], 10)[0])
                self.assertIn("pin", json.loads(waiter.stdout.readline())["result"])
                send(action="check", expectedHead=commit, expectedBranch="scoped-issue", worktree=str(worktree),
                     argv=["python3.12", "-B", "-c",
                           "import subprocess, sys; raise SystemExit(subprocess.call(sys.argv[1:]))",
                           "python3.12", "-B", str(child)])
                deadline = time.monotonic() + 10
                while not descendant.exists() and time.monotonic() < deadline:
                    self.assertFalse(select.select([waiter.stdout], [], [], 0.02)[0],
                                     "Original verification ended before starting its descendant")
                self.assertTrue(descendant.exists())
                # Invoke the actual method past Swamp's model queue to contend at the OS lock.
                result = self.run_command(
                    [str(self.root / "home/.swamp/deno/deno"), "run", "--cached-only", "--no-lock",
                     "--config", str(deno_config), "-A", str(verifier)],
                    validate=cancel_when_legacy_waits, timeout=30,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertTrue(waiting.exists())
                self.assertEqual(acquired.read_text(), "false")
            finally:
                disconnect()
                try:
                    _, errors = waiter.communicate(timeout=10)
                except subprocess.TimeoutExpired:
                    supervision.stop(waiter)
                    raise
        self.assertIn(b"dispatcher channel closed", errors)
        self.assertNotEqual(self.agenda_status(), "done")

    def test_direct_fixture_timeout_reaps_nested_session(self):
        marker = self.root / "fixture-child"
        argv = [sys.executable, "-c",
                "import os,pathlib,sys,time; os.setsid(); "
                "pathlib.Path(sys.argv[1]).write_text(str(os.getpid())); time.sleep(90)", str(marker)]
        deadline = None

        def validate():
            nonlocal deadline
            if marker.exists() and marker.stat().st_size and deadline is None:
                deadline = time.monotonic() + 0.1
            if deadline is not None and time.monotonic() > deadline:
                raise subprocess.TimeoutExpired("fixture nested session marker reached", 0.1)

        with self.assertRaisesRegex(subprocess.TimeoutExpired, "marker reached"):
            self.run_command(["sh", "-c", '"$@" & wait', "sh", *argv], timeout=5, validate=validate)
        self.assertFalse(Path(f"/proc/{marker.read_text()}").exists())
        self.assertFalse(supervision.children())

    def test_installed_ready_handoff_chains_merge_to_completion(self):
        _, commit = self.direct_through_reviews("chain", findings=[
            {"id": "nit", "severity": "low", "description": "Clarify marker wording"}
        ])
        authorize = json.loads(self.lifecycle("drive"))
        self.assertEqual(authorize["decision"], "authorize_merge", authorize)
        self.assertEqual(authorize["commit"], commit)
        self.assertEqual(self.handoff_state(authorize)["verification"]["status"], "passed")
        self.assertFalse(self.cargo_log.exists())
        summary = json.loads(self.lifecycle("ready", flags=("--handoff", authorize["id"], "--request",
                                                            "Merge the disposable smoke fixture locally."), chain=True))
        # A landed merge completes the issue without a summarize stop.
        self.assertEqual(summary["decision"], "complete", summary)
        state = self.state()
        self.assertEqual(state["phase"], "done")
        self.assertTrue(state["outcome"]["outcomeMet"])
        self.assertIn(state["receipt"]["mergedCommit"], state["outcome"]["summary"])
        self.assertEqual(self.agenda_status(), "done")
        [follow_up] = state["reviewFollowUps"]
        item_id = follow_up["agendaItem"]["itemId"]
        [link] = self.agenda("link", "list", "--item", str(item_id))["links"]
        self.assertEqual(link, {"kind": "related", "source": self.item_id, "target": item_id})
        self.assertEqual(state["mergeAuthorization"]["commit"], commit)
        self.assertEqual(state["mergeAuthorization"]["request"], "Merge the disposable smoke fixture locally.")
        self.assertEqual(len(self.cargo_log.read_text().splitlines()), 1)
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), state["receipt"]["mergedCommit"])

    def test_installed_merges_of_two_issues_test_at_once(self):
        from concurrent.futures import ThreadPoolExecutor

        base = self.git(self.repo, "rev-parse", "main")
        commands = []
        for name in ("first", "second"):
            if commands:
                captured = self.agenda("item", "add", "Add another smoke marker", "--note", self.issue_note)
                self.item_id = captured["item"]["id"]
                self.agenda("category", "assign", str(self.category_id), str(self.item_id))
            self.direct_through_reviews(name, marker=f"{name}.txt")
            authorize = json.loads(self.lifecycle("drive"))
            self.assertEqual(authorize["decision"], "authorize_merge", authorize)
            commands.append([
                sys.executable, str(self.repo / "scripts/issue-lifecycle"), "--control", str(self.repo),
                "--item", str(self.item_id), "ready", "--handoff", authorize["id"], "--request", "Merge both fixtures.",
            ])

        def merge(command):
            return subprocess.run(command, cwd=self.repo, env={**self.env, "YINZ_SMOKE_CARGO_TOGETHER": "2"},
                                  text=True, capture_output=True, timeout=240)

        # Independent launchers and Swamp processes, as separate control panes run them.
        with ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(merge, commands))
        # One merge's failure is usually explained by what the other one did.
        output = "\n=====\n".join(result.stderr + result.stdout for result in results)
        self.assertEqual([result.returncode for result in results], [0, 0], output)
        for result in results:
            self.assertEqual(json.loads(result.stdout)["decision"], "complete", output)
        gates = [json.loads(line)["head"] for line in self.cargo_log.read_text().splitlines()]
        # Each commit was tested once, on the exact history that it landed on.
        self.assertEqual(self.git(self.repo, "rev-list", "--reverse", f"{base}..main").splitlines(), gates)
        self.assertEqual(len(gates), 2)

    def test_installed_adopt_reviews_and_merges_existing_work(self):
        worktree = self.root / "finished-worktree"
        self.git(self.repo, "worktree", "add", "-b", "finished", str(worktree))
        (worktree / "marker.txt").write_text("smoke marker\n")
        self.git(worktree, "add", "marker.txt")
        self.git(worktree, "commit", "-m", "add smoke marker")
        commit = self.git(worktree, "rev-parse", "HEAD")
        plan = {"summary": "Added the disposable fixture marker.",
                "steps": [{"id": "marker", "description": "Create marker.txt", "files": ["marker.txt"]}],
                "testingStrategy": "Inspect the marker contents.",
                "checks": [{"id": "marker", "command": ["bash", "-c", "true"], "covers": ["marker"]}]}
        record = {"title": "Adopt the finished marker", "note": "Acceptance: marker.txt exists on local main.",
                  "plan": plan, "agent": {"kind": "claude"}}
        launcher = [sys.executable, str(self.repo / "scripts/issue-lifecycle"), "--control", str(self.repo)]
        adopt = [*launcher, "adopt", "--worktree", str(worktree), "--request", "Adopt the finished marker and review it.",
                 "--input-file", "-"]
        # The check policy refuses the first record after its issue exists; the retry reuses that issue.
        refused = self.run_command(adopt, stdin=json.dumps(record))
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        self.item_id += 1
        self.env["YINZ_SMOKE_ITEM"] = str(self.item_id)
        self.assertIn(f"created Agenda issue {self.item_id}", refused.stderr)
        self.assertEqual(self.state()["phase"], "planning")
        plan["checks"][0]["command"] = ["grep", "-q", "smoke marker", "marker.txt"]
        authorize = json.loads(self.command(adopt, stdin=json.dumps(record), timeout=300))
        self.assertEqual((authorize["decision"], authorize["commit"]), ("authorize_merge", commit), authorize)
        self.assertIn("Skipped at adoption: plan, review_plan, implement", authorize["presentation"])
        state = self.handoff_state(authorize)
        self.assertEqual(state["issue"]["itemId"], self.item_id)
        self.assertEqual(state["adoption"]["request"], "Adopt the finished marker and review it.")
        self.assertNotIn("planReview", state)
        self.assertNotIn("focusedChecks", state["approval"])
        self.assertEqual(state["verification"]["status"], "passed")
        prompts = [json.loads(line) for line in self.yinz_log.read_text().splitlines()]
        roles = [json.loads(call["stdin"].split("Swamp submission target:\n", 1)[1].split("\n\n", 1)[0])["role"]
                 for call in prompts if call["args"][3] == "prompt"]
        self.assertEqual(sorted(roles), ["review_code", "review_ux"])
        complete = json.loads(self.lifecycle("ready", flags=("--handoff", authorize["id"], "--request",
                                                             "Merge the adopted marker locally."), chain=True))
        self.assertEqual(complete["decision"], "complete", complete)
        state = self.state()
        self.assertEqual(state["phase"], "done")
        self.assertEqual(state["receipt"]["ciStatus"], "passed")
        self.assertIn("skipped stages: plan, review_plan, implement", state["outcome"]["summary"])
        self.assertEqual(self.agenda_status(), "done")
        self.assertEqual((self.repo / "marker.txt").read_text(), "smoke marker\n")

    def test_installed_focused_checks_run_on_reviewed_and_rebased_commits(self):
        self.env.update(SWAMP_EXTENSIONS_DIR=str(self.repo / "extensions"),
                        SWAMP_BEHAVIORS_DIR=str(self.repo / "extensions/behaviors"))
        self.command(["swamp", "extension", "trust", "add", "yinz", "--json"])
        baseline = self.root / "baseline-ran"
        config = self.repo / ".yinz/issue-lifecycle.json"
        config.write_text(json.dumps({"verification": {"baselineChecks": [
            {"id": "observe-baseline", "command": ["touch", str(baseline)]},
        ]}}))
        self.git(self.repo, "add", ".swamp.yaml", str(config))
        self.git(self.repo, "commit", "-m", "configure focused fixture")
        request = "Approve focused checks because this fixture only needs to identify the tested commit."
        command = ["git", "rev-parse", "HEAD"]
        _, original = self.direct_through_reviews("focused", command=command, focused_request=request)
        (self.repo / "base-change.txt").write_text("independent main change\n")
        self.git(self.repo, "add", "base-change.txt")
        self.git(self.repo, "commit", "-m", "advance fixture main")
        base = self.git(self.repo, "rev-parse", "HEAD")

        authorize = json.loads(self.lifecycle("drive"))
        self.assertEqual((authorize["decision"], authorize["commit"]), ("authorize_merge", original))
        verification = self.handoff_state(authorize)["verification"]
        self.assertEqual((verification["status"], verification["commit"]), ("passed", original))
        self.assertTrue(verification["focusedChecks"])
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), base)
        [check] = verification["checks"]
        name = f"issue-lifecycle-test-{self.item_id}"
        reviewed_log = json.loads(self.command([
            "swamp", "data", "query", f"modelName == {json.dumps(name)} && name == {json.dumps(check['log'])}",
            "--select", "content", "--json",
        ]))
        [output] = reviewed_log["results"]
        self.assertIn(original, output.splitlines())

        complete = json.loads(self.lifecycle("ready", flags=(
            "--handoff", authorize["id"], "--request", "Authorize the disposable fixture merge.",
        ), chain=True))
        self.assertEqual(complete["decision"], "complete")
        state = self.state()
        receipt = state["receipt"]
        candidate = receipt["rebasedCommit"]
        self.assertNotEqual(candidate, original)
        self.assertEqual(receipt["originalCommit"], original)
        self.assertEqual(receipt["baseCommit"], base)
        self.assertEqual(self.git(self.repo, "rev-parse", f"{candidate}^"), base)
        self.assertEqual(self.git(self.repo, "rev-parse", "HEAD"), candidate)
        self.assertEqual(receipt["mergedCommit"], candidate)
        self.assertIn(candidate, state["outcome"]["summary"])
        self.assertIn("focused checks passed", state["outcome"]["summary"])
        gate = receipt["focusedGate"]
        self.assertEqual((gate["mode"], gate["request"], gate["verificationId"]),
                         ("focused", request, verification["id"]))
        self.assertEqual(gate["checks"], [{"id": "marker", "command": command, "covers": ["marker"]}])
        [outcome] = gate["outcomes"]
        self.assertEqual(outcome["exitCode"], 0)
        self.assertEqual(Path(outcome["log"]).read_text().strip(), candidate)
        self.assertFalse(baseline.exists())
        self.assertFalse(self.cargo_log.exists())

    def test_installed_approve_handoff_adopts_worker_worktree(self):
        worktree = self.root / "adopt-worktree"
        self.git(self.repo, "worktree", "add", "-b", "adopt-issue", str(worktree))
        self.lifecycle("start", cwd=worktree)
        self.lifecycle("triage", {"classification": "maintenance", "summary": "Add the smoke marker."})
        self.lifecycle("plan", {
            "summary": "Add the disposable fixture's marker.",
            "steps": [{"id": "marker", "description": "Create marker.txt", "files": ["marker.txt"]}],
            "testingStrategy": "Exercise worktree adoption after a handoff-bound approval.",
            "checks": [{"id": "marker", "command": ["grep", "-c", "smoke marker", "marker.txt"], "covers": ["marker"]}],
        })
        self.lifecycle("review-plan", {"planVersion": 1, "findings": []})
        approve = json.loads(self.lifecycle("drive"))
        self.assertEqual(approve["decision"], "approve_plan", approve)
        blocked = json.loads(self.lifecycle("approve", flags=("--handoff", approve["id"], "--request",
                                                             "Approve the disposable smoke fixture plan."), chain=True))
        self.assertEqual(blocked["decision"], "blocked", blocked)
        self.assertIn("Select a running session", blocked["reason"])
        state = self.state()
        self.assertEqual(state["phase"], "implementing")
        self.assertEqual(state["approval"], {"planVersion": 1, "request": "Approve the disposable smoke fixture plan."})
        self.assertEqual(state["implementation"]["worktree"], state["workerWorktree"])
        self.assertEqual(state["implementation"]["worktree"], str(worktree.resolve()))
        self.assertEqual(state["implementation"]["branch"], "adopt-issue")
        calls = [json.loads(line) for line in self.yinz_log.read_text().splitlines()] if self.yinz_log.exists() else []
        self.assertNotIn("spawn", [call["args"][3] for call in calls])

    def test_installed_merge_command_drives_to_blocked_after_failure(self):
        self.env["YINZ_SMOKE_CARGO_FAIL_ONCE"] = str(self.root / "cargo-failed-once")
        worktree, commit = self.direct_through_reviews("blocked")
        self.assertEqual(json.loads(self.lifecycle("verify"))["status"], "passed")
        self.lifecycle("ready", {"commit": commit, "mergeRequest": "Merge the disposable smoke fixture locally."})
        launcher = [sys.executable, str(self.repo / "scripts" / "issue-lifecycle"), "--control", str(self.repo),
                    "--item", str(self.item_id)]
        failed = self.run_command([*launcher, "merge"])
        self.assertNotEqual(failed.returncode, 0, failed.stderr)
        blocked = json.loads(failed.stdout)
        self.assertEqual(blocked["decision"], "blocked", blocked)
        self.assertIn("Merge attempts:", blocked["presentation"])
        state = self.state()
        [failure] = state["mergeFailures"]
        self.assertEqual(self.handoff_state(blocked)["attempt"]["id"], failure["attemptId"])
        self.assertIn(f"Merge attempt {failure['attemptId']} failed", failed.stderr)
        self.assertEqual(len(self.cargo_log.read_text().splitlines()), 1)

    def test_installed_failed_merge_gate_is_recorded_blocked_and_kept_after_a_later_pass(self):
        self.env["YINZ_SMOKE_CARGO_FAIL_ONCE"] = str(self.root / "cargo-failed-once")
        worktree = self.root / "gate-worktree"
        self.git(self.repo, "worktree", "add", "-b", "gate-issue", str(worktree))
        self.lifecycle("start", cwd=worktree)
        self.lifecycle("triage", {"classification": "maintenance", "summary": "Add the smoke marker."})
        self.lifecycle("plan", {
            "summary": "Add the disposable fixture's marker.",
            "steps": [{"id": "marker", "description": "Create marker.txt", "files": ["marker.txt"]}],
            "testingStrategy": "Exercise merge-gate failure recording with an explicit Cargo stub.",
            "checks": [{"id": "marker", "command": ["grep", "-c", "smoke marker", "marker.txt"], "covers": ["marker"]}],
        })
        self.lifecycle("review-plan", {"planVersion": 1, "findings": []})
        self.lifecycle("approve", {"planVersion": 1, "request": "Approve the disposable smoke fixture plan."})
        self.lifecycle("implement", {"worktree": str(worktree), "branch": "gate-issue"})
        (worktree / "marker.txt").write_text("smoke marker\n")
        self.git(worktree, "add", "marker.txt")
        self.git(worktree, "commit", "-m", "add smoke marker")
        self.reviewed_and_ready(worktree, "Merge the disposable smoke fixture locally.")
        launcher = [sys.executable, str(self.repo / "scripts" / "issue-lifecycle"), "--control", str(self.repo),
                    "--item", str(self.item_id)]
        failed_run = self.run_command([*launcher, "merge"])
        self.assertNotEqual(failed_run.returncode, 0)
        state = self.state()
        [failure] = state["mergeFailures"]
        self.assertEqual(failure["attemptId"], state["attempt"]["id"])
        self.assertEqual(failure["phases"], [{"name": "format --check", "status": "passed"},
                                             {"name": "test", "status": "failed"}])
        self.assertEqual(failure["failedTests"], ["smoke-fixture tests::flaky_marker"])
        self.assertEqual(failure["summary"], "phases failed: test; tests: smoke-fixture tests::flaky_marker; exit 101")
        log = Path(failure["log"])
        self.assertEqual(log, self.repo / ".git" / "yinz-lifecycle" / "merges" / failure["attemptId"] / "ci-check.log")
        self.assertIn("tests::flaky_marker", log.read_text())
        receipt = json.loads(log.parent.with_suffix(".json").read_text())
        self.assertEqual((receipt["status"], receipt["ci"]["status"]), ("failed", "failed"))
        self.assertEqual(receipt["ci"]["phases"], failure["phases"])
        # The launcher points the operator at the evidence.
        for text in (f"Merge attempt {failure['attemptId']} failed: {failure['summary']}", f"Log: {log}",
                     "- [ ] test", "Failed tests: smoke-fixture tests::flaky_marker"):
            self.assertIn(text, failed_run.stderr)
        blocked = json.loads(self.lifecycle("drive"))
        self.assertEqual(blocked["decision"], "blocked")
        self.assertIn(f"log: {log}", blocked["reason"])
        self.assertIn("Merge attempts:", blocked["presentation"])
        self.lifecycle("repair", {"reason": "Fix the flaky marker test before merging again."})
        repaired = self.state()
        self.assertEqual(repaired["phase"], "implementing")
        self.assertIn(str(log), repaired["lastFailure"])
        (worktree / "marker.txt").write_text("smoke marker\nfixed\n")
        self.git(worktree, "commit", "-am", "fix the flaky marker")
        self.reviewed_and_ready(worktree, "Merge the repaired smoke fixture locally.")
        self.lifecycle("merge")
        merged = self.state()
        self.assertEqual(merged["phase"], "merged")
        self.assertEqual(merged["mergeFailures"], [failure])
        self.assertEqual(merged["receipt"]["previousAttempts"],
                         [{"attemptId": failure["attemptId"], "summary": failure["summary"], "log": str(log)}])
        self.assertNotEqual(merged["receipt"]["attemptId"], failure["attemptId"])
        self.assertEqual(len(self.cargo_log.read_text().splitlines()), 2)
        summary = json.loads(self.lifecycle("drive"))
        self.assertEqual(summary["decision"], "complete", summary)
        self.assertEqual(self.state()["phase"], "done")
        self.assertIn(f"- {failure['attemptId']} at ", summary["presentation"])
        self.assertIn(f"- {merged['receipt']['attemptId']}: merged", summary["presentation"])


if __name__ == "__main__":
    unittest.main()


class RequiredInstalledSmokeToolsTest(unittest.TestCase):
    def test_required_selector_fails_when_tools_are_missing(self):
        selector = (
            "scripts.issue_lifecycle.unit.test_swamp_smoke.InstalledSwampSmokeTest."
            "test_installed_ready_handoff_chains_merge_to_completion"
        )
        for required in ("1", "0"):
            with self.subTest(required=required):
                result = subprocess.run(
                    [sys.executable, "-B", "-m", "unittest", "-v", selector],
                    cwd=SOURCE, env={"PATH": "/nonexistent", "YINZ_SMOKE_REQUIRE_TOOLS": required},
                    capture_output=True, text=True, timeout=10,
                )
                self.assertEqual(result.returncode, int(required), result.stderr)
                self.assertIn("Missing installed smoke tools: git, swamp, agenda, python3.12", result.stderr)
                self.assertIn("FAILED (failures=1)" if required == "1" else "OK (skipped=1)", result.stderr)
