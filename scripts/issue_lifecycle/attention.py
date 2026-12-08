"""Deliver a human handoff on the owning control turn's confirmed yield."""
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import time

from issue_lifecycle.git_ops import LifecycleError, canonical_repo, issue_lock
from issue_lifecycle.observations import state_digest
from issue_lifecycle.workspace import local_environment


LABELS = {
    "authorize_plan_revision": "Plan revision needs a decision",
    "approve_plan": "Plan approval needed",
    "address_review_findings": "Review findings need a decision",
    "approve_review_fixes": "Review fixes need approval",
    "authorize_merge": "Merge authorization needed",
    "authorize_closeout": "Close-out decision needed",
    "blocked": "Lifecycle blocked",
}
QUESTIONS = {"AskUserQuestion", "request_user_input", "ask_question", "ExitPlanMode"}
ERRORS = (LifecycleError, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError)
STARTUP_TIMEOUT = 5


def read_json(command):
    result = subprocess.run(command, check=True, stdin=subprocess.DEVNULL,
                            capture_output=True, text=True, timeout=5)
    return json.loads(result.stdout)


def fence(identity):
    snapshot = read_json(["yinz", "--session", identity["session"], "agent", "closeout-snapshot",
                          identity["paneId"], "--json"])["closeout_target"]
    # A user can type or answer a permission prompt without starting a new
    # turn. Only the stable owner, pane, conversation and turn identify it.
    return {field: snapshot[field] for field in
            ("server_instance", "pane_id", "provider", "conversation", "turn")}


@contextmanager
def watch(identity, cursor=None):
    command = ["yinz", "--session", identity["session"], "agent", "watch", "--pane", identity["paneId"], "--json"]
    if cursor is not None:
        command.extend(["--cursor", cursor])
    with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE) as stream:
        try:
            yield stream.stdout
        finally:
            stream.kill()


def ready_cursor(stream):
    """Bound the entire snapshot read, including an incomplete JSON line."""
    deadline = time.monotonic() + STARTUP_TIMEOUT
    pending = b""
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([stream], [], [], remaining)[0]:
            raise TimeoutError("control watch timed out before ready")
        chunk = os.read(stream.fileno(), 65536)
        if not chunk:
            raise ValueError("control watch closed before ready")
        *lines, pending = (pending + chunk).split(b"\n")
        for line in lines:
            event = json.loads(line)["payload"]
            if event["event_type"] == "ready":
                cursor = event["cursor"]
                if not isinstance(cursor, str) or not cursor:
                    raise ValueError("control watch returned an empty cursor")
                return cursor


def capture(identity):
    """Capture a replay boundary and pin the invoking turn before dispatch."""
    if not identity or not os.environ.get("YINZ_PANE_REF"):
        return None
    try:
        pane = identity["paneId"]
        panes = read_json(["yinz", "--session", identity["session"], "action", "list-panes", "--json"])
        if not any(not row["is_plugin"] and f'terminal_{row["id"]}' == pane
                   and "yinz.lifecycle.worker" not in row.get("metadata", {}) for row in panes):
            return None
        with watch(identity) as stream:
            cursor = ready_cursor(stream)
        target = fence(identity)
        if target["pane_id"] == pane and target["turn"] and target["conversation"]:
            return target, cursor
    except ERRORS as error:
        print(f"issue-lifecycle: control turn unavailable: {error}", file=sys.stderr)
    return None


def arm(control, name, identity, observation, handoff, issue_key):
    if not observation or handoff.get("decision") not in LABELS:
        return
    target, cursor = observation
    # The observer owns the subscription after the launcher exits. Release the
    # controlling turn only once the subscription has crossed its snapshot boundary.
    args = [sys.executable, "-m", "issue_lifecycle.attention", str(control), name,
            json.dumps(identity), json.dumps(target), handoff["id"], cursor, issue_key]
    try:
        directory = control / ".swamp" / "lifecycle-attention"
        directory.mkdir(parents=True, exist_ok=True)
        with (directory / "errors.log").open("a") as log:
            worker = subprocess.Popen(args, cwd=Path(__file__).resolve().parents[1],
                                      env=local_environment(), start_new_session=True,
                                      stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=log)
        with worker.stdout:
            if select.select([worker.stdout], [], [], 5)[0] and worker.stdout.readline() == b"ready\n":
                return
        if worker.poll() is None:
            os.killpg(worker.pid, signal.SIGKILL)
        worker.wait()
        print("issue-lifecycle: could not observe the control turn", file=sys.stderr)
    except ERRORS as error:
        print(f"issue-lifecycle: cannot arm attention: {error}", file=sys.stderr)


def event_action(event, target):
    kind = event["event_type"]
    if kind in {"gap", "conversation_replaced", "pane_closed", "pane_replaced"}:
        return "expire"
    if (event.get("pane_id"), event.get("conversation_id"), event.get("kind")) != (
            target["pane_id"], target["conversation"], target["provider"]):
        return None
    turn = event.get("provider_prompt_id" if target["provider"] == "claude" else "turn_id")
    if kind == "submission_acknowledged" and turn != target["turn"]:
        return "check_fence" if target["provider"] == "claude" else "expire"
    if kind == "needs_input" and (turn is None or turn == target["turn"]):
        # The pane snapshot and live status independently verify the controller
        # is still on this turn and waiting on a structured question.
        return "question" if event.get("wait_reason") in (None, "question") else None
    if turn != target["turn"]:
        return None
    if kind == "turn_completed":
        return "completed"
    if kind == "observation_uncertain":
        return "uncertain"
    if kind in {"turn_failed", "turn_interrupted"}:
        return "expire"
    return None


def current_handoff(root, name, identity, handoff_id):
    expression = f'modelName == {json.dumps(name)} && (name == "state" || name == "driver" || name == "handoff")'
    records = read_json(["swamp", "data", "query", expression, "--select", "content", "--json",
                         "--repo-dir", str(root), "--no-telemetry"])["results"]
    handoff = next((r for r in records if r.get("id") == handoff_id and r.get("status") == "current"), {})
    state = next((r for r in records if "issue" in r and "phase" in r), None)
    driver = next((r for r in records if "control" in r or "agent" in r), {})
    owner = driver.get("control", (driver.get("agent") or {}).get("control"))
    if owner and owner == identity and state and handoff.get("decision") in LABELS:
        matches = (handoff["stateDigest"] == state_digest(state) if "stateDigest" in handoff
                   else handoff.get("state") == state)
        if matches:
            return handoff
    return None


def deliver(root, name, identity, target, handoff_id, question, lock_directory, issue_key):
    # Multiple launcher invocations can return the same handoff in one turn.
    # Claim it before issuing the best-effort notification, even on delivery error.
    key = json.dumps([os.environ["YINZ_PANE_REF"], target["server_instance"], target["conversation"],
                      target["turn"], handoff_id])
    with (issue_lock(lock_directory, issue_key),
          (root / ".swamp" / "lifecycle-attention" / name).open("a+") as receipt):
        fcntl.flock(receipt, fcntl.LOCK_EX)
        receipt.seek(0)
        if receipt.read() == key:
            return True
        handoff = current_handoff(root, name, identity, handoff_id)
        if not handoff or fence(identity) != target:
            return True
        status = read_json(["yinz", "--session", identity["session"], "agent", "status", identity["paneId"],
                            "--conversation", target["conversation"], "--json"])
        row = next((r for r in status["agents"] if r["pane_id"] == target["pane_id"]), {})
        agent = row.get("agent", {})
        if question:
            is_question = (agent["wait_reason"] == "question" if "wait_reason" in agent
                           else agent.get("detail") in QUESTIONS)
            if not (agent.get("state") == "Waiting" and agent.get("wait_needs_a_person")
                    and is_question):
                return False
        elif agent.get("state") != "Idle" or row.get("background") or row.get("background_tasks"):
            return False
        issue = (handoff.get("lifecycle") or handoff["state"])["issue"]
        reason = " ".join(handoff["reason"].split())
        if len(reason) > 240:
            reason = reason[:239] + "…"
        message = f'{issue["workspace"]}/{issue["itemId"]}: {LABELS[handoff["decision"]]}. {reason}'
        receipt.seek(0)
        receipt.truncate()
        receipt.write(key)
        receipt.flush()
        # Omit --session and --pane-id so the supervisor resolves the full
        # inherited pane ref again at delivery, including after a pane move.
        subprocess.run(["yinz", "action", "notify", "--", message], check=True, timeout=5,
                       stdout=subprocess.DEVNULL)
        return True


def observe(root, name, identity, target, handoff_id, cursor, issue_key):
    _, common = canonical_repo(root)
    ready = False
    pending = None
    with watch(identity, cursor) as stream:
        for line in stream:
            event = json.loads(line)["payload"]
            kind = event["event_type"]
            action = event_action(event, target)
            if pending != "expire":
                if action == "check_fence":
                    if fence(identity) != target:
                        pending = "expire"
                elif action:
                    pending = action
            if kind == "ready":
                # A lifecycle decision can already hold the issue lock during replay.
                print("ready", flush=True)
                ready = True
            if not ready:
                continue
            if pending == "expire":
                return
            if pending in {None, "uncertain"}:
                if (kind in {"ready", "state_changed", "background_changed", "observation_uncertain"}
                        and fence(identity) != target):
                    return
                continue
            # Uncertainty supersedes all previous yield evidence. Only a new
            # correlated completion or question can arm another delivery attempt.
            if action or kind in {"ready", "state_changed", "background_changed"}:
                if deliver(root, name, identity, target, handoff_id, pending == "question",
                           common / "yinz-lifecycle", issue_key):
                    return


if __name__ == "__main__":
    try:
        observe(Path(sys.argv[1]), sys.argv[2], json.loads(sys.argv[3]), json.loads(sys.argv[4]), *sys.argv[5:])
    except ERRORS as error:
        print(f"issue-lifecycle: attention delivery unavailable: {error}", file=sys.stderr)
