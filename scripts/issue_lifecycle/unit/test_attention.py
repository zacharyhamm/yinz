"""Control-turn delivery through the launcher observer's real event loop."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import fcntl
import hashlib
import json
import multiprocessing
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Barrier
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
            with (root / ".swamp/lifecycle-attention/issue-dev-1.lock").open("a+") as receipt:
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
        self.revision = 17
        self.records = [self.state, self.handoff, {"agent": {"control": self.owner}}]
        self.reference = "123456abcdef"
        self.receipt = self.root / ".swamp/lifecycle-attention/issue-dev-1"
        self.start(patch.object(attention, "canonical_repo", return_value=(self.root, self.root / ".git")))
        self.start(patch.object(attention, "read_json", side_effect=self.read))
        self.success = subprocess.CompletedProcess([], 0, '{"outcome":"ok","server_instance":"original"}')
        self.real_notify = attention.notify
        self.send = self.start(patch.object(attention, "notify", return_value=self.success))
        self.start(patch("builtins.print"))

    def start(self, mock):
        self.addCleanup(mock.stop)
        return mock.start()

    def read(self, cmd, *, timeout=5):
        if cmd[:2] == ["swamp", "data"]:
            return {"results": self.records}
        self.assertEqual(cmd[:4], ["yinz", "--session", self.owner["session"], "agent"])
        if cmd[4] == "closeout-snapshot":
            return {"closeout_target": self.live_target}
        if cmd[4] == "status":
            return {"agents": [{"pane_id": "terminal_3", "agent": self.agent, "background": self.background,
                                "input_revision": self.revision}]}
        self.fail(cmd)

    def event(self, kind, **fields):
        return {"event_type": kind, "pane_id": "terminal_3", "kind": self.target["provider"],
                "conversation_id": "control", "turn_id": self.target["turn"],
                "provider_prompt_id": self.target["turn"],
                **({"question_token": "q"} if kind == "controller_question" else {}), **fields}

    def observe(self, *events, replay=(), handoff_id="approval"):
        with patch.object(subprocess, "Popen") as popen:
            stream = popen.return_value.__enter__.return_value

            def lines():
                for event in (*replay, {"event_type": "ready"}, *events):
                    if callable(event):
                        event()
                    else:
                        yield json.dumps({"payload": event}) + "\n"

            stream.stdout = lines()
            attention.observe(self.root, "issue-dev-1", self.owner, self.target, handoff_id,
                              "boundary", "dev/1", self.reference)
            self.assertEqual(popen.call_args.args[0], [
                "yinz", "--session", self.owner["session"], "agent", "watch", "--pane", self.owner["paneId"], "--json",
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
                def send(*args, **kwargs):
                    self.assertFalse(self.background)
                    return self.success
                self.send.side_effect = send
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
            for evidence in ("controller_question", "turn_completed"):
                self.claude(f"{replay}-{evidence}")
                self.send.reset_mock()
                self.background = True
                self.agent = {"state": "Idle"}
                confirmed = False
                def send(*args, **kwargs):
                    self.assertTrue(confirmed)
                    return self.success
                self.send.side_effect = send

                def idle():
                    self.background = False

                def confirm():
                    nonlocal confirmed
                    confirmed = True
                    self.send.assert_not_called()
                    if evidence == "controller_question":
                        self.agent.update(state="Waiting", wait_reason="question", wait_needs_a_person=True)
                sequence = [self.event("turn_completed"), self.event("observation_uncertain")]
                self.observe(*([] if replay else sequence), idle, self.event("state_changed"),
                             self.event("background_changed"), confirm, self.event(evidence),
                             replay=sequence if replay else ())
                self.send.assert_called_once()

    def test_payload_limit_discards_only_the_watched_panes_yield(self):
        for replay in (False, True):
            for same_pane in (False, True):
                for evidence in (("turn_completed", "controller_question") if replay else ("turn_completed",)):
                    with self.subTest(replay=replay, same_pane=same_pane, evidence=evidence):
                        self.claude(f"{replay}-{same_pane}-{evidence}")
                        self.send.reset_mock()
                        self.background = True
                        uncertain = {"event_type": "observation_uncertain", "reason": "payload_limit",
                                     "pane_id": "terminal_3" if same_pane else "terminal_4",
                                     "kind": None, "turn_id": None, "conversation_id": None}
                        sequence = [self.event(evidence), uncertain]
                        def after_idle():
                            if same_pane:
                                self.send.assert_not_called()
                        self.observe(*([] if replay else sequence), lambda: setattr(self, "background", False),
                                     self.event("state_changed"), after_idle,
                                     self.event("controller_question", question_token="fresh"),
                                     replay=sequence if replay else ())
                        self.send.assert_called_once()
                        expected_question = same_pane or evidence == "controller_question"
                        self.assertEqual("--question-token" in self.send.call_args.args[0], expected_question)
                        self.assertEqual("fresh" in self.send.call_args.args[0], same_pane)

    def test_failure_or_lost_fence_while_uncertain_expires(self):
        self.claude()
        uncertain = self.event("observation_uncertain")
        self.observe(uncertain, self.event("turn_failed"), self.event("turn_completed"))
        self.observe(uncertain, lambda: self.live_target.update(server_instance="replaced"),
                     self.event("state_changed"), lambda: self.live_target.update(self.target),
                     self.event("turn_completed"))
        self.send.assert_not_called()

    def test_pi_controller_question_delivers_with_empty_detail(self):
        self.target["provider"] = self.live_target["provider"] = "pi"
        self.agent.update(state="Waiting", wait_needs_a_person=True, wait_reason="permission",
                          detail="request_user_input", waiting_on="Continue?")
        self.observe(self.event("needs_input", wait_reason="permission"))
        self.observe(replay=[self.event("needs_input", wait_reason="question")])
        self.send.assert_not_called()
        self.agent.update(wait_reason="question", detail=None)
        self.observe(self.event("controller_question", wait_reason="question"))
        self.send.assert_called_once()

    def test_capture_without_reference_or_guarded_response_skips_observation(self):
        with patch.object(attention, "read_json", side_effect=subprocess.TimeoutExpired("yinz", 5)) as read:
            self.assertEqual(attention.capture(""), (None, None))
            read.assert_not_called()
            self.assertEqual(attention.capture(self.reference), (None, None))
            read.assert_called_once_with(["yinz", "agent", "capture-controller", "--pane-ref", self.reference, "--json"], check=False)

    @patch.object(attention.time, "time_ns", return_value=1_000_000_000)
    def test_only_correlated_completion_sends_once(self, _clock):
        self.observe(self.event("state_changed"), self.event("turn_completed", pane_id="terminal_4"),
                     self.event("turn_completed", turn_id="old"),
                     self.event("turn_completed", conversation_id="other"))
        self.send.assert_not_called()
        self.observe(self.event("turn_completed"))
        self.observe(self.event("turn_completed"))
        self.send.assert_called_once()
        self.assertEqual(self.send.call_args.args[0], [
            "yinz", "agent", "notify-if-yielded", "--pane-ref", "123456abcdef",
            "--fence", json.dumps(self.target), "--input-revision", "17", "--expires-at-unix-ms", "6000", "--json", "--",
            "dev/1: Plan approval needed. Review the plan"])

    def test_named_tool_and_permission_waits_do_not_arm_delivery(self):
        self.agent.update(state="Waiting", wait_needs_a_person=True, detail="Bash")
        self.observe(self.event("needs_input"))
        self.send.assert_not_called()
        self.agent["detail"] = "request_user_input"
        self.observe(self.event("needs_input"))
        self.send.assert_not_called()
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

        def read(cmd, *, timeout=5):
            if "status" in cmd:
                self.agent = status.pop(0)
            return self.read(cmd)

        with patch.object(attention, "read_json", side_effect=read):
            self.observe(self.event("state_changed"), replay=[self.event("controller_question"), self.event("turn_completed")])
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
                process.join(10)
                self.assertEqual(process.exitcode, 0)
            finally:
                # A failed assertion may leave the writer waiting for a
                # message that can no longer arrive. Preserve that failure.
                if process.is_alive():
                    process.kill()
                    process.join()

    def test_decision_or_ownership_change_winning_lock_suppresses_replay(self):
        def read(cmd, *, timeout=5):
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
                return self.success
            self.send.side_effect = notify
            self.observe(self.event("turn_completed"))
            self.assertEqual(receive(pipe), "committed")
            self.send.assert_called_once()

    def test_handoff_retains_each_controller_and_rolls_over_only_when_current(self):
        original_owner = self.owner
        controllers = [(original_owner, self.reference),
                       ({"paneId": "terminal_4", "session": "elsewhere"}, "abcdef123456")]
        for index in [0, 1, 0]:
            self.owner, self.reference = controllers[index]
            self.records[-1] = {"control": self.owner}
            self.target["pane_id"] = self.live_target["pane_id"] = self.owner["paneId"]
            self.observe(self.event("controller_question", pane_id=self.owner["paneId"]))
        self.assertEqual(self.send.call_count, 2)
        saved = self.receipt.read_text()
        self.assertEqual(len(json.loads(saved)["keys"]), 2)
        self.observe(self.event("turn_completed"), handoff_id="next")
        self.assertEqual(self.receipt.read_text(), saved)
        self.handoff["id"] = "next"
        self.observe(self.event("turn_completed"), handoff_id="next")
        self.assertEqual(self.send.call_count, 3)
        rolled = json.loads(self.receipt.read_text())
        self.assertEqual(rolled["handoff_id"], "next")
        self.assertEqual(len(rolled["keys"]), 1)
        self.observe(self.event("turn_completed"))
        self.assertEqual(json.loads(self.receipt.read_text()), rolled)

    def test_legacy_receipt_survives_controller_handover(self):
        old = [self.reference, "original", "control", "this-turn", "approval"]
        self.receipt.write_text(json.dumps(old))
        self.observe(self.event("turn_completed"))
        self.send.assert_not_called()
        self.target["turn"] = self.live_target["turn"] = "next-turn"
        self.observe(self.event("turn_completed"))
        self.target["turn"] = self.live_target["turn"] = "this-turn"
        self.observe(self.event("turn_completed"))
        self.send.assert_called_once()
        self.assertIn(old, json.loads(self.receipt.read_text())["keys"])

    def test_spawn_failure_restores_previous_claims(self):
        previous = json.dumps(["old", "original", "control", "old-turn", "approval"])
        self.receipt.write_text(previous)
        def cannot_spawn(*args, **kwargs):
            with patch.object(subprocess, "Popen", side_effect=BlockingIOError("process limit")):
                return self.real_notify(*args, **kwargs)
        self.send.side_effect = cannot_spawn
        with self.assertRaises(attention.NotifierStartError):
            self.observe(self.event("turn_completed"))
        self.assertEqual(self.receipt.read_text(), previous)
        self.send.side_effect = None
        self.observe(self.event("turn_completed"))
        self.assertEqual(self.send.call_count, 2)

    def test_interrupted_receipt_replacement_preserves_previous_claims(self):
        self.receipt.write_text("previous")
        with patch.object(attention.os, "replace", side_effect=OSError("interrupted")), self.assertRaises(OSError):
            attention.write_receipt(self.receipt, "next")
        self.assertEqual(self.receipt.read_text(), "previous")

    def test_ambiguous_reply_holds_lock_through_expiry(self):
        for stdout in ("", '{"outcome":"unknown"}'):
            with self.subTest(stdout=stdout), self.writer(None) as pipe:
                self.receipt.write_text("")
                self.send.return_value = subprocess.CompletedProcess([], 1, stdout)
                with patch.object(attention.time, "time_ns", return_value=0) as clock:
                    def wait(delay):
                        self.assertEqual(delay, 5)
                        pipe.send("notifying")
                        self.assertEqual(receive(pipe), "blocked")
                        clock.return_value = 5_000_000_000
                        (self.root / "attempt-finished").touch()
                    with patch.object(attention.time, "sleep", side_effect=wait), self.assertRaises(
                            (ValueError, attention.LifecycleError)):
                        self.observe(self.event("turn_completed"))
                    self.assertEqual(clock.return_value, 5_000_000_000, "released before expiry")
                self.assertEqual(receive(pipe), "committed")
                self.assertEqual(len(json.loads(self.receipt.read_text())["keys"]), 1)

    def test_failed_delivery_consumes_request(self):
        self.send.side_effect = subprocess.TimeoutExpired("yinz", 5)
        with self.assertRaises(subprocess.TimeoutExpired):
            self.observe(self.event("turn_completed"))
        self.observe(self.event("turn_completed"))
        self.send.assert_called_once()

    def test_claude_aggregate_and_wrong_turn_questions_are_silent(self):
        self.claude()
        for replay in (True, False):
            evidence = [self.event("needs_input", wait_reason="question"),
                        self.event("controller_question", provider_prompt_id="background"),
                        self.event("controller_question", provider_prompt_id=None),
                        self.event("controller_question", question_token="")]
            self.observe(*([] if replay else evidence), replay=evidence if replay else ())
        self.send.assert_not_called()

    def test_refused_question_restores_previous_receipt_and_requires_new_evidence(self):
        receipt = self.root / ".swamp/lifecycle-attention/issue-dev-1"
        previous = json.dumps(["another-ref", "original", "control", "turn-B", "approval"])
        receipt.write_text(previous)
        refused = subprocess.CompletedProcess([], 1, '{"outcome":"rejected","server_instance":"original"}')
        self.send.side_effect = [refused, self.success]
        self.claude()
        self.observe(self.event("controller_question"), self.event("state_changed"))
        self.assertEqual(receipt.read_text(), previous)
        self.observe(self.event("controller_question", question_token="replacement"))
        self.observe(self.event("controller_question", question_token="replacement"))
        self.assertEqual(self.send.call_count, 2)
        self.assertIn("replacement", self.send.call_args.args[0])

    def revision_mismatch(self, command, **kwargs):
        self.assertEqual(int(command[command.index("--input-revision") + 1]), self.revision)
        self.revision += 1  # Typing does not publish a lifecycle state event.
        return subprocess.CompletedProcess([], 1, '{"outcome":"input_revision_mismatch","server_instance":"original"}')

    @patch.object(attention.time, "time_ns", return_value=0)
    def test_revision_race_rechecks_status_under_original_deadline(self, clock):
        deadlines = []
        def notify(command, **kwargs):
            deadlines.append(command[command.index("--expires-at-unix-ms") + 1])
            if len(deadlines) == 1:
                self.assertEqual(kwargs["timeout"], 5)
                clock.return_value = 3_000_000_000
                return self.revision_mismatch(command, **kwargs)
            self.assertEqual(kwargs["timeout"], 2)
            self.assertEqual(command[command.index("--input-revision") + 1], "18")
            return self.success
        self.send.side_effect = notify
        self.observe(self.event("turn_completed"))
        self.observe(self.event("turn_completed"))
        self.assertEqual(self.send.call_count, 2)
        self.assertEqual(deadlines[0], deadlines[1])
        self.assertEqual(len(json.loads(self.receipt.read_text())["keys"]), 1)

    def test_continued_typing_returns_to_event_wait_after_two_attempts(self):
        self.send.side_effect = self.revision_mismatch
        def settled():
            self.assertEqual(self.send.call_count, 2)
            self.assertEqual(self.receipt.read_text(), "")
            self.send.side_effect = None
        self.observe(self.event("turn_completed"), self.event("turn_completed"), settled, self.event("state_changed"))
        self.assertEqual(self.send.call_count, 3)

    def test_lost_reply_on_retry_preserves_tentative_receipt(self):
        def notify(command, **kwargs):
            if self.revision == 17:
                return self.revision_mismatch(command, **kwargs)
            raise subprocess.TimeoutExpired(command, kwargs["timeout"])
        self.send.side_effect = notify
        with self.assertRaises(subprocess.TimeoutExpired):
            self.observe(self.event("turn_completed"))
        self.observe(self.event("turn_completed"))
        self.assertEqual(self.send.call_count, 2)
        self.assertEqual(len(json.loads(self.receipt.read_text())["keys"]), 1)

    def test_expired_delivery_restores_previous_receipt(self):
        previous = json.dumps(["another-ref", "original", "control", "turn-B", "approval"])
        self.receipt.write_text(previous)
        self.send.return_value = subprocess.CompletedProcess([], 1, '{"outcome":"expired","server_instance":"original"}')
        self.observe(self.event("turn_completed"), self.event("state_changed"))
        self.send.assert_called_once()
        self.assertEqual(self.receipt.read_text(), previous)

    def test_idle_refusal_requires_fresh_state(self):
        refused = subprocess.CompletedProcess([], 1, '{"outcome":"rejected","server_instance":"original"}')
        self.send.side_effect = [refused, self.success]
        self.observe(self.event("turn_completed"), self.event("turn_completed"),
                     lambda: self.send.assert_called_once(), self.event("state_changed"))
        self.assertEqual(self.send.call_count, 2)

    def test_server_fence_refusal_expires_observation(self):
        self.send.return_value = subprocess.CompletedProcess([], 1, '{"outcome":"target_changed","server_instance":"new"}')
        self.observe(self.event("turn_completed"), self.event("state_changed"), self.event("turn_completed"))
        self.send.assert_called_once()
        self.assertEqual((self.root / ".swamp/lifecycle-attention/issue-dev-1").read_text(), "")

    def test_duplicate_observers_share_one_receipt(self):
        start = Barrier(2)

        def deliver():
            start.wait(timeout=5)
            return attention.deliver(self.root, "issue-dev-1", self.owner, self.target, "approval",
                                     None, self.root / ".git/yinz-lifecycle", "dev/1", self.reference)

        with ThreadPoolExecutor(max_workers=2) as pool:
            observers = [pool.submit(deliver) for _ in range(2)]
            self.assertEqual([observer.result(timeout=10) for observer in observers], ["done", "done"])
        self.send.assert_called_once()

    def test_unconfirmed_enqueue_retains_receipt(self):
        self.send.return_value = subprocess.CompletedProcess([], 1, '{"outcome":"failed","server_instance":"original"}')
        with self.assertRaises(attention.LifecycleError):
            self.observe(self.event("turn_completed"))
        self.observe(self.event("turn_completed"))
        self.send.assert_called_once()
