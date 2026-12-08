"""Control-turn delivery through the launcher observer's real event loop."""
from contextlib import contextmanager
import fcntl
import hashlib
import json
import multiprocessing
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from issue_lifecycle import attention


def receive(pipe):
    if not pipe.poll(10):
        raise TimeoutError("timed out waiting for the other lock holder")
    return pipe.recv()


def decision_writer(root, pipe, change):
    """Run in another process using the same lock path and key as withIssue."""
    directory = root / ".git/yinz-lifecycle/issues"
    directory.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256(b"dev/1").hexdigest()
    with (directory / f"{digest}.lock").open("a+") as lock:
        if change is None:
            assert receive(pipe) == "notifying"
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pipe.send("blocked")
            else:
                raise AssertionError("decision acquired the issue lock during notification")
            fcntl.flock(lock, fcntl.LOCK_EX)
            assert (root / "attempt-finished").exists()
        else:
            fcntl.flock(lock, fcntl.LOCK_EX)
            pipe.send("holding")
            assert receive(pipe) == "observer arriving"
            # An observer waiting on this issue must leave its receipt unlocked.
            with (root / ".swamp/lifecycle-attention/issue-dev-1").open("a+") as receipt:
                fcntl.flock(receipt, fcntl.LOCK_EX | fcntl.LOCK_NB)
            (root / "records").write_text(json.dumps(change))
    pipe.send("committed")


class AttentionTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / ".swamp/lifecycle-attention").mkdir(parents=True)
        self.owner = {"paneId": "terminal_3", "session": "dev"}
        self.target = {"pane_id": "terminal_3", "conversation": "control", "provider": "codex",
                       "turn": "this-turn", "server_instance": "original"}
        self.live_target = self.target.copy()
        self.state = {"phase": "planning", "issue": {"workspace": "dev", "itemId": 1}}
        self.handoff = {"id": "approval", "status": "current", "decision": "approve_plan",
                        "reason": "Review the plan", "stateDigest": attention.state_digest(self.state),
                        "lifecycle": self.state}
        self.agent = {"state": "Idle"}
        self.background = False
        self.records = [self.state, self.handoff, {"agent": {"control": self.owner}}]
        self.start(patch.dict(os.environ, YINZ_PANE_REF="123456abcdef"))
        self.start(patch.object(attention, "canonical_repo", return_value=(self.root, self.root / ".git")))
        self.start(patch.object(attention, "read_json", side_effect=self.read))
        self.send = self.start(patch.object(subprocess, "run"))
        self.start(patch("builtins.print"))

    def start(self, mock):
        self.addCleanup(mock.stop)
        return mock.start()

    def read(self, cmd):
        if cmd[:2] == ["swamp", "data"]:
            return {"results": self.records}
        self.assertEqual(cmd[:4], ["yinz", "--session", self.owner["session"], "agent"])
        if cmd[4] == "closeout-snapshot":
            return {"closeout_target": self.live_target}
        if cmd[4] == "status":
            return {"agents": [{"pane_id": "terminal_3", "agent": self.agent, "background": self.background}]}
        self.fail(cmd)

    def event(self, kind, **fields):
        return {"event_type": kind, "pane_id": "terminal_3", "kind": self.target["provider"],
                "conversation_id": "control", "turn_id": self.target["turn"],
                "provider_prompt_id": self.target["turn"], **fields}

    def observe(self, *events, replay=()):
        with patch.object(subprocess, "Popen") as popen:
            stream = popen.return_value.__enter__.return_value

            def lines():
                for event in (*replay, {"event_type": "ready"}, *events):
                    if callable(event):
                        event()
                    else:
                        yield json.dumps({"payload": event}) + "\n"

            stream.stdout = lines()
            attention.observe(self.root, "issue-dev-1", self.owner, self.target, "approval", "boundary", "dev/1")
            self.assertEqual(popen.call_args.args[0], [
                "yinz", "--session", "dev", "agent", "watch", "--pane", "terminal_3", "--json",
                "--cursor", "boundary"])
            stream.kill.assert_called_once()

    def claude(self, turn="this-turn"):
        self.target.update(provider="claude", turn=turn)
        self.live_target = self.target.copy()

    def test_claude_background_ack_preserves_completion_in_replay_and_live(self):
        for replay in (False, True):
            with self.subTest(replay=replay):
                self.claude(str(replay))
                self.send.reset_mock()
                self.background = True
                self.send.side_effect = lambda *args, **kwargs: self.assertFalse(self.background)
                sequence = [self.event("turn_completed"),
                            self.event("submission_acknowledged", provider_prompt_id="background")]
                def idle():
                    self.send.assert_not_called()
                    self.background = False
                self.observe(*([] if replay else sequence), idle, self.event("background_changed"),
                             replay=sequence if replay else ())
                self.send.assert_called_once()

    def test_claude_new_controller_ack_expires_in_replay_and_live(self):
        for replay in (False, True):
            self.claude()
            self.background = True
            sequence = [self.event("turn_completed"), lambda: self.live_target.update(turn="new"),
                        self.event("submission_acknowledged", provider_prompt_id="new")]
            sequence.append(lambda: self.live_target.update(self.target))
            self.observe(*([] if replay else sequence), lambda: setattr(self, "background", False),
                         self.event("background_changed"), replay=sequence if replay else ())
        self.send.assert_not_called()

    def test_uncertain_stop_needs_fresh_evidence_in_replay_and_live(self):
        for replay in (False, True):
            for evidence in ("needs_input", "turn_completed"):
                self.claude(f"{replay}-{evidence}")
                self.send.reset_mock()
                self.background = True
                self.agent = {"state": "Idle"}
                confirmed = False
                self.send.side_effect = lambda *args, **kwargs: self.assertTrue(confirmed)

                def idle():
                    self.background = False

                def confirm():
                    nonlocal confirmed
                    confirmed = True
                    self.send.assert_not_called()
                    if evidence == "needs_input":
                        self.agent.update(state="Waiting", wait_reason="question", wait_needs_a_person=True)
                sequence = [self.event("turn_completed"), self.event("observation_uncertain")]
                self.observe(*([] if replay else sequence), idle, self.event("state_changed"),
                             self.event("background_changed"), confirm, self.event(evidence),
                             replay=sequence if replay else ())
                self.send.assert_called_once()

    def test_failure_or_lost_fence_while_uncertain_expires(self):
        self.claude()
        uncertain = self.event("observation_uncertain")
        self.observe(uncertain, self.event("turn_failed"), self.event("turn_completed"))
        self.observe(uncertain, lambda: self.live_target.update(server_instance="replaced"),
                     self.event("state_changed"), lambda: self.live_target.update(self.target),
                     self.event("turn_completed"))
        self.send.assert_not_called()

    def test_structured_reason_controls_live_question_delivery(self):
        self.target["provider"] = self.live_target["provider"] = "pi"
        self.agent.update(state="Waiting", wait_needs_a_person=True, wait_reason="permission",
                          detail="request_user_input", waiting_on="Continue?")
        self.observe(self.event("needs_input", wait_reason="permission"))
        self.observe(replay=[self.event("needs_input", wait_reason="question")])
        self.send.assert_not_called()
        self.agent.update(wait_reason="question", detail=None)
        self.observe(self.event("needs_input", wait_reason="question"))
        self.send.assert_called_once()

    def test_worker_and_missing_full_ref_cannot_arm(self):
        with patch.object(attention, "read_json", return_value=[
                {"is_plugin": False, "id": 3, "metadata": {"yinz.lifecycle.worker": {}}}]):
            self.assertIsNone(attention.capture(self.owner))
        with patch.dict(os.environ, YINZ_PANE_REF=""):
            self.assertIsNone(attention.capture(self.owner))

    def test_initial_watch_timeout_reaps_partial_snapshot(self):
        child = subprocess.Popen([sys.executable, "-c",
                                  'import signal, sys; print("{", end="", flush=True); signal.pause()'],
                                 stdout=subprocess.PIPE)
        try:
            with patch.object(subprocess, "Popen", return_value=child), \
                    patch.object(attention, "STARTUP_TIMEOUT", 0.2), \
                    patch.object(attention, "read_json", return_value=[{"is_plugin": False, "id": 3}]):
                self.assertIsNone(attention.capture(self.owner))
            self.assertIsNotNone(child.returncode)
        finally:
            child.kill()
            child.wait()

    def test_only_correlated_completion_sends_once(self):
        self.observe(self.event("state_changed"), self.event("turn_completed", pane_id="terminal_4"),
                     self.event("turn_completed", turn_id="old"),
                     self.event("turn_completed", conversation_id="other"))
        self.send.assert_not_called()
        self.observe(self.event("turn_completed"))
        self.observe(self.event("turn_completed"))
        self.send.assert_called_once()
        self.assertEqual(self.send.call_args.args[0], [
            "yinz", "action", "notify", "--", "dev/1: Plan approval needed. Review the plan"])

    def test_question_then_completion_and_permission_prompt(self):
        self.agent.update(state="Waiting", wait_needs_a_person=True, detail="Bash")
        self.observe(self.event("needs_input"))
        self.send.assert_not_called()
        self.agent["detail"] = "request_user_input"
        self.observe(self.event("needs_input"))
        self.agent.update(state="Idle")
        self.observe(self.event("turn_completed"))
        self.send.assert_called_once()

    def test_replay_expires_before_delivery(self):
        for expiry in (self.event("submission_acknowledged", turn_id="new"), {"event_type": "gap"}):
            self.observe(self.event("turn_completed"), replay=[self.event("turn_completed"), expiry])
        self.send.assert_not_called()

    def test_completion_supersedes_replayed_question_and_waits_for_live_confirmation(self):
        self.agent.update(state="Waiting", wait_needs_a_person=True, detail="request_user_input")
        status = [self.agent, {"state": "Idle"}]

        def read(cmd):
            if "status" in cmd:
                self.agent = status.pop(0)
            return self.read(cmd)

        with patch.object(attention, "read_json", side_effect=read):
            self.observe(self.event("state_changed"), replay=[self.event("needs_input"), self.event("turn_completed")])
        self.assertEqual(status, [])
        self.send.assert_called_once()

    def test_provider_selection_blocker_requires_exact_driver_owner(self):
        self.handoff.update(decision="blocked", reason="Select a provider")
        other = {"session": "dev", "paneId": "terminal_8"}
        self.records[-1] = {"control": other, "agent": {"control": self.owner}}
        self.observe(replay=[self.event("turn_completed")])
        self.send.assert_not_called()
        self.records[-1] = {"control": self.owner}
        self.observe(replay=[self.event("turn_completed")])
        self.observe(replay=[self.event("turn_completed")])
        self.send.assert_called_once()

    def test_expire_on_new_turn_failure_or_identity_loss(self):
        for event in (self.event("submission_acknowledged", turn_id="new"), self.event("turn_failed"),
                      self.event("gap"), self.event("pane_replaced"), self.event("turn_interrupted")):
            self.observe(event, self.event("turn_completed"))
        self.send.assert_not_called()

    def test_preserves_quiet_after_approval_or_recovery(self):
        self.state["phase"] = "approved"
        self.observe(self.event("turn_completed"))
        self.state["phase"] = "planning"
        self.handoff.update(status="invalidated", decision="blocked")
        self.observe(self.event("turn_completed"))
        self.handoff.update(status="current", id="replacement")
        self.observe(self.event("turn_completed"))
        self.send.assert_not_called()

    def test_background_completion_and_reassigned_controller(self):
        self.background = True
        self.observe(self.event("turn_completed"))
        self.background = False
        self.records[-1]["agent"]["control"] = {"paneId": "terminal_8", "session": "dev"}
        self.observe(self.event("turn_completed"))
        self.send.assert_not_called()

    @contextmanager
    def writer(self, change):
        ctx = multiprocessing.get_context("spawn")
        pipe, child = ctx.Pipe()
        process = ctx.Process(target=decision_writer, args=(self.root, child, change))
        with pipe, child:
            process.start()
            try:
                yield pipe
            finally:
                process.join(10)
                if process.is_alive():
                    process.kill()
                    process.join()
                self.assertEqual(process.exitcode, 0)

    def test_decision_or_ownership_change_winning_lock_suppresses_replay(self):
        def read(cmd):
            if cmd[:2] == ["swamp", "data"]:
                return {"results": json.loads((self.root / "records").read_text())}
            return self.read(cmd)

        for changed in ([self.state, {**self.handoff, "status": "consumed"}, self.records[-1]],
                        [self.state, self.handoff, {"control": {"session": "other", "paneId": "terminal_1"}}]):
            (self.root / "records").write_text(json.dumps(self.records))
            with self.writer(changed) as pipe:
                self.assertEqual(receive(pipe), "holding")
                lock = attention.issue_lock
                def arriving(*args):
                    pipe.send("observer arriving")
                    return lock(*args)
                with patch.object(attention, "read_json", side_effect=read), \
                        patch.object(attention, "issue_lock", side_effect=arriving):
                    self.observe(replay=[self.event("turn_completed")])
                self.assertEqual(receive(pipe), "committed")
                self.send.assert_not_called()

    def test_writer_arriving_during_notify_waits_for_attempt(self):
        with self.writer(None) as pipe:
            def notify(*args, **kwargs):
                pipe.send("notifying")
                self.assertEqual(receive(pipe), "blocked")
                (self.root / "attempt-finished").touch()
            self.send.side_effect = notify
            self.observe(self.event("turn_completed"))
            self.assertEqual(receive(pipe), "committed")
            self.send.assert_called_once()

    def test_failed_delivery_consumes_request(self):
        self.send.side_effect = subprocess.TimeoutExpired("yinz", 5)
        with self.assertRaises(subprocess.TimeoutExpired):
            self.observe(self.event("turn_completed"))
        self.observe(self.event("turn_completed"))
        self.send.assert_called_once()
