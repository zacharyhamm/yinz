"""Opt-in live lifecycle checks. Run with python3.12 scripts/issue_lifecycle/unit/live_agy.py."""

import json
import os
from pathlib import Path
import select
import shlex
import shutil
import subprocess
import unittest

if __package__:
    from .test_swamp_smoke import SOURCE, SwampFixture
else:
    from test_swamp_smoke import SOURCE, SwampFixture


MODEL = "gemini-helium-low"


class LiveAgyTest(SwampFixture):
    issue_note = (
        SwampFixture.issue_note + " This is a disposable read-only planning and plan review smoke test. "
        "Do not edit source or use Git. The proposed marker should be a one-line text file containing "
        "smoke marker. A focused grep -Fxq check is sufficient. Read local references with read_file, "
        "and use the assigned helper with stdin in the foreground. Report any sandbox block without "
        "requesting a bypass."
    )

    def setUp(self):
        super().setUp()
        started = json.loads(self.lifecycle("start", cwd=SOURCE))
        self.assertEqual(started["workerWorktree"], str(SOURCE))
        self.start_session()
        self.agent = {
            "session": "smoke", "kind": "agy", "model": MODEL, "effort": "low",
            "startupTimeoutSeconds": 40, "timeoutSeconds": 120,
        }

    def install_workers(self):
        yinz = SOURCE / "target/debug/yinz"
        self.assertTrue(os.access(yinz, os.X_OK), "Run cargo x build in this worktree first")
        agy = shutil.which("agy")
        self.assertIsNotNone(agy, "Install and sign into AGY first")
        (self.bin / "yinz").symlink_to(yinz)
        (self.bin / "agy").symlink_to(agy)
        (self.bin / "python3.12").symlink_to(self.bin / "python3")

        # Seed only the disposable issue's starting state. Claiming the trusted
        # checkout in the fixture's Git repository would change real ownership.
        with (self.repo / "extensions/behaviors/issue_lifecycle.ts").open("a") as behavior:
            behavior.write("""
behavior.methods.start.execute = async (_args, context) => {
    const {workspace, itemId} = context.globalArgs;
    const issue = await readAgenda(workspace, itemId);
    return saveState(context, "start", createState(issue, %s));
};
""" % json.dumps(str(SOURCE)))

    def run_command(self, args, *, cwd=None, stdin=None, timeout=120, **_):
        # The ordinary smoke supervisor forbids surviving children. The Yinz
        # server and detached turn observers live across controller commands.
        return subprocess.run(args, cwd=cwd or self.repo, env=self.env, input=stdin,
                              text=True, capture_output=True, timeout=timeout + 120)

    def start_session(self):
        self.env.pop("YINZ_SESSION_NAME")
        self.env.pop("YINZ_PANE_ID")
        self.env.update(SHELL="/bin/sh", TERM="xterm-256color", TMPDIR=str(self.root),
                        YINZ_SOCKET_DIR=str(self.root / "run"))
        # Reuse the provider's login and trust only. Yinz writes its script
        # and hook configuration under this disposable HOME.
        gemini = self.root / "home/.gemini"
        gemini.mkdir()
        profile = Path.home() / ".gemini/antigravity-cli"
        self.assertTrue(profile.is_dir(), "Sign into AGY before running this test")
        (gemini / "antigravity-cli").symlink_to(profile, target_is_directory=True)
        hooks = gemini / "config/hooks.json"
        installed = Path.home() / ".gemini/config/hooks.json"
        if installed.is_file():
            hooks.parent.mkdir()
            shutil.copyfile(installed, hooks)
        self.command(["yinz", "hooks", "install", "--agent", "agy"])
        # Record just the provider identity and tool names, never prompt bodies.
        self.stub("observe", """import json, os, sys
event = json.load(sys.stdin)
with open(os.path.join(os.environ["TMPDIR"], "calls"), "a") as log:
    print(json.dumps([event["modelName"], event["conversationId"], event.get("toolCall", {}).get("name")]), file=log)
print("{}")
""")
        settings = json.loads(hooks.read_text())
        observe = {"type": "command", "command": shlex.quote(str(self.bin / "observe"))}
        settings["smoke"] = {"PreInvocation": [observe], "PostToolUse": [{"matcher": ".*", "hooks": [observe]}]}
        hooks.write_text(json.dumps(settings))

        config, layout = self.root / "config.kdl", self.root / "layout.kdl"
        config.write_text("load_plugins clear-defaults=true\n")
        controller = self.root / "controller"
        controller.write_text('#!/bin/sh\necho "$YINZ_PANE_REF" > "$TMPDIR/ref"\nexec /bin/sh\n')
        controller.chmod(0o700)
        layout.write_text('layout { pane command=' + json.dumps(str(controller)) + '; }\n')
        fifo = self.root / "ref"
        os.mkfifo(fifo)
        with os.fdopen(os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)) as reader:
            self.command(["yinz", "--config", str(config), "--layout", str(layout),
                          "attach", "--create-background", "smoke"], cwd=SOURCE)
            self.addCleanup(self.command, ["yinz", "kill-session", "smoke"])
            self.assertTrue(select.select([reader], [], [], 15)[0], "No headless controller pane")
            reference = reader.readline().strip()
        self.assertTrue(reference)
        self.env.update(YINZ_SESSION_NAME="smoke", YINZ_PANE_REF=reference)

    def test_agy_triage(self):
        self.lifecycle("agent", {
            **self.agent, "role": "triage",
            "request": "Inspect marker.txt with read_file. Use the assigned helper with stdin.",
        })
        state = self.check_completed("triage", 1)
        self.assertEqual(state["phase"], "classified")

    def test_agy_drive(self):
        handoff = json.loads(self.lifecycle("drive", {"agent": self.agent}))
        self.assertIn(handoff["decision"], ("approve_plan", "authorize_plan_revision"), handoff.get("reason"))
        state = self.check_completed("review_plan", 2)
        self.assertEqual(state["phase"], "planning")
        self.assertEqual(state["planReview"]["planVersion"], state["plan"]["version"])
        self.assertNotIn("approval", state)

    def check_completed(self, role, minimum_conversations):
        status = json.loads(self.lifecycle("status"))
        records = status["results"]
        state = next(record for record in records if "phase" in record and "issue" in record)
        task = next(record for record in records if "behaviorName" in record)
        self.assertEqual(task["role"], role)
        self.assertEqual((task["status"], task["cleanup"]), ("completed", "done"))
        control = task["config"]["control"]
        self.assertEqual(control["paneRef"], self.env["YINZ_PANE_REF"])
        metadata = task["config"]["paneMetadata"]["yinz.lifecycle.worker"]
        self.assertEqual((metadata["controller"], metadata["taskId"]), (control, task["id"]))
        self.assertEqual((task["config"]["model"], task["config"]["effort"]), (MODEL, "low"))
        files = task["assignmentFiles"]
        directory = Path(files["directory"])
        self.assertEqual(directory, self.root.resolve() / task["id"])
        self.assertFalse((directory / ".submit.sock").exists())
        self.assertEqual(Path(files["files"]["helper"]["path"]).read_bytes(),
                         (SOURCE / "scripts/issue_lifecycle/submit_evidence.py").read_bytes())
        self.assertEqual(task["evidence"]["taskId"], task["id"])
        self.assertEqual(task["evidence"]["assignmentDigest"], task["submission"]["assignmentDigest"])
        worker = status["workerObservation"]
        self.assertTrue(worker["cleanedUp"])
        reply = json.loads(worker["rawResponse"])
        self.assertEqual(reply["outcome"], "completed")
        self.assertTrue(reply["acknowledged"])
        self.assertTrue(worker["turnId"] and worker["submissionId"])
        self.assertEqual(reply["submission_id"], worker["submissionId"])
        self.assertEqual(reply["turn_id"], worker["turnId"])
        calls = [json.loads(row) for row in (self.root / "calls").read_text().splitlines()]
        self.assertEqual({model for model, _, _ in calls}, {MODEL})
        conversations = {cid for _, cid, _ in calls}
        self.assertIn(worker["conversationId"], conversations)
        self.assertGreaterEqual(len(conversations), minimum_conversations)
        for conversation in conversations:
            tools = {tool for _, cid, tool in calls if cid == conversation}
            self.assertTrue({"read_file", "run_command"} <= tools, tools)
        panes = json.loads(self.command(["yinz", "--session", "smoke", "action", "list-panes", "--json"]))
        self.assertEqual([f'terminal_{p["id"]}' for p in panes if not p["is_plugin"]], [control["paneId"]])
        return state


if __name__ == "__main__":
    os.environ["YINZ_SMOKE_REQUIRE_TOOLS"] = "1"
    unittest.main()
